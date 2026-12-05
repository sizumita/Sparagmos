//! `alloc::string::ToString::to_string` under the MIR sysroot.
//!
//! The census for this family: one `Builtin` kind
//! (`ToStringToString`, registered in `string_lookup` for
//! `std::string::ToString::to_string` and
//! `alloc::string::ToString::to_string`). The claim's model
//! served every instance itself -- the receiver for `str`,
//! host formatting for the primitives, `format_arguments`
//! for an `fmt::Arguments` receiver, and the fmt engine's
//! Display path for everything else. Under a MIR sysroot the
//! kind retires with the alloc family (`mir_std_alloc_kind`):
//! the trait's default body and the `str` specialisation run
//! `fmt::write` over a real `String` sink from std's own MIR,
//! so a guest `Display` body executes against the collected
//! `Formatter` machinery. Before the retirement the MIR
//! configuration stopped on any guest `Display` body that
//! writes through the `Formatter` (its `Write::write_str`
//! body was never demanded); the default configuration
//! already served those through the model and is unchanged.
//!
//! One mechanism fix rides with the retirement, in the
//! `Result::expect` / `unwrap_failed` model the real
//! `to_string` body bottoms out in when a `Display` impl
//! returns `Err`: the panic the body raises formats the error
//! through `unwrap_failed`, whose builtin arm rendered the
//! error with an empty type tag, so the fmt engine could
//! neither serve an ADT error's `Debug` body nor find its
//! recorded shape and the panic stopped instead of firing.
//! The arm now takes the tag from the error's own `&dyn
//! Debug` vtable identity (the call's generic arguments when
//! the conversion recorded them), the same evidence the
//! `AssertFailed` operands use. The fix is pinned in the MIR
//! configuration by the erroring-`Display` guest below (its
//! payload names `core::fmt::Error`) and in the default
//! configuration by the guest-error `expect` guest (on the
//! base commit that guest stops with "no derived-Debug
//! shape was recorded for its type").
//!
//! Deliberately not in this battery, with the mechanism that
//! blocks each recorded: a `Display` impl that returns `Err`
//! in the DEFAULT configuration (the claim's model raises a
//! hard error there instead of the `expect` panic; the MIR
//! configuration is pinned here and matches native);
//! `Ipv4Addr` (its `Display` body reads through a pointer
//! displaced from the value's start, which stops in the MIR
//! configuration exactly where the same body's `println!`
//! already stops on the base commit); a counted handle to
//! an unsized pointee (`Rc<str>` / `Arc<str>`) whose
//! pointee no earlier deref coercion in the program has
//! realised (the in-body `Deref` chain's pointer arithmetic
//! trips the `offset_from_unsigned` precondition; the
//! coerced forms are pinned here); the guest-error `expect`
//! guest in the MIR configuration (the program's only
//! `Debug`-formatting demand is the panic payload itself,
//! and the `Formatter`'s `Write` body is collected only
//! through a program's own formatting demand, so the
//! payload's `Debug` body stops on the un-demanded
//! `Formatter` dispatch there); and the neighbouring
//! `Result::unwrap` model, whose payload renders the error
//! through the value model's own structural Display in both
//! configurations on the base commit. The
//! `ToStringLossy` entry (`OsStr` / `Path` / `CStr`) is a
//! different claim and stays claimed in every configuration.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-tostring-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture(dir: &std::path::Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    path
}

fn mir_sysroot() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("SPARAGMOS_MIR_SYSROOT") {
        let path = PathBuf::from(root);
        if path.is_dir() {
            return Some(path);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let path = PathBuf::from(home).join("sysroot-mir-1.100.0-rel");
    path.is_dir().then_some(path)
}

/// The toolchain source directory the MIR sysroot's bodies
/// record their locations against (the sysroot is built
/// from the 1.100.0 toolchain's `rustlib` sources).
fn rustlib_library_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home)
        .join(".rustup/toolchains/1.100.0-x86_64-unknown-linux-gnu/lib/rustlib/src/rust/library")
}

fn run_driver(src: &std::path::Path, extra: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run sparagmos-driver");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin_bytes)
        .unwrap();
    drop(child.stdin.take());
    child.wait_with_output().expect("failed to run sparagmos-driver")
}

fn assert_run(tag: &str, out: &Output, code: i32, stdout: &str, stderr: &str) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "guest {tag} exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        stdout,
        "guest {tag} printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        stderr,
        "guest {tag} printed the wrong stderr"
    );
}

fn assert_default_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = stderr.replace("{path}", &guest.display().to_string());
    let out = run_driver(&guest, &[], &[]);
    assert_run(tag, &out, code, stdout, &stderr);
}

