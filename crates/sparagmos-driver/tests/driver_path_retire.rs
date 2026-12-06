//! The path surface under a MIR sysroot, end to end:
//! with a MIR sysroot configured (`--mir-sysroot`), the
//! path family's query claims are retired -- the prefix
//! queries, the absoluteness query, the metadata queries,
//! the `components` constructor, the `Path` -> `PathBuf`
//! conversion and the `std::sys::path` `absolute` entry
//! are converted from the sysroot's MIR and executed by
//! the interpreter, over the real `PathBuf` layout (an
//! `OsString` over the `Vec<u8>` storage). The extraction
//! and mutation entries stay claimed even under the
//! sysroot (their collected bodies stop on shapes the
//! modelled entries serve; see `mir_std_path_kind`), so
//! the guests below exercise the two arrangements side by
//! side and assert they agree. These tests assert the
//! exact stdout of guests whose path arguments are
//! runtime values (`std::hint::black_box` keeps rustc
//! from folding the operations into constants, which
//! would not exercise the machinery).
//!
//! The MIR sysroot is a host artifact, not a repo one: the
//! tests locate it through `SPARAGMOS_MIR_SYSROOT`, falling
//! back to `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay the
//! default one). The default-configuration tests at the end
//! need no sysroot and always run: the same guests print
//! the same text with no MIR sysroot configured (the models
//! serve the family there).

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
        "sparagmos-driver-path-retire-{}-{tag}",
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

const EXTRACTION_GUEST: &str = r#"
use std::path::Path;

fn main() {
    let samples = [
        "/foo/bar/baz.txt", "/foo/bar/", "/", "", "foo", ".hidden", "a/b/..",
        "a//b", "foo.tar.gz", ".", "..", "/a/b/c/", "x.", ".a.b", "a/b/c.d.e",
    ];
    for s in samples {
        let s = std::hint::black_box(s);
        let p = Path::new(s);
        println!(
            "P{:?} parent={:?} name={:?} stem={:?} ext={:?} abs={}",
            s,
            p.parent().map(|x| x.as_os_str()),
            p.file_name(),
            p.file_stem(),
            p.extension(),
            p.is_absolute()
        );
    }
}
"#;

const EXTRACTION_EXPECTED: &str = r#"P"/foo/bar/baz.txt" parent=Some("/foo/bar") name=Some("baz.txt") stem=Some("baz") ext=Some("txt") abs=true
P"/foo/bar/" parent=Some("/foo") name=Some("bar") stem=Some("bar") ext=None abs=true
P"/" parent=None name=None stem=None ext=None abs=true
P"" parent=None name=None stem=None ext=None abs=false
P"foo" parent=Some("") name=Some("foo") stem=Some("foo") ext=None abs=false
P".hidden" parent=Some("") name=Some(".hidden") stem=Some(".hidden") ext=None abs=false
P"a/b/.." parent=Some("a/b") name=None stem=None ext=None abs=false
P"a//b" parent=Some("a") name=Some("b") stem=Some("b") ext=None abs=false
P"foo.tar.gz" parent=Some("") name=Some("foo.tar.gz") stem=Some("foo.tar") ext=Some("gz") abs=false
P"." parent=Some("") name=None stem=None ext=None abs=false
P".." parent=Some("") name=None stem=None ext=None abs=false
P"/a/b/c/" parent=Some("/a/b") name=Some("c") stem=Some("c") ext=None abs=true
P"x." parent=Some("") name=Some("x.") stem=Some("x") ext=Some("") abs=false
P".a.b" parent=Some("") name=Some(".a.b") stem=Some(".a") ext=Some("b") abs=false
P"a/b/c.d.e" parent=Some("a/b") name=Some("c.d.e") stem=Some("c.d") ext=Some("e") abs=false
"#;

#[test]
fn extraction_edge_cases_run_std_mir() {
    assert_mir_output("extraction", EXTRACTION_GUEST, EXTRACTION_EXPECTED);
}

