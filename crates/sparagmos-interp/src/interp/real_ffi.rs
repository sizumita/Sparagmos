//! The real FFI call path (phase 3, issue #1164): a body-less
//! foreign declaration the builtin registry does not claim is
//! served by a real call into a host library, through libffi,
//! when the run enables it (`InterpConfig::real_ffi`, the
//! driver's `--real-ffi`). This module is increments P3-2
//! and P3-3 of the phase-3 design: scalar calls resolved
//! from the process global symbol table (P3-2), and named
//! libraries (P3-3) — a declaration naming a library
//! resolves out of a real `dlopen` of that library, and the
//! dynamic-loading leaves in `builtins::libc_sys` serve a
//! guest's own `dlopen` / `dlsym` / `dlerror` over the
//! same machinery. Aggregates and foreign memory (P3-4),
//! variadics (P3-5) and callback trampolines (P3-6) are
//! later increments; a declaration needing one of them
//! fails here with a named error, never with a fabricated
//! answer.
//!
//! The rules the design fixes, and where they live here:
//!
//! * **Registry claims keep precedence** (§3.1): the path is
//!   consulted only after conversion and the run-time name
//!   fallback have both left the call unserved, and it
//!   declines any name the registry claims at all, so a
//!   boundary symbol can never be captured by the real path.
//! * **Lazy resolution** (§3.2): a declaration's symbol is
//!   resolved at its first call and cached for the run; a
//!   program that declares but never calls an absent symbol
//!   still runs. Resolution failure is the standing
//!   unknown-function error, at call time.
//! * **The errno rule** (§3.4): immediately after the real
//!   call returns — before any other host call — the host
//!   errno is read and written into the guest's errno cell
//!   through the same `set_errno` write the descriptor
//!   leaves use, so a guest reading the cell (through std's
//!   `last_os_error`, say) observes the real call's errno.
//!   One rule, at this one site, replacing per-leaf handling
//!   for the real path.
//! * **Never real** (§5): the symbols on
//!   [`real_ffi_refused_symbol`] resolve to their boundary
//!   model or this path's named error, never to the host
//!   symbol, however the run is configured.
//!
//! Pointers are the phase-1 dividend: a guest address is the
//! host virtual address itself, so a pointer argument whose
//! target resolves to an address passes as-is, zero copy,
//! and the callee reads and writes the guest's actual bytes.
//! A pointer whose target has no address (a handle-held form
//! with no byte image) declines with a named error —
//! materialising it is P3-4's work, not a silent copy here.
//!
//! The path serves unix hosts: libffi is linked only there,
//! and on any other platform every call the path claims
//! declines with a named platform error (the declaration
//! still resolves to its boundary model or that error,
//! never to a fabricated answer).

use super::*;
use crate::error::{InterpError, InterpResult};
use crate::value::Value;
#[cfg(unix)]
use crate::value::RefTarget;

/// Whether `symbol` must never be served by a real call,
/// however it is declared (phase-3 design §5, plus the errno
/// cell's accessor). A declaration naming one of these
/// resolves to its boundary model or the named unsupported
/// error [`Interpreter::exec_real_ffi_call`] returns — never
/// to the host symbol:
///
/// * `fork` / `vfork` duplicate the interpreter itself.
/// * The `execve` family and `exit` / `_exit` / `_Exit` /
///   `abort` are process replacement and termination, which
///   belong to the process model (it runs guest destructors
///   and `atexit` handlers and reports to the harness).
/// * `system` / `popen` and `posix_spawn` / `posix_spawnp`
///   are process creation through a shell or a spawn
///   helper — process control, the same side of the
///   boundary as the `execve` family, not library calls a
///   guest links for computation.
/// * `signal` / `sigaction` would reprogram the driver's own
///   dispositions.
/// * `pthread_create` would start a host thread with no
///   interpreter to run the guest body (guest threads are
///   the cooperative scheduler).
/// * The `malloc` family is the allocator boundary (§2 of
///   the design): a host malloc pointer is an address
///   outside every guest region, and a guest `free` of it
///   (or a host `free` of a guest pointer) corrupts one
///   side or the other.
/// * `setjmp` / `longjmp` and their signal-mask variants
///   unwind through the interpreter's own frames.
/// * `dlclose` would unload a library guest function
///   pointers may still name (§3.2).
/// * `__errno_location` hands out the errno cell's address:
///   the guest cell is the boundary translation for errno
///   (§3.4), and the host TLS cell's address is not storage
///   the guest memory model can dereference.
pub(crate) fn real_ffi_refused_symbol(symbol: &str) -> bool {
    matches!(
        symbol,
        "fork"
            | "vfork"
            | "execve"
            | "execv"
            | "execvp"
            | "execvpe"
            | "execl"
            | "execlp"
            | "execle"
            | "system"
            | "popen"
            | "posix_spawn"
            | "posix_spawnp"
            | "exit"
            | "_exit"
            | "_Exit"
            | "abort"
            | "signal"
            | "sigaction"
            | "pthread_create"
            | "malloc"
            | "calloc"
            | "realloc"
            | "reallocarray"
            | "free"
            | "posix_memalign"
            | "aligned_alloc"
            | "memalign"
            | "valloc"
            | "pvalloc"
            | "setjmp"
            | "_setjmp"
            | "longjmp"
            | "_longjmp"
            | "sigsetjmp"
            | "siglongjmp"
            | "dlclose"
            | "__errno_location"
    )
}

