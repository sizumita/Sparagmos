//! Bulk and iterator routes over aggregates with
//! owned fields under the MIR sysroot (phase 2,
//! Issue #1163, census family (b)-2): the
//! `CloneClone` claim's blocker (d) in the record at
//! `mir_std_deref_convert_kind` -- the last of the
//! claim's blockers, and the one that retires it.
//!
//! With the claim lifted and blockers (a)--(c)
//! cured, the routes below stopped on a transmute
//! shape judgement (`expected a value of the source
//! shape, found ADT value`): a `usize` word flatten
//! was demanded for a whole `String` aggregate read
//! at a position inside a destination element. The
//! flatten's target was exact; the body serving the
//! call was not. The element clone travels as a
//! function-item value (an iterator adapter's
//! stored `<T as Clone>::clone` pointer), and for a
//! tuple `T` that instance is a compiler-generated
//! shim: it has no Stable MIR body, so every demand
//! for it recorded "no MIR body available", and the
//! call through the value resolved by the bare
//! trait name to the first converted
//! `Clone::clone` instance in the program -- a
//! different `Self`'s body (a `Range<usize>`'s
//! derived clone in the measured program), whose
//! `*self` load read the pair buffer's first field
//! through the range shape and demanded the word
//! flatten of the `String` standing there. The
//! driver now materializes a clone shim instance's
//! body through the compiler's internal MIR at the
//! fetch layer (`convert::clone_shim_body`), so the
//! tuple's own field-wise clone body is what every
//! demand collects and every call runs. The body
//! the shim materializes builds its result through
//! field-projection writes, which leave the value
//! in the single-variant aggregate form; the
//! assignment normalisation now takes that form
//! into a tuple-typed place as the tuple value it
//! denotes -- the same arm cures the derived tuple
//! clone body's direct-clone stop, which was
//! identical in the default configuration. With
//! both judgements in place: the tuple demands
//! were never the model's to serve (it has no
//! tuple arm), so they run the shim body whether
//! or not the claim is registered. The claim
//! itself is not lifted by this lane: with it
//! experimentally lifted, the wider consumption
//! surface still has the remainders recorded as
//! blocker (e) in the same record (the `Debug`
//! walk over an iterator reference into a
//! body-built product, the zero-sized-element
//! production, and the hashbrown shape the
//! hashbrown lane's judgements cure), so the
//! battery pins the surface as shipped.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest, except the two
//! table guests: the modelled clone completes
//! their output and stops in the exit cleanup
//! (the ending the blocker (c) record names) in
//! both configurations, so they pin that ending.
//! The MIR sysroot
//! is a host artifact, not a repo one: the tests
//! locate it through `SPARAGMOS_MIR_SYSROOT`,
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
        "sparagmos-driver-clonevec-{}-{tag}",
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
/// exact exit code and stream contents.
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

/// A guest the driver refuses (exit code 2) with
/// `fragment` in its report.
fn assert_stop(tag: &str, out: &Output, fragment: &str) {
    assert_eq!(
        out.status.code(),
        Some(2),
        "guest {tag} should stop: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(fragment),
        "guest {tag} stop should name {fragment:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The bulk route over `String` elements: the
/// destination buffer's spare-capacity writes clone
/// each source element through the body.
#[test]
fn extend_from_slice_strings() {
    assert_both(
        "extend-from-slice-strings",
        r#"fn main() {
    let mut v = vec![String::from("z")];
    let more = [String::from("aa"), String::from("bbb"), String::from("c")];
    v.extend_from_slice(&more);
    let total: usize = v.iter().map(|s| s.len()).sum();
    println!("len={} total={} v={:?}", v.len(), total, v);
}
"#,
        0,
        "len=4 total=7 v=[\"z\", \"aa\", \"bbb\", \"c\"]\n",
        "",
    );
}

/// The bulk route over tuple elements: each element
/// clone is the tuple shim's field-wise body.
#[test]
fn extend_from_slice_pairs() {
    assert_both(
        "extend-from-slice-pairs",
        r#"fn main() {
    let mut v: Vec<(String, i32)> = Vec::new();
    let more = [(String::from("aa"), 1), (String::from("bbb"), 2)];
    v.extend_from_slice(&more);
    let total: i32 = v.iter().map(|p| p.0.len() as i32 + p.1).sum();
    println!("len={} total={} second={}", v.len(), total, v[1].0);
}
"#,
        0,
        "len=2 total=8 second=bbb\n",
        "",
    );
}

