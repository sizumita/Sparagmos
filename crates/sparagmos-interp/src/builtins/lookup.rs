//! Callee-name classification: mapping canonical names to builtin kinds.



use crate::value::{FmtTrait, Value};

use super::*;

/// The index just past the first top-level `::` of a path, if
/// it has one: the end of its leading segment. A `<`-qualified
/// path (an impl path) has no leading segment to remove, and a
/// `::` inside a generic argument group does not separate
/// segments.
fn leading_segment_end(name: &str) -> Option<usize> {
    if name.starts_with('<') {
        return None;
    }
    let bytes = name.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' => depth += 1,
            b'>' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && bytes.get(i + 1) == Some(&b':') => {
                return Some(i + 2);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Whether a builtin consumes the caller-location stamp the
/// driver appends to `#[track_caller]` calls: the location
/// intrinsic (the stamp is its result) and the panic entry
/// points (the location belongs to the panic — `assert_failed`
/// and `panic_nounwind_fmt` included: the runtime notes their
/// stamps in `exec_builtin`'s pre-pass, and without the stamp
/// an assertion's report names an earlier track-caller call
/// site, or none). Other builtin-served track-caller
/// functions are not stamped, so their argument lists stay
/// as declared.
pub fn consumes_caller_location(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::CallerLocation
            | Builtin::PanicStr
            | Builtin::PanicFmt
            | Builtin::PanicAny
            | Builtin::PanicNounwindFmt
            | Builtin::AssertFailed
            | Builtin::OptionUnwrap
            | Builtin::ResultUnwrap
            | Builtin::IndexIndex
            | Builtin::IndexMut
    )
}

/// Whether a body-less call that names this builtin only by its
/// plain trait path may be served by the builtin at run time.
/// Such a call reaches the interpreter as a name with no body
/// under it (a function value like `.map(Clone::clone)`, a call
/// inside a body the converter kept in generic form, or a
/// builtin-owned definition reified to a function pointer and
/// invoked through the value): the driver collects no body for
/// a builtin-owned definition, and conversion had no impl
/// instance to resolve the name to, so the direct-call
/// conversion to `CallBuiltin` never saw it.
/// Only models that need nothing conversion bakes into a
/// `CallBuiltin` qualify — no drop glue, no caller-location
/// stamp (the fallback completion drops a trailing stamp for
/// the kinds that do not consume one, as the conversion does),
/// no generic tags. Two families meet that bar:
///
/// * The value-semantics models: they compute from the argument
///   values alone (`Clone::clone`'s tag-keyed handle cases do
///   not arise for the plain-data values these calls carry, and
///   enum comparisons order structurally, as they do for a
///   `CallBuiltin` whose discriminant table conversion could
///   not bake either).
/// * The host-state models: the process-environment, clock,
///   current-thread and standard-stream surfaces. Their
///   execution reads the argument values plus the live state
///   the interpreter itself hosts — the host process
///   environment and id, the guest's argv, the monotonic and
///   wall clocks, the current thread, the descriptor routing —
///   which is exactly the state their `CallBuiltin` execution
///   reads, so the result is the same whichever path serves
///   the call. The thread park family is deliberately not in
///   this family: it can suspend the calling thread, and the
///   name fallback's completion is a synchronous builtin
///   completion without the direct call arms' suspension
///   bookkeeping.
///
/// Anything else keeps the missing-body error.
///
/// The driver uses the same predicate from the other side: a
/// builtin-owned definition demanded *as a value* whose kind is
/// not servable here gets its real body collected instead when
/// it has one (see `value_demand_needs_body` in the driver's
/// reach walk), so a call through the value runs the body the
/// compiler would have run — drop glue and all — under the
/// plain definition name.
pub fn runtime_name_fallback(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::PartialEqEq
            | Builtin::PartialEqNe
            | Builtin::PartialCmp
            | Builtin::OrdCmp
            | Builtin::PartialOrdRel(_)
            | Builtin::RangeContains(_)
            | Builtin::CloneClone
            // The identity model: it returns its one argument
            // unchanged and needs nothing conversion bakes in,
            // so a `black_box` function item invoked through a
            // value is served exactly as a direct call is.
            | Builtin::BlackBox
            // The `Cell` value family: each arm computes
            // from the receiver value alone (the held value
            // read out of, or written through, the cell
            // reference), so a generic-form call inside a
            // kept-generic body (a `LocalKey` accessor's
            // `Cell::<T>::get`) is served exactly as a
            // `CallBuiltin` is.
            | Builtin::CellNew
            | Builtin::CellGet
            | Builtin::CellSet
            | Builtin::CellReplace
            | Builtin::CellIntoInner
            // `ToOwned::to_owned` likewise computes from the
            // argument value alone (a `str` receiver's owned
            // form is the string itself, a slice's is its
            // elements as a vector, any other modelled type's
            // is its clone). The optimized `alloc::fmt::format`
            // body reaches it only as a function item handed
            // to `FnOnce::call_once` (`args.as_str().map_or_else(
            // || format_inner(args), ToOwned::to_owned)`, taken
            // for an all-constant `format!`), and that
            // `call_once` instance has no MIR body at all, so
            // the name fallback is the only dispatch that can
            // serve the call.
            | Builtin::ToOwned
            | Builtin::WakerWake
            | Builtin::WakerWakeByRef
            | Builtin::VecNew
            | Builtin::VecWithCapacity
            // The reference-counted constructors: the model
            // builds a fresh counted allocation in the store
            // from the argument value alone — no drop glue,
            // caller-location stamp or generic tag a
            // `CallBuiltin` conversion bakes in is consumed —
            // so an `Rc::new` / `Arc::new` function item handed
            // to a combinator (`Result::map(Arc::new)` in
            // gimli's abbreviation cache) is served exactly as
            // a direct call is.
            | Builtin::RcNew
            | Builtin::ArcNew
            // Only ever invoked with the Self type recovered
            // from an impl-qualified name (`<i32 as
            // std::default::Default>::default`); the plain trait
            // path carries no type for the model to default, and
            // the interpreter's fallback rejects it there.
            | Builtin::DefaultDefault
            // The OS error function table's entries: they are
            // only ever invoked indirectly, through the table
            // `get_os_functions` hands out (their bodies are
            // std-internal and never collected), so the name
            // fallback is the only dispatch that reaches them.
            | Builtin::IoDecodeErrorKind
            | Builtin::IoFormatOsError
            | Builtin::IoIsInterrupted
            // The host-state models (see the doc comment): the
            // process-environment surface, in registry order.
            | Builtin::EnvArgs
            | Builtin::EnvArgsOs
            | Builtin::EnvVars
            | Builtin::EnvVarsOs
            | Builtin::EnvCurrentExe
            | Builtin::EnvVarInner
            | Builtin::EnvSplitPaths
            | Builtin::EnvJoinPaths
            | Builtin::EnvGetenv
            | Builtin::EnvSetenv
            | Builtin::EnvUnsetenv
            | Builtin::EnvCurrentDir
            | Builtin::EnvTempDir
            | Builtin::EnvHomeDir
            | Builtin::SysChdir
            // The host process and clock queries.
            | Builtin::CurrentExe
            | Builtin::ProcessId
            | Builtin::InstantNow
            | Builtin::SystemTimeNow
            // The current-thread queries and scheduler drains
            // (the park family can suspend and stays out).
            | Builtin::ThreadCurrent
            | Builtin::ThreadIdOf
            | Builtin::ThreadName
            | Builtin::ThreadSleep
            | Builtin::ThreadYield
            // The standard-stream constructors: handle values
            // built from the run's descriptor routing alone.
            | Builtin::Stdout
            | Builtin::Stdin
            // The default allocation-error hook: only ever
            // invoked indirectly, through the function pointer
            // `take_alloc_error_hook` hands out when no custom
            // hook is installed (its body is std-internal and
            // never collected), so the name fallback is the
            // only dispatch that reaches it.
            | Builtin::AllocErrorDefaultHook
    )
}

/// The `core::fmt` trait methods themselves, named by their
/// plain trait path (`std::fmt::Display::fmt`): an explicit
/// UFCS call in a guest body names the trait item, and for a
/// foreign `Self` type the impl instance usually has no MIR
/// body at all (std's impls are not `#[inline]`, so no body
/// reaches the metadata) — the call can only be served by the
/// structural fmt engine, which formats the receiver into the
/// captured `Formatter` argument exactly as it formats an
/// `Argument` over the same value.
///
/// These names are deliberately absent from [`lookup`], for
/// the same reason as the foreign helpers below: the registry
/// gates driver collection, and a collected impl body (a user
/// type's `fmt`, a foreign `#[inline]` instance) is the
/// faithful execution and must win. This lookup is consulted
/// only from conversion's external-callee path, where the
/// callee is already known to have no converted body and the
/// call's generic arguments (the `Self` type first) are at
/// hand for the model (conversion's path, and the
/// `CallBuiltin` dispatch in `exec_builtin`, which carries
/// the same tags). It is not part of the interpreter's
/// run-time name fallback: that path holds no type tags, and
/// the structural engine keys several shapes (a `char`, an
/// array, an ADT) on the tag.
pub fn fmt_trait_method(canonical: &str) -> Option<Builtin> {
    use FmtTrait as F;
    Some(match canonical {
        "std::fmt::Display::fmt" | "core::fmt::Display::fmt" => Builtin::FmtMethod(F::Display),
        "std::fmt::Debug::fmt" | "core::fmt::Debug::fmt" => Builtin::FmtMethod(F::Debug),
        "std::fmt::Octal::fmt" | "core::fmt::Octal::fmt" => Builtin::FmtMethod(F::Octal),
        "std::fmt::LowerHex::fmt" | "core::fmt::LowerHex::fmt" => {
            Builtin::FmtMethod(F::LowerHex)
        }
        "std::fmt::UpperHex::fmt" | "core::fmt::UpperHex::fmt" => {
            Builtin::FmtMethod(F::UpperHex)
        }
        "std::fmt::Binary::fmt" | "core::fmt::Binary::fmt" => Builtin::FmtMethod(F::Binary),
        "std::fmt::LowerExp::fmt" | "core::fmt::LowerExp::fmt" => {
            Builtin::FmtMethod(F::LowerExp)
        }
        "std::fmt::UpperExp::fmt" | "core::fmt::UpperExp::fmt" => {
            Builtin::FmtMethod(F::UpperExp)
        }
        "std::fmt::Pointer::fmt" | "core::fmt::Pointer::fmt" => Builtin::FmtMethod(F::Pointer),
        _ => return None,
    })
}

/// The `std::net::ToSocketAddrs` trait method, named by its
/// plain trait path: name resolution is std-internal (the
/// impls for the address and string types ship in the
/// distributed std without MIR bodies), so a call whose
/// `Self` instance has no converted body can only be served
/// by the net model, which resolves the receiver into the
/// modelled `vec::IntoIter<SocketAddr>` the guest iterates.
///
/// Deliberately absent from [`lookup`], for the same reason
/// as [`fmt_trait_method`]: the registry gates driver
/// collection, and a collected impl body (a guest type's own
/// `ToSocketAddrs` impl) is the faithful execution and must
/// win. This lookup is consulted only where the callee is
/// already known to have no converted body — conversion's
/// external-callee path (which carries the call's generic
/// arguments, the `Self` type first) and the `CallBuiltin`
/// dispatch in `exec_builtin`, which carries the same tags.
/// It is not part of the interpreter's run-time name
/// fallback: that path holds no type tags, and the model
/// keys nothing on a bare name alone.
pub fn net_trait_method(canonical: &str) -> Option<Builtin> {
    match canonical {
        "std::net::ToSocketAddrs::to_socket_addrs" => Some(Builtin::ToSocketAddrs),
        _ => None,
    }
}

/// Models for body-less foreign callees whose semantics are
/// fixed outside the guest program: the C helpers of
/// `rust_test_helpers` (the static library the rustc UI tests
/// link for ABI checks; its source ships in the tree at
/// `tests/auxiliary/rust_test_helpers.c`), the Win32
/// `kernel32` last-error and process-heap functions (whose
/// semantics are the documented Win32 ones, modelled over
/// the interpreter's own allocation store), and
/// `proc_macro::is_available`.
///
/// These names are deliberately absent from [`lookup`]: the
/// registry gates driver collection (a registered name's body
/// is not collected), and a guest function that merely shares
/// a helper's last path segment must keep its own body. This
/// lookup is consulted only where a callee is already known
/// to have no converted body — conversion's external-callee
/// path and the interpreter's run-time name fallback — so a
/// collected body always wins. The C symbols match on the
/// last path segment because the declaration site (the guest
/// crate's own module path) is part of the callee's name;
/// names under `std::` / `core::` / `alloc::` never match, so
/// a library function can never be mistaken for a helper.
/// Each model validates the argument values it is handed and
/// fails with an explicit error on a shape it does not know,
/// never a silently different result.
pub fn foreign_helper_lookup(canonical: &str) -> Option<Builtin> {
    if canonical == "proc_macro::is_available"
        || canonical.ends_with("::proc_macro::is_available")
    {
        return Some(Builtin::ProcMacroIsAvailable);
    }
    if canonical.starts_with("std::")
        || canonical.starts_with("core::")
        || canonical.starts_with("alloc::")
    {
        return None;
    }
    let last = canonical.rsplit("::").next().unwrap_or(canonical);
    Some(match last {
        "rust_dbg_extern_identity_u8"
        | "rust_dbg_extern_identity_u32"
        | "rust_dbg_extern_identity_u64"
        | "rust_dbg_extern_identity_double"
        | "rust_dbg_extern_identity_TwoU8s"
        | "rust_dbg_extern_identity_TwoU16s"
        | "rust_dbg_extern_identity_TwoU32s"
        | "rust_dbg_extern_identity_TwoU64s"
        | "rust_dbg_extern_identity_TwoDoubles"
        | "rust_dbg_extern_identity_FiveU16s"
        | "rust_int8_to_int32"
        | "identity" => Builtin::FfiIdentity,
        "rust_dbg_extern_return_TwoU8s"
        | "rust_dbg_extern_return_TwoU16s"
        | "rust_dbg_extern_return_TwoU32s"
        | "rust_dbg_extern_return_TwoU64s" => Builtin::FfiReturnTwo,
        "rust_dbg_extern_return_FiveU16s" => Builtin::FfiReturnFive,
        "rust_dbg_call" => Builtin::FfiDbgCall,
        "rust_dbg_static_mut_check_four" => Builtin::FfiStaticMutCheckFour,
        "rust_dbg_extern_empty_struct" => Builtin::FfiEmptyStruct,
        "rust_get_test_int" => Builtin::FfiGetTestInt,
        "rust_get_null_ptr" => Builtin::FfiGetNullPtr,
        "atol" => Builtin::LibcAtol,
        "atoll" => Builtin::LibcAtoll,
        "atoi" => Builtin::LibcAtoi,
        "strtol" => Builtin::LibcStrtol,
        "strtoll" => Builtin::LibcStrtoll,
        "strtoul" => Builtin::LibcStrtoul,
        "strtoull" => Builtin::LibcStrtoull,
        "isatty" => Builtin::LibcIsatty,
        "free" => Builtin::LibcFree,
        "lgamma_r" => Builtin::LgammaR,
        // The declaration site may name the item `lgamma` and
        // bind it to the reentrant symbol with
        // `#[link_name = "lgamma_r"]` (the shape of
        // `tests/ui/extern/lgamma-linkage.rs`): the signature
        // carries the sign pointer, which is `lgamma_r`'s.
        "lgamma" => Builtin::LgammaR,
        // The C string length, reached under its symbol
        // name by crates that declare it themselves under
        // a `#[link_name = "strlen"]` (the libc crate's own
        // declaration resolves through the qualified
        // registry instead).
        "strlen" => Builtin::LibcStrlen,
        // The process exit, reached under its versioned
        // symbol (`exit@GLIBC_2.2.5`) by raw-dylib
        // declarations; the version-stripped retry in the
        // conversion fallback lands here.
        "exit" => Builtin::ProcessExit,
        // The POSIX descriptor write and the immediate
        // process exit, declared directly by guest crates in
        // their own `extern "C"` blocks (the shape of
        // `tests/ui/abi/stack-protector.rs`, whose hijacked
        // code writes its message with `write` and leaves
        // with `_exit`): the same models the libc crate's own
        // declarations resolve to.
        "write" => Builtin::LibcWrite,
        "_exit" => Builtin::ProcessExit,
        // The file-tree walk under its versioned symbols:
        // the 2.2.5 binding predates flag validation, the
        // 2.3.3 binding validates the flag word the way
        // current glibc does. The unversioned name serves
        // a plain `#[link_name = "nftw"]` declaration with
        // the current behaviour.
        "nftw@GLIBC_2.2.5" => Builtin::LibcNftwLegacy,
        "nftw@GLIBC_2.3.3" | "nftw" => Builtin::LibcNftw,
        "rust_dbg_abi_1" => Builtin::FfiDbgAbi1,
        "rust_dbg_abi_2" => Builtin::FfiDbgAbi2,
        "rust_dbg_abi_3" => Builtin::FfiDbgAbi3,
        "rust_dbg_abi_4" => Builtin::FfiDbgAbi4,
        "get_x" => Builtin::FfiArgField { arg: 0, field: 0 },
        "get_y" => Builtin::FfiArgField { arg: 0, field: 1 },
        "get_z" => Builtin::FfiArgField { arg: 0, field: 2 },
        "get_c_many_params" => Builtin::FfiArgField { arg: 4, field: 2 },
        "get_c_exhaust_sysv64_ints" => Builtin::FfiArgField { arg: 7, field: 2 },
        "rust_dbg_new_some_u64" | "rust_dbg_new_some_u64u64" => Builtin::FfiNewSome,
        "rust_dbg_new_none_u64" | "rust_dbg_new_none_u64u64" => Builtin::FfiNewNone,
        "rust_dbg_unpack_option_u64" | "rust_dbg_unpack_option_u64u64" => {
            Builtin::FfiUnpackOption
        }
        // The Win32 kernel32 functions the guest declares in
        // its own `kernel32` module (the `extern "system"`
        // shape of the x86 stdcall ABI tests): the last-error
        // pair and the process-heap family, modelled with
        // their documented semantics (see the `Builtin`
        // variants).
        "SetLastError" => Builtin::Win32SetLastError,
        "GetLastError" => Builtin::Win32GetLastError,
        "GetProcessHeap" => Builtin::Win32GetProcessHeap,
        "HeapAlloc" => Builtin::Win32HeapAlloc,
        "HeapFree" => Builtin::Win32HeapFree,
        "rust_interesting_average" => Builtin::FfiInterestingAverage,
        "rust_valist_interesting_average" => Builtin::FfiValistInterestingAverage,
        "rust_va_list_next_i32" => Builtin::FfiVaListNextI32,
        "square" => Builtin::FfiSquare128,
        "sub" => Builtin::FfiSub128,
        "increment_all_parts" => Builtin::FfiIncrementAllParts,
        "issue_97463_leak_uninit_data" => Builtin::FfiLeakUninitData,
        _ => return None,
    })
}

