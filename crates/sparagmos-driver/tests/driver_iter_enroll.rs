//! Source-iterator enrolment under the MIR sysroot
//! (phase 2, Issue #1163, census family (b)-1, first
//! tranche): the constructors of the slice iterators
//! (`<[T]>::iter`, the `slice::Iter` / `IterMut` slice
//! views, `<[T]>::windows`), of the string iterators
//! (`str::chars`, `str::bytes`) and of `iter::empty` are
//! retired in that configuration (see
//! `mir_std_retires_claim`), so the constructors run
//! std's real bodies and the iterator state is the real
//! field layout over the source storage the address
//! model denotes -- a front element pointer and the
//! past-the-end pointer (for a zero-sized element, the
//! element count carried in that pointer's own bits) for
//! the slice family, the wrapped byte `slice::Iter` for
//! `Chars`, the `Copied` adapter over one for `Bytes`.
//! The steps (`next` / `next_back`), `size_hint`, the
//! exact length and the consumers over these iterators --
//! and over adapters wrapping them, recursively -- are
//! likewise served by their real bodies under the
//! sysroot, through the demand walk and the conversion
//! preference for the family's tags. `<[T]>::iter_mut`
//! has no claim to retire (its body is collected in
//! every configuration), so `IterMut` enrols through its
//! steps and views alone. In the default configuration
//! the claims keep their models and every guest below
//! runs the modelled state machine, unchanged.
//!
//! The headline guest is the `Ipv4Addr` pad: under the
//! sysroot `Formatter::pad` (a real body since the `fmt`
//! family's retirement) counts the address text through
//! `Chars::count`, and the modelled `Chars` state -- a
//! snapshot of the text's bytes -- is not a state the
//! real `count_chars` walk reads, which is the stop the
//! pad shape hit before this enrolment.
//!
//! The `IntoIterator` conversions for `&Vec<T>` and
//! `&mut Vec<T>` are enrolled with the family: their
//! impl bodies delegate to the enrolled `iter` /
//! `iter_mut` constructors, and serving them from the
//! body is what the steps require -- the builtin's
//! modelled `slice::Iter` state and the enrolled
//! body-served step are two denominations that never
//! meet (the step's emptiness comparison never fired
//! on the modelled state, and a `for` loop over
//! `&Vec<()>` spun). On the base this lane branched
//! from, the `&mut Vec<T>` route stopped outright
//! under the sysroot; it runs natively here now.
//!
//! Two address-model defects the enrolment exposed
//! are fixed in this lane, because the enrolled step
//! bodies do the raw pointer arithmetic the modelled
//! machine's own accounting avoided and the existing
//! suite (the boxed-slice iteration shapes of
//! `driver_boxed_enum_cast`) already walked over the
//! first of them:
//!
//! - A `Box<[T]>` the modelled conversions build
//!   (`From<Vec<T>>`, `From<Cow<'_, [T]>>`,
//!   `From<&[T]>`, `From<[T; N]>` -- the last of which
//!   previously fell to the catch-all `Box` arm and
//!   boxed the array aggregate verbatim) carried no
//!   layout record on its buffer allocation, so a
//!   stepped pointer into the box priced at the
//!   buffer's own address and iteration over such a
//!   box answered `None` at the first step under the
//!   sysroot. The conversion's box now records the
//!   layout (element count x element size at the
//!   element alignment) the allocator's own block
//!   would have carried, as does the `Box::new`
//!   fallback when no guest allocator serves it.
//! - An element block's recorded type is its element
//!   type, and the address walk priced an `Index`
//!   step over a reference element through the
//!   reference -- a `Vec<&u8>` buffer's steps priced
//!   at the `u8` target's one byte, a `Vec<&()>`'s at
//!   zero -- so the enrolled step body's emptiness
//!   comparison collapsed and reference-element
//!   iterators answered `None`. The walk now
//!   denominates an element block's steps by its
//!   recorded element type itself. The defect was
//!   not iterator-specific: raw `*const &()`
//!   arithmetic in a guest with no iterators at all
//!   reproduced it on the base this lane branched
//!   from, in the MIR configuration only (the
//!   modelled machine denominates its pointers by
//!   element counts in the default configuration and
//!   priced them correctly there).
//!
//! Named remainders:
//!
//! - A `&str` range index (`&s[a..b]`) under the
//!   sysroot panics with a slice-range message where
//!   the native run either succeeds (a valid range) or
//!   reports the char boundary: the real `str` index
//!   body's range check runs against a wrong-length
//!   slice. That reproduces identically on the base
//!   this lane branched from and belongs to the `str`
//!   residual family, not this one.
//! - In the default configuration `{:?}` of a `Chars`
//!   stops on the modelled state's projection; that is
//!   the pre-existing default behaviour in both
//!   configurations' baselines and is unchanged here
//!   (under the sysroot the same `Debug` body runs over
//!   the enrolled state and prints, as the chars guest
//!   shows).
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
        "sparagmos-driver-iter-enroll-{}-{tag}",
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