/// `Vec::clone_from` over tuple elements whose first
/// field owns a buffer.
#[test]
fn vec_clone_from_tuple_elements() {
    assert_both(
        "vec-clone-from-tuples",
        r#"fn main() {
    let src: Vec<(Vec<u8>, u32, bool)> = vec![
        (vec![1, 2, 3], 10, true),
        (vec![4, 5], 20, false),
        (vec![6], 30, true),
    ];
    let mut dst: Vec<(Vec<u8>, u32, bool)> = vec![(vec![9], 0, false)];
    dst.clone_from(&src);
    let total: usize = dst.iter().map(|e| e.0.len()).sum();
    let words: u32 = dst.iter().map(|e| e.1).sum();
    println!("len={} total={} words={} e0={:?} e1={:?}", dst.len(), total, words, dst[0].1, dst[1].1);
}
"#,
        0,
        "len=3 total=6 words=60 e0=10 e1=20\n",
        "",
    );
}

/// The iterator routes over pairs: `collect` through
/// the map-cloned adapter (the stored function-item
/// value whose demand found the shim), and `extend`
/// over the same adapter.
#[test]
fn pair_iterator_collect_extend() {
    assert_both(
        "pair-collect-extend",
        r#"fn main() {
    let src: Vec<(String, i32)> = vec![
        (String::from("one"), 1),
        (String::from("two"), 2),
        (String::from("three"), 3),
    ];
    let collected: Vec<(String, i32)> = src.iter().cloned().collect();
    let csum: i32 = collected.iter().map(|p| p.0.len() as i32 + p.1).sum();
    let mut extended: Vec<(String, i32)> = Vec::new();
    extended.extend(src.iter().cloned());
    let esum: i32 = extended.iter().map(|p| p.0.len() as i32 + p.1).sum();
    println!("c={} {} e={} {} {:?}", csum, collected.len(), esum, extended.len(), collected);
}
"#,
        0,
        "c=17 3 e=17 3 [(\"one\", 1), (\"two\", 2), (\"three\", 3)]\n",
        "",
    );
}

/// A slice iterator's `cloned` over pairs, the
/// function-item route in its direct form.
#[test]
fn slice_iter_cloned_pairs() {
    assert_both(
        "slice-iter-cloned-pairs",
        r#"fn main() {
    let src: [(String, i32); 2] = [(String::from("aa"), 1), (String::from("b"), 2)];
    let out: Vec<(String, i32)> = src.iter().cloned().collect();
    let total: i32 = out.iter().map(|p| p.0.len() as i32 * p.1).sum();
    println!("len={} total={} first={}", out.len(), total, out[0].0);
}
"#,
        0,
        "len=2 total=4 first=aa\n",
        "",
    );
}

/// `Vec::clone` of a vector whose elements are
/// tuples with a buffer-owning field.
#[test]
fn tuple_vec_clone() {
    assert_both(
        "tuple-vec-clone",
        r#"fn main() {
    let v: Vec<(Vec<u8>, u32, bool)> = vec![
        (vec![1, 2, 3], 10, true),
        (vec![4, 5], 20, false),
    ];
    let c = v.clone();
    let total: usize = c.iter().map(|e| e.0.len() + e.1 as usize).sum();
    println!("len={} total={}", c.len(), total);
}
"#,
        0,
        "len=2 total=35\n",
        "",
    );
}

/// Slice index reads of a popped `Vec` clone's
/// elements.
#[test]
fn popped_vec_clone_slice_index() {
    assert_both(
        "popped-vec-clone-index",
        r#"fn main() {
    let v = vec![String::from("aa"), String::from("bbb"), String::from("c"), String::from("dddd")];
    let mut c = v.clone();
    let popped = c.pop();
    let s: &[String] = &c[..];
    let total: usize = s.iter().map(|x| x.len()).sum();
    println!("popped={:?} first={} second={} total={}", popped, s[0], s[1], total);
}
"#,
        0,
        "popped=Some(\"dddd\") first=aa second=bbb total=6\n",
        "",
    );
}

