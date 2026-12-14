use super::{fixture, run_driver, run_driver_extra, temp_dir, Command};

// The real FFI path (phase 3, issue #1164, increment P3-2):
// with the driver's `--real-ffi` option, a body-less foreign
// declaration the builtin registry does not claim is served
// by a real call into the host process's global symbol
// table, marshalled by libffi from the declaration
// inventory (P3-1). The path is opt-in: without the option
// every fixture below keeps its standing failure. The
// fixtures' expected outputs are the native ones (each was
// checked against a native rustc run of the same source).
//
// The path resolves host symbols with `dlsym`, a unix
// facility; on a platform without it the runs cannot be
// served, so the tests are inert there, in the style of the
// MIR-sysroot proof tests' environment gates.

fn run_real_ffi(tag: &str, src: &str) -> std::process::Output {
    let dir = temp_dir(tag);
    let src = fixture(&dir, "case.rs", src);
    run_driver_extra(&src, &["--real-ffi"])
}

const SCALAR_SRC: &str = r#"
extern "C" {
    fn cos(x: f64) -> f64;
    fn sqrt(x: f64) -> f64;
    fn pow(x: f64, y: f64) -> f64;
    fn abs(x: i32) -> i32;
    fn labs(x: i64) -> i64;
    fn toupper(c: i32) -> i32;
    fn tolower(c: i32) -> i32;
}

fn main() {
    unsafe {
        println!("cos={}", cos(0.0));
        println!("sqrt={}", sqrt(144.0));
        println!("pow={}", pow(2.0, 10.0));
        println!("abs={}", abs(-7));
        println!("labs={}", labs(-123456789));
        println!("upper={}", toupper(97));
        println!("lower={}", tolower(65));
    }
}
"#;

#[test]
fn run_mode_real_ffi_scalar_calls() {
    if !cfg!(unix) {
        return;
    }
    // Scalar arguments and returns, resolved from the
    // process global table (libm / libc): every value is
    // one only the real library produces for these inputs.
    let out = run_real_ffi("real-ffi-scalar", SCALAR_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "real FFI scalar calls must run; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "cos=1\nsqrt=12\npow=1024\nabs=7\nlabs=123456789\nupper=65\nlower=97\n"
    );
}

const POINTER_SRC: &str = r#"
extern "C" {
    fn strcpy(dst: *mut u8, src: *const u8) -> *mut u8;
    fn strcat(dst: *mut u8, src: *const u8) -> *mut u8;
}

fn main() {
    unsafe {
        let mut buf = [0u8; 16];
        let r1 = strcpy(buf.as_mut_ptr(), b"ab\0".as_ptr());
        let r2 = strcat(buf.as_mut_ptr(), b"cd\0".as_ptr());
        println!(
            "same={} {}",
            r1 == buf.as_mut_ptr() && r2 == buf.as_mut_ptr(),
            std::ffi::CStr::from_bytes_with_nul_unchecked(&buf[..5])
                .to_str()
                .unwrap()
        );
    }
}
"#;

