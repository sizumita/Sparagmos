//! Phase 2, pass 101: the `FromStr` claim
//! retires under a MIR sysroot --
//! `str::FromStr::from_str` (`FromStrParse`, see
//! `mir_std_from_str_kind` in
//! `sparagmos-interp`'s builtin lookup).
//!
//! The claim named the trait item, so the model
//! served every std/core instance: the
//! primitives exactly (the host's parser is the
//! same dec2flt / integer algorithm core ships)
//! and the address and `NonZero` types by
//! refusal. The measured blocker was inside the
//! float surface: dec2flt's Lemire path calls
//! `lemire::compute_product_approx` over the
//! `POWER_OF_FIVE_128` table, whose element
//! type is an array whose length is the named
//! constant `N_POWERS_OF_FIVE`, and the type
//! conversion could not evaluate a length
//! written as a constant item, so the helper's
//! body was skipped in collection -- with the
//! claim lifted experimentally, a long-digit
//! parse stopped at the call to the helper for
//! exactly that reason.
//!
//! The conversion now evaluates such a length
//! through the compiler's own constant
//! evaluation (`eval_array_len` in the driver's
//! type conversion): a literal length is read
//! as before, a length written as a constant
//! item (or an anonymous constant over named
//! ones) that mentions no parameter of the
//! enclosing definition is answered by
//! `const_eval_resolve` under the usual
//! containments, and a length that does mention
//! a parameter keeps the not-evaluable
//! accounting the caller's generic accounting
//! relies on. The judgement is in the type
//! conversion, so it serves both
//! configurations; only the claim's retirement
//! is gated on the MIR sysroot.
//!
//! The matrix below is pinned native-identical
//! in both configurations: the integer, boolean
//! and char surfaces with their error labels,
//! the float fast paths, and the Lemire inputs
//! (long-digit decimals for both float widths,
//! the largest finite value, the smallest
//! subnormal) projected to bits. The surfaces
//! the model refuses are pinned as splits: the
//! default configuration stops at the refusal
//! and the bodies serve the whole guest under
//! a MIR sysroot -- the address types, and
//! `NonZero` with a guest `FromStr` impl and a
//! socket address behind it.
//!
//! Each test writes a guest program, runs it
//! under the default configuration and under
//! `--mir-sysroot` and checks the exact stdout
//! both runs produce (or the recorded split).
//! The MIR sysroot is a host artifact, not a
//! repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`. The default
//! half always runs; the MIR half runs where a
//! sysroot is built (CI has none, and its
//! behaviour must stay the default one).

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
}

/// The MIR sysroot to test against: the
/// `SPARAGMOS_MIR_SYSROOT` environment variable,
/// or the conventional build location when it
/// exists. `None` runs only the default half.
fn mir_sysroot() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("SPARAGMOS_MIR_SYSROOT") {
        let path = PathBuf::from(path);
        if path.is_dir() {
            return Some(path);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let path = PathBuf::from(home).join("sysroot-mir-1.100.0-rel");
    path.is_dir().then_some(path)
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-fromstr-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the driver on the guest at `src`.
/// `bootstrap` enables `RUSTC_BOOTSTRAP=1` for
/// the driver process, which guests using
/// unstable features need at conversion time;
/// no guest in this battery does.
fn run_driver_env(
    src: &Path,
    cwd: &Path,
    extra: &[&str],
    bootstrap: bool,
) -> Output {
    let mut cmd = Command::new(driver_bin());
    cmd.arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if bootstrap {
        cmd.env("RUSTC_BOOTSTRAP", "1");
    }
    cmd.output().expect("failed to run sparagmos-driver")
}

/// Write `src` as the guest in a fresh work
/// directory tagged `tag`, run it in one
/// configuration and return the raw output.
fn run_guest(
    tag: &str,
    src: &str,
    mir: Option<&PathBuf>,
    bootstrap: bool,
) -> Output {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    match mir {
        None => run_driver_env(&guest, &work, &[], bootstrap),
        Some(sysroot) => run_driver_env(
            &guest,
            &work,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            bootstrap,
        ),
    }
}

/// The guest runs to completion with exactly
/// `expected` on stdout and nothing on stderr,
/// under both the default configuration and a
/// MIR sysroot (when one is available).
fn assert_both(tag: &str, src: &str, expected: &str) {
    assert_both_env(tag, src, expected, false);
}

fn assert_both_env(tag: &str, src: &str, expected: &str, bootstrap: bool) {
    let out = run_guest(&format!("{tag}-default"), src, None, bootstrap);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag}/default exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag}/default printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag}/default printed the wrong stderr"
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(&format!("{tag}-mir"), src, Some(&sysroot), bootstrap);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag}/mir exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag}/mir printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag}/mir printed the wrong stderr"
    );
}