/// The direct tuple clone: the shim body's result,
/// built through field writes, stores into the
/// tuple-typed place as a tuple value. (In the
/// default configuration the derived body takes the
/// same form and the same arm serves it.)
#[test]
fn tuple_clone_direct() {
    assert_both(
        "tuple-clone-direct",
        r#"fn main() {
    let p: (String, i32) = (String::from("one"), 1);
    let c = p.clone();
    println!("c={} {} p0={}", c.0, c.1, p.0);
}
"#,
        0,
        "c=one 1 p0=one\n",
        "",
    );
}

/// `Vec::clone` over pair elements, consumed by
/// iteration and index reads.
#[test]
fn vec_of_pairs_clone() {
    assert_both(
        "vec-of-pairs-clone",
        r#"fn main() {
    let v: Vec<(String, i32)> = vec![(String::from("aa"), 1), (String::from("bbb"), 2)];
    let c = v.clone();
    let total: i32 = c.iter().map(|p| p.0.len() as i32 + p.1).sum();
    println!("len={} total={} s={}", c.len(), total, c[1].0.len());
}
"#,
        0,
        "len=2 total=8 s=3\n",
        "",
    );
}

/// The split form of the guest below: the default
/// configuration prints the full native stdout and
/// stops in the exit cleanup, while the body-served
/// (MIR) configuration completes native-exact.
fn assert_prints_then_stops_default_mir_exact(
    tag: &str,
    src: &str,
    stdout: &str,
    fragment: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        stdout,
        "guest {tag}/default printed the wrong stdout"
    );
    assert_stop(&format!("{tag}/default"), &out, fragment);
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(&format!("{tag}/mir"), &out, 0, stdout, "");
}

/// The hashbrown table surface of blocker (c),
/// consumed after the clone: iteration,
/// `contains_key` and `get` over the cloned map.
/// The modelled clone completes the guest's own
/// output and stops in the exit cleanup (the
/// ending the (c) record names) in the default
/// configuration; with the claim retired the
/// body-served configuration completes the guest
/// native-exact, exit cleanup included.
#[test]
fn hashmap_clone_consumption() {
    assert_prints_then_stops_default_mir_exact(
        "hashmap-clone-consume",
        r#"use std::collections::HashMap;
fn main() {
    let mut m: HashMap<String, u32> = HashMap::new();
    m.insert("alpha".to_string(), 1);
    m.insert("beta".to_string(), 2);
    m.insert("gamma".to_string(), 3);
    let c = m.clone();
    let mut total = 0u32;
    for (_, v) in c.iter() {
        total += *v;
    }
    println!(
        "len={} total={} has={} get={}",
        c.len(),
        total,
        c.contains_key("beta"),
        c.get("gamma").copied().unwrap_or(0)
    );
}
"#,
        "len=3 total=6 has=true get=3\n",
        "reference into a live allocation, found reference into freed allocation",
    );
}

/// The equality walk over a cloned map (the
/// `PartialEq::eq` consumption (c) named) and a
/// cloned set consumed through its own iterator.
/// Both halves end as the map guest above does.
#[test]
fn hashmap_clone_eq_and_set_into_iter() {
    assert_prints_then_stops_default_mir_exact(
        "hashmap-clone-eq-set",
        r#"use std::collections::{HashMap, HashSet};
fn main() {
    let mut m: HashMap<String, u32> = HashMap::new();
    m.insert("alpha".to_string(), 1);
    m.insert("beta".to_string(), 2);
    let c = m.clone();
    println!("eq={} ne={}", m == c, m != c);
    let mut s: HashSet<String> = HashSet::new();
    s.insert("one".to_string());
    s.insert("two".to_string());
    s.insert("three".to_string());
    let sc = s.clone();
    let mut total = 0usize;
    for x in sc.into_iter() {
        total += x.len();
    }
    println!("set_total={}", total);
}
"#,
        "eq=true ne=false\nset_total=11\n",
        "reference into a live allocation, found reference into freed allocation",
    );
}
