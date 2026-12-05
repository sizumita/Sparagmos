//! Collect-built vectors under the MIR sysroot: the
//! nested collect entry (`SpecFromIterNested::from_iter`,
//! in its default and `TrustedLen` impls) is retired from
//! the claim registry, so a `collect::<Vec<_>>()` runs
//! std's own body -- `Vec::with_capacity`, the unrolled
//! first-element write through the raw buffer pointer,
//! `set_len`, and the `spec_extend` chain -- and the
//! vector it builds reads back in its real form.
//!
//! The blocker the retirement first measured was a
//! demote-seed defect in that chain. The first-element
//! write is denominated as an element position (an index
//! step under the element type), and the element it
//! carries can arrive in a modelled form -- a string in
//! its abstract form, when the producer is a modelled
//! entry such as `ToString::to_string`. The element
//! write's index arm declined such a value (the codec
//! cannot encode the abstract form), unlike its
//! byte-offset sibling arm, which shapes the value into
//! the element type's aggregate form first. The write
//! therefore fell to the demote, whose fiction was seeded
//! from the uninitialised hole patched with the single
//! written element: the block's held form became a
//! one-element tuple holding the first element in its
//! modelled form, and a later string element read (the
//! length read of `String::len`'s real body, `_1.*.0.1`)
//! stopped over it. The index arm now applies the same
//! shaping rescue as the byte-offset arm, so the element
//! is stored in guest memory in its aggregate form and
//! the block never demotes.
//!
//! The in-place collect entry (`from_iter_in_place`)
//! keeps the shared model in the default configuration;
//! under the MIR sysroot its body chain (the `SourceIter`
//! / `in_place_collect` machinery) is demanded behind the
//! function-pointer constant that selects it, and the
//! real bodies run — the family `driver_collect_in_place`
//! pins, including the allocation reuse that route makes
//! observable. The in-place guest below pins that the
//! route keeps serving native-identical results in both
//! configurations.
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
        "sparagmos-driver-collect-nested-{}-{tag}",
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

/// The demote-seed repro: a one-element collect of
/// strings over a `Map` source, whose elements a modelled
/// producer (`ToString::to_string`) hands over in their
/// abstract form. The first-element write of the real
/// nested-collect body carries that form into the fresh
/// buffer; the built vector's element then reads back
/// through `String::len`'s real body.
const MAP_STRING_SINGLE_GUEST: &str = r#"fn main() {
    let v: Vec<String> = "x".chars().map(|c| c.to_string()).collect();
    println!("len={}", v.len());
    println!("v0={} len={}", v[0], v[0].len());
    println!("done");
}
"#;

#[test]
fn map_string_collect_single_element() {
    assert_both(
        "mapstrsingle",
        MAP_STRING_SINGLE_GUEST,
        "len=1\nv0=x len=1\ndone\n",
    );
}

/// A `Map`-source collect of strings with several
/// elements: consuming reads of every element, a `join`
/// over the collect-built buffer, and its `Debug` form.
const MAP_STRING_READS_GUEST: &str = r#"fn main() {
    let v: Vec<String> = "abc".chars().map(|c| c.to_string()).collect();
    println!("len={}", v.len());
    for s in &v {
        println!("s={} len={}", s, s.len());
    }
    println!("joined={}", v.join("-"));
    println!("debug={:?}", v);
    println!("done");
}
"#;

#[test]
fn map_string_collect_element_reads() {
    assert_both(
        "mapstrreads",
        MAP_STRING_READS_GUEST,
        "len=3\ns=a len=1\ns=b len=1\ns=c len=1\njoined=a-b-c\ndebug=[\"a\", \"b\", \"c\"]\ndone\n",
    );
}

/// The `TrustedLen` impl of the nested entry: a `Map`
/// over a range (a trusted-length source) collected into
/// strings, read back by shared iteration.
const TRUSTED_LEN_MAP_GUEST: &str = r#"fn main() {
    let v: Vec<String> = (0..3).map(|i| format!("item{}", i)).collect();
    println!("len={}", v.len());
    for s in &v {
        println!("s={} len={}", s, s.len());
    }
    println!("done");
}
"#;