/// Models for compiler intrinsics the guest crate declares
/// itself with `#[rustc_intrinsic]` (the shape of the
/// `no_core` / minicore test crates, which redeclare the
/// intrinsics they exercise instead of linking core's). The
/// declaration site's own module path is part of the callee's
/// name (`simd_bitmask::simd_bitmask`), so the registry —
/// keyed by the `core::intrinsics` spelling — never matches
/// it directly.
///
/// A compiler intrinsic's identity is its item name: rustc
/// accepts a `#[rustc_intrinsic]` declaration only under the
/// name of a real intrinsic, so the last path segment of the
/// callee's name names the intrinsic, and the registry lookup
/// of the `core::intrinsics` path built from that segment is
/// the check that the interpreter models it. Like
/// [`foreign_helper_lookup`], this lookup is deliberately
/// absent from [`lookup`]: it is consulted only where a
/// callee is already known to have no converted body (the
/// driver's demand collection, which asks only about
/// instances Stable MIR itself classifies as intrinsics,
/// conversion's external-callee path — gated on the same
/// classification, which the driver records in the program —
/// and the interpreter's name-based dispatch of the builtin
/// nodes conversion emitted), so a collected body always
/// wins over the model, and an ordinary body-less function
/// that merely shares an intrinsic's name keeps its recorded
/// conversion failure instead of being served by the model.
pub fn intrinsic_lookup(canonical: &str) -> Option<Builtin> {
    let last = canonical.rsplit("::").next().unwrap_or(canonical);
    lookup(&format!("core::intrinsics::{last}"))
        .or_else(|| lookup(&format!("core::intrinsics::simd::{last}")))
}

/// A successful `core::fmt::Result` value (`Ok(())`).
pub(super) fn fmt_result_ok() -> Value {
    Value::Enum {
        variant: 0,
        fields: vec![Value::Unit],
    }
}

/// Look a canonical callee name up in the registry, spelled
/// exactly as given; `None` when the interpreter has no model
/// for it.
/// Whether a `Write` method's `Self` type (reference markers
/// stripped) is one of the non-file receivers the interpreter
/// serves through its captured streams or an in-place append:
/// the public `std::io` stream handles and their locks, the
/// `std::sys` stdio handles the panic runtime writes through
/// directly, or a `Vec<u8>`.
pub(crate) fn stream_write_receiver(self_ty: &str) -> bool {
    let self_ty = crate::builtins::self_ty_key(self_ty);
    matches!(
        self_ty,
        "std::io::Stdout"
            | "std::io::StdoutLock"
            | "std::io::Stderr"
            | "std::io::StderrLock"
            | "std::sys::stdio::unix::Stdout"
            | "std::sys::stdio::unix::Stderr"
    ) || self_ty.starts_with("std::vec::Vec<u8")
}

/// Whether a standard-stream receiver writes to the captured
/// error stream (rather than the captured output stream).
pub(super) fn stream_is_stderr(self_ty: &str) -> bool {
    let self_ty = crate::builtins::self_ty_key(self_ty);
    matches!(
        self_ty,
        "std::io::Stderr"
            | "std::io::StderrLock"
            | "std::sys::stdio::unix::Stderr"
    )
}

/// Whether this call is a file-I/O builtin node: a `Read` /
/// `Write` / `Seek` method whose `Self` is `std::fs::File`
/// (or a child-process pipe handle, whose value is a
/// file-table id like `File`'s), or one of `File`'s inherent
/// handle methods. Conversion
/// emits builtin nodes for exactly these calls (see
/// `file_io_terminator` in mir_convert); the inherent names
/// are File-unique, and the trait names are gated on the
/// `Self` type so other receivers keep their collected
/// bodies. The `Write` methods additionally serve the
/// standard-stream and `Vec<u8>` receivers (see
/// `stream_write_receiver`), whose writes the interpreter
/// models through its captured streams / an in-place append.
pub(crate) fn is_file_io_call(name: &str, generic_args: &[String]) -> bool {
    let name_cow = crate::builtins::io_spelling(name);
    let name = &*name_cow;
    match name {
        "std::fs::File::metadata"
        | "std::fs::File::try_clone"
        | "std::fs::File::sync_all"
        | "std::fs::File::sync_data"
        | "std::fs::File::set_len" => true,
        "std::io::Read::read"
        | "std::io::Read::read_exact"
        | "std::io::Read::read_to_end"
        | "std::io::Read::read_to_string"
        | "std::io::Read::read_buf"
        | "std::io::Read::read_buf_exact"
        | "std::io::Seek::seek"
        | "std::io::Seek::rewind"
        | "std::io::Seek::stream_position" => {
            let self_ty = generic_args
                .first()
                .map(|tag| {
                    crate::builtins::self_ty_key(
                        tag.trim_start_matches("&mut ")
                            .trim_start_matches('&')
                            .trim(),
                    )
                })
                .unwrap_or("");
            // A child's piped output handles are files in the
            // interpreter's table (see `ProcessSpawned`), so
            // their reads go through the same arms as `File`'s;
            // the standard input handle is a file-table entry
            // too (see `Builtin::Stdin`).
            self_ty == "std::fs::File"
                || matches!(
                    self_ty,
                    "std::process::ChildStdout"
                        | "std::process::ChildStderr"
                        | "std::io::Stdin"
                        | "std::io::StdinLock"
                )
        }
        "std::io::Stdin::read_line" => true,
        "std::io::BufRead::read_line"
        | "std::io::BufRead::read_until" => {
            let self_ty = generic_args
                .first()
                .map(|tag| {
                    crate::builtins::self_ty_key(
                        tag.trim_start_matches("&mut ")
                            .trim_start_matches('&')
                            .trim(),
                    )
                })
                .unwrap_or("");
            matches!(
                self_ty,
                "std::io::Stdin" | "std::io::StdinLock"
            )
        }
        "std::io::Write::write"
        | "std::io::Write::write_all"
        | "std::io::Write::flush" => {
            let self_ty = generic_args
                .first()
                .map(|tag| {
                    crate::builtins::self_ty_key(
                        tag.trim_start_matches("&mut ")
                            .trim_start_matches('&')
                            .trim(),
                    )
                })
                .unwrap_or("");
            self_ty == "std::fs::File"
                || stream_write_receiver(self_ty)
                || self_ty == "std::process::ChildStdin"
        }
        _ => false,
    }
}

/// Whether this call name is a `std::io::Read` / `Write`
/// leaf method on a `std::net::TcpStream` receiver: the
/// stream I/O diversion (see `file_io_terminator` in
/// `mir_convert` and `exec_stream_io` in `builtins::net`).
/// Like the file I/O names, these are deliberately absent
/// from `lookup`: conversion emits a builtin node only for
/// the `TcpStream` Self type, and every other receiver's
/// bodies are collected as usual.
pub(super) fn is_stream_io_call(
    name: &str,
    generic_args: &[String],
) -> bool {
    let name_cow = crate::builtins::io_spelling(name);
    let name = &*name_cow;
    if !matches!(
        name,
        "std::io::Read::read"
            | "std::io::Read::read_vectored"
            | "std::io::Write::write"
            | "std::io::Write::write_vectored"
            | "std::io::Write::flush"
    ) {
        return false;
    }
    let self_ty = generic_args
        .first()
        .map(|tag| {
            crate::builtins::self_ty_key(
                tag.trim_start_matches("&mut ")
                    .trim_start_matches('&')
                    .trim(),
            )
        })
        .unwrap_or("");
    self_ty == "std::net::TcpStream"
}

/// Look a canonical callee name up in the registry.
///
/// The registry is dispersed over the builtin family modules:
/// each family owns a registration fragment (its `<family>_lookup`
/// function) holding one contiguous slice of the name table, and
/// this function chains the fragments in registry order, so the
/// first fragment that serves a name wins, exactly as the first
/// matching arm of the historical single match did. A name no
/// fragment serves falls to the two helper resolvers the table's
/// fallback arm always delegated to.
pub fn lookup(canonical: &str) -> Option<Builtin> {
    None
        .or_else(|| io_lookup(canonical))
        .or_else(|| env_lookup(canonical))
        .or_else(|| fs_lookup(canonical))
        .or_else(|| ffi_lookup(canonical))
        .or_else(|| fs_sys_lookup(canonical))
        .or_else(|| sys_pipe_lookup(canonical))
        .or_else(|| net_lookup(canonical))
        .or_else(|| process_exit_lookup(canonical))
        .or_else(|| io_stream_lookup(canonical))
        .or_else(|| fmt_lookup(canonical))
        .or_else(|| iterators_lookup(canonical))
        .or_else(|| sync_lookup(canonical))
        .or_else(|| backtrace_lookup(canonical))
        .or_else(|| thread_lookup(canonical))
        .or_else(|| time_lookup(canonical))
        .or_else(|| direct_intrinsic_lookup(canonical))
        .or_else(|| harness_lookup(canonical))
        .or_else(|| panic_hook_lookup(canonical))
        .or_else(|| time_now_lookup(canonical))
        .or_else(|| hash_lookup(canonical))
        .or_else(|| random_lookup(canonical))
        .or_else(|| command_lookup(canonical))
        .or_else(|| io_error_lookup(canonical))
        .or_else(|| command_api_lookup(canonical))
        .or_else(|| raw_fd_lookup(canonical))
        .or_else(|| time_arith_lookup(canonical))
        .or_else(|| thread_api_lookup(canonical))
        .or_else(|| spin_lookup(canonical))
        .or_else(|| mpsc_lookup(canonical))
        .or_else(|| from_lookup(canonical))
        .or_else(|| waker_lookup(canonical))
        .or_else(|| deref_lookup(canonical))
        .or_else(|| path_lookup(canonical))
        .or_else(|| ranges_lookup(canonical))
        .or_else(|| strings_lookup(canonical))
        .or_else(|| panic_lookup(canonical))
        .or_else(|| str_search_lookup(canonical))
        .or_else(|| catch_unwind_lookup(canonical))
        .or_else(|| equality_lookup(canonical))
        .or_else(|| defaults_lookup(canonical))
        .or_else(|| string_lookup(canonical))
        .or_else(|| alloc_shim_lookup(canonical))
        .or_else(|| as_ref_lookup(canonical))
        .or_else(|| vec_boxed_lookup(canonical))
        .or_else(|| string_mut_lookup(canonical))
        .or_else(|| str_lookup(canonical))
        .or_else(|| into_lookup(canonical))
        .or_else(|| box_lookup(canonical))
        .or_else(|| vec_lookup(canonical))
        .or_else(|| iter_guard_lookup(canonical))
        .or_else(|| str_predicate_lookup(canonical))
        .or_else(|| iter_misc_lookup(canonical))
        .or_else(|| cell_lookup(canonical))
        .or_else(|| pointer_lookup(canonical))
        .or_else(|| primitives_lookup(canonical))
        .or_else(|| atomics_lookup(canonical))
        .or_else(|| assert_intrinsics_lookup(canonical))
        .or_else(|| overflow_checks_lookup(canonical))
        .or_else(|| volatile_lookup(canonical))
        .or_else(|| ptr_lookup(canonical))
        .or_else(|| simd_lookup(canonical))
        .or_else(|| num_pow_lookup(canonical))
        .or_else(|| slice_sort_lookup(canonical))
        .or_else(|| int_inherent_lookup(canonical))
        .or_else(|| from_str_lookup(canonical))
        .or_else(|| alloc_lookup(canonical))
        .or_else(|| feature_detect_lookup(canonical))
        .or_else(|| libc_alloc_lookup(canonical))
        .or_else(|| signals_lookup(canonical))
        .or_else(|| libc_io_lookup(canonical))
        .or_else(|| libc_sys_lookup(canonical))
        .or_else(|| f16_lookup(canonical))
        .or_else(|| rc_arc_lookup(canonical))
        .or_else(|| unicode_lookup_slow(canonical))
        .or_else(|| float_intrinsic_lookup(canonical))
        .or_else(|| float_method(canonical))
}

/// The `(element tag, inline capacity)` of a
/// `smallvec::SmallVec<[T; N]>` self-type tag, or `None` when
/// the tag does not denote a SmallVec over an array (the
/// `Array` implementation in use).
/// The tag may carry the naming crate's prefix
/// (`<caller>::smallvec::SmallVec<[...]>`), as rendered tags do
/// when the type is named through an explicit `extern crate`
/// item; from inside the crate's ordinary consumers the bare
/// path is spelled. Both spellings denote the same ADT.
pub(super) fn smallvec_array_arg(self_ty: &str) -> Option<(String, usize)> {
    let args = if let Some(rest) = self_ty.strip_prefix("smallvec::SmallVec<") {
        rest
    } else {
        let (head, tail) = self_ty.split_once("::")?;
        if head.is_empty()
            || !head
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return None;
        }
        tail.strip_prefix("smallvec::SmallVec<")?
    };
    // `args` is the array argument plus the closing `>` of the
    // SmallVec argument list: `[T; N]>`.
    if !args.starts_with('[') || !args.ends_with('>') {
        return None;
    }
    let bytes = args.as_bytes();
    let mut depth = 0i64;
    let mut close = None;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'[' | b'<' => depth += 1,
            b']' | b'>' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    if close != args.len() - 2 {
        return None;
    }
    let inner = &args[1..close];
    let mut depth = 0i64;
    let mut semi = None;
    for (i, &b) in inner.as_bytes().iter().enumerate() {
        match b {
            b'[' | b'<' => depth += 1,
            b']' | b'>' => depth -= 1,
            b';' if depth == 0 => semi = Some(i),
            _ => {}
        }
    }
    let semi = semi?;
    let cap: usize = inner[semi + 1..].trim().parse().ok()?;
    Some((inner[..semi].trim().to_string(), cap))
}

/// The value of one scalar element of type `tag` whose
/// storage bytes are `bytes` (little-endian, the element's own
/// width). `None` for a tag that names no scalar element type.
pub(super) fn scalar_elem_value(tag: &str, bytes: &[u8]) -> Option<Value> {
    let mut buf = [0u8; 16];
    buf[..bytes.len()].copy_from_slice(bytes);
    let bits = u128::from_le_bytes(buf);
    Some(match tag {
        "u8" => Value::Uint(bits & 0xff),
        "u16" => Value::Uint(bits & 0xffff),
        "u32" => Value::Uint(bits & 0xffff_ffff),
        "u64" | "usize" => Value::Uint(bits & 0xffff_ffff_ffff_ffff),
        "u128" => Value::Uint(bits),
        "i8" => Value::Int(i128::from(bits as u8 as i8)),
        "i16" => Value::Int(i128::from(bits as u16 as i16)),
        "i32" => Value::Int(i128::from(bits as u32 as i32)),
        "i64" | "isize" => Value::Int(i128::from(bits as u64 as i64)),
        "i128" => Value::Int(bits as i128),
        "bool" => Value::Bool(bytes.first().copied().unwrap_or(0) != 0),
        "char" => Value::Uint(bits & 0xffff_ffff),
        "f16" => Value::Float(crate::mir_convert::f16_to_f64(bits as u16)),
        "f32" => {
            Value::Float(crate::f128::f32_bits_to_f64_exact(bits as u32))
        }
        "f64" => Value::Float(f64::from_bits(bits as u64)),
        "f128" => Value::Float128(bits),
        _ => return None,
    })
}

/// The `usize` a scalar value holds, when it holds one.
pub(super) fn value_as_usize(value: &Value) -> Option<usize> {
    match value {
        Value::Uint(n) => usize::try_from(*n).ok(),
        Value::Int(n) => usize::try_from(*n).ok(),
        _ => None,
    }
}

/// The `(pointer, length)` a spilled SmallVec's data word
/// holds: the enum form's `Heap` variant carries the pair as
/// its two fields; the union form's heap field (index 1) is
/// the pair itself, a two-element tuple. The pointer sits
/// inside a `NonNull` one-field wrapper.
pub(super) fn smallvec_heap_parts(data: &Value) -> Option<(Value, usize)> {
    let Value::Enum {
        variant, fields, ..
    } = data
    else {
        return None;
    };
    let (ptr_field, len_field) = if *variant == 1 && fields.len() == 2 {
        (fields[0].clone(), fields[1].clone())
    } else {
        match fields.get(1) {
            Some(Value::Tuple(pair)) if pair.len() == 2 => {
                (pair[0].clone(), pair[1].clone())
            }
            Some(Value::Enum { fields: pair, .. }) if pair.len() == 2 => {
                (pair[0].clone(), pair[1].clone())
            }
            _ => return None,
        }
    };
    let mut ptr = ptr_field;
    for _ in 0..2 {
        match &ptr {
            Value::Enum { fields, .. } if fields.len() == 1 => {
                ptr = fields[0].clone();
            }
            _ => break,
        }
    }
    if !matches!(ptr, Value::Ref(_)) {
        return None;
    }
    let len = value_as_usize(&len_field)?;
    Some((ptr, len))
}

