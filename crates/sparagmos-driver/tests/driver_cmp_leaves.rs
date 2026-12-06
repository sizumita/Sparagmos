//! The comparison / `Option` / `Result` leaf family
//! under the MIR sysroot (phase 2, Issue #1163,
//! census family (b)-2 tranche 1): the `PartialEq` /
//! `PartialOrd` / `Ord` method claims and the `Option`
//! / `Result` inherent leaves (`unwrap`, `is_some` /
//! `is_none`, `is_ok` / `is_err`, `take`), retired via
//! `mir_std_cmp_kind`. Under that configuration the
//! reach walk demands the impl body the compiler
//! selected for every instance a converted body names
//! -- derived, hand-written and primitive alike -- and
//! conversion binds it in place of the structural
//! comparison model.
//!
//! What the retirement changes observably, each pinned
//! below:
//!
//! - `Result::unwrap` on an `Err` value: the model's
//!   own rendering of the error under the MIR sysroot
//!   walked the value's stored form (`variant 0
//!   (variant 0 (...(& (allocation #2)), ...)` for a
//!   `String` error); the collected body bottoms out
//!   in the retired `core::result::unwrap_failed` leaf,
//!   whose report the real `fmt` machinery formats, so
//!   the report is the native one.
//! - `Option::unwrap` on `None`: the collected body
//!   calls `core::option::unwrap_failed`, which retired
//!   with this family (see `mir_std_panic_kind`) now
//!   that a body-served caller reaches it; the report
//!   is the native one in both configurations (the
//!   method model raises the same report in the
//!   default configuration).
//! - A trait method demanded *as a value*
//!   (`map(Option::unwrap)`, `sort_by(Ord::cmp)`, a
//!   comparison function pointer): the claims kept
//!   these body-less in every configuration (the name
//!   fallback does not serve them), so the shape
//!   stopped at conversion; under the MIR sysroot the
//!   value demand collects the body and the shape
//!   runs. The default configuration still stops --
//!   that half is pinned as it stands.
//!
//! Two measured limits ride on other machinery, not
//! on these leaves:
//!
//! - `Result::unwrap` on an `Err` holding a
//!   guest-defined error type stops under the MIR
//!   sysroot in the panic entry's own formatting: the
//!   retired leaf's `panic!` renders the error's
//!   `{:?}` through a `Formatter` whose `Write` sink
//!   has no body in the program (the same stop a bare
//!   `panic!("{:?}", adt)` produces; the panic-report
//!   family's remainder). In the default configuration
//!   the method model's structural rendering runs and
//!   names the error `variant 0 (9)` where the native
//!   report names the variant -- a pre-existing model
//!   defect, identical on the base in both
//!   configurations. The battery pins both halves as
//!   they stand.
//! - `Vec<Vec<i32>>` equality between two vectors of
//!   which at least one was bulk-built (a `collect`
//!   or a `clone`) stopped under the MIR sysroot in
//!   `compare_bytes`' element judgement on this
//!   family's base: the body-served `Vec` equality
//!   chain reached the byte-range reader with the
//!   outer buffer as its range, and the reader
//!   rejected the `Vec` elements as non-scalar. On
//!   the current tree the `Vec` form runs exact too
//!   -- an intervening landing cured the bulk-built
//!   buffer's denomination in the equality chain
//!   (the bulk-built-buffer family; the collect-built
//!   B-tree read and the realloc-grown pair `Debug`
//!   are its siblings), not the comparison bodies.
//!   The battery pins both halves exact.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! and the panic report on stderr, file/line/column
//! included), required in the default configuration
//! and under the MIR sysroot alike, except where a
//! limit above says otherwise. The MIR sysroot is a
//! host artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration tests
//! need no sysroot and always run.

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
        "sparagmos-driver-cmpleaves-{}-{tag}",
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