/// The libffi type of a scalar type of the recorded
/// signature, or `None` for a shape increment P3-2 does not
/// serve: aggregates and tuples (P3-4), function pointers
/// (P3-6), 128-bit integers and the `f16` / `f128` floats
/// (libffi has no scalar type for them), and fat-pointer
/// pointees (a slice, `str` or `dyn` pointee makes the
/// pointer itself two words, not one scalar).
#[cfg(unix)]
fn ffi_type_of(ty: &Ty) -> Option<libffi::middle::Type> {
    use libffi::middle::Type;
    Some(match ty {
        Ty::Unit => Type::void(),
        Ty::Bool => Type::u8(),
        Ty::Int(IntTy::I8) => Type::i8(),
        Ty::Int(IntTy::I16) => Type::i16(),
        Ty::Int(IntTy::I32) => Type::i32(),
        Ty::Int(IntTy::I64) => Type::i64(),
        Ty::Int(IntTy::Isize) => Type::isize(),
        Ty::Int(IntTy::I128) => return None,
        Ty::Uint(UintTy::U8) => Type::u8(),
        Ty::Uint(UintTy::U16) => Type::u16(),
        Ty::Uint(UintTy::U32) => Type::u32(),
        Ty::Uint(UintTy::U64) => Type::u64(),
        Ty::Uint(UintTy::Usize) => Type::usize(),
        Ty::Uint(UintTy::U128) => return None,
        Ty::Float(FloatTy::F32) => Type::f32(),
        Ty::Float(FloatTy::F64) => Type::f64(),
        Ty::Float(_) => return None,
        Ty::Ref(pointee) => match &**pointee {
            // A function pointer argument is a callback
            // (P3-6); a fat pointee makes this pointer a
            // two-word value, not a scalar.
            Ty::FnPtr | Ty::Slice(_) | Ty::Str | Ty::Dynamic(_) => return None,
            _ => Type::pointer(),
        },
        _ => return None,
    })
}

/// One argument's storage slot for the libffi call: the
/// value in exactly the shape its `ffi_type` names, held in
/// a vector whose addresses the call's argument array points
/// into (the vector is not mutated after the array is built,
/// so the addresses are stable for the call's duration).
#[cfg(unix)]
enum FfiSlot {
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    F32(f32),
    F64(f64),
    Ptr(*mut std::ffi::c_void),
}

#[cfg(unix)]
impl FfiSlot {
    fn as_arg(&self) -> libffi::middle::Arg<'_> {
        use libffi::middle::arg;
        match self {
            FfiSlot::I8(v) => arg(v),
            FfiSlot::I16(v) => arg(v),
            FfiSlot::I32(v) => arg(v),
            FfiSlot::I64(v) => arg(v),
            FfiSlot::U8(v) => arg(v),
            FfiSlot::U16(v) => arg(v),
            FfiSlot::U32(v) => arg(v),
            FfiSlot::U64(v) => arg(v),
            FfiSlot::F32(v) => arg(v),
            FfiSlot::F64(v) => arg(v),
            FfiSlot::Ptr(v) => arg(v),
        }
    }
}

/// The host process's current errno, read before any other
/// host call can overwrite it (the read half of the errno
/// rule, §3.4). Only reached after a symbol resolved, which
/// only the unix resolution below does.
#[cfg(unix)]
fn host_errno() -> i32 {
    unsafe { *libc::__errno_location() }
}

/// Resolve `symbol` in the process's global symbol table
/// (the `dlsym(RTLD_DEFAULT)` of the design's §3.2: libc,
/// libm and anything already loaded into the driver
/// process). `None` when the symbol is absent.
#[cfg(unix)]
fn global_symbol(symbol: &str) -> Option<usize> {
    let c_name = std::ffi::CString::new(symbol).ok()?;
    let addr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c_name.as_ptr()) };
    if addr.is_null() {
        None
    } else {
        Some(addr as usize)
    }
}

#[cfg(not(unix))]
fn global_symbol(_symbol: &str) -> Option<usize> {
    None
}