/// Look a canonical callee name up in the registry, tolerating
/// a crate-qualified spelling. A callee reached through an
/// extern crate the referencing crate links (and possibly
/// renames) itself carries that crate's name in front of the
/// defining path -- `vec_macro_no_std::alloc::alloc::__rust_alloc`
/// for a `#![no_std]` crate with `extern crate alloc`, or
/// `krate::other::alloc::handle_alloc_error` through
/// `extern crate std as other`. The item is the same one the
/// unprefixed spelling names, so when the full spelling matches
/// nothing, retry with leading path segments removed, one at a
/// time. A name that matches nothing that way is retried once
/// more with an inherent impl segment removed (see
/// [`inherent_method_flattened`]). Names that match as spelled
/// are unaffected, and a collected body still wins over a
/// builtin wherever the driver collects one. All builtin-name
/// consumers go through this entry point; [`lookup`] is the
/// exact-spelling registry behind it.
pub fn lookup_qualified(canonical: &str) -> Option<Builtin> {
    if let Some(kind) = lookup_stripped(canonical) {
        return Some(kind);
    }
    // The inherent-method spelling of a library item whose
    // module spelling the registry claims: a function defined
    // both as a module item and as an inherent method of the
    // primitive type the module is named for (`core::str`'s
    // free `from_utf8` and `core::str::<impl str>::from_utf8`,
    // the method delegating to the free function) is one item
    // pair with one semantics, but the two spellings name two
    // definitions, and only the module spelling was registered
    // -- a caller inside the library that names the method
    // (the buffered readers' shared `read_line` tail is the
    // case that exposed it) found no claim and no collectable
    // body. Retry with the impl segment removed, so a claim on
    // either spelling serves both. Exact spellings (and the
    // crate-qualified retries below) always win first, so a
    // name registered under its own method spelling is
    // unaffected.
    let flattened = inherent_method_flattened(canonical)?;
    lookup_stripped(&flattened)
}

/// [`lookup`] with the crate-qualified retries of
/// [`lookup_qualified`]: the exact spelling first, then the
/// spelling with leading path segments removed one at a time.
fn lookup_stripped(canonical: &str) -> Option<Builtin> {
    if let Some(kind) = lookup(canonical) {
        return Some(kind);
    }
    let mut rest = canonical;
    while let Some(pos) = leading_segment_end(rest) {
        rest = &rest[pos..];
        if let Some(kind) = lookup(rest) {
            return Some(kind);
        }
    }
    None
}

/// The module spelling of an inherent-method callee name:
/// `core::str::<impl str>::from_utf8` with the `::<impl str>`
/// segment removed. `None` when the name carries no inherent
/// impl segment -- a trait implementation's segment names
/// the trait (`<impl Trait for T>`), and its methods belong
/// to the trait rather than to a module item, so those names
/// never flatten.
fn inherent_method_flattened(canonical: &str) -> Option<String> {
    let start = canonical.find("::<impl ")?;
    let open = start + "::".len();
    let bytes = canonical.as_bytes();
    let mut depth = 0usize;
    let mut close = None;
    for (i, byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    if canonical[open + 1..close].contains(" for ") {
        return None;
    }
    let mut out = String::with_capacity(canonical.len());
    out.push_str(&canonical[..start]);
    out.push_str(&canonical[close + 1..]);
    Some(out)
}

/// Whether the builtin claim on `canonical` belongs to one
/// of the families phase 2 of the execution-model migration
/// (Issue #1163) has retired when the driver converts against
/// a MIR sysroot (the driver's `--mir-sysroot`):
///
/// - the print/`fmt` entry family: the print entry points
///   (`std::io::_print` / `_eprint` and the panic path's
///   `attempt_print_to_*`), `core::fmt`'s entry points
///   (`fmt::write`, `fmt::format`, the `Arguments`
///   constructors, the integer digit writers), the
///   `Formatter` surface those entry points run against, and
///   the `Debug` builders that surface serves;
/// - the io / process-lifecycle family below that surface:
///   the process exit and abort entry points, the standard
///   stream constructors and their locks, and the output
///   capture plumbing `print_to` consults. What those bodies
///   bottom out in — the libc read/write/exit layer — stays
///   claimed at the shim boundary in every configuration;
/// - the alloc container family: the `Vec` and `String`
///   surfaces, the `Box` constructors and the borrowed
///   B-tree iteration entries, whose bodies build and
///   grow the containers over the `RawVec` storage the
///   allocator shim boundary serves and navigate the
///   tree's node storage;
/// - the `str` UTF-8 conversion: `from_utf8` under both its
///   spellings (the module item and the inherent method that
///   delegates to it). The claim itself is what the buffered
///   readers' `read_line` tail needs in every other
///   configuration; under a MIR sysroot both spellings'
///   bodies are std's own, collected and executed like any
///   other definition's;
/// - the panic-report family: `core::panicking`'s
///   `assert_failed` and its non-generic leaf
///   `assert_failed_inner`, and the `assert_failed` helpers
///   nested in `Vec::remove` and `Vec::insert_mut`. Their
///   bodies are ordinary guest code -- they format the
///   report (the operands through the real `fmt` machinery)
///   and bottom out in the panic entry points
///   (`panic_fmt` / `panic_nounwind_fmt`), which are the
///   shim boundary and stay claimed in every configuration.
/// - the iterator-enrolment family: the source-iterator
///   constructors (`<[T]>::iter`, the `slice::Iter` /
///   `IterMut` slice views, `<[T]>::windows`, `str::chars`,
///   `str::bytes`, `iter::empty`), whose bodies build the
///   iterators' real field layouts over the source storage
///   the address model denotes, so the collected step and
///   consumer bodies the conversion and demand enrol for
///   the family's tags (see `enrolled_source_iterator_tag`)
///   read the state those bodies wrote. The adapter and
///   consumer trait leaves themselves are not claimed by
///   kind; they enrol per iterator type, through the same
///   tags.
///
/// - the path surface family: the `Path` extraction and
///   query surface (`parent` / `file_name` / `file_stem` /
///   `extension` under both of their registry claims, the
///   prefix queries, `is_absolute`, the `is_file` / `is_dir`
///   metadata queries), the `PathBuf` construction and
///   mutation surface (`new` / `with_capacity`, `push` /
///   `_push`, `pop`, the extension and file-name setters,
///   `join` / `_join`, `with_extension`, `to_path_buf`,
///   `into_boxed_path`), the `components` constructor, and
///   the `std::sys::path` `absolute` entry. Their bodies are
///   byte manipulation over the path's `OsStr` byte
///   representation, which the real `PathBuf` layout (an
///   `OsString` over the `Vec<u8>` storage the alloc family
///   already executes) carries unchanged; the metadata
///   queries bottom out in the `std::sys::fs` layer, which
///   stays claimed at the shim boundary in every
///   configuration, and the `components` state the
///   constructor builds is the real cursor layout, stepped
///   by the collected step bodies (see
///   `path_components_iterator_tag`). The lossy-conversion
///   entry over path bytes (`to_string_lossy`) is a
///   different claim and stays claimed in every
///   configuration.
/// - the cell family: the `Cell` and `RefCell` surfaces,
///   whose bodies are field accesses over the real layout
///   (the `UnsafeCell` value slot, and for `RefCell` the
///   borrow flag the `Ref` / `RefMut` guards hold a
///   reference to and release from their own drop glue).
///   What those bodies bottom out in on a double borrow --
///   `panic_already_borrowed`, a leaf that formats the
///   report and calls the panic entry -- is not one of the
///   family's kinds and stays claimed in every
///   configuration, like the panic entry itself.
/// - the time arithmetic family: the `Duration`
///   constructors and the `Instant` / `SystemTime`
///   checked arithmetic and elapsed-time surface --
///   pure value arithmetic over the stored (seconds,
///   nanoseconds) pairs, bottoming out in the clock
///   readings (`Instant::now` / `SystemTime::now`),
///   which stay claimed at the shim boundary in every
///   configuration.
/// - the C string family: the `CStr` constructors and
///   conversions (`from_bytes_with_nul`,
///   `from_bytes_until_nul`, `to_str`, `to_string_lossy`)
///   and the `CString` conversion surface
///   (`from_vec_unchecked`, `from_raw`, `into_string`),
///   whose bodies are ordinary `core` / `alloc` code over
///   the byte storage. What those bodies bottom out in --
///   the allocator entry points and the runtime `strlen`
///   leaf the `from_raw` length recomputation calls --
///   stays claimed at the shim boundary in every
///   configuration. One family member stays claimed
///   (see `mir_std_cstr_kind`): `CString::new`'s
///   specialization entry, whose composition with the
///   retired `into_boxed_c_str` still stops over the
///   specialization-built buffer.
/// - the `str` / `OsStr` residual surface: the inherent
///   `str` methods whose bodies are byte-level reads and
///   slices over the string's own storage (length, the
///   byte view, the prefix / suffix pattern predicates,
///   the whitespace and pattern trims), the second
///   `from_utf8` claim, and the `OsStr` ASCII-case and
///   lowercasing leaves, whose bodies run over the OS
///   string's byte form. The members that stay claimed
///   are named in `mir_std_str_surface_kind`'s docs.
/// - the `str` pattern search machinery: the
///   `StrSearcher` constructor, whose real body builds
///   the search state over the haystack's own storage,
///   and the family's byte search (`memchr` /
///   `memrchr`), whose real bodies scan the haystack
///   word at a time over its byte storage (see
///   `mir_std_str_search_kind`).
/// - the comparison / `Option` / `Result` leaf family:
///   the `PartialEq` / `PartialOrd` / `Ord` method claims,
///   whose models compare structurally (the derived
///   semantics), and the `Option` / `Result` inherent
///   leaves (`unwrap`, `is_some` / `is_none`, `is_ok` /
///   `is_err`, `take`). Their real bodies are the impl
///   bodies the compiler itself selected for each call --
///   derived, hand-written and primitive alike -- running
///   on the real-address memory model; the failure leaves
///   they bottom out in are the panic-report family's,
///   retired above -- `Result`'s from the start, and
///   `Option`'s `unwrap_failed` with this family, whose
///   retirement is what makes the leaf reachable from a
///   body-served caller at all.
/// - the fs entry family: the `std::fs` whole-file
///   read / read_to_string / write inners, the open
///   and create entries, and the `DirEntry` file-name
///   and metadata accessors (see `mir_std_fs_kind`).
///   Their bodies compose the `File` surface over the
///   `OpenOptions` entry and bottom out in libc leaves
///   -- `open64`, `mkdir`, `dirfd`, the stat calls and
///   the `statx` syscall -- which the libc shim layer
///   serves as host calls, inside the shim boundary.
///   Of the census family only the `DirEntry` path
///   accessor stays claimed: its body stops copying
///   the entry's `Arc` field out of the aggregate the
///   directory snapshot builds. The `std::sys::fs`
///   layer under the family stays claimed at the shim
///   boundary in every configuration.
/// - the index family: the `Index` / `IndexMut` method
///   claims, whose models read the receiver as a
///   sequence and compute the index-failure reports
///   themselves through the shared message helpers.
///   Their real bodies are the impl bodies the compiler
///   itself selected for each call -- the slice, array,
///   `Vec`, `String` and `str` impls, a map's key
///   lookup, a guest's own impl -- running on the
///   real-address memory model; the failure leaves they
///   bottom out in are the panic-report family's,
///   retired above with this family, whose retirement
///   is what makes the leaves reachable from a body at
///   all (the models raised the reports in their place).
/// - the `fmt` trait-method leaf: the `core::fmt`
///   trait methods themselves (`Display::fmt`,
///   `Debug::fmt`, the radix / exponent / pointer
///   traits) named by their plain trait path, which
///   the structural fmt engine serves when a UFCS
///   call's `Self` instance has no converted body.
///   The claim is deliberately absent from `lookup`
///   (see `fmt_trait_method`), so the family's kinds
///   reach this predicate through that lookup
///   instead. Under a MIR sysroot the selected impl
///   body is demanded for every instance a converted
///   body names -- std's impls and a guest's own
///   alike -- and conversion binds it in place of
///   the engine, so a body-less call in that
///   configuration keeps its missing-body failure
///   rather than being answered structurally.
/// - the unicode property table family: the
///   `core::unicode::unicode_data` skiplist lookup
///   claims, whose models replay core's `skip_search`
///   over the property modules' own table statics.
///   Their real bodies are the same walk -- each
///   module's `#[inline(never)]` `lookup_slow`,
///   bottoming out in the shared const-generic
///   `skip_search` -- over the same statics, which the
///   program seeds at real addresses; the sysroot's
///   always-encode-mir build carries the bodies the
///   shipped rmeta omits (see `mir_std_unicode_kind`).
/// - the io `BufGuard` leaf: `BufWriter::flush_buf`'s
///   guard method, whose model reads the guard's two
///   fields and answers the unwritten tail of the buffer
///   itself. Its real body is the same read over the
///   guard's real layout, bottoming out in the index
///   family's retired slice-index bodies.
/// - the `Barrier` pair: the constructor and the
///   rendezvous, whose models keep a barrier table
///   keyed by a handle value the constructor seeds.
///   Their real bodies build the barrier's layout
///   over the nonpoison `Mutex` and the futex
///   `Condvar` and run the generation protocol over
///   it, bottoming out in the futex wait / wake
///   claims and the contended sys-lock paths, which
///   stay claimed at the shim boundary in every
///   configuration. The pair retires together: the
///   modelled rendezvous consumes the handle value
///   the modelled constructor produces, so neither
///   kind retires alone.
/// - the `Deref` / conversion leaf family: the
///   `Deref::deref`, `DerefMut::deref_mut`,
///   `AsRef::as_ref` and `AsMut::as_mut` method
///   claims, whose models answer with a view of
///   the receiver the runtime computed itself, and
///   the `ToOwned::to_owned` conversion claim.
///   Their real bodies are the impl bodies the
///   compiler selected for each call, and across
///   the measured matrix they agree with the
///   models exactly. The cluster's one remaining
///   claim (`Clone::clone`) stays claimed in every
///   configuration, for the measured reasons
///   recorded at `mir_std_deref_convert_kind`; the
///   `From::from` / `Into::into` conversions
///   retire there too, now that the consumption of
///   their bodies' counted-handle products runs
///   native-identical.
/// - the memory / pointer leaf family: `mem::drop`,
///   the `ptr::null` constructors and the
///   `ManuallyDrop::new` constructor (see
///   `mir_std_mem_leaf_kind`). Their siblings stay
///   claimed for measured reasons: the swap pair
///   (`mem::swap`, `ptr::swap_nonoverlapping`),
///   whose bodies' byte-chunk exchange is now
///   exact over scalar-shaped storage but stops
///   over a handle's pointer word and over `Vec`
///   values (see `mir_std_mem_leaf_kind`). The
///   slice rotation branches (`ptr_rotate_gcd` /
///   `ptr_rotate_swap`) retire in this
///   configuration through their claim's own
///   mechanism, the conversion diversion (see
///   `ptr_rotate_terminator` in `mir_convert`):
///   the diversion disengages under a MIR sysroot
///   and the branches' bodies serve, now that the
///   byte view denominates the chunk dereferences
///   of the exchange's byte form against the
///   element storage. The names stay out of this
///   predicate: retiring them here is measured to
///   change the service of the text rotation
///   composition (the rotation of a `Vec<String>`
///   panics), so the diversion alone carries the
///   retirement.
/// - the `Default::default` leaf: the plain trait
///   path claim, retired per method across every
///   impl the compiler selected (see
///   `mir_std_default_leaf_kind`).
/// - the `hint::must_use` leaf: the identity body
///   runs like any other (see
///   `mir_std_hint_leaf_kind`).
/// - the `FnPtr` leaf family: `addr`, and the
///   `as_ptr` / `from_ptr` lang items, whose
///   compiler-synthesised instances the conversion
///   binds in place of the address models (see
///   `mir_std_fn_ptr_leaf_kind`).
/// - the `Waker` wake pair: `Waker::wake` /
///   `wake_by_ref` and the `LocalWaker`
///   counterparts (see `mir_std_waker_kind`).
/// - the `dyn Any` leaf family: `is`,
///   `downcast_ref` / `downcast_mut` and the
///   by-value `downcast` of the `dyn Any` types
///   (see `mir_std_dyn_any_kind`). Their bodies
///   dispatch through `Any::type_id`, which the
///   driver's payload vtable demand now puts in
///   the program for every payload type a body
///   can raise, so a caught payload's downcast
///   runs under the bodies exactly as a
///   body-built receiver's does.
///
/// One family measured in the leaves2 tranche stays
/// claimed, for a measured reason recorded in the
/// tranche's battery (`driver_leaves2_retire`):
/// the `FromStr::from_str` claim, whose float
/// surface's Lemire path calls a helper the
/// collection skips (its table's array length is a
/// named constant the type conversion cannot
/// evaluate).
///
/// Under that configuration the family's bodies are collected
/// from std's own MIR and executed like any other body; the
/// claims stay in the registry because every other
/// configuration still serves these calls with the models —
/// retirement is a property of the conversion configuration,
/// not of the name. The family is judged by the claimed
/// [`Builtin`] kind, so a name enters or leaves the family
/// only by changing which model claims it.
pub fn mir_std_retires_claim(canonical: &str) -> bool {
    matches!(
        lookup_qualified(canonical).or_else(|| fmt_trait_method(canonical)),
        Some(kind) if mir_std_fmt_kind(kind)
            || mir_std_io_kind(kind)
            || mir_std_str_kind(kind)
            || mir_std_alloc_kind(kind)
            || mir_std_panic_kind(kind)
            || mir_std_iter_kind(kind)
            || mir_std_path_kind(kind)
            || mir_std_cell_kind(kind)
            || mir_std_time_kind(kind)
            || mir_std_cstr_kind(kind)
            || mir_std_str_surface_kind(kind)
            || mir_std_str_search_kind(kind)
            || mir_std_cmp_kind(kind)
            || mir_std_fs_kind(kind)
            || mir_std_index_kind(kind)
            || mir_std_fmt_method_kind(kind)
            || mir_std_unicode_kind(kind)
            || mir_std_buf_guard_kind(kind)
            || mir_std_barrier_kind(kind)
            || mir_std_deref_convert_kind(kind)
            || mir_std_range_kind(kind)
            || mir_std_mem_leaf_kind(kind)
            || mir_std_default_leaf_kind(kind)
            || mir_std_hint_leaf_kind(kind)
            || mir_std_fn_ptr_leaf_kind(kind)
            || mir_std_waker_kind(kind)
            || mir_std_from_str_kind(kind)
            || mir_std_dyn_any_kind(kind)
    )
}

/// The [`Builtin`] kinds of the `str` / `OsStr` residual
/// surface (see [`mir_std_retires_claim`]): the inherent
/// `str` methods whose real bodies are byte-level reads
/// and slices over the string's own storage, the second
/// `from_utf8` claim, and the `OsStr` ASCII leaves.
///
/// - `len` / `is_empty` read the fat pointer's length
///   word; `as_bytes` re-denominates the same storage as
///   a byte slice (its body is a transmute of the
///   reference);
/// - `starts_with` / `ends_with` run the `Pattern`
///   prefix / suffix predicates, which are byte
///   comparisons over the two strings for every pattern
///   shape (`&str`, `char`, `&[char]`, closures and
///   function items alike);
/// - `contains` runs `Pattern::is_contained_in`,
///   including core's `simd_contains` fast path for
///   needles of 2..=32 bytes: the stop the remaining-
///   claims census recorded for it -- constructing the
///   `Simd` probes over a value the splat left in
///   integer form -- no longer reproduces, because the
///   fast path's block loads are the same unaligned
///   loads over byte-denominated storage the shared
///   load judgements price exactly (see
///   `mir_std_str_search_kind`), and the splat's probe
///   values are consumed exactly by the lane
///   comparisons and bitmask reductions over them.
///   Measured exact against the native compiler for
///   every needle length 2..=32, present and absent,
///   over literal, body-built and sub-sliced haystacks
///   and needles, including the tail-aligned final
///   block, the degenerate all-equal-byte probe shapes
///   and multi-byte needles (see the family's battery);
/// - `trim` and its sides run the whitespace trim over
///   the real `char::is_whitespace` tables, and the
///   `trim_matches` family runs the pattern searcher's
///   own stepping (the `TwoWaySearcher` state the
///   modelled constructor builds in core's real field
///   shape);
/// - `FromUtf8` is the second claim on
///   `std::str::from_utf8`: the registry chain resolves
///   the name to `StrFromUtf8` (the `fs` fragment's arm
///   precedes the `strings` fragment's), so this kind is
///   the shadowed registration, and listing it here is
///   the lookup-path alignment that keeps the two
///   registrations retired together -- if the shadowing
///   arm is ever removed, the surviving claim retires
///   under this configuration instead of silently
///   re-activating the model;
/// - the `OsStr` leaves (`to_ascii_lowercase`, the
///   in-place ASCII case pair) run over the OS string's
///   byte-denominated form;
/// - `as_bytes_mut` and the in-place ASCII case pair
///   (whose bodies are the byte view's own index writes
///   and case loop over `as_bytes_mut`'s result) run
///   over the byte-element form the mutable byte view's
///   cast re-denominates the string's storage into (see
///   `ir::Rvalue::StrToBytes`): the `*mut str` to
///   `*mut [u8]` cast inside the bodies is a pointer
///   cast, and the conversion now answers it with that
///   re-denomination, exactly as the modelled
///   `StrAsBytesMut` rewrites the receiver's cell
///   before handing the same view out -- so the bodies'
///   index writes land in the element form and the
///   string readers coerce it back to text undisturbed;
/// - `to_uppercase` / `to_lowercase` run the real
///   conversion tables, including the packed
///   multi-character branch (U+FB00, U+1FB3 and their
///   kin), whose `[u16; 3]` mapping rides `array::map`:
///   that machinery's element hand-off reads the
///   wrapper local whole through the byte view, which
///   prices a place by the instance its own recorded
///   size denotes when the bare ADT name alone decides
///   none (see `byte_view_place_base_ty`), so the
///   branch's per-element reads compose exactly. The
///   kinds also claim the `char` spellings: the model
///   never served those (a `char` argument is not
///   string data, and the claim refuses it in every
///   configuration), and under this configuration the
///   constructor body builds the real iterator state,
///   whose stepping belongs to the modelled iterator
///   state machine's enrolment, not to this family --
///   the shapes that step it stop at that gate in
///   every configuration, as they stopped at the
///   model before.
///
/// - `into_boxed_os_str` runs the real rebuild: the
///   body's `Box<[u8]>`-to-`Box<OsStr>` transmute is a
///   fat-pointer identity through the pointer-wrapper
///   chain, which the conversion serves under this
///   configuration (see `fat_ptr_chain_meta` in the
///   transmute conversion): both chains bottom out at
///   a fat pointer with the same length metadata, so
///   the value carries over and the body's own box
///   serves every reader. (In the default
///   configuration the cast stays unserved -- the
///   models there store form-specific box contents
///   their readers distinguish -- and the claim's
///   model serves the method, as before.)
fn mir_std_str_surface_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::StrLen
            | Builtin::StrIsEmpty
            | Builtin::StrAsBytes
            | Builtin::StrTrim(_)
            | Builtin::StrStartsWith
            | Builtin::StrEndsWith
            | Builtin::StrTrimMatches(_)
            | Builtin::FromUtf8
            | Builtin::OsStrToAsciiLowercase
            | Builtin::OsStrMakeAsciiCase(_)
            | Builtin::ToUppercase
            | Builtin::ToLowercase
            | Builtin::StrAsBytesMut
            | Builtin::StrMakeAsciiCase(_)
            | Builtin::OsStringIntoBoxedOsStr
            | Builtin::StrContains
    )
}

