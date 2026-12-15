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
//! same machinery. Aggregates and foreign memory are
//! increment P3-4 (see the call-site repairs in
//! [`Interpreter::exec_real_ffi_resolved`]): aggregates
//! pass by value through a codec-stored image, pointees
//! whose authoritative form is a value are materialised
//! and copied back, and host-owned memory a call returns
//! is registered as a foreign extent. Variadics are
//! increment P3-5: a variadic call is prepared with
//! `ffi_prep_cif_var`, the fixed prefix from the recorded
//! signature and the tail marshalled from the guest's
//! actual argument values under the C default promotions.
//! The buffer-bound formatting family is served for real;
//! the stream-bound output functions stay on the
//! descriptor model by named error, because their output
//! belongs to the guest's captured streams, not the
//! driver's host descriptors; and the receiving side (a
//! guest-defined variadic, a host-created `va_list`)
//! stays on the interpreter's own va-list model. Callback
//! trampolines are increment P3-6: a guest function
//! pointer an argument carries becomes a libffi closure
//! whose handler re-enters the interpreter for the guest
//! function while the outer call is on the stack —
//! synchronous, same-thread callbacks only (the design's
//! §3.5 scope), with registration-shaped callees (the
//! exit-handler family) declined by name, since a
//! trampoline invoked after its call has returned has no
//! interpreter context to re-enter. A declaration
//! needing a shape beyond that fails here with a named
//! error, never with a fabricated answer.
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
//! target's bytes are its storage passes as-is, zero copy,
//! and the callee reads and writes the guest's actual bytes.
//! A pointer whose target's authoritative form is a value
//! (a modelled container's element, a handle-held form) is
//! materialised through the codec into a scratch carve for
//! the call and copied back when the callee wrote (§3.3) —
//! the one Value↔bytes path the phase-1 codec is.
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

/// The libffi type of one variadic tail value, under the
/// C default argument promotions (increment P3-5). The
/// tail has no recorded signature (the declaration
/// records only the fixed prefix), so the type comes from
/// the value the guest actually passes. A Rust guest has
/// already applied the promotions in its own source
/// (rustc rejects an unpromoted tail argument), and the
/// interpreter's integer values are width-erased: a
/// promoted integer occupies one word either way, and a
/// callee's `va_arg` reads the width it expects from
/// that word, so an integer tail value is marshalled as
/// the 64-bit integer of its own signedness, a float as
/// the double it already is (an `f32` value is stored as
/// the exact double its promotion produces), and a
/// reference as the pointer. Shapes with no promoted
/// class have no type here and decline at the
/// eligibility check: aggregates (no recorded type at
/// the call), fat and trait-object references (two
/// words, not a C pointer), a guest `va_list` (the
/// receiving side, which stays on the interpreter's own
/// va-list model), 128-bit floats, and integers beyond
/// 64 bits.
#[cfg(unix)]
fn ffi_variadic_tail_type(value: &Value) -> Option<libffi::middle::Type> {
    use libffi::middle::Type;
    match value {
        // `bool` promotes to `int`.
        Value::Bool(_) => Some(Type::i32()),
        Value::Int(v) => i64::try_from(*v).ok().map(|_| Type::i64()),
        Value::Uint(v) => u64::try_from(*v).ok().map(|_| Type::u64()),
        Value::Float(_) => Some(Type::f64()),
        Value::Ref(_) => Some(Type::pointer()),
        _ => None,
    }
}

/// Whether the symbol a variadic declaration names (a
/// recorded name, possibly carrying a version suffix) is
/// one of the stream-bound formatting functions: the
/// variadic output functions whose destination is a
/// stream or descriptor the descriptor model owns
/// (increment P3-5). Their buffer-bound siblings (the
/// `snprintf` family) are not listed and are served for
/// real; the `v*` spellings take a guest `va_list` as a
/// fixed argument, so they are not variadic
/// declarations at all.
#[cfg(unix)]
fn stream_bound_variadic(symbol: &str) -> bool {
    let plain = symbol.split('@').next().unwrap_or(symbol);
    matches!(
        plain,
        "printf"
            | "fprintf"
            | "dprintf"
            | "wprintf"
            | "fwprintf"
            | "__printf_chk"
            | "__fprintf_chk"
            | "__dprintf_chk"
            | "__wprintf_chk"
            | "__fwprintf_chk"
    )
}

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
/// signature, or `None` for a shape the scalar path does
/// not serve: aggregates (served by
/// [`Interpreter::ffi_type_of_full`], increment P3-4),
/// function pointers (served by the callback route,
/// increment P3-6, which prepares them as the pointer
/// the trampoline's address fills — see
/// [`Interpreter::callback_trampoline`]), 128-bit
/// integers and the `f16` / `f128` floats (libffi has
/// no scalar type for them), and fat-pointer pointees
/// (a slice, `str` or `dyn` pointee makes the pointer
/// itself two words, not one scalar).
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

/// Whether a type is an aggregate the by-value path
/// (increment P3-4) considers: a tuple, an array, or an
/// ADT. Whether one is actually served is the codec's
/// layout evidence (see [`Codec::aggregate_fields`]).
fn is_aggregate_ty(ty: &Ty) -> bool {
    matches!(ty, Ty::Tuple(_) | Ty::Array(..) | Ty::Adt(_))
}

/// The length of the NUL-terminated string at a host
/// address, bounded by the end of the mapping the
/// address stands in (and a byte bound within it):
/// `None` when no NUL stands before the bound (the
/// address names no string this path can measure, and
/// the extent it would register is a guess). The
/// address is a real host pointer a real call returned,
/// read in place — the process shares the mapping, and
/// the scan never crosses out of it.
#[cfg(unix)]
fn bounded_c_string_len(addr: u64) -> Option<u64> {
    const BOUND: u64 = 1 << 20;
    let (_, end) = host_mapping(addr)?;
    let limit = end.min(addr.saturating_add(BOUND));
    let mut at = addr;
    while at < limit {
        if unsafe { *(at as *const u8) } == 0 {
            return Some(at - addr);
        }
        at += 1;
    }
    None
}

/// The host mapping containing `addr`, as `(start,
/// end)` from the process's own maps: `None` when no
/// mapping contains it (the address is not the
/// process's own memory at all).
#[cfg(unix)]
fn host_mapping(addr: u64) -> Option<(u64, u64)> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    for line in maps.lines() {
        let mut parts = line.split_whitespace();
        let Some(range) = parts.next() else { continue };
        let Some((lo, hi)) = range.split_once('-') else { continue };
        let (Ok(lo), Ok(hi)) = (
            u64::from_str_radix(lo, 16),
            u64::from_str_radix(hi, 16),
        ) else {
            continue;
        };
        if addr >= lo && addr < hi {
            return Some((lo, hi));
        }
    }
    None
}

/// Whether the host mapping containing `addr` is
/// allocator memory a host `free` releases: the
/// process's own maps name the mapping — an anonymous
/// mapping, or the `[heap]` mapping, is allocator
/// memory; a file-backed mapping is a loaded library's
/// storage (its statics, its string literals), which is
/// never freed. The ownership half of the foreign
/// extent record (increment P3-4).
#[cfg(unix)]
fn foreign_is_host_heap(addr: u64) -> bool {
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        return false;
    };
    for line in maps.lines() {
        let mut parts = line.split_whitespace();
        let Some(range) = parts.next() else { continue };
        let Some((lo, hi)) = range.split_once('-') else { continue };
        let (Ok(lo), Ok(hi)) = (
            u64::from_str_radix(lo, 16),
            u64::from_str_radix(hi, 16),
        ) else {
            continue;
        };
        if addr >= lo && addr < hi {
            // Fields after the range: permissions,
            // offset, device, inode, then the pathname.
            let pathname = parts.nth(4);
            return matches!(pathname, None | Some("[heap]"));
        }
    }
    false
}

/// The extent a foreign registration records for a
/// returned pointer, from its declared pointee: a byte
/// pointee names a C string, whose extent is the string
/// and its terminator; any other pointee's extent is
/// the type's size. `None` when neither gives an
/// extent — the address then keeps the standing
/// address-only behaviour, unregistered.
#[cfg(unix)]
fn foreign_extent_size(addr: u64, pointee: &Ty, codec: &Codec) -> Option<u64> {
    if matches!(pointee, Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8)) {
        return bounded_c_string_len(addr).map(|len| len + 1);
    }
    codec.size_of(pointee).filter(|&size| size > 0)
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
    /// The value's bytes at a guest address (an
    /// aggregate's codec-stored image, a materialised
    /// pointee, in a scratch carve): the argument the
    /// call reads is the address itself, and libffi
    /// reads the value from there.
    Bytes(u64),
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
            FfiSlot::Bytes(addr) => {
                arg(unsafe { &*((*addr) as *const u8) })
            }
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

/// Whether `symbol` is a registration-shaped callee: one
/// whose contract is to store a callback for invocation
/// after the call returns (the exit-handler family). A
/// trampoline's handler re-enters the interpreter through
/// the context the outer call installs, which exists only
/// while that call is on the stack, so a stored callback
/// has no honest serving (increment P3-6, the design's
/// §3.5 scope limit): passing a guest function pointer to
/// one of these declines by name. The boundary symbols
/// that would store a callback across a thread or signal
/// boundary (`pthread_create`, `sigaction`) are on the
/// never-real list already and never reach this check.
#[cfg(unix)]
fn callback_storing_symbol(symbol: &str) -> bool {
    let plain = symbol.split('@').next().unwrap_or(symbol);
    matches!(
        plain,
        "atexit" | "on_exit" | "__cxa_atexit" | "at_quick_exit" | "pthread_atfork"
    )
}

