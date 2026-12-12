//! Runtime support for calls whose bodies exist only in std/core,
//! plus the `core::fmt` formatting engine.
//!
//! The interpreter executes guest functions from converted bodies.
//! Some callees have no body anywhere in the guest program — they
//! *are* the standard library (`std::io::_print`, the `fmt::Arguments`
//! constructors, iterator adapters over std types, ...). Those calls
//! are converted to [`crate::ir::TerminatorKind::CallBuiltin`] and
//! executed here, against the same value model as everything else.
//! This is the main path for printing, not a fallback: there is no
//! other `_print` to fall back to.
//!
//! Design notes:
//! * A `core::fmt::rt::Argument` is a value + formatter function
//!   pointer pair in core. The pointer's target is std code with no
//!   converted body, so it cannot be represented; the pair
//!   (formatting trait, pointee type tag) is stored instead
//!   ([`Value::FmtArg`]). That pair is exactly what core's formatter
//!   dispatch keys on, and the pointee is read through the stored
//!   reference when the arguments are formatted — as the real
//!   `format_args!` reads through it at print time.
//! * `fmt::Arguments` in its placeholder form is an encoded byte
//!   template plus an argument array (core `fmt::Arguments::new`).
//!   The template encoding and the write loop are mirrored from
//!   Rust 1.100.0 `core::fmt` (see `format_template`), and the
//!   padding rules mirror `Formatter::pad` / `pad_integral`.

// The glob re-exports below keep every pre-split `crate::builtins::*`
// path working. Some of them re-export nothing at `pub(crate)`
// visibility, and some are not referenced through this facade; both
// are intentional, so the unused-imports lint is allowed here.
#![allow(unused_imports)]

use crate::error::InterpError;
use crate::value::Value;

mod alloc_error;
mod atomics;
mod backtrace;
mod btree;
mod clone;
mod collections;
mod defaults;
mod dispatch;
mod equality;
mod feature_detect;
mod ffi;
mod floats;
mod fmt;
mod fs;
mod harness;
mod hash;
mod io;
mod io_error;
mod iterators;
mod libc;
mod libc_io;
mod libc_sys;
mod lookup;
mod names;
mod net;
mod panic_report;
mod path;
mod pointer;
mod primitives;
mod process;
mod random;
mod ranges;
mod registry;
mod resolve;
mod simd;
mod signals;
mod strings;
mod sync;
mod time;
mod unicode;
mod ub_checks;
mod values;
mod views;
mod waker;

pub(crate) use self::alloc_error::*;
pub(crate) use self::atomics::*;
pub(crate) use self::backtrace::*;
pub(crate) use self::btree::*;
pub(crate) use self::clone::*;
pub(crate) use self::collections::*;
pub(crate) use self::defaults::*;
pub(crate) use self::dispatch::*;
pub(crate) use self::equality::*;
pub(crate) use self::feature_detect::*;
pub(crate) use self::ffi::*;
pub(crate) use self::floats::*;
pub(crate) use self::fmt::*;
pub(crate) use self::fs::*;
pub(crate) use self::harness::*;
pub(crate) use self::hash::*;
pub(crate) use self::io::*;
pub(crate) use self::io_error::*;
pub(crate) use self::iterators::*;
pub(crate) use self::libc::*;
pub(crate) use self::libc_io::*;
pub(crate) use self::libc_sys::*;
pub(crate) use self::lookup::*;
pub(crate) use self::names::*;
pub(crate) use self::net::*;
pub(crate) use self::panic_report::*;
pub(crate) use self::path::*;
pub(crate) use self::pointer::*;
pub(crate) use self::primitives::*;
pub(crate) use self::process::*;
pub(crate) use self::random::*;
pub(crate) use self::ranges::*;
pub(crate) use self::registry::*;
pub(crate) use self::resolve::*;
pub(crate) use self::simd::*;
pub(crate) use self::signals::*;
pub(crate) use self::strings::*;
pub(crate) use self::sync::*;
pub(crate) use self::time::*;
pub(crate) use self::unicode::*;
pub(crate) use self::ub_checks::*;
pub(crate) use self::values::*;
pub(crate) use self::views::*;
pub(crate) use self::waker::*;

pub use self::iterators::{
    body_served_iterator_tag, hash_collection_tag, hash_iterator_tag, iterator_consumer_modelled,
    iterator_len_modelled, iterator_next_back_modelled, iterator_next_modelled,
};
pub use self::lookup::{
    consumes_caller_location, fmt_trait_method, foreign_helper_lookup, intrinsic_lookup, lookup,
    lookup_qualified, mir_std_retires_claim, net_trait_method, runtime_name_fallback,
};
pub(crate) use self::lookup::{
    is_file_io_call, mir_std_stdio_io_call, stdio_read_receiver, stdio_write_receiver,
};
pub use self::names::{canonical_name, ty_tag, ty_tag_full};
pub use self::registry::{
    BitOp, Builtin, FastFloatOp, FetchOp, FloatOp, FsSysOp, PathPart, RangeContainsKind, RelOp,
    SatOp, SimdOp,
    TrimSide,
};