#[test]
fn extraction_edge_cases_default_config() {
    assert_default_output("extraction-default", EXTRACTION_GUEST, EXTRACTION_EXPECTED);
}

const COMPONENTS_GUEST: &str = r#"
use std::path::{Path, PathBuf};

fn main() {
    for s in ["/foo/bar/../baz", "a//b/", "/", "", ".", "../x", "foo/./bar", "/a/b/c"] {
        let s = std::hint::black_box(s);
        let p = Path::new(s);
        let comps: Vec<String> = p.components().map(|c| format!("{:?}", c)).collect();
        println!("C{:?} = {comps:?}", s);
        let rev: Vec<String> = p.components().rev().map(|c| format!("{:?}", c)).collect();
        println!("R{:?} = {rev:?}", s);
        println!("N{:?} = {}", s, p.components().count());
        let anc: Vec<String> = p.ancestors().map(|a| format!("{a:?}")).collect();
        println!("A{:?} = {anc:?}", s);
    }
}
"#;

const COMPONENTS_EXPECTED: &str = r#"C"/foo/bar/../baz" = ["RootDir", "Normal(\"foo\")", "Normal(\"bar\")", "ParentDir", "Normal(\"baz\")"]
R"/foo/bar/../baz" = ["Normal(\"baz\")", "ParentDir", "Normal(\"bar\")", "Normal(\"foo\")", "RootDir"]
N"/foo/bar/../baz" = 5
A"/foo/bar/../baz" = ["\"/foo/bar/../baz\"", "\"/foo/bar/..\"", "\"/foo/bar\"", "\"/foo\"", "\"/\""]
C"a//b/" = ["Normal(\"a\")", "Normal(\"b\")"]
R"a//b/" = ["Normal(\"b\")", "Normal(\"a\")"]
N"a//b/" = 2
A"a//b/" = ["\"a//b/\"", "\"a\"", "\"\""]
C"/" = ["RootDir"]
R"/" = ["RootDir"]
N"/" = 1
A"/" = ["\"/\""]
C"" = []
R"" = []
N"" = 0
A"" = ["\"\""]
C"." = ["CurDir"]
R"." = ["CurDir"]
N"." = 1
A"." = ["\".\"", "\"\""]
C"../x" = ["ParentDir", "Normal(\"x\")"]
R"../x" = ["Normal(\"x\")", "ParentDir"]
N"../x" = 2
A"../x" = ["\"../x\"", "\"..\"", "\"\""]
C"foo/./bar" = ["Normal(\"foo\")", "Normal(\"bar\")"]
R"foo/./bar" = ["Normal(\"bar\")", "Normal(\"foo\")"]
N"foo/./bar" = 2
A"foo/./bar" = ["\"foo/./bar\"", "\"foo\"", "\"\""]
C"/a/b/c" = ["RootDir", "Normal(\"a\")", "Normal(\"b\")", "Normal(\"c\")"]
R"/a/b/c" = ["Normal(\"c\")", "Normal(\"b\")", "Normal(\"a\")", "RootDir"]
N"/a/b/c" = 4
A"/a/b/c" = ["\"/a/b/c\"", "\"/a/b\"", "\"/a\"", "\"/\""]
"#;

