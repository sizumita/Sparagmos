//! Owned `IntoIter` enrolment under the MIR sysroot
//! (phase 2, Issue #1163, census family (b)-1, second
//! tranche): the owned by-value iterators the first
//! tranche left stepping on the modelled state machine.
//!
//! `array::IntoIter` is enrolled: under the sysroot its
//! constructor claim is retired (the conversion prefers
//! the collected `IntoIterator::into_iter` body for an
//! array `Self`, and the demand walk collects that body),
//! so the state is the real field layout the constructor
//! body builds -- the element array of `MaybeUninit`
//! slots plus the alive range -- and the steps
//! (`next` / `next_back` / `nth`), `size_hint`, the exact
//! length, the consumers, the views (`as_slice` /
//! `as_mut_slice`) and `Clone` are served by their real
//! bodies over it, through the enrolment tags
//! (`enrolled_source_iterator_tag` in sparagmos-interp,
//! `enrolled_source_iter_ty` in the driver). On the base
//! this lane branched from, the modelled machine stepped
//! that real-layout state and the family's surface
//! stopped: `len` and the consumers misread the state's
//! nested field pair, and `as_slice` stopped on an
//! assignment the modelled range type does not admit.
//!
//! The drop glue needed its own shape dispatch
//! (`DropPlan::ArrayIntoIter`, the pattern of
//! `DropPlan::VecIntoIter`): the owned state's plan
//! (`At(Field(0))` + `Each`) run against the real layout
//! read the state's first field -- the nested
//! [alive range, element array] pair -- as one element,
//! dropped a bogus value derived from the range's start,
//! and dropped none of the elements the iterator still
//! held. The new plan judges the state at run time: the
//! modelled owned state enumerates its tuple as before;
//! the real layout drops exactly the slots inside the
//! alive range (the steps advance the range and leave
//! the yielded slots' bytes in place, so the range, not
//! any per-slot mark, is the authority). The plan change
//! is the one ungated change in this lane, and its
//! modelled branch reproduces the owned plan exactly, so
//! the default configuration is unchanged.
//!
//! Named remainders, each pinned below with its measured
//! blocker:
//!
//! - `vec::IntoIter` is NOT enrolled. Its constructor
//!   encodes a zero-sized element's remaining count in
//!   the end pointer's own address bits
//!   (`(begin as usize + len) as *const T`), and the
//!   collected step bodies judge that pointer pair
//!   through the denominated pointer form, so a
//!   body-served `Vec<()>` iterator reads as empty
//!   (`size_hint` (0, Some(0)), `next` `None`) where the
//!   modelled machine reads the bits directly (see
//!   `vec_into_iter_real_remaining`) and answers
//!   natively. Enrolment is per element type, and
//!   zero-sizedness is not decidable from the type
//!   spelling, so the sized shapes cannot be enrolled
//!   without regressing the zero-sized ones. The
//!   pointer denomination the bodies trip on is the
//!   shared address model, not this family's machinery:
//!   a guest doing the same pointer round trip by hand
//!   shows the same judgement in both configurations.
//!   The whole `vec::IntoIter` surface -- steps,
//!   consumers, adapters, drops, views, collect buffer
//!   reuse -- is native-identical in both configurations
//!   today through the modelled machine, and the guests
//!   below pin exactly that.
//! - `Box<[T; N]>::into_iter` (`BoxedArrayIntoIter`)
//!   stops in both configurations on the base this lane
//!   branched from, inside the modelled `Box` conversion
//!   (the produced state is handed to the `vec::IntoIter`
//!   machine in the default configuration, and the slice
//!   element read misjudges it under the sysroot); it is
//!   unchanged here and pinned below.
//! - `{:?}` of an `array::IntoIter` stops under the
//!   sysroot: the demand walk does not collect
//!   `<std::array::IntoIter<i32> as std::fmt::Debug>::fmt`
//!   (the `vec::IntoIter` instance of the same method is
//!   collected, and runs). The gap is in the `fmt`
//!   family's demand machinery, not in this family's
//!   enrolment; in the default configuration the same
//!   format stops in the structural fmt engine on the
//!   modelled state's shape, as before.
//! - In the default configuration the modelled
//!   `array::IntoIter` surface keeps its measured stops
//!   (`len` / consumers on a field projection, the views
//!   on an assignment), and `collect` from a
//!   `vec::IntoIter` keeps the modelled `SpecFromIter`
//!   capacity reading (3 where the buffer reuse preserves
//!   16); both are pinned below, unchanged.
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour
//! must stay the default one). The default-configuration
//! runs need no sysroot and always run.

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
        "sparagmos-driver-iter-t2-{}-{tag}",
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