const SLICE_STEPS_GUEST: &str = r##"fn main() {
    let v = vec![10, 20, 30, 40, 50];
    let mut it = v.iter();
    println!("hint0 {:?}", it.size_hint());
    println!("len0 {}", it.len());
    println!("next {:?}", it.next());
    println!("back {:?}", it.next_back());
    println!("rest {:?}", it.as_slice());
    println!("nth {:?}", it.nth(1));
    println!("count {}", v.iter().count());
    println!("collect {:?}", v.iter().collect::<Vec<_>>());
    println!("fold {}", v.iter().fold(0, |a, x| a + x));
    println!("sum {}", v.iter().sum::<i32>());
    let mut seen = Vec::new();
    v.iter().for_each(|x| seen.push(*x * 2));
    println!("each {:?}", seen);
    let mut rev = v.iter().rev();
    println!("revnext {:?}", rev.next());
    let e: &[i32] = &[];
    println!("empty hint {:?} next {:?}", e.iter().size_hint(), e.iter().next());
}
"##;

const SLICE_STEPS_OUT: &str = r##"hint0 (5, Some(5))
len0 5
next Some(10)
back Some(50)
rest [20, 30, 40]
nth Some(30)
count 5
collect [10, 20, 30, 40, 50]
fold 150
sum 150
each [20, 40, 60, 80, 100]
revnext Some(50)
empty hint (0, Some(0)) next None
"##;

const ZST_GUEST: &str = r##"#[derive(Debug, Clone, Copy, PartialEq)]
struct Z;
fn main() {
    let v = vec![Z, Z, Z];
    let mut it = v.iter();
    println!("zlen {} hint {:?}", it.len(), it.size_hint());
    println!("znext {:?} count-left {}", it.next(), it.len());
    println!("zback {:?}", it.next_back());
    println!("zrest {:?}", it.as_slice());
    println!("zcount {}", v.iter().count());
    let u = vec![(), (), (), ()];
    println!("ucount {} ucollect-len {}", u.iter().count(), u.iter().collect::<Vec<_>>().len());
    println!("ucopied {:?}", u.iter().copied().collect::<Vec<_>>());
    let mut uit = u.iter();
    uit.nth(2);
    println!("unth-rest {:?}", uit.as_slice());
}
"##;

const ZST_OUT: &str = r##"zlen 3 hint (3, Some(3))
znext Some(Z) count-left 2
zback Some(Z)
zrest [Z]
zcount 3
ucount 4 ucollect-len 4
ucopied [(), (), (), ()]
unth-rest [()]
"##;

const ITERMUT_GUEST: &str = r##"fn main() {
    let mut v = vec![1, 2, 3, 4];
    for x in v.iter_mut() { *x += 10; }
    println!("after {:?}", v);
    let mut it = v.iter_mut();
    println!("first {:?}", it.next().map(|x| *x));
    let rest: &mut [i32] = it.into_slice();
    rest[0] = 99;
    println!("rest-mut {:?}", v);
    let n = v.iter_mut().map(|x| { *x *= 2; }).count();
    println!("count {} v {:?}", n, v);
    println!("fold {}", v.iter_mut().fold(0, |a, x| a + *x));
    let mut it2 = v.iter_mut();
    println!("hint {:?} len {}", it2.size_hint(), it2.len());
    println!("nth {:?}", it2.nth(1).map(|x| *x));
    println!("back {:?}", v.iter_mut().next_back().map(|x| *x));
}
"##;

const ITERMUT_OUT: &str = r##"after [11, 12, 13, 14]
first Some(11)
rest-mut [11, 99, 13, 14]
count 4 v [22, 198, 26, 28]
fold 274
hint (4, Some(4)) len 4
nth Some(198)
back Some(28)
"##;