const COMPONENTS_MIR_EXPECTED: &str = r#"C"/foo/bar/../baz" = ["RootDir", "Normal(\"foo\")", "Normal(\"bar\")", "ParentDir", "Normal(\"baz\")"]
R"/foo/bar/../baz" = ["Normal(\"baz\")", "ParentDir", "Normal(\"bar\")", "Normal(\"foo\")", "RootDir"]
N"/foo/bar/../baz" = 5
A"/foo/bar/../baz" = ["\"/foo/bar/../baz\"", "\"/foo/bar/..\"", "\"/foo/bar\"", "\"/foo\"", "\"/\""]
I"/foo/bar/../baz" = ["\"/\"", "\"foo\"", "\"bar\"", "\"..\"", "\"baz\""]
C"a//b/" = ["Normal(\"a\")", "Normal(\"b\")"]
R"a//b/" = ["Normal(\"b\")", "Normal(\"a\")"]
N"a//b/" = 2
A"a//b/" = ["\"a//b/\"", "\"a\"", "\"\""]
I"a//b/" = ["\"a\"", "\"b\""]
C"/" = ["RootDir"]
R"/" = ["RootDir"]
N"/" = 1
A"/" = ["\"/\""]
I"/" = ["\"/\""]
C"" = []
R"" = []
N"" = 0
A"" = ["\"\""]
I"" = []
C"." = ["CurDir"]
R"." = ["CurDir"]
N"." = 1
A"." = ["\".\"", "\"\""]
I"." = ["\".\""]
C"../x" = ["ParentDir", "Normal(\"x\")"]
R"../x" = ["Normal(\"x\")", "ParentDir"]
N"../x" = 2
A"../x" = ["\"../x\"", "\"..\"", "\"\""]
I"../x" = ["\"..\"", "\"x\""]
C"foo/./bar" = ["Normal(\"foo\")", "Normal(\"bar\")"]
R"foo/./bar" = ["Normal(\"bar\")", "Normal(\"foo\")"]
N"foo/./bar" = 2
A"foo/./bar" = ["\"foo/./bar\"", "\"foo\"", "\"\""]
I"foo/./bar" = ["\"foo\"", "\"bar\""]
C"/a/b/c" = ["RootDir", "Normal(\"a\")", "Normal(\"b\")", "Normal(\"c\")"]
R"/a/b/c" = ["Normal(\"c\")", "Normal(\"b\")", "Normal(\"a\")", "RootDir"]
N"/a/b/c" = 4
A"/a/b/c" = ["\"/a/b/c\"", "\"/a/b\"", "\"/a\"", "\"/\""]
I"/a/b/c" = ["\"/\"", "\"a\"", "\"b\"", "\"c\""]
"#;

#[test]
fn components_walk_std_mir() {
    assert_mir_output("components-mir", COMPONENTS_MIR_GUEST, COMPONENTS_MIR_EXPECTED);
}

/// The components walk under the MIR sysroot, additionally
/// covering `Path::iter` (whose `into_iter` the modelled
/// machine does not serve in the default configuration).
const COMPONENTS_MIR_GUEST: &str = r#"
use std::path::{Path, PathBuf};

fn main() {
    for s in ["/foo/bar/../baz", "a//b/", "/", "", ".", "../x", "foo/./bar", "/a/b/c"] {
        let s = std::hint::black_box(s);
        let p = Path::new(s);
        let comps: Vec<String> = p.components().map(|c| format!("{:?}", c)).collect();
        println!("C{:?} = {comps:?}", s);
        let rev: Vec<String> = p.components().rev().map(|c| format!("{:?}", c)).collect();
        println!("R{:?} = {rev:?}", s);
        println!("N{:?} = {}", s, p.components().count());
        let anc: Vec<String> = p.ancestors().map(|a| format!("{a:?}")).collect();
        println!("A{:?} = {anc:?}", s);
        let it: Vec<String> = p.iter().map(|o| format!("{o:?}")).collect();
        println!("I{:?} = {it:?}", s);
    }
}
"#;

#[test]
fn components_walk_default_config() {
    assert_default_output("components-default", COMPONENTS_GUEST, COMPONENTS_EXPECTED);
}

const PREFIX_GUEST: &str = r#"
use std::path::Path;

fn main() {
    let base = Path::new(std::hint::black_box("/a/b/c"));
    println!("sw1={} sw2={} ew1={} ew2={}",
        base.starts_with("/a/b"), base.starts_with("/a/x"),
        base.ends_with("b/c"), base.ends_with("x"));
    println!("sw3={} sw4={} sw5={}",
        Path::new("a/b").starts_with("a"), Path::new("/").starts_with("/"),
        Path::new("/a/b").starts_with("a/b"));
    println!("ew3={} ew4={}",
        Path::new("a/b").ends_with("a/b"), Path::new("").ends_with(""));
}
"#;

