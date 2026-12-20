//! The libc process, descriptor and dynamic-loading
//! surface the other families do not cover: identity and
//! configuration calls (`sysconf`, `getuid`, `getgid`,
//! `getpid`, `prctl`), the environment clear (`clearenv`),
//! dynamic loading against the program's own exports
//! (`dlopen` / `dlsym`) — real named libraries and the
//! `dlerror` leaf under the real FFI path (phase 3,
//! increment P3-3) — the descriptor calls that run on
//! the interpreter's descriptor routing (`dup`, `dup2`,
//! `close`, `pipe`, `fcntl`; see `desc_route` in
//! `interp::state`), the filesystem leaves std's own
//! bodies bottom out in (`open64`, `mkdir`, `dirfd`,
//! `fstatat64` / `fstat64` and the `statx` number of
//! the raw `syscall` entry registered in
//! `builtins::random`; the host calls themselves,
//! with the descriptor a host open returns entering
//! the file table as itself), and the file-tree walk
//! reached only under versioned symbols (`nftw`). A `strlen`
//! the guest declares under a renamed symbol routes to
//! the existing string-length model through the same
//! link-symbol fallback in conversion.
//!
//! The identity and configuration calls execute the host
//! functions themselves: the guest runs in-process, so
//! the host process's credentials and configuration are
//! the values the guest observes — the same ground rule
//! as the environment model, which reads and mutates the
//! host environment directly. `getpid` reports the driver
//! process's own id, which is also the parent the
//! process model spawns the guest's children from, so a
//! guest reading its children's parent id observes this
//! value. On a host without those calls (Windows has no
//! user/group id space and no `sysconf`), `sysconf`,
//! `getuid` and `getgid` are declined as unsupported
//! through the platform seam; `getpid` is answered from
//! `std::process::id` on every host.
//!
//! The `nftw` walk fabricates a Unix `stat` block from
//! the host's Unix metadata, so it is modelled on Unix
//! hosts only; on another host the call is declined as
//! unsupported rather than answered with invented
//! fields.
//!
//! The `nftw` walk's flag validation differs by binding
//! version, the way glibc's does: the 2.2.5 binding
//! predates validation and accepts any flag word, the
//! 2.3.3 binding rejects unknown bits with `EINVAL`
//! before walking. The walk itself visits the host tree
//! the guest's path names (guest paths are host paths
//! throughout the file model) and invokes the guest
//! callback per entry with a fabricated `stat` block
//! carrying the entry's real metadata. `FTW_MOUNT` and
//! `FTW_CHDIR` are accepted but not honoured: the walk
//! crosses devices and always reports root-prefixed
//! paths.

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt as _;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt as _;

use crate::error::{InterpError, InterpResult};
use crate::interp::Frame;
use crate::Interpreter;
use crate::value::{RefTarget, Value};

use super::*;

const EBADF: i32 = 9;
#[cfg(unix)]
const EINVAL: i32 = 22;
const EIO: i32 = 5;
#[cfg(unix)]
const ENOTDIR: i32 = 20;

/// The host `statx` syscall number, the number
/// [`Interpreter::exec_syscall_statx`] serves through
/// the `LibcSyscall` entry.
#[cfg(target_arch = "x86_64")]
pub(super) const SYS_STATX: i128 = 332;
#[cfg(target_arch = "aarch64")]
pub(super) const SYS_STATX: i128 = 291;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(super) const SYS_STATX: i128 = -1;

/// The `fcntl` commands the model answers.
const F_GETFD: i64 = 1;

/// The `nftw` callback's entry-kind values (`tflag`).
#[cfg(unix)]
const FTW_F: i128 = 0;
#[cfg(unix)]
const FTW_D: i128 = 1;
#[cfg(unix)]
const FTW_DNR: i128 = 2;
#[cfg(unix)]
const FTW_NS: i128 = 3;
#[cfg(unix)]
const FTW_SL: i128 = 4;
#[cfg(unix)]
const FTW_DP: i128 = 5;
#[cfg(unix)]
const FTW_SLN: i128 = 6;

/// The `nftw` flag bits the current glibc validates
/// against (`FTW_PHYS | FTW_MOUNT | FTW_CHDIR |
/// FTW_DEPTH | FTW_ACTIONRETVAL`).
#[cfg(unix)]
const NFTW_KNOWN_FLAGS: i128 = 1 | 2 | 4 | 8 | 16;
#[cfg(unix)]
const FTW_PHYS: i128 = 1;
#[cfg(unix)]
const FTW_DEPTH: i128 = 8;

/// A host path from guest path bytes: guest paths are
/// host paths throughout the file model, and on a Unix
/// host the bytes are the path unchanged.
#[cfg(unix)]
fn host_path_buf(bytes: &[u8]) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    std::path::PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
}

/// A numeric descriptor argument.
/// A pointer-sized word argument of one of the
/// filesystem leaves: the scalar itself, or the scalar
/// behind reference layers -- a field read out of an
/// aggregate held as a value hands back a reference to
/// the field rather than the field's scalar, and the
/// stored scalar can itself be a reference to the word
/// (the `Dir` stream word of a read_dir snapshot
/// arrives exactly so through `DirEntry::metadata`'s
/// body). Peels reference layers until the scalar
/// shows.
fn word_arg(
    interp: &Interpreter,
    frames: &[Frame],
    name: &str,
    value: &Value,
) -> InterpResult<i128> {
    let mut current = value.clone();
    for _ in 0..5 {
        match &current {
            Value::Int(v) => return Ok(*v),
            Value::Uint(v) => return Ok(*v as i128),
            // A raw pointer carried as an address: the
            // address is the word itself (the snapshot's
            // stream word reaches the leaf in this form).
            Value::Ref(RefTarget::Address(a)) => return Ok(*a as i128),
            Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. } => {
                let target = interp.deref_value(frames, &current)?;
                current = interp.read_resolved(frames, &target)?;
            }
            other => {
                return Err(InterpError::type_mismatch(
                    format!("builtin {name}"),
                    "a descriptor word",
                    other.kind_name(),
                ));
            }
        }
    }
    Err(InterpError::type_mismatch(
        format!("builtin {name}"),
        "a descriptor word",
        current.kind_name(),
    ))
}

