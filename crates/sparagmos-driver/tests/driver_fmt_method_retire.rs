//! The `fmt` trait-method leaf under the MIR sysroot
//! (phase 2, Issue #1163): the one claim the
//! remaining-claims census counted as family (b)-12,
//! retired where std's own bodies serve it exactly.
//!
//! Retired by this family, pinned below in both
//! configurations:
//!
//! - `FmtMethod` -- the `core::fmt` trait methods
//!   themselves (`Display::fmt`, `Debug::fmt`, the
//!   radix, exponent and pointer traits), named by
//!   their plain trait path. The claim is
//!   deliberately absent from the registry lookup
//!   (see `fmt_trait_method` in builtins): a
//!   collected impl body always won over the
//!   structural fmt engine, in every configuration.
//!   What retirement withdraws is the engine's
//!   service for the calls no body was collected
//!   for. Under the MIR sysroot the selected impl
//!   body is demanded for every instance a
//!   converted body names -- std's impls, collected
//!   from std's own MIR, and a guest's own alike --
//!   and conversion binds it; the battery below
//!   pins the UFCS shapes that measurement shows
//!   running on those bodies: the primitive,
//!   string, sequence, aggregate and wrapper `Self`
//!   types, the radix and exponent traits, guest
//!   types forwarding to a field's `fmt`, a guest
//!   type forwarding to another guest type, the
//!   trait-object references (dispatched through
//!   the vtable under the sysroot, resolved by the
//!   engine in the default configuration), and the
//!   method-call forwarding control, which never
//!   named the trait item at all.
//!
//!   The withdrawal itself was measured with an
//!   instrumented dispatch: in the default
//!   configuration the engine serves these UFCS
//!   calls (several per guest below); under the
//!   MIR sysroot it served none of them, on the
//!   base commit or with this family's change --
//!   the bodies already bound there, and the
//!   change makes the configuration's rule uniform
//!   (a body-less trait-method call keeps its
//!   missing-body failure instead of being answered
//!   structurally), the same rule the runtime name
//!   fallback states for every retired family.
//!
//! Three neighbouring shapes are measured
//! remainders, identical on the base commit and
//! not pinned below; none of them is this family's
//! claim (the claim names plain trait paths only,
//! and in each shape a body, not the engine, is
//! what answers or stops):
//!
//! - A guest type generic over a lifetime
//!   (`WrapStr<'a>(&'a str)`,
//!   `SWrap<'a>(&'a [i32])`): under the MIR
//!   sysroot its own `fmt` body is not found under
//!   the instance name the `Argument` route hands
//!   out (`unknown function <WrapStr as
//!   std::fmt::Display>::fmt`), while the default
//!   configuration is exact. A body-resolution
//!   remainder on the fn-pointer route.
//! - `Box<dyn Display>` formatting under the MIR
//!   sysroot: std's forwarding body runs and stops
//!   on a read of an uninitialized place. The
//!   `&dyn` shapes and `Box<dyn Debug>` are exact
//!   in both configurations and pinned below.
//! - UFCS `Display::fmt` on an `i128` under the
//!   MIR sysroot: the real body runs but the run
//!   panics with `RefCell already borrowed` before
//!   printing -- the stdout capture's borrow-flag
//!   denomination, the class recorded with the
//!   Cell family. The default configuration is
//!   exact.
//!
//! One shape is measured but not pinnable:
//! `Pointer::fmt` forwarding. Under the MIR
//! sysroot the body prints the receiver's real
//! guest address, which is run-dependent; in the
//! default configuration the engine cannot serve
//! pointer formatting at all (the value model has
//! no addresses), so the shape stops there.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code,
//! stdout, stderr), required in the default
//! configuration and under the MIR sysroot alike,
//! except where a limit above says otherwise. The
//! MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration
//! tests need no sysroot and always run.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Fixture directories this test process created under
/// the system temp directory, removed when the process
/// exits.
static SCRATCH_DIRS: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

fn register_scratch_dir(dir: &std::path::Path) {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| unsafe {
        let _ = libc::atexit(remove_scratch_dirs);
    });
    if let Ok(mut dirs) = SCRATCH_DIRS.lock() {
        if !dirs.iter().any(|d| d == dir) {
            dirs.push(dir.to_path_buf());
        }
    }
}

