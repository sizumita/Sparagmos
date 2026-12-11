//! The (b)-1 iterator remainder under the MIR
//! sysroot (phase 2, Issue #1163): the driving
//! consumers retire, the step / hint / constructor
//! kinds stay claimed (they retire in the
//! ZST end-pointer formation lane; see
//! `driver_zstform_retire`), and the shared judgement
//! that unblocks the collect chain -- the
//! bracket-form impl-instance keys -- is pinned
//! with them.
//!
//! Retired here (see `mir_std_iter_kind` in
//! `sparagmos-interp`): `IteratorCount`,
//! `IteratorNth`, `IteratorFold`,
//! `IteratorTryFold`, `IteratorForEach`,
//! `IteratorCollect` and `FromIteratorFromIter`.
//! Their real bodies only drive the step and hint
//! claims over the receiver state, so every state
//! form the modelled constructors build is
//! consumed exactly as the modelled drivers
//! consumed it: the battery pins the consumers
//! over ranges, slice iterators, sized
//! `vec::IntoIter`, array iterators and a
//! guest-defined iterator, and the collect /
//! `from_iter` surface over the served targets,
//! in both configurations at the native output.
//!
//! The enabling shared judgement is in the impl
//! scan: std's impl instances are keyed
//! `Trait::method [<Self as Trait>::method]`, and
//! `parse_impl_key` (both copies) now reads that
//! bracket form, the `#DefId(..)` suffix is
//! stripped only at the end of a key (a
//! `{closure#0}` inside a key survives), and the
//! scans dedupe candidates by impl spelling (one
//! DefId reached under its plain and bracket
//! names is one candidate, not an ambiguity).
//! The measured effect is the `str` iterator
//! surface under the MIR sysroot: the modelled
//! machine's body-step fallback now finds the
//! `CharIndices` step body the adapter bodies
//! demand, so the whole `str_iters` guest runs
//! body-served there. In the default
//! configuration the same guest still stops at
//! the modelled `CharIndices` step, exactly as
//! on the base -- the split is pinned.
//!
//! Retired in the following lane, with the
//! guard pins below kept:
//!
//! - `IntoIter`, `IteratorNext`,
//!   `IteratorNextBack`, `IteratorSizeHint` and
//!   `IteratorLen`: over a zero-sized element
//!   type, std's `vec::IntoIter` encoding carries
//!   the remaining count in the end pointer's
//!   address (a `wrapping_byte_add` over the
//!   dangling buffer pointer), while the model's
//!   state forms spelled that position as an
//!   element index over the zero-sized root,
//!   whose address prices at the root's base --
//!   the real step and hint bodies then read an
//!   empty range (measured: hint (0, Some(0)),
//!   next None over `vec![(); 4]`). The ZST
//!   end-pointer formation lane carries the
//!   displacement as a byte offset over the
//!   storage-less root (see
//!   `driver_zstform_retire`), and the five kinds
//!   retire there. The battery pins the minimal
//!   shape at its native-identical output in
//!   both configurations as the guard for that
//!   retirement, and the wider ZST guest at its
//!   measured split, which stands unchanged: the
//!   partially-consumed drop meets a body-built
//!   state the modelled drop plan declines --
//!   pre-existing on the base, identical before
//!   and after that lane.
//! - The `Fuse` enrolment: `into_iter` over a
//!   `Fuse` adapter has no modelled constructor
//!   arm, and its blanket body can only serve
//!   once `IntoIter` retires. Pinned at the
//!   measured stop in both configurations.
//! - The bare `CharIndices` collect: the step
//!   body is never demanded by that program
//!   shape (the direct claims pre-empt the
//!   demand), so the modelled machine's fallback
//!   finds no body -- the value-demand gap
//!   family, the same family as the
//!   `array::IntoIter` `Debug` demand gap.
//!   Pinned at the measured stop in both
//!   configurations.
//! - Collect into `LinkedList`: a target-side
//!   gate in the modelled collect, a separate
//!   mechanism from this family. Pinned at the
//!   measured stop in both configurations.
//!
//! Every expectation below is the native
//! compiler's own output for the same guest
//! unless a limit above says otherwise. The MIR
//! sysroot is a host artifact, not a repo one:
//! the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it
//! is absent (CI has none, and its behaviour
//! must stay the default one). The
//! default-configuration tests need no sysroot
//! and always run.

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-iter2-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(src: &Path, cwd: &Path, extra: &[&str]) -> Output {
    Command::new(driver_bin())
        .arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("failed to run sparagmos-driver")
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

/// One configuration's expected outcome for a guest
/// whose behaviour splits by configuration.
enum Expect {
    /// Exit code, exact stdout, exact stderr.
    Exact(i32, &'static str, &'static str),
    /// A runtime stop after printing `stdout`:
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

fn write_guest(tag: &str, src: &str) -> (PathBuf, PathBuf) {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    (guest, work)
}

/// Write `src` as the guest in a fresh work directory
/// and require the exact exit code and stream
/// contents in both configurations.
fn assert_both(tag: &str, src: &str, code: i32, stdout: &'static str, stderr: &'static str) {
    assert_split(
        tag,
        src,
        &Expect::Exact(code, stdout, stderr),
        &Expect::Exact(code, stdout, stderr),
    );
}

/// Run `src` in both configurations and require a
/// per-configuration outcome.
fn assert_split(tag: &str, src: &str, default: &Expect, mir: &Expect) {
    let (guest, work) = write_guest(tag, src);
    let out = run_driver(&guest, &work, &[]);
    assert_expect(&format!("{tag}/default"), &out, default);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &work,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_expect(&format!("{tag}/mir"), &out, mir);
}

#[test]
fn driving_consumers_over_sources() {
    assert_both(
        "consumers",
        r#"fn main() {
    let v = vec![5, 2, 8, 1, 9, 3];
    println!("sum {}", v.iter().sum::<i32>());
    println!("product {}", v.iter().product::<i32>());
    println!("min {:?} max {:?}", v.iter().min(), v.iter().max());
    println!("minby {:?} maxby {:?}", v.iter().min_by(|a, b| a.cmp(b)), v.iter().max_by(|a, b| a.cmp(b)));
    println!("find {:?}", v.iter().find(|x| **x > 6));
    println!("position {:?}", v.iter().position(|x| *x == 9));
    println!("any {} all {}", v.iter().any(|x| *x == 8), v.iter().all(|x| *x > 0));
    println!("last {:?}", v.iter().last());
    println!("findmap {:?}", v.iter().find_map(|x| if *x > 6 { Some(x * 2) } else { None }));
    let r: Result<i32, &str> = vec![1, 2, 3].into_iter().try_fold(0, |a, x| Ok(a + x));
    println!("tryfold {:?}", r);
    let r2: Result<i32, &str> = vec![1, 2, 3].into_iter().try_fold(0, |a, x| if x == 2 { Err("boom") } else { Ok(a + x) });
    println!("tryfold-err {:?}", r2);
    let r3: Result<(), &str> = vec![1, 2, 3].into_iter().try_for_each(|x| if x == 3 { Err("no") } else { Ok(()) });
    println!("tryforeach {:?}", r3);
    println!("tf-slice {:?}", [4, 5, 6].iter().try_fold(0, |a, x| -> Result<i32, ()> { Ok(a + x) }));
    println!("cmp {:?}", v.iter().cmp([5, 2, 8, 1, 9, 3].iter()));
    println!("eq {}", v.iter().eq([5, 2, 8, 1, 9, 3].iter()));
    println!("fold-str {}", ["a", "b", "c"].iter().fold(String::new(), |a, x| a + x));
    println!("advance-sum {}", { let mut it = v.iter(); it.by_ref().take(2).sum::<i32>() });
}
"#,
        0,
        "sum 28\nproduct 2160\nmin Some(1) max Some(9)\nminby Some(1) maxby Some(9)\nfind Some(8)\nposition Some(4)\nany true all true\nlast Some(3)\nfindmap Some(16)\ntryfold Ok(6)\ntryfold-err Err(\"boom\")\ntryforeach Err(\"no\")\ntf-slice Ok(15)\ncmp Equal\neq true\nfold-str abc\nadvance-sum 7\n",
        "",
    );
}

#[test]
fn collect_and_consumers_over_guest_iterators() {
    assert_both(
        "guest-iter",
        r#"struct Count { n: u32, max: u32 }
impl Iterator for Count {
    type Item = u32;
    fn next(&mut self) -> Option<u32> { if self.n < self.max { self.n += 1; Some(self.n) } else { None } }
    fn size_hint(&self) -> (usize, Option<usize>) { let r = (self.max - self.n) as usize; (r, Some(r)) }
}
struct Wrap(Vec<i32>);
impl IntoIterator for Wrap {
    type Item = i32;
    type IntoIter = std::vec::IntoIter<i32>;
    fn into_iter(self) -> Self::IntoIter { self.0.into_iter() }
}
fn main() {
    let c = Count { n: 0, max: 5 };
    println!("guest-collect {:?}", c.collect::<Vec<_>>());
    let c2 = Count { n: 0, max: 4 };
    println!("guest-fold {}", c2.fold(0, |a, x| a + x));
    let c3 = Count { n: 0, max: 3 };
    println!("guest-map {:?}", c3.map(|x| x * 10).collect::<Vec<_>>());
    let c4 = Count { n: 0, max: 6 };
    println!("guest-count {}", c4.count());
    let mut c5 = Count { n: 0, max: 6 };
    println!("guest-nth {:?}", c5.nth(2));
    println!("wrap {:?}", Wrap(vec![1, 2, 3]).into_iter().collect::<Vec<_>>());
    let mut sum = 0;
    for x in Wrap(vec![4, 5]) { sum += x; }
    println!("wrap-for {}", sum);
    let v: Vec<u32> = Count { n: 0, max: 3 }.collect();
    println!("guest-collect2 {:?}", v);
}
"#,
        0,
        "guest-collect [1, 2, 3, 4, 5]\nguest-fold 10\nguest-map [10, 20, 30]\nguest-count 6\nguest-nth Some(3)\nwrap [1, 2, 3]\nwrap-for 9\nguest-collect2 [1, 2, 3]\n",
        "",
    );
}

#[test]
fn collect_targets_served() {
    assert_both(
        "collect-targets",
        r#"use std::collections::{BTreeSet, HashSet, VecDeque};
use std::iter::FromIterator;
fn main() {
    println!("vec {:?}", (0..4).collect::<Vec<_>>());
    println!("deque {:?}", (0..4).collect::<VecDeque<_>>());
    println!("string {}", "abc".chars().collect::<String>());
    println!("bset {:?}", [3, 1, 2, 3].into_iter().collect::<BTreeSet<_>>());
    println!("hset-len {}", [3, 1, 2, 3].into_iter().collect::<HashSet<_>>().len());
    println!("result {:?}", [Ok(1), Ok(2)].into_iter().collect::<Result<Vec<i32>, &'static str>>());
    println!("fromiter {:?}", Vec::from_iter(0..3));
    let (evens, odds) = (0..6).partition::<Vec<_>, _>(|x| x % 2 == 0);
    println!("partition {:?} {:?}", evens, odds);
}
"#,
        0,
        "vec [0, 1, 2, 3]\ndeque [0, 1, 2, 3]\nstring abc\nbset {1, 2, 3}\nhset-len 3\nresult Ok([1, 2])\nfromiter [0, 1, 2]\npartition [0, 2, 4] [1, 3, 5]\n",
        "",
    );
}

#[test]
fn str_iterators_body_served_under_mir() {
    assert_split(
        "str-iters",
        r#"fn main() {
    let s = "héllo wörld";
    println!("chars {:?}", s.chars().collect::<Vec<_>>());
    println!("chars-count {}", s.chars().count());
    println!("char-indices {:?}", s.char_indices().take(3).collect::<Vec<_>>());
    println!("bytes-sum {}", s.bytes().map(|b| b as u32).sum::<u32>());
    println!("bytes-count {}", s.bytes().count());
    println!("lines {:?}", "a\nb\nc".lines().collect::<Vec<_>>());
    println!("lines-count {}", "a\nb\nc".lines().count());
    println!("split {:?}", "a,b,,c".split(',').collect::<Vec<_>>());
    println!("split-back {:?}", "a,b,c".split(',').next_back());
    println!("split-count {}", "a,b,c".split(',').count());
    println!("splitws {:?}", " a  b c ".split_whitespace().collect::<Vec<_>>());
    println!("splitterm {:?}", "a,b,".split_terminator(',').collect::<Vec<_>>());
    println!("chars-fold {}", "abc".chars().fold(String::new(), |a, c| a + &c.to_string()));
    println!("chars-nth {:?}", "abcd".chars().nth(2));
    println!("chars-back {:?}", "abcd".chars().next_back());
    println!("chars-hint {:?}", "ab".chars().size_hint());
    println!("splitincl {:?}", "a,b".split_inclusive(',').collect::<Vec<_>>());
    println!("matches {:?}", "aXbXc".match_indices('X').collect::<Vec<_>>());
}
"#,
        &Expect::StopAfter(
            "chars ['h', 'é', 'l', 'l', 'o', ' ', 'w', 'ö', 'r', 'l', 'd']\nchars-count 11\n",
            "Iterator::next for std::str::CharIndices is not runtime-supported",
        ),
        &Expect::Exact(
            0,
            "chars ['h', 'é', 'l', 'l', 'o', ' ', 'w', 'ö', 'r', 'l', 'd']\nchars-count 11\nchar-indices [(0, 'h'), (1, 'é'), (3, 'l')]\nbytes-sum 1645\nbytes-count 13\nlines [\"a\", \"b\", \"c\"]\nlines-count 3\nsplit [\"a\", \"b\", \"\", \"c\"]\nsplit-back Some(\"c\")\nsplit-count 3\nsplitws [\"a\", \"b\", \"c\"]\nsplitterm [\"a\", \"b\"]\nchars-fold abc\nchars-nth Some('c')\nchars-back Some('d')\nchars-hint (1, Some(2))\nsplitincl [\"a,\", \"b\"]\nmatches [(1, \"X\"), (3, \"X\")]\n",
            "",
        ),
    );
}

#[test]
fn zst_vec_into_iter_guard() {
    assert_both(
        "zst-minimal",
        r#"fn main() {
    let v = vec![(), (), (), ()];
    let it = v.into_iter();
    println!("hint {:?} len {}", it.size_hint(), it.len());
}
"#,
        0,
        "hint (4, Some(4)) len 4\n",
        "",
    );
}