/// The dynamic linker's current error text, read (and so
/// cleared) immediately after a failed host `dlopen` /
/// `dlsym`: the text a later guest `dlerror` answers.
/// Only reached on unix, the only platform with the
/// loader calls below.
#[cfg(unix)]
fn host_dlerror_string() -> String {
    let ptr = unsafe { libc::dlerror() };
    if ptr.is_null() {
        "unknown dynamic linking error".to_string()
    } else {
        unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

/// A real host `dlopen` of `path` with the given flag
/// word: the host handle on success, the linker's error
/// text on failure. The handle is deliberately never
/// closed (the design's `dlclose` disposition, §3.2):
/// guest function pointers into the library must outlive
/// any single call, so libraries stay loaded for the
/// run's duration.
#[cfg(unix)]
fn host_dlopen(path: &str, flags: i32) -> Result<usize, String> {
    let c_path = std::ffi::CString::new(path)
        .map_err(|_| format!("dlopen: the path {path:?} contains a NUL byte"))?;
    let handle = unsafe { libc::dlopen(c_path.as_ptr(), flags) };
    if handle.is_null() {
        Err(host_dlerror_string())
    } else {
        Ok(handle as usize)
    }
}

#[cfg(not(unix))]
fn host_dlopen(_path: &str, _flags: i32) -> Result<usize, String> {
    Err("dlopen is not available on this platform".to_string())
}

/// The flag word a declaration-driven library load
/// uses: resolve everything now (`RTLD_NOW`, so a
/// library that cannot fully load fails at the load,
/// not midway through a call), and keep its symbols
/// local to it (`RTLD_LOCAL`: a declaration's library
/// is its own namespace, not the program's global one).
#[cfg(unix)]
fn load_flags() -> i32 {
    libc::RTLD_NOW | libc::RTLD_LOCAL
}

#[cfg(not(unix))]
fn load_flags() -> i32 {
    0
}

/// A real host `dlsym` on a handle [`host_dlopen`]
/// returned: the symbol's address, or the linker's error
/// text. Follows the `dlsym` error protocol (clear the
/// pending error first, then read it after the call), so
/// a symbol whose value is legitimately null is not
/// mistaken for a failure by a stale error.
#[cfg(unix)]
fn host_dlsym(handle: usize, symbol: &str) -> Result<usize, String> {
    let c_name = std::ffi::CString::new(symbol)
        .map_err(|_| format!("dlsym: the symbol {symbol:?} contains a NUL byte"))?;
    unsafe { libc::dlerror() };
    let addr = unsafe {
        libc::dlsym(handle as *mut std::ffi::c_void, c_name.as_ptr())
    };
    if addr.is_null() {
        Err(host_dlerror_string())
    } else {
        Ok(addr as usize)
    }
}

#[cfg(not(unix))]
fn host_dlsym(_handle: usize, _symbol: &str) -> Result<usize, String> {
    Err("dlsym is not available on this platform".to_string())
}

/// The file names to try for a declaration's recorded
/// library name (`#[link(name = "m")]` records `m`, not a
/// file name): the name itself first (it may already be a
/// path or a full file name), then the conventional
/// `lib<name>.so`, then the versioned shared objects the
/// loader directories hold (`lib<name>.so.6` and kin —
/// the unversioned `lib<name>.so` on a glibc host is a
/// linker script the loader cannot open, so the
/// versioned files are the ones that actually load).
/// Candidates are tried in order; the first that opens
/// is the library.
fn library_file_candidates(name: &str) -> Vec<String> {
    if name.contains('/') || name.contains(".so") {
        return vec![name.to_string()];
    }
    let mut out = vec![name.to_string(), format!("lib{name}.so")];
    let prefix = format!("lib{name}.so.");
    let mut versioned: Vec<String> = Vec::new();
    for dir in [
        "/usr/lib/x86_64-linux-gnu",
        "/lib/x86_64-linux-gnu",
        "/usr/local/lib",
        "/usr/lib",
        "/lib",
    ] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            if file_name.starts_with(&prefix) {
                versioned.push(entry.path().to_string_lossy().into_owned());
            }
        }
    }
    versioned.sort();
    versioned.dedup();
    out.extend(versioned);
    out
}

impl<'a> Interpreter<'a> {
    /// Serve a body-less call to `func` by a real FFI call,
    /// when the run enables the real path and the call is
    /// one it serves. `None` declines the call to the
    /// standing dispatch (a body, or the unknown-function
    /// error): the path is off, a body serves the name, no
    /// declaration is recorded for it, or the builtin
    /// registry claims the name (claims keep precedence,
    /// §3.1). `Some(Err(_))` is a call the path claims but
    /// cannot serve — a named shape of a later increment, a
    /// boundary symbol, an absent host symbol — reported as
    /// its own error rather than falling through to a
    /// different verdict.
    pub(crate) fn exec_real_ffi_call(
        &mut self,
        frames: &mut Vec<Frame>,
        func: &str,
        arg_values: &[Value],
    ) -> Option<InterpResult<Value>> {
        if !self.config.real_ffi {
            return None;
        }
        if self.serving_body(func).is_some() {
            return None;
        }
        // The record is cloned out of the program table:
        // the call itself needs `&mut self` (the errno
        // write), which a borrow of the table cannot span.
        let decl = self.program.foreign_decls.get(func)?.clone();
        // Registry claims keep precedence: a name the
        // registry claims at all is the registry's, even
        // when the run-time name fallback declined to serve
        // it (its models need conversion context the call
        // does not carry). The real path never captures a
        // claimed name.
        let canonical = crate::builtins::canonical_name(func);
        if crate::builtins::lookup_qualified(&canonical).is_some()
            || crate::builtins::foreign_helper_lookup(&canonical).is_some()
        {
            return None;
        }
        Some(self.exec_real_ffi_decl(frames, func, &decl, arg_values))
    }

    /// The real call for one recorded declaration, once
    /// [`Self::exec_real_ffi_call`] has established that the
    /// path claims it: eligibility, resolution (the process
    /// global table, or the declaration's named library,
    /// loaded real), the libffi call, the errno rule, and
    /// the return value's shape.
    fn exec_real_ffi_decl(
        &mut self,
        frames: &mut Vec<Frame>,
        func: &str,
        decl: &crate::ir::ForeignDecl,
        arg_values: &[Value],
    ) -> InterpResult<Value> {
        let symbol = decl.symbol.as_str();
        if real_ffi_refused_symbol(symbol) {
            return Err(InterpError::UnsupportedTerminator {
                kind: format!(
                    "real FFI call to {symbol}: the symbol is on the phase-3 \
                     boundary (never real: process, signal, allocator and \
                     errno-cell surface); it resolves to its boundary model \
                     or this error, never to the host symbol"
                ),
            });
        }
        self.ffi_invoke(frames, func, decl, arg_values)
    }