fn run_mir(src: &Path) -> Option<Output> {
    mir_sysroot().map(|sysroot| {
        run_driver(
            src,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            &[],
        )
    })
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
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// A failing guest: exit code 101, empty stdout, and
/// the panic report `report` (with its location line)
/// on stderr.
fn assert_panic_both(tag: &str, src: &str, location: &str, report: &str) {
    let stderr = format!(
        "\nthread 'main' (1) panicked at {{path}}:{location}:\n{report}\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n"
    );
    assert_both(tag, src, 101, "", &stderr);
}

#[test]
fn cmp_primitives() {
    assert_both(
        "prims",
        r#"use std::cmp::Ordering;
fn main() {
    let a = 5i32; let b = 7i32;
    println!("eq {} ne {} lt {} le {} gt {} ge {}", a == b, a != b, a < b, a <= b, a > b, a >= b);
    println!("cmp {:?} {:?}", a.cmp(&b), b.cmp(&a));
    println!("pcmp {:?} {:?}", a.partial_cmp(&b), b.partial_cmp(&a));
    println!("ufcs {} {}", <i32 as PartialEq>::eq(&a, &5), <i32 as Ord>::cmp(&9, &2) == Ordering::Greater);
    let c = 'x'; let d = 'a';
    println!("char {} {:?} {}", c > d, c.cmp(&d), c == 'x');
    println!("bool {:?} {}", false.cmp(&true), true == true);
    let f = 1.5f64; let g = 2.5f64;
    println!("f64 {} {:?} {} {}", f < g, f.partial_cmp(&g), f == 1.5, f != g);
    println!("f64 nan {:?}", f64::NAN.partial_cmp(&1.0));
    println!("minmax {} {}", std::cmp::min(3u64, 9), std::cmp::max(3u64, 9));
    let mut v = vec![5i32, 2, 9, 1, 7];
    v.sort();
    println!("sorted {:?}", v);
    let mut w = vec!["pear".to_string(), "apple".to_string(), "fig".to_string()];
    w.sort();
    println!("sorted {:?}", w);
    let mut x = vec![2.5f64, 1.5, 3.5];
    x.sort_by(|p, q| p.partial_cmp(q).unwrap());
    println!("sorted {:?}", x);
    println!("clamp {}", 15i32.clamp(0, 10));
}
"#,
        0,
        "eq false ne true lt true le true gt false ge false\n\
         cmp Less Greater\n\
         pcmp Some(Less) Some(Greater)\n\
         ufcs true true\n\
         char true Greater true\n\
         bool Less true\n\
         f64 true Some(Less) true true\n\
         f64 nan None\n\
         minmax 3 9\n\
         sorted [1, 2, 5, 7, 9]\n\
         sorted [\"apple\", \"fig\", \"pear\"]\n\
         sorted [1.5, 2.5, 3.5]\n\
         clamp 10\n",
        "",
    );
}

#[test]
fn cmp_derived_and_manual() {
    assert_both(
        "derived",
        r#"use std::borrow::Cow;
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Point { x: i32, y: String }
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Shape { Circle(i32), Rect { w: u32, h: u32 }, Unit }
#[derive(Debug, PartialEq)]
struct Wrap(Option<Vec<i32>>);
struct Cross(u8);
impl PartialEq for Cross {
    fn eq(&self, other: &Self) -> bool { self.0 % 2 == other.0 % 2 }
}
fn main() {
    let p1 = Point { x: 1, y: "a".to_string() };
    let p2 = Point { x: 1, y: "a".to_string() };
    let p3 = Point { x: 2, y: "a".to_string() };
    println!("pt {} {} {:?} {}", p1 == p2, p1 != p3, p1.cmp(&p3), p1 < p3);
    let s1 = Shape::Circle(3); let s2 = Shape::Rect { w: 1, h: 2 }; let s3 = Shape::Unit;
    println!("shape {} {:?} {} {:?}", s1 == Shape::Circle(3), s1.cmp(&s2), s3 == Shape::Unit, s2.cmp(&s3));
    let w1 = Wrap(Some(vec![1, 2])); let w2 = Wrap(Some(vec![1, 2])); let w3 = Wrap(None);
    println!("wrap {} {}", w1 == w2, w1 == w3);
    println!("cross {} {}", Cross(2) == Cross(4), Cross(2) == Cross(3));
    let t1 = (1, "x".to_string()); let t2 = (1, "x".to_string());
    println!("tuple {} {:?}", t1 == t2, t1.cmp(&t2));
    let arr1 = [1, 2, 3]; let arr2 = [1, 2, 4];
    println!("arr {} {:?}", arr1 == arr2, arr1.cmp(&arr2));
    let c1: Cow<str> = Cow::Borrowed("hi");
    let c2: Cow<str> = Cow::Owned("hi".to_string());
    println!("cow {} {}", c1 == c2, c1 != Cow::Borrowed("ho"));
    let o1 = Some(Point { x: 0, y: String::new() });
    let o2 = Some(Point { x: 0, y: String::new() });
    println!("opt-pt {} {:?}", o1 == o2, o1.cmp(&o2));
    let mut vs = vec![Point { x: 3, y: "c".into() }, Point { x: 1, y: "a".into() }];
    vs.sort();
    println!("vsorted {} {}", vs[0].x, vs[1].x);
}
"#,
        0,
        "pt true true Less true\n\
         shape true Less true Less\n\
         wrap true false\n\
         cross true false\n\
         tuple true Equal\n\
         arr false Less\n\
         cow true true\n\
         opt-pt true Equal\n\
         vsorted 1 3\n",
        "",
    );
}

#[test]
fn cmp_str_and_slices() {
    assert_both(
        "strslice",
        r#"fn main() {
    let s1 = String::from("hello"); let s2 = String::from("hello"); let s3 = String::from("world");
    println!("str {} {} {:?} {}", s1 == s2, s1 == s3, s1.cmp(&s3), s1 < s3);
    println!("strref {} {} {}", s1 == "hello", "hello" == s1, s1 != "bye");
    let r1: &str = "abc"; let r2: &str = "abd";
    println!("ref {} {:?} {}", r1 == "abc", r1.cmp(r2), r1 < r2);
    let v1 = vec![1u8, 2, 3]; let v2 = vec![1u8, 2, 3]; let v3 = vec![1u8, 2];
    println!("vec {} {:?} {}", v1 == v2, v1.cmp(&v3), v1 > v3);
    let sl: &[i32] = &[4, 5]; let sl2: &[i32] = &[4, 5];
    println!("slice {} {:?}", sl == sl2, sl.cmp(sl2));
    println!("bytes {} {:?}", "abc".as_bytes() == b"abc", "abc".as_bytes().cmp(b"abd"));
    let owned = "mid".to_string();
    println!("mixed {} {:?}", owned == *"mid", owned.as_str().cmp("mid"));
}
"#,
        0,
        "str true false Less true\n\
         strref true true true\n\
         ref true Less true\n\
         vec true Greater true\n\
         slice true Equal\n\
         bytes true Less\n\
         mixed true Equal\n",
        "",
    );
}