/// Run `src` in the default configuration and require
/// the exact exit code and stream contents.
fn assert_default_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(tag, &out, code, stdout, stderr);
}

/// Run `src` under the MIR sysroot and require the exact
/// exit code and stream contents. Skips (returns) when
/// the host has no MIR sysroot.
fn assert_mir_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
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
    assert_run(tag, &out, code, stdout, stderr);
}

fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(&format!("{tag}-default"), src, 0, stdout, "");
    assert_mir_run(&format!("{tag}-mir"), src, 0, stdout, "");
}

/// One configuration's expected outcome for a guest
/// whose behaviour splits by configuration.
enum Expect {
    /// Exit code, exact stdout, exact stderr.
    Exact(i32, &'static str, &'static str),
    /// A conversion stop after printing `stdout`:
    /// exit code 2 and a stderr naming `needle`.
    StopAfter(&'static str, &'static str),
}

fn assert_expect(tag: &str, out: &Output, expect: &Expect) {
    match expect {
        Expect::Exact(code, stdout, stderr) => {
            assert_run(tag, out, *code, stdout, stderr)
        }
        Expect::StopAfter(stdout, needle) => {
            assert_eq!(
                out.status.code(),
                Some(2),
                "guest {tag} exited wrong: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                *stdout,
                "guest {tag} printed the wrong stdout"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "guest {tag} stderr lacks {needle:?}: {stderr}"
            );
        }
    }
}

/// Run `src` in both configurations and require a
/// per-configuration outcome. The MIR side skips when
/// the host has no MIR sysroot.
fn assert_split(tag: &str, src: &str, default: &Expect, mir: &Expect) {
    let dir = temp_dir(&format!("{tag}-default"));
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_expect(&format!("{tag}/default"), &out, default);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(&format!("{tag}-mir"));
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_expect(&format!("{tag}/mir"), &out, mir);
}

const ARRAY_CONSUMERS_GUEST: &str = r##"fn main() {
    let it = [10, 20, 30].into_iter();
    println!("hint {:?}", it.size_hint());
    println!("len {}", it.len());
    println!("count {}", [1, 2, 3, 4].into_iter().count());
    let mut it2 = [1, 2, 3, 4, 5].into_iter();
    println!("nth {:?}", it2.nth(2));
    println!("len2 {}", it2.len());
    println!("fold {}", [1, 2, 3].into_iter().fold(0, |a, x| a + x));
    let mut seen = Vec::new();
    [7, 8].into_iter().for_each(|x| seen.push(x));
    println!("each {:?}", seen);
    println!("last {:?}", [9].into_iter().last());
    println!("rev {:?}", [1, 2, 3].into_iter().rev().collect::<Vec<_>>());
}
"##;

const ARRAY_CONSUMERS_OUT: &str = r##"hint (3, Some(3))
len 3
count 4
nth Some(3)
len2 2
fold 6
each [7, 8]
last Some(9)
rev [3, 2, 1]
"##;

#[test]
fn array_steps_and_consumers_run_body_served_under_mir() {
    assert_split(
        "array-consumers",
        ARRAY_CONSUMERS_GUEST,
        &Expect::StopAfter("hint (3, Some(3))\n", "type mismatch in field projection"),
        &Expect::Exact(0, ARRAY_CONSUMERS_OUT, ""),
    );
}

const ARRAY_VIEWS_GUEST: &str = r##"fn main() {
    let it = [7, 8, 9].into_iter();
    println!("slice {:?}", it.as_slice());
    let mut it2 = [1, 2, 3, 4].into_iter();
    it2.next();
    it2.next_back();
    println!("slice2 {:?}", it2.as_slice());
    it2.as_mut_slice()[0] = 42;
    println!("slice3 {:?}", it2.as_slice());
    println!("clone {:?}", [5, 6].into_iter().clone().collect::<Vec<_>>());
    let mut it3 = [String::from("a"), String::from("b"), String::from("c")].into_iter();
    println!("s-first {:?}", it3.next());
    println!("s-rest {:?}", it3.collect::<Vec<_>>());
}
"##;