    /// Serve a call through a host function address the
    /// run has resolved out of a named library (a guest
    /// `dlsym` answer, or a declaration's library symbol
    /// reified as a value), when the run enables the real
    /// path. `None` declines to the standing dispatch: the
    /// path is off, or the address is not one this run
    /// resolved (a guest body address, a forged word).
    /// `Some(Err(_))` is an address the path issued but
    /// cannot call — the symbol is on the boundary, or no
    /// declaration records its signature.
    pub(crate) fn exec_real_ffi_address_call(
        &mut self,
        frames: &mut Vec<Frame>,
        addr: u64,
        arg_values: &[Value],
    ) -> Option<InterpResult<Value>> {
        if !self.config.real_ffi {
            return None;
        }
        let symbol = self
            .ffi_host_fns
            .borrow()
            .get(&(addr as usize))
            .cloned()?;
        Some(self.exec_real_ffi_host_fn(frames, &symbol, addr as usize, arg_values))
    }

    /// The real call for one resolved host function, once
    /// its address is known to be this run's: the boundary
    /// check, the signature (the declaration inventory's
    /// record of the symbol — a `dlsym` result has no
    /// other honest source, design section 3.2), then the
    /// shared call.
    fn exec_real_ffi_host_fn(
        &mut self,
        frames: &mut Vec<Frame>,
        symbol: &str,
        addr: usize,
        arg_values: &[Value],
    ) -> InterpResult<Value> {
        if real_ffi_refused_symbol(symbol) {
            return Err(InterpError::UnsupportedTerminator {
                kind: format!(
                    "real FFI call to {symbol}: the symbol is on the phase-3 \
                     boundary (never real: process, signal, allocator and \
                     errno-cell surface); it resolves to its boundary model \
                     or this error, never to the host symbol"
                ),
            });
        }
        let sig = self
            .program
            .foreign_decls
            .values()
            .find(|decl| {
                decl.symbol.split('@').next().unwrap_or(&decl.symbol) == symbol
            })
            .map(|decl| decl.sig.clone())
            .ok_or_else(|| InterpError::UnsupportedTerminator {
                kind: format!(
                    "real FFI call to {symbol} through a resolved host \
                     address: no declaration of {symbol} is recorded in \
                     the program, and a dlsym result carries no signature \
                     of its own (phase-3 design, section 3.2); the address \
                     is an identity and comparison value only"
                ),
            })?;
        self.ffi_invoke_resolved(frames, symbol, &sig, addr, arg_values)
    }

    /// The shared call for a resolved host function,
    /// once its signature is known: the signature check
    /// and the libffi call itself. Unix only — the real
    /// path serves unix hosts, where libffi is linked.
    #[cfg(unix)]
    fn ffi_invoke_resolved(
        &mut self,
        frames: &mut Vec<Frame>,
        symbol: &str,
        sig: &crate::ir::ForeignSig,
        addr: usize,
        arg_values: &[Value],
    ) -> InterpResult<Value> {
        let (arg_types, ret_type) =
            self.check_real_ffi_sig(symbol, sig, arg_values)?;
        self.exec_real_ffi_resolved(
            frames, symbol, sig, addr, arg_types, ret_type, arg_values,
        )
    }

    /// The resolved call on a platform the real path
    /// does not serve: declines with the named platform
    /// error, as [`Self::ffi_invoke`] does.
    #[cfg(not(unix))]
    fn ffi_invoke_resolved(
        &mut self,
        _frames: &mut Vec<Frame>,
        symbol: &str,
        _sig: &crate::ir::ForeignSig,
        _addr: usize,
        _arg_values: &[Value],
    ) -> InterpResult<Value> {
        Err(InterpError::UnsupportedTerminator {
            kind: format!(
                "real FFI call to {symbol}: the real FFI path is not \
                 available on this platform (it serves unix hosts, \
                 where libffi is linked); the declaration resolves \
                 to its boundary model or this error, never to the \
                 host symbol"
            ),
        })
    }

    /// Resolve `symbol` out of the library a declaration
    /// names, loading the library real on first use: the
    /// recorded name is tried as file-name candidates
    /// (see [`library_file_candidates`]), the library
    /// loads once per run, and the symbol's address is
    /// cached and registered as a host function, so a
    /// call through the address (the declaration reified
    /// as a value) reaches the same call as the direct
    /// one. `None` when the library does not load or the
    /// symbol is absent — the caller reports the standing
    /// unknown-function error, the design's lazy
    /// resolution failure.
    #[cfg(unix)]
    fn ffi_named_symbol(&self, library: &str, symbol: &str) -> Option<usize> {
        let key = format!("{library}\0{symbol}");
        if let Some(addr) = self.ffi_lib_symbols.borrow().get(&key).copied() {
            return Some(addr);
        }
        let cached_handle = self.ffi_named_libs.borrow().get(library).copied();
        let handle = match cached_handle {
            Some(handle) => handle,
            None => {
                let mut loaded = None;
                for candidate in library_file_candidates(library) {
                    if let Ok(handle) = host_dlopen(&candidate, load_flags()) {
                        loaded = Some(handle);
                        break;
                    }
                }
                let handle = loaded?;
                self.ffi_named_libs
                    .borrow_mut()
                    .insert(library.to_string(), handle);
                handle
            }
        };
        let addr = host_dlsym(handle, symbol).ok()?;
        self.ffi_lib_symbols.borrow_mut().insert(key, addr);
        self.ffi_host_fns
            .borrow_mut()
            .insert(addr, symbol.to_string());
        Some(addr)
    }

    /// Whether `addr` is a host function address this
    /// run has resolved out of a named library (see the
    /// `ffi_host_fns` field): the transmute reconstruction
    /// consults it so a bit pattern carrying a host
    /// function's address rebuilds as the function value
    /// it denotes, exactly as a guest code address does
    /// through `exposed_callable`.
    pub(crate) fn is_host_fn_addr(&self, addr: u64) -> bool {
        self.ffi_host_fns.borrow().contains_key(&(addr as usize))
    }