#[test]
fn cmp_collections_and_search() {
    assert_both(
        "collections",
        r#"use std::collections::{BTreeMap, BTreeSet, HashMap};
#[derive(Debug, PartialEq, Eq, Hash)]
struct Key { a: i32, b: String }
fn main() {
    let mut m = BTreeMap::new();
    m.insert("pear".to_string(), 3);
    m.insert("apple".to_string(), 1);
    m.insert("fig".to_string(), 2);
    let keys: Vec<&String> = m.keys().collect();
    println!("bkeys {:?}", keys);
    println!("bget {:?}", m.get("fig"));
    let mut s = BTreeSet::new();
    s.insert(5); s.insert(1); s.insert(5); s.insert(3);
    println!("bset {:?}", s.iter().collect::<Vec<_>>());
    let mut h = HashMap::new();
    h.insert(Key { a: 1, b: "x".to_string() }, 100);
    println!("hget {:?}", h.get(&Key { a: 1, b: "x".to_string() }));
    println!("hget2 {:?}", h.get(&Key { a: 1, b: "y".to_string() }));
    let mut d = vec![1, 1, 2, 2, 3, 1];
    d.dedup();
    println!("dedup {:?}", d);
    println!("contains {} bsearch {:?} {:?}", vec![10, 20, 30].contains(&20), [1, 3, 5, 7].binary_search(&5), [1, 3, 5, 7].binary_search(&4));
    println!("minmax {:?} {:?}", [3, 1, 4].iter().min(), [3, 1, 4].iter().max());
    let mut u = vec![9i32, 3, 6, 0];
    u.sort_unstable();
    println!("unstable {:?}", u);
    let or1: Option<Result<i32, i32>> = Some(Err(2));
    let or2: Option<Result<i32, i32>> = Some(Ok(9));
    println!("or {} {:?}", or1 != or2, or1.cmp(&or2));
}
"#,
        0,
        "bkeys [\"apple\", \"fig\", \"pear\"]\n\
         bget Some(2)\n\
         bset [1, 3, 5]\n\
         hget Some(100)\n\
         hget2 None\n\
         dedup [1, 2, 3, 1]\n\
         contains true bsearch Ok(2) Err(2)\n\
         minmax Some(1) Some(4)\n\
         unstable [0, 3, 6, 9]\n\
         or true Greater\n",
        "",
    );
}

