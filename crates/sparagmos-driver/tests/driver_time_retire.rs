//! The time arithmetic family under the MIR sysroot
//! (phase 2, Issue #1163): the `Duration` constructors
//! and the `Instant` / `SystemTime` checked arithmetic
//! and elapsed-time surface, retired from their builtin
//! claims so std's own bodies compute over the stored
//! (seconds, nanoseconds) pairs.
//!
//! Retired by this family, each measured in both
//! directions (claim kept vs body-served) against the
//! native compiler:
//!
//! - `Duration::new`, `from_secs`, `from_millis`,
//!   `from_micros`, `from_nanos`: pure normalisation
//!   arithmetic. Body-served, the `Duration::new`
//!   overflow panic also gains the body's own location
//!   inside `core` (the model reports none).
//! - `Instant::checked_add` / `checked_sub` and
//!   `SystemTime::checked_add` / `checked_sub`: pair
//!   arithmetic with the representable-range check.
//! - `Instant::duration_since`,
//!   `checked_duration_since`,
//!   `saturating_duration_since`, `elapsed`: the
//!   elapsed-time surface over the kept `Instant::now`
//!   reading.
//! - `SystemTime::duration_since` and `elapsed`: the
//!   same surface over the kept `SystemTime::now`
//!   reading, including the `Err(SystemTimeError)`
//!   direction and its wrapped duration.
//!
//! The clock readings themselves (`Instant::now`,
//! `SystemTime::now`) are the shim boundary and stay
//! claimed in every configuration; the bodies compute
//! over the values those claims produce, in the layout
//! the constant decoder already gives them. Instant
//! expectations are relative properties only (an exact
//! difference against a `checked_add` shift, ordering,
//! saturation), never absolute clock readings.
//!
//! One shared-judgement fix the retirement required:
//! std's own `Instant::elapsed` body computes
//! `Instant::now() - *self`, a `Sub<Instant> for
//! Instant` call, and conversion emits the time
//! completion's builtin node for that call inside the
//! collected body too. The completion served only the
//! point-duration instances and rejected the
//! point-point one with a type mismatch (measured on
//! the base in both configurations: a guest's direct
//! `later - earlier` stopped the same way). The
//! completion now serves the point-point instance as
//! the saturating duration since the right-hand
//! instant; the operand shapes keep the instances
//! apart, and no previously served shape changes.
//!
//! Three divergences stay with the default
//! configuration's models, each measured on the base
//! commit in both configurations and pinned below in
//! its default half:
//!
//! - The `Instant::duration_since` and
//!   `Instant::elapsed` models panic ("supplied
//!   instant is later than self") where current std
//!   saturates at zero; the bodies restore the
//!   saturation under the MIR sysroot.
//! - The `SystemTime` checked-subtraction model
//!   returns `None` for results before the Unix epoch
//!   (its shared pair subtraction rejects a negative
//!   seconds count) where std returns `Some`; the
//!   bodies admit pre-epoch results under the MIR
//!   sysroot.
//! - The modelled `Duration` renders structurally
//!   through the default `fmt` surface
//!   (`Duration { secs: .., nanos: .. }`) where std's
//!   `Debug` body prints the human form (`1.501s`);
//!   under the MIR sysroot the real `Debug` body
//!   produces the native rendering.
//!
//! Every expectation below is the native compiler's
//! own behaviour for the same guest (exit code,
//! stdout, and the panic report on stderr), required
//! in the default configuration and under the MIR
//! sysroot alike, except where a divergence above
//! says otherwise; those halves pin the model's
//! measured output instead. For the one report whose
//! location is a site inside `core`, the expectation
//! pins the location from `library/` onward: the path
//! prefix is the sysroot build's own source remapping
//! and differs between hosts, while the file, line and
//! column are properties of the library source. The
//! MIR sysroot is a host artifact, not a repo one: the
//! tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and
//! skip when it is absent (CI has none, and its
//! behaviour must stay the default one). The
//! default-configuration tests need no sysroot and
//! always run.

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
        "sparagmos-driver-timeretire-{}-{tag}",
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

/// Run `src` in the default configuration and, when a
/// MIR sysroot is present, under it too. Returns the
/// guest's path alongside the outputs, for the
/// expectations that name the guest file.
fn run_both(tag: &str, src: &str) -> (PathBuf, Output, Option<Output>) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let default = run_driver(&guest, &[], &[]);
    let mir = mir_sysroot().map(|sysroot| {
        run_driver(
            &guest,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            &[],
        )
    });
    (guest, default, mir)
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