    /// Whether the run enables the real FFI path: the
    /// dynamic-loading leaves consult it for their named
    /// path — the modelled answers are the flag-off
    /// behaviour, bit-identical.
    pub(crate) fn real_ffi_enabled(&self) -> bool {
        self.config.real_ffi
    }

    /// A real `dlopen` for the dynamic-loading leaf (see
    /// `exec_libc_dlopen` in `builtins::libc_sys`): the
    /// guest handle value's allocation id on success, its
    /// host handle recorded in the handle table; on
    /// failure `None`, with the linker's error text
    /// recorded for the `dlerror` leaf.
    pub(crate) fn real_dlopen(&self, path: &str, flags: i32) -> Option<u64> {
        match host_dlopen(path, flags) {
            Ok(handle) => {
                let id = self.alloc_insert(Value::Bytes(vec![0; 8]));
                self.ffi_libraries.borrow_mut().insert(id, handle);
                Some(id)
            }
            Err(text) => {
                self.record_dlerror(text);
                None
            }
        }
    }

    /// The host library handle a guest handle value
    /// denotes, when the value is one [`Self::real_dlopen`]
    /// issued this run.
    pub(crate) fn real_library_handle(&self, value: &Value) -> Option<usize> {
        match value {
            Value::Ref(RefTarget::Alloc { id, .. }) => {
                self.ffi_libraries.borrow().get(id).copied()
            }
            _ => None,
        }
    }

    /// A real `dlsym` on a host library handle, for the
    /// dynamic-loading leaf: the symbol's address,
    /// registered as a host function so a call through it
    /// reaches [`Self::exec_real_ffi_address_call`]. The
    /// never-real set applies here exactly as on the
    /// direct path: a refused symbol answers as a failed
    /// lookup (with the reason recorded for `dlerror`),
    /// never as a callable host address.
    pub(crate) fn real_dlsym(&self, handle: usize, symbol: &str) -> Option<usize> {
        if real_ffi_refused_symbol(symbol) {
            self.record_dlerror(format!(
                "dlsym: the symbol {symbol} is on the phase-3 boundary \
                 (never real: process, signal, allocator and errno-cell \
                 surface) and is not served out of a named library either"
            ));
            return None;
        }
        match host_dlsym(handle, symbol) {
            Ok(addr) => {
                self.ffi_host_fns
                    .borrow_mut()
                    .insert(addr, symbol.to_string());
                Some(addr)
            }
            Err(text) => {
                self.record_dlerror(text);
                None
            }
        }
    }

    /// A real `dlsym` in the process global table, for a
    /// guest `dlsym` in the global namespace (a
    /// main-program lookup's fall-through, or a handle
    /// denoting `RTLD_NEXT`): the same registration and
    /// the same never-real refusal as
    /// [`Self::real_dlsym`], resolved in the one namespace
    /// the global table is.
    pub(crate) fn real_dlsym_global(&self, symbol: &str) -> Option<usize> {
        if real_ffi_refused_symbol(symbol) {
            self.record_dlerror(format!(
                "dlsym: the symbol {symbol} is on the phase-3 boundary \
                 (never real: process, signal, allocator and errno-cell \
                 surface) and is not served out of the global table either"
            ));
            return None;
        }
        match global_symbol(symbol) {
            Some(addr) => {
                self.ffi_host_fns
                    .borrow_mut()
                    .insert(addr, symbol.to_string());
                Some(addr)
            }
            None => {
                self.record_dlerror(format!(
                    "dlsym: the symbol {symbol} is not in the process \
                     global symbol table"
                ));
                None
            }
        }
    }

    /// Record the dynamic linker's error text for the
    /// guest's `dlerror` leaf (see the `ffi_dlerror`
    /// field): a later error replaces an unread earlier
    /// one, the native queue of one.
    pub(crate) fn record_dlerror(&self, text: String) {
        *self.ffi_dlerror.borrow_mut() = Some(text);
    }

    /// Take the recorded `dlerror` text, clearing it:
    /// the native `dlerror` answers a pending error once.
    pub(crate) fn take_dlerror(&self) -> Option<String> {
        self.ffi_dlerror.borrow_mut().take()
    }