fn descriptor_arg(name: &str, value: &Value) -> InterpResult<i64> {
    match value {
        Value::Int(v) => Ok(*v as i64),
        Value::Uint(v) => Ok(*v as i64),
        other => Err(InterpError::type_mismatch(
            format!("builtin {name}"),
            "a descriptor number",
            other.kind_name(),
        )),
    }
}

fn is_null_pointer(value: &Value) -> bool {
    matches!(value, Value::Ref(RefTarget::Null))
        || matches!(value, Value::Int(0) | Value::Uint(0))
}

/// Whether a handle value denotes `RTLD_NEXT` (the
/// object after the caller in the linker's search
/// order): the all-ones word, in whichever value form
/// the guest's cast produced. (`RTLD_DEFAULT` in the
/// platform headers is the null handle, which the
/// main-program arm of `exec_libc_dlsym` already
/// covers.)
fn is_rtld_next(value: &Value) -> bool {
    match value {
        Value::Ref(RefTarget::Address(addr)) => *addr == u64::MAX,
        Value::Int(v) => *v == -1,
        Value::Uint(v) => *v == u128::from(u64::MAX),
        _ => false,
    }
}

impl<'a> Interpreter<'a> {
    /// `long sysconf(int)`: the host call itself — the
    /// guest observes the host process's configuration.
    /// A `-1` answer leaves the host `errno` in the
    /// guest's cell, the way the native call leaves it
    /// for the caller to inspect. Hosts whose libc has
    /// no `sysconf` (Windows) name the call unsupported
    /// through the platform seam.
    pub(super) fn exec_libc_sysconf(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let which = as_i128(&vals[0], "sysconf")? as std::ffi::c_int;
        let result = crate::platform::host_sysconf(which).ok_or_else(|| {
            unsupported(format!(
                "call to {name}: sysconf is not modelled on this host platform"
            ))
        })?;
        if result == -1 {
            let code = std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(EIO);
            if code != 0 {
                self.set_errno(frames, code)?;
            }
        }
        Ok(Value::Int(result as i128))
    }

    /// `uid_t getuid(void)`: the host process's real
    /// user id, which the guest shares. Hosts with no
    /// user id space (Windows) name the call unsupported
    /// through the platform seam.
    pub(super) fn exec_libc_getuid(&mut self, name: &str) -> InterpResult<Value> {
        match crate::platform::host_getuid() {
            Some(id) => Ok(Value::Uint(id as u128)),
            None => Err(unsupported(format!(
                "call to {name}: getuid is not modelled on this host platform"
            ))),
        }
    }

    /// `gid_t getgid(void)`: the host process's real
    /// group id (see `exec_libc_getuid`).
    pub(super) fn exec_libc_getgid(&mut self, name: &str) -> InterpResult<Value> {
        match crate::platform::host_getgid() {
            Some(id) => Ok(Value::Uint(id as u128)),
            None => Err(unsupported(format!(
                "call to {name}: getgid is not modelled on this host platform"
            ))),
        }
    }

    /// `pid_t getpid(void)`: the driver process's own
    /// id — the parent of every child the process model
    /// spawns for the guest.
    pub(super) fn exec_libc_getpid(&mut self) -> InterpResult<Value> {
        // Inside a `pre_exec` run the caller is the
        // child the closures prepare, whose id is the
        // run's child id, not the guest's own.
        let pid = self
            .pre_exec_pid()
            .unwrap_or_else(std::process::id);
        Ok(Value::Int(pid as i128))
    }

    /// `mode_t umask(mode_t mask)`: set the host
    /// process's file-mode creation mask and answer
    /// the previous mask. The mask is process state:
    /// the guest's children inherit it from the
    /// process that starts them, and in this model
    /// that process is the host (its tool children
    /// are started from the driver), so the host
    /// call is the faithful execution -- a guest-side
    /// record alone would leave the child's own file
    /// creations under the mask the host started
    /// with, which is not the guest's semantics.
    pub(super) fn exec_libc_umask(
        &mut self,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let mask = as_u128(&vals[0], name)? as u32;
        match crate::platform::host_umask(mask) {
            Some(previous) => Ok(Value::Uint(previous as u128)),
            None => Err(unsupported(format!(
                "call to {name}: umask is not modelled on this host platform"
            ))),
        }
    }

    /// `int setrlimit(int, const struct rlimit *)`:
    /// record the limit in the guest's limit table and
    /// report success. The host process's own limits are
    /// never touched: in this model a limit the guest
    /// sets is process state of the guest, and it takes
    /// effect where the guest's own semantics apply it
    /// -- on the child a spawn starts, whose spawn
    /// request carries the limits a `pre_exec` run
    /// recorded (see `run_pre_exec` in
    /// `builtins::process` and the process host).
    pub(super) fn exec_libc_setrlimit(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let resource = as_i128(&vals[0], name)? as i32;
        let target = self.deref_value(frames, &vals[1])?;
        let soft = as_u128(&self.read_seq_at(frames, &target, 0)?, name)?;
        let hard = as_u128(&self.read_seq_at(frames, &target, 1)?, name)?;
        self.set_guest_rlimit(resource, soft as u64, hard as u64);
        Ok(Value::Int(0))
    }