#[test]
fn trusted_len_map_collect() {
    assert_both(
        "trustedlenmap",
        TRUSTED_LEN_MAP_GUEST,
        "len=3\ns=item0 len=5\ns=item1 len=5\ns=item2 len=5\ndone\n",
    );
}

/// The default impl of the nested entry over a source
/// with no trusted length (a `Filter` under the `Map`):
/// the unrolled first-element write and the `spec_extend`
/// chain build the vector.
const DEFAULT_NESTED_GUEST: &str = r#"fn main() {
    let v: Vec<String> = (0..6).filter(|i| i % 2 == 0).map(|i| format!("n{}", i)).collect();
    println!("len={}", v.len());
    for s in &v {
        println!("s={} len={}", s, s.len());
    }
    println!("done");
}
"#;

#[test]
fn default_nested_collect() {
    assert_both(
        "defaultnested",
        DEFAULT_NESTED_GUEST,
        "len=3\ns=n0 len=2\ns=n2 len=2\ns=n4 len=2\ndone\n",
    );
}

/// The direct entries the retirement was measured
/// against: a collect of `Vec<Vec<u32>>` from a
/// `vec::IntoIter` source, and a collect from a range.
const DIRECT_ENTRIES_GUEST: &str = r#"fn main() {
    let src: Vec<Vec<u32>> = vec![vec![1], vec![2, 3]];
    let v: Vec<Vec<u32>> = src.into_iter().collect();
    println!("outer len={}", v.len());
    let r: Vec<u32> = (0..4).collect();
    println!("range len={} sum={}", r.len(), r.iter().sum::<u32>());
    println!("done");
}
"#;

#[test]
fn direct_collect_entries() {
    assert_both(
        "directentries",
        DIRECT_ENTRIES_GUEST,
        "outer len=2\nrange len=4 sum=6\ndone\n",
    );
}

/// The in-place entry's route: a collect whose source is
/// a vector's own iterator under a `Map` (an
/// `InPlaceIterable` source). The entry keeps the shared
/// model through the conversion pre-emption in the
/// default configuration and runs its real body chain
/// under the MIR sysroot; its results stay
/// native-identical in both.
const IN_PLACE_GUEST: &str = r#"fn main() {
    let src: Vec<String> = vec![String::from("aa"), String::from("bbb")];
    let v: Vec<String> = src.into_iter().map(|s| s).collect();
    println!("len={}", v.len());
    println!("v0={} len={}", v[0], v[0].len());
    println!("v1={} len={}", v[1], v[1].len());
    println!("done");
}
"#;

#[test]
fn in_place_collect_entry() {
    assert_both(
        "inplace",
        IN_PLACE_GUEST,
        "len=2\nv0=aa len=2\nv1=bbb len=3\ndone\n",
    );
}

/// Reads of a collect-built vector through further real
/// bodies: a second collect whose closure reads the
/// first vector's string lengths, and a nested collect
/// whose elements are themselves collect-built vectors.
const COLLECT_BUILT_READS_GUEST: &str = r#"fn main() {
    let v: Vec<String> = (0..3).map(|i| format!("n{}", i)).collect();
    let lens: Vec<usize> = v.iter().map(|s| s.len()).collect();
    println!("lens={:?}", lens);
    let w: Vec<Vec<String>> = (0..2).map(|i| (0..2).map(|j| format!("{}_{}", i, j)).collect::<Vec<String>>()).collect();
    println!("outer len={}", w.len());
    println!("w00={} len={}", w[0][0], w[0][0].len());
    println!("w11={} len={}", w[1][1], w[1][1].len());
    println!("done");
}
"#;

#[test]
fn collect_built_vector_reads() {
    assert_both(
        "collectbuiltreads",
        COLLECT_BUILT_READS_GUEST,
        "lens=[2, 2, 2]\nouter len=2\nw00=0_0 len=3\nw11=1_1 len=3\ndone\n",
    );
}
