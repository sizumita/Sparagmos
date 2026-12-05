//! In-place collect under the MIR sysroot: the real body
//! chain behind std's collect specializations runs end to
//! end, and the allocation reuse it performs — observable
//! through the collected vector's `capacity()` — matches
//! the native results exactly.
//!
//! A `collect::<Vec<_>>()` whose source is in-place
//! collectible (a vector's own by-value iterator under
//! `Map` / `Filter` / `Chain` / `Take` adapters) resolves
//! in std to the `SpecFromIter` specialization in
//! `alloc::vec::in_place_collect`, whose body selects
//! between `from_iter_in_place` and the nested entry
//! through a const-evaluated function pointer. Three
//! separate pre-emptions kept that chain on the builtin
//! model, whose drain builds a fresh vector:
//!
//! * Demand: the constant-function pass converted the
//!   entry's body, but the reach walk never walked it, so
//!   the callees only that body names (`SourceIter::
//!   as_inner`, `SpecInPlaceCollect::collect_in_place`,
//!   the shrink/drop machinery) were never collected. The
//!   walk now feeds constant-function bodies like every
//!   other pass's bodies — under this configuration only,
//!   since the default configuration serves these entries
//!   from the model by design and never executes them.
//! * Conversion of the function-pointer call: the value
//!   terminator for the two specialization entries
//!   converted the call to the shared builtin
//!   unconditionally. Under this configuration a collected
//!   body outranks the model, exactly as for the entries'
//!   direct calls; a body that failed conversion keeps
//!   the model.
//! * The consumer pre-emption for the plain identity
//!   shape: std's dedicated `SpecFromIter<T, IntoIter<T>>
//!   for Vec<T>` impl (the `Vec::from_parts` short
//!   circuit) is discovered only by resolving the
//!   `SpecFromIter` call inside a demanded `FromIterator`
//!   instance body, and the consumer judgements skipped
//!   the instance body — and pre-empted the collected
//!   one — for a modelled source. For exactly the
//!   (`Vec` target, `vec::IntoIter` source) pair under
//!   this configuration, the demand collects the instance
//!   body and both conversion judgements stand down.
//!
//! One leaf the real chain reads had to become exact
//! first: the nested entry's `TrustedLen` impl reads
//! `size_hint`'s upper bound as an exact capacity and
//! panics with `capacity overflow` when it is `None`, and
//! the builtin `size_hint` model had no `Enumerate` or
//! `Take` composition — it answered the trait default
//! `(0, None)` in both configurations. Both compositions
//! now follow std's own formulas (`Enumerate` forwards
//! its inner iterator's pair unchanged; `Take` clamps to
//! its remaining count), so the hints are native-exact in
//! both configurations and the `Enumerate` collect —
//! whose specialization selects the nested entry — runs
//! its real body under this configuration.
//!
//! The default configuration keeps the model for every
//! shape above except the `size_hint` compositions (the
//! model is shared): the default expectations below pin
//! the modelled capacities exactly as before.
//!
//! Two battery shapes are asserted for the MIR
//! configuration only, for reasons outside this family:
//! `String::capacity` is not served by the default
//! configuration's abstract string model at all (the
//! guest stops there, as on the base commit), and the
//! nested-collect guest's default run stops in a frame
//! reference read that is likewise unchanged from the
//! base commit.
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour
//! must stay the default one). The default-configuration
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
        "sparagmos-driver-collect-in-place-{}-{tag}",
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

/// Run `src` in both configurations and require the exact
/// exit code and stream contents per configuration;
/// `stderr` names the guest file with the placeholder
/// `{path}`.
fn assert_configs(
    tag: &str,
    src: &str,
    code: i32,
    mir_stdout: &str,
    default_stdout: &str,
    stderr: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = stderr.replace("{path}", &guest.display().to_string());
    let out = run_driver(&guest, &[], &[]);
    assert_run(&format!("{tag}/default"), &out, code, default_stdout, &stderr);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, code, mir_stdout, &stderr);
}