/// The [`Builtin`] kinds of the `str` pattern search
/// machinery (see [`mir_std_retires_claim`]): the
/// `StrSearcher` constructor for the `&str` pattern
/// and the family's byte search (`memchr` / `memrchr`).
///
/// The constructor's body builds core's
/// `StrSearcher { haystack, needle, searcher }` in its
/// real field shape -- the `Empty` and `Byte` payloads
/// and the `TwoWay` payload with the
/// critical-factorization preprocessing
/// `TwoWaySearcher::new` computes -- and the collected
/// `Searcher` step bodies (and the modelled matches /
/// split steps that read the same state) run over the
/// state the body itself built, in place of the
/// modelled constructor that filled the same fields by
/// hand. The searcher's stepping is byte-wise, so the
/// body runs exactly over every needle shape (empty,
/// one-byte, periodic and long-period alike).
///
/// The byte search's real bodies scan the haystack
/// word at a time for haystacks of sixteen bytes or
/// more, loading machine words over the haystack's
/// byte-denominated storage through
/// `ptr::read_unaligned` and plain dereferences: those
/// loads are exact now that the shared load judgements
/// price a word load over byte storage by the storage's
/// own bytes -- the per-body instance resolution that
/// names the wrapper instantiation a body actually
/// mentions, the span pricing over a stored-element
/// array, and the byte composition of a shaped load
/// over a byte-priced block -- where on the base commit
/// they answered the byte at the load's position alone
/// (`(*(bytes.as_ptr() as *const u64)).read_unaligned()`
/// over a `[u8; 8]` yielded `0x0000000000000001` where
/// the bytes assemble to `0x0807060504030201`), so a
/// body-served scan hit only at word starts and in the
/// scalar tail. (The `memrchr_aligned` helper the
/// `char` searcher's backward step calls carries the
/// same claim as `memrchr` -- it is that function's
/// non-`#[inline]` delegate, with no body in the
/// shipped rmeta -- and retires with it; served by
/// its real body under the sysroot it bottoms out in
/// the same scan, so a backward `char` search over a
/// long haystack is exact by the same fix.)
fn mir_std_str_search_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::StrSearcherNew | Builtin::Memchr { .. })
}

/// The [`Builtin`] kinds of the alloc container family
/// (see [`mir_std_retires_claim`]): the `Vec` and `String`
/// surfaces, the `Box` constructors and the
/// reference-counted handles' constructors and
/// raw-pointer conversions (`Rc` / `Arc` `new` and the
/// `from_raw` of `Rc`, `Arc` and `Weak`) -- the operations
/// that build, grow and convert the heap containers over
/// their `RawVec` storage, and the counted allocations
/// whose `from_raw` bodies rebuild the handle by stepping
/// back over the allocation's counter prefix (the address
/// model's negative-offset rebase carries that
/// reconstruction; the rebuilt handle is the form the
/// claimed `Deref` serves). The allocator entry points
/// those bodies bottom out in (`__rust_alloc` and its
/// siblings, the allocation-error path, the `Layout`
/// constructor) are the shim boundary and stay claimed in
/// every configuration. The borrowed B-tree iteration
/// entries (`BTreeMap::iter` / `keys` / `values` and
/// `BTreeSet::iter`) are retired here: their real bodies
/// build the node-range state over the tree's node storage
/// -- storage the map's own (unclaimed) bodies already
/// build in the real layout -- and the collected step
/// bodies navigate it, the arrangement the hash
/// collections' iteration has always used (the hash
/// entries were never claimed). The
/// `SpecExtend` specialization entry is retired here: with
/// the `Vec` by-value `IntoIterator` construction also
/// retired (its body is demanded under this configuration,
/// see the driver's reach rules), the iterator state the
/// entry's body projects is the real field layout, and the
/// body runs its `as_slice` + `append_elements` chain from
/// std's own MIR. The nested
/// collect entry (`SpecFromIterNested::from_iter`, in both
/// its default and `TrustedLen` impls) is retired here:
/// its bodies run the real `with_capacity` + first-element
/// write + `spec_extend` chain from std's own MIR. The
/// in-place collect entry (`from_iter_in_place`) shares
/// this kind's model in the default configuration: it is
/// reached only through a function-pointer constant (the
/// const-selected pointer inside the `SpecFromIter`
/// specialization for an in-place-collectible source), a
/// route the conversion pre-empts there. Under this
/// configuration the pre-emption is lifted for that route
/// too: the driver's reach walk demands the body chain
/// behind the constant (the `SourceIter` /
/// `in_place_collect` machinery), the conversion binds
/// the collected bodies, and the entry's allocation
/// reuse -- observable through the collected vector's
/// `capacity()` -- executes from std's own MIR. The
/// dedicated `SpecFromIter<T, IntoIter<T>> for Vec<T>`
/// short circuit (the `Vec::from_parts` reuse behind a
/// plain by-value `Vec` collect) is bound the same way:
/// the consumer pre-emption stands down for exactly that
/// (target, source) pair under this configuration.
/// `String::from_utf8_lossy` is not
/// part of this family either: it retires with the `str`
/// UTF-8 conversion family (see `mir_std_str_kind`), its
/// real body looping over the `Utf8Chunks` iterator whose
/// step the conversion serves from its collected body
/// under this configuration. The `ToString::to_string`
/// entry is retired here: the trait's default body (and
/// the `str` specialisation) run `fmt::write` over a real
/// `String` sink from std's own MIR, so a guest `Display`
/// body executes against the collected `Formatter`
/// machinery like any body-served formatting. One measured
/// limit rides on other families' machinery, not on this
/// body: a `Display` body that reads through a pointer
/// displaced from its value's start (`Ipv4Addr`'s) stops
/// in this configuration exactly where the same body's
/// `println!` already stops. The
/// lossy-conversion entry (`ToStringLossy`: `OsStr` /
/// `Path` / `CStr`) is a different claim and stays
/// claimed in every configuration.
fn mir_std_alloc_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::VecNew
            | Builtin::VecPush
            | Builtin::VecExtendFromSlice
            | Builtin::VecLen
            | Builtin::VecIsEmpty
            | Builtin::VecWithCapacity
            | Builtin::VecFromElem
            | Builtin::VecReserve
            | Builtin::VecTryReserve
            | Builtin::VecShrink
            | Builtin::VecSetLen
            | Builtin::VecAsPtr
            | Builtin::VecExtendTrusted
            | Builtin::VecCapacity
            | Builtin::VecIntoBoxedSlice
            | Builtin::VecFromIterNested
            | Builtin::VecSpecExtend
            | Builtin::SliceToVec
            | Builtin::StringNew
            | Builtin::StringWithCapacity
            | Builtin::StringLen
            | Builtin::StringIsEmpty
            | Builtin::StringCapacity
            | Builtin::StringAsStr
            | Builtin::StringAsBytes
            | Builtin::StringIntoBytes
            | Builtin::StringAsMutVec
            | Builtin::StringLeak
            | Builtin::StringIntoBoxedStr
            | Builtin::StringPushStr
            | Builtin::StringPush
            | Builtin::StringInsert
            | Builtin::StringInsertStr
            | Builtin::StringRemove
            | Builtin::StringTruncate
            | Builtin::StringPop
            | Builtin::StringClear
            | Builtin::StringRetain
            | Builtin::StringReplaceRange
            | Builtin::StringSplitOff
            | Builtin::StringReserve
            | Builtin::StringTryReserve
            | Builtin::StringFromUtf8
            | Builtin::ToStringToString
            | Builtin::BoxNew
            | Builtin::BoxNewUninit
            | Builtin::BoxAssumeInitIntoVec
            | Builtin::BTreeIter
            | Builtin::BTreeKeys
            | Builtin::BTreeValues
            | Builtin::RcNew
            | Builtin::ArcNew
            | Builtin::RcFromRaw
            | Builtin::ArcFromRaw
            | Builtin::WeakFromRaw
    )
}

/// The [`Builtin`] kinds of the `str` UTF-8 conversion
/// family (see [`mir_std_retires_claim`]): the one model
/// serving `str::from_utf8` under its module and
/// inherent-method spellings alike, and the lossy
/// conversion entry. The lossy entry's real body is a
/// loop over the `Utf8Chunks` iterator; that iterator's
/// step is not one of the modelled state machine's, so
/// the conversion prefers its collected body under this
/// configuration (see `str_lossy_iterator_tag`), which
/// is what lets the entry retire here rather than stay
/// claimed the way it did while the step was
/// model-served.
fn mir_std_str_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::StrFromUtf8 | Builtin::StringFromUtf8Lossy)
}

/// The [`Builtin`] kinds of the iterator-enrolment
/// family (see [`mir_std_retires_claim`]): the
/// source-iterator constructors and the slice views --
/// `<[T]>::iter`, the `Iter` / `IterMut` `as_slice` /
/// `into_slice` / `as_mut_slice` views, `<[T]>::windows`,
/// `str::chars`, `str::bytes` and `iter::empty`. Their
/// real bodies assemble the iterator state over the
/// source storage itself (a front element pointer and
/// the past-the-end pointer the address model denotes,
/// the string's own byte storage for the `str` pair), in
/// the field layouts the modelled constructors imitate;
/// with the claims retired, the step and consumer bodies
/// the enrolment tags name execute against that state
/// instead of the modelled state machine's snapshot
/// states, which no real body reads faithfully (the
/// `Formatter::pad` walk over a `Chars` state is the
/// measured case). The `IterMut` constructor
/// (`<[T]>::iter_mut`) has no claim to retire -- its body
/// is collected in every configuration -- so the mutable
/// iterator enrols through its steps and views alone.
///
/// The driving consumers (`count`, `nth`, `fold`,
/// `try_fold`, `for_each`, `collect` and
/// `FromIterator::from_iter`) retire on the same terms:
/// their real bodies only drive the (still claimed) step
/// and hint claims over the receiver state, so every
/// state form the modelled constructors build is consumed
/// exactly as the modelled drivers consumed it.
///
/// The step and hint kinds themselves (`next`,
/// `next_back`, `size_hint`, the exact-size `len`) and
/// the `into_iter` constructor retire since the
/// end-pointer formation judgement landed: over a
/// zero-sized element type, std's own `vec::IntoIter`
/// encoding carries the remaining count in the end
/// pointer's ADDRESS (a `wrapping_byte_add` over the
/// dangling buffer pointer, the count recovered by
/// subtracting the pointers' addresses), while the
/// model's state forms spelled that position as an
/// element index over the zero-sized root, whose address
/// the address model prices at the root's base -- so the
/// real step and hint bodies read an empty range (the
/// measured `vec![(); 4].into_iter()` shape: hint
/// (0, Some(0)), next None, while `count`, driving a
/// different body path, answered exactly). The formation
/// now carries the displacement as a byte offset when
/// the position ranges over a fat value on a dangling
/// base with nonzero length -- the value form of a
/// zero-sized root, whose elements occupy no storage
/// (see the `RefTarget::Value` arm of `offset_target`
/// in `interp/address.rs`) -- and the pricing paths
/// already honour a byte displacement over such a root,
/// so the real bodies run native-identical over the
/// measured surface: the `vec![(); 4]` step, back-step,
/// hint, len, count, collect and nth matrix, and the
/// sized direct-`next` shape the same retirement cures
/// (the modelled step's real-layout arm declined
/// address-based pointers, and its fallback arm stopped
/// on the six-field state the real constructor builds).
/// The proof battery is `driver_zstform_retire.rs`.
fn mir_std_iter_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::SliceIter
            | Builtin::SliceIterAsSlice
            | Builtin::SliceWindows
            | Builtin::StrChars
            | Builtin::StrBytes
            | Builtin::IterEmpty
            | Builtin::IteratorCount
            | Builtin::IteratorNth
            | Builtin::IteratorFold
            | Builtin::IteratorTryFold
            | Builtin::IteratorForEach
            | Builtin::IteratorCollect
            | Builtin::FromIteratorFromIter
            | Builtin::IntoIter
            | Builtin::IteratorNext
            | Builtin::IteratorNextBack
            | Builtin::IteratorSizeHint
            | Builtin::IteratorLen
    )
}