extern "C" fn remove_scratch_dirs() {
    if let Ok(dirs) = SCRATCH_DIRS.try_lock() {
        for dir in dirs.iter() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-fmtmethod-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The MIR sysroot to test against, when this host has
/// one.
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

fn run_driver(src: &Path, extra: &[&str], stdin_bytes: &[u8]) -> Output {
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

/// Run `src` in both configurations and require the
/// exact exit code and stream contents; `stderr` names
/// the guest file with the placeholder `{path}`.
fn assert_both(
    tag: &str,
    src: &str,
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = stderr.replace("{path}", &guest.display().to_string());
    let out = run_driver(&guest, &[], &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, &stderr);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// Run `src` under the MIR sysroot only (skipped when
/// this host has none) and require the exact exit code
/// and stream contents.
fn assert_mir(tag: &str, src: &str, code: i32, stdout: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, "");
}

#[test]
fn ufcs_display_int() {
    assert_both(
        "ufcs-display-int",
        r#"use std::fmt::{Display, Formatter, Result as FmtResult};

struct Wrap(i32);

impl Display for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

fn main() {
    println!("{}", Wrap(42));
    println!("{:>6}", Wrap(-7));
    println!("{:05}", Wrap(13));
    let w = Wrap(100);
    println!("{}", w.to_string());
}
"#,
        0,
        "42\n    -7\n00013\n100\n",
        "",
    );
}

#[test]
fn ufcs_debug_vec() {
    assert_both(
        "ufcs-debug-vec",
        r#"use std::fmt::{Debug, Formatter, Result as FmtResult};

struct Wrap(Vec<i32>);

impl Debug for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

fn main() {
    println!("{:?}", Wrap(vec![1, 2, 3]));
    println!("{:#?}", Wrap(vec![10, 20]));
    println!("{:?}", Wrap(vec![]));
}
"#,
        0,
        "[1, 2, 3]\n[\n    10,\n    20,\n]\n[]\n",
        "",
    );
}

#[test]
fn ufcs_radix_traits() {
    assert_both(
        "ufcs-radix",
        r#"use std::fmt::{Binary, Formatter, LowerHex, Octal, Result as FmtResult, UpperHex};

struct Wrap(u32);

impl LowerHex for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        LowerHex::fmt(&self.0, f)
    }
}
impl UpperHex for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        UpperHex::fmt(&self.0, f)
    }
}
impl Octal for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Octal::fmt(&self.0, f)
    }
}
impl Binary for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Binary::fmt(&self.0, f)
    }
}

fn main() {
    println!("{:x}", Wrap(255));
    println!("{:X}", Wrap(255));
    println!("{:o}", Wrap(64));
    println!("{:b}", Wrap(5));
    println!("{:#x}", Wrap(255));
    println!("{:08x}", Wrap(0xabc));
}
"#,
        0,
        "ff\nFF\n100\n101\n0xff\n00000abc\n",
        "",
    );
}

#[test]
fn ufcs_display_debug_string() {
    assert_both(
        "ufcs-string",
        r#"use std::fmt::{Debug, Display, Formatter, Result as FmtResult};

struct Wrap(String);

impl Display for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}
impl Debug for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

fn main() {
    println!("{}", Wrap("hello".to_string()));
    println!("{:?}", Wrap("he\"llo".to_string()));
    println!("{:.3}", Wrap("truncate me".to_string()));
}
"#,
        0,
        "hello\n\"he\\\"llo\"\ntru\n",
        "",
    );
}

#[test]
fn ufcs_float_bool_char() {
    assert_both(
        "ufcs-float-bool-char",
        r#"use std::fmt::{Debug, Display, Formatter, Result as FmtResult};

struct FWrap(f64);
impl Display for FWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}
impl Debug for FWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

struct BWrap(bool);
impl Display for BWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

struct CWrap(char);
impl Display for CWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}
impl Debug for CWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

fn main() {
    println!("{}", FWrap(1.5));
    println!("{:?}", FWrap(2.25));
    println!("{:.2}", FWrap(3.14159));
    println!("{}", BWrap(true));
    println!("{}", CWrap('x'));
    println!("{:?}", CWrap('\n'));
}
"#,
        0,
        "1.5\n2.25\n3.14\ntrue\nx\n'\\n'\n",
        "",
    );
}