    /// The eligibility of one recorded signature for the
    /// scalar path, shared by the declaration call and
    /// the host-address call: variadics are a later
    /// increment, only the C and system ABIs are served,
    /// the arity must match the record, and every type
    /// must have a scalar libffi type. Returns the
    /// libffi types the call is prepared from.
    #[cfg(unix)]
    fn check_real_ffi_sig(
        &self,
        symbol: &str,
        sig: &crate::ir::ForeignSig,
        arg_values: &[Value],
    ) -> InterpResult<(
        Vec<libffi::middle::Type>,
        libffi::middle::Type,
    )> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        if sig.c_variadic {
            return Err(named(format!(
                "real FFI call to {symbol}: variadic calls are phase 3, \
                 increment P3-5"
            )));
        }
        if sig.abi != "C" && sig.abi != "system" {
            return Err(named(format!(
                "real FFI call to {symbol}: ABI \"{}\" is not served; \
                 the real path serves the C ABI",
                sig.abi
            )));
        }
        if arg_values.len() != sig.inputs.len() {
            return Err(InterpError::type_mismatch(
                format!("real FFI call to {symbol}"),
                format!("{} arguments", sig.inputs.len()),
                format!("{} arguments", arg_values.len()),
            ));
        }
        let mut arg_types = Vec::with_capacity(sig.inputs.len());
        for ty in &sig.inputs {
            arg_types.push(ffi_type_of(ty).ok_or_else(|| {
                named(format!(
                    "real FFI call to {symbol}: argument type {ty:?} is \
                     not a scalar the real path serves (phase 3, \
                     increments P3-4/P3-6)"
                ))
            })?);
        }
        let ret_ty = &sig.output;
        let ret_type = ffi_type_of(ret_ty).ok_or_else(|| {
            named(format!(
                "real FFI call to {symbol}: return type {ret_ty:?} is \
                 not a scalar the real path serves (phase 3, \
                 increments P3-4/P3-6)"
            ))
        })?;
        Ok((arg_types, ret_type))
    }

    /// The invocation itself, reached once
    /// [`Self::exec_real_ffi_decl`] has established that the
    /// path claims the call: the signature's libffi types,
    /// lazy resolution, marshalling, the call, the errno
    /// rule and the return value's shape. Unix only — the
    /// real path serves unix hosts, where libffi is linked.
    #[cfg(unix)]
    fn ffi_invoke(
        &mut self,
        frames: &mut Vec<Frame>,
        func: &str,
        decl: &crate::ir::ForeignDecl,
        arg_values: &[Value],
    ) -> InterpResult<Value> {
        let symbol = decl.symbol.as_str();
        let sig = &decl.sig;
        let (arg_types, ret_type) =
            self.check_real_ffi_sig(symbol, sig, arg_values)?;
        // Resolution, lazy and cached (section 3.2 of the
        // design): the recorded symbol may carry a version
        // suffix (`nftw@GLIBC_2.2.5`); a library answers
        // the plain name with its default version.
        let plain_symbol = symbol.split('@').next().unwrap_or(symbol);
        let addr = if let Some(library) = &decl.link_library {
            // A declaration naming a library resolves out
            // of that library, really loaded (increment
            // P3-3): the same lazy, cached resolution as
            // the global table, one namespace per library.
            self.ffi_named_symbol(library, plain_symbol)
                .ok_or_else(|| InterpError::UnknownFunction {
                    name: func.to_string(),
                })?
        } else {
            let cached = self.ffi_symbols.borrow().get(plain_symbol).copied();
            match cached {
                Some(addr) => addr,
                None => {
                    let addr = global_symbol(plain_symbol).ok_or_else(|| {
                        InterpError::UnknownFunction {
                            name: func.to_string(),
                        }
                    })?;
                    self.ffi_symbols
                        .borrow_mut()
                        .insert(plain_symbol.to_string(), addr);
                    addr
                }
            }
        };
        self.exec_real_ffi_resolved(
            frames, symbol, sig, addr, arg_types, ret_type, arg_values,
        )
    }

    /// The libffi call itself, once the symbol is
    /// resolved and the signature checked: marshal the
    /// arguments into their slots, call, apply the errno
    /// rule, and shape the return value.
    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    fn exec_real_ffi_resolved(
        &mut self,
        frames: &mut Vec<Frame>,
        symbol: &str,
        sig: &crate::ir::ForeignSig,
        addr: usize,
        arg_types: Vec<libffi::middle::Type>,
        ret_type: libffi::middle::Type,
        arg_values: &[Value],
    ) -> InterpResult<Value> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        // Marshal the arguments into their slots.
        let mut slots: Vec<FfiSlot> = Vec::with_capacity(arg_values.len());
        for (i, (ty, value)) in sig.inputs.iter().zip(arg_values.iter()).enumerate() {
            slots.push(self.ffi_slot(frames, symbol, i, ty, value)?);
        }
        let args: Vec<libffi::middle::Arg> =
            slots.iter().map(FfiSlot::as_arg).collect();
        let cif = libffi::middle::Cif::try_new(arg_types, ret_type).map_err(|_| {
            named(format!(
                "real FFI call to {symbol}: libffi declined the \
                 recorded signature"
            ))
        })?;
        // The call. The return buffer is sized for the
        // widest scalar served (eight bytes) with a second
        // word of slack; libffi writes the return per its
        // type into its head.
        let mut retbuf = [0u64; 2];
        unsafe {
            cif.call_return_into(
                libffi::middle::CodePtr(addr as *mut std::ffi::c_void),
                &args,
                libffi::middle::Ret::new(&mut retbuf),
            );
        }
        // The errno rule (design section 3.4): read the
        // host errno before anything else can overwrite
        // it, and record it in the guest's errno cell —
        // after every real call, not only failing ones, so
        // the cell holds the real call's errno state
        // exactly as a native run's thread-local cell
        // would.
        let errno = host_errno();
        self.set_errno(frames, errno)?;
        ffi_return_value(&sig.output, retbuf)
    }

    /// The invocation on a platform the real path does not
    /// serve: libffi is linked only on unix, so a call the
    /// path has claimed declines with this named platform
    /// error — the declaration resolves to its boundary
    /// model or this error, never to the host symbol.
    #[cfg(not(unix))]
    fn ffi_invoke(
        &mut self,
        _frames: &mut Vec<Frame>,
        _func: &str,
        decl: &crate::ir::ForeignDecl,
        _arg_values: &[Value],
    ) -> InterpResult<Value> {
        Err(InterpError::UnsupportedTerminator {
            kind: format!(
                "real FFI call to {}: the real FFI path is not \
                 available on this platform (it serves unix hosts, \
                 where libffi is linked); the declaration resolves \
                 to its boundary model or this error, never to the \
                 host symbol",
                decl.symbol
            ),
        })
    }

    /// One argument's slot: the guest value in the shape
    /// its declared type's libffi type reads. Integers and
    /// floats convert from the value's scalar forms (the
    /// signed and unsigned forms are interchangeable here:
    /// the bits are the argument, the declared type gives
    /// them their width); a pointer resolves to its raw
    /// address through the address machinery — the guest
    /// address is the host address, so the callee sees the
    /// guest's actual bytes.
    #[cfg(unix)]
    fn ffi_slot(
        &self,
        frames: &[Frame],
        symbol: &str,
        index: usize,
        ty: &Ty,
        value: &Value,
    ) -> InterpResult<FfiSlot> {
        let mismatch = |expected: &str, found: &Value| {
            InterpError::type_mismatch(
                format!("real FFI call to {symbol}, argument {index}"),
                expected,
                found.kind_name(),
            )
        };
        Ok(match (ty, value) {
            (Ty::Bool, Value::Bool(b)) => FfiSlot::U8(u8::from(*b)),
            (Ty::Int(IntTy::I8), v) => FfiSlot::I8(int_bits(v).ok_or_else(|| mismatch("an integer", v))? as i8),
            (Ty::Int(IntTy::I16), v) => FfiSlot::I16(int_bits(v).ok_or_else(|| mismatch("an integer", v))? as i16),
            (Ty::Int(IntTy::I32), v) => FfiSlot::I32(int_bits(v).ok_or_else(|| mismatch("an integer", v))? as i32),
            (Ty::Int(IntTy::I64) | Ty::Int(IntTy::Isize), v) => {
                FfiSlot::I64(int_bits(v).ok_or_else(|| mismatch("an integer", v))? as i64)
            }
            (Ty::Uint(UintTy::U8), v) => FfiSlot::U8(uint_bits(v).ok_or_else(|| mismatch("an integer", v))? as u8),
            (Ty::Uint(UintTy::U16), v) => FfiSlot::U16(uint_bits(v).ok_or_else(|| mismatch("an integer", v))? as u16),
            (Ty::Uint(UintTy::U32), v) => FfiSlot::U32(uint_bits(v).ok_or_else(|| mismatch("an integer", v))? as u32),
            (Ty::Uint(UintTy::U64) | Ty::Uint(UintTy::Usize), v) => {
                FfiSlot::U64(uint_bits(v).ok_or_else(|| mismatch("an integer", v))? as u64)
            }
            (Ty::Float(FloatTy::F32), Value::Float(f)) => FfiSlot::F32(*f as f32),
            (Ty::Float(FloatTy::F64), Value::Float(f)) => FfiSlot::F64(*f),
            (Ty::Ref(pointee), v) => {
                let addr = self.ffi_pointer(frames, symbol, index, pointee, v)?;
                FfiSlot::Ptr(addr as *mut std::ffi::c_void)
            }
            _ => return Err(mismatch("a scalar argument value", value)),
        })
    }

    /// The raw address a pointer argument denotes: null is
    /// 0, an address-class pointer is itself, and any other
    /// reference resolves through the address machinery
    /// against its declared pointee type. A target with no
    /// address — a handle-held form's interior, a detached
    /// value root — is the materialisation case (P3-4) and
    /// fails with a named error; a function pointer value
    /// is a callback (P3-6).
    #[cfg(unix)]
    fn ffi_pointer(
        &self,
        frames: &[Frame],
        symbol: &str,
        index: usize,
        pointee: &Ty,
        value: &Value,
    ) -> InterpResult<u64> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        match value {
            Value::Ref(RefTarget::Null) => Ok(0),
            Value::Ref(target) => self
                .target_address(frames, target, Some(pointee))
                .ok_or_else(|| {
                    named(format!(
                        "real FFI call to {symbol}: argument {index} \
                         denotes storage with no host address (a \
                         handle-held form); materialising it is phase 3, \
                         increment P3-4"
                    ))
                }),
            Value::Int(v) => Ok(*v as u64),
            Value::Uint(v) => Ok(*v as u64),
            Value::FnPtr(_) => Err(named(format!(
                "real FFI call to {symbol}: argument {index} is a \
                 function pointer; callback trampolines are phase 3, \
                 increment P3-6"
            ))),
            other => Err(InterpError::type_mismatch(
                format!("real FFI call to {symbol}, argument {index}"),
                "a pointer",
                other.kind_name(),
            )),
        }
    }
}