fn unsupported(what: impl Into<String>) -> InterpError {
    InterpError::UnsupportedTerminator {
        kind: format!("runtime support: {}", what.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The value `DirectiveSet::default()` is modelled with:
    /// the empty directive set -- an empty inline `SmallVec`
    /// (capacity word 0, the union data word holding the
    /// uninitialised inline buffer) and `max_level` at
    /// `LevelFilter::OFF` (the `None` case of its `Option`
    /// field). See the `DirectiveSet` arm of
    /// `default_value_for_tag`.
    fn expected_directive_set_default() -> Value {
        Value::Enum {
            variant: 0,
            fields: vec![
                Value::Enum {
                    variant: 0,
                    fields: vec![
                        Value::Uint(0),
                        Value::Enum {
                            variant: 0,
                            fields: vec![
                                Value::Enum {
                                    variant: 0,
                                    fields: vec![Value::Enum {
                                        variant: 0,
                                        fields: vec![Value::Uninit],
                                    }],
                                },
                                Value::Tuple(vec![Value::Uninit, Value::Uint(0)]),
                            ],
                        },
                    ],
                },
                Value::Enum {
                    variant: 0,
                    fields: vec![Value::Enum {
                        variant: 0,
                        fields: Vec::new(),
                    }],
                },
            ],
        }
    }

    /// The rustdoc entry program asks for
    /// `DirectiveSet<StaticDirective>::default()` (the
    /// eleventh stop on the rustdoc execution path). Without
    /// the `default_value_for_tag` arm the tag resolves to
    /// `None` here and the `Default::default` builtin raises
    /// the runtime-support error the chain stops on, so this
    /// test fails with the arm removed.
    #[test]
    fn directive_set_default_is_the_empty_set() {
        let expected = expected_directive_set_default();
        // The spelling the rustdoc chain stops on.
        assert_eq!(
            default_value_for_tag(
                "tracing_subscriber::filter::directive::DirectiveSet<tracing_subscriber::filter::directive::StaticDirective>"
            ),
            Some(expected.clone())
        );
        // The same tag named through an explicit `extern
        // crate` item (the naming crate's prefix).
        assert_eq!(
            default_value_for_tag(
                "rustc_log::tracing_subscriber::filter::directive::DirectiveSet<tracing_subscriber::filter::directive::StaticDirective>"
            ),
            Some(expected.clone())
        );
        // The `EnvFilter` dynamics set is the same generic
        // impl with the same empty shape.
        assert_eq!(
            default_value_for_tag(
                "tracing_subscriber::filter::directive::DirectiveSet<tracing_subscriber::filter::env::directive::Directive>"
            ),
            Some(expected)
        );
        // The public wrapper is a different `Default` impl
        // and stays unmodelled.
        assert_eq!(
            default_value_for_tag("tracing_subscriber::filter::targets::Targets"),
            None
        );
    }

    /// The net model's name lookup answers only the one
    /// `ToSocketAddrs` method name; near-misses (another
    /// trait's method, the trait path without the method)
    /// stay unmodelled so a collected body is never shadowed.
    #[test]
    fn net_trait_method_matches_only_to_socket_addrs() {
        assert_eq!(
            net_trait_method("std::net::ToSocketAddrs::to_socket_addrs"),
            Some(Builtin::ToSocketAddrs)
        );
        assert_eq!(net_trait_method("std::net::ToSocketAddrs"), None);
        assert_eq!(
            net_trait_method("std::net::TcpListener::bind"),
            None
        );
    }

    /// The randomness model's name lookup answers only the
    /// one `Rng::fill_bytes` trait path, and its `Self` gate
    /// accepts only the `SystemRng` spellings (through the
    /// receiver's reference layers).
    #[test]
    fn rng_trait_method_matches_only_fill_bytes() {
        assert_eq!(
            rng_trait_method("std::random::Rng::fill_bytes"),
            Some(Builtin::RngFillBytes)
        );
        assert_eq!(
            rng_trait_method("core::random::Rng::fill_bytes"),
            Some(Builtin::RngFillBytes)
        );
        assert_eq!(rng_trait_method("std::random::Rng"), None);
        assert_eq!(
            rng_trait_method("std::random::Distribution::sample"),
            None
        );
        assert!(is_system_rng_self("std::random::SystemRng"));
        assert!(is_system_rng_self("&mut std::random::SystemRng"));
        assert!(is_system_rng_self("&mut &mut std::random::SystemRng"));
        assert!(!is_system_rng_self("my_rng::MyRng"));
        assert!(!is_system_rng_self("std::random::SystemRngHolder"));
    }

    /// Literal socket addresses resolve without any name
    /// lookup, in the canonical `SocketAddr` shape.
    #[test]
    fn socket_addr_str_parses_literals() {
        assert_eq!(
            parse_socket_addr_str("127.0.0.1:0"),
            Ok(vec![socket_addr_v4_value([127, 0, 0, 1], 0)])
        );
        assert_eq!(
            parse_socket_addr_str("192.0.2.7:65535"),
            Ok(vec![socket_addr_v4_value([192, 0, 2, 7], 65535)])
        );
        assert_eq!(
            parse_socket_addr_str("[::1]:80"),
            Ok(vec![socket_addr_v6_value(
                [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
                80,
                0,
                0
            )])
        );
    }

    /// `localhost` is the one name the model resolves (the
    /// loopback entry every host table carries); literal
    /// hosts with ports resolve; every other name is the
    /// resolver failure, never an invented address.
    #[test]
    fn socket_addr_str_resolves_localhost_only() {
        assert_eq!(
            parse_socket_addr_str("localhost:80"),
            Ok(vec![socket_addr_v4_value([127, 0, 0, 1], 80)])
        );
        assert_eq!(
            parse_socket_addr_str("10.0.0.9:22"),
            Ok(vec![socket_addr_v4_value([10, 0, 0, 9], 22)])
        );
        assert_eq!(parse_socket_addr_str("example.invalid:80"), Err(()));
        assert_eq!(parse_socket_addr_str("localhost"), Err(()));
        assert_eq!(parse_socket_addr_str("localhost:http"), Err(()));
        assert_eq!(parse_socket_addr_str("127.0.0.1:99999"), Err(()));
        assert_eq!(parse_socket_addr_str(""), Err(()));
    }

    /// A bare `SocketAddrV4` value normalizes into the
    /// wrapped `SocketAddr` form; a `SocketAddr` passes
    /// through unchanged; a non-address value is refused.
    #[test]
    fn socket_addr_value_normalizes() {
        let v4 = Value::Enum {
            variant: 0,
            fields: vec![ipv4_value([127, 0, 0, 1]), Value::Uint(443)],
        };
        assert_eq!(
            socket_addr_value(&v4),
            Some(socket_addr_v4_value([127, 0, 0, 1], 443))
        );
        let wrapped = socket_addr_v4_value([127, 0, 0, 1], 443);
        assert_eq!(socket_addr_value(&wrapped), Some(wrapped));
        assert_eq!(socket_addr_value(&Value::Uint(443)), None);
        assert_eq!(socket_addr_value(&Value::Str("127.0.0.1:443".into())), None);
    }

    /// The `(address, port)` pair forms: an `IpAddr` value
    /// and a bare `Ipv6Addr` value both combine with the
    /// port.
    #[test]
    fn ip_addr_with_port_combines() {
        let ip = Value::Enum {
            variant: 0,
            fields: vec![ipv4_value([127, 0, 0, 1])],
        };
        assert_eq!(
            ip_addr_with_port(&ip, 8080),
            Some(socket_addr_v4_value([127, 0, 0, 1], 8080))
        );
        let mut octets = [0u8; 16];
        octets[15] = 1;
        assert_eq!(
            ip_addr_with_port(&ipv6_value(octets), 8080),
            Some(socket_addr_v6_value(octets, 8080, 0, 0))
        );
        assert_eq!(ip_addr_with_port(&Value::Bool(true), 8080), None);
    }

    /// Static key resolution: an exact spelling wins; a
    /// reference spelled through an `extern crate .. as ..`
    /// alias resolves to the definition's key; a shared name
    /// resolves through its `#DefId` form; ambiguity and
    /// absence resolve nothing.
    #[test]
    fn resolve_static_key_handles_alias_spellings() {
        let keys: Vec<String> = vec![
            "cross_crate_def::EII1_IMPL".to_string(),
            "other::DECL".to_string(),
            "dup::ITEM#DefId(0:1)".to_string(),
            "dup::ITEM#DefId(0:2)".to_string(),
        ];
        let mut iter = || keys.iter();
        assert_eq!(
            resolve_static_key(iter(), "cross_crate_def::EII1_IMPL"),
            Some("cross_crate_def::EII1_IMPL")
        );
        assert_eq!(
            resolve_static_key(iter(), "cross_crate_def::codegen::EII1_IMPL"),
            Some("cross_crate_def::EII1_IMPL")
        );
        assert_eq!(
            resolve_static_key(iter(), "dup::ITEM"),
            None,
            "two disambiguated registrations are ambiguous"
        );
        assert_eq!(
            resolve_static_key(iter(), "dup::ITEM#DefId(0:2)"),
            Some("dup::ITEM#DefId(0:2)")
        );
        assert_eq!(resolve_static_key(iter(), "missing::ITEM"), None);
        assert_eq!(
            resolve_static_key(iter(), "cross_crate_def::codegen::DECL"),
            None
        );
    }

    /// The guard tag parser the `format_value` forwarding arm
    /// keys on: without it the arm never fires (the driver
    /// tests for guard formatting fail with it broken), and a
    /// loose match would forward for the cell itself.
    #[test]
    fn guard_elem_tag_names_the_guarded_type() {
        // Both crate spellings, the lifetime rendered or
        // elided, and both guard types.
        assert_eq!(
            guard_elem_tag("std::cell::Ref<'_, i32>"),
            Some("i32".to_string())
        );
        assert_eq!(
            guard_elem_tag("core::cell::Ref<'a, String>"),
            Some("String".to_string())
        );
        assert_eq!(guard_elem_tag("std::cell::Ref<i32>"), Some("i32".to_string()));
        assert_eq!(
            guard_elem_tag("std::cell::RefMut<'_, alloc::vec::Vec<i32>>"),
            Some("alloc::vec::Vec<i32>".to_string())
        );
        assert_eq!(
            guard_elem_tag("&std::cell::Ref<'_, bool>"),
            Some("bool".to_string())
        );
        // The cell itself and unrelated types are not guards:
        // the head must be followed directly by the argument
        // list.
        assert_eq!(guard_elem_tag("std::cell::RefCell<i32>"), None);
        assert_eq!(guard_elem_tag("std::cell::RefCell<'_, i32>"), None);
        assert_eq!(guard_elem_tag("my_crate::Ref<'_, i32>"), None);
        assert_eq!(guard_elem_tag("i32"), None);
    }
    #[test]
    fn ub_check_helper_classifies_the_diverted_names() {
        // The runtime predicate and its shims, in the spellings
        // the driver renders (either crate prefix), plus the
        // alignment predicate and the select intrinsic's
        // wrapper.
        assert_eq!(
            ub_check_helper("core::ub_checks::maybe_is_nonoverlapping::runtime"),
            Some(UbCheckHelper::Nonoverlapping)
        );
        assert_eq!(
            ub_check_helper("std::ptr::const_ptr::<impl *const T>::is_aligned_to"),
            Some(UbCheckHelper::IsAlignedTo)
        );
        assert_eq!(
            ub_check_helper("core::ptr::mut_ptr::<impl *mut T>::is_aligned_to"),
            Some(UbCheckHelper::IsAlignedTo)
        );
        assert_eq!(
            ub_check_helper("std::hint::select_unpredictable"),
            Some(UbCheckHelper::SelectUnpredictable)
        );
        assert_eq!(
            ub_check_helper("std::ptr::copy_nonoverlapping::precondition_check"),
            Some(UbCheckHelper::CopyNonoverlappingPrecondition)
        );
        assert_eq!(
            ub_check_helper("core::ptr::copy::precondition_check"),
            Some(UbCheckHelper::CopyPrecondition)
        );
        // The operations themselves, and other operations'
        // shims, are not diverted.
        assert_eq!(ub_check_helper("std::ptr::copy_nonoverlapping"), None);
        assert_eq!(ub_check_helper("std::ptr::read::precondition_check"), None);
        assert_eq!(ub_check_helper("std::ptr::copy"), None);
        // Only the helpers whose bodies panic exclusively
        // through `panic_nounwind` / `panic_nounwind_fmt` get
        // the `Terminate` call-block marking.
        assert!(UbCheckHelper::Nonoverlapping.panics_are_nounwind());
        assert!(UbCheckHelper::CopyNonoverlappingPrecondition.panics_are_nounwind());
        assert!(UbCheckHelper::CopyPrecondition.panics_are_nounwind());
        assert!(!UbCheckHelper::IsAlignedTo.panics_are_nounwind());
        assert!(!UbCheckHelper::SelectUnpredictable.panics_are_nounwind());
    }

    /// An item the library defines both as a module item
    /// and as an inherent method of the primitive type the
    /// module is named for is claimed under its module
    /// spelling; a caller naming the method spelling (the
    /// buffered readers' `read_line` tail names
    /// `core::str::<impl str>::from_utf8`) reaches the same
    /// model through the qualified lookup's inherent-method
    /// retry, under a crate-qualified spelling alike.
    #[test]
    fn inherent_method_spelling_reaches_the_module_claim() {
        assert_eq!(
            lookup_qualified("core::str::from_utf8"),
            Some(Builtin::StrFromUtf8)
        );
        assert_eq!(
            lookup_qualified("core::str::<impl str>::from_utf8"),
            Some(Builtin::StrFromUtf8)
        );
        assert_eq!(
            lookup_qualified("krate::core::str::<impl str>::from_utf8"),
            Some(Builtin::StrFromUtf8)
        );
        // A method registered under its own spelling is
        // served by that registration, exactly as before.
        assert_eq!(
            lookup_qualified("core::str::<impl str>::len"),
            Some(Builtin::StrLen)
        );
        // A trait implementation's method belongs to the
        // trait, not to a module item: the impl segment
        // naming a trait never flattens onto a module claim.
        assert_eq!(
            lookup_qualified(
                "core::str::<impl core::borrow::Borrow<str> for str>::from_utf8"
            ),
            None
        );
        // An inherent method with no module claim of the
        // same name stays unclaimed.
        assert_eq!(
            lookup_qualified("core::str::<impl str>::from_utf8_unchecked"),
            None
        );
    }

    /// The `str` UTF-8 conversion's claim retires under a
    /// MIR sysroot under both spellings, so the conversion
    /// the sysroot configuration executes is std's own body
    /// for the method spelling (as it always was) and for
    /// the module spelling alike; the neighbouring
    /// `to_string_lossy` claim is a deliberate pin that
    /// stays claimed in every configuration.
    #[test]
    fn mir_std_retires_from_utf8_under_both_spellings() {
        assert!(mir_std_retires_claim("core::str::from_utf8"));
        assert!(mir_std_retires_claim("core::str::<impl str>::from_utf8"));
        assert!(!mir_std_retires_claim(
            "std::ffi::OsStr::to_string_lossy"
        ));
    }

    /// The io `BufGuard` leaf retires under a MIR
    /// sysroot: `BufWriter::flush_buf`'s guard method is
    /// served by std's own body in that configuration.
    /// The enclosing `flush_buf` name itself is claimed
    /// by no model, so it does not enter the predicate.
    #[test]
    fn mir_std_retires_buf_guard_remaining() {
        assert!(mir_std_retires_claim(
            "std::io::BufWriter::<W>::flush_buf::BufGuard::remaining"
        ));
        assert!(!mir_std_retires_claim(
            "std::io::BufWriter::<W>::flush_buf"
        ));
    }

    /// The `str` / `OsStr` residual surface retires under
    /// a MIR sysroot: the byte-level `str` reads and
    /// slices, the pattern predicates and trims, the
    /// `OsStr` ASCII leaves, and the boxed `OsStr`
    /// rebuild (the transmute conversion's wrapper-chain
    /// identity serves the body's cast under this
    /// configuration).
    #[test]
    fn mir_std_retires_str_osstr_residual_surface() {
        assert!(mir_std_retires_claim("core::str::<impl str>::len"));
        assert!(mir_std_retires_claim("core::str::<impl str>::is_empty"));
        assert!(mir_std_retires_claim("core::str::<impl str>::as_bytes"));
        assert!(mir_std_retires_claim("core::str::<impl str>::trim"));
        assert!(mir_std_retires_claim("core::str::<impl str>::trim_start"));
        assert!(mir_std_retires_claim("core::str::<impl str>::trim_end"));
        assert!(mir_std_retires_claim("core::str::<impl str>::contains"));
        assert!(mir_std_retires_claim("core::str::<impl str>::starts_with"));
        assert!(mir_std_retires_claim("core::str::<impl str>::ends_with"));
        assert!(mir_std_retires_claim(
            "core::str::<impl str>::trim_matches"
        ));
        assert!(mir_std_retires_claim(
            "core::str::<impl str>::as_bytes_mut"
        ));
        assert!(mir_std_retires_claim(
            "core::str::<impl str>::make_ascii_uppercase"
        ));
        assert!(mir_std_retires_claim(
            "core::str::<impl str>::make_ascii_lowercase"
        ));
        assert!(mir_std_retires_claim(
            "core::str::<impl str>::to_uppercase"
        ));
        assert!(mir_std_retires_claim(
            "core::str::<impl str>::to_lowercase"
        ));
        assert!(mir_std_retires_claim(
            "std::ffi::OsStr::to_ascii_lowercase"
        ));
        assert!(mir_std_retires_claim(
            "std::ffi::OsStr::make_ascii_lowercase"
        ));
        assert!(mir_std_retires_claim(
            "std::ffi::OsStr::make_ascii_uppercase"
        ));
        assert!(mir_std_retires_claim(
            "std::ffi::OsString::into_boxed_os_str"
        ));
    }

    /// The `str` pattern search machinery retires under
    /// a MIR sysroot: the sysroot configuration collects
    /// `StrSearcher::new`'s body and the `memchr` /
    /// `memrchr` bodies from core's own MIR, the word
    /// loads the byte search makes over byte-denominated
    /// storage being exact under the shared load
    /// judgements (see `mir_std_str_search_kind`). The
    /// neighbouring `to_string_lossy` claim is a
    /// deliberate pin that stays claimed in every
    /// configuration, and does not retire with it.
    #[test]
    fn mir_std_retires_str_pattern_search_machinery() {
        assert!(mir_std_retires_claim(
            "std::str::pattern::StrSearcher::new"
        ));
        assert!(mir_std_retires_claim("core::slice::memchr::memchr"));
        assert!(mir_std_retires_claim("core::slice::memchr::memrchr"));
        assert!(!mir_std_retires_claim(
            "std::ffi::OsStr::to_string_lossy"
        ));
    }

    /// The unicode property tables' skiplist lookups
    /// retire under a MIR sysroot: with the sysroot's
    /// always-encode-mir build the `#[inline(never)]`
    /// `lookup_slow` bodies the shipped rmeta omits are
    /// collected, and they walk the same seeded table
    /// statics the model replays (see
    /// `mir_std_unicode_kind`). The modules' `lookup`
    /// entry is inline and was never claimed, and the
    /// neighbouring bitset / byte-map modules
    /// (`lowercase`, `white_space`) are not this claim
    /// and do not retire.
    #[test]
    fn mir_std_retires_unicode_property_lookups() {
        for module in [
            "alphabetic",
            "case_ignorable",
            "cf",
            "cn_planes_0_3",
            "default_ignorable_code_point",
            "grapheme_extend",
            "lt",
            "n",
        ] {
            assert!(
                mir_std_retires_claim(&format!(
                    "core::unicode::unicode_data::{module}::lookup_slow"
                )),
                "{module}::lookup_slow must retire"
            );
        }
        assert!(!mir_std_retires_claim(
            "core::unicode::unicode_data::alphabetic::lookup"
        ));
        assert!(!mir_std_retires_claim(
            "core::unicode::unicode_data::lowercase::lookup"
        ));
        assert!(!mir_std_retires_claim(
            "core::unicode::unicode_data::white_space::lookup"
        ));
    }

    /// The lossy UTF-8 conversion's claim retires under a
    /// MIR sysroot with the `str` conversion family: its
    /// real body loops over the `Utf8Chunks` iterator,
    /// whose step the conversion serves from its collected
    /// body in that configuration. The neighbouring
    /// byte-source lossy conversions (the `OsStr` / `Path`
    /// `to_string_lossy` model, which reads its bytes out
    /// of the path value rather than a byte slice) are a
    /// different claim and do not retire.
    #[test]
    fn mir_std_retires_from_utf8_lossy_with_the_str_family() {
        assert!(mir_std_retires_claim(
            "std::string::String::from_utf8_lossy"
        ));
        assert!(!mir_std_retires_claim(
            "std::ffi::OsStr::to_string_lossy"
        ));
    }

    /// The panic-report family's claims retire under a MIR
    /// sysroot: the comparison-failure entry under both of
    /// its names and the two `Vec` bound-failure entries
    /// under theirs. The panic entry points themselves --
    /// the runtime boundary the shim keeps -- do not retire.
    #[test]
    fn mir_std_retires_panic_family_but_not_the_panic_entry() {
        assert!(mir_std_retires_claim("core::panicking::assert_failed"));
        assert!(mir_std_retires_claim(
            "core::panicking::assert_failed_inner"
        ));
        assert!(mir_std_retires_claim(
            "std::vec::Vec<T>::remove::assert_failed"
        ));
        assert!(mir_std_retires_claim(
            "std::vec::Vec<T>::insert_mut::assert_failed"
        ));
        assert!(!mir_std_retires_claim("core::panicking::panic_fmt"));
        assert!(!mir_std_retires_claim(
            "core::panicking::panic_nounwind_fmt"
        ));
    }

    /// The panic-report leaves whose callers are body-served
    /// retire under a MIR sysroot with the panic family:
    /// `Result::expect`'s leaf, the radix and logarithm
    /// guards, the sort order guard, the `Arc` counter
    /// guard and the `copy_from_slice` length entry.
    /// `Option`'s `unwrap_failed` retires with them: the
    /// `Option::unwrap` method claim's retirement (the
    /// comparison / leaf family) makes the collected
    /// `unwrap` body its caller. The slice / string
    /// index-failure leaves retire with them too: the
    /// `Index` method claims' retirement (the index
    /// family) makes the collected index impl bodies
    /// their callers. The one leaf a sibling family's
    /// model still shadows -- the `RefCell` borrow model
    /// raises `panic_already_borrowed` itself, so no
    /// converted body calls the leaf -- does not retire.
    #[test]
    fn mir_std_retires_panic_report_leaves_with_body_served_callers() {
        assert!(mir_std_retires_claim("core::option::unwrap_failed"));
        assert!(mir_std_retires_claim("std::option::unwrap_failed"));
        assert!(mir_std_retires_claim("core::result::unwrap_failed"));
        assert!(mir_std_retires_claim("std::result::unwrap_failed"));
        assert!(mir_std_retires_claim(
            "core::num::from_ascii_bytes_radix_panic"
        ));
        assert!(mir_std_retires_claim(
            "core::num::imp::int_log10::panic_for_nonpositive_argument"
        ));
        assert!(mir_std_retires_claim(
            "core::slice::sort::shared::smallsort::panic_on_ord_violation"
        ));
        assert!(mir_std_retires_claim("alloc::sync::panic_arc_overflow"));
        assert!(mir_std_retires_claim(
            "core::slice::copy_from_slice_impl::len_mismatch_fail"
        ));
        assert!(!mir_std_retires_claim(
            "core::cell::panic_already_borrowed"
        ));
        assert!(mir_std_retires_claim(
            "core::slice::index::slice_index_fail"
        ));
        assert!(mir_std_retires_claim("core::str::slice_error_fail"));
        assert!(mir_std_retires_claim(
            "core::slice::index::RangeError::report"
        ));
    }

    /// The cell family's claims retire under a MIR
    /// sysroot: the `Cell` surface and the `RefCell`
    /// surface, whose real bodies are field accesses over
    /// the types' own layout. The double-borrow leaf the
    /// `RefCell` bodies bottom out in is a panic-report
    /// leaf, not a cell kind, and does not retire.
    #[test]
    fn mir_std_retires_cell_family_but_not_the_borrow_leaf() {
        for name in [
            "std::cell::Cell<T>::new",
            "std::cell::Cell<T>::get",
            "std::cell::Cell<T>::set",
            "std::cell::Cell<T>::replace",
            "std::cell::Cell<T>::into_inner",
            "std::cell::RefCell<T>::new",
            "std::cell::RefCell<T>::borrow",
            "std::cell::RefCell<T>::borrow_mut",
            "std::cell::RefCell<T>::try_borrow",
            "std::cell::RefCell<T>::try_borrow_mut",
            "std::cell::RefCell<T>::get_mut",
            "std::cell::RefCell<T>::replace",
            "std::cell::RefCell<T>::as_ptr",
        ] {
            assert!(mir_std_retires_claim(name), "{name} must retire");
        }
        assert!(!mir_std_retires_claim(
            "std::cell::panic_already_borrowed"
        ));
        assert!(!mir_std_retires_claim(
            "core::cell::panic_already_borrowed"
        ));
    }

    /// The `ToString::to_string` claim retires under a MIR
    /// sysroot with the alloc family, under both registry
    /// spellings: the trait's default body (and the `str`
    /// specialisation) run `fmt::write` over a real
    /// `String` sink from std's own MIR. The
    /// lossy-conversion entry (`OsStr` / `Path` / `CStr`
    /// `to_string_lossy`, which reads its bytes out of the
    /// path value) is a different claim and does not
    /// retire.
    /// The path surface family's claims retire under a
    /// MIR sysroot: the query and extraction entries
    /// under the spellings the registry serves, the
    /// `components` constructor and the boxed
    /// conversion. The `PathBuf` mutation entries and
    /// the `std::sys::path` `absolute` entry stay
    /// claimed. The lossy conversion over path bytes --
    /// a different claim the doc pins as claimed in
    /// every configuration -- does not retire.
    #[test]
    fn mir_std_retires_path_family_but_not_fs_or_lossy() {
        assert!(mir_std_retires_claim("std::path::Path::_starts_with"));
        assert!(mir_std_retires_claim("std::path::Path::_ends_with"));
        assert!(mir_std_retires_claim("std::path::Path::is_absolute"));
        assert!(mir_std_retires_claim("std::path::Path::components"));
        assert!(mir_std_retires_claim("std::path::Path::is_file"));
        assert!(mir_std_retires_claim("std::path::Path::to_path_buf"));
        assert!(mir_std_retires_claim("std::path::Path::parent"));
        assert!(mir_std_retires_claim("std::path::Path::file_stem"));
        assert!(mir_std_retires_claim(
            "std::path::PathBuf::into_boxed_path"
        ));
        // The mutation entries retire with the
        // denomination judgements in `mir_std_path_kind`:
        // the push interlocked set, the pop and the
        // extension setter.
        assert!(mir_std_retires_claim("std::path::PathBuf::_push"));
        assert!(mir_std_retires_claim("std::path::PathBuf::pop"));
        assert!(mir_std_retires_claim(
            "std::path::PathBuf::_set_extension"
        ));
        assert!(mir_std_retires_claim(
            "std::path::PathBuf::_set_file_name"
        ));
        assert!(mir_std_retires_claim("std::path::Path::_join"));
        assert!(mir_std_retires_claim("std::path::PathBuf::new"));
        assert!(mir_std_retires_claim(
            "std::path::PathBuf::with_capacity"
        ));
        assert!(mir_std_retires_claim(
            "std::sys::path::unix::absolute"
        ));
        // `with_extension` retires with the with-capacity
        // buffer judgements in `mir_std_path_kind`: over
        // the buffer its body builds through
        // `with_capacity` and an unchecked extend, the
        // stem scan's two-byte load composes through the
        // byte view and the stem end's address prices at
        // the block's base.
        assert!(mir_std_retires_claim(
            "std::path::Path::_with_extension"
        ));
        assert!(!mir_std_retires_claim(
            "std::ffi::OsStr::to_string_lossy"
        ));
    }

    /// The fs entry family retires under a MIR
    /// sysroot: the whole-file inners, the open and
    /// create entries and the `DirEntry` accessors --
    /// the file name, the metadata and the path. Their
    /// bodies compose the `File` surface over the
    /// `OpenOptions` entry and bottom out in the libc
    /// leaves the shim layer serves as host calls
    /// (`open64`, `mkdir`, `dirfd`, the stat leaves,
    /// the `statx` syscall). The path entry's body
    /// walks the shared handle's root path, which the
    /// snapshot now builds in the real aggregate form
    /// the walk prices (the handle-in-aggregate
    /// family's work). The `std::sys::fs` layer under
    /// all of them is the shim boundary and stays
    /// claimed.
    #[test]
    fn mir_std_retires_fs_entry_family() {
        assert!(mir_std_retires_claim("std::fs::read::inner"));
        assert!(mir_std_retires_claim(
            "std::fs::read_to_string::inner"
        ));
        assert!(mir_std_retires_claim("std::fs::write::inner"));
        assert!(mir_std_retires_claim(
            "std::fs::OpenOptions::_open"
        ));
        assert!(mir_std_retires_claim(
            "std::fs::DirBuilder::_create"
        ));
        assert!(mir_std_retires_claim("std::fs::DirEntry::path"));
        assert!(mir_std_retires_claim(
            "std::fs::DirEntry::file_name"
        ));
        assert!(mir_std_retires_claim(
            "std::fs::DirEntry::metadata"
        ));
        assert!(!mir_std_retires_claim("std::sys::fs::metadata"));
        assert!(!mir_std_retires_claim("std::sys::fs::read_dir"));
    }

    /// The C string family's claims retire under a MIR
    /// sysroot: the `CStr` constructors and conversions
    /// under both their `std` and `core` spellings, the
    /// lossy conversion under its `alloc` impl spelling,
    /// and the `CString` conversion surface, including
    /// `into_boxed_c_str` (the transmute conversion's
    /// wrapper-chain identity serves its body's box
    /// rebuild under this configuration) and
    /// `CString::new`'s specialization entry (its
    /// default body routes through the `From::from`
    /// model, whose reference-source arm the conversion
    /// family serves, and the composition with
    /// `into_boxed_c_str` prices over the
    /// specialization-built buffer). The leaves those
    /// bodies bottom out in -- the runtime `strlen` the
    /// `from_raw` body calls and the neighbouring
    /// `OsStr` surface -- are different claims and do
    /// not retire either.
    #[test]
    fn mir_std_retires_cstr_family() {
        assert!(mir_std_retires_claim(
            "std::ffi::CStr::from_bytes_with_nul"
        ));
        assert!(mir_std_retires_claim(
            "core::ffi::CStr::from_bytes_with_nul"
        ));
        assert!(mir_std_retires_claim(
            "std::ffi::CStr::from_bytes_until_nul"
        ));
        assert!(mir_std_retires_claim("std::ffi::CStr::to_str"));
        assert!(mir_std_retires_claim(
            "alloc::ffi::c_str::<impl std::ffi::CStr>::to_string_lossy"
        ));
        assert!(mir_std_retires_claim(
            "std::ffi::CString::new::SpecNewImpl::spec_new_impl"
        ));
        assert!(mir_std_retires_claim(
            "std::ffi::CString::from_vec_unchecked"
        ));
        assert!(mir_std_retires_claim(
            "std::ffi::CString::_from_vec_unchecked"
        ));
        assert!(mir_std_retires_claim("std::ffi::CString::from_raw"));
        assert!(mir_std_retires_claim("std::ffi::CString::into_string"));
        assert!(mir_std_retires_claim(
            "std::ffi::CString::into_boxed_c_str"
        ));
        assert!(!mir_std_retires_claim(
            "core::ffi::c_str::strlen::runtime::strlen"
        ));
        assert!(!mir_std_retires_claim(
            "std::ffi::OsStr::to_string_lossy"
        ));
    }

    /// The comparison / `Option` / `Result` leaf
    /// family's claims retire under a MIR sysroot: the
    /// comparison trait methods under their trait-item
    /// names, and the `Option` / `Result` inherent
    /// leaves under their impl-path spellings. The
    /// neighbouring `Clone` claim does not retire with
    /// it (the `Deref` claim retired later, with
    /// tranche 3; see
    /// `mir_std_retires_deref_convert_family`).
    #[test]
    fn mir_std_retires_cmp_and_option_result_leaves() {
        assert!(mir_std_retires_claim("core::cmp::PartialEq::eq"));
        assert!(mir_std_retires_claim("core::cmp::PartialEq::ne"));
        assert!(mir_std_retires_claim(
            "core::cmp::PartialOrd::partial_cmp"
        ));
        assert!(mir_std_retires_claim("core::cmp::PartialOrd::lt"));
        assert!(mir_std_retires_claim("core::cmp::Ord::cmp"));
        assert!(mir_std_retires_claim(
            "core::option::Option<T>::unwrap"
        ));
        assert!(mir_std_retires_claim(
            "core::result::Result<T, E>::unwrap"
        ));
        assert!(mir_std_retires_claim(
            "core::option::Option<T>::is_some"
        ));
        assert!(mir_std_retires_claim(
            "core::option::Option<T>::is_none"
        ));
        assert!(mir_std_retires_claim(
            "core::result::Result<T, E>::is_ok"
        ));
        assert!(mir_std_retires_claim(
            "core::result::Result<T, E>::is_err"
        ));
        assert!(mir_std_retires_claim("core::option::Option<T>::take"));
        assert!(!mir_std_retires_claim("core::panicking::panic_fmt"));
    }

    /// The index family's claims retire under a MIR
    /// sysroot: the `Index` / `IndexMut` method claims
    /// (registered under their `std::` spellings; the
    /// `core::` spellings name no claim, so a call
    /// spelled that way is body-served in every
    /// configuration already). The failure leaves the
    /// collected index impl bodies call retire with the
    /// panic family (asserted in
    /// `mir_std_retires_panic_report_leaves_with_body_served_callers`).
    #[test]
    fn mir_std_retires_index_family() {
        assert!(mir_std_retires_claim("std::ops::Index::index"));
        assert!(mir_std_retires_claim("std::ops::IndexMut::index_mut"));
    }

    /// The `Deref` / conversion leaf family (tranche 3
    /// of the (b)-2 census, completed by the
    /// body-built-product tranche and the clonemat
    /// tranche) retires under a MIR sysroot: the
    /// `Deref::deref`, `DerefMut::deref_mut`,
    /// `AsRef::as_ref`, `AsMut::as_mut`,
    /// `ToOwned::to_owned`, `From::from` and
    /// `Into::into` claims under both their `core::`
    /// and `std::` spellings, and `Clone::clone`,
    /// whose last remainder (e1) the clonemat
    /// judgement cured (see
    /// `mir_std_deref_convert_kind`).
    #[test]
    fn mir_std_retires_deref_convert_family() {
        assert!(mir_std_retires_claim("core::ops::Deref::deref"));
        assert!(mir_std_retires_claim("std::ops::Deref::deref"));
        assert!(mir_std_retires_claim("core::convert::AsRef::as_ref"));
        assert!(mir_std_retires_claim("std::convert::AsRef::as_ref"));
        assert!(mir_std_retires_claim("core::convert::AsMut::as_mut"));
        assert!(mir_std_retires_claim("std::convert::AsMut::as_mut"));
        assert!(mir_std_retires_claim(
            "core::ops::DerefMut::deref_mut"
        ));
        assert!(mir_std_retires_claim(
            "std::ops::DerefMut::deref_mut"
        ));
        assert!(mir_std_retires_claim(
            "std::borrow::ToOwned::to_owned"
        ));
        assert!(mir_std_retires_claim("core::clone::Clone::clone"));
        assert!(mir_std_retires_claim(
            "std::convert::From::from"
        ));
        assert!(mir_std_retires_claim(
            "std::convert::Into::into"
        ));
    }

    /// The `str` pattern search machinery retires under
    /// a MIR sysroot: the sysroot configuration collects
    /// `StrSearcher::new`'s body and the `memchr` /
    /// `memrchr` bodies from core's own MIR, the word
    /// loads those bodies make over byte-denominated
    /// storage being exact under the shared load
    /// judgements (see `mir_std_str_search_kind`). The
    /// neighbouring `contains` claim, whose body takes
    /// the SIMD fast path outside this family, does not
 
    /// The fmt trait-method leaf retires under a MIR
    /// sysroot: the `core::fmt` trait methods named by
    /// their plain trait path, claimed by
    /// `fmt_trait_method` rather than by `lookup`. The
    /// neighbouring machinery claims (the `Formatter`
    /// surface) belong to the fmt family proper, not
    /// to this leaf; a non-fmt trait method does not
    /// retire through this leaf either.
    #[test]
    fn mir_std_retires_fmt_method_leaf() {
        assert!(mir_std_retires_claim("std::fmt::Display::fmt"));
        assert!(mir_std_retires_claim("core::fmt::Display::fmt"));
        assert!(mir_std_retires_claim("std::fmt::Debug::fmt"));
        assert!(mir_std_retires_claim("core::fmt::Debug::fmt"));
        assert!(mir_std_retires_claim("std::fmt::Octal::fmt"));
        assert!(mir_std_retires_claim("core::fmt::LowerHex::fmt"));
        assert!(mir_std_retires_claim("std::fmt::UpperHex::fmt"));
        assert!(mir_std_retires_claim("std::fmt::Binary::fmt"));
        assert!(mir_std_retires_claim("core::fmt::LowerExp::fmt"));
        assert!(mir_std_retires_claim("std::fmt::UpperExp::fmt"));
        assert!(mir_std_retires_claim("std::fmt::Pointer::fmt"));
        assert!(!mir_std_retires_claim("core::panicking::panic_fmt"));
    }

    /// The barrier pair (census family (b)-11)
    /// retires together under a MIR sysroot: the
    /// constructor's real body builds the layout the
    /// rendezvous' real body runs over, so neither
    /// kind retires alone. The measured record is
    /// pinned in the driver's `driver_barrier_retire`
    /// battery.
    #[test]
    fn mir_std_retires_barrier_pair() {
        assert!(mir_std_retires_claim("std::sync::Barrier::new"));
        assert!(mir_std_retires_claim("std::sync::Barrier::wait"));
    }

    /// The range leaf family retires under a MIR
    /// sysroot: the `RangeInclusive::new` constructor
    /// claim and the range `contains` claims. The
    /// operator leaves measured with the family do
    /// NOT retire: `IntBitOp` / `SaturatingArith`
    /// claim only compiler-intrinsic names, which
    /// have no body to demand in any configuration
    /// (see `mir_std_range_kind` in `lookup`).
    #[test]
    fn mir_std_retires_range_family_but_not_the_intrinsic_operator_leaves() {
        assert!(mir_std_retires_claim(
            "core::ops::RangeInclusive::new"
        ));
        assert!(mir_std_retires_claim("core::ops::Range::contains"));
        assert!(mir_std_retires_claim(
            "core::ops::RangeInclusive::contains"
        ));
        assert!(mir_std_retires_claim(
            "core::ops::RangeFrom::contains"
        ));
        assert!(mir_std_retires_claim("core::ops::RangeTo::contains"));
        assert!(mir_std_retires_claim(
            "core::ops::RangeToInclusive::contains"
        ));
        assert!(!mir_std_retires_claim("core::intrinsics::ctpop"));
        assert!(!mir_std_retires_claim("core::intrinsics::ctlz"));
        assert!(!mir_std_retires_claim(
            "core::intrinsics::saturating_add"
        ));
        assert!(!mir_std_retires_claim(
            "core::intrinsics::saturating_sub"
        ));
    }

    /// The leaf tranche: the memory / pointer
    /// leaves, `Default::default`, `hint::must_use`
    /// and the `FnPtr` leaves retire under a MIR
    /// sysroot; the rotation branches stay
    /// claimed. The `FromStr` claim measured with
    /// the tranche retired later (pass 101), once
    /// the type conversion learned to evaluate a
    /// named constant as an array length; the
    /// `dyn Any` leaves measured with them retired
    /// later still (pass 102; see
    /// `mir_std_retires_dyn_any_family`); the swap
    /// pair retired latest of all (pass 105), once
    /// pointer leaves had their own byte-layout
    /// kind and the denomination judgement priced
    /// byte-granularity accesses over element
    /// blocks in bytes (pass 104).
    #[test]
    fn mir_std_retires_leaf_tranche() {
        assert!(mir_std_retires_claim("std::mem::drop"));
        assert!(mir_std_retires_claim("std::ptr::null"));
        assert!(mir_std_retires_claim("std::ptr::null_mut"));
        assert!(mir_std_retires_claim(
            "std::mem::ManuallyDrop::<T>::new"
        ));
        assert!(mir_std_retires_claim(
            "std::default::Default::default"
        ));
        assert!(mir_std_retires_claim("std::hint::must_use"));
        assert!(mir_std_retires_claim("std::ops::FnPtr::addr"));
        assert!(mir_std_retires_claim("std::ops::FnPtr::as_ptr"));
        assert!(mir_std_retires_claim(
            "std::ops::FnPtr::from_ptr"
        ));
        assert!(mir_std_retires_claim("std::mem::swap"));
        assert!(mir_std_retires_claim(
            "std::ptr::swap_nonoverlapping"
        ));
        assert!(!mir_std_retires_claim(
            "core::slice::rotate::ptr_rotate_gcd"
        ));
        assert!(!mir_std_retires_claim(
            "core::slice::rotate::ptr_rotate_swap"
        ));
        assert!(mir_std_retires_claim(
            "std::str::FromStr::from_str"
        ));
        assert!(mir_std_retires_claim(
            "core::str::FromStr::from_str"
        ));
    }

    /// The `Waker` wake pair retires under a MIR
    /// sysroot: `Waker::wake` / `wake_by_ref` and
    /// the `LocalWaker` counterparts, under both
    /// the `std` and `core` spellings (see
    /// `mir_std_waker_kind` in `lookup`).
    #[test]
    fn mir_std_retires_waker_wake_pair() {
        assert!(mir_std_retires_claim("std::task::Waker::wake"));
        assert!(mir_std_retires_claim(
            "std::task::Waker::wake_by_ref"
        ));
        assert!(mir_std_retires_claim("core::task::Waker::wake"));
        assert!(mir_std_retires_claim(
            "core::task::Waker::wake_by_ref"
        ));
        assert!(mir_std_retires_claim(
            "std::task::LocalWaker::wake"
        ));
        assert!(mir_std_retires_claim(
            "std::task::LocalWaker::wake_by_ref"
        ));
        assert!(mir_std_retires_claim(
            "core::task::LocalWaker::wake"
        ));
        assert!(mir_std_retires_claim(
            "core::task::LocalWaker::wake_by_ref"
        ));
    }

    /// The `dyn Any` leaf family retires under a MIR
    /// sysroot: `is`, `downcast_ref` and the by-value
    /// `downcast` of both `dyn Any` spellings, plus
    /// the inherent `Box` downcast guest code calls
    /// (see `mir_std_dyn_any_kind` in `lookup`).
    #[test]
    fn mir_std_retires_dyn_any_family() {
        assert!(mir_std_retires_claim(
            "<(dyn std::any::Any + 'static)>::downcast_ref"
        ));
        assert!(mir_std_retires_claim(
            "<(dyn std::any::Any + std::marker::Send + 'static)>::downcast_ref"
        ));
        assert!(mir_std_retires_claim(
            "<(dyn std::any::Any + 'static)>::downcast"
        ));
        assert!(mir_std_retires_claim(
            "<(dyn std::any::Any + std::marker::Send + 'static)>::downcast"
        ));
        assert!(mir_std_retires_claim(
            "<(dyn std::any::Any + 'static)>::is"
        ));
        assert!(mir_std_retires_claim(
            "<(dyn std::any::Any + std::marker::Send + 'static)>::is"
        ));
        assert!(mir_std_retires_claim(
            "std::boxed::convert::<impl std::boxed::Box<(dyn std::any::Any + 'static), A>>::downcast"
        ));
        assert!(mir_std_retires_claim(
            "std::boxed::convert::<impl std::boxed::Box<(dyn std::any::Any + std::marker::Send + 'static), A>>::downcast"
        ));
    }

    #[test]
    fn mir_std_retires_to_string_with_the_alloc_family() {
        assert!(mir_std_retires_claim(
            "std::string::ToString::to_string"
        ));
        assert!(mir_std_retires_claim(
            "alloc::string::ToString::to_string"
        ));
        assert!(!mir_std_retires_claim(
            "std::ffi::OsStr::to_string_lossy"
        ));
    }

}