/// Run `src` under the MIR sysroot only and require the
/// exact exit code and stream contents. Skips (returns)
/// when the host has no MIR sysroot.
fn assert_mir_only(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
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

/// The identity shape: a plain by-value collect of a
/// vector into a vector. Std's dedicated specialization
/// returns the source allocation itself through
/// `Vec::from_parts`, so the source's capacity (64, of
/// which 10 are used) survives the collect.
const IDENTITY_GUEST: &str = r#"fn main() {
    let mut v: Vec<i32> = Vec::with_capacity(64);
    v.extend(0..10);
    println!("src cap={} len={}", v.capacity(), v.len());
    let v2: Vec<i32> = v.into_iter().collect();
    println!("id cap={} len={} sum={}", v2.capacity(), v2.len(), v2.iter().sum::<i32>());
    println!("done");
}
"#;

#[test]
fn identity_collect_reuses_allocation() {
    assert_configs(
        "identity",
        IDENTITY_GUEST,
        0,
        "src cap=64 len=10\nid cap=64 len=10 sum=45\ndone\n",
        "src cap=64 len=10\nid cap=10 len=10 sum=45\ndone\n",
        "",
    );
}

/// The adapter shapes over a vector source: `Map` with a
/// same-size item type and with a wider one (whose
/// specialization selects the nested entry instead),
/// `Filter`, and `Chain`. The in-place entry reuses the
/// source allocation (capacity 64) for the same-size
/// shapes; the wider map's nested entry reserves the
/// exact size hint (10).
const ADAPTERS_GUEST: &str = r#"fn main() {
    let mut w: Vec<i32> = Vec::with_capacity(64);
    w.extend(0..10);
    let w2: Vec<i64> = w.into_iter().map(|x| x as i64 * 2).collect();
    println!("map64 cap={} len={} sum={}", w2.capacity(), w2.len(), w2.iter().sum::<i64>());
    let mut u: Vec<i32> = Vec::with_capacity(64);
    u.extend(0..10);
    let u2: Vec<i32> = u.into_iter().map(|x| x + 1).collect();
    println!("map32 cap={} len={} sum={}", u2.capacity(), u2.len(), u2.iter().sum::<i32>());
    let mut f: Vec<i32> = Vec::with_capacity(64);
    f.extend(0..20);
    let f2: Vec<i32> = f.into_iter().filter(|x| x % 2 == 0).collect();
    println!("filter cap={} len={} sum={}", f2.capacity(), f2.len(), f2.iter().sum::<i32>());
    let a: Vec<i32> = vec![1, 2, 3];
    let b: Vec<i32> = vec![4, 5];
    let c: Vec<i32> = a.into_iter().chain(b.into_iter()).collect();
    println!("chain cap={} len={} sum={}", c.capacity(), c.len(), c.iter().sum::<i32>());
    println!("done");
}
"#;

#[test]
fn adapter_collects_reuse_allocation() {
    assert_configs(
        "adapters",
        ADAPTERS_GUEST,
        0,
        "map64 cap=10 len=10 sum=90\nmap32 cap=64 len=10 sum=55\nfilter cap=64 len=10 sum=90\nchain cap=5 len=5 sum=15\ndone\n",
        "map64 cap=10 len=10 sum=90\nmap32 cap=10 len=10 sum=55\nfilter cap=10 len=10 sum=90\nchain cap=5 len=5 sum=15\ndone\n",
        "",
    );
}

/// The `Enumerate` shape: the item layout differs from
/// the source's, so the specialization's const-selected
/// pointer names the nested entry; its `TrustedLen` body
/// reads the source's `size_hint` upper bound as the
/// exact capacity. Both item widths take that route.
const ENUMERATE_GUEST: &str = r#"fn main() {
    let e: Vec<(usize, i32)> = vec![10, 20, 30].into_iter().enumerate().collect();
    println!("enum cap={} len={} first={:?}", e.capacity(), e.len(), e[0]);
    let e2: Vec<(usize, i64)> = vec![10, 20, 30].into_iter().map(|x| x as i64).enumerate().collect();
    println!("enum2 cap={} len={} first={:?}", e2.capacity(), e2.len(), e2[0]);
    println!("done");
}
"#;

#[test]
fn enumerate_collect_uses_nested_entry() {
    assert_configs(
        "enumerate",
        ENUMERATE_GUEST,
        0,
        "enum cap=3 len=3 first=(0, 10)\nenum2 cap=3 len=3 first=(0, 10)\ndone\n",
        "enum cap=3 len=3 first=(0, 10)\nenum2 cap=3 len=3 first=(0, 10)\ndone\n",
        "",
    );
}