/// Run `src` under the MIR sysroot and require the exact
/// exit code and stream contents. Skips (returns) when the
/// host has no MIR sysroot.
fn assert_mir_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = stderr.replace("{path}", &guest.display().to_string());
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(tag, &out, code, stdout, &stderr);
}

fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(&format!("{tag}-default"), src, 0, stdout, "");
    assert_mir_run(&format!("{tag}-mir"), src, 0, stdout, "");
}

/// Both configurations with an explicit exit code and a
/// stderr template (`{path}` names the guest file).
fn assert_both_full(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    assert_default_run(&format!("{tag}-default"), src, code, stdout, stderr);
    assert_mir_run(&format!("{tag}-mir"), src, code, stdout, stderr);
}

const STR_GUEST: &str = r#"
fn main() {
    let s: &str = "hello";
    println!("[{}]", s.to_string());
    let owned = String::from("world");
    println!("[{}]", owned.to_string());
    let empty = "".to_string();
    println!("[empty:{}]", empty.len());
}
"#;

#[test]
fn to_string_of_str_and_string() {
    assert_both(
        "tostring-str",
        STR_GUEST,
        concat!("[hello]\n", "[world]\n", "[empty:0]\n",),
    );
}

const CHAR_BOOL_GUEST: &str = r#"
fn main() {
    println!("{}", 'a'.to_string());
    println!("{}", 'λ'.to_string());
    println!("{}", true.to_string());
    println!("{}", false.to_string());
}
"#;

#[test]
fn to_string_of_char_and_bool() {
    assert_both(
        "tostring-char-bool",
        CHAR_BOOL_GUEST,
        concat!("a\n", "λ\n", "true\n", "false\n",),
    );
}

const INT_GUEST: &str = r#"
fn main() {
    println!("{}", 0i32.to_string());
    println!("{}", (-42i64).to_string());
    println!("{}", i32::MIN.to_string());
    println!("{}", u64::MAX.to_string());
    println!("{}", 127i8.to_string());
    println!("{}", 255u8.to_string());
    println!("{}", (-1i128).to_string());
    println!("{}", 123456789usize.to_string());
    println!("{}", (-32768i16).to_string());
    println!("{}", 4000000000u32.to_string());
}
"#;

#[test]
fn to_string_of_integers() {
    assert_both(
        "tostring-ints",
        INT_GUEST,
        concat!(
            "0\n",
            "-42\n",
            "-2147483648\n",
            "18446744073709551615\n",
            "127\n",
            "255\n",
            "-1\n",
            "123456789\n",
            "-32768\n",
            "4000000000\n",
        ),
    );
}

const FLOAT_GUEST: &str = r#"
fn main() {
    println!("{}", 3.14f64.to_string());
    println!("{}", (-0.0f64).to_string());
    println!("{}", f64::INFINITY.to_string());
    println!("{}", f64::NEG_INFINITY.to_string());
    println!("{}", f64::NAN.to_string());
    println!("{}", 1e20f64.to_string());
    println!("{}", 0.00001f64.to_string());
    println!("{}", 2.5f32.to_string());
    println!("{}", 100.0f64.to_string());
}
"#;

#[test]
fn to_string_of_floats() {
    assert_both(
        "tostring-floats",
        FLOAT_GUEST,
        concat!(
            "3.14\n",
            "-0\n",
            "inf\n",
            "-inf\n",
            "NaN\n",
            "100000000000000000000\n",
            "0.00001\n",
            "2.5\n",
            "100\n",
        ),
    );
}

/// A guest `Display` body that writes through the
/// `Formatter` (padding, precision, a composed field): the
/// shape the MIR configuration stopped on before the
/// retirement, because the claim drove the body without
/// ever demanding the `Formatter`'s `Write` body.
const CUSTOM_DISPLAY_GUEST: &str = r#"
struct Padded(i32);
impl std::fmt::Display for Padded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{:>6}]", self.0)
    }
}
struct Precise(f64);
impl std::fmt::Display for Precise {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.2}", self.0)
    }
}
struct Pair(u32, String);
impl std::fmt::Display for Pair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "({}, {})", self.0, self.1)
    }
}
fn main() {
    println!("{}", Padded(42).to_string());
    println!("{}", Precise(3.14159).to_string());
    println!("{}", Pair(7, "x".to_string()).to_string());
}
"#;

#[test]
fn to_string_of_custom_display() {
    assert_both(
        "tostring-custom-display",
        CUSTOM_DISPLAY_GUEST,
        concat!("[    42]\n", "3.14\n", "(7, x)\n",),
    );
}

const COW_GUEST: &str = r#"
use std::borrow::Cow;
fn main() {
    let b: Cow<'_, str> = Cow::Borrowed("borrowed");
    println!("[{}]", b.to_string());
    let o: Cow<'_, str> = Cow::Owned("owned".to_string());
    println!("[{}]", o.to_string());
}
"#;

