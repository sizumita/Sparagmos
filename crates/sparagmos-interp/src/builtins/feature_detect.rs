//! `std_detect::detect::cache::detect_and_initialize`:
//! the runtime CPU-feature detection entry point behind
//! every `is_<arch>_feature_detected!` macro.
//!
//! The function is `#[cold]` and not `#[inline]`, so no
//! Stable MIR body for it is shipped in the std_detect
//! metadata: the collected body of `cache::test` (which is
//! `#[inline]`) bottoms out in a call to it. The model is
//! the detection itself, performed on the host CPU the
//! interpreter runs on — the same CPU a natively linked
//! guest would query, because the interpreter executes the
//! guest in-process.
//!
//! On x86 / x86_64 the detection is a transcription of
//! `std_detect`'s `os::detect_features` (library/std_detect
//! of the pinned 1.100.0 sources): the same CPUID leaves,
//! the same XCR0 OS-support gates, and the same `Feature`
//! bit positions in the returned `cache::Initializer`
//! (a single-field tuple struct over a `u128`). The result
//! is returned in place of the real function; the guest's
//! own `cache::test` then reads the bit it asked for out of
//! the returned initializer. (The real function also stores
//! the bits into the `CACHE` statics; the model leaves those
//! uninitialised, so a later `cache::test` simply detects
//! again and reads the returned initializer — the observable
//! answer is the same.)
//!
//! The `RUST_STD_DETECT_UNSTABLE` environment override
//! (std_detect's `std_detect_env_override` feature, enabled
//! in std's build) is honoured the way `cache::initialize`
//! honours it: features named in the variable are unset in
//! the initializer before it is returned.
//!
//! On a host that is not x86 / x86_64 the model reports no
//! features. Under-reporting is the safe direction (a
//! feature-gated guest path is skipped, never wrongly
//! executed), and the exec records that reach this call are
//! x86-only.

use crate::error::InterpResult;
use crate::interp::{Frame, Interpreter};
use crate::value::Value;

use super::*;

impl<'a> Interpreter<'a> {
    /// `std_detect::detect::cache::detect_and_initialize()
    /// -> cache::Initializer`: detect the host CPU's
    /// features and return the initializer carrying them.
    pub(crate) fn exec_std_detect_cache_detect_and_initialize(
        &mut self,
        _frames: &mut Vec<Frame>,
    ) -> InterpResult<Value> {
        Ok(Value::Enum {
            variant: 0,
            fields: vec![Value::Uint(host_feature_bits())],
        })
    }
}

/// The `Feature` bit positions of the x86 `features!` table
/// (library/std_detect/src/detect/arch/x86.rs of the pinned
/// sources), in declaration order, with the string each
/// feature is named by in the detection macros and in the
/// `RUST_STD_DETECT_UNSTABLE` override. Only used on
/// x86-family hosts and for the environment override.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const X86_FEATURE_NAMES: &[&str] = &[
    "aes",                // 0
    "pclmulqdq",          // 1
    "rdrand",             // 2
    "rdseed",             // 3
    "tsc",                // 4
    "mmx",                // 5
    "sse",                // 6
    "sse2",               // 7
    "sse3",               // 8
    "ssse3",              // 9
    "sse4.1",             // 10
    "sse4.2",             // 11
    "sse4a",              // 12
    "sha",                // 13
    "avx",                // 14
    "avx2",               // 15
    "sha512",             // 16
    "sm3",                // 17
    "sm4",                // 18
    "avx512f",            // 19
    "avx512cd",           // 20
    "avx512er",           // 21
    "avx512pf",           // 22
    "avx512bw",           // 23
    "avx512dq",           // 24
    "avx512vl",           // 25
    "avx512ifma",         // 26
    "avx512vbmi",         // 27
    "avx512vpopcntdq",    // 28
    "avx512vbmi2",        // 29
    "gfni",               // 30
    "vaes",               // 31
    "vpclmulqdq",         // 32
    "avx512vnni",         // 33
    "avx512bitalg",       // 34
    "avx512bf16",         // 35
    "avx512vp2intersect", // 36
    "avx512fp16",         // 37
    "avxifma",            // 38
    "avxneconvert",       // 39
    "avxvnni",            // 40
    "avxvnniint16",       // 41
    "avxvnniint8",        // 42
    "amx-tile",           // 43
    "amx-int8",           // 44
    "amx-bf16",           // 45
    "amx-fp16",           // 46
    "amx-complex",        // 47
    "amx-avx512",         // 48
    "amx-fp8",            // 49
    "amx-movrs",          // 50
    "apxf",               // 51
    "avx10.1",            // 52
    "avx10.2",            // 53
    "f16c",               // 54
    "fma",                // 55
    "bmi1",               // 56
    "bmi2",               // 57
    "lzcnt",              // 58
    "tbm",                // 59
    "popcnt",             // 60
    "fxsr",               // 61
    "xsave",              // 62
    "xsaveopt",           // 63
    "xsaves",             // 64
    "xsavec",             // 65
    "cmpxchg16b",         // 66
    "clflushopt",         // 67
    "kl",                 // 68
    "widekl",             // 69
    "adx",                // 70
    "rtm",                // 71
    "movbe",              // 72
    "movrs",              // 73
    "ermsb",              // 74
    "xop",                // 75
];