#[test]
fn duration_constructors() {
    assert_both(
        "duration-ctors",
        r#"use std::time::Duration;

fn show(tag: &str, d: Duration) {
    println!("{} {} {}", tag, d.as_secs(), d.subsec_nanos());
}

fn main() {
    show("new-norm", Duration::new(1, 2_500_000_000));
    show("new-plain", Duration::new(7, 42));
    show("from_secs", Duration::from_secs(3661));
    show("from_millis", Duration::from_millis(1501));
    show("from_micros", Duration::from_micros(1_500_001));
    show("from_nanos", Duration::from_nanos(1_500_000_001));
    show("from_secs_max", Duration::from_secs(u64::MAX));
    show("millis-max-boundary", Duration::from_millis(999));
    println!("eq {}", Duration::new(1, 1_000_000_000) == Duration::from_secs(2));
    println!("ord {}", Duration::from_millis(999) < Duration::from_secs(1));
    println!("zero {}", Duration::ZERO == Duration::from_nanos(0));
    println!("max {}", Duration::MAX.as_secs());
}
"#,
        0,
        "new-norm 3 500000000\n\
         new-plain 7 42\n\
         from_secs 3661 0\n\
         from_millis 1 501000000\n\
         from_micros 1 500001000\n\
         from_nanos 1 500000001\n\
         from_secs_max 18446744073709551615 0\n\
         millis-max-boundary 0 999000000\n\
         eq true\n\
         ord true\n\
         zero true\n\
         max 18446744073709551615\n",
        "",
    );
}

#[test]
fn duration_new_overflow() {
    let src = r#"fn main() {
    let _d = std::time::Duration::new(u64::MAX, 2_000_000_000);
    println!("unreachable");
}
"#;
    let (_path, default, mir) = run_both("duration-overflow", src);
    // The default configuration's model raises the
    // message with no location.
    assert_run(
        "duration-overflow/default",
        &default,
        101,
        "",
        "\nthread 'main' (1) panicked:\n\
         overflow in Duration::new\n\
         note: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
    );
    let Some(mir) = mir else { return };
    // The retired constructor's body reports its own
    // location inside core; pin it from `library/`
    // onward (the prefix is the sysroot build's source
    // remapping).
    let stderr = String::from_utf8_lossy(&mir.stderr).into_owned();
    assert_eq!(
        mir.status.code(),
        Some(101),
        "duration-overflow/mir stderr: {stderr}"
    );
    assert!(
        stderr.contains("library/core/src/time.rs:281:18:\n"),
        "duration-overflow/mir reported the wrong location: {stderr}"
    );
    assert!(
        stderr.contains("overflow in Duration::new\n"),
        "duration-overflow/mir reported the wrong message: {stderr}"
    );
}

#[test]
fn duration_debug_rendering() {
    let src = r#"use std::time::Duration;

fn main() {
    println!("{:?}", Duration::from_millis(1501));
    println!("{:?}", Duration::from_nanos(42));
    println!("{:?}", Duration::new(2, 250_000_000));
    println!("{:?}", Duration::from_secs(3600));
    let s = format!("{:?} {:?}", Duration::from_micros(1500), Duration::ZERO);
    println!("{}", s);
    println!("sum {:?}", Duration::from_millis(700) + Duration::from_millis(700));
    println!("diff {:?}", Duration::from_millis(700) - Duration::from_millis(200));
}
"#;
    let (_path, default, mir) = run_both("duration-debug", src);
    // The default configuration renders the modelled
    // value structurally (see the module docs).
    assert_run(
        "duration-debug/default",
        &default,
        0,
        "Duration { secs: 1, nanos: 501000000 }\n\
         Duration { secs: 0, nanos: 42 }\n\
         Duration { secs: 2, nanos: 250000000 }\n\
         Duration { secs: 3600, nanos: 0 }\n\
         Duration { secs: 0, nanos: 1500000 } Duration { secs: 0, nanos: Nanoseconds(0) }\n\
         sum Duration { secs: 1, nanos: 400000000 }\n\
         diff Duration { secs: 0, nanos: 500000000 }\n",
        "",
    );
    let Some(mir) = mir else { return };
    // Under the MIR sysroot the real `Debug` body
    // renders the human form, exactly as natively.
    assert_run(
        "duration-debug/mir",
        &mir,
        0,
        "1.501s\n\
         42ns\n\
         2.25s\n\
         3600s\n\
         1.5ms 0ns\n\
         sum 1.4s\n\
         diff 500ms\n",
        "",
    );
}