    /// `int getrlimit(int, struct rlimit *)`: write the
    /// guest's recorded limit for the resource, or the
    /// unlimited value (`RLIM_INFINITY` in both fields)
    /// for one the guest has not set.
    pub(super) fn exec_libc_getrlimit(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let resource = as_i128(&vals[0], name)? as i32;
        let (soft, hard) = self
            .guest_rlimit(resource)
            .unwrap_or((u64::MAX, u64::MAX));
        let target = self.deref_value(frames, &vals[1])?;
        self.write_seq_at(frames, &target, 0, Value::Uint(u128::from(soft)))?;
        self.write_seq_at(frames, &target, 1, Value::Uint(u128::from(hard)))?;
        Ok(Value::Int(0))
    }

    /// `int clearenv(void)`: the environment model is
    /// the host environment itself (reads and writes go
    /// to it directly), so on hosts whose libc provides
    /// the call the host clear is the faithful execution.
    /// Hosts without it (macOS, Windows) name the call
    /// unsupported through the platform seam.
    pub(super) fn exec_libc_clearenv(&mut self, name: &str) -> InterpResult<Value> {
        match crate::platform::host_clearenv() {
            Some(result) => Ok(Value::Int(result as i128)),
            None => Err(unsupported(format!(
                "call to {name}: clearenv is not modelled on this host platform"
            ))),
        }
    }

    /// `int prctl(int, ...)`: the host call with the
    /// four variadic words zero-padded where the guest's
    /// declaration passes fewer. The guest shares the
    /// host process, so process-control settings the
    /// call makes are the ones in force for it.
    pub(super) fn exec_libc_prctl(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let option = as_i128(&vals[0], name)? as std::ffi::c_int;
        let mut words = [0 as std::ffi::c_ulong; 4];
        for (slot, value) in words.iter_mut().zip(vals.iter().skip(1)) {
            *slot = as_u128(value, name)? as std::ffi::c_ulong;
        }
        let result = crate::platform::host_prctl(option, words[0], words[1], words[2], words[3])
            .ok_or_else(|| {
                unsupported(format!(
                    "call to {name}: prctl is not modelled on this host platform"
                ))
            })?;
        if result == -1 {
            let code = std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(EIO);
            self.set_errno(frames, code)?;
        }
        Ok(Value::Int(result as i128))
    }

    /// `void *dlopen(const char *, int)`: the main
    /// program handle (`NULL` filename) is modelled —
    /// the one handle whose symbol table this run knows
    /// (the program's own exports). A named library is
    /// declined in the default configuration; under the
    /// real FFI path (phase 3, increment P3-3) it is a
    /// real host `dlopen` with the guest's own flag word,
    /// answering a handle-table handle (see
    /// `real_dlopen` in `interp::real_ffi`), or null with
    /// the linker's error recorded for `dlerror` when
    /// the load fails.
    pub(super) fn exec_libc_dlopen(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        if is_null_pointer(&vals[0]) {
            // The handle is the address of an opaque
            // allocation: a pointer-shaped value the
            // guest can store and hand back, which the
            // `dlsym` model recognises by identity.
            return Ok(Value::Ref(RefTarget::Alloc {
                id: self.dlopen_main_handle_id(),
                projection: Vec::new(),
            }));
        }
        if !self.real_ffi_enabled() {
            return Err(unsupported(format!(
                "call to {name}: dlopen of a named library is not modelled; \
                 only the main program handle (a NULL filename) is"
            )));
        }
        let path = self.c_str_arg(frames, &vals[0])?;
        let path = path.to_string_lossy().into_owned();
        let flags = as_i128(&vals[1], name)? as i32;
        match self.real_dlopen(&path, flags) {
            Some(id) => Ok(Value::Ref(RefTarget::Alloc {
                id,
                projection: Vec::new(),
            })),
            None => Ok(Value::Ref(RefTarget::Null)),
        }
    }

    /// `void *dlsym(void *, const char *)`: a lookup in
    /// the program's own link exports for the main
    /// program handle (and a null handle, which is what
    /// the platform headers define `RTLD_DEFAULT` as). A
    /// found symbol answers the converted body's
    /// function pointer; a missing one answers a null
    /// pointer, the native not-found answer. On a handle
    /// a real `dlopen` issued (phase 3, increment P3-3)
    /// the lookup is the host's own, answering the host
    /// function address — a value a call can go through,
    /// served by the real FFI path with the signature of
    /// the guest's own declaration of the symbol. Under
    /// the real path, a main-program lookup that misses
    /// falls through to the process global table — the
    /// native `dlsym` search order, in which the global
    /// scope the main program stands in follows the
    /// program itself — and a handle denoting `RTLD_NEXT`
    /// resolves there directly (the guest program is not
    /// a host object, so the next object in the host
    /// search order is the global scope itself). A failed
    /// real lookup answers null and records the error
    /// for `dlerror`.
    pub(super) fn exec_libc_dlsym(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        if let Some(handle) = self.real_library_handle(&vals[0]) {
            let symbol = self.c_str_arg(frames, &vals[1])?;
            let symbol = symbol.to_string_lossy().into_owned();
            return Ok(match self.real_dlsym(handle, &symbol) {
                Some(addr) => Value::FnPtr(addr as u64),
                None => Value::Ref(RefTarget::Null),
            });
        }
        let main = is_null_pointer(&vals[0])
            || matches!(&vals[0], Value::Ref(RefTarget::Alloc { id, .. }) if *id == self.dlopen_main_handle_id());
        if main {
            let symbol = self.c_str_arg(frames, &vals[1])?;
            let symbol = symbol.to_string_lossy().into_owned();
            if let Some(body) = self.program().link_exports.get(&symbol) {
                return Ok(Value::FnPtr(self.fn_address(body)));
            }
            if self.real_ffi_enabled() {
                return Ok(match self.real_dlsym_global(&symbol) {
                    Some(addr) => Value::FnPtr(addr as u64),
                    None => Value::Ref(RefTarget::Null),
                });
            }
            return Ok(Value::Ref(RefTarget::Null));
        }
        if self.real_ffi_enabled() && is_rtld_next(&vals[0]) {
            let symbol = self.c_str_arg(frames, &vals[1])?;
            let symbol = symbol.to_string_lossy().into_owned();
            return Ok(match self.real_dlsym_global(&symbol) {
                Some(addr) => Value::FnPtr(addr as u64),
                None => Value::Ref(RefTarget::Null),
            });
        }
        Err(unsupported(format!(
            "call to {name}: dlsym on a handle this run did not issue"
        )))
    }