const ARRAY_VIEWS_OUT: &str = r##"slice [7, 8, 9]
slice2 [2, 3]
slice3 [42, 3]
clone [5, 6]
s-first Some("a")
s-rest ["b", "c"]
"##;

#[test]
fn array_views_run_body_served_under_mir() {
    assert_split(
        "array-views",
        ARRAY_VIEWS_GUEST,
        &Expect::StopAfter("", "type mismatch in assignment"),
        &Expect::Exact(0, ARRAY_VIEWS_OUT, ""),
    );
}

const ARRAY_DROPS_GUEST: &str = r##"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct D(u32);
impl Drop for D {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
        println!("drop {}", self.0);
    }
}
fn n() -> usize { DROPS.load(Ordering::SeqCst) }
fn main() {
    let it = [D(1), D(2), D(3)].into_iter();
    drop(it);
    println!("full total={}", n());
    let mut it = [D(4), D(5), D(6)].into_iter();
    let x = it.next().unwrap();
    println!("got {}", x.0);
    drop(x);
    println!("mid total={}", n());
    drop(it);
    println!("after-front total={}", n());
    let mut it = [D(7), D(8), D(9)].into_iter();
    let y = it.next_back().unwrap();
    drop(y);
    drop(it);
    println!("after-back total={}", n());
    let mut it = [D(10), D(11), D(12)].into_iter();
    let z = it.nth(1).unwrap();
    drop(z);
    drop(it);
    println!("after-nth total={}", n());
}
"##;

const ARRAY_DROPS_OUT: &str = r##"drop 1
drop 2
drop 3
full total=3
got 4
drop 4
mid total=4
drop 5
drop 6
after-front total=6
drop 9
drop 7
drop 8
after-back total=9
drop 10
drop 11
drop 12
after-nth total=12
"##;

#[test]
fn array_drops_follow_the_alive_range_in_both_configurations() {
    assert_both("array-drops", ARRAY_DROPS_GUEST, ARRAY_DROPS_OUT);
}

const ARRAY_DEBUG_GUEST: &str = r##"fn main() {
    println!("debug {:?}", [1, 2, 3].into_iter());
}
"##;

#[test]
fn array_debug_fmt_body_is_not_demanded_under_mir() {
    assert_split(
        "array-debug",
        ARRAY_DEBUG_GUEST,
        &Expect::StopAfter("", "type mismatch in Debug formatting"),
        &Expect::StopAfter(
            "debug ",
            "unknown function `<std::array::IntoIter<i32> as std::fmt::Debug>::fmt`",
        ),
    );
}

const VEC_STEPS_GUEST: &str = r##"fn main() {
    let v = vec![10, 20, 30, 40, 50];
    let mut it = v.into_iter();
    println!("hint0 {:?}", it.size_hint());
    println!("len0 {}", it.len());
    println!("next {:?}", it.next());
    println!("back {:?}", it.next_back());
    println!("nth {:?}", it.nth(1));
    println!("hint1 {:?}", it.size_hint());
    println!("rest {:?}", it.collect::<Vec<_>>());
    println!("count {}", vec![1, 2, 3].into_iter().count());
    println!("fold {}", vec![1, 2, 3, 4].into_iter().fold(0, |a, x| a + x));
    let mut seen = Vec::new();
    vec![5, 6, 7].into_iter().for_each(|x| seen.push(x * 2));
    println!("each {:?}", seen);
    let mut rev = vec![1, 2, 3].into_iter().rev();
    println!("rev {:?} {:?} {:?}", rev.next(), rev.next(), rev.next());
    println!("sum {}", vec![1, 2, 3].into_iter().sum::<i32>());
    println!("last {:?}", vec![9, 8, 7].into_iter().last());
}
"##;

const VEC_STEPS_OUT: &str = r##"hint0 (5, Some(5))
len0 5
next Some(10)
back Some(50)
nth Some(30)
hint1 (1, Some(1))
rest [40]
count 3
fold 10
each [10, 12, 14]
rev Some(3) Some(2) Some(1)
sum 6
last Some(7)
"##;