#[test]
fn zst_vec_into_iter_split() {
    assert_split(
        "zst-full",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct Z;
impl Drop for Z { fn drop(&mut self) { DROPS.fetch_add(1, Ordering::SeqCst); } }
fn main() {
    let v = vec![(), (), (), ()];
    let mut it = v.into_iter();
    println!("hint {:?} len {}", it.size_hint(), it.len());
    println!("next {:?}", it.next());
    println!("back {:?}", it.next_back());
    println!("left {}", it.len());
    println!("count {}", vec![(), ()].into_iter().count());
    println!("collect-len {}", vec![(), (), ()].into_iter().collect::<Vec<_>>().len());
    println!("nth {:?}", vec![(), (), ()].into_iter().nth(1));
    let vz: Vec<Z> = (0..4).map(|_| Z).collect();
    let mut iz = vz.into_iter();
    iz.next();
    drop(iz);
    println!("zdrops {}", DROPS.load(Ordering::SeqCst));
    let vz2: Vec<Z> = (0..3).map(|_| Z).collect();
    println!("zcount {}", vz2.into_iter().count());
    println!("zdrops2 {}", DROPS.load(Ordering::SeqCst));
}
"#,
        &Expect::Exact(
            0,
            "hint (4, Some(4)) len 4\nnext Some(())\nback Some(())\nleft 2\ncount 2\ncollect-len 3\nnth Some(())\nzdrops 4\nzcount 3\nzdrops2 7\n",
            "",
        ),
        &Expect::StopAfter(
            "hint (4, Some(4)) len 4\nnext Some(())\nback Some(())\nleft 2\ncount 2\ncollect-len 3\nnth Some(())\n",
            "type mismatch in drop glue: expected a vec IntoIter state, found ADT value",
        ),
    );
}