/// The `Take` shape: an in-place-collectible adapter
/// that yields a prefix of its source; the collected
/// vector keeps the source allocation (capacity 4) with
/// length 2. The `Enumerate` collect beside it is the
/// nested-entry shape of the previous test.
const TAKE_GUEST: &str = r#"fn main() {
    let t: Vec<i32> = vec![1, 2, 3, 4].into_iter().take(2).collect();
    println!("take collect: {:?} cap={}", t, t.capacity());
    let e: Vec<(usize, i32)> = vec![7, 8, 9].into_iter().enumerate().collect();
    println!("enum collect: {:?} cap={}", e, e.capacity());
    println!("done");
}
"#;

#[test]
fn take_collect_reuses_allocation() {
    assert_configs(
        "take",
        TAKE_GUEST,
        0,
        "take collect: [1, 2] cap=4\nenum collect: [(0, 7), (1, 8), (2, 9)] cap=3\ndone\n",
        "take collect: [1, 2] cap=2\nenum collect: [(0, 7), (1, 8), (2, 9)] cap=3\ndone\n",
        "",
    );
}

/// The advanced-iterator shapes of the dedicated
/// identity specialization: an unadvanced prefix was
/// consumed, so the body compares the remainder against
/// half the capacity — at or above, it slides the
/// remainder to the front and reuses the allocation
/// (capacity 40 kept); below, it delegates to
/// `spec_extend` and the result is a fresh vector of the
/// exact remainder capacity.
const ADVANCED_GUEST: &str = r#"fn main() {
    let v: Vec<i32> = (0..40).collect();
    let mut it = v.into_iter();
    for _ in 0..10 { it.next(); }
    let r: Vec<i32> = it.collect();
    println!("slide cap={} len={} first={} last={}", r.capacity(), r.len(), r[0], r[29]);
    let mut v2: Vec<i32> = Vec::with_capacity(64);
    v2.extend(0..40);
    let mut it2 = v2.into_iter();
    for _ in 0..10 { it2.next(); }
    let r2: Vec<i32> = it2.collect();
    println!("half cap={} len={} first={}", r2.capacity(), r2.len(), r2[0]);
    let mut v3: Vec<i32> = Vec::with_capacity(64);
    v3.extend(0..40);
    let mut it3 = v3.into_iter();
    for _ in 0..30 { it3.next(); }
    let r3: Vec<i32> = it3.collect();
    println!("less cap={} len={} first={}", r3.capacity(), r3.len(), r3[0]);
    println!("done");
}
"#;

#[test]
fn advanced_into_iter_collect() {
    assert_configs(
        "advanced",
        ADVANCED_GUEST,
        0,
        "slide cap=40 len=30 first=10 last=39\nhalf cap=30 len=30 first=10\nless cap=10 len=10 first=30\ndone\n",
        "slide cap=30 len=30 first=10 last=39\nhalf cap=30 len=30 first=10\nless cap=10 len=10 first=30\ndone\n",
        "",
    );
}

/// The `size_hint` compositions themselves, read
/// directly: every adapter over the same source reports
/// std's exact pair. These are the values the nested
/// entry's `TrustedLen` body consumes; the `Enumerate`
/// and `Take` pairs are exact in both configurations
/// (the shared model gained both compositions).
const SIZE_HINT_GUEST: &str = r#"fn main() {
    let v = vec![10, 20, 30, 40];
    println!("intoiter hint={:?}", v.clone().into_iter().size_hint());
    println!("map hint={:?}", v.clone().into_iter().map(|x| x + 1).size_hint());
    println!("filter hint={:?}", v.clone().into_iter().filter(|x| *x > 15).size_hint());
    println!("chain hint={:?}", v.clone().into_iter().chain(vec![50].into_iter()).size_hint());
    println!("enum hint={:?}", v.clone().into_iter().enumerate().size_hint());
    println!("skip hint={:?}", v.clone().into_iter().skip(1).size_hint());
    println!("take hint={:?}", v.into_iter().take(2).size_hint());
    println!("done");
}
"#;