/// The [`Builtin`] kinds of the panic-report family
/// (see [`mir_std_retires_claim`]): the failure-report
/// entry points whose real bodies format the report and
/// call the (still claimed) panic entry. `assert_failed`
/// and `assert_failed_inner` share one kind, so both
/// spellings retire together; the `Vec` helpers are the
/// nested functions inside `Vec::remove` / `insert_mut`,
/// whose bodies are a single formatted `panic!` over their
/// two scalar arguments. The report leaves whose callers
/// are themselves body-served retire with them:
/// `Result::expect`'s leaf `unwrap_failed` (its message
/// formats the error through the real `fmt` machinery),
/// the radix guard behind `from_str_radix`, the integer
/// logarithm's nonpositive-argument guard, the sort
/// machinery's total-order guard, the `Arc` counter
/// overflow guard behind `Weak::upgrade`, and
/// `copy_from_slice`'s length-mismatch entry -- each body
/// selects or formats its message from its arguments and
/// bottoms out in the panic entry, so std's own branch
/// order, wording and report location replace the
/// models' copies.
///
/// `Option`'s `unwrap_failed` joins the family here:
/// while the `Option::unwrap` method claim stood, the
/// method model raised the report itself and no
/// converted body ever called the leaf, so the leaf
/// stayed claimed in every configuration; with the
/// method claim retired (see `mir_std_cmp_kind`), the
/// collected `unwrap` body calls the leaf, and the
/// leaf's own body -- a single `panic!` with the
/// caller's location -- produces the report. The
/// slice / string index-failure entries
/// (`slice_index_fail`, `slice_error_fail` and the
/// `RangeError` forwarder) join the family the same
/// way: while the `Index` method claims stood, the
/// index models raised the reports themselves through
/// the shared message helpers and no converted body
/// ever called the leaves; with the method claims
/// retired (see `mir_std_index_kind`), the collected
/// index impl bodies call the leaves, and the leaves'
/// own bodies -- a branch on the range against the
/// length, then a `panic!` with the caller's
/// location -- produce the reports, so std's own
/// branch order and wording replace the helpers'
/// copies. One family member still stays claimed in
/// every configuration: `panic_already_borrowed`,
/// which the `RefCell` borrow model shadows the same
/// way. The panic entry points themselves are the
/// shim boundary and stay claimed (see
/// [`mir_std_retires_claim`]).
fn mir_std_panic_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::AssertFailed
            | Builtin::VecRemoveAssertFailed
            | Builtin::VecInsertAssertFailed
            | Builtin::OptionUnwrapFailed
            | Builtin::ResultUnwrapFailed
            | Builtin::FromAsciiRadixPanic
            | Builtin::PanicForNonpositiveArgument
            | Builtin::PanicOnOrdViolation
            | Builtin::PanicArcOverflow
            | Builtin::LenMismatchFail
            | Builtin::SliceIndexFail
            | Builtin::SliceErrorFail
            | Builtin::RangeErrorReport
    )
}

/// The [`Builtin`] kinds of the path surface family
/// (see [`mir_std_retires_claim`]): the prefix queries,
/// the absoluteness query and the metadata queries (which
/// bottom out in the `std::sys::fs` layer that stays
/// claimed, as designed), the `components` constructor,
/// the `Path` -> `PathBuf` conversion, and the extraction
/// entries (`parent`, `file_name`, `file_stem`,
/// `extension`, in both claim routes). The filesystem
/// entry points proper (the `std::fs` operations) are
/// the fs entry family's (see `mir_std_fs_kind`); the
/// `std::sys::fs` layer both families bottom out in is
/// not part of either and stays claimed.
///
/// The extraction entries serve from their collected
/// bodies: their `split_file_at_dot` guard reinterprets
/// the file name's last two bytes as one word, a read
/// the denomination fixes serve -- an array-typed read
/// at an indexed position over a byte-denominated value
/// base composes the consecutive elements the place's
/// type names (see `byte_view_indexed_array_load`), and
/// `flatten_scalar` packs a text value through a
/// byte-array shape as it packs the byte form. A
/// `parent` read over an allocation-backed base (a
/// boxed path) serves since the projection composition
/// folds an index step followed by a byte displacement
/// over a byte-denominated base into the position the
/// pair denotes (see `compose_projection`); a
/// `file_name` read over the same base serves since
/// the unsized-transmute work (the transmute
/// conversion's wrapper-chain identity carries the
/// fat pointer through the extraction body's cast
/// unchanged); a `file_stem` read over the same base
/// serves since the element-block projection
/// translation prices its displaced scan reads (see
/// the mutation entries below). An `extension` read
/// over the same base serves in isolation but still
/// stops in the name / stem / extension sequence over
/// one boxed value, in the slice-elements read over
/// the form the earlier reads leave behind. The boxed
/// conversion itself (`PathBufIntoBoxedPath`) serves
/// from its body: its recorded stop was the following
/// `parent` read the composition now prices.
///
/// The mutation entries (`PathBufNew`, `PathBufPush`,
/// `PathBufSetFileName`, `PathJoin`, `SysPathAbsolute`,
/// `PathBufPop`, `PathBufSetExtension`) serve from
/// their collected bodies since three denomination
/// judgements landed:
///
/// * The constant index in `_push`'s inlined
///   `as_encoded_bytes().last()` resolves against the
///   fat pointer's length: a field step into an unsized
///   slice tail (a one-field wrapper chain ending in a
///   slice) keeps the fat length the deref step
///   recorded, instead of dropping it and pricing the
///   index against the descended first byte, which has
///   no length (see the `Field` arm of the place
///   projection in `interp/places.rs`).
/// * The backward scans (`Components`'
///   `parse_next_component_back`,
///   `rsplit_file_at_dot`) read bytes through pointers
///   displaced in bytes from an element position of
///   the buffer's element block: the element-block
///   projection translation folds such a displacement
///   into the block position it denotes -- behind
///   position-zero steps (an element-0 step, a
///   field-0 entry of the pointee's wrapper chain),
///   behind a leading element step whose field-0
///   entries follow, priced in the block's recorded
///   element width, and iterated to a fixed point,
///   because a scan over a sub-slice composes one
///   displacement on another (see
///   `elem_block_projection`).
/// * `_set_extension`'s truncate length is pointer
///   address arithmetic (the stem end's address minus
///   the buffer start's): an element block's address
///   prices through the same translation, walked from
///   the block's element sequence (the recorded type,
///   else a sequence of the recorded element width),
///   where the generic walks denominate an element
///   step by the leaf type alone and a type-erased
///   (unit) leaf denominates nothing, collapsing the
///   position onto the trailing displacement (see the
///   `Alloc` arm of `target_address`).
///
/// `PathWithExtension` serves from its body since
/// three further judgements landed over the buffer
/// form `_with_extension` builds (a `with_capacity`
/// allocation filled by `extend_from_slice_unchecked`'s
/// bulk copy), which close the census family:
///
/// * The stem end's address: the buffer's stored data
///   pointer spells its target through the
///   position-zero wrapper chain (an element-0 step
///   and the field-0 entries of the pointee's wrapper
///   chain), a spelling the element-block translation
///   leaves structural, so the address walk declined
///   to the generic walks, which cannot price field
///   steps over a byte element, and the pointer fell
///   back to the constant region -- a different address
///   space from the block's displaced positions, so
///   `_set_extension`'s truncate length read as the
///   buffer's whole length and the new extension
///   appended instead of replacing. A target whose
///   translated projection is wholly position-zero
///   steps prices at the block's own base address
///   (see the `Alloc` arm of `target_address`).
/// * The `== b".."` guard's two-byte load over the
///   file name the operation sliced out of the buffer:
///   an array-typed place over a byte-denominated
///   element block composes the consecutive bytes at
///   the position its steps denote -- index steps and
///   byte displacements summing, one-field wrapper
///   steps transparent -- from the block's stored
///   value, or, for a block whose storage never took
///   a value form (the bulk-copied buffer itself),
///   from guest memory under the recorded width-1
///   denomination and the allocator's recorded layout
///   (see `byte_view_indexed_array_load`). The
///   ordinary projection answered the one byte at the
///   position, and the guard's transmute met a scalar
///   where the array shape belongs.
/// * The same guard's comparison route: a sequence
///   element read over a sub-slice target composes
///   the window's own offset into the element step,
///   as the trailing-index composition composes its
///   start (see the window arm of
///   `seq_element_target`); composing the bare index
///   read the buffer's head bytes where the window's
///   bytes belong, and the guard silently misjudged
///   over any buffer-backed slice.
///
fn mir_std_path_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::PathStartsWith
            | Builtin::PathEndsWith
            | Builtin::PathIsAbsolute
            | Builtin::PathIsFile
            | Builtin::PathIsDir
            | Builtin::PathComponents
            | Builtin::PathToPathBuf
            | Builtin::PathPart(..)
            | Builtin::PathBufIntoBoxedPath
            | Builtin::PathBufPush
            | Builtin::PathBufPop
            | Builtin::PathBufSetExtension
            | Builtin::PathBufSetFileName
            | Builtin::PathJoin
            | Builtin::PathBufNew
            | Builtin::SysPathAbsolute
            | Builtin::PathWithExtension
    )
}

/// The [`Builtin`] kinds of the fs entry family
/// (see [`mir_std_retires_claim`]): the `std::fs`
/// whole-file read / read_to_string / write inners,
/// the open and create entries, and the `DirEntry`
/// file-name and metadata accessors. Their bodies run
/// std's own composition -- the capacity probe, the
/// read loop, the UTF-8 check that makes
/// `read_to_string`'s failure a body-built error with
/// std's own message, the open-options flag assembly,
/// the statx probe and its `fstatat` fallback -- over
/// the surfaces below them.
///
/// What the bodies bottom out in is the libc syscall
/// layer, which the shim serves as host calls: the
/// open entry reaches `open64` (registered as
/// `LibcOpen`: the host open, whose descriptor enters
/// the file table as itself), the create entry
/// reaches `mkdir` (`LibcMkdir`), and the entry
/// metadata body reaches `dirfd` (`LibcDirfd`: the
/// read_dir snapshot's stream word is the directory's
/// own table descriptor, whose recorded root the stat
/// resolution joins the entry name onto), the
/// `fstatat64` / `fstat64` leaves and the `statx`
/// number of the raw `syscall` entry. The `DirEntry`
/// accessors read std's real entry layout, which the
/// modelled `ReadDir` snapshot builds (see
/// `dir_entry_value`): the shared `Arc<InnerReadDir>`
/// handle, the minimal dirent and the owned `CString`
/// name.
///
/// One kind of the census family stays claimed even
/// under the sysroot: `DirEntryPath`. Its body reads
/// the layout, then copies the entry's `Arc` field
/// out of the aggregate, and that copy reads back as
/// the bare address word instead of the handle
/// aggregate (a handle allocation nested in a
/// shim-built aggregate; an `Arc` field a guest body
/// builds itself copies fine).
fn mir_std_fs_kind(kind: Builtin) -> bool {
    matches!(
        kind,
            | Builtin::FsReadInner
            | Builtin::FsReadToStringInner
            | Builtin::FsWriteInner
            | Builtin::DirEntryFileName
            | Builtin::FsOpen
            | Builtin::FsDirCreate
            | Builtin::DirEntryMetadata
            | Builtin::DirEntryPath
    )
}

/// The [`Builtin`] kinds of the cell family (see
/// [`mir_std_retires_claim`]): the `Cell` surface and the
/// `RefCell` surface. The real bodies are field accesses
/// over the types' own layout -- `Cell` is an `UnsafeCell`
/// around the value; `RefCell` adds the borrow flag (itself
/// a `Cell`) whose count the `Ref` / `RefMut` guards the
/// borrow entries construct hold and release through their
/// own collected drop glue, so the flag's state transitions
/// execute exactly as std performs them. The double-borrow
/// leaf those bodies call (`panic_already_borrowed`) is a
/// panic-report leaf, not a cell kind: it stays claimed in
/// every configuration.
fn mir_std_cell_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::CellNew
            | Builtin::CellGet
            | Builtin::CellSet
            | Builtin::CellReplace
            | Builtin::CellIntoInner
            | Builtin::RefCellNew
            | Builtin::RefCellBorrow
            | Builtin::RefCellBorrowMut
            | Builtin::RefCellTryBorrow
            | Builtin::RefCellTryBorrowMut
            | Builtin::RefCellGetMut
            | Builtin::RefCellReplace
            | Builtin::RefCellAsPtr
    )
}

/// The [`Builtin`] kinds of the time arithmetic family
/// (see [`mir_std_retires_claim`]): the `Duration`
/// constructors and the `Instant` / `SystemTime` checked
/// arithmetic and elapsed-time surface. Their bodies are
/// pure value arithmetic over the stored (seconds,
/// nanoseconds) pairs; the only leaves they bottom out in
/// are the clock readings (`Instant::now` /
/// `SystemTime::now`), which are the shim boundary and
/// stay claimed in every configuration, so the values the
/// bodies compute over are the readings the claims
/// produce, in the layout the constant decoder already
/// gives them. Two behaviours the real bodies restore
/// over the models' copies, both measured against the
/// native compiler: `Instant::duration_since` and
/// `Instant::elapsed` saturate at zero when the other
/// instant is the later one, where the models still
/// raise the pre-saturation panic; and `SystemTime`'s
/// checked subtraction admits results before the Unix
/// epoch, where the models' shared pair subtraction
/// rejects a negative seconds count. Those divergences
/// are the default configuration's remainders (the
/// models serve every other configuration unchanged);
/// under a MIR sysroot the bodies' own branch order
/// replaces them.
fn mir_std_time_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::DurationNew
            | Builtin::DurationFromSecs
            | Builtin::DurationFromMillis
            | Builtin::DurationFromMicros
            | Builtin::DurationFromNanos
            | Builtin::TimeCheckedAdd(_)
            | Builtin::TimeCheckedSub(_)
            | Builtin::InstantDurationSince
            | Builtin::InstantCheckedDurationSince
            | Builtin::InstantSaturatingDurationSince
            | Builtin::InstantElapsed
            | Builtin::SystemTimeDurationSince
            | Builtin::SystemTimeElapsed
    )
}

/// The [`Builtin`] kinds of the C string family
/// (see [`mir_std_retires_claim`]): the `CStr`
/// constructors and conversions and the `CString`
/// conversion surface. Their bodies are ordinary
/// `core` / `alloc` code over the byte storage: the
/// NUL validation walks behind `from_bytes_with_nul`
/// and `from_bytes_until_nul`, the UTF-8 validation
/// behind `to_str` and `into_string` (the latter's
/// error hands the string back), the lossy conversion,
/// `from_vec_unchecked`'s trailing-NUL append, and
/// `from_raw`'s length recomputation and owned-box
/// rebuild. The leaves those bodies bottom out in stay
/// claimed in every configuration: the allocator entry
/// points, and the runtime `strlen` (`LibcStrlen`) the
/// `from_raw` body's length walk calls -- the FFI
/// boundary proper is phase 3 (Issue #1164) and is not
/// part of this family.
///
/// `into_boxed_c_str` runs the real rebuild: the
/// body's `Box<[u8]>`-to-`Box<CStr>` transmute is a
/// fat-pointer identity through the pointer-wrapper
/// chain, which the conversion serves under this
/// configuration (see `fat_ptr_chain_meta` in the
/// transmute conversion): both chains bottom out at
/// a fat pointer with the same length metadata, so
/// the value carries over and the body's own box
/// serves every reader. (In the default configuration
/// the cast stays unserved -- the models there store
/// form-specific box contents their readers
/// distinguish -- and the claim's model serves the
/// method, as before.)
///
/// `CString::new`'s specialization entry
/// (`CStringSpecNewImpl`) serves from its bodies
/// (the specialized bodies for `&str` and `&[u8]`,
/// and the default body -- whose `Into<Vec<u8>>`
/// conversion the `From::from` model serves for
/// reference sources as well): every measured direct
/// consumer runs native-identical (`to_bytes`,
/// `into_string`, equality, the `NulError` path and
/// its rendering, and the `CStr` / `CString` `Debug`
/// bodies, whose one stop was the formatting walk's
/// first length, cured by the pointer-cast
/// conversion's byte-string-DST judgement naming
/// `ByteStr` beside `CStr` / `OsStr` / `Path`). The
/// composition with the family's own retired
/// `into_boxed_c_str` -- recorded as stopping over a
/// byte displaced from a value boundary in the
/// specialization-built buffer -- no longer
/// reproduces: the displaced reads it named price
/// through the byte view's compositions over
/// byte-denominated element blocks (see
/// `byte_view_indexed_array_load`), and the boxed
/// value's byte-slice iteration and displaced index
/// reads serve over the body-built buffer.
fn mir_std_cstr_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::CStrFromBytesWithNul
            | Builtin::CStrFromBytesUntilNul
            | Builtin::CStrToStr
            | Builtin::CStrToStringLossy
            | Builtin::CStringFromVecUnchecked
            | Builtin::CStringFromRaw
            | Builtin::CStringIntoString
            | Builtin::CStringIntoBoxedCStr
            | Builtin::CStringSpecNewImpl

    )
}