#[test]
fn run_mode_real_ffi_pointer_calls_write_through() {
    if !cfg!(unix) {
        return;
    }
    // Pointer arguments to byte-image pointees pass as the
    // guest address itself (phase 1: a guest address is the
    // host address), so the real callee's writes land in
    // the guest's buffer, and its pointer return is the
    // same address back.
    let out = run_real_ffi("real-ffi-pointer", POINTER_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "real FFI pointer calls must run; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "same=true abcd\n");
}

const ERRNO_SRC: &str = r#"
extern "C" {
    fn pow(x: f64, y: f64) -> f64;
}

fn main() {
    let r = unsafe { pow(1.0e308, 2.0) };
    let e = std::io::Error::last_os_error();
    println!("r={} errno={}", r, e.raw_os_error().unwrap_or(-1));
}
"#;

#[test]
fn run_mode_real_ffi_errno_rule() {
    if !cfg!(unix) {
        return;
    }
    // The errno rule (design §3.4): the overflowing `pow`
    // sets the host errno to ERANGE (34); the real path
    // copies it into the guest's errno cell immediately
    // after the call, so std's `last_os_error` — which
    // reads the guest cell — observes it. Without the copy
    // the cell still holds its initial 0. The native run of
    // this source prints exactly this line.
    let out = run_real_ffi("real-ffi-errno", ERRNO_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "real FFI errno fixture must run; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "r=inf errno=34\n");
}

const FN_VALUE_SRC: &str = r#"
extern "C" {
    fn abs(x: i32) -> i32;
}

fn main() {
    let f: unsafe extern "C" fn(i32) -> i32 = abs;
    println!("v={}", unsafe { f(-42) });
}
"#;

#[test]
fn run_mode_real_ffi_fn_value_call() {
    if !cfg!(unix) {
        return;
    }
    // A foreign declaration reified as a function value and
    // called through the pointer reaches the same real
    // path as the direct call.
    let out = run_real_ffi("real-ffi-fn-value", FN_VALUE_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "real FFI fn-value call must run; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "v=42\n");
}

#[test]
fn run_mode_real_ffi_flag_off_keeps_standing_failure() {
    if !cfg!(unix) {
        return;
    }
    // Without `--real-ffi` nothing changes: the same
    // declaration fails conversion with the standing
    // unsupported-terminator report.
    let dir = temp_dir("real-ffi-flag-off");
    let src = fixture(&dir, "case.rs", SCALAR_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("Call to case::cos (no converted body)"),
        "the standing conversion failure must be reported; stderr={stderr}"
    );
}

const DLCLOSE_SRC: &str = r#"
extern "C" {
    fn dlclose(h: *mut u8) -> i32;
}

fn main() {
    println!("d={}", unsafe { dlclose(std::ptr::null_mut()) });
}
"#;

#[test]
fn run_mode_real_ffi_never_real_boundary() {
    if !cfg!(unix) {
        return;
    }
    // The never-real list (design §5): `dlclose` is never
    // routed to the host symbol, even with the path
    // enabled — the run fails with the boundary error.
    // (The refusal predicate's full list is pinned by the
    // interpreter's unit tests.)
    let out = run_real_ffi("real-ffi-dlclose", DLCLOSE_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("real FFI call to dlclose")
            && stderr.contains("never real"),
        "the boundary error must be reported; stderr={stderr}"
    );
}

const SYSTEM_SRC: &str = r#"
extern "C" {
    fn system(command: *const u8) -> i32;
}

fn main() {
    println!("s={}", unsafe { system(b"true\0".as_ptr()) });
}
"#;

const POPEN_SRC: &str = r#"
extern "C" {
    fn popen(command: *const u8, mode: *const u8) -> *mut u8;
}

fn main() {
    let f = unsafe { popen(b"true\0".as_ptr(), b"r\0".as_ptr()) };
    println!("null={}", f.is_null());
}
"#;

#[test]
fn run_mode_real_ffi_process_spawn_boundary() {
    if !cfg!(unix) {
        return;
    }
    // The process-spawn entry points are process control,
    // the same side of the boundary as the `execve`
    // family: `system` and `popen` are never routed to
    // the host symbols either, even with the path enabled.
    // (`posix_spawn` / `posix_spawnp` stand on the same
    // refusal list, pinned by the interpreter's unit
    // tests.)
    let out = run_real_ffi("real-ffi-system", SYSTEM_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("real FFI call to system")
            && stderr.contains("never real"),
        "the boundary error must be reported; stderr={stderr}"
    );

    let out = run_real_ffi("real-ffi-popen", POPEN_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("real FFI call to popen")
            && stderr.contains("never real"),
        "the boundary error must be reported; stderr={stderr}"
    );
}

const NAMED_LIBRARY_SRC: &str = r#"
#[link(name = "m")]
extern "C" {
    fn cos(x: f64) -> f64;
}

fn main() {
    println!("cos={}", unsafe { cos(0.0) });
}
"#;

#[test]
fn run_mode_real_ffi_named_library_declaration() {
    if !cfg!(unix) {
        return;
    }
    // A declaration naming a library resolves out of that
    // library, really loaded (increment P3-3): `cos` comes
    // from the host's libm, not from the global table —
    // the answer is the real library's.
    let out = run_real_ffi("real-ffi-named-library", NAMED_LIBRARY_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "named-library declaration must run; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "cos=1\n");
}

const VARIADIC_SRC: &str = r#"
extern "C" {
    fn sparagmos_variadic_probe(x: i32, ...) -> i32;
}

fn main() {
    println!("v={}", unsafe { sparagmos_variadic_probe(1, 2i32) });
}
"#;

#[test]
fn run_mode_real_ffi_variadic_is_p3_5() {
    if !cfg!(unix) {
        return;
    }
    // Variadic calls are increment P3-5: the eligibility
    // check names them before any resolution happens.
    let out = run_real_ffi("real-ffi-variadic", VARIADIC_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("increment P3-5"),
        "the P3-5 error must be reported; stderr={stderr}"
    );
}

const AGGREGATE_SRC: &str = r#"
#[repr(C)]
#[derive(Copy, Clone)]
pub struct Pair {
    one: u16,
    two: u16,
}

extern "C" {
    fn sparagmos_agg_probe() -> Pair;
}

fn main() {
    let p = unsafe { sparagmos_agg_probe() };
    println!("pair={} {}", p.one, p.two);
}
"#;

#[test]
fn run_mode_real_ffi_aggregate_is_p3_4() {
    if !cfg!(unix) {
        return;
    }
    // An aggregate return is increment P3-4's shape: the
    // run fails with the named not-a-scalar error, not a
    // fabricated value.
    let out = run_real_ffi("real-ffi-aggregate", AGGREGATE_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("is not a scalar the real path serves"),
        "the not-a-scalar error must be reported; stderr={stderr}"
    );
}

const LAZY_SRC: &str = r#"
extern "C" {
    fn sparagmos_no_such_symbol_xyz() -> i32;
}

fn main() {
    println!("never called");
}
"#;

const ABSENT_SRC: &str = r#"
extern "C" {
    fn sparagmos_no_such_symbol_xyz() -> i32;
}

fn main() {
    let v = unsafe { sparagmos_no_such_symbol_xyz() };
    println!("v={v}");
}
"#;

#[test]
fn run_mode_real_ffi_absent_symbol_is_lazy() {
    if !cfg!(unix) {
        return;
    }
    // Resolution is lazy (design §3.2): a declaration that
    // is never called never resolves, so the program runs;
    // calling the absent symbol fails at call time with
    // the standing unknown-function error.
    let out = run_real_ffi("real-ffi-lazy", LAZY_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "an uncalled absent declaration must not fail the run; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "never called\n");

    let out = run_real_ffi("real-ffi-absent", ABSENT_SRC);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("unknown function"),
        "the unknown-function error must be reported; stderr={stderr}"
    );
}

/// Run a guest that loads libraries through an aux
/// crate's `libc` wrappers (the dynamic-loading leaves'
/// route), with the given extra driver arguments.
fn run_dl_aux(
    tag: &str,
    aux_src: &str,
    main_src: &str,
    extra: &[&str],
) -> std::process::Output {
    let dir = temp_dir(tag);
    let aux = fixture(&dir, "dlaux.rs", aux_src);
    let src = fixture(&dir, "case.rs", main_src);
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&src)
        .arg("--edition")
        .arg("2021")
        .arg("--aux")
        .arg(format!("dlaux={}", aux.display()))
        .args(extra)
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to run sparagmos-driver")
}

/// The aux crate for the dynamic-loading probes: the
/// guest's `dlopen` / `dlsym` / `dlerror` calls, through
/// the `libc` crate the leaves are registered for.
const DLAUX_SRC: &str = r#"
#![feature(rustc_private)]
extern crate libc;

use std::ffi::{c_char, c_void};

pub fn open(path: &str) -> *mut c_void {
    let c = std::ffi::CString::new(path).unwrap();
    unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW) }
}

pub fn sym(handle: *mut c_void, name: &str) -> *mut c_void {
    let c = std::ffi::CString::new(name).unwrap();
    unsafe { libc::dlsym(handle, c.as_ptr()) }
}

pub fn error() -> *mut c_char {
    unsafe { libc::dlerror() }
}

pub fn default_handle() -> *mut c_void {
    libc::RTLD_DEFAULT
}
"#;

const DLOPEN_LIBM_SRC: &str = r#"
extern crate dlaux;

use std::ffi::{c_char, CStr};

extern "C" {
    fn cos(x: f64) -> f64;
}

fn main() {
    unsafe {
        // The declaration is the signature a call
        // through the `dlsym` answer uses (phase-3
        // design, section 3.2): reifying it records it
        // in the program's inventory, without a direct
        // call.
        let _decl: unsafe extern "C" fn(f64) -> f64 = cos;

        let handle = dlaux::open("libm.so.6");
        assert!(!handle.is_null(), "dlopen of libm.so.6 failed");
        let p = dlaux::sym(handle, "cos");
        assert!(!p.is_null(), "dlsym of cos failed");
        let f: extern "C" fn(f64) -> f64 = std::mem::transmute(p);
        println!("cos={}", f(0.0));

        // A missing symbol answers null, and `dlerror`
        // answers the linker's text once, then null.
        let missing = dlaux::sym(handle, "sparagmos_no_such_symbol");
        assert!(missing.is_null());
        let e1 = dlaux::error();
        assert!(!e1.is_null());
        let text = CStr::from_ptr(e1 as *const c_char)
            .to_str()
            .unwrap()
            .to_owned();
        assert!(text.contains("undefined symbol"), "dlerror text: {text}");
        assert!(dlaux::error().is_null());
        println!("dlerror ok");
    }
}
"#;

#[test]
fn run_mode_real_ffi_dlopen_named_library() {
    if !cfg!(unix) {
        return;
    }
    // A named library really loads (increment P3-3): the
    // guest opens libm by name, resolves `cos` out of it,
    // and calls the host function through the answered
    // pointer; a failed lookup answers null and leaves
    // its error for `dlerror`. Expected output is the
    // native run's.
    let out = run_dl_aux(
        "real-ffi-dlopen-libm",
        DLAUX_SRC,
        DLOPEN_LIBM_SRC,
        &["--real-ffi"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "dlopen/dlsym probe must run; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "cos=1\ndlerror ok\n"
    );
}

#[test]
fn run_mode_real_ffi_dlopen_flag_off_keeps_model() {
    if !cfg!(unix) {
        return;
    }
    // Without `--real-ffi` the named path stays the
    // standing model verdict: dlopen of a named library
    // is not modelled, exactly as before this increment.
    let out = run_dl_aux("real-ffi-dlopen-off", DLAUX_SRC, DLOPEN_LIBM_SRC, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("dlopen of a named library is not modelled"),
        "the standing model error must be reported; stderr={stderr}"
    );
}

const DLOPEN_ERRORS_SRC: &str = r#"
extern crate dlaux;

use std::ffi::{c_char, CStr};

extern "C" {
    fn cos(x: f64) -> f64;
}

fn error_text() -> String {
    let e = dlaux::error();
    assert!(!e.is_null(), "a dlerror text must be pending");
    unsafe {
        CStr::from_ptr(e as *const c_char)
            .to_str()
            .unwrap()
            .to_owned()
    }
}

fn main() {
    unsafe {
        // A library that does not exist: null handle,
        // and `dlerror` carries the linker's text.
        let bad = dlaux::open("libsparagmos_no_such_library.so");
        assert!(bad.is_null());
        let text = error_text();
        assert!(
            text.contains("cannot open shared object"),
            "dlerror text: {text}"
        );
        println!("open error ok");

        // `RTLD_DEFAULT` resolves in the process global
        // table, the namespace the direct calls use.
        let _decl: unsafe extern "C" fn(f64) -> f64 = cos;
        let p = dlaux::sym(dlaux::default_handle(), "cos");
        assert!(!p.is_null(), "dlsym RTLD_DEFAULT cos failed");
        let f: extern "C" fn(f64) -> f64 = std::mem::transmute(p);
        println!("cos={}", f(0.0));

        // A refused symbol is not served out of the
        // global table either: the lookup answers null
        // — no callable host pointer is obtained — and
        // the recorded error names the boundary.
        let s = dlaux::sym(dlaux::default_handle(), "system");
        assert!(s.is_null());
        let text = error_text();
        assert!(text.contains("never real"), "refusal text: {text}");
        println!("refused ok");
    }
}
"#;

#[test]
fn run_mode_real_ffi_dlopen_errors_and_refusals() {
    if !cfg!(unix) {
        return;
    }
    // The failure shapes of the named path: a missing
    // library (null + the linker's `dlerror` text), the
    // `RTLD_DEFAULT` namespace, and the never-real set
    // applied to `dlsym` results.
    let out = run_dl_aux(
        "real-ffi-dlopen-errors",
        DLAUX_SRC,
        DLOPEN_ERRORS_SRC,
        &["--real-ffi"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "dlopen error probe must run; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "open error ok\ncos=1\nrefused ok\n"
    );
}

const FIXTURE_LIB_SRC: &str = r#"
#[no_mangle]
pub extern "C" fn sparagmos_fixture_mix(a: i32, b: i32) -> i32 {
    a * 100 + b + 7
}

#[no_mangle]
pub extern "C" fn sparagmos_fixture_scale(x: f64) -> f64 {
    x * 2.5 + 1.0
}
"#;

#[test]
fn run_mode_real_ffi_dlopen_fixture_library() {
    if !cfg!(unix) {
        return;
    }
    // A fixture library the test itself builds: its
    // exports exist in no system library, so the values
    // below can only come from the real load. The
    // library is a Rust cdylib built by the `rustc` on
    // PATH; where that cannot run, the test is inert.
    let dir = temp_dir("real-ffi-dlopen-fixture");
    let lib_src = fixture(&dir, "fixturelib.rs", FIXTURE_LIB_SRC);
    let lib_path = dir.join("libsparagmosfixture.so");
    let built = Command::new("rustc")
        .arg("--crate-type")
        .arg("cdylib")
        .arg("--edition")
        .arg("2021")
        .arg("-o")
        .arg(&lib_path)
        .arg(&lib_src)
        .output();
    let built = match built {
        Ok(out) => out,
        Err(_) => return,
    };
    assert!(
        built.status.success(),
        "fixture library must build: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    let main_src = format!(
        r#"
extern crate dlaux;

extern "C" {{
    fn sparagmos_fixture_mix(a: i32, b: i32) -> i32;
    fn sparagmos_fixture_scale(x: f64) -> f64;
}}

fn main() {{
    unsafe {{
        // The declarations are the signatures the calls
        // through the `dlsym` answers use; reifying them
        // records them in the inventory.
        let _m: unsafe extern "C" fn(i32, i32) -> i32 = sparagmos_fixture_mix;
        let _s: unsafe extern "C" fn(f64) -> f64 = sparagmos_fixture_scale;

        let handle = dlaux::open({path:?});
        assert!(!handle.is_null(), "dlopen of the fixture library failed");
        let p1 = dlaux::sym(handle, "sparagmos_fixture_mix");
        assert!(!p1.is_null(), "dlsym of the fixture mix failed");
        let mix: extern "C" fn(i32, i32) -> i32 = std::mem::transmute(p1);
        println!("mix={{}}", mix(3, 4));
        let p2 = dlaux::sym(handle, "sparagmos_fixture_scale");
        assert!(!p2.is_null(), "dlsym of the fixture scale failed");
        let scale: extern "C" fn(f64) -> f64 = std::mem::transmute(p2);
        println!("scale={{}}", scale(4.0));
        println!("fixture ok");
    }}
}}
"#,
        path = lib_path.display().to_string()
    );
    let out = run_dl_aux(
        "real-ffi-dlopen-fixture-run",
        DLAUX_SRC,
        &main_src,
        &["--real-ffi"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture library probe must run; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "mix=311\nscale=11\nfixture ok\n"
    );
}

const DLSYM_NO_DECL_SRC: &str = r#"
extern crate dlaux;

fn main() {
    unsafe {
        let handle = dlaux::open("libm.so.6");
        assert!(!handle.is_null());
        let p = dlaux::sym(handle, "cos");
        assert!(!p.is_null());
        // No declaration of `cos` is recorded in this
        // program, so the answered address has no
        // signature to call with: the call is declined.
        let f: extern "C" fn(f64) -> f64 = std::mem::transmute(p);
        println!("cos={}", f(0.0));
    }
}
"#;

#[test]
fn run_mode_real_ffi_dlsym_without_declaration_declines() {
    if !cfg!(unix) {
        return;
    }
    // A `dlsym` result carries no signature of its own
    // (phase-3 design, section 3.2): with no declaration
    // of the symbol recorded in the program, a call
    // through the address fails with that named error —
    // the address stays an identity/comparison value.
    let out = run_dl_aux(
        "real-ffi-dlsym-no-decl",
        DLAUX_SRC,
        DLSYM_NO_DECL_SRC,
        &["--real-ffi"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("no declaration of cos is recorded"),
        "the no-signature error must be reported; stderr={stderr}"
    );
}