#[test]
fn adapter_size_hint_compositions() {
    assert_configs(
        "sizehint",
        SIZE_HINT_GUEST,
        0,
        "intoiter hint=(4, Some(4))\nmap hint=(4, Some(4))\nfilter hint=(0, Some(4))\nchain hint=(5, Some(5))\nenum hint=(4, Some(4))\nskip hint=(3, Some(3))\ntake hint=(2, Some(2))\ndone\n",
        "intoiter hint=(4, Some(4))\nmap hint=(4, Some(4))\nfilter hint=(0, Some(4))\nchain hint=(5, Some(5))\nenum hint=(4, Some(4))\nskip hint=(3, Some(3))\ntake hint=(2, Some(2))\ndone\n",
        "",
    );
}

/// Collect into `String` (from `&str` items, whose
/// capacity the real bodies track) and into a boxed
/// slice (through a `Map` source). MIR configuration
/// only: the default configuration's abstract string
/// model does not serve `String::capacity` at all.
const STRING_BOXED_GUEST: &str = r#"fn main() {
    let s: String = "hello".chars().collect();
    println!("str-chars {}", s);
    let parts = vec!["ab", "cd", "ef"];
    let s2: String = parts.iter().map(|p| &p[..]).collect();
    println!("str-parts {} cap={}", s2, s2.capacity());
    let b: Box<[i32]> = vec![1, 2, 3].into_iter().map(|x| x * 3).collect();
    println!("boxed {:?} len={}", b, b.len());
    println!("done");
}
"#;

#[test]
fn string_and_boxed_collects() {
    assert_mir_only(
        "stringboxed",
        STRING_BOXED_GUEST,
        0,
        "str-chars hello\nstr-parts abcdef cap=8\nboxed [3, 6, 9] len=3\ndone\n",
        "",
    );
}

/// Collect into a `VecDeque`, a nested collect whose
/// inner collects are themselves in-place shapes, and a
/// direct `FromIterator::from_iter` call. MIR
/// configuration only: the default configuration's run
/// of this guest stops in a frame reference read, as on
/// the base commit.
const DEQUE_NESTED_GUEST: &str = r#"use std::collections::VecDeque;
fn main() {
    let d: VecDeque<i32> = vec![1, 2, 3, 4].into_iter().filter(|x| x % 2 == 0).collect();
    println!("deque {:?} cap={}", d, d.capacity());
    let nested: Vec<Vec<i32>> = vec![vec![1, 2], vec![3]].into_iter().map(|inner| inner.into_iter().map(|x| x + 10).collect()).collect();
    println!("nested {:?} caps={:?}", nested, nested.iter().map(|v| v.capacity()).collect::<Vec<_>>());
    let f: Vec<i32> = std::iter::FromIterator::from_iter(vec![5, 6, 7].into_iter().map(|x| x + 1));
    println!("fromiter {:?} cap={}", f, f.capacity());
    println!("done");
}
"#;

#[test]
fn deque_nested_and_from_iter_collects() {
    assert_mir_only(
        "dequenested",
        DEQUE_NESTED_GUEST,
        0,
        "deque [2, 4] cap=4\nnested [[11, 12], [13]] caps=[2, 1]\nfromiter [6, 7, 8] cap=3\ndone\n",
        "",
    );
}

/// A panicking adapter closure mid-collect: the panic
/// unwinds through the in-place body chain, dropping the
/// partially written destination elements and the
/// source's remaining elements exactly as natively —
/// 4 mapped items written and dropped, the item in
/// flight dropped, and the 5 unvisited source items
/// dropped with the source iterator: 14 drops in total.
/// The default configuration's modelled drain accounts
/// only the source side (5).
const PANIC_GUEST: &str = r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
#[derive(Debug)]
struct Counted(i32);
impl Drop for Counted { fn drop(&mut self) { DROPS.fetch_add(1, Ordering::SeqCst); } }
fn main() {
    let src: Vec<Counted> = (0..10).map(Counted).collect();
    let r = std::panic::catch_unwind(|| {
        let _out: Vec<Counted> = src.into_iter().map(|c| {
            if c.0 == 4 { panic!("boom"); }
            Counted(c.0 * 2)
        }).collect();
    });
    println!("caught={} drops={}", r.is_err(), DROPS.load(Ordering::SeqCst));
}
"#;

#[test]
fn panicking_adapter_closure_partial_state() {
    assert_configs(
        "panicclosure",
        PANIC_GUEST,
        0,
        "caught=true drops=14\n",
        "caught=true drops=5\n",
        "\nthread 'main' (1) panicked at {path}:10:27:\nboom\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n",
    );
}