/// One guest callback's trampoline record (increment
/// P3-6): the guest function the trampoline re-enters,
/// and the signature the closure is prepared from — the
/// guest function's own recorded signature (its body's
/// local types, or the declaration inventory's record
/// for a body-less name), because the IR function
/// pointer type carries no signature of its own. Held
/// in the owning record beside the closure, which reads
/// it as the closure's user data.
#[cfg(unix)]
struct FfiCallbackData {
    /// The guest code address of the function.
    fn_addr: u64,
    /// The argument types, in order.
    inputs: Vec<Ty>,
    /// The return type.
    output: Ty,
    /// The return storage's byte count the handler
    /// zeroes when the callback cannot run: the type's
    /// size for a scalar, the aggregate's recorded size,
    /// zero for a unit return.
    ret_zero: usize,
}

/// A live callback trampoline (increment P3-6): the
/// libffi closure that owns the executable trampoline,
/// and the record the closure's handler reads. One
/// stands per guest function for the run (see
/// [`Interpreter::callback_trampoline`]); the closure
/// field drops before the record, so the trampoline is
/// freed before the user data it points at.
#[cfg(unix)]
pub(crate) struct CallbackClosure {
    _closure: libffi::middle::Closure<'static>,
    _data: Box<FfiCallbackData>,
}

/// The re-entry context a real call installs for its
/// duration (increment P3-6): the interpreter and the
/// frame stack a callback handler re-enters through,
/// and the first error a callback recorded, which the
/// call site returns as the call's own error once the
/// host callee unwinds back to it. Raw pointers because
/// the context outlives no call: it is installed on the
/// stack of [`Interpreter::exec_real_ffi_resolved`]
/// immediately before the libffi call and removed
/// immediately after, and the handler runs only inside
/// that window, on the same thread, under the design's
/// synchronous-callback scope (§3.5). A nested real call
/// (a callback that itself calls out) saves and restores
/// the enclosing context, so contexts nest with the
/// calls.
#[cfg(unix)]
struct FfiCallbackCtx {
    interp: *mut Interpreter<'static>,
    frames: *mut Vec<Frame>,
    error: Option<InterpError>,
}

#[cfg(unix)]
thread_local! {
    static FFI_CALLBACK_CTX: std::cell::Cell<Option<*mut FfiCallbackCtx>> =
        const { std::cell::Cell::new(None) };
}