const PREFIX_EXPECTED: &str = r#"sw1=true sw2=false ew1=true ew2=false
sw3=true sw4=true sw5=false
ew3=true ew4=true
"#;

#[test]
fn prefix_queries_run_std_mir() {
    assert_mir_output("prefix", PREFIX_GUEST, PREFIX_EXPECTED);
}

#[test]
fn prefix_queries_default_config() {
    assert_default_output("prefix-default", PREFIX_GUEST, PREFIX_EXPECTED);
}

const MUTATION_GUEST: &str = r#"
use std::path::{Path, PathBuf};

fn main() {
    let mut buf = PathBuf::new();
    buf.push(std::hint::black_box("foo"));
    buf.push("/abs");
    println!("push_abs={buf:?}");
    buf.push("rel");
    println!("push_rel={buf:?}");
    println!("pop1={} now={buf:?}", buf.pop());
    println!("pop2={} now={buf:?}", buf.pop());
    println!("pop3={} now={buf:?}", buf.pop());
    let j = Path::new("/a/b").join(std::hint::black_box("c/d"));
    println!("join={j:?}");
    let j2 = Path::new("/a/b").join("/x");
    println!("join_abs={j2:?}");
    let mut b2 = PathBuf::from("/a/b.txt");
    println!("se1={} now={b2:?}", b2.set_extension("md"));
    println!("se2={} now={b2:?}", b2.set_extension(""));
    b2.set_file_name("z.rs");
    println!("sfn={b2:?}");
    println!("we={:?}", Path::new("/a/b.txt").with_extension("log"));
    println!("we2={:?}", Path::new("/a/b").with_extension("log"));
    println!("we3={:?}", Path::new("/a/.hidden").with_extension("x"));
}
"#;

const MUTATION_EXPECTED: &str = r#"push_abs="/abs"
push_rel="/abs/rel"
pop1=true now="/abs"
pop2=true now="/"
pop3=false now="/"
join="/a/b/c/d"
join_abs="/x"
se1=true now="/a/b.md"
se2=true now="/a/b"
sfn="/a/z.rs"
we="/a/b.log"
we2="/a/b.log"
we3="/a/.hidden.x"
"#;

/// The mutation surface under the MIR sysroot: one
/// mutation per fresh buffer. (A second mutation of a
/// buffer a mutation already rewrote stops in the
/// modelled entries' buffer judgement -- identically in
/// the pre-retirement configuration, so the shape is not
/// part of this guest; the default-configuration guest
/// above covers the full sequence, where the models serve
/// every step over their own forms.)
const MUTATION_MIR_GUEST: &str = r#"
use std::path::{Path, PathBuf};

fn main() {
    let mut buf = PathBuf::new();
    buf.push(std::hint::black_box("/abs"));
    println!("push_abs={buf:?}");
    let mut buf2 = PathBuf::from("/abs");
    buf2.push("rel");
    println!("push_rel={buf2:?}");
    let mut buf3 = PathBuf::from("/a/b");
    println!("pop1={} now={buf3:?}", buf3.pop());
    let j = Path::new("/a/b").join(std::hint::black_box("c/d"));
    println!("join={j:?}");
    let j2 = Path::new("/a/b").join("/x");
    println!("join_abs={j2:?}");
    let mut b2 = PathBuf::from("/a/b.txt");
    println!("se1={} now={b2:?}", b2.set_extension("md"));
    let mut b3 = PathBuf::from("/a/b.txt");
    b3.set_file_name("z.rs");
    println!("sfn={b3:?}");
    println!("we={:?}", Path::new("/a/b.txt").with_extension("log"));
    println!("we2={:?}", Path::new("/a/b").with_extension("log"));
    println!("we3={:?}", Path::new("/a/.hidden").with_extension("x"));
}
"#;