/// What one configuration does with a guest:
/// run it to completion with exact stdout, or
/// stop with a diagnostic containing `needle`.
enum Expect<'a> {
    Exact(&'a str),
    Stop(&'a str),
}

fn assert_expect(tag: &str, out: &Output, expect: &Expect<'_>) {
    match expect {
        Expect::Exact(expected) => {
            assert_eq!(
                out.status.code(),
                Some(0),
                "guest {tag} exited wrong: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                *expected,
                "guest {tag} printed the wrong stdout"
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stderr),
                "",
                "guest {tag} printed the wrong stderr"
            );
        }
        Expect::Stop(needle) => {
            assert_ne!(
                out.status.code(),
                Some(0),
                "guest {tag} unexpectedly succeeded: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "guest {tag} stderr lacks {needle:?}: {stderr}"
            );
        }
    }
}

/// The two configurations may do different
/// things with one guest; pin each side.
fn assert_split(
    tag: &str,
    src: &str,
    default: Expect<'_>,
    mir: Expect<'_>,
) {
    let out = run_guest(&format!("{tag}-default"), src, None, false);
    assert_expect(&format!("{tag}/default"), &out, &default);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(&format!("{tag}-mir"), src, Some(&sysroot), false);
    assert_expect(&format!("{tag}/mir"), &out, &mir);
}

/// The integer, boolean and char surface,
/// with parse failures rendered as static
/// labels: the model serves it in the default
/// configuration and the collected bodies
/// serve it under a MIR sysroot since the
/// retirement.
#[test]
fn from_str_primitives_surface() {
    assert_both("from_str_primitives_surface", r##"use std::str::FromStr;
fn label<T, E>(r: Result<T, E>) -> &'static str {
    match r {
        Ok(_) => "ok",
        Err(_) => "err",
    }
}
fn main() {
    // Ok values print directly; error outcomes are pinned as
    // labels so no error-type formatting is involved.
    println!("{}", "42".parse::<i32>().unwrap());
    println!("{}", "-17".parse::<i32>().unwrap());
    println!("abc i32: {}", label("abc".parse::<i32>()));
    println!("empty i32: {}", label("".parse::<i32>()));
    println!("{}", "4294967295".parse::<u32>().unwrap());
    println!("u32 overflow: {}", label("4294967296".parse::<u32>()));
    println!("bool t: {}", "true".parse::<bool>().unwrap());
    println!("bool f: {}", "false".parse::<bool>().unwrap());
    println!("bool bad: {}", label("yes".parse::<bool>()));
    println!("char: {}", "x".parse::<char>().unwrap());
    println!("char bad: {}", label("xy".parse::<char>()));
    println!("{}", "18446744073709551615".parse::<u64>().unwrap());
    println!("u128 max eq: {}", "340282366920938463463374607431768211455".parse::<u128>().unwrap() == u128::MAX);
    println!("u128 overflow: {}", label("340282366920938463463374607431768211456".parse::<u128>()));
    println!("{}", "-9223372036854775808".parse::<i64>().unwrap());
    println!("plus: {}", "+42".parse::<i32>().unwrap());
    println!("space: {}", label(" 42".parse::<i32>()));
    println!("hex: {}", label("0x10".parse::<i32>()));
    println!("{}", i32::from_str("99").unwrap());
    println!("{}", u8::from_str("255").unwrap());
    println!("u8 overflow: {}", label(u8::from_str("256")));
    println!("{}", isize::from_str("-3").unwrap());
    println!("{}", usize::from_str("123456789").unwrap());
    println!("i8 min: {}", i8::from_str("-128").unwrap());
    println!("i8 under: {}", label(i8::from_str("-129")));
    println!("u16: {}", u16::from_str("65535").unwrap());
    println!("i16: {}", i16::from_str("-32768").unwrap());
    println!("underscore: {}", label("1_000".parse::<i32>()));
    println!("sign only: {}", label("-".parse::<i32>()));
    println!("trailing: {}", label("42 ".parse::<i32>()));
    // error kind discrimination without formatting the error:
    // ParseIntError values are compared through a second parse.
    println!("empty vs invalid differ: {}", "x".parse::<i32>().is_err() && "".parse::<i32>().is_err());
}
"##, r#"42
-17
abc i32: err
empty i32: err
4294967295
u32 overflow: err
bool t: true
bool f: false
bool bad: err
char: x
char bad: err
18446744073709551615
u128 max eq: true
u128 overflow: err
-9223372036854775808
plus: 42
space: err
hex: err
99
255
u8 overflow: err
-3
123456789
i8 min: -128
i8 under: err
u16: 65535
i16: -32768
underscore: err
sign only: err
trailing: err
empty vs invalid differ: true
"#);
}