    /// `char *dlerror(void)`: the dynamic linker's last
    /// error under the real FFI path (phase 3, increment
    /// P3-3) — the text a failed real `dlopen` / `dlsym`
    /// recorded — materialised into guest memory as a
    /// NUL-terminated byte string. Answering takes the
    /// record, so a second call answers null until
    /// another failure records one, the native contract.
    /// In the default configuration no error is ever
    /// recorded (the modelled loads cannot fail), so the
    /// answer is always null.
    pub(super) fn exec_libc_dlerror(&mut self, _name: &str) -> InterpResult<Value> {
        match self.take_dlerror() {
            Some(text) => {
                let mut bytes = text.into_bytes();
                bytes.push(0);
                let id = self.alloc_insert(Value::Bytes(bytes));
                Ok(Value::Ref(RefTarget::Alloc {
                    id,
                    projection: Vec::new(),
                }))
            }
            None => Ok(Value::Ref(RefTarget::Null)),
        }
    }

    /// `int dup(int)`: a duplicate of what the descriptor
    /// denotes under the descriptor routing, at the
    /// lowest free number.
    pub(super) fn exec_libc_dup(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let fd = descriptor_arg(name, &vals[0])?;
        if fd < 0 {
            self.set_errno(frames, EBADF)?;
            return Ok(Value::Int(-1));
        }
        match self.desc_dup(fd as u64) {
            Some(new) => Ok(Value::Int(new as i128)),
            None => {
                self.set_errno(frames, EBADF)?;
                Ok(Value::Int(-1))
            }
        }
    }

    /// `int dup2(int, int)`: the descriptor `newfd` made
    /// to denote what `oldfd` denotes, closing `newfd`
    /// first when it was open.
    pub(super) fn exec_libc_dup2(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let oldfd = descriptor_arg(name, &vals[0])?;
        let newfd = descriptor_arg(name, &vals[1])?;
        if oldfd < 0 || newfd < 0 {
            self.set_errno(frames, EBADF)?;
            return Ok(Value::Int(-1));
        }
        match self.desc_dup2(oldfd as u64, newfd as u64) {
            Some(fd) => Ok(Value::Int(fd as i128)),
            None => {
                self.set_errno(frames, EBADF)?;
                Ok(Value::Int(-1))
            }
        }
    }

    /// `int close(int)`: the descriptor routing's close.
    /// Closing a number the run does not hold open
    /// answers `-1` with `EBADF`, including a second
    /// close of the same number.
    pub(super) fn exec_libc_close(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let fd = descriptor_arg(name, &vals[0])?;
        if fd < 0 || !self.desc_close(fd as u64) {
            self.set_errno(frames, EBADF)?;
            return Ok(Value::Int(-1));
        }
        Ok(Value::Int(0))
    }

    /// `int pipe(int[2])`: a host pipe whose ends enter
    /// the descriptor tables, the read end first — the
    /// same host object the process model's spawn pipes
    /// are.
    pub(super) fn exec_libc_pipe(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let (reader, writer) = match std::io::pipe() {
            Ok(pair) => pair,
            Err(error) => {
                let code = error.raw_os_error().unwrap_or(EIO);
                self.set_errno(frames, code)?;
                return Ok(Value::Int(-1));
            }
        };
        // Each pipe end enters the file model as a host
        // `File` over the same pipe (the platform seam
        // performs the host's transfer); a host that
        // cannot make the transfer declines the call
        // rather than inventing an answer.
        let (Some(read_file), Some(write_file)) = (
            crate::platform::file_from_pipe_reader(reader),
            crate::platform::file_from_pipe_writer(writer),
        ) else {
            return Err(unsupported(format!(
                "call to {name}: pipe is not modelled on this host platform"
            )));
        };
        let read_id = self.register_file(read_file);
        let write_id = self.register_file(write_file);
        let target = self.deref_value(frames, &vals[0])?;
        self.write_seq_at(frames, &target, 0, Value::Int(read_id as i128))?;
        self.write_seq_at(frames, &target, 1, Value::Int(write_id as i128))?;
        Ok(Value::Int(0))
    }