const CHARS_GUEST: &str = r##"fn main() {
    let s = String::from("héllo");
    println!("chars {:?}", s.chars().collect::<Vec<char>>());
    println!("bytes {:?}", s.bytes().collect::<Vec<u8>>());
    println!("ccount {}", s.chars().count());
    println!("bcount {}", s.bytes().count());
    let mut c = s.chars();
    println!("cnext {:?} as_str {:?}", c.next(), c.as_str());
    println!("cnth {:?}", s.chars().nth(2));
    println!("cback {:?}", s.chars().next_back());
    println!("brev {:?}", s.bytes().rev().collect::<Vec<u8>>());
    println!("clast {:?}", s.chars().last());
    println!("csum {}", s.chars().fold(0, |a, ch| a + ch.len_utf8()));
    let owned = format!("z{}w", "ü".repeat(3));
    let b: Vec<u8> = owned.bytes().collect();
    println!("owned bytes {} chars {}", b.len(), owned.chars().count());
    let s2: String = "wörld".chars().collect();
    println!("scollect {}", s2);
}
"##;

const CHARS_OUT: &str = r##"chars ['h', 'é', 'l', 'l', 'o']
bytes [104, 195, 169, 108, 108, 111]
ccount 5
bcount 6
cnext Some('h') as_str "éllo"
cnth Some('l')
cback Some('o')
brev [111, 108, 108, 169, 195, 104]
clast Some('o')
csum 6
owned bytes 8 chars 5
scollect wörld
"##;

const PAD_GUEST: &str = r##"use std::net::Ipv4Addr;
fn main() {
    let a = Ipv4Addr::new(127, 0, 0, 1);
    println!("[{:>20}]", a);
    println!("[{:<20}]", a);
    println!("[{:^20}]", a);
    println!("[{:>10.5}]", "plain");
}
"##;

const PAD_OUT: &str = r##"[           127.0.0.1]
[127.0.0.1           ]
[     127.0.0.1      ]
[     plain]
"##;

const EMPTY_WINDOWS_GUEST: &str = r##"fn main() {
    let e = std::iter::empty::<i32>();
    println!("ecount {} ehint {:?}", e.clone().count(), e.size_hint());
    println!("enext {:?} eback {:?}", std::iter::empty::<i32>().next(), std::iter::empty::<i32>().next_back());
    println!("ecollect {:?}", std::iter::empty::<i32>().collect::<Vec<_>>());
    println!("efold {}", std::iter::empty::<i32>().fold(7, |a, x| a + x));
    let v = vec![1, 2, 3, 4];
    println!("win {:?}", v.windows(2).collect::<Vec<_>>());
    println!("winlen {} winhint {:?}", v.windows(3).len(), v.windows(3).size_hint());
    let mut w = v.windows(3);
    println!("winnext {:?} winback {:?}", w.next(), w.next_back());
    println!("winnth {:?}", v.windows(2).nth(1));
    println!("wincount {}", v.windows(2).count());
}
"##;

const EMPTY_WINDOWS_OUT: &str = r##"ecount 0 ehint (0, Some(0))
enext None eback None
ecollect []
efold 7
win [[1, 2], [2, 3], [3, 4]]
winlen 2 winhint (2, Some(2))
winnext Some([1, 2, 3]) winback Some([2, 3, 4])
winnth Some([2, 3])
wincount 3
"##;

const ADAPTERS_GUEST: &str = r##"fn main() {
    let v = vec![1, 2, 3, 4, 5, 6];
    println!("map {:?}", v.iter().map(|x| x * 3).collect::<Vec<_>>());
    println!("filter {:?}", v.iter().filter(|x| *x % 2 == 0).collect::<Vec<_>>());
    println!("enum {:?}", v.iter().enumerate().collect::<Vec<_>>());
    println!("chain {:?}", v.iter().chain(v.iter()).count());
    println!("zip {:?}", v.iter().zip(v.iter().rev()).next());
    println!("take {:?}", v.iter().take(2).collect::<Vec<_>>());
    println!("skip {:?}", v.iter().skip(4).collect::<Vec<_>>());
    println!("copied {:?}", v.iter().copied().sum::<i32>());
    let w = vec![7, 8, 9];
    let mut v2 = vec![1, 2];
    v2.extend(w.iter().copied());
    println!("ext {:?}", v2);
    let mut v3: Vec<i32> = Vec::new();
    v3.extend(w.iter().map(|x| x * 3));
    println!("ext2 {:?}", v3);
    let mut cl = v.iter();
    cl.next();
    let mut cl2 = cl.clone();
    println!("clone {:?} {:?}", cl.next(), cl2.next());
    println!("flat {:?}", v.windows(2).flat_map(|w| [w[0], w[1]]).count());
}
"##;

const ADAPTERS_OUT: &str = r##"map [3, 6, 9, 12, 15, 18]
filter [2, 4, 6]
enum [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 6)]
chain 12
zip Some((1, 6))
take [1, 2]
skip [5, 6]
copied 21
ext [1, 2, 7, 8, 9]
ext2 [21, 24, 27]
clone Some(2) Some(2)
flat 10
"##;