/// The [`Builtin`] kinds of the comparison / `Option` /
/// `Result` leaf family (see [`mir_std_retires_claim`]):
/// the comparison trait methods and the `Option` /
/// `Result` inherent leaves. The claims are keyed by the
/// trait item / inherent method name, so retirement is
/// per method, not per instance: under a MIR sysroot the
/// reach walk demands the selected impl body for every
/// instance a converted body names, exactly as it does
/// for the other families, and conversion binds the body
/// in place of the structural model. The
/// `Option::unwrap` body bottoms out in
/// `core::option::unwrap_failed`, retired with the
/// panic-report family above now that this family's
/// retirement makes the leaf reachable from a body at
/// all (see `mir_std_panic_kind`). The `Result::unwrap`
/// body bottoms out in `core::result::unwrap_failed`,
/// retired with the same family, so its error is
/// formatted by the real `fmt` machinery.
/// The [`Builtin`] kinds of the `Deref` / conversion
/// leaf family (see [`mir_std_retires_claim`]): the
/// `Deref::deref`, `DerefMut::deref_mut`,
/// `AsRef::as_ref` and `AsMut::as_mut` method claims,
/// the `ToOwned::to_owned` conversion claim, and the
/// `Clone::clone` claim (which stays claimed in
/// every configuration; see the record at the end
/// of this comment). The
/// claims are keyed by the trait item name, so
/// retirement is per method, not per instance: under
/// a MIR sysroot the reach walk demands the selected
/// impl body for every instance a converted body
/// names -- std's impls and a guest's own alike --
/// and conversion binds the body in place of the view
/// the model computed. Across the measured matrix
/// (explicit calls, function-item values, the string /
/// vector / boxed / handle / guard receivers) the
/// bodies agree with the models exactly.
///
/// The `ToOwned` claim retires on the strength of
/// the body-built-product consumption judgements:
/// the products the real conversion bodies build (a
/// slice `to_owned`'s `Vec<String>` above all) carry
/// their elements in the real aggregate form, and a
/// consumer's fat pointer into an element's bytes is
/// formed as a place inside the header aggregate
/// with an element index appended, which the value
/// walk priced as field access over the header. The
/// shaped scalar load and the slice element read now
/// price such an index through the buffer the
/// header's pointer field names (see
/// `header_buffer_ptr` in the projection code), so
/// the `Debug` bodies, the byte readers and the
/// equality walks over the products run
/// native-identical. (An array receiver's
/// `to_owned` completes under this configuration
/// too, and a nested-collection `to_owned` as well;
/// the default configuration's model still stops at
/// the array assignment. The nested-collection
/// CLONE still stops inside the integer `Display`
/// machinery on an uninitialised read, recorded
/// with the `Clone` claim below.)
///
/// The `From::from` / `Into::into` claims retire
/// with this family. The two
/// measured blockers in the counted handles' own
/// conversion bodies -- both in the bulk copy
/// that fills the handle inner's value field --
/// are closed in `exec_copy_nonoverlapping`:
///
/// - `Rc::from(Vec<T>)` / `Arc::from(Vec<T>)`: the
///   copy's source is the vector's element sequence
///   and its destination the inner's slice field,
///   whose pointer the projection spells with the
///   field's first element; the byte path's
///   one-slot tree write stored the whole sequence
///   AS that element, so the field's length priced
///   as one and its element reads met the sequence
///   where the element type belongs. The one-slot
///   write now presumes a whole-value position: a
///   destination projection ending in an element
///   step (an index, a subslice, a byte
///   displacement, the vector length) routes the
///   copy to the element path, whose sequence
///   writes denominate the base by its elements.
/// - Sized `Rc::from(Box<T>)` / `Arc::from(Box<T>)`
///   (`from_box_in`, a byte copy of the pointee
///   into the inner's fresh value field): the
///   source base is the pointee whole, denominated
///   in its own wider element, and the value
///   carries no width, so neither the packed-form
///   evidence nor the single-element judgement
///   could price it past one element of the copy's
///   type -- the snapshot read the following
///   elements out of the source position's own
///   denomination and ran off its end. Two
///   snapshot judgements close it: when the byte
///   path denominated the copy exactly but no
///   branch there consumed it, the element
///   snapshot denominates from that byte image for
///   a bare-scalar source base; and a snapshot of
///   one whole value followed by uninitialised
///   units, at a destination holding no live
///   content in a whole-value position, is a
///   whole-value move, stored as it stands (the
///   pointer-bearing products: a boxed `String`).
///
/// With the claims experimentally lifted on those
/// judgements, the construction surface (vector,
/// box, slice, `str`, `String` and array sources
/// for `Rc` / `Arc`, the `Into` twins, clone
/// counts and drop glue) runs native-identical.
/// The consumption family that lift exposed --
/// the stops on body-built counted-handle
/// products across the neighbouring batteries
/// (`driver_rc_str_deref`, `driver_bodyform_retire`,
/// `driver_boxed_enum_cast`, `driver_cmp_t3_retire`,
/// `driver_tostring`): the downgrade / upgrade
/// walk's read through a pointer displaced -16
/// bytes from a value boundary, `to_string`,
/// comparisons, `get_mut`, struct-field storage,
/// the boxed enum cast surface -- is closed by
/// the counted-handle consumption judgements:
///
/// - The recorded DST descriptors now price an
///   unsized instance's fields (`dst_field_offset`):
///   the tail sits at the sized prefix's end
///   rounded up to its alignment, a bare ADT name
///   prices only on consensus across the recorded
///   instances, and `alloc_position_of` keeps the
///   bare recorded name when the allocation's size
///   cannot settle the instance, so the
///   `from_raw` rebase prices the data pointer's
///   -16 displacement over the counts and lands
///   on the aggregate.
/// - A field write through an allocation's slot
///   step records the caller's root aggregate
///   type for the block (see
///   `write_resolved_typed`): the counted
///   constructors fill their inner aggregate
///   field by field and no root write ever
///   reaches the block, so the rebase had no
///   type to price with before. The record is
///   licensed by the named type's recorded DST
///   descriptor (its sized prefix fitting the
///   block): a sized aggregate under the same
///   write shape is a payload in a wrapper's
///   block, where the record misprices the
///   block for the demote seed (pass 84).
/// - A bulk copy's packed-scalar reading now
///   requires the packed form's own evidence at
///   the source target (see
///   `copy_source_has_real_siblings`): a base
///   that is one element of a sequence with real
///   later slots is read by the indexed snapshot,
///   not unpacked out of the element's storage
///   word -- a negative byte element's sign
///   extension sprayed over the whole copied
///   range that way, which was the enum-cast
///   conversions' corruption.
/// - An aggregate materialised or extended by
///   field writes under a dynamically sized type
///   carries the descriptor's full field count
///   (see `dst_adt_field_count` in the write
///   navigation), the unwritten fields staying
///   uninitialised: a counted inner built by its
///   counts alone now holds its data field for
///   the whole-aggregate shape judgements (the
///   counted allocations' own count machinery
///   above all).
/// - A read of that still-unwritten tail field
///   answers the empty sequence when the
///   allocation's extent ends exactly at the
///   tail's offset (see
///   `unwritten_dst_tail_value`): the empty
///   string's and empty slice's handles, whose
///   constructors write no data bytes.
/// - The conversion records the `ArcInner`
///   descriptors at all: a prefix field whose
///   sizedness the driver's walk cannot prove --
///   the atomic count's storage, reached through
///   a projection -- is asked of the compiler's
///   layout query in `record_dst_layout` instead
///   of declining the whole descriptor.
///
/// Across the re-measured surface (the five
/// batteries above, construction and consumption
/// together) the bodies now agree with the models
/// exactly, and the neighbouring pins that were
/// downstream of the same readings -- the lock
/// guards', guest `Deref` impls' and `String`
/// deref's MIR stops and cleanup-panic ending in
/// `driver_cmp_t3_retire`, the generic `AsMut`
/// guest's cleanup-panic ending there, and
/// `String::from(&String)` in
/// `driver_bodyform_retire` (the model has no arm
/// for it in the default configuration; the body
/// serves it under this one) -- are updated to
/// the measured behaviour. The proof battery is
/// `driver_handle_consume.rs`.
///
/// `DerefMut` retires with the family: its recorded
/// blocker -- a downstream std body consuming the
/// body-served `deref_mut` result
/// (`str::make_ascii_uppercase`) panicking in the
/// std runtime's own cleanup (`RefCell already
/// borrowed`) -- was the same header-priced element
/// reading as the conversion products' stops, and
/// with those judgements in place the direct-call
/// and function-item shapes, and the `str` consumer
/// itself, run native-identical. (The neighbouring
/// `AsMut` generic-consumer guest keeps its
/// pre-existing value divergence and its cleanup-
/// panic ending, both identical with the claims
/// modelled, so neither is a claim effect.)
///
/// - `CloneClone` retires with the family: its
///   lane-78 blockers (a), (b), (c) and (d) are
///   cured by the judgements recorded with them
///   -- (d), the bulk and iterator routes over
///   aggregates with owned fields, found on the
///   surface (c) hid, by the two judgements
///   recorded in (d) below -- and the last
///   remainder on the wider consumption surface,
///   (e1), by the judgement recorded with
///   it below, so the kind is body-served under
///   this configuration.
///   (a) The `Box` clone body (the `clone_to_uninit`
///   composition: `new_uninit` plus
///   `CopySpec::clone_one` writing the pointee's
///   clone through a raw pointer into the uninit
///   box) corrupted buffer-bearing pointees -- a
///   boxed `String` of five bytes came back with
///   length 1, capacity 1 and the single first
///   byte, a boxed `Vec<u8>` of four elements came
///   back with length 2 and capacity 2, and a
///   struct pointee's `String` field read back
///   uninitialised -- program-composition
///   dependently: one more distinct `Vec<T>` clone
///   demand anywhere in the guest made the
///   identical program exact. The root was the
///   demote seed of a projected write (see
///   `write_resolved_typed`): when the block held
///   no whole value, the fiction the write patches
///   was seeded by a lenient load at the write's
///   own root type -- the type at the projection's
///   END (the pointee past the pointer's baked-in
///   slot and wrapper steps), not the block's root
///   -- and that load only materialised when the
///   bare ADT name resolved to a single sized
///   instance, which is exactly the composition
///   dependence observed. The projected write then
///   navigated the pointee-shaped hole by the
///   block's slot projection and stored a
///   self-referential `Vec` (buffer = the box block
///   itself, length and capacity 2 for a `Vec`, 1
///   for a `String`). The write's root type now
///   seeds the fiction only when the projection
///   walks the type's own declared structure (the
///   storage-offset walk); otherwise the seed is
///   the block's own record or the uninitialised
///   hole the projected write grows along the
///   projection. A/B on the base with the claim
///   experimentally lifted: the three shapes above
///   corrupt or panic with the judgement reverted
///   and are native-identical with it, and clone
///   production is then body-exact across the
///   measured matrix -- primitives, plain `String`
///   / `Vec` clones, derived clones, function
///   items, generic consumers, `clone_from`, the
///   `Cow` / `Rc` / `Arc` receivers, nested
///   collection production, boxed scalar / buffer /
///   struct pointees -- and body service cures the
///   `RefCell` clone's MIR-side stop the model
///   shows. (b) The body-served clone of a
///   `Vec<String>` (the slice `to_vec` production)
///   read its elements back wrong: iteration over
///   the product summed 4 where the native sum is
///   5 -- every element answered length 2 -- the
///   `Debug` list walk over it stopped on a
///   transmute (expected a value of the source
///   shape, found ADT value), and a later print
///   panicked in the print machinery (`RefCell
///   already borrowed`). The production itself was
///   exact: the body's spare-capacity writes leave
///   each element in its `MaybeUninit` shell in the
///   fresh buffer, and the dereference walk's peel
///   enters that shell correctly. The corruption
///   was in the string-position materialisation
///   (`find_string_position`): the walk denominates
///   a position by the payload type the block's
///   record declares -- an element block records
///   its elements as `String` -- so at a
///   shell-wrapped element it named the shell's own
///   slot as the `String` position, and the chain
///   conversion (`materialise_chain_slot`) rewrote
///   the shell's field, the payload `String`
///   itself, as if the shell were the string,
///   fabricating a one-element vector out of the
///   payload's own `Vec` and leaving the slot
///   denominated one level off; every later read
///   through the peel-entered target then landed
///   one level deep (the length slot priced the
///   `RawVec`'s field count, the `Debug` walk met
///   the fabricated shape). The position walk now
///   enters the wrapper at the found position on
///   the peel's own evidence (the shared
///   `wrapper_payload_matches`), so the
///   materialisation rewrites the payload's own
///   slot. With it the whole (b) surface is
///   native-identical with the claim lifted --
///   iteration lengths and capacities, index reads
///   before and after iteration, raw-pointer
///   element reads, the `Debug` walk, push-built
///   and `vec!`-built sources alike -- and body
///   service also cures the nested-collection and
///   `RefCell` clones' MIR-side stops the battery
///   pins. The proof battery is
///   `driver_clonevec_consume.rs`. (c) The
///   hashbrown table clones (`HashMap` / `HashSet`
///   instances): with the bodies served,
///   consumption of the product read uninitialised
///   buckets (in `PartialEq::eq` under `contains`,
///   in the set's `IntoIter::next`), where the
///   modelled clone completes the guest's own
///   output and stops only in the exit cleanup.
///   The root was the bulk bucket copy inside
///   hashbrown's `RawTable::clone` -- a
///   `copy_nonoverlapping` of the whole bucket
///   range out of a byte-displaced pointer --
///   mispriced by two sequence-access judgements.
///   `seq_element_target` advanced a
///   byte-denominated sequence by `ty_size` of the
///   element type, which declines composite
///   element types (a bucket is a multi-field
///   tuple) and so defaulted the advance to one
///   byte: every bucket after the first was read
///   and written inside the first bucket's own
///   bytes. The stride is now the element's full
///   size (`ty_size_full`, which prices exactly
///   those composites and agrees with `ty_size`
///   wherever it answers), in the byte-displaced
///   rule and the folded-index rule alike. And
///   `read_seq_at_with_elem` read each element
///   untyped, which denominates a byte-displaced
///   position over an allocation's storage as a
///   single byte, so a wider element read back as
///   its own first byte; the read is now typed by
///   the element type, as `read_bulk_base` already
///   typed the base read. With both, the table
///   products consume native-identically --
///   membership, lookup, shared and owning
///   iteration, at every table size measured, for
///   the bulk-copied trivially cloneable buckets
///   and the per-element `clone_from_impl`
///   products alike -- and with the claim lifted
///   the whole table surface is
///   native-identical. The proof battery is
///   `driver_hashclone_consume.rs`. (d) With
///   (c) cured, the bulk and iterator routes over
///   aggregates with owned fields --
///   `extend_from_slice` and `Vec::clone_from`
///   over tuple elements, a pair iterator's
///   `collect` / `extend`, `Vec::clone` of a
///   tuple-element vector, slice index reads of a
///   popped `Vec` clone -- stopped on a transmute
///   shape judgement (`expected a value of the
///   source shape, found ADT value`): a `usize`
///   word flatten was demanded for a whole
///   aggregate value read at a position inside a
///   destination element. The flatten's target
///   was exact; the body serving the call was
///   not. The element clone travels as a
///   function-item value (an iterator adapter's
///   stored `<T as Clone>::clone` pointer), and
///   for a tuple `T` that instance is a
///   compiler-generated shim: it has no Stable
///   MIR body, so every demand recorded "no MIR
///   body available" and the call through the
///   value resolved by the bare trait name to
///   the first converted `Clone::clone` instance
///   in the program -- a different `Self`'s body
///   (a `Range<usize>`'s derived clone in the
///   measured program), whose `*self` load read
///   the pair buffer's first field through the
///   range shape. The driver now materializes a
///   clone shim instance's body through the
///   compiler's internal MIR at the fetch layer
///   (`convert::clone_shim_body`, mirroring the
///   tail-call and unsafe-binder fetches), so the
///   tuple's own field-wise clone body is what
///   every demand collects and every call runs.
///   The body the shim materializes builds its
///   result through field-projection writes,
///   which leave the value in the single-variant
///   aggregate form; the assignment normalisation
///   now takes that form into a tuple-typed place
///   as the tuple value it denotes (the derived
///   tuple clone body's direct-clone stop was the
///   same form judgement, identical in the default
///   configuration, and is cured by the same
///   arm). The (d) routes are native-identical
///   with both judgements in place: the tuple
///   demands were never the model's to serve (it
///   has no tuple arm), so they run the shim body
///   whether or not the claim is registered. (e)
///   With the claim experimentally lifted, two
///   remainders stood on the wider surface; the
///   read-side lane cured (e2) and the clonemat
///   lane cured (e1), so nothing of (e) stands.
///   (e1)
///   The `Debug` consumption of a body-built
///   tuple-element product through an iterator
///   reference (the `clone_triple_with_vec_field`
///   guest of `driver_elem_copy_denom`): scalar
///   and index consumption of the same product
///   are exact, and the same `Debug` walk over a
///   push-built product is exact, but the walk
///   over the iterator-yielded reference into the
///   cloned buffer stops on the transmute shape
///   judgement again. Re-measured by the read-side
///   lane: the stop is on the consumption side,
///   not the production side -- with the claim
///   lifted the guest's production completes
///   body-exact and the walk prints its opening
///   bracket before the first element's `Debug`
///   stops -- and it is unchanged by that lane's
///   judgements, so (e1) does not stand on the
///   read-side delegation (e2) stood on.
///   Re-measured to the mechanism by the
///   clonedbg lane: the modelled clone serves no
///   call in the guest at all -- every clone
///   call, the inner `Vec`'s through the derived
///   tuple shim included, runs its collected
///   body -- and the failing consumer is not
///   `Debug`-specific: plain iteration over the
///   inner vector through the yielded reference
///   stops identically, while index-rooted and
///   local-rooted consumption of the same
///   product are exact. The cloned buffer's
///   held fiction diverges from the storage the
///   body built: element 0's stored form
///   collapses the tuple layer (the `Vec`
///   field's value sits in the element's slot
///   where the tuple aggregate belongs; element
///   1's spelling keeps the layer), and its
///   inner header names the interned source
///   element allocation, while the clone body's
///   own fresh buffer stands orphaned beside
///   it. The header read through the
///   iterator-yielded reference misprices on
///   that fiction (capacity 2, the outer
///   container's count, for the true 3; the
///   pointer itself is the same one the exact
///   reads name), and the shaped load over the
///   yielded reference lands on the stored
///   header aggregate: `header_element_bits`
///   follows the header's pointer to the
///   interned source element, whose held
///   snapshot's first field is the whole inner
///   sequence as one aggregate, so the element
///   flatten fails and the elem-block branch
///   stops on the transmute shape judgement.
///   No projected write to the buffer passes
///   through the typed write path -- the
///   buffer arrives with its whole-value
///   fiction already spelled that way -- so
///   the divergence stands between the
///   whole-value spelling the buffer arrives
///   with and the body's own element writes,
///   and no shared judgement this lane could
///   bound reaches it: the claim stays on
///   (e1), narrowed to that spelling. Cured by
///   the clonemat lane, with one judgement on
///   the fabrication the record names: where
///   the receiving store fabricates a buffer
///   from the modelled form
///   (`vec_modelled_to_real_form`), an element
///   whose spelling is the one-field aggregate
///   wrapper around a tuple payload -- the
///   `MaybeUninit` storage spelling the body's
///   spare-capacity writes leave in the slot --
///   is installed as the payload itself. The
///   fabricated buffer is a value medium whose
///   slots are read back as element values;
///   the wrapper is the slot's storage form
///   rather than the element's value, and the
///   aggregate-built elements of the same
///   vector (the exact `build()` product of
///   the record) already carry the payload
///   spelling -- the divergence was never the
///   crossing or the destination shape: with
///   the payload installed, the translated
///   product consumes exactly through every
///   destination the record measured,
///   bare-local and projection alike, so the
///   return crossing's translation stands as
///   it was. With the judgement the (e1)
///   guests are native-identical with the
///   claim lifted, through the
///   iterator-yielded reference and the Debug
///   walk alike; the proof batteries are
///   `driver_clonedbg_record.rs` and
///   `driver_cloneflat_consume.rs`. (e2) The
///   production of a zero-sized-element `Vec`
///   clone (the `clone_of_popped_macro_vec` guest
///   of `driver_snapshot_len`): the body route
///   stopped on an index projection over a
///   reference inside the bulk copy, where the
///   sized-element shape is exact -- the
///   zero-sized family's ground, the same
///   formation remainder the iterator census
///   recorded for the ZST end pointer. Re-measured
///   with the end-pointer formation judgement
///   landed (the `vec::IntoIter` family's
///   retirement above): the stop was unchanged --
///   an index projection on `_43.*[_13]`,
///   expected an array, byte or string value,
///   found a reference, identical with the
///   formation reverted -- so (e2) did not stand
///   on the formation site. The bulk copy's
///   element step projects through the place
///   projector over the storage-less fat value's
///   bare-reference base, the read-side sibling
///   of the formation defect: the fat arm
///   delegated the index step onto the base
///   reference, which no projector answers (the
///   same delegation a user-code `as_ptr` /
///   `wrapping_byte_add` over a `Vec<()>` met
///   later, when a pointer-metadata read projects
///   the fat value's element position the same
///   way). The read-side lane cured the
///   delegation at the place walk's rescue: the
///   walk already rescues a type mismatch on an
///   index step over a storage-less sequence
///   when the element type has a provably single
///   value, but the spare-capacity element type
///   is `MaybeUninit<T>` -- a union, which the
///   strict fabrication refuses -- so the step
///   the bulk copy takes onto the spare slot
///   stood unrescued. The rescue now also
///   answers a union element type's unwritten
///   form (the union's uninit form, one field
///   holding the uninit value -- the shape
///   `storage_less_zst_deref` fabricates for a
///   union pointee, factored out as
///   `union_uninit_slot`), at both rescue sites
///   (the index and constant-index arms of
///   `resolve_place_mode`). Measured: with the
///   claim lifted, the
///   `clone_of_popped_macro_vec` guest is
///   native-identical, drop counts exact; with
///   the claim registered, the same site is
///   reached through the retired `ToOwned`
///   route -- a slice `to_vec` over a
///   zero-sized element type, whose
///   `ConvertVec::to_vec` body writes the spare
///   capacity slots the stop named -- and is
///   native-identical there too. The proof
///   battery is `driver_readside_retire.rs`.
///   The user-code `as_ptr` /
///   `wrapping_byte_add` guest of
///   `driver_zstform_retire` is NOT cured: its
///   stop is the same delegation one consumer
///   further out -- the slice element reading's
///   sibling walk reads the entered snapshot
///   spelling's elements untyped, and the
///   projector's mismatch is what stops it --
///   and the two cure sites the lane measured
///   for it each regress the drop fabrication
///   over elided sequences. A slot answer in
///   the projectors pre-empts the mismatch the
///   typed reads rescue on (a macro-built
///   vector's `truncate` then drops nothing:
///   its elements reach the drop glue as
///   uninitialised slots instead of the single
///   values the typed rescue fabricates), and
///   a storage-less fallback in the slice
///   element reading makes the return-place
///   translation succeed eagerly with
///   uninitialised elements, which loses the
///   real form the drop glue's own snapshot
///   translation (`vec_drop_translation`)
///   depends on -- the same truncate guest
///   loses its drops that way too. The guest
///   stays pinned at its measured split in
///   `driver_zstform_retire`; its cure needs a
///   site that leaves both the typed rescue
///   and the drop translation their inputs. (e3) On this record's original
///   base the hashbrown consumption of (c) still
///   read uninitialised buckets for integer-key
///   sets under the bodies; the hashbrown lane's
///   judgements are the recorded cure, and
///   re-measurement on the base they landed in
///   finds the integer-key shapes native-identical
///   with the claim lifted -- the `HashSet<i32>`
///   and pair-map guests of
///   `driver_hashclone_consume`, its
///   hundred-entry map and its clone-of-clone
///   chain -- so (e3) does not stand. The
///   nested-collection and `RefCell` clones
///   likewise complete natively with the claim
///   lifted, and with (e1) cured above nothing
///   of (e) stands. The proof battery is
///   `driver_cloneflat_consume.rs`.
fn mir_std_deref_convert_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::CloneClone
            | Builtin::Deref
            | Builtin::DerefMut
            | Builtin::AsRef
            | Builtin::AsMut
            | Builtin::ToOwned
            | Builtin::FromFrom
            | Builtin::IntoInto
    )
}