/// The signed scalar bits of an integer argument value:
/// either integer form carries them (the declared type
/// gives the width at the slot).
#[cfg(unix)]
fn int_bits(value: &Value) -> Option<i128> {
    match value {
        Value::Int(v) => Some(*v),
        Value::Uint(v) => Some(*v as i128),
        _ => None,
    }
}

/// The unsigned scalar bits of an integer argument value
/// (see [`int_bits`]).
#[cfg(unix)]
fn uint_bits(value: &Value) -> Option<u128> {
    match value {
        Value::Uint(v) => Some(*v),
        Value::Int(v) => Some(*v as u128),
        _ => None,
    }
}

/// The guest value of a real call's return, read from the
/// libffi return buffer per the declared return type:
/// integers are read at their width and extended the way
/// the type's signedness prescribes (the buffer's upper
/// bits are the register's, not the value's), a pointer is
/// null or an address-class reference (foreign-extent
/// registration is P3-4; the address itself is already the
/// host address the guest's later accesses resolve).
#[cfg(unix)]
fn ffi_return_value(ty: &Ty, retbuf: [u64; 2]) -> InterpResult<Value> {
    let word = retbuf[0];
    Ok(match ty {
        Ty::Unit => Value::Unit,
        Ty::Bool => Value::Bool(word as u8 != 0),
        Ty::Int(IntTy::I8) => Value::Int(i128::from(word as u8 as i8)),
        Ty::Int(IntTy::I16) => Value::Int(i128::from(word as u16 as i16)),
        Ty::Int(IntTy::I32) => Value::Int(i128::from(word as u32 as i32)),
        Ty::Int(IntTy::I64) | Ty::Int(IntTy::Isize) => {
            Value::Int(i128::from(word as i64))
        }
        Ty::Uint(UintTy::U8) => Value::Uint(u128::from(word as u8)),
        Ty::Uint(UintTy::U16) => Value::Uint(u128::from(word as u16)),
        Ty::Uint(UintTy::U32) => Value::Uint(u128::from(word as u32)),
        Ty::Uint(UintTy::U64) | Ty::Uint(UintTy::Usize) => {
            Value::Uint(u128::from(word))
        }
        Ty::Float(FloatTy::F32) => {
            Value::Float(f64::from(f32::from_bits(word as u32)))
        }
        Ty::Float(FloatTy::F64) => Value::Float(f64::from_bits(word)),
        Ty::Ref(_) => {
            if word == 0 {
                Value::Ref(RefTarget::Null)
            } else {
                Value::Ref(RefTarget::Address(word))
            }
        }
        _ => {
            return Err(InterpError::UnsupportedTerminator {
                kind: format!(
                    "real FFI call: return type {ty:?} is not a scalar \
                     the global-table path serves"
                ),
            })
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_symbols_cover_the_never_real_list() {
        for symbol in [
            "fork",
            "vfork",
            "execve",
            "execvp",
            "execlp",
            "system",
            "popen",
            "posix_spawn",
            "posix_spawnp",
            "exit",
            "_exit",
            "abort",
            "signal",
            "sigaction",
            "pthread_create",
            "malloc",
            "calloc",
            "realloc",
            "free",
            "posix_memalign",
            "setjmp",
            "longjmp",
            "sigsetjmp",
            "siglongjmp",
            "dlclose",
            "__errno_location",
        ] {
            assert!(real_ffi_refused_symbol(symbol), "{symbol} must be refused");
        }
        for symbol in ["cos", "abs", "labs", "strcpy", "toupper", "pow", "strlen", "dlopen"] {
            assert!(!real_ffi_refused_symbol(symbol), "{symbol} must not be refused");
        }
    }

    #[test]
    fn library_candidates_try_the_name_then_the_conventional_files() {
        // A name that is already a path or a file name is
        // the only candidate.
        assert_eq!(
            library_file_candidates("libm.so.6"),
            vec!["libm.so.6".to_string()]
        );
        assert_eq!(
            library_file_candidates("some/dir/libx.so"),
            vec!["some/dir/libx.so".to_string()]
        );
        // A bare link name (`#[link(name = "m")]`) tries
        // the name, then `lib<name>.so`, then any
        // versioned files the loader directories hold.
        let candidates = library_file_candidates("m");
        assert_eq!(candidates[0], "m");
        assert_eq!(candidates[1], "libm.so");
        for candidate in &candidates[2..] {
            assert!(
                candidate.ends_with(".so.6")
                    || candidate.contains("libm.so."),
                "unexpected candidate {candidate}"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn ffi_types_cover_scalars_and_decline_the_rest() {
        assert!(ffi_type_of(&Ty::i32()).is_some());
        assert!(ffi_type_of(&Ty::Uint(UintTy::Usize)).is_some());
        assert!(ffi_type_of(&Ty::Float(FloatTy::F64)).is_some());
        assert!(ffi_type_of(&Ty::Ref(Box::new(Ty::Uint(UintTy::U8)))).is_some());
        assert!(ffi_type_of(&Ty::Unit).is_some());
        // Aggregates, 128-bit scalars, function pointers and
        // fat pointers are later increments' shapes.
        assert!(ffi_type_of(&Ty::Int(IntTy::I128)).is_none());
        assert!(ffi_type_of(&Ty::Float(FloatTy::F128)).is_none());
        assert!(ffi_type_of(&Ty::Tuple(vec![Ty::i32(), Ty::i32()])).is_none());
        assert!(ffi_type_of(&Ty::FnPtr).is_none());
        assert!(ffi_type_of(&Ty::Ref(Box::new(Ty::FnPtr))).is_none());
        assert!(ffi_type_of(&Ty::Ref(Box::new(Ty::Slice(Box::new(Ty::Uint(
            UintTy::U8
        )))))).is_none());
    }

    #[test]
    #[cfg(unix)]
    fn return_values_read_at_their_width() {
        // A -1 in an i8 return occupies the low byte; the
        // register's upper bits are not the value.
        let buf = [u64::from(u32::MAX), 0];
        assert_eq!(
            ffi_return_value(&Ty::Int(IntTy::I8), buf).unwrap(),
            Value::Int(-1)
        );
        assert_eq!(
            ffi_return_value(&Ty::Uint(UintTy::U32), buf).unwrap(),
            Value::Uint(u128::from(u32::MAX))
        );
        assert_eq!(
            ffi_return_value(&Ty::Ref(Box::new(Ty::i32())), [0, 0]).unwrap(),
            Value::Ref(RefTarget::Null)
        );
        assert_eq!(
            ffi_return_value(&Ty::Ref(Box::new(Ty::i32())), [0x1234, 0]).unwrap(),
            Value::Ref(RefTarget::Address(0x1234))
        );
    }
}