const CONSUMERS_GUEST: &str = r##"fn main() {
    let v = vec![5, 3, 8, 1, 9, 2];
    println!("last {:?}", v.iter().last());
    println!("pos {:?}", v.iter().position(|x| *x == 8));
    println!("find {:?}", v.iter().find(|x| **x > 7));
    println!("minmax {:?} {:?}", v.iter().min(), v.iter().max());
    println!("anyall {} {}", v.iter().any(|x| *x == 9), v.iter().all(|x| *x > 0));
    let tf = v.iter().try_fold(0i32, |a, x| if *x == 8 { Err("hit") } else { Ok(a + x) });
    println!("tryfold {:?}", tf);
    let tf2 = "abé".chars().try_fold(0usize, |a, c| Ok::<usize, ()>(a + c.len_utf8()));
    println!("tryfold2 {:?}", tf2);
    println!("findchar {:?}", "abé".chars().find(|c| *c == 'é'));
    println!("nthbyte {:?}", "abé".bytes().nth(2));
}
"##;

const CONSUMERS_OUT: &str = r##"last Some(2)
pos Some(2)
find Some(8)
minmax Some(1) Some(9)
anyall true true
tryfold Err("hit")
tryfold2 Ok(4)
findchar Some('é')
nthbyte Some(195)
"##;

const MUTATE_GUEST: &str = r##"use std::cell::Cell;
fn main() {
    let v: Vec<Cell<i32>> = vec![Cell::new(1), Cell::new(2), Cell::new(3)];
    let mut it = v.iter();
    it.next().unwrap().set(10);
    println!("vals {:?}", v.iter().map(|c| c.get()).collect::<Vec<_>>());
    let first = v.as_slice().as_ptr();
    println!("base-eq {}", std::ptr::eq(v.iter().as_slice().as_ptr(), first));
    let a = [Cell::new(5), Cell::new(6)];
    a.iter().next().unwrap().set(50);
    println!("arr {:?}", a.iter().map(|c| c.get()).collect::<Vec<_>>());
}
"##;

const MUTATE_OUT: &str = r##"vals [10, 2, 3]
base-eq true
arr [50, 6]
"##;

#[test]
fn slice_iter_steps_and_consumers() {
    assert_both("slice_steps", SLICE_STEPS_GUEST, SLICE_STEPS_OUT);
}

#[test]
fn slice_iter_zero_sized_elements() {
    assert_both("zst", ZST_GUEST, ZST_OUT);
}

#[test]
fn iter_mut_steps_views_and_consumers() {
    assert_both("itermut", ITERMUT_GUEST, ITERMUT_OUT);
}

#[test]
fn str_chars_and_bytes_enrolled() {
    assert_both("chars", CHARS_GUEST, CHARS_OUT);
}

#[test]
fn ipv4_pad_walks_enrolled_chars() {
    assert_both("pad", PAD_GUEST, PAD_OUT);
}

#[test]
fn empty_and_windows_enrolled() {
    assert_both("empty_windows", EMPTY_WINDOWS_GUEST, EMPTY_WINDOWS_OUT);
}

#[test]
fn adapters_over_enrolled_sources() {
    assert_both("adapters", ADAPTERS_GUEST, ADAPTERS_OUT);
}

#[test]
fn consumers_over_enrolled_sources() {
    assert_both("consumers", CONSUMERS_GUEST, CONSUMERS_OUT);
}

#[test]
fn mutation_visible_through_enrolled_iterators() {
    assert_both("mutate", MUTATE_GUEST, MUTATE_OUT);
}

const DEBUG_GUEST: &str = r##"fn main() {
    println!("debug {:?}", "xy".chars());
    println!("debug2 {:?}", "aé".bytes());
    let mut c = "hé".chars();
    c.next();
    println!("debug3 {:?}", c);
}
"##;

const DEBUG_OUT: &str = r##"debug Chars(['x', 'y'])
debug2 Bytes(Copied { it: Iter([97, 195, 169]) })
debug3 Chars(['é'])
"##;

/// The `Debug` impls of `Chars` / `Bytes` walk a clone
/// of the iterator through the `fmt` machinery; under
/// the sysroot they run over the enrolled state. (In
/// the default configuration the same guest stops on
/// the modelled state's projection -- the pre-existing
/// behaviour recorded in this file's header -- so this
/// guest is sysroot-only.)
#[test]
fn chars_bytes_debug_under_mir() {
    assert_mir_run("debug-mir", DEBUG_GUEST, 0, DEBUG_OUT, "");
}