#[test]
fn instant_checked_arithmetic() {
    assert_both(
        "instant-checked",
        r#"use std::time::{Duration, Instant};

fn main() {
    let a = Instant::now();
    println!("self-since-zero {}", a.duration_since(a) == Duration::ZERO);
    let b = a.checked_add(Duration::from_millis(1500)).unwrap();
    println!("checked-add-since {}", b.duration_since(a) == Duration::from_millis(1500));
    println!("checked-since-some {}", b.checked_duration_since(a) == Some(Duration::from_millis(1500)));
    println!("checked-since-none {}", a.checked_duration_since(b).is_none());
    println!("sat-since {}", b.saturating_duration_since(a) == Duration::from_millis(1500));
    println!("sat-since-zero {}", a.saturating_duration_since(b) == Duration::ZERO);
    println!("add-max-none {}", a.checked_add(Duration::MAX).is_none());
    println!("sub-max-none {}", a.checked_sub(Duration::MAX).is_none());
    let c = b.checked_sub(Duration::from_millis(1500)).unwrap();
    println!("roundtrip-eq {}", c == a);
    println!("ord {}", a < b && c <= a);
    let e = a.elapsed();
    println!("elapsed-sane {}", e >= Duration::ZERO && e < Duration::from_secs(60));
    let f = Instant::now();
    println!("now-monotonic {}", f >= a && f.duration_since(a) < Duration::from_secs(60));
}
"#,
        0,
        "self-since-zero true\n\
         checked-add-since true\n\
         checked-since-some true\n\
         checked-since-none true\n\
         sat-since true\n\
         sat-since-zero true\n\
         add-max-none true\n\
         sub-max-none true\n\
         roundtrip-eq true\n\
         ord true\n\
         elapsed-sane true\n\
         now-monotonic true\n",
        "",
    );
}

#[test]
fn instant_duration_since_saturates() {
    let src = r#"use std::time::{Duration, Instant};

fn main() {
    let a = Instant::now();
    let b = a.checked_add(Duration::from_secs(1)).unwrap();
    println!("sat {}", a.duration_since(b) == Duration::ZERO);
    println!("done");
}
"#;
    let (guest, default, mir) = run_both("instant-since-sat", src);
    // The default configuration's model still raises
    // the pre-saturation panic (see the module docs);
    // its report carries the stamp of the enclosing
    // `checked_add` call site.
    let stderr = format!(
        "\nthread 'main' (1) panicked at {}:5:51:\n\
         supplied instant is later than self\n\
         note: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
        guest.display()
    );
    assert_run("instant-since-sat/default", &default, 101, "", &stderr);
    let Some(mir) = mir else { return };
    assert_run(
        "instant-since-sat/mir",
        &mir,
        0,
        "sat true\ndone\n",
        "",
    );
}

#[test]
fn instant_elapsed_saturates() {
    let src = r#"use std::time::{Duration, Instant};

fn main() {
    let f = Instant::now().checked_add(Duration::from_secs(3600)).unwrap();
    println!("elapsed-sat {}", f.elapsed() == Duration::ZERO);
    println!("done");
}
"#;
    let (guest, default, mir) = run_both("instant-elapsed-sat", src);
    // The default configuration's model still raises
    // the pre-saturation panic (see the module docs).
    let stderr = format!(
        "\nthread 'main' (1) panicked at {}:4:67:\n\
         supplied instant is later than self\n\
         note: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
        guest.display()
    );
    assert_run("instant-elapsed-sat/default", &default, 101, "", &stderr);
    let Some(mir) = mir else { return };
    // The retired `elapsed` body computes
    // `Instant::now() - *self` through the point-point
    // `Sub` instance the completion now serves, and
    // saturates exactly as natively.
    assert_run(
        "instant-elapsed-sat/mir",
        &mir,
        0,
        "elapsed-sat true\ndone\n",
        "",
    );
}

#[test]
fn instant_operator_composition() {
    assert_both(
        "instant-ops",
        r#"use std::time::{Duration, Instant};

fn main() {
    let a = Instant::now();
    let b = a + Duration::from_millis(250);
    println!("add {}", b.duration_since(a) == Duration::from_millis(250));
    println!("sub {}", b - a == Duration::from_millis(250));
    println!("sub-sat {}", a - b == Duration::ZERO);
    let c = b - Duration::from_millis(250);
    println!("sub-dur {}", c == a);
    let d = a - Duration::from_millis(0);
    println!("sub-zero {}", d == a);
}
"#,
        0,
        "add true\n\
         sub true\n\
         sub-sat true\n\
         sub-dur true\n\
         sub-zero true\n",
        "",
    );
}