/// The [`Builtin`] kinds of the range leaf family
/// (see [`mir_std_retires_claim`]): the
/// `RangeInclusive::new` constructor claim and the
/// range `contains` claim over the six `std::ops`
/// range types. Both are plain value leaves over the
/// range aggregate: the constructor's body builds the
/// `[start, end, exhausted]` aggregate the layout
/// already names, and the `contains` bodies are the
/// bound comparisons of each type's own
/// `RangeBounds` impl, bottoming out in the retired
/// comparison leaves (see `mir_std_cmp_kind`). Under
/// a MIR sysroot the reach walk demands the selected
/// instance body for every bound type a converted
/// body names -- the integer, `char`, float and
/// reference bounds measured for this family, and the
/// `f16` / `f128` bounds, whose instances the claim
/// registration expected to arrive only in generic
/// form: on the current main their bodies collect
/// and convert like any other instance, so no
/// generic-form service is lost by the retirement
/// (the runtime name fallback's refusal to re-serve
/// a retired claim is the family's guarantee, not a
/// gap).
///
/// The operator leaves measured alongside this
/// family are deliberately NOT in it: `IntBitOp` and
/// `SaturatingArith` claim only compiler-intrinsic
/// names (`ctpop`, `ctlz`, `saturating_add`, ...),
/// and an intrinsic has no MIR body to demand -- the
/// service runs through the intrinsic pipeline
/// (the driver's `note_intrinsic` classification and
/// [`intrinsic_lookup`]) in every configuration, and
/// the public wrappers (`count_ones`,
/// `saturating_add` the methods, ...) were never
/// claimed and already execute from their collected
/// bodies. Adding those kinds here is a measured
/// no-op (identical guest outputs and identical
/// collection records with the predicate on and
/// off), so they stay claimed as part of the
/// intrinsic shim boundary, not as body-retireable
/// leaves.
fn mir_std_range_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::RangeInclusiveNew | Builtin::RangeContains(_)
    )
}

/// The [`Builtin`] kinds of the memory / pointer
/// leaf family (see [`mir_std_retires_claim`]):
/// `std::mem::drop`, the `std::ptr::null` /
/// `null_mut` constructors, the
/// `ManuallyDrop::new` constructor, and the
/// `mem::swap` / `ptr::swap_nonoverlapping` pair.
///
/// - `mem::drop`'s body only runs the argument's
///   drop glue, which the collected body performs
///   through the same drop plan the model served;
///   across the measured matrix (plain values,
///   heap and aggregate values, a guest `Drop`
///   type's drop counting and order, the function
///   value and generic spellings) the body agrees
///   with the model exactly.
/// - the `ptr::null` bodies build the zero address
///   through the same provenance-free construction
///   the model answered with; null comparisons,
///   `NonNull` rejection and generic spellings
///   agree exactly.
/// - `ManuallyDrop::new`'s body is the one-field
///   aggregate construction over the real layout;
///   the deref read, `into_inner`, field / array /
///   enum / generic compositions agree exactly.
///   (A write through the wrapper's `DerefMut`
///   composition -- `md.push_str(..)` over a
///   `ManuallyDrop<String>` -- stops at conversion
///   in this configuration both with the claim
///   active and retired: a pre-existing stop on
///   the `DerefMut` family's composition, not on
///   this constructor; the tranche's battery pins
///   it at exactly that shape.)
/// - `mem::swap` and `ptr::swap_nonoverlapping`:
///   the bodies exchange the two regions through
///   `swap_nonoverlapping_bytes`' chunk loop
///   (`swap_chunk` loads and stores of
///   `MaybeUninit<[u8; N]>` at displacements
///   inside the elements' storage), and the
///   exchange is exact over the battery's
///   measured scalar-shaped and pointer-carrying
///   shapes (see the correction at the end of
///   this entry for the shapes it does not yet
///   cover).
///   The bodies' non-overlap precondition prices
///   its captures through the type-erased
///   `*const ()` pointee, and a bare `Vec` place
///   priced with that leaf no longer denotes the
///   element storage -- the erased capture names
///   the pointer's own target object (the vector
///   header), so two distinct `Vec` locals'
///   header ranges price at header spacing and
///   the precondition passes. The pointer word
///   itself is served by the byte view's pointer
///   leaf: a pointer's storage is its address
///   word under its own byte kind, priced
///   through the address model, and a byte
///   splice into a pointer slot rebuilds the
///   reference in its raw-address form (an
///   integer leaf of the same width cannot stand
///   in -- a value constructed under it holds an
///   integer where the pointer belongs). The
///   field-layout reduction and the stored form
///   agree through the one-field wrapper the
///   body-built values carry (the niche
///   newtypes), which the byte walks peel on
///   read and write. Three frameless prices
///   decline, by design: a pointer the address
///   model can only price by interning the
///   pointer value itself (the identity slot,
///   which resolves back to the pointer, never
///   to the pointee), and a place-rooted pointer,
///   whose denoted value's byte image depends on
///   the slot promotion the framed address walk
///   performs on escape -- pricing one framelessly
///   is what disturbed a `String` local's length
///   word in the earlier experiment, the
///   composition replacing a working place
///   reference with an address whose storage
///   held no image of the value (the `usize`
///   `Display` path, which reconstructs a
///   `NonNull` from bytes inside `fmt`'s
///   argument machinery, was the sensitive
///   reproducer); and a pointer into the middle
///   of its root's storage, whose projection the
///   frameless walk denominates off the root's
///   recorded shape alone -- a node handle's
///   interior pointer into a tree node's key
///   storage, priced that way, composed a word
///   naming a neighbouring field and the search
///   that followed the composition walked to the
///   wrong storage (a `BTreeSet` membership test
///   answering false was the measured case). A
///   `Vec` header's chunk
///   positions, denominated by the pointer
///   arithmetic in the root local's recorded
///   element size, are respelled as the byte
///   displacements they count to in the byte
///   view's position walks, and a view span's
///   root layout denominates a bare ADT birth by
///   the instance the target's evidence names
///   (the root body's recorded instance name,
///   else the one instance spanning the recorded
///   size). Recorded, not cured: the header's
///   stored buffer pointer and `Vec::as_ptr`'s
///   claimed answer are two spellings of one
///   buffer -- an allocation-rooted and a
///   place-rooted reference -- and price
///   differently; the contents are cross-visible
///   in both directions and the body-served swap
///   preserves pointer-identity relationships
///   exactly, so the byte view prices the stored
///   spelling. One measured remainder stands
///   outside this pair's own surface, on ground it
///   shares with every body-served byte walk: an
///   offset denominated in bytes over an element
///   block (a `*mut u8` formed by casting a typed
///   buffer pointer, then `add`ed) is absorbed
///   into the block's element index at the
///   offset's own denomination, while the block's
///   readers denominate the index by the block's
///   element shape -- byte 1 of an `i32` buffer
///   reads as element 1 (byte 4). Two distinct
///   defects stood under this description, and
///   the record is corrected here: the
///   `seq_element_target` denomination defect (a
///   sequence access whose element size differs
///   from its block's recorded width) WAS
///   pre-existing on main and is fixed there by
///   the denomination judgement (pass 104); the
///   place-access absorption shape described
///   here (`*p.add(i)` over a mismatched block,
///   denominated in the offset's units) remains
///   open, as pass 104 recorded. Neither was ever
///   a failure of the two modelled pins
///   `swap_handle_surface_modelled` and
///   `swap_nonoverlapping_stays_modelled`: both
///   pass on the base in both configurations.
///   On this branch they fail in the MIR half
///   only, through the swap bodies' own chunk
///   reads (a `Vec<i32>` `reverse()` stops at a
///   byte-pointer read at position 12, outside
///   the value's storage), and the same
///   body-served surface stops hash-table growth
///   and clone (a write through a pointer
///   displaced 8 bytes from a value boundary)
///   and an inline constant array read as a
///   `format!` argument (the whole aggregate
///   where an element was asked). The pair does
///   not retire until those three shapes are
///   cured; the tranche's battery
///   (`driver_memswap_retire`) pins the pair's
///   own surface in both configurations.
///
fn mir_std_mem_leaf_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::MemDrop
            | Builtin::PtrNull
            | Builtin::ManuallyDropNew
            | Builtin::MemSwap
            | Builtin::SwapNonoverlapping
    )
}

/// The [`Builtin`] kind of the `Default` leaf
/// (see [`mir_std_retires_claim`]): the plain
/// trait path claim on `Default::default`. The
/// claim names the trait item, so retirement is
/// per method, not per instance: under a MIR
/// sysroot the reach walk demands the selected
/// impl body for every instance a converted body
/// names -- the primitive, derived and
/// hand-written impls alike, std's and a guest's
/// own -- and conversion binds it in place of the
/// default-value model. Across the measured
/// matrix (scalars, text and container types,
/// tuples and arrays, derived and manual impls,
/// generic constructors and the UFCS spelling)
/// the bodies agree with the model exactly.
fn mir_std_default_leaf_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::DefaultDefault)
}

/// The [`Builtin`] kind of the hint leaf (see
/// [`mir_std_retires_claim`]): `std::hint::must_use`,
/// whose body is the identity over its argument.
/// The claim exists because the function is
/// unstable, so only std's own bodies and
/// feature-enabled guests name it; in this
/// configuration the collected body runs like any
/// other and agrees with the model on every
/// measured shape (scalars, heap values, generic
/// and const-context spellings).
fn mir_std_hint_leaf_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::MustUse)
}

/// The [`Builtin`] kind of the `FromStr` claim
/// (see [`mir_std_retires_claim`]):
/// `str::FromStr::from_str`, claimed by the trait
/// item's name, so retirement is per method, not
/// per instance: under a MIR sysroot the selected
/// impl body serves every instance the claim
/// covered -- the primitives the model served and
/// the address and `NonZero` types the model
/// refuses alike -- and the model serves the
/// default configuration, refusals included.
///
/// The measured blocker was the float surface:
/// dec2flt's Lemire path calls
/// `lemire::compute_product_approx` over the
/// `POWER_OF_FIVE_128` table, whose element type
/// is an array whose length is the named constant
/// `N_POWERS_OF_FIVE`, and the type conversion
/// could not evaluate a length written as a
/// constant item, so the helper's body was
/// skipped in collection and retiring the claim
/// regressed the float parses the model serves.
/// The conversion now evaluates such a length
/// through the compiler's own constant
/// evaluation (`eval_array_len` in the driver's
/// type conversion): a length mentioning no
/// parameter of the enclosing definition is
/// answered by `const_eval_resolve` under the
/// usual containments, and one that does mention
/// a parameter keeps the caller's not-evaluable
/// accounting. With the helper's body collected,
/// the bodies agree with the model on every
/// surface the model serves -- the integer,
/// boolean, char and float surfaces, the Lemire
/// inputs included, projected to bits -- and
/// the refused surfaces run body-served under a
/// MIR sysroot instead.
fn mir_std_from_str_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::FromStrParse)
}

/// The [`Builtin`] kinds of the `FnPtr` leaf
/// family (see [`mir_std_retires_claim`]): the
/// `FnPtr::addr` default method and the
/// `FnPtr::as_ptr` / `FnPtr::from_ptr` lang
/// items. `addr`'s body is the default method
/// over `as_ptr`; the lang items have no source
/// body -- the compiler synthesises each
/// instance's conversion between the function
/// pointer and its `NonNull<Code>` form, and the
/// conversion binds that instance in place of the
/// address model. Across the measured matrix
/// (safe, `unsafe` and `extern "C"` fn pointers,
/// reference and multi-argument signatures, the
/// generic and UFCS spellings) the synthesised
/// instances agree with the models exactly:
/// `addr` is the cast address, and a
/// `from_ptr(as_ptr(f))` round trip yields a
/// callable pointer equal to `f`.
fn mir_std_fn_ptr_leaf_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::FnPtrAddr | Builtin::FnPtrAsPtr | Builtin::FnPtrFromPtr
    )
}


fn mir_std_cmp_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::PartialEqEq
            | Builtin::PartialEqNe
            | Builtin::PartialCmp
            | Builtin::OrdCmp
            | Builtin::PartialOrdRel(_)
            | Builtin::OptionUnwrap
            | Builtin::ResultUnwrap
            | Builtin::OptionIsSome
            | Builtin::OptionIsNone
            | Builtin::ResultIsOk
            | Builtin::ResultIsErr
            | Builtin::OptionTake
    )
}

/// The [`Builtin`] kinds of the index family (see
/// [`mir_std_retires_claim`]): the `Index` / `IndexMut`
/// method claims. The claim names are the plain trait
/// item names, so retirement is per method, not per
/// instance: under a MIR sysroot the reach walk demands
/// the selected impl body for every instance a
/// converted body names -- std's sequence and map
/// impls and a guest's own alike -- and conversion
/// binds the body in place of the sequence model. The
/// bodies bottom out in the slice / string
/// index-failure leaves, retired with the panic-report
/// family above now that this family's retirement
/// makes them reachable from a body at all (see
/// `mir_std_panic_kind`).
fn mir_std_index_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::IndexIndex | Builtin::IndexMut)
}

/// The [`Builtin`] kinds of the `fmt` trait-method leaf
/// (see [`mir_std_retires_claim`]): the `core::fmt`
/// trait methods themselves, claimed by
/// [`fmt_trait_method`] rather than by [`lookup`],
/// because the registry gates driver collection and a
/// collected impl body must always win over the
/// structural engine. Under a MIR sysroot the impl
/// bodies are collected from std's own MIR (a guest's
/// own impls are collected in every configuration), so
/// the engine's service is withdrawn: conversion emits
/// no builtin node for a body-less trait-method call
/// in that configuration (see the `fmt_trait_method`
/// arm of the external-callee conversion), and the
/// runtime name fallback does not re-serve it either.
fn mir_std_fmt_method_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::FmtMethod(_))
}