#[test]
fn fuse_into_iter_remainder() {
    assert_split(
        "fuse-remainder",
        r#"fn main() {
    let v = vec![1, 2, 3, 4, 5, 6];
    println!("map {:?}", v.iter().map(|x| x * 2).collect::<Vec<_>>());
    println!("filter {:?}", v.iter().filter(|x| *x % 2 == 0).collect::<Vec<_>>());
    println!("enum {:?}", v.iter().enumerate().map(|(i, x)| (i, *x)).collect::<Vec<_>>());
    println!("zip {:?}", v.iter().zip(v.iter().rev()).map(|(a, b)| a + b).collect::<Vec<_>>());
    println!("chain {:?}", v.iter().chain(v.iter()).count());
    println!("take {:?}", v.iter().take(3).collect::<Vec<_>>());
    println!("skip {:?}", v.iter().skip(4).collect::<Vec<_>>());
    println!("copied {:?}", v.iter().copied().sum::<i32>());
    println!("cloned {:?}", v.iter().cloned().collect::<Vec<_>>());
    println!("flatten {:?}", vec![vec![1, 2], vec![3]].into_iter().flatten().collect::<Vec<_>>());
    println!("flatmap {:?}", v.iter().flat_map(|x| [*x, -*x]).collect::<Vec<_>>());
    println!("fuse {:?}", v.iter().fuse().collect::<Vec<_>>());
}
"#,
        &Expect::StopAfter(
            "map [2, 4, 6, 8, 10, 12]\nfilter [2, 4, 6]\nenum [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 6)]\nzip [7, 7, 7, 7, 7, 7]\nchain 12\ntake [1, 2, 3]\nskip [5, 6]\ncopied 21\ncloned [1, 2, 3, 4, 5, 6]\nflatten [1, 2, 3]\nflatmap [1, -1, 2, -2, 3, -3, 4, -4, 5, -5, 6, -6]\n",
            "IntoIterator::into_iter for std::iter::Fuse<std::slice::Iter<i32>> is not runtime-supported",
        ),
        &Expect::StopAfter(
            "map [2, 4, 6, 8, 10, 12]\nfilter [2, 4, 6]\nenum [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 6)]\nzip [7, 7, 7, 7, 7, 7]\nchain 12\ntake [1, 2, 3]\nskip [5, 6]\ncopied 21\ncloned [1, 2, 3, 4, 5, 6]\nflatten [1, 2, 3]\nflatmap [1, -1, 2, -2, 3, -3, 4, -4, 5, -5, 6, -6]\n",
            "IntoIterator::into_iter for std::iter::Fuse<std::slice::Iter<i32>> is not runtime-supported",
        ),
    );
}

#[test]
fn bare_char_indices_collect_remainder() {
    assert_split(
        "bare-char-indices",
        r#"fn main() {
    println!("{:?}", "ab".char_indices().collect::<Vec<_>>());
}
"#,
        &Expect::StopAfter(
            "",
            "Iterator::next for std::str::CharIndices is not runtime-supported",
        ),
        &Expect::StopAfter(
            "",
            "Iterator::next for std::str::CharIndices is not runtime-supported",
        ),
    );
}

#[test]
fn linked_list_collect_remainder() {
    assert_split(
        "linked-list-collect",
        r#"fn main() {
    let ll: std::collections::LinkedList<i32> = (0..3).collect();
    println!("ll {:?}", ll);
}
"#,
        &Expect::StopAfter(
            "",
            "collect into std::collections::LinkedList<i32, std::alloc::Global> is not runtime-supported",
        ),
        &Expect::StopAfter(
            "",
            "collect into std::collections::LinkedList<i32, std::alloc::Global> is not runtime-supported",
        ),
    );
}