const MUTATION_MIR_EXPECTED: &str = r#"push_abs="/abs"
push_rel="/abs/rel"
pop1=true now="/a"
join="/a/b/c/d"
join_abs="/x"
se1=true now="/a/b.md"
sfn="/a/z.rs"
we="/a/b.log"
we2="/a/b.log"
we3="/a/.hidden.x"
"#;

#[test]
fn pathbuf_mutation_runs_std_mir() {
    assert_mir_output("mutation-mir", MUTATION_MIR_GUEST, MUTATION_MIR_EXPECTED);
}

#[test]
fn pathbuf_mutation_default_config() {
    assert_default_output("mutation-default", MUTATION_GUEST, MUTATION_EXPECTED);
}

const CONSTRUCT_GUEST: &str = r#"
use std::path::{Path, PathBuf};

fn main() {
    let empty = PathBuf::new();
    println!("new={empty:?} len={}", empty.as_os_str().len());
    let wc = PathBuf::with_capacity(std::hint::black_box(64usize));
    println!("wc_len={}", wc.as_os_str().len());
    let boxed = PathBuf::from("/a/b").into_boxed_path();
    println!("boxed={boxed:?} boxed_parent={:?}", boxed.parent());
    let tp: PathBuf = Path::new(std::hint::black_box("q/w")).to_path_buf();
    println!("tp={tp:?}");
    let from_str: PathBuf = PathBuf::from("m/n");
    println!("from={from_str:?} parent={:?}", from_str.parent());
}
"#;

const CONSTRUCT_EXPECTED: &str = r#"new="" len=0
wc_len=0
boxed="/a/b" boxed_parent=Some("/a")
tp="q/w"
from="m/n" parent=Some("m")
"#;

#[test]
fn pathbuf_constructors_run_std_mir() {
    assert_mir_output("construct", CONSTRUCT_GUEST, CONSTRUCT_EXPECTED);
}

#[test]
fn pathbuf_constructors_default_config() {
    assert_default_output("construct-default", CONSTRUCT_GUEST, CONSTRUCT_EXPECTED);
}

/// `absolute` and the metadata queries consult the host
/// filesystem: the guest runs with its working directory
/// set to the fixture directory and the two probe paths
/// passed through the environment, so the expected text is
/// computed from the same directory.
#[test]
fn absolute_and_metadata_run_std_mir() {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir("absolute");
    let file = fixture(&dir, "probe.txt", "x");
    let subdir = dir.join("sub");
    std::fs::create_dir_all(&subdir).unwrap();
    let guest = fixture(
        &dir,
        "guest.rs",
        r#"
use std::path::Path;

fn main() {
    println!("abs_rel={:?}", std::path::absolute(std::hint::black_box("rel/file.txt")).unwrap());
    println!("abs_abs={:?}", std::path::absolute("/already/abs").unwrap());
    let f = std::env::var("PATH_RETIRE_PROBE_FILE").unwrap();
    let d = std::env::var("PATH_RETIRE_PROBE_DIR").unwrap();
    println!("isf_file={} isd_file={}", Path::new(&f).is_file(), Path::new(&f).is_dir());
    println!("isf_dir={} isd_dir={}", Path::new(&d).is_file(), Path::new(&d).is_dir());
    println!("isf_none={} isd_none={}",
        Path::new("/nonexistent-xyz-123").is_file(),
        Path::new("/nonexistent-xyz-123").is_dir());
}
"#,
    );
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&guest)
        .args(["--mir-sysroot", sysroot.to_str().unwrap()])
        .current_dir(&dir)
        .env("PATH_RETIRE_PROBE_FILE", &file)
        .env("PATH_RETIRE_PROBE_DIR", &subdir)
        .output()
        .expect("failed to run sparagmos-driver");
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest absolute failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected = format!(
        "abs_rel={:?}\nabs_abs=\"/already/abs\"\nisf_file=true isd_file=false\nisf_dir=false isd_dir=true\nisf_none=false isd_none=false\n",
        dir.join("rel/file.txt")
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
}