    /// `int fcntl(int, int, ...)`: `F_GETFD` is the
    /// command the model answers — descriptor flags are
    /// not tracked, so an open descriptor reports none
    /// set and a closed one fails with `EBADF`. Other
    /// commands are declined rather than answered with
    /// an invented value.
    pub(super) fn exec_libc_fcntl(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let fd = descriptor_arg(name, &vals[0])?;
        let cmd = as_i128(&vals[1], name)? as i64;
        if cmd != F_GETFD {
            return Err(unsupported(format!(
                "call to {name}: fcntl command {cmd} is not modelled"
            )));
        }
        if fd < 0
            || self.desc_route(fd as u64) == crate::interp::DescRoute::Closed
        {
            self.set_errno(frames, EBADF)?;
            return Ok(Value::Int(-1));
        }
        Ok(Value::Int(0))
    }

    /// `int open64(const char *, int, mode_t)` (and the
    /// `open` spelling): the host open itself. The flag
    /// word is the caller's own composition (std's open
    /// body folds the access mode, the creation mode
    /// and the custom flags into it before the call), so
    /// the host descriptor the call returns is the
    /// faithful outcome; it is wrapped in the file table
    /// and the guest answers the table id, the number
    /// the whole descriptor surface routes by (see
    /// `register_file` in `interp::state`). A failure
    /// answers -1 with the host errno in the errno cell,
    /// the shape the caller's `cvt_r` reads back. Hosts
    /// without the call (Windows has no `open64`) name
    /// it unsupported.
    pub(super) fn exec_libc_open(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        #[cfg(not(unix))]
        {
            let _ = (frames, name, vals);
            return Err(unsupported(format!(
                "call to {name}: the open leaf is not modelled on this host platform"
            )));
        }
        #[cfg(unix)]
        {
            let path = self.c_str_arg(frames, &vals[0])?;
            let flags = as_i128(&vals[1], name)? as std::ffi::c_int;
            let mode = if vals.len() > 2 {
                as_i128(&vals[2], name)? as std::ffi::c_int
            } else {
                0
            };
            let fd = unsafe { host_open64(path.as_ptr(), flags, mode) };
            if fd < 0 {
                let code = std::io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(EIO);
                self.set_errno(frames, code)?;
                return Ok(Value::Int(-1));
            }
            use std::os::fd::FromRawFd as _;
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            let id = self.register_file(file);
            Ok(Value::Int(id as i128))
        }
    }

    /// `int mkdir(const char *, mode_t)`: the host call
    /// itself (see `exec_libc_open` for the ground
    /// rule): 0 on success, -1 with the host errno in
    /// the errno cell on failure.
    pub(super) fn exec_libc_mkdir(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        #[cfg(not(unix))]
        {
            let _ = (frames, name, vals);
            return Err(unsupported(format!(
                "call to {name}: the mkdir leaf is not modelled on this host platform"
            )));
        }
        #[cfg(unix)]
        {
            let path = self.c_str_arg(frames, &vals[0])?;
            let mode = as_i128(&vals[1], name)? as std::ffi::c_uint;
            let result = unsafe { host_mkdir(path.as_ptr(), mode) };
            if result != 0 {
                let code = std::io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(EIO);
                self.set_errno(frames, code)?;
                return Ok(Value::Int(-1));
            }
            Ok(Value::Int(0))
        }
    }

    /// `int dirfd(DIR *)`: the modelled `ReadDir`
    /// snapshot records the opened directory's guest
    /// descriptor as the stream word in each entry (see
    /// `dir_entry_value` in `builtins::path`), so the
    /// word itself is the descriptor this call answers.
    /// A word naming no directory a snapshot opened
    /// (the null word of an entry whose snapshot open
    /// failed, or a number no table entry carries)
    /// answers -1 with `EBADF`, as the host call
    /// answers for a stream it did not open.
    pub(super) fn exec_libc_dirfd(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let word = match &vals[0] {
            Value::Ref(RefTarget::Null) => None,
            _ => match word_arg(self, frames, name, &vals[0])? {
                v if v >= 0 => Some(v as u64),
                _ => None,
            },
        };
        match word {
            Some(id) if self.dir_root(id).is_some() => {
                Ok(Value::Int(id as i128))
            }
            _ => {
                self.set_errno(frames, EBADF)?;
                Ok(Value::Int(-1))
            }
        }
    }