#[test]
fn systemtime_checked_arithmetic() {
    let src = r#"use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn main() {
    println!("self-since {}", UNIX_EPOCH.duration_since(UNIX_EPOCH).ok() == Some(Duration::ZERO));
    let t = UNIX_EPOCH.checked_add(Duration::from_secs(3600)).unwrap();
    println!("checked-add-since {}", t.duration_since(UNIX_EPOCH).ok() == Some(Duration::from_secs(3600)));
    println!("add-max-none {}", UNIX_EPOCH.checked_add(Duration::MAX).is_none());
    println!("sub-max-none {}", SystemTime::now().checked_sub(Duration::MAX).is_none());
    match UNIX_EPOCH.checked_sub(Duration::from_secs(1)) {
        Some(pre) => {
            println!("pre-epoch some");
            match pre.duration_since(UNIX_EPOCH) {
                Ok(_) => println!("pre-epoch since ok"),
                Err(e) => println!("pre-epoch since err {}", e.duration() == Duration::from_secs(1)),
            }
            println!("epoch-since-pre {}", UNIX_EPOCH.duration_since(pre).ok() == Some(Duration::from_secs(1)));
            let back = pre.checked_add(Duration::from_secs(1)).unwrap();
            println!("pre-roundtrip {}", back == UNIX_EPOCH);
        }
        None => println!("pre-epoch none"),
    }
    let now = SystemTime::now();
    match now.duration_since(UNIX_EPOCH) {
        Ok(d) => println!("now-since {}", d > Duration::from_secs(1_600_000_000)),
        Err(_) => println!("now-since err"),
    }
    match UNIX_EPOCH.elapsed() {
        Ok(d) => println!("epoch-elapsed {}", d > Duration::from_secs(1_600_000_000)),
        Err(_) => println!("epoch-elapsed err"),
    }
    match now.elapsed() {
        Ok(d) => println!("now-elapsed {}", d < Duration::from_secs(60)),
        Err(_) => println!("now-elapsed err"),
    }
}
"#;
    let (_path, default, mir) = run_both("systime-checked", src);
    // The default configuration's checked-subtraction
    // model admits no pre-epoch result (see the module
    // docs), so its run takes the `None` branch.
    assert_run(
        "systime-checked/default",
        &default,
        0,
        "self-since true\n\
         checked-add-since true\n\
         add-max-none true\n\
         sub-max-none true\n\
         pre-epoch none\n\
         now-since true\n\
         epoch-elapsed true\n\
         now-elapsed true\n",
        "",
    );
    let Some(mir) = mir else { return };
    assert_run(
        "systime-checked/mir",
        &mir,
        0,
        "self-since true\n\
         checked-add-since true\n\
         add-max-none true\n\
         sub-max-none true\n\
         pre-epoch some\n\
         pre-epoch since err true\n\
         epoch-since-pre true\n\
         pre-roundtrip true\n\
         now-since true\n\
         epoch-elapsed true\n\
         now-elapsed true\n",
        "",
    );
}

#[test]
fn systemtime_duration_since_directions() {
    let src = r#"use std::time::{Duration, UNIX_EPOCH};

fn main() {
    let later = UNIX_EPOCH.checked_add(Duration::from_secs(90)).unwrap();
    match UNIX_EPOCH.duration_since(later) {
        Ok(_) => println!("err-dir ok"),
        Err(e) => println!("err-dir {}", e.duration() == Duration::from_secs(90)),
    }
    match later.duration_since(UNIX_EPOCH) {
        Ok(d) => println!("ok-dir {}", d == Duration::from_secs(90)),
        Err(_) => println!("ok-dir err"),
    }
    // A pre-epoch base against a post-epoch argument, both
    // directions through the checked surface.
    let pre = UNIX_EPOCH.checked_sub(Duration::from_secs(30)).unwrap();
    match pre.checked_add(Duration::from_secs(45)) {
        Some(t) => println!("pre-checked-add {}", t.duration_since(UNIX_EPOCH).ok() == Some(Duration::from_secs(15))),
        None => println!("pre-checked-add none"),
    }
    match later.checked_sub(Duration::from_secs(120)) {
        Some(t) => println!("sub-to-pre {}", UNIX_EPOCH.duration_since(t).ok() == Some(Duration::from_secs(30))),
        None => println!("sub-to-pre none"),
    }
}
"#;
    let (guest, default, mir) = run_both("systime-dirs", src);
    // The default configuration stops at the pre-epoch
    // `checked_sub`: the model returns `None` and the
    // guest's `unwrap` reports it (see the module
    // docs).
    let stderr = format!(
        "\nthread 'main' (1) panicked at {}:15:63:\n\
         called `Option::unwrap()` on a `None` value\n\
         note: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
        guest.display()
    );
    assert_run(
        "systime-dirs/default",
        &default,
        101,
        "err-dir true\nok-dir true\n",
        &stderr,
    );
    let Some(mir) = mir else { return };
    assert_run(
        "systime-dirs/mir",
        &mir,
        0,
        "err-dir true\n\
         ok-dir true\n\
         pre-checked-add true\n\
         sub-to-pre true\n",
        "",
    );
}