#[test]
fn vec_steps_and_consumers_stay_modelled() {
    assert_both("vec-steps", VEC_STEPS_GUEST, VEC_STEPS_OUT);
}

const VEC_DROPS_GUEST: &str = r##"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct D(u32);
impl Drop for D {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
        println!("drop {}", self.0);
    }
}
fn main() {
    let v = vec![D(1), D(2), D(3), D(4), D(5)];
    let mut it = v.into_iter();
    let a = it.next().unwrap();
    println!("got {}", a.0);
    drop(a);
    let b = it.next_back().unwrap();
    println!("gotb {}", b.0);
    drop(b);
    println!("before_it_drop drops={}", DROPS.load(Ordering::SeqCst));
    drop(it);
    println!("after_it_drop drops={}", DROPS.load(Ordering::SeqCst));
}
"##;

const VEC_DROPS_OUT: &str = r##"got 1
drop 1
gotb 5
drop 5
before_it_drop drops=2
drop 2
drop 3
drop 4
after_it_drop drops=5
"##;

#[test]
fn vec_drops_stay_modelled() {
    assert_both("vec-drops", VEC_DROPS_GUEST, VEC_DROPS_OUT);
}

const VEC_ADAPTERS_GUEST: &str = r##"fn main() {
    let m: Vec<_> = vec![1, 2, 3, 4, 5].into_iter().map(|x| x * 10).collect();
    println!("map {:?}", m);
    let f: Vec<_> = vec![1, 2, 3, 4, 5].into_iter().filter(|x| x % 2 == 1).collect();
    println!("filter {:?}", f);
    let e: Vec<_> = vec!["a", "b"].into_iter().enumerate().map(|(i, s)| (i, s.len())).collect();
    println!("enum {:?}", e);
    let z: Vec<_> = vec![1, 2].into_iter().zip(vec![3, 4].into_iter()).collect();
    println!("zip {:?}", z);
    let c: Vec<_> = vec![1, 2].into_iter().chain(vec![3].into_iter()).collect();
    println!("chain {:?}", c);
    println!("skip {:?}", vec![1, 2, 3, 4].into_iter().skip(2).collect::<Vec<_>>());
    println!("take {:?}", vec![1, 2, 3, 4].into_iter().take(2).collect::<Vec<_>>());
    println!("step-sum {}", vec![1, 2, 3].into_iter().map(|x| x + 1).sum::<i32>());
    let mut mf = vec![1, 2, 3, 4].into_iter().filter(|x| x % 2 == 0);
    println!("mf-next {:?}", mf.next());
    println!("mf-rest {:?}", mf.collect::<Vec<_>>());
}
"##;

const VEC_ADAPTERS_OUT: &str = r##"map [10, 20, 30, 40, 50]
filter [1, 3, 5]
enum [(0, 1), (1, 1)]
zip [(1, 3), (2, 4)]
chain [1, 2, 3]
skip [3, 4]
take [1, 2]
step-sum 9
mf-next Some(2)
mf-rest [4]
"##;

#[test]
fn vec_adapters_over_the_modelled_state() {
    assert_both("vec-adapters", VEC_ADAPTERS_GUEST, VEC_ADAPTERS_OUT);
}

/// The zero-sized `vec::IntoIter` pin: the modelled
/// machine serves these natively in both configurations,
/// and they are exactly the shapes body-serving breaks
/// (the constructor encodes the count in the end
/// pointer's address bits, which the collected bodies
/// judge through the denominated pointer form). See the
/// module docs.
const VEC_ZST_GUEST: &str = r##"fn main() {
    let v: Vec<()> = vec![(), (), (), ()];
    let mut it = v.into_iter();
    println!("hint {:?}", it.size_hint());
    println!("len {}", it.len());
    println!("n0 {:?}", it.next());
    println!("n1 {:?}", it.next_back());
    println!("count-rest {}", it.count());
    let v2: Vec<()> = vec![(); 7];
    println!("collect-len {}", v2.into_iter().collect::<Vec<_>>().len());
    struct Z;
    let v3 = vec![Z, Z, Z];
    println!("z3 {}", v3.into_iter().count());
}
"##;

const VEC_ZST_OUT: &str = r##"hint (4, Some(4))
len 4
n0 Some(())
n1 Some(())
count-rest 2
collect-len 7
z3 3
"##;