    /// The host metadata a `fstatat`-shaped call names:
    /// the entry `path` denotes against the directory
    /// descriptor `dirfd` -- an absolute path stands
    /// alone, `AT_FDCWD` resolves against the working
    /// directory, a snapshot directory resolves against
    /// the root the snapshot recorded, and an empty
    /// path with `AT_EMPTY_PATH` names the descriptor's
    /// own entry -- following symlinks unless
    /// `AT_SYMLINK_NOFOLLOW` is among the flags. The
    /// answer is the host metadata, or the errno the
    /// host call would leave.
    #[cfg(unix)]
    fn stat_at_metadata(
        &self,
        dirfd: i64,
        path: &[u8],
        flags: i128,
    ) -> Result<std::fs::Metadata, i32> {
        const AT_FDCWD: i64 = -100;
        const AT_SYMLINK_NOFOLLOW: i128 = 0x100;
        const AT_EMPTY_PATH: i128 = 0x1000;
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
        let stat_path = |p: &std::path::Path| -> Result<std::fs::Metadata, i32> {
            let result = if follow {
                std::fs::metadata(p)
            } else {
                std::fs::symlink_metadata(p)
            };
            result.map_err(|e| e.raw_os_error().unwrap_or(EIO))
        };
        if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
            if dirfd == AT_FDCWD {
                return stat_path(std::path::Path::new("."));
            }
            if dirfd < 0 {
                return Err(EBADF);
            }
            let Some(id) = self.desc_entry_id(dirfd as u64) else {
                return Err(EBADF);
            };
            return match self.with_file(id, |f| f.metadata()) {
                Some(result) => {
                    result.map_err(|e| e.raw_os_error().unwrap_or(EIO))
                }
                None => Err(EBADF),
            };
        }
        if path.first() == Some(&b'/') || dirfd == AT_FDCWD {
            return stat_path(&host_path_buf(path));
        }
        if dirfd < 0 {
            return Err(EBADF);
        }
        match self.dir_root(dirfd as u64) {
            Some(root) => {
                let mut full = root;
                if !full.ends_with(b"/") {
                    full.push(b'/');
                }
                full.extend_from_slice(path);
                stat_path(&host_path_buf(&full))
            }
            None => match self.desc_route(dirfd as u64) {
                crate::interp::DescRoute::Closed => Err(EBADF),
                _ => Err(ENOTDIR),
            },
        }
    }

    /// `int fstatat64(int, const char *, struct stat *,
    /// int)`: the host metadata of the named entry (see
    /// `stat_at_metadata`), written into the guest's
    /// `stat` struct as the value the struct carries
    /// (see `stat_struct_value` in `builtins::fs`); -1
    /// with the host errno in the errno cell on
    /// failure.
    pub(super) fn exec_libc_fstatat(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        #[cfg(not(unix))]
        {
            let _ = (frames, name, vals);
            return Err(unsupported(format!(
                "call to {name}: the fstatat leaf is not modelled on this host platform"
            )));
        }
        #[cfg(unix)]
        {
            let dirfd = word_arg(self, frames, name, &vals[0])? as i64;
            let path = self.read_c_str(frames, &vals[1])?;
            let flags = as_i128(&vals[3], name)?;
            match self.stat_at_metadata(dirfd, &path, flags) {
                Ok(md) => {
                    let target = self.deref_value(frames, &vals[2])?;
                    self.write_resolved(
                        frames,
                        &target,
                        stat_struct_value(&md),
                    )?;
                    Ok(Value::Int(0))
                }
                Err(code) => {
                    self.set_errno(frames, code)?;
                    Ok(Value::Int(-1))
                }
            }
        }
    }

    /// `int fstat64(int, struct stat *)`: the host
    /// metadata of the open file the descriptor
    /// denotes, written into the guest's `stat` struct
    /// (see `exec_libc_fstatat`); -1 with `EBADF` in
    /// the errno cell for a descriptor naming no open
    /// file.
    pub(super) fn exec_libc_fstat(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        #[cfg(not(unix))]
        {
            let _ = (frames, name, vals);
            return Err(unsupported(format!(
                "call to {name}: the fstat leaf is not modelled on this host platform"
            )));
        }
        #[cfg(unix)]
        {
            let fd = descriptor_arg(name, &vals[0])?;
            let md = if fd < 0 {
                None
            } else {
                self.desc_entry_id(fd as u64).and_then(|id| {
                    self.with_file(id, |f| f.metadata())
                })
            };
            match md {
                Some(Ok(md)) => {
                    let target = self.deref_value(frames, &vals[1])?;
                    self.write_resolved(
                        frames,
                        &target,
                        stat_struct_value(&md),
                    )?;
                    Ok(Value::Int(0))
                }
                Some(Err(error)) => {
                    let code = error.raw_os_error().unwrap_or(EIO);
                    self.set_errno(frames, code)?;
                    Ok(Value::Int(-1))
                }
                None => {
                    self.set_errno(frames, EBADF)?;
                    Ok(Value::Int(-1))
                }
            }
        }
    }

    /// The `SYS_statx` answer of the raw syscall entry
    /// (see `exec_libc_syscall` in `builtins::random`,
    /// which dispatches here on the number): std's
    /// metadata bodies probe `statx` before falling
    /// back to the `fstatat` leaf. The answer fills the
    /// guest's `statx` struct with the host metadata of
    /// the named entry (see `stat_at_metadata` and
    /// `statx_struct_value` in `builtins::fs`).
    pub(super) fn exec_syscall_statx(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        #[cfg(not(unix))]
        {
            let _ = (frames, name, vals);
            return Err(unsupported(format!(
                "call to {name}: the syscall leaf is not modelled on this host platform"
            )));
        }
        #[cfg(unix)]
        {
            if vals.len() < 6 {
                return Err(InterpError::type_mismatch(
                    format!("builtin {name}"),
                    "6 argument(s) for SYS_statx",
                    format!("{} argument(s)", vals.len()),
                ));
            }
            let dirfd = word_arg(self, frames, name, &vals[1])? as i64;
            let path = self.read_c_str(frames, &vals[2])?;
            let flags = as_i128(&vals[3], name)?;
            match self.stat_at_metadata(dirfd, &path, flags) {
                Ok(md) => {
                    let target = self.deref_value(frames, &vals[5])?;
                    self.write_resolved(
                        frames,
                        &target,
                        statx_struct_value(&md),
                    )?;
                    Ok(Value::Int(0))
                }
                Err(code) => {
                    self.set_errno(frames, code)?;
                    Ok(Value::Int(-1))
                }
            }
        }
    }

    /// `int nftw(const char *, int (*)(...), int, int)`:
    /// the file-tree walk. `legacy` selects the 2.2.5
    /// binding, which performs no flag validation; the
    /// current binding rejects unknown flag bits with
    /// `EINVAL` before walking, as current glibc does.
    #[cfg(unix)]
    pub(super) fn exec_libc_nftw(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
        legacy: bool,
    ) -> InterpResult<Value> {
        let flags = as_i128(&vals[3], name)?;
        if !legacy && flags & !NFTW_KNOWN_FLAGS != 0 {
            self.set_errno(frames, EINVAL)?;
            return Ok(Value::Int(-1));
        }
        let target = match &vals[1] {
            Value::FnPtr(target) => self.fn_name_or_display(*target),
            Value::Closure { def, env } if env.is_empty() => def.clone(),
            other => {
                return Err(InterpError::type_mismatch(
                    format!("builtin {name}"),
                    "a function pointer callback",
                    other.kind_name(),
                ))
            }
        };
        let dir = self.c_str_arg(frames, &vals[0])?;
        let dir = std::path::PathBuf::from(
            std::ffi::OsString::from_vec(dir.into_bytes()),
        );
        if let Err(error) = std::fs::symlink_metadata(&dir) {
            let code = error.raw_os_error().unwrap_or(EIO);
            self.set_errno(frames, code)?;
            return Ok(Value::Int(-1));
        }
        match self.nftw_entry(frames, &target, &dir, 0, flags, name)? {
            Some(verdict) => Ok(Value::Int(verdict as i128)),
            None => Ok(Value::Int(0)),
        }
    }

    /// `nftw` on a non-Unix host: the walk's fabricated
    /// `stat` block carries the host's Unix metadata,
    /// which has no source here, so the call is declined
    /// rather than answered with invented fields.
    #[cfg(not(unix))]
    pub(super) fn exec_libc_nftw(
        &mut self,
        _frames: &mut Vec<Frame>,
        name: &str,
        _vals: &[Value],
        _legacy: bool,
    ) -> InterpResult<Value> {
        Err(unsupported(format!(
            "call to {name}: nftw is not modelled on this host platform"
        )))
    }

    /// One entry of the walk: reports the entry to the
    /// callback (descending first or last for a directory
    /// per `FTW_DEPTH`) and returns the callback's stop
    /// verdict, if any.
    #[cfg(unix)]
    fn nftw_entry(
        &mut self,
        frames: &mut Vec<Frame>,
        target: &str,
        path: &std::path::Path,
        level: i32,
        flags: i128,
        name: &str,
    ) -> InterpResult<Option<i32>> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(_) => {
                return self
                    .nftw_callback(frames, target, path, FTW_NS, level, name)
                    .map(|v| if v != 0 { Some(v) } else { None });
            }
        };
        let file_type = meta.file_type();
        if file_type.is_symlink() && flags & FTW_PHYS == 0 {
            return match std::fs::metadata(path) {
                Ok(followed) if followed.is_dir() => {
                    self.nftw_dir(frames, target, path, level, flags, name)
                }
                Ok(_) => self.nftw_report(
                    frames,
                    target,
                    path,
                    FTW_F,
                    level,
                    name,
                ),
                Err(_) => self.nftw_report(
                    frames,
                    target,
                    path,
                    FTW_SLN,
                    level,
                    name,
                ),
            };
        }
        if file_type.is_symlink() {
            return self.nftw_report(frames, target, path, FTW_SL, level, name);
        }
        if file_type.is_dir() {
            return self.nftw_dir(frames, target, path, level, flags, name);
        }
        self.nftw_report(frames, target, path, FTW_F, level, name)
    }

    /// A directory of the walk: the directory's own
    /// report and its children's, in name order (the
    /// native order is the directory's own, which no
    /// caller may rely on).
    #[cfg(unix)]
    fn nftw_dir(
        &mut self,
        frames: &mut Vec<Frame>,
        target: &str,
        path: &std::path::Path,
        level: i32,
        flags: i128,
        name: &str,
    ) -> InterpResult<Option<i32>> {
        let entries = match std::fs::read_dir(path) {
            Ok(entries) => entries,
            Err(_) => {
                return self.nftw_report(
                    frames,
                    target,
                    path,
                    FTW_DNR,
                    level,
                    name,
                );
            }
        };
        let depth_first = flags & FTW_DEPTH != 0;
        if !depth_first {
            if let Some(v) =
                self.nftw_report(frames, target, path, FTW_D, level, name)?
            {
                return Ok(Some(v));
            }
        }
        let mut children: Vec<std::path::PathBuf> =
            entries.flatten().map(|entry| entry.path()).collect();
        children.sort();
        for child in &children {
            if let Some(v) = self.nftw_entry(
                frames,
                target,
                child,
                level + 1,
                flags,
                name,
            )? {
                return Ok(Some(v));
            }
        }
        if depth_first {
            return self.nftw_report(frames, target, path, FTW_DP, level, name);
        }
        Ok(None)
    }

    /// Reports one entry and folds the callback's answer
    /// into the walk's stop verdict.
    #[cfg(unix)]
    fn nftw_report(
        &mut self,
        frames: &mut Vec<Frame>,
        target: &str,
        path: &std::path::Path,
        tflag: i128,
        level: i32,
        name: &str,
    ) -> InterpResult<Option<i32>> {
        let verdict =
            self.nftw_callback(frames, target, path, tflag, level, name)?;
        Ok(if verdict != 0 { Some(verdict) } else { None })
    }

    /// Invokes the guest callback for one entry with a
    /// fabricated path string, `stat` block and `FTW`
    /// struct in guest allocations.
    #[cfg(unix)]
    fn nftw_callback(
        &mut self,
        frames: &mut Vec<Frame>,
        target: &str,
        path: &std::path::Path,
        tflag: i128,
        level: i32,
        name: &str,
    ) -> InterpResult<i32> {
        use std::os::unix::fs::MetadataExt as _;
        let mut path_bytes = path.as_os_str().as_bytes().to_vec();
        let base = path_bytes
            .iter()
            .rposition(|b| *b == b'/')
            .map(|i| i + 1)
            .unwrap_or(0);
        path_bytes.push(0);
        let path_id = self.alloc_insert(Value::Bytes(path_bytes));
        let path_ptr = Value::Ref(RefTarget::Alloc {
            id: path_id,
            projection: Vec::new(),
        });
        // The `stat` block as the value model carries a
        // C struct: the field values in the host's x86_64
        // field order, carrying the entry's own metadata,
        // so the callback's field reads observe them.
        let stat_value = match std::fs::symlink_metadata(path) {
            Ok(meta) => Value::Tuple(vec![
                Value::Uint(meta.dev() as u128),
                Value::Uint(meta.ino() as u128),
                Value::Uint(meta.nlink() as u128),
                Value::Uint(meta.mode() as u128),
                Value::Uint(meta.uid() as u128),
                Value::Uint(meta.gid() as u128),
                Value::Uint(0),
                Value::Uint(meta.rdev() as u128),
                Value::Int(meta.size() as i128),
                Value::Int(meta.blksize() as i128),
                Value::Int(meta.blocks() as i128),
                Value::Int(meta.atime() as i128),
                Value::Int(meta.atime_nsec() as i128),
                Value::Int(meta.mtime() as i128),
                Value::Int(meta.mtime_nsec() as i128),
                Value::Int(meta.ctime() as i128),
                Value::Int(meta.ctime_nsec() as i128),
                Value::Uint(0),
                Value::Uint(0),
                Value::Uint(0),
            ]),
            Err(_) => Value::Tuple(vec![Value::Uint(0); 20]),
        };
        let stat_id = self.alloc_insert(stat_value);
        let stat_ptr = Value::Ref(RefTarget::Alloc {
            id: stat_id,
            projection: Vec::new(),
        });
        let ftw_id = self.alloc_insert(Value::Tuple(vec![
            Value::Int(base as i128),
            Value::Int(level as i128),
        ]));
        let ftw_ptr = Value::Ref(RefTarget::Alloc {
            id: ftw_id,
            projection: Vec::new(),
        });
        let result = self.call_sync(
            frames,
            target,
            vec![path_ptr, stat_ptr, Value::Int(tflag), ftw_ptr],
        )?;
        match result {
            Value::Int(v) => Ok(v as i32),
            Value::Uint(v) => Ok(v as i32),
            other => Err(InterpError::type_mismatch(
                format!("builtin {name}"),
                "an integer callback result",
                other.kind_name(),
            )),
        }
    }
}