/// The trampoline handler (increment P3-6): libffi
/// calls it with the host callee's arguments when the
/// callee invokes a guest callback. It marshals the
/// arguments through the codec, re-enters the
/// interpreter for the guest function through the
/// installed context, and marshals the guest's return
/// value back. A handler invocation with no context
/// installed — a stored trampoline invoked after its
/// call returned, or on another thread — is outside
/// the design's synchronous scope: it aborts the
/// process rather than fabricate an answer, the native
/// shape of calling through a dangling registration.
/// A guest error is recorded in the context and the
/// return storage zeroed; the call site surfaces it as
/// the outer call's error. An interpreter panic in the
/// re-entry is caught at this boundary for the same
/// reason: unwinding through the host callee's frames
/// is not a shape the run can survive, so it is
/// recorded as the call's error instead.
#[cfg(unix)]
unsafe extern "C" fn ffi_callback_handler(
    _cif: &libffi::low::ffi_cif,
    ret: &mut u64,
    args: *const *const std::ffi::c_void,
    data: &FfiCallbackData,
) {
    let ret_ptr = ret as *mut u64 as *mut u8;
    let zero_ret = |data: &FfiCallbackData| {
        if data.ret_zero > 0 {
            unsafe {
                std::ptr::write_bytes(ret_ptr, 0, data.ret_zero);
            }
        }
    };
    let Some(ctx) = FFI_CALLBACK_CTX.with(|cell| cell.get()) else {
        eprintln!(
            "sparagmos: a real-FFI callback trampoline was invoked \
             outside the synchronous real call that created it; \
             stored and cross-thread callbacks are outside the \
             phase-3 design's scope (section 3.5)"
        );
        std::process::abort();
    };
    if unsafe { (*ctx).error.is_some() } {
        zero_ret(data);
        return;
    }
    let interp_ptr = unsafe { (*ctx).interp };
    let frames_ptr = unsafe { (*ctx).frames };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let interp = unsafe { &mut *interp_ptr };
        let frames = unsafe { &mut *frames_ptr };
        interp.invoke_guest_callback(frames, data, args, ret_ptr)
    }));
    let error = match outcome {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error),
        Err(_) => Some(InterpError::UnsupportedTerminator {
            kind: format!(
                "real FFI callback to the guest function at {:#x}: the \
                 interpreter panicked while re-entering the guest \
                 body; the panic is contained at the trampoline and \
                 reported as the outer call's error rather than \
                 unwinding through the host callee",
                data.fn_addr
            ),
        }),
    };
    if let Some(error) = error {
        unsafe {
            (*ctx).error = Some(error);
        }
        zero_ret(data);
    }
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
        let (arg_types, ret_type, variadic) =
            self.check_real_ffi_sig(symbol, sig, arg_values)?;
        self.exec_real_ffi_resolved(
            frames, symbol, sig, addr, arg_types, ret_type, variadic, arg_values,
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

    /// The libffi type of a recorded signature type,
    /// scalars and (increment P3-4) aggregates alike. An
    /// aggregate's type is the structure of its fields'
    /// types in the codec's recorded layout order, and
    /// the construction verifies the layout before the
    /// type is used: the offsets libffi computes for the
    /// structure (`struct_offsets`) must be the recorded
    /// offsets exactly, and the structure's total size
    /// the recorded size, so the bytes the codec wrote
    /// are the bytes the callee's classification reads. A
    /// layout the two disagree on — a `packed` aggregate,
    /// a field order libffi lays out differently —
    /// declines, as does a field whose type the
    /// conversion did not record and an enum or union by
    /// value (their tag shares storage with the payload,
    /// which a field list does not express).
    #[cfg(unix)]
    fn ffi_type_of_full(
        &self,
        codec: &Codec,
        ty: &Ty,
    ) -> Option<libffi::middle::Type> {
        if let Some(scalar) = ffi_type_of(ty) {
            return Some(scalar);
        }
        let fields = codec.aggregate_fields(ty)?;
        let mut field_types = Vec::with_capacity(fields.len());
        for (_, _, field_ty) in &fields {
            field_types.push(self.ffi_type_of_full(codec, field_ty)?);
        }
        let mut struct_ty = libffi::middle::Type::structure(field_types);
        let offsets = struct_ty
            .struct_offsets(libffi::middle::ffi_abi_FFI_DEFAULT_ABI)
            .ok()?;
        if offsets.len() != fields.len() {
            return None;
        }
        for (computed, &(recorded, _, _)) in offsets.iter().zip(fields.iter()) {
            if u64::try_from(*computed).ok()? != recorded {
                return None;
            }
        }
        let ffi_size = unsafe { (*struct_ty.as_raw_ptr()).size } as u64;
        if ffi_size != codec.size_of(ty)? {
            return None;
        }
        Some(struct_ty)
    }

    /// The eligibility of one recorded signature for the
    /// real path, shared by the declaration call and the
    /// host-address call: only the C and system ABIs are
    /// served, the values must cover the signature, and
    /// every fixed type must have a libffi type (a
    /// scalar's, or an aggregate's verified structure,
    /// increment P3-4; a function pointer's is the pointer
    /// the callback trampoline fills, increment P3-6). A variadic signature (increment
    /// P3-5) is eligible when its fixed prefix is
    /// non-empty (the variadic preparation needs the
    /// anchor) and every tail value has a promoted class
    /// (see [`ffi_variadic_tail_type`]); the stream-bound
    /// formatting symbols decline by named error, staying
    /// on the descriptor model. Returns the libffi types
    /// the call is prepared from (the fixed prefix first,
    /// then the tail) and, for a variadic call, the fixed
    /// argument count the preparation anchors on.
    #[cfg(unix)]
    fn check_real_ffi_sig(
        &self,
        symbol: &str,
        sig: &crate::ir::ForeignSig,
        arg_values: &[Value],
    ) -> InterpResult<(
        Vec<libffi::middle::Type>,
        libffi::middle::Type,
        Option<usize>,
    )> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        if sig.c_variadic && stream_bound_variadic(symbol) {
            return Err(named(format!(
                "real FFI call to {symbol}: stream-bound variadic \
                 output stays on the descriptor model, to whose \
                 captured streams the guest's output belongs; the \
                 real path serves the buffer-bound variadics"
            )));
        }
        if sig.c_variadic && sig.inputs.is_empty() {
            return Err(named(format!(
                "real FFI call to {symbol}: a variadic signature \
                 with no fixed argument has no anchor for the \
                 variadic preparation and is not served"
            )));
        }
        if sig.abi != "C" && sig.abi != "system" {
            return Err(named(format!(
                "real FFI call to {symbol}: ABI \"{}\" is not served; \
                 the real path serves the C ABI",
                sig.abi
            )));
        }
        let arity_ok = if sig.c_variadic {
            arg_values.len() >= sig.inputs.len()
        } else {
            arg_values.len() == sig.inputs.len()
        };
        if !arity_ok {
            return Err(InterpError::type_mismatch(
                format!("real FFI call to {symbol}"),
                format!("{} arguments", sig.inputs.len()),
                format!("{} arguments", arg_values.len()),
            ));
        }
        let codec = Codec::new(self.program());
        let mut arg_types = Vec::with_capacity(arg_values.len());
        for ty in &sig.inputs {
            if matches!(ty, Ty::FnPtr) {
                // A function pointer is a callback
                // (increment P3-6): its libffi type is the
                // pointer the trampoline's address fills.
                arg_types.push(libffi::middle::Type::pointer());
                continue;
            }
            arg_types.push(self.ffi_type_of_full(&codec, ty).ok_or_else(|| {
                named(format!(
                    "real FFI call to {symbol}: argument type {ty:?} is \
                     not a shape the real path serves (a scalar, an \
                     aggregate whose recorded layout is the C layout, \
                     or a function pointer)"
                ))
            })?);
        }
        if sig.c_variadic {
            for value in &arg_values[sig.inputs.len()..] {
                if matches!(value, Value::FnPtr(_)) {
                    // A function pointer in the tail is a
                    // callback (increment P3-6): its
                    // promoted class is the pointer.
                    arg_types.push(libffi::middle::Type::pointer());
                    continue;
                }
                arg_types.push(ffi_variadic_tail_type(value).ok_or_else(|| {
                    named(format!(
                        "real FFI call to {symbol}: a variadic argument \
                         of the form {} is not a shape the real path \
                         serves (the promoted classes: integers, \
                         doubles and pointers)",
                        value.kind_name()
                    ))
                })?);
            }
        }
        let ret_ty = &sig.output;
        let ret_type = if matches!(&**ret_ty, Ty::FnPtr) {
            // A returned function pointer is the pointer
            // itself (increment P3-6): the call site
            // rebuilds the guest function value when the
            // word is a trampoline this run issued.
            libffi::middle::Type::pointer()
        } else {
            self.ffi_type_of_full(&codec, ret_ty).ok_or_else(|| {
                named(format!(
                    "real FFI call to {symbol}: return type {ret_ty:?} is \
                     not a shape the real path serves (a scalar, or an \
                     aggregate whose recorded layout is the C layout, \
                     or a function pointer)"
                ))
            })?
        };
        let variadic = sig.c_variadic.then_some(sig.inputs.len());
        Ok((arg_types, ret_type, variadic))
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
        let (arg_types, ret_type, variadic) =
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
            frames, symbol, sig, addr, arg_types, ret_type, variadic, arg_values,
        )
    }

    /// The libffi call itself, once the symbol is
    /// resolved and the signature checked: marshal the
    /// arguments into their plans and slots, call, apply
    /// the errno rule, repair the call site (increment
    /// P3-4), and shape the return value.
    ///
    /// The call-site repairs are the design's §3.3, in
    /// the order the native machine gives them:
    ///
    /// * **Initialisation marking**: for each pointer
    ///   argument whose pointee type has a known extent,
    ///   that extent is marked initialised in the guest
    ///   memory's init map — the host may have written
    ///   any of it. An opaque byte buffer's extent is
    ///   its whole allocation (the call's contract is
    ///   the allocation, not the one byte the type
    ///   names); over-marking is deliberate, as the
    ///   design fixes.
    /// * **Copy-back**: a pointee that was materialised
    ///   (its authoritative form is a value) is loaded
    ///   back and written into the place it denotes —
    ///   but only when the call actually changed the
    ///   bytes, so a read-only call leaves the value's
    ///   form exactly as it stood.
    /// * **Foreign extents**: a pointer the call answers
    ///   — the return value, or a word written through an
    ///   out-pointer — that names no guest allocation is
    ///   registered as a host-owned extent (see
    ///   [`Self::register_foreign_pointer`]), so the
    ///   guest's reads and writes through it reach the
    ///   host's bytes and a guest `free` of it routes by
    ///   ownership.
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
        variadic: Option<usize>,
        arg_values: &[Value],
    ) -> InterpResult<Value> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        // Marshal the arguments into their plans and
        // slots. (A codec is constructed per use below:
        // it borrows the program, and the call between
        // the uses needs `self` whole.)
        let mut plans: Vec<FfiArgPlan> = Vec::with_capacity(arg_values.len());
        let mut slots: Vec<FfiSlot> = Vec::with_capacity(arg_values.len());
        for (i, value) in arg_values.iter().enumerate() {
            // The fixed prefix marshals by its recorded
            // types; the variadic tail (increment P3-5)
            // marshals from the values themselves, under
            // the promotions the eligibility check typed
            // them by.
            let (plan, slot) = match sig.inputs.get(i) {
                Some(ty) => self.ffi_arg_plan(
                    frames,
                    &Codec::new(self.program()),
                    symbol,
                    i,
                    ty,
                    value,
                )?,
                None => self.ffi_variadic_arg_plan(frames, symbol, value)?,
            };
            plans.push(plan);
            slots.push(slot);
        }
        let args: Vec<libffi::middle::Arg> =
            slots.iter().map(FfiSlot::as_arg).collect();
        // A variadic call is prepared with
        // `ffi_prep_cif_var`, anchored on the fixed
        // prefix's count (increment P3-5).
        let cif = match variadic {
            Some(fixed) => {
                libffi::middle::Cif::try_new_variadic(arg_types, fixed, ret_type)
            }
            None => libffi::middle::Cif::try_new(arg_types, ret_type),
        }
        .map_err(|_| {
            named(format!(
                "real FFI call to {symbol}: libffi declined the \
                 recorded signature"
            ))
        })?;
        // The return storage: a scalar lands in the word
        // buffer (sized for the widest scalar served,
        // with a second word of slack); an aggregate
        // lands in a scratch carve the call site
        // allocates in guest memory (the sret buffer of
        // the design's §3.3), sized and aligned by the
        // codec's layout of the type, and libffi's call
        // writes it per the platform's aggregate-return
        // convention.
        let ret_carve = if is_aggregate_ty(&sig.output) {
            let size = Codec::new(self.program())
                .size_of(&sig.output)
                .ok_or_else(|| {
                named(format!(
                    "real FFI call to {symbol}: the return type \
                     {:?} has no recorded size to carve its return \
                     buffer by",
                    sig.output
                ))
            })?;
            let align = Codec::new(self.program())
                .align_of(&sig.output)
                .unwrap_or(1);
            let id = self
                .alloc_insert_sized(size, align, false)
                .ok_or_else(|| {
                    named(format!(
                        "real FFI call to {symbol}: the return \
                         buffer's scratch allocation failed"
                    ))
                })?;
            let carve = self.alloc_address(id).ok_or_else(|| {
                named(format!(
                    "real FFI call to {symbol}: the return buffer's \
                     scratch carve has no address"
                ))
            })?;
            Some((carve, size))
        } else {
            None
        };
        let mut retbuf = [0u64; 2];
        // The callback context (increment P3-6): while
        // the call is on the stack, a trampoline the
        // callee invokes re-enters through these pointers
        // (see [`FfiCallbackCtx`]). The audit the design
        // requires (§3.5): no borrow of interpreter state
        // is live across this call — the marshalling above
        // holds only owned plans and slots, the memory
        // borrows inside it are statement-scoped and
        // dropped, and the program is a shared reference —
        // so the handler's re-entry takes the interpreter
        // exactly as a fresh nested call would. The
        // context is removed before the call site's own
        // repairs run, and a nested real call inside a
        // callback saves and restores this one, so
        // contexts nest with the calls.
        let mut callback_ctx = FfiCallbackCtx {
            interp: self as *mut Self as *mut Interpreter<'static>,
            frames: frames as *mut Vec<Frame>,
            error: None,
        };
        let previous_ctx = FFI_CALLBACK_CTX
            .with(|cell| cell.replace(Some(&mut callback_ctx as *mut FfiCallbackCtx)));
        unsafe {
            match ret_carve {
                Some((carve, _)) => {
                    cif.call_return_into(
                        libffi::middle::CodePtr(addr as *mut std::ffi::c_void),
                        &args,
                        libffi::middle::Ret::new(&mut *(carve as *mut u8)),
                    );
                }
                None => {
                    cif.call_return_into(
                        libffi::middle::CodePtr(addr as *mut std::ffi::c_void),
                        &args,
                        libffi::middle::Ret::new(&mut retbuf),
                    );
                }
            }
        }
        FFI_CALLBACK_CTX.with(|cell| cell.set(previous_ctx));
        // A callback's error is the call's error: the
        // guest function's failure inside the callee is
        // reported as this call's failure, never swallowed
        // into a fabricated return (increment P3-6).
        if let Some(error) = callback_ctx.error {
            return Err(error);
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
        // Initialisation marking: the extents the
        // pointee types name, over the storage the call
        // could write.
        for plan in &plans {
            match plan {
                FfiArgPlan::Direct {
                    mark: Some((at, len)),
                    ..
                } => {
                    self.memory.borrow_mut().mark_init(*at, *len);
                }
                FfiArgPlan::Materialised { scratch, size, .. } => {
                    self.memory.borrow_mut().mark_init(*scratch, *size);
                }
                _ => {}
            }
        }
        // Foreign extents for pointer words the call
        // wrote through out-pointer arguments (a
        // `*mut *mut T` the callee fills: the asprintf
        // shape, within a non-variadic signature).
        for (plan, ty) in plans.iter().zip(sig.inputs.iter()) {
            let (Ty::Ref(outer), Some(at)) = (ty, plan.call_address()) else {
                continue;
            };
            let Ty::Ref(inner) = &**outer else { continue };
            let mut word = [0u8; 8];
            if self.memory.borrow().read_bytes(at, &mut word).is_ok() {
                self.register_foreign_pointer(u64::from_ne_bytes(word), inner);
            }
        }
        // Copy-back: a materialised pointee whose bytes
        // the call changed is loaded back and written
        // into the place the pointer denotes.
        for plan in plans {
            if let FfiArgPlan::Materialised {
                scratch,
                size,
                resolved,
                pointee,
                snapshot,
            } = plan
            {
                let now = self.memory.borrow().read_bytes_maybe(scratch, size)?;
                if now != snapshot {
                    let value = Codec::new(self.program())
                        .load(&self.memory.borrow(), scratch, &pointee)?;
                    self.write_resolved(frames, &resolved, value)?;
                }
            }
        }
        // The return value's shape.
        if let Some((carve, size)) = ret_carve {
            self.memory.borrow_mut().mark_init(carve, size);
            return Codec::new(self.program())
                .load(&self.memory.borrow(), carve, &sig.output);
        }
        let value = ffi_return_value(&sig.output, retbuf)?;
        // A function pointer the call answers rebuilds
        // as the guest function value when the word is a
        // trampoline this run issued (increment P3-6):
        // the callee handed the guest's own callback back.
        let value = if matches!(*sig.output, Ty::FnPtr) {
            match &value {
                Value::Ref(RefTarget::Address(word)) => match self
                    .ffi_trampolines
                    .borrow()
                    .get(&(*word as usize))
                    .copied()
                {
                    Some(guest) => Value::FnPtr(guest),
                    None => value,
                },
                _ => value,
            }
        } else {
            value
        };
        if let (Ty::Ref(pointee), Value::Ref(RefTarget::Address(word))) =
            (sig.output.as_ref(), &value)
        {
            if let Some((at, len)) = self.pointee_mark_extent(*word, pointee) {
                self.memory.borrow_mut().mark_init(at, len);
            }
            self.register_foreign_pointer(*word, pointee);
        }
        Ok(value)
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

    /// One variadic tail value's plan and slot
    /// (increment P3-5): the value in the promoted shape
    /// its libffi type (see [`ffi_variadic_tail_type`])
    /// reads. The promoted scalars ride in their slots.
    /// A pointer follows the fixed path's two routes
    /// (increment P3-4): where the target is a root place
    /// whose own declaration names the pointee type, the
    /// materialise / copy-back route serves the
    /// value-held shapes whose bytes are not the storage
    /// the guest's reads observe; every other target
    /// passes its address as-is (the phase-1 dividend),
    /// because the width the callee reads or writes
    /// through it is named by its format or protocol,
    /// not by anything the call records, and the whole
    /// allocation the address names is init-marked after
    /// the call, the deliberate over-marking the design
    /// fixes wherever a foreign write's extent is not
    /// determined (frame storage has its own init record
    /// and needs no mark).
    #[cfg(unix)]
    fn ffi_variadic_arg_plan(
        &self,
        frames: &[Frame],
        symbol: &str,
        value: &Value,
    ) -> InterpResult<(FfiArgPlan, FfiSlot)> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        match value {
            Value::Bool(b) => Ok((FfiArgPlan::Scalar, FfiSlot::I32(i32::from(*b)))),
            Value::Int(v) => match i64::try_from(*v) {
                Ok(v) => Ok((FfiArgPlan::Scalar, FfiSlot::I64(v))),
                Err(_) => Err(named(format!(
                    "real FFI call to {symbol}: a variadic integer \
                     argument does not fit the 64-bit word the \
                     promoted classes pass"
                ))),
            },
            Value::Uint(v) => match u64::try_from(*v) {
                Ok(v) => Ok((FfiArgPlan::Scalar, FfiSlot::U64(v))),
                Err(_) => Err(named(format!(
                    "real FFI call to {symbol}: a variadic integer \
                     argument does not fit the 64-bit word the \
                     promoted classes pass"
                ))),
            },
            Value::Float(f) => Ok((FfiArgPlan::Scalar, FfiSlot::F64(*f))),
            Value::Ref(RefTarget::Null) => Ok((
                FfiArgPlan::Direct {
                    addr: 0,
                    mark: None,
                },
                FfiSlot::Ptr(std::ptr::null_mut()),
            )),
            Value::Ref(target) => {
                let codec = Codec::new(self.program());
                let pointee = self.tail_pointee_ty(frames, target);
                if let Some(pointee) = &pointee {
                    if let Ok(resolved) = self.deref_value(frames, value) {
                        if let Some(plan) = self.materialise_plan(
                            frames,
                            &codec,
                            resolved,
                            pointee,
                        ) {
                            let scratch = plan.call_address().unwrap_or(0);
                            return Ok((
                                plan,
                                FfiSlot::Ptr(scratch as *mut std::ffi::c_void),
                            ));
                        }
                    }
                }
                let addr = self
                    .target_address(frames, target, pointee.as_ref())
                    .ok_or_else(|| {
                        named(format!(
                            "real FFI call to {symbol}: a variadic pointer \
                             argument does not resolve to a host address"
                        ))
                    })?;
                let mark = match &pointee {
                    Some(pointee) => self.pointee_mark_extent(addr, pointee),
                    None => self
                        .memory
                        .borrow()
                        .allocation_info(addr)
                        .map(|info| (info.base, info.size)),
                };
                Ok((
                    FfiArgPlan::Direct { addr, mark },
                    FfiSlot::Ptr(addr as *mut std::ffi::c_void),
                ))
            }
            Value::FnPtr(_) => self.callback_plan(symbol, value),
            other => Err(named(format!(
                "real FFI call to {symbol}: a variadic argument of \
                 the form {} is not a shape the real path serves \
                 (the promoted classes: integers, doubles and \
                 pointers)",
                other.kind_name()
            ))),
        }
    }

    /// The pointee type of a variadic tail pointer, when
    /// the target itself records it (increment P3-5): a
    /// root place in a live frame, with no projection,
    /// denotes its own local's storage, whose declared
    /// type is the pointee's. A local with a recorded
    /// element size denotes a sequence's buffer instead
    /// (see [`Self::target_address`]), and every other
    /// target (a projected place, an allocation, a
    /// static, a bare address) records no type here: the
    /// caller serves those by the direct route.
    #[cfg(unix)]
    fn tail_pointee_ty(&self, frames: &[Frame], target: &RefTarget) -> Option<Ty> {
        let RefTarget::Place {
            frame,
            local,
            projection,
        } = target
        else {
            return None;
        };
        if !projection.is_empty() {
            return None;
        }
        let frame = frames.iter().find(|f| f.id == *frame)?;
        let body = self.program().get(&frame.func)?;
        if body
            .local_elem_sizes
            .get(*local)
            .copied()
            .flatten()
            .is_some()
        {
            return None;
        }
        body.local_tys.get(*local).cloned()
    }

    /// One argument's plan and slot: the guest value in
    /// the shape its declared type's libffi type reads,
    /// and the record of what the call site repairs
    /// afterwards (see [`FfiArgPlan`]). Integers and
    /// floats convert from the value's scalar forms (the
    /// signed and unsigned forms are interchangeable
    /// here: the bits are the argument, the declared type
    /// gives them their width); an aggregate is stored
    /// through the codec into a scratch carve the call
    /// reads; a pointer follows
    /// [`Self::ffi_pointer_plan`].
    #[cfg(unix)]
    fn ffi_arg_plan(
        &self,
        frames: &[Frame],
        codec: &Codec,
        symbol: &str,
        index: usize,
        ty: &Ty,
        value: &Value,
    ) -> InterpResult<(FfiArgPlan, FfiSlot)> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        if matches!(ty, Ty::FnPtr) {
            // A function pointer argument is a callback
            // (increment P3-6).
            return self.callback_plan(symbol, value);
        }
        if is_aggregate_ty(ty) {
            let size = codec.size_of(ty).ok_or_else(|| {
                named(format!(
                    "real FFI call to {symbol}: argument {index} of \
                     aggregate type {ty:?} has no recorded size to \
                     marshal by"
                ))
            })?;
            if !codec.encodable(ty, value) {
                return Err(named(format!(
                    "real FFI call to {symbol}: argument {index} of \
                     aggregate type {ty:?} is a value form the codec \
                     cannot store, so its bytes cannot be prepared \
                     for the call"
                )));
            }
            let align = codec.align_of(ty).unwrap_or(1);
            let id = self
                .alloc_insert_sized(size, align, false)
                .ok_or_else(|| {
                    named(format!(
                        "real FFI call to {symbol}: argument {index}'s \
                         scratch allocation failed"
                    ))
                })?;
            let scratch = self.alloc_address(id).ok_or_else(|| {
                named(format!(
                    "real FFI call to {symbol}: argument {index}'s \
                     scratch carve has no address"
                ))
            })?;
            codec.store(&mut self.memory.borrow_mut(), scratch, ty, value)?;
            return Ok((
                FfiArgPlan::Aggregate { scratch },
                FfiSlot::Bytes(scratch),
            ));
        }
        if let Ty::Ref(pointee) = ty {
            return self.ffi_pointer_plan(frames, codec, symbol, index, pointee, value);
        }
        let slot = self.ffi_scalar_slot(symbol, index, ty, value)?;
        Ok((FfiArgPlan::Scalar, slot))
    }

    /// A scalar argument's slot (see [`Self::ffi_arg_plan`]).
    #[cfg(unix)]
    fn ffi_scalar_slot(
        &self,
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
            _ => return Err(mismatch("a scalar argument value", value)),
        })
    }

    /// A pointer argument's plan and slot. Null is 0 and
    /// an integer-forged pointer is its word: both pass
    /// as-is. Any other reference is judged by where its
    /// storage lives:
    ///
    /// * A pointee whose authoritative form is a value —
    ///   a place, an allocation or a static the value
    ///   machinery reads as a value, over a sized,
    ///   codec-storable pointee type — is materialised
    ///   (see [`Self::materialise_plan`]): the host
    ///   writes the carve, never the value's own form,
    ///   and the copy-back lands its writes where the
    ///   guest's reads look.
    /// * Otherwise the target's address passes as-is,
    ///   zero copy (the phase-1 dividend: the bytes are
    ///   the storage), with the pointee extent the
    ///   call-site marking records. A target with no
    ///   address and no materialisable value declines
    ///   with a named error; a function pointer value —
    ///   or a value standing in a function-pointer-typed
    ///   position — is a callback (increment P3-6).
    #[cfg(unix)]
    fn ffi_pointer_plan(
        &self,
        frames: &[Frame],
        codec: &Codec,
        symbol: &str,
        index: usize,
        pointee: &Ty,
        value: &Value,
    ) -> InterpResult<(FfiArgPlan, FfiSlot)> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        if matches!(pointee, Ty::FnPtr) {
            return self.callback_plan(symbol, value);
        }
        match value {
            Value::Ref(RefTarget::Null) => Ok((
                FfiArgPlan::Direct {
                    addr: 0,
                    mark: None,
                },
                FfiSlot::Ptr(std::ptr::null_mut()),
            )),
            Value::Int(v) => Ok((
                FfiArgPlan::Direct {
                    addr: *v as u64,
                    mark: None,
                },
                FfiSlot::Ptr(*v as u64 as *mut std::ffi::c_void),
            )),
            Value::Uint(v) => Ok((
                FfiArgPlan::Direct {
                    addr: *v as u64,
                    mark: None,
                },
                FfiSlot::Ptr(*v as u64 as *mut std::ffi::c_void),
            )),
            Value::FnPtr(_) => self.callback_plan(symbol, value),
            Value::Ref(RefTarget::Address(addr)) => {
                let addr = *addr;
                // An address that resolves to guest
                // storage may still denote a value-held
                // pointee (a modelled buffer's element):
                // the materialised route is the one whose
                // copy-back the guest's reads observe.
                if let Some(resolved) = self.resolve_address(frames, addr) {
                    if let Some(plan) =
                        self.materialise_plan(frames, codec, resolved, pointee)
                    {
                        // The argument is the pointer
                        // itself: the slot holds the carve's
                        // address as the pointer value.
                        let scratch = plan.call_address().unwrap_or(0);
                        return Ok((
                            plan,
                            FfiSlot::Ptr(scratch as *mut std::ffi::c_void),
                        ));
                    }
                }
                Ok((
                    FfiArgPlan::Direct {
                        addr,
                        mark: self.pointee_mark_extent(addr, pointee),
                    },
                    FfiSlot::Ptr(addr as *mut std::ffi::c_void),
                ))
            }
            Value::Ref(target) => {
                if let Ok(resolved) = self.deref_value(frames, value) {
                    if let Some(plan) =
                        self.materialise_plan(frames, codec, resolved, pointee)
                    {
                        // The argument is the pointer
                        // itself: the slot holds the carve's
                        // address as the pointer value.
                        let scratch = plan.call_address().unwrap_or(0);
                        return Ok((
                            plan,
                            FfiSlot::Ptr(scratch as *mut std::ffi::c_void),
                        ));
                    }
                }
                let addr = self
                    .target_address(frames, target, Some(pointee))
                    .ok_or_else(|| {
                        named(format!(
                            "real FFI call to {symbol}: argument {index} \
                             denotes storage the real path cannot \
                             marshal: it has no host address, and its \
                             value is not a form the codec can \
                             materialise (phase 3, increment P3-4 \
                             serves addressable storage and \
                             codec-storable values)"
                        ))
                    })?;
                Ok((
                    FfiArgPlan::Direct {
                        addr,
                        mark: self.pointee_mark_extent(addr, pointee),
                    },
                    FfiSlot::Ptr(addr as *mut std::ffi::c_void),
                ))
            }
            other => Err(InterpError::type_mismatch(
                format!("real FFI call to {symbol}, argument {index}"),
                "a pointer",
                other.kind_name(),
            )),
        }
    }

    /// The materialised plan for one resolved pointee
    /// (increment P3-4): the pointee's current value,
    /// read through the value machinery, codec-stored
    /// into a scratch carve the call passes instead of
    /// the value's own storage. `None` when the route
    /// does not apply — the resolution is a detached
    /// value (a copy-back could not land in the place
    /// the guest reads), the pointee has no recorded
    /// size or is zero-sized (nothing the callee can
    /// write), the value cannot be read (for a reason
    /// other than standing uninitialised, the
    /// out-parameter shape), or the codec cannot store
    /// the value's form — and the caller falls back to
    /// the target's address.
    #[cfg(unix)]
    fn materialise_plan(
        &self,
        frames: &[Frame],
        codec: &Codec,
        resolved: Resolved,
        pointee: &Ty,
    ) -> Option<FfiArgPlan> {
        if matches!(resolved, Resolved::Value(..)) {
            return None;
        }
        // A byte pointee is an opaque buffer: its extent
        // is the allocation's, not the one byte the type
        // names, and the direct route (with the
        // whole-allocation marking) is its serving.
        if matches!(pointee, Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8)) {
            return None;
        }
        let size = codec.size_of(pointee)?;
        if size == 0 {
            return None;
        }
        let pre = match self.read_resolved(frames, &resolved) {
            Ok(value) => value,
            Err(InterpError::UninitializedRead { .. }) => Value::Uninit,
            Err(_) => return None,
        };
        if !matches!(pre, Value::Uninit) && !codec.encodable(pointee, &pre) {
            return None;
        }
        let align = codec.align_of(pointee).unwrap_or(1);
        let id = self.alloc_insert_sized(size, align, false)?;
        let scratch = self.alloc_address(id)?;
        let mut mem = self.memory.borrow_mut();
        codec.store(&mut mem, scratch, pointee, &pre).ok()?;
        let snapshot = mem.read_bytes_maybe(scratch, size).ok()?;
        Some(FfiArgPlan::Materialised {
            scratch,
            size,
            resolved,
            pointee: pointee.clone(),
            snapshot,
        })
    }

    /// The extent the call-site marking records for a
    /// pointer at `addr` (design §3.3): the pointee's own
    /// extent when its type has a recorded size; an
    /// opaque byte buffer's extent is its whole
    /// allocation — the call's contract is the
    /// allocation, not the one byte the type names — as
    /// is an extent the type does not determine. `None`
    /// when the address names no guest allocation (a
    /// frame carve's storage is the frame memory's own
    /// init record, not this map's).
    fn pointee_mark_extent(&self, addr: u64, pointee: &Ty) -> Option<(u64, u64)> {
        if addr == 0 {
            return None;
        }
        let info = self.memory.borrow().allocation_info(addr)?;
        if matches!(pointee, Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8)) {
            return Some((info.base, info.size));
        }
        match Codec::new(self.program()).size_of(pointee) {
            Some(size) if size > 0 => Some((addr, size)),
            _ => Some((info.base, info.size)),
        }
    }

    /// The foreign extent containing `addr`, as `(base,
    /// allocation id, size)`, when the address is inside
    /// one: the record `resolve_address` consults for a
    /// host-owned address a real call returned
    /// (increment P3-4).
    pub(crate) fn foreign_extent_at(&self, addr: u64) -> Option<(u64, u64, u64)> {
        self.ffi_foreign_extents
            .borrow()
            .iter()
            .find(|(&base, &(_, size, _))| addr >= base && addr - base < size)
            .map(|(&base, &(id, size, _))| (base, id, size))
    }

    /// Register a host-owned address a real call
    /// answered — a returned pointer, or a word written
    /// through an out-pointer — as a foreign extent
    /// (increment P3-4), when it names memory the guest
    /// does not own: not null, not a host function this
    /// run resolved, not inside a guest allocation or
    /// any guest region. The extent's size is the
    /// pointee type's extent (a byte pointee's is the C
    /// string it names), and its ownership — host-heap
    /// memory a guest `free` releases through the host
    /// `free`, or storage that is never freed — is the
    /// mapping the address stands in. An address whose
    /// extent cannot be determined keeps the standing
    /// address-only behaviour, unregistered.
    #[cfg(unix)]
    fn register_foreign_pointer(&self, addr: u64, pointee: &Ty) {
        if addr == 0 || self.is_host_fn_addr(addr) {
            return;
        }
        if self.foreign_extent_at(addr).is_some() {
            return;
        }
        {
            let mem = self.memory.borrow();
            if mem.allocation_info(addr).is_some() || mem.classify(addr).is_some() {
                return;
            }
        }
        let codec = Codec::new(self.program());
        let Some(size) = foreign_extent_size(addr, pointee, &codec) else {
            return;
        };
        if !self.memory.borrow_mut().register_foreign_extent(addr, size) {
            return;
        }
        // The extent is shaped like a sized carve (the
        // `alloc_insert_sized` form): an element block
        // with the extent as its layout, so the guest's
        // reads and writes through the address price
        // their positions in bytes and elements exactly
        // as they do over a guest heap buffer.
        {
            let mut mem = self.memory.borrow_mut();
            mem.set_entry_elem_block(addr, true);
            mem.set_entry_layout(addr, Some((size, 1)));
        }
        let id = self.next_alloc.get();
        self.next_alloc.set(id + 1);
        self.alloc_addrs.borrow_mut().insert(id, addr);
        self.ffi_foreign_extents
            .borrow_mut()
            .insert(addr, (id, size, foreign_is_host_heap(addr)));
    }

    /// Release the foreign extent registered at base
    /// `addr`, when one stands there: host-heap memory
    /// returns to the host `free` and its extent is
    /// unregistered; storage that is never freed keeps
    /// its extent (a guest `free` of it is the native
    /// undefined case, and this model's answer is to
    /// leave the memory standing). Returns whether an
    /// extent stood at `addr` — the free routes consult
    /// it so a foreign address never reaches the guest
    /// allocator.
    pub(crate) fn free_foreign_pointer(&self, addr: u64) -> bool {
        let Some(&(id, _, host_libc)) =
            self.ffi_foreign_extents.borrow().get(&addr)
        else {
            return false;
        };
        if !host_libc {
            return true;
        }
        self.ffi_foreign_extents.borrow_mut().remove(&addr);
        self.alloc_addrs.borrow_mut().remove(&id);
        self.memory.borrow_mut().unregister_extent(addr);
        #[cfg(unix)]
        unsafe {
            libc::free(addr as *mut std::ffi::c_void);
        }
        true
    }

    /// [`Self::free_foreign_pointer`] by allocation id,
    /// for the allocation free path (`free_alloc`): a
    /// foreign extent's id names host memory, and its
    /// release is the ownership route, never the guest
    /// allocator's.
    pub(crate) fn free_foreign_alloc(&self, id: u64) -> bool {
        let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() else {
            return false;
        };
        if !self.ffi_foreign_extents.borrow().contains_key(&addr) {
            return false;
        }
        self.free_foreign_pointer(addr)
    }

    /// The libffi type of one type in a callback's
    /// signature (increment P3-6): what
    /// [`Self::ffi_type_of_full`] serves, and a function
    /// pointer as the pointer it marshals as (a nested
    /// callback: the handler maps the addresses through
    /// the trampoline tables both ways). An aggregate
    /// with a function-pointer field keeps the by-value
    /// path's decline — the field's bytes would carry a
    /// guest code address into the callee — because the
    /// recursion into fields goes through
    /// `ffi_type_of_full`, not this function.
    #[cfg(unix)]
    fn callback_ffi_type(
        &self,
        codec: &Codec,
        ty: &Ty,
    ) -> Option<libffi::middle::Type> {
        if matches!(ty, Ty::FnPtr) {
            return Some(libffi::middle::Type::pointer());
        }
        self.ffi_type_of_full(codec, ty)
    }

    /// The trampoline address for a guest function
    /// (increment P3-6): the executable closure a host
    /// callee is handed in place of the guest's code
    /// address, prepared once per guest function for the
    /// run and registered in both directions — by guest
    /// address (so one function has one trampoline, and
    /// pointer identity is stable: the same function
    /// pointer value compares equal across calls, as it
    /// does natively) and by trampoline address (so a
    /// callback value crossing back — a host function
    /// returning the callback it was handed, a nested
    /// callback receiving one — rebuilds as the guest
    /// function value it denotes). The closure lives in
    /// the run's owning record for the run's duration:
    /// a callee may hold the address beyond the call
    /// that created it, and the design's lifetime rule
    /// (§3.5) frees nothing a callee could still name;
    /// the count is bounded by the run's distinct
    /// callback functions, not by its calls.
    ///
    /// The closure's signature is the guest function's
    /// own: the IR function-pointer type carries no
    /// signature, so it comes from the function's body
    /// (its argument and return locals) or, for a
    /// body-less name, the declaration inventory's
    /// record (a foreign function the guest passes as a
    /// callback: invoking it re-enters through the call
    /// machinery, which serves the name by the real path
    /// again). A signature with a shape the marshalling
    /// cannot prepare — a variadic callback, a non-C
    /// ABI on the recorded declaration, an argument or
    /// return type with no libffi type — declines by
    /// name, as does a function address that names no
    /// function in the program.
    #[cfg(unix)]
    fn callback_trampoline(
        &self,
        symbol: &str,
        fn_addr: u64,
    ) -> InterpResult<usize> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        if let Some(addr) = self.ffi_callbacks.borrow().get(&fn_addr) {
            return Ok(*addr);
        }
        let name = self.fn_name_at(fn_addr).ok_or_else(|| {
            named(format!(
                "real FFI call to {symbol}: the function pointer \
                 {fn_addr:#x} names no function in the program, so \
                 no callback signature can be prepared for it"
            ))
        })?;
        let (inputs, output): (Vec<Ty>, Ty) =
            if let Some(body) = self.program().get(&name) {
                let inputs = (1..=body.arg_count)
                    .map(|i| body.local_tys.get(i).cloned())
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        named(format!(
                            "real FFI call to {symbol}: the callback \
                             {name} has fewer recorded locals than its \
                             argument count"
                        ))
                    })?;
                let output = body.local_tys.first().cloned().ok_or_else(|| {
                    named(format!(
                        "real FFI call to {symbol}: the callback {name} \
                         has no recorded return local"
                    ))
                })?;
                (inputs, output)
            } else if let Some(decl) = self.program.foreign_decls.get(&name) {
                if decl.sig.c_variadic {
                    return Err(named(format!(
                        "real FFI call to {symbol}: the callback {name} \
                         is a variadic foreign declaration; a closure \
                         cannot be prepared for a variadic signature"
                    )));
                }
                if decl.sig.abi != "C" && decl.sig.abi != "system" {
                    return Err(named(format!(
                        "real FFI call to {symbol}: the callback \
                         {name} is recorded with ABI \"{}\", which the \
                         real path does not serve",
                        decl.sig.abi
                    )));
                }
                (decl.sig.inputs.clone(), (*decl.sig.output).clone())
            } else {
                return Err(named(format!(
                    "real FFI call to {symbol}: the callback {name} \
                     has no body and no recorded declaration, so its \
                     signature is unknown"
                )));
            };
        let codec = Codec::new(self.program());
        let mut arg_types = Vec::with_capacity(inputs.len());
        for ty in &inputs {
            arg_types.push(self.callback_ffi_type(&codec, ty).ok_or_else(|| {
                named(format!(
                    "real FFI call to {symbol}: the callback {name} \
                     takes an argument of type {ty:?}, a shape the \
                     callback marshalling does not serve (a scalar, \
                     an aggregate whose recorded layout is the C \
                     layout, or a function pointer)"
                ))
            })?);
        }
        let ret_type = self.callback_ffi_type(&codec, &output).ok_or_else(|| {
            named(format!(
                "real FFI call to {symbol}: the callback {name} \
                 returns type {output:?}, a shape the callback \
                 marshalling does not serve (a scalar, an aggregate \
                 whose recorded layout is the C layout, or a \
                 function pointer)"
            ))
        })?;
        let ret_zero = if matches!(output, Ty::Unit) {
            0
        } else if is_aggregate_ty(&output) {
            codec.size_of(&output).ok_or_else(|| {
                named(format!(
                    "real FFI call to {symbol}: the callback {name} \
                     returns an aggregate with no recorded size"
                ))
            })? as usize
        } else {
            codec.size_of(&output).unwrap_or(8) as usize
        };
        let cif = libffi::middle::Cif::try_new(arg_types, ret_type).map_err(|_| {
            named(format!(
                "real FFI call to {symbol}: libffi declined the \
                 callback {name}'s signature"
            ))
        })?;
        let data = Box::new(FfiCallbackData {
            fn_addr,
            inputs,
            output,
            ret_zero,
        });
        // The closure borrows its user data for as long
        // as it lives; the owning record below holds the
        // box beside the closure for exactly that span
        // (and drops the closure first), so the reference
        // is sound for the closure's whole life.
        let data_ref: &'static FfiCallbackData =
            unsafe { &*(&*data as *const FfiCallbackData) };
        let closure =
            libffi::middle::Closure::try_new(cif, ffi_callback_handler, data_ref)
                .map_err(|_| {
                    named(format!(
                        "real FFI call to {symbol}: libffi could not \
                         allocate the callback trampoline for {name}"
                    ))
                })?;
        let code = *closure.code_ptr() as usize;
        self.ffi_callbacks.borrow_mut().insert(fn_addr, code);
        self.ffi_trampolines.borrow_mut().insert(code, fn_addr);
        self.ffi_callback_closures
            .borrow_mut()
            .push(CallbackClosure {
                _closure: closure,
                _data: data,
            });
        Ok(code)
    }

    /// One callback argument's plan and slot (increment
    /// P3-6), shared by the function-pointer-typed
    /// positions, the pointer positions a guest function
    /// pointer value stands in, and the variadic tail:
    /// the value becomes the trampoline address for its
    /// function, a null stays null, a trampoline handed
    /// back denotes its guest function again, and a host
    /// function address passes as itself (a host callback
    /// needs no trampoline). Registration-shaped callees
    /// decline by name (see [`callback_storing_symbol`]).
    #[cfg(unix)]
    fn callback_plan(
        &self,
        symbol: &str,
        value: &Value,
    ) -> InterpResult<(FfiArgPlan, FfiSlot)> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        let trampoline = |addr: u64| -> InterpResult<(FfiArgPlan, FfiSlot)> {
            if callback_storing_symbol(symbol) {
                return Err(named(format!(
                    "real FFI call to {symbol}: {symbol} stores its \
                     callback argument for invocation after the call \
                     returns; callback trampolines serve synchronous \
                     callbacks only — the callee must invoke the \
                     callback on the calling thread before it \
                     returns (phase-3 design, section 3.5)"
                )));
            }
            let code = self.callback_trampoline(symbol, addr)?;
            Ok((
                FfiArgPlan::Scalar,
                FfiSlot::Ptr(code as *mut std::ffi::c_void),
            ))
        };
        match value {
            Value::FnPtr(addr) => trampoline(*addr),
            Value::Ref(RefTarget::Null) => Ok((
                FfiArgPlan::Direct {
                    addr: 0,
                    mark: None,
                },
                FfiSlot::Ptr(std::ptr::null_mut()),
            )),
            Value::Int(0) | Value::Uint(0) => Ok((
                FfiArgPlan::Scalar,
                FfiSlot::Ptr(std::ptr::null_mut()),
            )),
            Value::Ref(RefTarget::Address(addr)) => {
                let addr = *addr;
                if let Some(guest) =
                    self.ffi_trampolines.borrow().get(&(addr as usize)).copied()
                {
                    // The guest's own trampoline handed
                    // back: it denotes the guest function.
                    return trampoline(guest);
                }
                if self.is_host_fn_addr(addr) {
                    return Ok((
                        FfiArgPlan::Scalar,
                        FfiSlot::Ptr(addr as *mut std::ffi::c_void),
                    ));
                }
                if self.fn_name_at(addr).is_some() {
                    return trampoline(addr);
                }
                Err(named(format!(
                    "real FFI call to {symbol}: a callback argument \
                     is the address {addr:#x}, which names no guest \
                     function and no host function this run \
                     resolved, so no callback can be prepared for it"
                )))
            }
            other => Err(InterpError::type_mismatch(
                format!("real FFI call to {symbol}, a callback argument"),
                "a function pointer",
                other.kind_name(),
            )),
        }
    }

    /// Re-enter the interpreter for one guest callback
    /// (increment P3-6): marshal the host callee's
    /// arguments from their libffi slots into guest
    /// values, run the guest function through the same
    /// `call_sync` path a guest call through a function
    /// pointer takes, and marshal its return value into
    /// the trampoline's return storage. Called only from
    /// [`ffi_callback_handler`], with the re-entry
    /// context installed.
    #[cfg(unix)]
    fn invoke_guest_callback(
        &mut self,
        frames: &mut Vec<Frame>,
        data: &FfiCallbackData,
        args: *const *const std::ffi::c_void,
        ret: *mut u8,
    ) -> InterpResult<()> {
        let name = self.fn_name_at(data.fn_addr).ok_or_else(|| {
            InterpError::UnsupportedTerminator {
                kind: format!(
                    "real FFI callback: the function address {:#x} no \
                     longer names a function in the program",
                    data.fn_addr
                ),
            }
        })?;
        let mut values = Vec::with_capacity(data.inputs.len());
        for (i, ty) in data.inputs.iter().enumerate() {
            let slot = unsafe { *args.add(i) } as *const u8;
            values.push(self.callback_arg_value(ty, slot)?);
        }
        let value = self.call_sync(frames, &name, values)?;
        self.callback_return_write(frames, data, &value, ret)
    }

    /// One callback argument's guest value, read from
    /// its libffi slot (increment P3-6): the mirror of
    /// the call path's argument marshalling — a scalar
    /// reads at its width from the slot's word (through
    /// [`ffi_return_value`]'s width rules; a float reads
    /// at its own width from its own register image), a
    /// pointer is null or an address, a function pointer
    /// rebuilds as the guest function value when the
    /// word names one (or its trampoline), and an
    /// aggregate's bytes are copied into a scratch carve
    /// the codec loads the value from.
    #[cfg(unix)]
    fn callback_arg_value(
        &self,
        ty: &Ty,
        slot: *const u8,
    ) -> InterpResult<Value> {
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        if matches!(ty, Ty::FnPtr) {
            let word = unsafe { *(slot as *const u64) };
            if word == 0 {
                return Ok(Value::Ref(RefTarget::Null));
            }
            if let Some(guest) = self
                .ffi_trampolines
                .borrow()
                .get(&(word as usize))
                .copied()
            {
                return Ok(Value::FnPtr(guest));
            }
            if self.fn_name_at(word).is_some() {
                return Ok(Value::FnPtr(word));
            }
            return Ok(Value::Ref(RefTarget::Address(word)));
        }
        if is_aggregate_ty(ty) {
            let codec = Codec::new(self.program());
            let size = codec.size_of(ty).ok_or_else(|| {
                named(format!(
                    "real FFI callback: an aggregate argument of type \
                     {ty:?} has no recorded size to marshal by"
                ))
            })?;
            let align = codec.align_of(ty).unwrap_or(1);
            let id = self.alloc_insert_sized(size, align, false).ok_or_else(|| {
                named(
                    "real FFI callback: an aggregate argument's \
                     scratch allocation failed"
                        .to_string(),
                )
            })?;
            let carve = self.alloc_address(id).ok_or_else(|| {
                named(
                    "real FFI callback: an aggregate argument's \
                     scratch carve has no address"
                        .to_string(),
                )
            })?;
            let mut bytes = vec![0u8; size as usize];
            unsafe {
                std::ptr::copy_nonoverlapping(slot, bytes.as_mut_ptr(), bytes.len());
            }
            self.memory.borrow_mut().write_bytes(carve, &bytes)?;
            return codec.load(&self.memory.borrow(), carve, ty);
        }
        match ty {
            Ty::Float(FloatTy::F32) => {
                let bits = unsafe { *(slot as *const u32) };
                return Ok(Value::Float(f64::from(f32::from_bits(bits))));
            }
            Ty::Float(FloatTy::F64) => {
                let bits = unsafe { *(slot as *const u64) };
                return Ok(Value::Float(f64::from_bits(bits)));
            }
            _ => {}
        }
        let word = unsafe { *(slot as *const u64) };
        ffi_return_value(ty, [word, 0])
    }

    /// Write one callback's guest return value into the
    /// trampoline's return storage (increment P3-6): the
    /// mirror of [`Self::callback_arg_value`]. A scalar
    /// writes at its width; a reference writes the
    /// address it resolves to (a guest function value
    /// writes its trampoline); an aggregate is stored
    /// through the codec into a scratch carve whose
    /// bytes are copied out — except a value in integer
    /// form for an aggregate type, the fieldless-enum
    /// shape, whose word is the representation.
    #[cfg(unix)]
    fn callback_return_write(
        &mut self,
        frames: &[Frame],
        data: &FfiCallbackData,
        value: &Value,
        ret: *mut u8,
    ) -> InterpResult<()> {
        let ty = &data.output;
        let named = |what: String| InterpError::UnsupportedTerminator { kind: what };
        let write_word = |word: u64, bytes: usize| {
            let bytes = bytes.min(8);
            unsafe {
                std::ptr::copy_nonoverlapping(
                    word.to_ne_bytes().as_ptr(),
                    ret,
                    bytes,
                );
            }
        };
        match ty {
            Ty::Unit => Ok(()),
            Ty::Float(FloatTy::F32) => match value {
                Value::Float(f) => {
                    write_word(u64::from((*f as f32).to_bits()), 4);
                    Ok(())
                }
                other => Err(InterpError::type_mismatch(
                    "real FFI callback return",
                    "a float",
                    other.kind_name(),
                )),
            },
            Ty::Float(FloatTy::F64) => match value {
                Value::Float(f) => {
                    write_word(f.to_bits(), 8);
                    Ok(())
                }
                other => Err(InterpError::type_mismatch(
                    "real FFI callback return",
                    "a float",
                    other.kind_name(),
                )),
            },
            Ty::FnPtr => {
                let name = self
                    .fn_name_at(data.fn_addr)
                    .unwrap_or_else(|| "the callback".to_string());
                let word = match value {
                    Value::FnPtr(addr) => {
                        self.callback_trampoline(&name, *addr)? as u64
                    }
                    Value::Ref(RefTarget::Null) => 0,
                    Value::Ref(RefTarget::Address(addr)) => *addr,
                    Value::Int(0) | Value::Uint(0) => 0,
                    other => {
                        return Err(InterpError::type_mismatch(
                            "real FFI callback return",
                            "a function pointer",
                            other.kind_name(),
                        ))
                    }
                };
                write_word(word, 8);
                Ok(())
            }
            Ty::Ref(_) => {
                let word = match value {
                    Value::Ref(RefTarget::Null) => 0,
                    Value::Ref(RefTarget::Address(addr)) => *addr,
                    Value::Ref(target) => self
                        .target_address(frames, target, None)
                        .ok_or_else(|| {
                            named(
                                "real FFI callback: the returned \
                                 reference denotes storage with no \
                                 host address"
                                    .to_string(),
                            )
                        })?,
                    Value::FnPtr(addr) => {
                        let name = self
                            .fn_name_at(data.fn_addr)
                            .unwrap_or_else(|| "the callback".to_string());
                        self.callback_trampoline(&name, *addr)? as u64
                    }
                    Value::Int(v) => *v as u64,
                    Value::Uint(v) => *v as u64,
                    other => {
                        return Err(InterpError::type_mismatch(
                            "real FFI callback return",
                            "a pointer",
                            other.kind_name(),
                        ))
                    }
                };
                write_word(word, 8);
                Ok(())
            }
            _ if is_aggregate_ty(ty) => {
                let codec = Codec::new(self.program());
                let size = codec.size_of(ty).ok_or_else(|| {
                    named(format!(
                        "real FFI callback: the return type {ty:?} has \
                         no recorded size to marshal by"
                    ))
                })?;
                if codec.encodable(ty, value) {
                    let align = codec.align_of(ty).unwrap_or(1);
                    let id =
                        self.alloc_insert_sized(size, align, false).ok_or_else(|| {
                            named(
                                "real FFI callback: the return value's \
                                 scratch allocation failed"
                                    .to_string(),
                            )
                        })?;
                    let carve = self.alloc_address(id).ok_or_else(|| {
                        named(
                            "real FFI callback: the return value's \
                             scratch carve has no address"
                                .to_string(),
                        )
                    })?;
                    codec.store(&mut self.memory.borrow_mut(), carve, ty, value)?;
                    let mut bytes = vec![0u8; size as usize];
                    self.memory.borrow().read_bytes(carve, &mut bytes)?;
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            bytes.as_ptr(),
                            ret,
                            bytes.len(),
                        );
                    }
                    return Ok(());
                }
                match value {
                    Value::Int(v) => {
                        write_word(*v as u64, size as usize);
                        Ok(())
                    }
                    Value::Uint(v) => {
                        write_word(*v as u64, size as usize);
                        Ok(())
                    }
                    other => Err(named(format!(
                        "real FFI callback: the return value's form {} \
                         is not one the codec can store for type {ty:?}",
                        other.kind_name()
                    ))),
                }
            }
            _ => {
                // The remaining scalar returns (the
                // integers and bool): the value's bits at
                // the type's width.
                let size = Codec::new(self.program()).size_of(ty).unwrap_or(8);
                let word = match value {
                    Value::Bool(b) => Some(u64::from(*b)),
                    Value::Int(v) => Some(*v as u64),
                    Value::Uint(v) => Some(*v as u64),
                    _ => None,
                }
                .ok_or_else(|| {
                    InterpError::type_mismatch(
                        "real FFI callback return",
                        "an integer",
                        value.kind_name(),
                    )
                })?;
                write_word(word, size as usize);
                Ok(())
            }
        }
    }
}