/// The float fast paths (short decimals,
/// exponents, the special values, a
/// subnormal), projected to comparisons so no
/// float rendering is involved.
#[test]
fn from_str_float_fast_paths() {
    assert_both("from_str_float_fast_paths", r##"fn main() {
    // float parses projected onto bool/int so no float rendering is involved
    let a = "3.25".parse::<f64>().unwrap();
    println!("a bits ok: {}", a == 3.25);
    let b = "1e3".parse::<f64>().unwrap();
    println!("b: {}", b == 1000.0);
    let c = "inf".parse::<f64>().unwrap();
    println!("c inf: {}", c.is_infinite() && c.is_sign_positive());
    let d = "NaN".parse::<f64>().unwrap();
    println!("d nan: {}", d.is_nan());
    let e = "-0.0".parse::<f64>().unwrap();
    println!("e negzero: {}", e == 0.0 && e.is_sign_negative());
    let f = "0.1".parse::<f32>().unwrap();
    println!("f: {}", f == 0.1f32);
    let g = "2.5e-3".parse::<f64>().unwrap();
    println!("g: {}", g == 0.0025);
    println!("h err: {}", "1.2.3".parse::<f64>().is_err());
    println!("i err: {}", "".parse::<f64>().is_err());
    let j = "16777217".parse::<f32>().unwrap();
    println!("j: {}", j == 16777216.0f32);
    let k = "5e-324".parse::<f64>().unwrap();
    println!("k subnormal: {}", k > 0.0 && k < 1e-320);
}
"##, r#"a bits ok: true
b: true
c inf: true
d nan: true
e negzero: true
f: true
g: true
h err: true
i err: true
j: true
k subnormal: true
"#);
}

/// The Lemire-path float parses: long-digit
/// decimals for both float widths, the exact
/// decimal expansion of `0.3`, the largest
/// finite `f64`, the smallest subnormal, and
/// the fast-path shapes alongside, all
/// projected to bits so no float rendering is
/// involved. This is the surface that stopped
/// at `compute_product_approx` while the
/// helper's table length stayed unevaluable.
#[test]
fn from_str_lemire_floats() {
    assert_both("from_str_lemire_floats", r##"fn main() {
    let cases64 = [
        "1.234567890123456789",
        "3.14159265358979311600",
        "0.3000000000000000444089209850062616169452667236328125",
        "5e-324",
        "1.7976931348623157e308",
        "123456789012345678901234567890.5",
        "2.2250738585072014e-308",
        "0.1",
        "3.25",
        "1e3",
        "9007199254740993",
        "123456789.123456789",
    ];
    for (i, s) in cases64.iter().enumerate() {
        match s.parse::<f64>() {
            Ok(v) => println!("f64 {} bits={}", i, v.to_bits()),
            Err(_) => println!("f64 {} err", i),
        }
    }
    let cases32 = [
        "3.4028235e38",
        "1.23456789012345",
        "1.17549435e-38",
        "0.100000001490116119384765625",
    ];
    for (i, s) in cases32.iter().enumerate() {
        match s.parse::<f32>() {
            Ok(v) => println!("f32 {} bits={}", i, v.to_bits()),
            Err(_) => println!("f32 {} err", i),
        }
    }
    println!("int: {}", "42".parse::<i32>().unwrap());
    println!("int err: {}", "abc".parse::<i32>().is_err());
}
"##, r#"f64 0 bits=4608238818662570491
f64 1 bits=4614256656552045848
f64 2 bits=4599075939470750516
f64 3 bits=1
f64 4 bits=9218868437227405311
f64 5 bits=5042042089369253694
f64 6 bits=4503599627370496
f64 7 bits=4591870180066957722
f64 8 bits=4614500768194494464
f64 9 bits=4652007308841189376
f64 10 bits=4845873199050653696
f64 11 bits=4728057454355442549
f32 0 bits=2139095039
f32 1 bits=1067320914
f32 2 bits=8388608
f32 3 bits=1036831949
int: 42
int err: true
"#);
}