/// The registry fragment for this family: the libc
/// crate's process, descriptor and dynamic-loading
/// surface, under both the crate-root and the `unix`
/// module spellings.
pub(crate) fn libc_sys_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "libc::sysconf" | "libc::unix::sysconf" => Builtin::LibcSysconf,
        "libc::getuid" | "libc::unix::getuid" => Builtin::LibcGetuid,
        "libc::getgid" | "libc::unix::getgid" => Builtin::LibcGetgid,
        "libc::getpid" | "libc::unix::getpid" => Builtin::LibcGetpid,
        "libc::umask" | "libc::unix::umask" => Builtin::LibcUmask,
        "libc::setrlimit" | "libc::unix::setrlimit" => Builtin::LibcSetrlimit,
        "libc::getrlimit" | "libc::unix::getrlimit" => Builtin::LibcGetrlimit,
        "libc::clearenv" | "libc::unix::clearenv"
        | "libc::unix::linux_like::clearenv" => Builtin::LibcClearenv,
        "libc::prctl" | "libc::unix::prctl"
        | "libc::unix::linux_like::linux_l4re_shared::prctl" => {
            Builtin::LibcPrctl
        }
        "libc::dlopen" | "libc::unix::dlopen" => Builtin::LibcDlopen,
        "libc::dlsym" | "libc::unix::dlsym" => Builtin::LibcDlsym,
        "libc::dlerror" | "libc::unix::dlerror" => Builtin::LibcDlerror,
        "libc::dup" | "libc::unix::dup" => Builtin::LibcDup,
        "libc::dup2" | "libc::unix::dup2" => Builtin::LibcDup2,
        "libc::close" | "libc::unix::close" => Builtin::LibcClose,
        "libc::pipe" | "libc::unix::pipe" => Builtin::LibcPipe,
        "libc::fcntl" | "libc::unix::fcntl" => Builtin::LibcFcntl,
        "libc::open" | "libc::unix::open" | "libc::unix::linux_like::open"
        | "libc::open64" | "libc::unix::open64"
        | "libc::unix::linux_like::open64" => Builtin::LibcOpen,
        "libc::mkdir" | "libc::unix::mkdir" => Builtin::LibcMkdir,
        "libc::dirfd" | "libc::unix::dirfd"
        | "libc::unix::linux_like::dirfd" => Builtin::LibcDirfd,
        "libc::fstatat" | "libc::unix::fstatat"
        | "libc::unix::linux_like::fstatat" | "libc::fstatat64"
        | "libc::unix::fstatat64" | "libc::unix::linux_like::fstatat64" => {
            Builtin::LibcFstatat
        }
        "libc::fstat" | "libc::unix::fstat"
        | "libc::unix::linux_like::fstat" | "libc::fstat64"
        | "libc::unix::fstat64" | "libc::unix::linux_like::fstat64" => {
            Builtin::LibcFstat
        }
        "libc::execve" | "libc::unix::execve" => Builtin::LibcExecve,
        "libc::fork" | "libc::unix::fork" => Builtin::LibcFork,
        "libc::waitpid" | "libc::unix::waitpid" => Builtin::LibcWaitpid,
        _ => return None,
    })
}