/// One argument's prepared form for a real call, and
/// the record of what the call site repairs after the
/// call (increment P3-4; see
/// [`Interpreter::exec_real_ffi_resolved`]).
#[cfg(unix)]
enum FfiArgPlan {
    /// A scalar argument: nothing to repair.
    Scalar,
    /// An aggregate by value: its codec-stored image in
    /// the scratch carve at this guest address, which
    /// the call reads; the callee's copy is its own, so
    /// nothing is copied back.
    Aggregate {
        /// The carve's guest address.
        scratch: u64,
    },
    /// A pointer passing as the address itself, zero
    /// copy: the callee reads and writes the storage
    /// directly. `mark` is the extent the call-site
    /// marking records as initialised after the call,
    /// when the address names guest storage.
    Direct {
        /// The address passed.
        addr: u64,
        /// The extent to mark initialised, if any.
        mark: Option<(u64, u64)>,
    },
    /// A pointer whose pointee's authoritative form is
    /// a value: the value, codec-stored into the scratch
    /// carve at this guest address before the call, and
    /// copied back into `resolved` after it when the
    /// bytes changed (`snapshot` is the pre-call image).
    Materialised {
        /// The carve's guest address.
        scratch: u64,
        /// The pointee's size in bytes.
        size: u64,
        /// The place the pointer denotes, for copy-back.
        resolved: Resolved,
        /// The pointee's type, for the copy-back load.
        pointee: Ty,
        /// The carve's pre-call byte image.
        snapshot: Vec<Option<u8>>,
    },
}