#[test]
fn cmp_wide_types() {
    assert_both(
        "wide",
        r#"#[derive(Debug, PartialEq, PartialOrd)]
struct HasFloat { v: f64, n: i32 }
fn main() {
    let big1 = 170141183460469231731687303715884105727i128;
    let big2 = 170141183460469231731687303715884105726i128;
    println!("i128 {} {:?}", big1 > big2, big1.cmp(&big2));
    println!("u128 {:?}", u128::MAX.cmp(&0u128));
    println!("usize {} {:?}", 9usize == 9, 3usize.cmp(&4usize));
    println!("isize {:?}", (-5isize).cmp(&5isize));
    use std::cmp::Ordering::*;
    println!("ord {} {:?}", Less < Greater, Equal.cmp(&Equal));
    let mut bs = vec![true, false, true, false];
    bs.sort();
    println!("bools {:?}", bs);
    let mut cs = vec!['z', 'a', 'm'];
    cs.sort();
    println!("chars {:?}", cs);
    let sa = "same".to_string(); let sb = "same".to_string();
    println!("refs {} {}", &sa == &sb, &&7 == &&7);
    println!("t3 {} {:?}", (1, 2, 3) == (1, 2, 3), (1, 2, 9).cmp(&(1, 2, 3)));
    let a1 = ["x".to_string(), "y".to_string()];
    let a2 = ["x".to_string(), "y".to_string()];
    println!("arrstr {}", a1 == a2);
    println!("f32 {:?}", 0.5f32.partial_cmp(&0.25f32));
    let h1 = HasFloat { v: 1.5, n: 1 }; let h2 = HasFloat { v: 1.5, n: 2 };
    println!("hasfloat {} {:?}", h1 == h1, h1.partial_cmp(&h2));
    let r1: Result<i32, i32> = Err(1); let r2: Result<i32, i32> = Ok(0);
    println!("res {} {:?}", r1 == r1, r1.cmp(&r2));
    let oo: Option<Option<i32>> = Some(Some(3));
    println!("oo {} {:?}", oo == Some(Some(3)), oo.cmp(&Some(None)));
    println!("unit {} {:?}", () == (), ().cmp(&()));
}
"#,
        0,
        "i128 true Greater\n\
         u128 Greater\n\
         usize true Less\n\
         isize Less\n\
         ord true Equal\n\
         bools [false, false, true, true]\n\
         chars ['a', 'm', 'z']\n\
         refs true true\n\
         t3 true Greater\n\
         arrstr true\n\
         f32 Some(Greater)\n\
         hasfloat true Some(Less)\n\
         res true Greater\n\
         oo true Greater\n\
         unit true Equal\n",
        "",
    );
}

#[test]
fn cmp_sort_bulk() {
    assert_both(
        "bulk",
        r#"fn lcg(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    *state >> 33
}
fn main() {
    let mut st = 0x12345678u64;
    let mut v: Vec<i32> = (0..300).map(|_| (lcg(&mut st) % 1000) as i32).collect();
    v.sort();
    let sum: i64 = v.iter().map(|x| *x as i64).sum();
    println!("int sum {} first {:?} last {:?}", sum, &v[..3], &v[297..]);
    let mut words: Vec<String> = (0..100).map(|i| format!("w{:03}", lcg(&mut st) % 50 + i)).collect();
    words.sort();
    words.dedup();
    println!("words {} {:?} {:?}", words.len(), &words[..2], &words[words.len()-2..]);
    let mut pairs: Vec<(i32, String)> = (0..50).map(|i| ((lcg(&mut st) % 7) as i32, format!("s{}", i % 5))).collect();
    pairs.sort();
    println!("pairs {:?}", &pairs[..3]);
}
"#,
        0,
        "int sum 149430 first [1, 3, 4] last [991, 997, 997]\n\
         words 65 [\"w008\", \"w012\"] [\"w127\", \"w137\"]\n\
         pairs [(0, \"s0\"), (0, \"s0\"), (0, \"s0\")]\n",
        "",
    );
}