#[test]
fn ufcs_guest_and_aggregate() {
    assert_both(
        "ufcs-guest-aggregate",
        r#"use std::fmt::{Debug, Display, Formatter, Result as FmtResult};

struct Inner(u32);
impl Display for Inner {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

struct Outer(Inner);
impl Display for Outer {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

struct Tup((i32, String));
impl Debug for Tup {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

struct Opt(Option<i32>);
impl Debug for Opt {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

struct Arr([i32; 3]);
impl Debug for Arr {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

fn main() {
    println!("{}", Outer(Inner(7)));
    println!("{:?}", Tup((3, "x".to_string())));
    println!("{:?}", Opt(Some(5)));
    println!("{:?}", Opt(None));
    println!("{:?}", Arr([1, 2, 3]));
    println!("{:#?}", Arr([4, 5, 6]));
}
"#,
        0,
        "7\n(3, \"x\")\nSome(5)\nNone\n[1, 2, 3]\n[\n    4,\n    5,\n    6,\n]\n",
        "",
    );
}

#[test]
fn method_forward_and_write() {
    assert_both(
        "method-forward",
        r#"use std::fmt::{Display, Formatter, Result as FmtResult, Write as _};

struct Wrap(i32);

impl Display for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        self.0.fmt(f)?;
        write!(f, "/{}", self.0 + 1)
    }
}

fn main() {
    println!("{}", Wrap(1));
    println!("{:>8}", Wrap(2));
    let mut s = String::new();
    let _ = s.write_fmt(format_args!("{}", Wrap(3)));
    println!("{}", s);
}
"#,
        0,
        "1/2\n       2/3\n3/4\n",
        "",
    );
}

#[test]
fn ufcs_cell_result_debug() {
    assert_both(
        "ufcs-cell-result",
        r#"use std::cell::Cell;
use std::fmt::{Debug, Formatter, Result as FmtResult};

struct CWrap(Cell<i32>);
impl Debug for CWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

struct ResWrap(Result<i32, String>);
impl Debug for ResWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

fn main() {
    println!("{:?}", CWrap(Cell::new(3)));
    println!("{:?}", ResWrap(Ok(1)));
    println!("{:?}", ResWrap(Err("bad".to_string())));
}
"#,
        0,
        "Cell { value: 3 }\nOk(1)\nErr(\"bad\")\n",
        "",
    );
}

#[test]
fn ufcs_wrapper_types_display() {
    assert_both(
        "ufcs-wrappers",
        r#"use std::fmt::{Display, Formatter, Result as FmtResult};
use std::num::{NonZeroU32, Wrapping};
use std::rc::Rc;

struct NWrap(NonZeroU32);
impl Display for NWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

struct RWrap(Rc<i32>);
impl Display for RWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

struct BWrap(Box<i32>);
impl Display for BWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

struct WWrap(Wrapping<i32>);
impl Display for WWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

fn main() {
    println!("{}", NWrap(NonZeroU32::new(77).unwrap()));
    println!("{}", RWrap(Rc::new(11)));
    println!("{}", BWrap(Box::new(12)));
    println!("{}", WWrap(Wrapping(-3)));
}
"#,
        0,
        "77\n11\n12\n-3\n",
        "",
    );
}

#[test]
fn dyn_refs_display_debug() {
    assert_both(
        "dyn-refs",
        r#"use std::fmt::{Debug, Display};

fn main() {
    let d: &dyn Display = &42i32;
    println!("{}", d);
    let d2: &dyn Display = &"text";
    println!("{}", d2);
    let d3: &dyn Debug = &"dbg";
    println!("{:?}", d3);
    let b: Box<dyn Debug> = Box::new(vec![1, 2]);
    println!("{:?}", b);
    let d4: &dyn Display = &2.5f64;
    println!("{}", d4);
}
"#,
        0,
        "42\ntext\n\"dbg\"\n[1, 2]\n2.5\n",
        "",
    );
}

#[test]
fn ufcs_ipaddr_v4_display() {
    assert_both(
        "ufcs-ipaddr-v4",
        r#"use std::fmt::{Display, Formatter, Result as FmtResult};
use std::net::{IpAddr, Ipv4Addr};

struct DWrap(IpAddr);
impl Display for DWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

fn main() {
    println!("{}", DWrap(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
    println!("{}", DWrap(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 1))));
}
"#,
        0,
        "127.0.0.1\n192.168.0.1\n",
        "",
    );
}

#[test]
fn ufcs_fmt_fn_value() {
    assert_mir(
        "ufcs-fn-value",
        r#"use std::fmt::{Display, Formatter, Result as FmtResult};

struct Wrap(i32);

impl Display for Wrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        let g: fn(&i32, &mut Formatter<'_>) -> FmtResult = Display::fmt;
        g(&self.0, f)
    }
}

fn main() {
    println!("{}", Wrap(9));
    println!("{:>4}", Wrap(10));
}
"#,
        0,
        "9\n  10\n",
    );
}

#[test]
fn ufcs_exp_traits() {
    assert_mir(
        "ufcs-exp",
        r#"use std::fmt::{Formatter, LowerExp, Result as FmtResult, UpperExp};

struct EWrap(f64);
impl LowerExp for EWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        LowerExp::fmt(&self.0, f)
    }
}
impl UpperExp for EWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        UpperExp::fmt(&self.0, f)
    }
}

fn main() {
    println!("{:e}", EWrap(12345.678));
    println!("{:E}", EWrap(0.000123));
}
"#,
        0,
        "1.2345678e4\n1.23E-4\n",
    );
}

#[test]
fn ufcs_duration_debug() {
    assert_mir(
        "ufcs-duration",
        r#"use std::fmt::{Debug, Formatter, Result as FmtResult};
use std::time::Duration;

struct DWrap(Duration);
impl Debug for DWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Debug::fmt(&self.0, f)
    }
}

fn main() {
    println!("{:?}", DWrap(Duration::new(1, 500_000_000)));
    println!("{:?}", DWrap(Duration::from_millis(42)));
}
"#,
        0,
        "1.5s\n42ms\n",
    );
}

#[test]
fn ufcs_ipaddr_v6_display() {
    assert_mir(
        "ufcs-ipaddr-v6",
        r#"use std::fmt::{Display, Formatter, Result as FmtResult};
use std::net::{IpAddr, Ipv6Addr};

struct DWrap(IpAddr);
impl Display for DWrap {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(&self.0, f)
    }
}

fn main() {
    println!("{}", DWrap(IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 1))));
    println!("{}", DWrap(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1))));
}
"#,
        0,
        "::1\n2001:db8::1\n",
    );
}
