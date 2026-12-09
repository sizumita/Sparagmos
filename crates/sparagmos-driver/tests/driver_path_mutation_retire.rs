//! The `PathBuf` mutation family under a MIR sysroot,
//! end to end: with a MIR sysroot configured
//! (`--mir-sysroot`), the mutation claims are retired --
//! `PathBuf::new` / `with_capacity`, `push`,
//! `set_file_name`, `Path::_join`, the `std::sys::path`
//! `absolute` entry, `pop` and `set_extension` are
//! converted from the sysroot's MIR and executed by the
//! interpreter over the real `PathBuf` layout. Three
//! denomination judgements carry them (see
//! `mir_std_path_kind`): the fat length survives field
//! steps into an unsized slice tail, so `_push`'s
//! separator scan prices its constant index; the
//! element-block projection translation folds byte
//! displacements behind element and field steps, so the
//! backward component scans read the buffer's own
//! storage; and an element block's address prices
//! through the same translation, so `_set_extension`'s
//! truncate length -- pointer address arithmetic --
//! lands on the stem end. `with_extension` has
//! since retired as well (the
//! `driver_withcap_buffer` battery): over the
//! buffer form its body builds -- a `with_capacity`
//! allocation filled by an unchecked extend's bulk
//! copy -- the stem scan's two-byte load composes
//! through the byte view's indexed array load over
//! byte-denominated element blocks, and the stem
//! end's address prices at the block's base through
//! the position-zero wrapper chain, so its guest
//! below is body-served under the MIR sysroot and
//! model-served in the default configuration, and
//! asserts they agree.
//!
//! The MIR sysroot is a host artifact, not a repo one: the
//! tests locate it through `SPARAGMOS_MIR_SYSROOT`, falling
//! back to `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay the
//! default one). The default-configuration tests need no
//! sysroot and always run: the same guests print the same
//! text with no MIR sysroot configured (the models serve
//! the family there). Guest arguments are runtime values
//! (`std::hint::black_box` keeps rustc from folding the
//! operations into constants).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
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
        "sparagmos-driver-path-mutation-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The MIR sysroot to test against, when this host has one.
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

fn run_driver(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Run `src` under the MIR sysroot and require success with
/// exactly `expected` on stdout. Skips (returns) when the
/// host has no MIR sysroot.
fn assert_mir_output(tag: &str, src: &str, expected: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong text"
    );
}

/// Run `src` with no MIR sysroot and require success with
/// exactly `expected` on stdout.
fn assert_default_output(tag: &str, src: &str, expected: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong text"
    );
}

const PUSH_GUEST: &str = r#"
use std::path::PathBuf;
fn main() {
    let mut b = PathBuf::from(std::hint::black_box("root/dir"));
    b.push(std::hint::black_box("leaf"));
    println!("1:{}", b.display());
    let mut c = PathBuf::from(std::hint::black_box("root/"));
    c.push(std::hint::black_box("leaf"));
    println!("2:{}", c.display());
    let mut d = PathBuf::new();
    d.push(std::hint::black_box(""));
    println!("3:[{}]", d.display());
}
"#;
const PUSH_EXPECTED: &str = r#"1:root/dir/leaf
2:root/leaf
3:[]
"#;
#[test]
fn push_sources_run_std_mir() {
    assert_mir_output("push_sources", PUSH_GUEST, PUSH_EXPECTED);
}

#[test]
fn push_sources_default_config() {
    assert_default_output("push_sources-default", PUSH_GUEST, PUSH_EXPECTED);
}

const POP_GUEST: &str = r#"
use std::path::PathBuf;
fn main() {
    let mut b = PathBuf::from(std::hint::black_box("a/b/c"));
    println!("p1:{}:{}", b.pop(), b.display());
    println!("p2:{}:{}", b.pop(), b.display());
    println!("p3:{}:{}", b.pop(), b.display());
    println!("p4:{}:[{}]", b.pop(), b.display());
    let mut r = PathBuf::from(std::hint::black_box("/a/b"));
    println!("r1:{}:{}", r.pop(), r.display());
    println!("r2:{}:{}", r.pop(), r.display());
    println!("r3:{}:[{}]", r.pop(), r.display());
}
"#;
const POP_EXPECTED: &str = r#"p1:true:a/b
p2:true:a
p3:true:
p4:false:[]
r1:true:/a
r2:true:/
r3:false:[/]
"#;
#[test]
fn pop_chains_run_std_mir() {
    assert_mir_output("pop_chains", POP_GUEST, POP_EXPECTED);
}

#[test]
fn pop_chains_default_config() {
    assert_default_output("pop_chains-default", POP_GUEST, POP_EXPECTED);
}