/// The detected feature bitset of the host CPU, in the
/// `cache::Initializer` layout (one bit per `Feature`, at
/// the positions of [`X86_FEATURE_NAMES`] on x86).
fn host_feature_bits() -> u128 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        let mut bits = detect_x86_features();
        // `cache::initialize`'s environment override: unset
        // the features `RUST_STD_DETECT_UNSTABLE` names.
        if let Ok(disable) = std::env::var("RUST_STD_DETECT_UNSTABLE") {
            for name in disable.split(' ') {
                // `abm` is the macro's synonym for `lzcnt`.
                let name = if name == "abm" { "lzcnt" } else { name };
                if let Some(bit) = X86_FEATURE_NAMES.iter().position(|n| *n == name) {
                    bits &= !(1u128 << bit);
                }
            }
        }
        bits
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        0
    }
}

/// The transcription of `std_detect`'s x86
/// `os::detect_features` described in the module docs:
/// CPUID leaves 0 / 1 / 7 / 0x8000_0000 / 0x8000_0001 (and,
/// gated on the reported support, 0x19 / 0x1e / 0x24 /
/// 0xd), plus the XCR0 checks for the OS-saved register
/// state the vector features need.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86_features() -> u128 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    // Feature bit positions (see `X86_FEATURE_NAMES`).
    const AES: u32 = 0;
    const PCLMULQDQ: u32 = 1;
    const RDRAND: u32 = 2;
    const RDSEED: u32 = 3;
    const TSC: u32 = 4;
    const MMX: u32 = 5;
    const SSE: u32 = 6;
    const SSE2: u32 = 7;
    const SSE3: u32 = 8;
    const SSSE3: u32 = 9;
    const SSE4_1: u32 = 10;
    const SSE4_2: u32 = 11;
    const SSE4A: u32 = 12;
    const SHA: u32 = 13;
    const AVX: u32 = 14;
    const AVX2: u32 = 15;
    const SHA512: u32 = 16;
    const SM3: u32 = 17;
    const SM4: u32 = 18;
    const AVX512F: u32 = 19;
    const AVX512CD: u32 = 20;
    const AVX512ER: u32 = 21;
    const AVX512PF: u32 = 22;
    const AVX512BW: u32 = 23;
    const AVX512DQ: u32 = 24;
    const AVX512VL: u32 = 25;
    const AVX512IFMA: u32 = 26;
    const AVX512VBMI: u32 = 27;
    const AVX512VPOPCNTDQ: u32 = 28;
    const AVX512VBMI2: u32 = 29;
    const GFNI: u32 = 30;
    const VAES: u32 = 31;
    const VPCLMULQDQ: u32 = 32;
    const AVX512VNNI: u32 = 33;
    const AVX512BITALG: u32 = 34;
    const AVX512BF16: u32 = 35;
    const AVX512VP2INTERSECT: u32 = 36;
    const AVX512FP16: u32 = 37;
    const AVXIFMA: u32 = 38;
    const AVXNECONVERT: u32 = 39;
    const AVXVNNI: u32 = 40;
    const AVXVNNIINT16: u32 = 41;
    const AVXVNNIINT8: u32 = 42;
    const AMX_TILE: u32 = 43;
    const AMX_INT8: u32 = 44;
    const AMX_BF16: u32 = 45;
    const AMX_FP16: u32 = 46;
    const AMX_COMPLEX: u32 = 47;
    const AMX_AVX512: u32 = 48;
    const AMX_FP8: u32 = 49;
    const AMX_MOVRS: u32 = 50;
    const APXF: u32 = 51;
    const AVX10_1: u32 = 52;
    const AVX10_2: u32 = 53;
    const F16C: u32 = 54;
    const FMA: u32 = 55;
    const BMI1: u32 = 56;
    const BMI2: u32 = 57;
    const LZCNT: u32 = 58;
    const TBM: u32 = 59;
    const POPCNT: u32 = 60;
    const FXSR: u32 = 61;
    const XSAVE: u32 = 62;
    const XSAVEOPT: u32 = 63;
    const XSAVES: u32 = 64;
    const XSAVEC: u32 = 65;
    const CMPXCHG16B: u32 = 66;
    const CLFLUSHOPT: u32 = 67;
    const KL: u32 = 68;
    const WIDEKL: u32 = 69;
    const ADX: u32 = 70;
    const RTM: u32 = 71;
    const MOVBE: u32 = 72;
    const MOVRS: u32 = 73;
    const ERMSB: u32 = 74;
    const XOP: u32 = 75;

    let mut value: u128 = 0;
    let enable = |value: &mut u128, reg: u32, reg_bit: u32, feature: u32| -> bool {
        let present = (reg >> reg_bit) & 1 != 0;
        if present {
            *value |= 1u128 << feature;
        }
        present
    };

    // Leaf 0: highest basic leaf and the vendor id.
    let (max_basic_leaf, vendor_id) = {
        let r = unsafe { __cpuid(0) };
        let vendor: [[u8; 4]; 3] = [
            r.ebx.to_ne_bytes(),
            r.edx.to_ne_bytes(),
            r.ecx.to_ne_bytes(),
        ];
        let vendor: [u8; 12] = unsafe { std::mem::transmute(vendor) };
        (r.eax, vendor)
    };
    if max_basic_leaf < 1 {
        return value;
    }

    // Leaf 1: processor info and feature bits.
    let proc_info = unsafe { __cpuid(0x0000_0001) };
    let (proc_info_ecx, proc_info_edx) = (proc_info.ecx, proc_info.edx);

    // Leaf 7: extended features (sub-leaf 0 and 1).
    let (
        extended_features_ebx,
        extended_features_ecx,
        extended_features_edx,
        extended_features_eax_leaf_1,
        extended_features_edx_leaf_1,
    ) = if max_basic_leaf >= 7 {
        let r = unsafe { __cpuid(0x0000_0007) };
        let r1 = unsafe { __cpuid_count(0x0000_0007, 0x0000_0001) };
        (r.ebx, r.ecx, r.edx, r1.eax, r1.edx)
    } else {
        (0, 0, 0, 0, 0)
    };

    // Extended leaves: highest extended leaf, then the
    // extended processor info of 0x8000_0001.
    let extended_max_basic_leaf = unsafe { __cpuid(0x8000_0000) }.eax;
    let extended_proc_info_ecx = if extended_max_basic_leaf >= 1 {
        unsafe { __cpuid(0x8000_0001) }.ecx
    } else {
        0
    };

    enable(&mut value, proc_info_ecx, 0, SSE3);
    enable(&mut value, proc_info_ecx, 1, PCLMULQDQ);
    enable(&mut value, proc_info_ecx, 9, SSSE3);
    enable(&mut value, proc_info_ecx, 13, CMPXCHG16B);
    enable(&mut value, proc_info_ecx, 19, SSE4_1);
    enable(&mut value, proc_info_ecx, 20, SSE4_2);
    enable(&mut value, proc_info_ecx, 22, MOVBE);
    enable(&mut value, proc_info_ecx, 23, POPCNT);
    enable(&mut value, proc_info_ecx, 25, AES);
    let f16c = enable(&mut value, proc_info_ecx, 29, F16C);
    enable(&mut value, proc_info_ecx, 30, RDRAND);
    enable(&mut value, extended_features_ebx, 18, RDSEED);
    enable(&mut value, extended_features_ebx, 19, ADX);
    enable(&mut value, extended_features_ebx, 11, RTM);
    enable(&mut value, proc_info_edx, 4, TSC);
    enable(&mut value, proc_info_edx, 23, MMX);
    enable(&mut value, proc_info_edx, 24, FXSR);
    enable(&mut value, proc_info_edx, 25, SSE);
    enable(&mut value, proc_info_edx, 26, SSE2);
    enable(&mut value, extended_features_ebx, 29, SHA);

    enable(&mut value, extended_features_ecx, 8, GFNI);
    enable(&mut value, extended_features_ecx, 9, VAES);
    enable(&mut value, extended_features_ecx, 10, VPCLMULQDQ);

    enable(&mut value, extended_features_ebx, 3, BMI1);
    enable(&mut value, extended_features_ebx, 8, BMI2);
    enable(&mut value, extended_features_ebx, 9, ERMSB);
    enable(&mut value, extended_features_ebx, 23, CLFLUSHOPT);
    enable(&mut value, extended_features_eax_leaf_1, 31, MOVRS);

    // CPUID leaf 0x19 (Key Locker) is only available when
    // leaf 7 ECX bit 23 reports it.
    if (extended_features_ecx >> 23) & 1 != 0 {
        let ebx = unsafe { __cpuid(0x19) }.ebx;
        enable(&mut value, ebx, 0, KL);
        enable(&mut value, ebx, 2, WIDEKL);
    }

    enable(&mut value, extended_proc_info_ecx, 5, LZCNT);

    if vendor_id == *b"AuthenticAMD" || vendor_id == *b"HygonGenuine" {
        enable(&mut value, extended_proc_info_ecx, 6, SSE4A);
        enable(&mut value, extended_proc_info_ecx, 21, TBM);
        enable(&mut value, extended_proc_info_ecx, 11, XOP);
    }

    // XSAVE / AVX and everything gated on the OS saving the
    // extended register state.
    let cpu_xsave = (proc_info_ecx >> 26) & 1 != 0;
    if cpu_xsave {
        let cpu_osxsave = (proc_info_ecx >> 27) & 1 != 0;
        if cpu_osxsave {
            let xcr0 = unsafe { _xgetbv(0) };
            let os_avx_support = xcr0 & 6 == 6;
            let os_avx512_support = xcr0 & 0xe0 == 0xe0;
            let os_amx_support = xcr0 & 0x60000 == 0x60000;
            let os_apx_support = xcr0 & 0x80000 == 0x80000;

            if os_amx_support {
                enable(&mut value, extended_features_edx, 24, AMX_TILE);
                enable(&mut value, extended_features_edx, 25, AMX_INT8);
                enable(&mut value, extended_features_edx, 22, AMX_BF16);
                enable(&mut value, extended_features_eax_leaf_1, 21, AMX_FP16);
                enable(&mut value, extended_features_edx_leaf_1, 8, AMX_COMPLEX);
                if max_basic_leaf >= 0x1e {
                    let eax = unsafe { __cpuid_count(0x1e, 1) }.eax;
                    enable(&mut value, eax, 4, AMX_FP8);
                    enable(&mut value, eax, 7, AMX_AVX512);
                    enable(&mut value, eax, 8, AMX_MOVRS);
                }
            }

            if os_apx_support {
                enable(&mut value, extended_features_edx_leaf_1, 21, APXF);
            }

            if os_avx_support {
                enable(&mut value, proc_info_ecx, 26, XSAVE);
                if max_basic_leaf >= 0xd {
                    let eax = unsafe { __cpuid_count(0xd, 1) }.eax;
                    enable(&mut value, eax, 0, XSAVEOPT);
                    enable(&mut value, eax, 1, XSAVEC);
                    enable(&mut value, eax, 3, XSAVES);
                }
                let fma = enable(&mut value, proc_info_ecx, 12, FMA);
                enable(&mut value, proc_info_ecx, 28, AVX);
                enable(&mut value, extended_features_ebx, 5, AVX2);

                let avxvnni = enable(&mut value, extended_features_eax_leaf_1, 4, AVXVNNI);
                let avxvnniint8 = enable(&mut value, extended_features_eax_leaf_1, 23, AVXIFMA);
                let avxvnniint16 = enable(&mut value, extended_features_edx_leaf_1, 4, AVXVNNIINT8);
                enable(&mut value, extended_features_edx_leaf_1, 5, AVXNECONVERT);
                enable(&mut value, extended_features_edx_leaf_1, 10, AVXVNNIINT16);

                enable(&mut value, extended_features_eax_leaf_1, 0, SHA512);
                enable(&mut value, extended_features_eax_leaf_1, 1, SM3);
                enable(&mut value, extended_features_eax_leaf_1, 2, SM4);

                if os_avx512_support && f16c && fma {
                    enable(&mut value, extended_features_ebx, 16, AVX512F);
                    enable(&mut value, extended_features_ebx, 17, AVX512DQ);
                    enable(&mut value, extended_features_ebx, 21, AVX512IFMA);
                    enable(&mut value, extended_features_ebx, 26, AVX512PF);
                    enable(&mut value, extended_features_ebx, 27, AVX512ER);
                    enable(&mut value, extended_features_ebx, 28, AVX512CD);
                    enable(&mut value, extended_features_ebx, 30, AVX512BW);
                    enable(&mut value, extended_features_ebx, 31, AVX512VL);
                    enable(&mut value, extended_features_ecx, 1, AVX512VBMI);
                    enable(&mut value, extended_features_ecx, 6, AVX512VBMI2);
                    enable(&mut value, extended_features_ecx, 11, AVX512VNNI);
                    enable(&mut value, extended_features_ecx, 12, AVX512BITALG);
                    enable(&mut value, extended_features_ecx, 14, AVX512VPOPCNTDQ);
                    enable(&mut value, extended_features_edx, 8, AVX512VP2INTERSECT);
                    enable(&mut value, extended_features_edx, 23, AVX512FP16);
                    enable(&mut value, extended_features_eax_leaf_1, 5, AVX512BF16);

                    let avx10_1 = enable(&mut value, extended_features_edx_leaf_1, 19, AVX10_1);
                    if avx10_1 {
                        let ebx = unsafe { __cpuid(0x24) }.ebx;
                        let avx10_version = ebx & 0xff;
                        if avx10_version >= 2 && avxvnni && avxvnniint8 && avxvnniint16 {
                            value |= 1u128 << AVX10_2;
                        }
                    }
                }
            }
        }
    }

    // The SKL052 erratum (see the std_detect source): some
    // Skylake chips report BMI1/BMI2 without AVX; Intel
    // chips without AVX lose both bits.
    if vendor_id == *b"GenuineIntel" && (value >> AVX) & 1 == 0 {
        value &= !(1u128 << BMI1);
        value &= !(1u128 << BMI2);
    }

    value
}

/// Registration fragment of the builtin name registry: the
/// runtime CPU-feature detection entry point.
///
/// [`lookup`]: super::lookup
pub(crate) fn feature_detect_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std_detect::detect::cache::detect_and_initialize" => {
            Builtin::StdDetectCacheDetectAndInitialize
        }
        _ => return None,
    })
}