const BOX_CONVERT_GUEST: &str = r##"fn byte_sum(b: &[u8]) -> u32 { b.iter().map(|x| *x as u32).sum() }
fn main() {
    let v = vec![97u8, 98, 99, 100];
    let b1: Box<[u8]> = v.into();
    println!("vec_into sum={} next={:?}", byte_sum(&b1), b1.iter().next());
    let v2 = vec![97u8, 98, 99, 100];
    let b2 = v2.into_boxed_slice();
    println!("boxed_slice sum={} next={:?}", byte_sum(&b2), b2.iter().next());
    let cow: std::borrow::Cow<[u8]> = std::borrow::Cow::Borrowed(&[97u8, 98, 99, 100]);
    let b3: Box<[u8]> = cow.into();
    println!("cow sum={} next={:?}", byte_sum(&b3), b3.iter().next());
    let b4: Box<[u8]> = [97u8, 98, 99, 100].into();
    println!("arr sum={} next={:?}", byte_sum(&b4), b4.iter().next());
    unsafe {
        let p = b1.as_ptr();
        println!("step {} eq {}", (p.add(4) as usize) - (p as usize), p == p.add(4));
    }
}
"##;

const BOX_CONVERT_OUT: &str = r##"vec_into sum=394 next=Some(97)
boxed_slice sum=394 next=Some(97)
cow sum=394 next=Some(97)
arr sum=394 next=Some(97)
step 4 eq false
"##;

/// Iteration over a `Box<[T]>` however it was built:
/// the modelled conversions' boxes carry the layout
/// record the enrolled constructor's end-pointer
/// arithmetic prices against (see the file header),
/// and the `From<[T; N]>` conversion builds the same
/// element-sequence box the other routes build.
#[test]
fn box_converted_slice_iteration() {
    assert_both("box_convert", BOX_CONVERT_GUEST, BOX_CONVERT_OUT);
}

const REF_ELEM_GUEST: &str = r##"fn main() {
    let u: Vec<&()> = vec![&(), &(), &()];
    println!("next {:?}", u.iter().next());
    println!("count {}", u.iter().count());
    println!("dbg {:?}", u);
    let mut it = u.iter();
    println!("var {:?}", it.next());
    println!("rest {:?}", it.as_slice());
    println!("rev {}", u.iter().rev().count());
    let a = 1u8; let b = 2u8; let c = 3u8;
    let w: Vec<&u8> = vec![&a, &b, &c];
    println!("wnext {:?}", w.iter().next());
    unsafe {
        let p = w.as_ptr();
        let e = p.add(3);
        println!("w addr-diff {} eq {} off {}", (e as usize) - (p as usize), p == e, e.offset_from(p));
        let pu = u.as_ptr();
        let eu = pu.add(3);
        println!("u addr-diff {} eq {} off {}", (eu as usize) - (pu as usize), pu == eu, eu.offset_from(pu));
    }
}
"##;

const REF_ELEM_OUT: &str = r##"next Some(())
count 3
dbg [(), (), ()]
var Some(())
rest [(), ()]
rev 3
wnext Some(1)
w addr-diff 24 eq false off 3
u addr-diff 24 eq false off 3
"##;

/// Slice iterators over reference elements: the
/// enrolled step body compares real element pointers,
/// whose steps the address walk denominates by the
/// pointer's own size (see the file header), not by
/// the referenced type's.
#[test]
fn reference_element_slice_iteration() {
    assert_both("ref_elem", REF_ELEM_GUEST, REF_ELEM_OUT);
}

const FOR_REF_GUEST: &str = r##"fn main() {
    let mut v: Vec<()> = Vec::new();
    v.push(()); v.push(()); v.push(());
    let mut n = 0;
    for _ in &v { n += 1; }
    println!("refn={}", n);
    let mut w = vec![1, 2, 3];
    let mut m = 0;
    for x in &mut w { *x += 10; m += 1; }
    println!("mutn={} w={:?}", m, w);
    let s: &[i32] = &w;
    let mut k = 0;
    for _ in s { k += 1; }
    println!("slicen={}", k);
}
"##;

const FOR_REF_OUT: &str = r##"refn=3
mutn=3 w=[11, 12, 13]
slicen=3
"##;

/// The borrowed `IntoIterator` entries over a `Vec`
/// (the `for` loop's own route): served by their impl
/// bodies under the sysroot, which delegate to the
/// enrolled constructors, so the state the enrolled
/// steps read is the real layout in both the shared
/// and the mutable form.
#[test]
fn for_loops_over_vec_references() {
    assert_both("for_ref", FOR_REF_GUEST, FOR_REF_OUT);
}