const SET_EXT_GUEST: &str = r#"
use std::path::PathBuf;
fn main() {
    let mut b = PathBuf::from(std::hint::black_box("a/b.txt"));
    println!("s1:{}:{}", b.set_extension(std::hint::black_box("rs")), b.display());
    println!("s2:{}:{}", b.set_extension(std::hint::black_box("")), b.display());
    let mut c = PathBuf::from(std::hint::black_box("a/b"));
    println!("s3:{}:{}", c.set_extension(std::hint::black_box("md")), c.display());
    let mut d = PathBuf::from(std::hint::black_box("a/.hidden"));
    println!("s4:{}:{}", d.set_extension(std::hint::black_box("x")), d.display());
}
"#;
const SET_EXT_EXPECTED: &str = r#"s1:true:a/b.rs
s2:true:a/b
s3:true:a/b.md
s4:true:a/.hidden.x
"#;
#[test]
fn set_extension_edges_run_std_mir() {
    assert_mir_output("set_extension_edges", SET_EXT_GUEST, SET_EXT_EXPECTED);
}

#[test]
fn set_extension_edges_default_config() {
    assert_default_output("set_extension_edges-default", SET_EXT_GUEST, SET_EXT_EXPECTED);
}

const CHAIN_GUEST: &str = r#"
use std::path::{Path, PathBuf};
fn main() {
    let mut b = PathBuf::new();
    b.push(std::hint::black_box("a"));
    b.push(std::hint::black_box("b/c.txt"));
    println!("1:{}", b.display());
    let j = Path::new(std::hint::black_box("x/y")).join(std::hint::black_box("z.rs"));
    println!("2:{}", j.display());
    let mut c = j.clone();
    c.set_file_name(std::hint::black_box("w.md")); println!("3:{}", c.display());
    println!("4:{}:{}", c.pop(), c.display());
    println!("5:{}:{}", c.set_extension(std::hint::black_box("tar.gz")), c.display());
    println!("6:{}", std::path::absolute(std::hint::black_box("rel/p")).unwrap().ends_with("rel/p"));
    let mut d = PathBuf::from(std::hint::black_box("/rooted//trail/"));
    d.push(std::hint::black_box(".."));
    println!("7:{}", d.display());
    println!("8:{}:{}", d.pop(), d.display());
    let mut e = PathBuf::from(std::hint::black_box("noext"));
    println!("9:{}:{}", e.set_extension(std::hint::black_box("x")), e.display());
    let mut f = PathBuf::from(std::hint::black_box(".hidden"));
    println!("10:{}:{}", f.set_extension(std::hint::black_box("x")), f.display());
    let mut g = PathBuf::from(std::hint::black_box("a/.."));
    println!("11:{}:{}", g.pop(), g.display());
}
"#;
const CHAIN_EXPECTED: &str = r#"1:a/b/c.txt
2:x/y/z.rs
3:x/y/w.md
4:true:x/y
5:true:x/y.tar.gz
6:true
7:/rooted//trail/..
8:true:/rooted//trail
9:true:noext.x
10:true:.hidden.x
11:true:a
"#;
#[test]
fn mutation_chain_run_std_mir() {
    assert_mir_output("mutation_chain", CHAIN_GUEST, CHAIN_EXPECTED);
}

#[test]
fn mutation_chain_default_config() {
    assert_default_output("mutation_chain-default", CHAIN_GUEST, CHAIN_EXPECTED);
}

const ABSOLUTE_GUEST: &str = r#"
fn main() {
    let a = std::path::absolute(std::hint::black_box("rel/file.txt")).unwrap();
    let cwd = std::env::current_dir().unwrap();
    println!("cwd-eq:{}", a == cwd.join("rel/file.txt"));
    println!("abs:{}", a.is_absolute());
    let b = std::path::absolute(std::hint::black_box("/already/abs")).unwrap();
    println!("b:{}", b.display());
}
"#;
const ABSOLUTE_EXPECTED: &str = r#"cwd-eq:true
abs:true
b:/already/abs
"#;
#[test]
fn absolute_paths_run_std_mir() {
    assert_mir_output("absolute_paths", ABSOLUTE_GUEST, ABSOLUTE_EXPECTED);
}

#[test]
fn absolute_paths_default_config() {
    assert_default_output("absolute_paths-default", ABSOLUTE_GUEST, ABSOLUTE_EXPECTED);
}

const WITH_EXT_GUEST: &str = r#"
use std::path::Path;
fn main() {
    let p = Path::new(std::hint::black_box("a/b.txt"));
    println!("1:{}", p.with_extension(std::hint::black_box("rs")).display());
    println!("2:{}", p.with_extension(std::hint::black_box("")).display());
    let q = Path::new(std::hint::black_box("dir/name"));
    println!("3:{}", q.with_extension(std::hint::black_box("tar.gz")).display());
}
"#;
const WITH_EXT_EXPECTED: &str = r#"1:a/b.rs
2:a/b
3:dir/name.tar.gz
"#;
#[test]
fn with_extension_run_std_mir() {
    assert_mir_output("with_extension", WITH_EXT_GUEST, WITH_EXT_EXPECTED);
}

#[test]
fn with_extension_default_config() {
    assert_default_output("with_extension-default", WITH_EXT_GUEST, WITH_EXT_EXPECTED);
}