#[test]
fn to_string_of_cow() {
    assert_both(
        "tostring-cow",
        COW_GUEST,
        concat!("[borrowed]\n", "[owned]\n",),
    );
}

const ARGUMENTS_GUEST: &str = r#"
fn main() {
    let args = format_args!("n={} s={}", 7, "x");
    println!("[{}]", args.to_string());
    let pre = std::fmt::format(format_args!("pre-{}", "formatted"));
    println!("[{}]", pre.to_string());
}
"#;

#[test]
fn to_string_of_fmt_arguments() {
    assert_both(
        "tostring-arguments",
        ARGUMENTS_GUEST,
        concat!("[n=7 s=x]\n", "[pre-formatted]\n",),
    );
}

const COMPOSITION_GUEST: &str = r#"
fn main() {
    let inner = 42.to_string();
    println!("val={} and txt={}", inner, "mid");
    let outer = format!("[{}]!", 42.to_string());
    println!("{}", outer);
    println!("{}", format!("{{lit}} {}", 3.5.to_string()));
}
"#;

#[test]
fn to_string_inside_format_composition() {
    assert_both(
        "tostring-composition",
        COMPOSITION_GUEST,
        concat!("val=42 and txt=mid\n", "[42]!\n", "{lit} 3.5\n",),
    );
}

/// A `Display` body that panics: the panic is caught in
/// the guest, so the run exits 0 with the payload on
/// stdout and the panic report (which the panic hook
/// prints whether or not the panic is caught) on stderr.
const PANIC_DISPLAY_GUEST: &str = r#"
struct Boom;
impl std::fmt::Display for Boom {
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("kaboom from Display")
    }
}
fn main() {
    let r = std::panic::catch_unwind(|| Boom.to_string());
    match r {
        Ok(_) => println!("no panic"),
        Err(e) => {
            if let Some(s) = e.downcast_ref::<&str>() {
                println!("panicked: {}", s);
            } else {
                println!("panicked: non-str");
            }
        }
    }
    println!("survived");
}
"#;

#[test]
fn to_string_of_panicking_display() {
    assert_both_full(
        "tostring-panic-display",
        PANIC_DISPLAY_GUEST,
        0,
        concat!("panicked: kaboom from Display\n", "survived\n",),
        concat!(
            "\nthread 'main' (1) panicked at {path}:5:9:\n",
            "kaboom from Display\n",
            "note: run with `RUST_BACKTRACE=1` environment variable ",
            "to display a backtrace\n",
        ),
    );
}

/// A `Display` impl that returns `Err(fmt::Error)`: the real
/// body raises `expect`'s panic with the `String` payload
/// "a Display implementation returned an error unexpectedly:
/// Error", whose rendering runs through the `unwrap_failed`
/// tag fix. The MIR configuration is pinned; the default
/// configuration's model raises a hard error instead (see
/// the module docs). The panic report's location is inside
/// `alloc::string`'s own source, so its path is the
/// toolchain source tree the sysroot was built from.
const ERR_DISPLAY_GUEST: &str = r#"
struct Bad;
impl std::fmt::Display for Bad {
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Err(std::fmt::Error)
    }
}
fn main() {
    let r = std::panic::catch_unwind(|| Bad.to_string());
    match r {
        Ok(s) => println!("ok: [{}]", s),
        Err(e) => {
            if let Some(s) = e.downcast_ref::<String>() {
                println!("caught string: {}", s);
            } else if let Some(s) = e.downcast_ref::<&str>() {
                println!("caught str: {}", s);
            } else {
                println!("caught other");
            }
        }
    }
    println!("after");
}
"#;

#[test]
fn to_string_of_erroring_display_mir() {
    let string_rs = rustlib_library_dir().join("alloc/src/string.rs");
    let stderr = format!(
        concat!(
            "\nthread 'main' (1) panicked at {}:2992:14:\n",
            "a Display implementation returned an error unexpectedly: Error\n",
            "note: run with `RUST_BACKTRACE=1` environment variable ",
            "to display a backtrace\n",
        ),
        string_rs.display()
    );
    assert_mir_run(
        "tostring-err-display-mir",
        ERR_DISPLAY_GUEST,
        0,
        concat!(
            "caught string: a Display implementation returned an error unexpectedly: Error\n",
            "after\n",
        ),
        &stderr,
    );
}

/// `Result::expect` on a guest error type: the
/// `unwrap_failed` arm's payload rendering, pinned in the
/// default configuration (the MIR configuration's blocker
/// is recorded in the module docs). On the base commit this
/// stops with "no derived-Debug shape was recorded for its
/// type"; the tag fix lets the panic fire with the native
/// report.
const EXPECT_GUEST_ERR_GUEST: &str = r#"#[derive(Debug)]
struct GuestErr;
fn main() {
    let r: Result<i32, GuestErr> = Err(GuestErr);
    let v = r.expect("guest expect");
    println!("{}", v);
}
"#;