#[test]
fn vec_zst_stays_modelled() {
    assert_both("vec-zst", VEC_ZST_GUEST, VEC_ZST_OUT);
}

const VEC_VIEWS_GUEST: &str = r##"fn main() {
    let mut it = vec![1, 2, 3, 4].into_iter();
    println!("slice0 {:?}", it.as_slice());
    it.next();
    println!("slice1 {:?}", it.as_slice());
    it.next_back();
    println!("slice2 {:?}", it.as_slice());
    let mut it2 = vec![1, 2, 3].into_iter();
    it2.as_mut_slice()[0] = 99;
    println!("mut-view {:?}", it2.collect::<Vec<_>>());
    let it3 = vec![String::from("a"), String::from("b")].into_iter();
    println!("clone-len {:?}", it3.clone().collect::<Vec<_>>());
    println!("debug {:?}", vec![1, 2, 3].into_iter());
    let mut it4 = vec![1, 2, 3].into_iter();
    it4.next();
    println!("debug2 {:?}", it4);
}
"##;

const VEC_VIEWS_OUT: &str = r##"slice0 [1, 2, 3, 4]
slice1 [2, 3, 4]
slice2 [2, 3]
mut-view [99, 2, 3]
clone-len ["a", "b"]
debug IntoIter([1, 2, 3])
debug2 IntoIter([2, 3])
"##;

#[test]
fn vec_views_run_under_mir_only() {
    assert_split(
        "vec-views",
        VEC_VIEWS_GUEST,
        &Expect::StopAfter("", "read of uninitialized place"),
        &Expect::Exact(0, VEC_VIEWS_OUT, ""),
    );
}

const VEC_REUSE_GUEST: &str = r##"use std::iter::FromIterator;
fn main() {
    let mut v = Vec::with_capacity(16);
    v.extend([1, 2, 3]);
    let out = v.into_iter().collect::<Vec<_>>();
    println!("reuse-cap {} len {}", out.capacity(), out.len());
    let mut v2 = Vec::with_capacity(16);
    v2.extend([1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let mut it = v2.into_iter();
    it.next(); it.next(); it.next();
    let out2 = it.collect::<Vec<_>>();
    println!("reuse2-cap {} vals {:?}", out2.capacity(), out2);
    let out3: Vec<i32> = Vec::from_iter([5, 6, 7].into_iter());
    println!("from-iter {:?}", out3);
    let out4: Vec<String> = vec![String::from("a")].into_iter().collect();
    println!("reuse-str {:?}", out4);
}
"##;

const VEC_REUSE_MIR_OUT: &str = r##"reuse-cap 16 len 3
reuse2-cap 6 vals [4, 5, 6, 7, 8, 9]
from-iter [5, 6, 7]
reuse-str ["a"]
"##;

const VEC_REUSE_DEFAULT_OUT: &str = r##"reuse-cap 3 len 3
reuse2-cap 6 vals [4, 5, 6, 7, 8, 9]
from-iter [5, 6, 7]
reuse-str ["a"]
"##;

#[test]
fn vec_collect_reuse_capacity_splits_by_configuration() {
    assert_split(
        "vec-reuse",
        VEC_REUSE_GUEST,
        &Expect::Exact(0, VEC_REUSE_DEFAULT_OUT, ""),
        &Expect::Exact(0, VEC_REUSE_MIR_OUT, ""),
    );
}

const BOXED_ARRAY_GUEST: &str = r##"fn main() {
    let b: Box<[i32; 3]> = Box::new([1, 2, 3]);
    let mut it = b.into_iter();
    println!("n0 {:?}", it.next());
    println!("len {}", it.len());
    println!("rest {:?}", it.collect::<Vec<_>>());
    let b2: Box<[String; 2]> = Box::new([String::from("x"), String::from("y")]);
    println!("strs {:?}", b2.into_iter().collect::<Vec<_>>());
}
"##;

#[test]
fn boxed_array_into_iter_stays_modelled_and_stops() {
    assert_split(
        "boxed-array",
        BOXED_ARRAY_GUEST,
        &Expect::StopAfter("n0 Some(1)\n", "expected [items, next index]"),
        &Expect::StopAfter(
            "n0 Some(1)\nlen 2\n",
            "expected [items, next index]",
        ),
    );
}