/// The nested-vec shapes that do compare exactly in
/// the `Vec` form in both configurations: both sides
/// built element by element.
#[test]
fn nested_vec_eq_element_built() {
    assert_both(
        "vv-built",
        r#"fn main() {
    let vv1 = vec![vec![1, 2], vec![1, 3]];
    let vv2 = vec![vec![1, 2], vec![1, 4]];
    println!("eq {} ne {}", vv1 == vv2, vv1 != vv2);
    let mut pushed: Vec<Vec<i32>> = Vec::new();
    pushed.push(vec![1, 2]);
    pushed.push(vec![1, 3]);
    println!("push eq {}", vv1 == pushed);
    println!("cmp {:?}", vv1.cmp(&vv2));
    let a: &[Vec<i32>] = &[vec![1], vec![2]];
    let b: &[Vec<i32>] = &[vec![1], vec![3]];
    println!("slice cmp {:?} eq {}", a.cmp(b), a == a);
}
"#,
        0,
        "eq false ne true\n\
         push eq true\n\
         cmp Less\n\
         slice cmp Less eq true\n",
        "",
    );
}

/// The bulk-built nested-vec shape (see the module
/// docs): on this family's base the `Vec`-form
/// equality stopped under the MIR sysroot in the
/// byte-range reader; on the current tree the
/// equality chain runs exact in both configurations.
/// Both halves are pinned exact.
#[test]
fn nested_vec_eq_bulk_built() {
    let src = r#"fn main() {
    let vv1 = vec![vec![1, 2], vec![1, 3]];
    let collected: Vec<Vec<i32>> = vv1.iter().cloned().collect();
    println!("slice eq {}", collected[..] == vv1[..]);
    println!("vec eq {}", vv1 == collected);
}
"#;
    let dir = temp_dir("vv-bulk");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "vv-bulk/default",
        &out,
        0,
        "slice eq true\nvec eq true\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "vv-bulk/mir",
        &out,
        0,
        "slice eq true\nvec eq true\n",
        "",
    );
}

/// Trait methods demanded as values: stopped at
/// conversion in the default configuration (the name
/// fallback does not serve these kinds), exact under
/// the MIR sysroot, where the value demand collects
/// the bodies.
#[test]
fn cmp_methods_as_values() {
    let src = r#"fn main() {
    let mut v = vec![4i32, 1, 3, 2];
    v.sort_by(std::cmp::Ord::cmp);
    println!("byfn {:?}", v);
    let opts = vec![Some(1), Some(2), Some(3)];
    let vals: Vec<i32> = opts.into_iter().map(Option::unwrap).collect();
    println!("mapunwrap {:?}", vals);
    let eq: fn(&String, &String) -> bool = <String as PartialEq>::eq;
    println!("fnptr {}", eq(&"a".to_string(), &"a".to_string()));
    let raw: Vec<*const i32> = vec![0x30usize as *const i32, 0x10usize as *const i32, 0x20usize as *const i32];
    let mut raw2 = raw.clone();
    raw2.sort();
    println!("rawsort {:?}", raw2.iter().map(|p| *p as usize).collect::<Vec<_>>());
    let ltf: fn(&i32, &i32) -> bool = PartialOrd::lt;
    println!("ltfn {}", ltf(&1, &2));
}
"#;
    let dir = temp_dir("fn-values");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("unknown function `std::option::Option::<T>::unwrap`"),
        "the default stop names the unserved value demand: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "fn-values/mir",
        &out,
        0,
        "byfn [1, 2, 3, 4]\n\
         mapunwrap [1, 2, 3]\n\
         fnptr true\n\
         rawsort [16, 32, 48]\n\
         ltfn true\n",
        "",
    );
}