#[cfg(unix)]
impl FfiArgPlan {
    /// The address the call actually passes for this
    /// argument, when the argument is one the callee
    /// writes through (a direct pointer, a materialised
    /// pointee's carve).
    fn call_address(&self) -> Option<u64> {
        match self {
            FfiArgPlan::Direct { addr, .. } => Some(*addr),
            FfiArgPlan::Materialised { scratch, .. } => Some(*scratch),
            _ => None,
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
/// null or an address-class reference (the caller
/// registers a foreign extent for it, increment P3-4;
/// the address itself is already the host address the
/// guest's later accesses resolve).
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
        Ty::Ref(_) | Ty::FnPtr => {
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
    #[cfg(unix)]
    fn stream_bound_variadics_are_the_stream_family() {
        for symbol in [
            "printf",
            "fprintf",
            "dprintf",
            "wprintf",
            "fwprintf",
            "__printf_chk",
            "__fprintf_chk",
            "printf@GLIBC_2.2.5",
        ] {
            assert!(stream_bound_variadic(symbol), "{symbol} must be stream-bound");
        }
        for symbol in ["snprintf", "sprintf", "vsnprintf", "sscanf", "cos"] {
            assert!(
                !stream_bound_variadic(symbol),
                "{symbol} must not be stream-bound"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn variadic_tail_types_are_the_promoted_classes() {
        use libffi::middle::Type;
        let raw = |v: &Value| {
            ffi_variadic_tail_type(v).map(|t| t.as_raw_ptr())
        };
        // `bool` promotes to `int`; integers marshal at
        // the 64-bit width of their own signedness;
        // floats as doubles; references as pointers.
        assert_eq!(raw(&Value::Bool(true)), Some(Type::i32().as_raw_ptr()));
        assert_eq!(raw(&Value::Int(-5)), Some(Type::i64().as_raw_ptr()));
        assert_eq!(
            raw(&Value::Int(i64::MAX as i128)),
            Some(Type::i64().as_raw_ptr())
        );
        assert_eq!(raw(&Value::Uint(7)), Some(Type::u64().as_raw_ptr()));
        assert_eq!(raw(&Value::Float(1.5)), Some(Type::f64().as_raw_ptr()));
        assert_eq!(
            raw(&Value::Ref(RefTarget::Null)),
            Some(Type::pointer().as_raw_ptr())
        );
        // Beyond the promoted classes: integers past 64
        // bits, aggregates, fat references, a guest
        // va_list, 128-bit floats and function pointers
        // have no tail type.
        assert_eq!(raw(&Value::Int(i128::MAX)), None);
        assert_eq!(raw(&Value::Uint(u128::MAX)), None);
        assert_eq!(raw(&Value::Tuple(vec![])), None);
        assert_eq!(
            raw(&Value::FatRef {
                base: Box::new(Value::Int(0)),
                len: 0,
            }),
            None
        );
        assert_eq!(raw(&Value::VaList(0)), None);
        assert_eq!(raw(&Value::Float128(0)), None);
        assert_eq!(raw(&Value::FnPtr(0)), None);
    }

    #[test]
    #[cfg(unix)]
    fn storing_callees_are_the_registration_family() {
        for symbol in [
            "atexit",
            "on_exit",
            "__cxa_atexit",
            "at_quick_exit",
            "pthread_atfork",
            "__cxa_atexit@GLIBC_2.2.5",
        ] {
            assert!(
                callback_storing_symbol(symbol),
                "{symbol} must be registration-shaped"
            );
        }
        for symbol in ["qsort", "bsearch", "cos", "snprintf", "atexit_handler"] {
            assert!(
                !callback_storing_symbol(symbol),
                "{symbol} must not be registration-shaped"
            );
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
        // Aggregates are the full path's shapes; 128-bit
        // scalars decline; a function pointer's type is
        // prepared by the callback route (increment P3-6),
        // not by this scalar function.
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

    #[test]
    #[cfg(unix)]
    fn foreign_ownership_reads_the_mapping() {
        // A leaked heap allocation stands in an
        // anonymous (or `[heap]`) mapping: host-heap
        // memory a guest `free` releases.
        let boxed = Box::leak(Box::new(42u64));
        assert!(foreign_is_host_heap(
            boxed as *mut u64 as u64
        ));
        // A static string stands in the binary's
        // file-backed mapping: never freed.
        static WORD: &str = "foreign-static";
        assert!(!foreign_is_host_heap(WORD.as_ptr() as u64));
    }

    #[test]
    #[cfg(unix)]
    fn bounded_c_string_len_measures_the_string() {
        static WORD: &[u8] = b"hello-ffi\0trailing";
        assert_eq!(
            bounded_c_string_len(WORD.as_ptr() as u64),
            Some(9)
        );
    }
}