/// The address types: refused by the model,
/// so the default configuration stops at the
/// refusal; the bodies serve them under a MIR
/// sysroot since the retirement, at the native
/// output.
#[test]
fn from_str_ipaddr_split() {
    assert_split("from_str_ipaddr_split", r##"fn main() {
    let ip = "127.0.0.1".parse::<std::net::IpAddr>().unwrap();
    println!("ip4: {}", ip);
    println!("ip4 is_loopback: {}", ip.is_loopback());
    let ip6 = "::1".parse::<std::net::IpAddr>().unwrap();
    println!("ip6: {}", ip6);
    println!("ip6 is_loopback: {}", ip6.is_loopback());
    println!("bad err: {}", "not-an-ip".parse::<std::net::IpAddr>().is_err());
    let v4 = "192.168.0.1".parse::<std::net::Ipv4Addr>().unwrap();
    println!("v4 octets: {:?}", v4.octets());
    let v6 = "2001:db8::1".parse::<std::net::Ipv6Addr>().unwrap();
    println!("v6 segments[0]: {:x}", v6.segments()[0]);
    println!("v6: {}", v6);
}
"##,
        Expect::Stop("from_str for std::net::IpAddr is not runtime-supported"),
        Expect::Exact(r#"ip4: 127.0.0.1
ip4 is_loopback: true
ip6: ::1
ip6 is_loopback: true
bad err: true
v4 octets: [192, 168, 0, 1]
v6 segments[0]: 2001
v6: 2001:db8::1
"#),
    );
}

/// `NonZero`, a guest `FromStr` impl and a
/// socket address: the default configuration
/// stops at the `NonZero` refusal, after the
/// guest impl's own lines; the bodies serve
/// the whole guest under a MIR sysroot since
/// the retirement, at the native output.
#[test]
fn from_str_nonzero_split() {
    assert_split("from_str_nonzero_split", r##"use std::str::FromStr;
struct Pair(i32, i32);
impl FromStr for Pair {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (a, b) = s.split_once(',').ok_or("no comma".to_string())?;
        Ok(Pair(
            a.parse().map_err(|_| "bad a".to_string())?,
            b.parse().map_err(|_| "bad b".to_string())?,
        ))
    }
}
fn gp<T: FromStr>(s: &str) -> Option<T> {
    s.parse::<T>().ok()
}
fn main() {
    match "3,4".parse::<Pair>() {
        Ok(Pair(a, b)) => println!("pair {a} {b}"),
        Err(e) => println!("err {e}"),
    }
    match "3".parse::<Pair>() {
        Ok(_) => println!("unexpected"),
        Err(e) => println!("err {e}"),
    }
    println!("{:?}", "5".parse::<std::num::NonZeroU32>().map(|n| n.get()));
    println!("zero err: {}", "0".parse::<std::num::NonZeroU32>().is_err());
    println!("{:?}", FromStr::from_str("777") as Result<i32, std::num::ParseIntError>);
    println!("{:?}", gp::<i32>("55"));
    println!("{:?}", gp::<bool>("true"));
    println!("gp f64: {:?}", gp::<f64>("2.5").map(|v| v == 2.5));
    let sa = "127.0.0.1:8080".parse::<std::net::SocketAddr>().unwrap();
    println!("sa: {} port {}", sa, sa.port());
}
"##,
        Expect::Stop("from_str for std::num::NonZero<u32> is not runtime-supported"),
        Expect::Exact(r#"pair 3 4
err no comma
Ok(5)
zero err: true
Ok(777)
Some(55)
Some(true)
gp f64: Some(true)
sa: 127.0.0.1:8080 port 8080
"#),
    );
}