/// The [`Builtin`] kinds of the unicode property table
/// family (see [`mir_std_retires_claim`]): the
/// `core::unicode::unicode_data` skiplist lookups, one
/// kind over the eight generated property modules
/// (`alphabetic`, `case_ignorable`, `cf`,
/// `cn_planes_0_3`, `default_ignorable_code_point`,
/// `grapheme_extend`, `lt`, `n`). The claim is judged
/// per module only because the model dispatches on the
/// module; the modules' `lookup_slow` bodies are one
/// generated shape -- a const-assert block over the
/// tables, then the shared const-generic `skip_search`
/// over the module's `SHORT_OFFSET_RUNS` and `OFFSETS`
/// statics -- and the statics are the program's seeded
/// statics, read at real addresses under the memory
/// model, so the collected bodies walk the same tables
/// the model replays. The neighbouring property
/// modules are a different arrangement and stay as
/// they are: `lowercase` / `uppercase` answer through
/// a bitset lookup and `white_space` through a byte
/// map, shapes no claim names.
fn mir_std_unicode_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::UnicodeLookupSlow(_))
}

/// The [`Builtin`] kinds of the io / process-lifecycle family
/// (see [`mir_std_retires_claim`]): the process exit/abort
/// entry points and the standard-stream surface below the
/// `fmt` layer — the stream constructors, their locks, and
/// the output-capture plumbing.
fn mir_std_io_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::ProcessExit
            | Builtin::ProcessAbort
            | Builtin::Stdout
            | Builtin::Stdin
            | Builtin::StdStreamLock
            | Builtin::IoSetOutputCapture
    )
}

/// The [`Builtin`] kind of the io `BufGuard` leaf (see
/// [`mir_std_retires_claim`]): `BufWriter::flush_buf`'s
/// guard method, whose model answers the unwritten tail
/// of the buffer the in-progress flush is draining by
/// reading the guard's two fields (the borrowed buffer
/// and the count written so far) itself. The real body
/// is the same read over the guard's real layout --
/// `&buffer[written..]`, a slice index over the buffer
/// the guard borrows -- bottoming out in the index
/// family's retired bodies.
fn mir_std_buf_guard_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::BufGuardRemaining)
}

/// The [`Builtin`] kinds of the `Barrier` pair (see
/// [`mir_std_retires_claim`]): the constructor and the
/// rendezvous, whose models keep a barrier table keyed
/// by a handle value the constructor seeds. Their real
/// bodies build the barrier's layout over the
/// nonpoison `Mutex` and the futex `Condvar` and run
/// the generation protocol over it, bottoming out in
/// the futex wait / wake claims and the contended
/// sys-lock paths, which stay claimed in every
/// configuration. The pair retires together: the
/// modelled rendezvous consumes the handle value the
/// modelled constructor produces, so neither kind
/// retires alone.
fn mir_std_barrier_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::BarrierNew | Builtin::BarrierWait)
}

/// The [`Builtin`] kinds of the `Waker` wake pair
/// (see [`mir_std_retires_claim`]): `Waker::wake` /
/// `wake_by_ref` and the `LocalWaker` counterparts.
///
/// std's bodies read the waker's `RawWaker` -- the
/// data pointer and the vtable reference -- out of
/// the waker value and call the vtable's wake /
/// wake_by_ref entry with the data pointer. That
/// is exactly the consumption the models performed
/// by hand in `exec_waker_wake`, and over a
/// body-built waker it lands on the same fields:
/// the `From` conversion has retired with the
/// counted-handle family, so an `Arc<Wake>` waker
/// arrives in the real layout under this
/// configuration, and the bodies read it exactly.
/// Measured against the native compiler the bodies
/// agree with the models across the whole wake
/// matrix: the `Arc<Wake>` conversion (zero-sized
/// and sized targets, the `from` and `into`
/// spellings), the `Rc<LocalWake>` conversion,
/// the `from_raw` vtable surface and the noop
/// waker, in both the consuming and the
/// by-reference forms. The pair retires together:
/// the two bodies read the same two fields of the
/// same value, and neither has a measured surface
/// the other lacks.
///
/// The stop the leaves2 tranche recorded against
/// this pair -- a read displaced -16 bytes from a
/// value boundary -- is not in the wake bodies:
/// bisecting its guest shows `wake` and
/// `wake_by_ref` completing, and the stop sitting
/// in the guest's `waker.clone()`. The clone of a
/// `From`-built waker stays the `CloneClone`
/// model's service; its vtable composition calls
/// the `Arc` vtable's clone entry, whose body is
/// `Arc::clone` over the handle `Arc::from_raw`
/// recovers -- and that body's strong-count read
/// goes through the `ArcInner` pointer the
/// recovery computes by a -16 byte displacement
/// from the data pointer. Over a zero-sized
/// pointee the counted handle's storage holds no
/// value at that displacement for the structural
/// projector to land on, so the read stops; over
/// a sized pointee the byte-materialised
/// allocation serves the same read exactly. The
/// minimal shape is a bare `Arc` round trip
/// (`into_raw` / `from_raw` / `clone` over a
/// zero-sized pointee, no waker involved), pinned
/// at its split in the tranche's battery
/// (`driver_waker_retire`) as the clone family's
/// remainder, alongside the full waker
/// composition.
fn mir_std_waker_kind(kind: Builtin) -> bool {
    matches!(kind, Builtin::WakerWake | Builtin::WakerWakeByRef)
}

/// Whether a `Write` method's `Self` type names one of the
/// standard-stream receivers proper: the public `std::io`
/// stream handles and their locks, and the `std::sys` stdio
/// handles the panic runtime writes through directly. (The
/// wider [`stream_write_receiver`] additionally names
/// `Vec<u8>`, whose writes stay modelled in every
/// configuration: it is not a stdio handle.)
pub(crate) fn stdio_write_receiver(self_ty: &str) -> bool {
    let self_ty = crate::builtins::self_ty_key(self_ty);
    matches!(
        self_ty,
        "std::io::Stdout"
            | "std::io::StdoutLock"
            | "std::io::Stderr"
            | "std::io::StderrLock"
            | "std::sys::stdio::unix::Stdout"
            | "std::sys::stdio::unix::Stderr"
    )
}

/// Whether a `Read` / `BufRead` method's `Self` type names
/// the standard input handle or its lock.
pub(crate) fn stdio_read_receiver(self_ty: &str) -> bool {
    let self_ty = crate::builtins::self_ty_key(self_ty);
    matches!(self_ty, "std::io::Stdin" | "std::io::StdinLock")
}

/// Whether this call is one of the stdio `Read` / `Write` /
/// `BufRead` calls the io family's phase-2 retirement covers
/// (see [`mir_std_retires_claim`]): a trait leaf method whose
/// `Self` is a standard-stream receiver, or `Stdin`'s
/// inherent `read_line`. Conversion emits no builtin node for
/// these calls under a MIR sysroot (see `file_io_terminator`
/// in mir_convert), and the execution-side file-io paths gate
/// on the same predicate, so a call in that configuration is
/// served by the collected std body or fails — never silently
/// re-modelled.
pub(crate) fn mir_std_stdio_io_call(name: &str, generic_args: &[String]) -> bool {
    let name_cow = crate::builtins::io_spelling(name);
    let name = &*name_cow;
    if name == "std::io::Stdin::read_line" {
        return true;
    }
    let self_ty = generic_args
        .first()
        .map(|tag| {
            crate::builtins::self_ty_key(
                tag.trim_start_matches("&mut ")
                    .trim_start_matches('&')
                    .trim(),
            )
        })
        .unwrap_or("");
    match name {
        "std::io::Write::write" | "std::io::Write::write_all" | "std::io::Write::flush" => {
            stdio_write_receiver(self_ty)
        }
        "std::io::Read::read"
        | "std::io::Read::read_exact"
        | "std::io::Read::read_to_end"
        | "std::io::Read::read_to_string"
        | "std::io::Read::read_buf"
        | "std::io::Read::read_buf_exact"
        | "std::io::BufRead::read_line"
        | "std::io::BufRead::read_until" => stdio_read_receiver(self_ty),
        _ => false,
    }
}

/// The [`Builtin`] kinds of the print/`fmt` entry family (see
/// [`mir_std_retires_claim`]).
fn mir_std_fmt_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::Print
            | Builtin::Eprint
            | Builtin::AttemptPrint
            | Builtin::AttemptEprint
            | Builtin::WriteFmt
            | Builtin::FmtWrite
            | Builtin::Format
            | Builtin::FmtNumFmt
            | Builtin::FmtNumFormatInto { .. }
            | Builtin::ArgumentsFromStr
            | Builtin::ArgumentsNew
            | Builtin::ArgumentNew(_)
            | Builtin::ArgumentFromUsize
            | Builtin::FormatterWriteStr
            | Builtin::FormatterWriteChar
            | Builtin::FormatterPad
            | Builtin::FormatterWriteFmt
            | Builtin::FormatterAlternate
            | Builtin::FormatterWidth
            | Builtin::FormatterPrecision
            | Builtin::FormatterFill
            | Builtin::FormatterSignPlus
            | Builtin::FormatterSignAwareZeroPad
            | Builtin::DebugStructFinish { .. }
            | Builtin::DebugTupleFinish { .. }
            | Builtin::DebugStructFieldsFinish
            | Builtin::DebugTupleFieldsFinish
            | Builtin::FmtBuilderNew(_)
            | Builtin::FmtBuilderEntry
            | Builtin::FmtBuilderMapEntry
            | Builtin::FmtBuilderStructField
            | Builtin::FmtBuilderTupleField
            | Builtin::FmtBuilderFinish { .. }
    )
}

/// Resolve a `core::unicode::unicode_data` skiplist lookup
/// callee (`<module>::lookup_slow`) to its builtin. The
/// property modules are core's generated tables; only the
/// modules whose lookup has the skiplist shape are modelled
/// (see [`UnicodeProperty`]), and a name in any other shape
/// stays an explicit unsupported call.
fn unicode_lookup_slow(canonical: &str) -> Option<Builtin> {
    let module = canonical.strip_suffix("::lookup_slow")?;
    let property = match module {
        "core::unicode::unicode_data::alphabetic" => UnicodeProperty::Alphabetic,
        "core::unicode::unicode_data::case_ignorable" => UnicodeProperty::CaseIgnorable,
        "core::unicode::unicode_data::cf" => UnicodeProperty::Cf,
        "core::unicode::unicode_data::cn_planes_0_3" => UnicodeProperty::CnPlanes03,
        "core::unicode::unicode_data::default_ignorable_code_point" => {
            UnicodeProperty::DefaultIgnorableCodePoint
        }
        "core::unicode::unicode_data::grapheme_extend" => UnicodeProperty::GraphemeExtend,
        "core::unicode::unicode_data::lt" => UnicodeProperty::Lt,
        "core::unicode::unicode_data::n" => UnicodeProperty::N,
        _ => return None,
    };
    Some(Builtin::UnicodeLookupSlow(property))
}

/// Resolve a primitive float method callee
/// (`core::f64::<impl f64>::sqrt`, `std::f32::<impl f32>::floor`,
/// ...) to its builtin. The methods live partly in `core` and partly
/// in `std`; both prefixes name the same inherent impls, so either is
/// accepted for every modelled method. A float method this registry
/// does not model stays an explicit unsupported call.
fn float_method(canonical: &str) -> Option<Builtin> {
    if let Some(rest) = canonical
        .strip_prefix("core::f128::<impl f128>::")
        .or_else(|| canonical.strip_prefix("std::f128::<impl f128>::"))
    {
        return float128_method(rest);
    }
    if let Some(rest) = canonical
        .strip_prefix("core::f16::<impl f16>::")
        .or_else(|| canonical.strip_prefix("std::f16::<impl f16>::"))
    {
        return float_method_named(rest).map(|op| Builtin::Float16Method { op });
    }
    let (method, f32) = if let Some(rest) = canonical
        .strip_prefix("core::f32::<impl f32>::")
        .or_else(|| canonical.strip_prefix("std::f32::<impl f32>::"))
    {
        (rest, true)
    } else if let Some(rest) = canonical
        .strip_prefix("core::f64::<impl f64>::")
        .or_else(|| canonical.strip_prefix("std::f64::<impl f64>::"))
    {
        (rest, false)
    } else {
        return None;
    };
    let op = float_method_named(method)?;
    Some(Builtin::FloatMethod { f32, op })
}

/// The shared inherent-method name table for the float types.
fn float_method_named(method: &str) -> Option<FloatOp> {
    use FloatOp as O;
    let op = match method {
        "is_nan" => O::IsNan,
        "is_infinite" => O::IsInfinite,
        "is_finite" => O::IsFinite,
        "is_sign_positive" => O::IsSignPositive,
        "is_sign_negative" => O::IsSignNegative,
        "abs" => O::Abs,
        "sqrt" => O::Sqrt,
        "floor" => O::Floor,
        "ceil" => O::Ceil,
        "round" => O::Round,
        "round_ties_even" => O::RoundTiesEven,
        "trunc" => O::Trunc,
        "fract" => O::Fract,
        "recip" => O::Recip,
        "signum" => O::Signum,
        "to_degrees" => O::ToDegrees,
        "to_radians" => O::ToRadians,
        "powi" => O::Powi,
        "powf" => O::Powf,
        "min" => O::Min,
        "max" => O::Max,
        "exp" => O::Exp,
        "exp2" => O::Exp2,
        "exp_m1" => O::ExpM1,
        "ln" => O::Ln,
        "ln_1p" => O::Ln1p,
        "log" => O::Log,
        "log2" => O::Log2,
        "log10" => O::Log10,
        "sin" => O::Sin,
        "cos" => O::Cos,
        "tan" => O::Tan,
        "asin" => O::Asin,
        "acos" => O::Acos,
        "atan" => O::Atan,
        "atan2" => O::Atan2,
        "sin_cos" => O::SinCos,
        "sinh" => O::Sinh,
        "cosh" => O::Cosh,
        "tanh" => O::Tanh,
        "asinh" => O::Asinh,
        "acosh" => O::Acosh,
        "atanh" => O::Atanh,
        "cbrt" => O::Cbrt,
        "hypot" => O::Hypot,
        "mul_add" => O::MulAdd,
        "div_euclid" => O::DivEuclid,
        "rem_euclid" => O::RemEuclid,
        "copysign" => O::CopySign,
        "to_bits" => O::ToBits,
        "from_bits" => O::FromBits,
        _ => return None,
    };
    Some(op)
}

/// Resolve an `f128` inherent method name to its builtin. Only
/// the operations the binary128 module implements exactly are
/// registered; the rest (e.g. `powf`, the trigonometric family)
/// stay explicit unsupported calls.
fn float128_method(method: &str) -> Option<Builtin> {
    use FloatOp as O;
    let op = match method {
        "is_nan" => O::IsNan,
        "is_infinite" => O::IsInfinite,
        "is_finite" => O::IsFinite,
        "is_sign_positive" => O::IsSignPositive,
        "is_sign_negative" => O::IsSignNegative,
        "abs" => O::Abs,
        "sqrt" => O::Sqrt,
        "floor" => O::Floor,
        "ceil" => O::Ceil,
        "round" => O::Round,
        "round_ties_even" => O::RoundTiesEven,
        "trunc" => O::Trunc,
        "fract" => O::Fract,
        "recip" => O::Recip,
        "signum" => O::Signum,
        "powi" => O::Powi,
        "min" => O::Min,
        "max" => O::Max,
        "to_bits" => O::ToBits,
        "from_bits" => O::FromBits,
        _ => return None,
    };
    Some(Builtin::Float128Method { op })
}

/// Registration fragment of the builtin name registry: the caller-location and `va_arg` intrinsics.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn direct_intrinsic_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::intrinsics::caller_location" | "core::intrinsics::caller_location" => {
            Builtin::CallerLocation
        }
        "std::intrinsics::va_arg" | "core::intrinsics::va_arg" => Builtin::VaArg,
        _ => return None,
    })
}


/// The [`Builtin`] kinds of the `dyn Any` leaf family
/// (see [`mir_std_retires_claim`]): the `is`,
/// `downcast_ref` / `downcast_mut` and by-value
/// `downcast` methods of the `dyn Any` types, whose
/// models judge the receiver's payload tag directly.
/// Their real bodies judge through a virtual
/// `Any::type_id` call on the receiver, which resolves
/// over a body-built receiver from the start (its
/// vtable is a collected constant) but not over a
/// caught panic payload: the modelled panic path (the
/// shim boundary) fabricates the payload's box, no
/// unsizing cast in any collected body names its
/// vtable, and the concrete `type_id` body is not in
/// the program. The driver's dyn demand now names the
/// payload vtables itself (see `payload_trait_refs`
/// in the driver): for every payload type a scanned
/// body can raise -- a `panic_any` / `begin_panic`
/// call's argument type, and the `&str` / `String`
/// pair of the modelled message panics -- it demands
/// the `Any` vtable's method bodies, so the dispatch
/// resolves over a caught payload (assert and
/// formatted messages, `panic_any` payloads of guest
/// and std types, resumed and thread-joined payloads
/// alike) exactly as over a body-built receiver, and
/// the three kinds retire together.
///
/// Two payload compositions stop identically with the
/// claims modelled and with them retired (both
/// A/B-verified against the pre-retirement main), for
/// reasons outside this family: dropping a caught
/// `panic_any` payload's box, whose recorded drop
/// glue calls a destructor body holding a Drop
/// terminator the conversion cannot plan; and a
/// panic hook's `payload()` downcast, whose fabricated
/// reference is an address-only pointer in this
/// model. Both are pinned at their split in the
/// tranche's battery (`driver_dyn_any_retire`).
fn mir_std_dyn_any_kind(kind: Builtin) -> bool {
    matches!(
        kind,
        Builtin::DynAnyDowncastRef | Builtin::DynAnyDowncast(_) | Builtin::DynAnyIs
    )
}