#[test]
fn expect_of_guest_error_type_default() {
    assert_default_run(
        "tostring-expect-guest-err-default",
        EXPECT_GUEST_ERR_GUEST,
        101,
        "",
        concat!(
            "\nthread 'main' (1) panicked at {path}:5:15:\n",
            "guest expect: GuestErr\n",
            "note: run with `RUST_BACKTRACE=1` environment variable ",
            "to display a backtrace\n",
        ),
    );
}

const DYN_BOXED_GUEST: &str = r#"
fn main() {
    let b: Box<dyn std::fmt::Display> = Box::new(42i32);
    println!("[{}]", b.to_string());
    let b2: Box<dyn std::fmt::Display> = Box::new("text");
    println!("[{}]", b2.to_string());
}
"#;

#[test]
fn to_string_of_boxed_dyn_display() {
    assert_both(
        "tostring-dyn-boxed",
        DYN_BOXED_GUEST,
        concat!("[42]\n", "[text]\n",),
    );
}

/// The counted handles: sized `Arc` receivers through the
/// default body, and the unsized-pointee handles
/// (`Rc<str>`, `Arc<str>`) whose pointee an earlier deref
/// coercion in the program has realised (the un-coerced
/// sole-demand form is recorded in the module docs).
const HANDLES_GUEST: &str = r#"
fn main() {
    let rc: std::rc::Rc<str> = std::rc::Rc::from("rcstr");
    let rc_ref: &str = &rc;
    println!("coerced [{}]", rc_ref);
    println!("[{}]", rc.to_string());
    let arc_i: std::sync::Arc<i32> = std::sync::Arc::new(5);
    println!("[{}]", arc_i.to_string());
    let arc_s: std::sync::Arc<String> = std::sync::Arc::new("owned".to_string());
    println!("[{}]", arc_s.to_string());
    let arc: std::sync::Arc<str> = std::sync::Arc::from("arcstr");
    let coerced: &str = &arc;
    println!("coerced [{}]", coerced);
    println!("[{}]", arc.to_string());
}
"#;

#[test]
fn to_string_of_counted_handles() {
    assert_both(
        "tostring-handles",
        HANDLES_GUEST,
        concat!(
            "coerced [rcstr]\n",
            "[rcstr]\n",
            "[5]\n",
            "[owned]\n",
            "coerced [arcstr]\n",
            "[arcstr]\n",
        ),
    );
}

/// Std types with manual `Display` bodies the real
/// `to_string` body runs end to end. MIR-only: the default
/// configuration's model stops on the `Ipv6Addr` body
/// ("its impl lives in unconverted code").
const STD_DISPLAY_GUEST: &str = r#"
fn main() {
    let ip6 = std::net::Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 1);
    println!("[{}]", ip6.to_string());
    let nz = std::num::NonZeroU32::new(9).unwrap();
    println!("[{}]", nz.to_string());
    let p = std::path::Path::new("/tmp/x");
    println!("[{}]", p.display().to_string());
}
"#;

#[test]
fn to_string_of_std_display_types_mir() {
    assert_mir_run(
        "tostring-std-display-mir",
        STD_DISPLAY_GUEST,
        0,
        concat!("[::1]\n", "[9]\n", "[/tmp/x]\n",),
        "",
    );
}

/// A generic `T: ToString` bound in guest code, a `Display`
/// body that pads through the `Formatter`, and outputs that
/// grow the real `String` sink far past its initial
/// capacity.
const GENERIC_GROWTH_GUEST: &str = r#"
fn g<T: ToString>(t: &T) -> String {
    t.to_string()
}
struct Verbose;
impl std::fmt::Display for Verbose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad("pad-me")
    }
}
struct VerboseBig;
impl std::fmt::Display for VerboseBig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for _ in 0..2000 {
            write!(f, "0123456789")?;
        }
        Ok(())
    }
}
fn main() {
    println!("[{}]", g(&17u32));
    println!("[{}]", g(&"gs"));
    println!("[{}]", g(&Verbose));
    let big = "x".repeat(10_000);
    let t = big.to_string();
    println!("big len={} same={}", t.len(), t == big);
    let big2 = VerboseBig.to_string();
    println!("big2 len={}", big2.len());
}
"#;

#[test]
fn to_string_generic_bound_and_growth() {
    assert_both(
        "tostring-generic-growth",
        GENERIC_GROWTH_GUEST,
        concat!(
            "[17]\n",
            "[gs]\n",
            "[pad-me]\n",
            "big len=10000 same=true\n",
            "big2 len=20000\n",
        ),
    );
}