#[test]
fn option_leaves() {
    assert_both(
        "optleaves",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct Counted(i32);
impl Drop for Counted { fn drop(&mut self) { DROPS.fetch_add(1, Ordering::SeqCst); } }
fn main() {
    let a = Some(41);
    println!("is_some {} is_none {}", a.is_some(), a.is_none());
    println!("unwrap {}", a.unwrap() + 1);
    let n: Option<i32> = None;
    println!("none {} {}", n.is_some(), n.is_none());
    let mut t = Some(Counted(7));
    let taken = t.take();
    println!("take is_none_after {} val {}", t.is_none(), taken.map(|c| c.0).unwrap_or(-1));
    println!("drops {}", DROPS.load(Ordering::SeqCst));
    let mut e: Option<Counted> = None;
    let et = e.take();
    println!("take_none {}", et.is_none());
    let s = Some("text".to_string());
    println!("unwrap str {}", s.unwrap());
    let v = Some(vec![1, 2, 3]);
    println!("unwrap vec {:?}", v.unwrap());
}
"#,
        0,
        "is_some true is_none false\n\
         unwrap 42\n\
         none false true\n\
         take is_none_after true val 7\n\
         drops 1\n\
         take_none true\n\
         unwrap str text\n\
         unwrap vec [1, 2, 3]\n",
        "",
    );
}

#[test]
fn option_unwrap_none() {
    assert_panic_both(
        "opt-unwrap-none",
        r#"fn main() {
    let n: Option<i32> = None;
    let _v = n.unwrap();
    println!("unreachable");
}
"#,
        "3:16",
        "called `Option::unwrap()` on a `None` value",
    );
}

#[test]
fn option_expect_none() {
    assert_panic_both(
        "opt-expect-none",
        r#"fn main() {
    let n: Option<i32> = None;
    let _v = n.expect("need a value");
    println!("unreachable");
}
"#,
        "3:16",
        "need a value",
    );
}

#[test]
fn result_leaves() {
    assert_both(
        "resleaves",
        r#"fn main() {
    let ok: Result<i32, String> = Ok(10);
    println!("is_ok {} is_err {}", ok.is_ok(), ok.is_err());
    println!("unwrap {}", ok.unwrap() * 2);
    let err: Result<i32, String> = Err("bad".to_string());
    println!("err {} {}", err.is_ok(), err.is_err());
    let oks: Result<String, i32> = Ok("fine".to_string());
    println!("unwrap str {}", oks.unwrap());
    let okv: Result<Vec<i32>, i32> = Ok(vec![9, 8]);
    println!("unwrap vec {:?}", okv.unwrap());
}
"#,
        0,
        "is_ok true is_err false\n\
         unwrap 20\n\
         err false true\n\
         unwrap str fine\n\
         unwrap vec [9, 8]\n",
        "",
    );
}

#[test]
fn result_unwrap_err_string() {
    assert_panic_both(
        "res-unwrap-str",
        r#"fn main() {
    let r: Result<i32, String> = Err("oops".to_string());
    let _v = r.unwrap();
    println!("unreachable");
}
"#,
        "3:16",
        "called `Result::unwrap()` on an `Err` value: \"oops\"",
    );
}

#[test]
fn result_unwrap_err_int() {
    assert_panic_both(
        "res-unwrap-int",
        r#"fn main() {
    let r: Result<i32, i32> = Err(42);
    let _v = r.unwrap();
    println!("unreachable");
}
"#,
        "3:16",
        "called `Result::unwrap()` on an `Err` value: 42",
    );
}

/// The guest-ADT error remainder (see the module
/// docs): the default configuration's model rendering
/// is pinned as it stands (a pre-existing model
/// defect, identical on the base in both
/// configurations); under the MIR sysroot the run
/// stops in the panic entry's formatting.
#[test]
fn result_unwrap_err_adt() {
    let src = r#"#[derive(Debug)]
struct MyErr(u32);
fn main() {
    let r: Result<i32, MyErr> = Err(MyErr(9));
    let _v = r.unwrap();
    println!("unreachable");
}
"#;
    let dir = temp_dir("res-unwrap-adt");
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = format!(
        "\nthread 'main' (1) panicked at {}:5:16:\ncalled `Result::unwrap()` on an `Err` value: variant 0 (9)\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
        guest.display()
    );
    let out = run_driver(&guest, &[], &[]);
    assert_run("res-unwrap-adt/default", &out, 101, "", &stderr);
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_eq!(out.status.code(), Some(2));
}
