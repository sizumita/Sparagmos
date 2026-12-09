//! The path extraction entries under a MIR sysroot, over
//! buffers whose bytes live in value form: with a MIR
//! sysroot configured (`--mir-sysroot`), the extraction
//! claims (`parent`, `file_name`, `file_stem`,
//! `extension`, in both claim routes) are retired -- the
//! entries are converted from the sysroot's MIR and
//! executed by the interpreter over body-built `PathBuf`
//! buffers. Their `split_file_at_dot` guard reinterprets
//! the file name's last two bytes as one word; the guests
//! below pin the denomination that read needs (an
//! array-typed read at an indexed position over a
//! byte-denominated value base composes the consecutive
//! elements, and a text value flattens through a
//! byte-array shape), over literal, displaced (a two-byte
//! name at the end of a longer path), string-backed and
//! push-grown buffers.
//!
//! The mutation entries retired later (see
//! `mir_std_path_kind`), so the guests also pin the
//! compositions that retirement carries: `set_extension`
//! and `with_extension` agree in both configurations,
//! and a `pop` sequence runs to the root over a
//! body-built buffer. The boxed conversion is retired alongside the
//! extraction entries: the conversion and a following
//! `parent` serve from the bodies (the projection
//! composition folds the backward scan's index step and
//! byte displacement over the byte-denominated base).
//! A `file_name` read over the boxed buffer serves
//! since the unsized-transmute work (the transmute
//! conversion's wrapper-chain identity carries the fat
//! pointer through the extraction body's cast
//! unchanged, where the shape arms' reinterpretation
//! left the backward parsing reading through a
//! displaced pointer); the `file_stem` read over the
//! same base serves since the element-block projection
//! translation prices its displaced scan reads. The
//! `extension` read serves in isolation too, but in
//! the name / stem / extension sequence over one boxed
//! value it still stops, in the slice-elements read
//! over the form the earlier reads leave behind --
//! the boxed-base remainder of the extraction family.
//!
//! The MIR sysroot is a host artifact, not a repo one: the
//! tests locate it through `SPARAGMOS_MIR_SYSROOT`, falling
//! back to `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay the
//! default one). The default-configuration tests at the
//! end need no sysroot and always run.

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
        "sparagmos-driver-path-denom-{}-{tag}",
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

/// Run `src` under the MIR sysroot and require the run to
/// stop: a nonzero exit, exactly `expected_stdout` printed
/// before the stop, and `fragment` in the report. Pins a
/// measured blocker of the standing arrangement; when the
/// blocker lifts, the guest's full output replaces the pin.
/// Skips (returns) when the host has no MIR sysroot.
fn assert_mir_stops(
    tag: &str,
    src: &str,
    expected_stdout: &str,
    fragment: &str,
) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_ne!(
        out.status.code(),
        Some(0),
        "guest {tag} unexpectedly completed: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected_stdout,
        "guest {tag} printed the wrong text before the stop"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(fragment),
        "guest {tag} stopped with the wrong report: {}",
        String::from_utf8_lossy(&out.stderr)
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
use std::path::PathBuf;

fn show(tag: &str, p: &std::path::Path) {
    println!(
        "{tag} parent={:?} name={:?} stem={:?} ext={:?}",
        p.parent().map(|x| x.as_os_str()),
        p.file_name(),
        p.file_stem(),
        p.extension()
    );
}

fn main() {
    for s in [
        "/foo/bar/baz.txt", "ab", "/x/ab", "a/b/c.d.e", ".hidden", "foo", "",
        "/aa/bb/cc",
    ] {
        let s = std::hint::black_box(s);
        show("from", &PathBuf::from(s));
    }
    let mut grown = PathBuf::from("/foo");
    grown.push("bar");
    grown.push("baz.txt");
    show("grown", &grown);
    let text = std::hint::black_box(String::from("/m/n/o.rs"));
    show("string", &PathBuf::from(text));
    for s in ["ab", "/ab", "a/ab", "ab.cd", "/x/ab.cd"] {
        let s = std::hint::black_box(s);
        let p = PathBuf::from(s);
        println!(
            "two {:?} stem={:?} ext={:?}",
            s,
            p.file_stem(),
            p.extension()
        );
    }
}
"#;

const EXTRACTION_EXPECTED: &str = r#"from parent=Some("/foo/bar") name=Some("baz.txt") stem=Some("baz") ext=Some("txt")
from parent=Some("") name=Some("ab") stem=Some("ab") ext=None
from parent=Some("/x") name=Some("ab") stem=Some("ab") ext=None
from parent=Some("a/b") name=Some("c.d.e") stem=Some("c.d") ext=Some("e")
from parent=Some("") name=Some(".hidden") stem=Some(".hidden") ext=None
from parent=Some("") name=Some("foo") stem=Some("foo") ext=None
from parent=None name=None stem=None ext=None
from parent=Some("/aa/bb") name=Some("cc") stem=Some("cc") ext=None
grown parent=Some("/foo/bar") name=Some("baz.txt") stem=Some("baz") ext=Some("txt")
string parent=Some("/m/n") name=Some("o.rs") stem=Some("o") ext=Some("rs")
two "ab" stem=Some("ab") ext=None
two "/ab" stem=Some("ab") ext=None
two "a/ab" stem=Some("ab") ext=None
two "ab.cd" stem=Some("ab") ext=Some("cd")
two "/x/ab.cd" stem=Some("ab") ext=Some("cd")
"#;

#[test]
fn extraction_over_buffers_run_std_mir() {
    assert_mir_output("extraction", EXTRACTION_GUEST, EXTRACTION_EXPECTED);
}

#[test]
fn extraction_over_buffers_default_config() {
    assert_default_output(
        "extraction-default",
        EXTRACTION_GUEST,
        EXTRACTION_EXPECTED,
    );
}

const MUTATION_GUEST: &str = r#"
use std::path::PathBuf;

fn main() {
    let mut a = PathBuf::from("/foo/bar/baz.txt");
    println!("setext={:?} now={:?}", a.set_extension("md"), a);
    let mut b = PathBuf::from("/foo/bar/baz");
    println!("setext2={:?} now={:?}", b.set_extension("md"), b);
    let c = PathBuf::from("/foo/bar/baz.txt");
    println!("withext={:?}", c.with_extension("md"));
    let d = PathBuf::from("/foo/bar/baz");
    println!("withext2={:?}", d.with_extension("md"));
}
"#;

const MUTATION_EXPECTED: &str = r#"setext=true now="/foo/bar/baz.md"
setext2=true now="/foo/bar/baz.md"
withext="/foo/bar/baz.md"
withext2="/foo/bar/baz.md"
"#;

#[test]
fn extension_mutation_run_std_mir() {
    assert_mir_output("mutation", MUTATION_GUEST, MUTATION_EXPECTED);
}

#[test]
fn extension_mutation_default_config() {
    assert_default_output("mutation-default", MUTATION_GUEST, MUTATION_EXPECTED);
}

const POP_GUEST: &str = r#"
use std::path::PathBuf;

fn main() {
    let mut p = PathBuf::from("/foo/bar/baz.txt");
    println!("pop1={:?} now={:?}", p.pop(), p);
    println!("pop2={:?} now={:?}", p.pop(), p);
    println!("pop3={:?} now={:?}", p.pop(), p);
    println!("pop4={:?} now={:?}", p.pop(), p);
}
"#;

const POP_EXPECTED: &str = r#"pop1=true now="/foo/bar"
pop2=true now="/foo"
pop3=true now="/"
pop4=false now="/"
"#;

#[test]
fn pop_sequence_default_config() {
    assert_default_output("pop-default", POP_GUEST, POP_EXPECTED);
}

/// Under the sysroot the whole pop sequence serves from
/// the collected body: each pop's backward scan reads
/// the truncated buffer's own storage through pointers
/// displaced from its element positions, which the
/// element-block projection translation folds into the
/// positions they denote (see `mir_std_path_kind`).
#[test]
fn pop_sequence_run_std_mir() {
    assert_mir_output("pop-mir", POP_GUEST, POP_EXPECTED);
}

const BOXED_GUEST: &str = r#"
use std::path::PathBuf;

fn main() {
    let e = PathBuf::from("/foo/bar/baz.txt");
    let boxed = e.into_boxed_path();
    println!("boxed={:?} parent={:?}", boxed, boxed.parent());
    let f = std::path::Path::new("/x/y.rs");
    println!("to_path_buf={:?}", f.to_path_buf());
}
"#;

const BOXED_EXPECTED: &str = r#"boxed="/foo/bar/baz.txt" parent=Some("/foo/bar")
to_path_buf="/x/y.rs"
"#;

#[test]
fn boxed_path_default_config() {
    assert_default_output("boxed-default", BOXED_GUEST, BOXED_EXPECTED);
}

#[test]
fn boxed_path_run_std_mir() {
    assert_mir_output("boxed-mir", BOXED_GUEST, BOXED_EXPECTED);
}

const BOXED_NAME_GUEST: &str = r#"
use std::path::PathBuf;

fn main() {
    let boxed = PathBuf::from("/p/q/r.tar.gz").into_boxed_path();
    println!("name={:?}", boxed.file_name());
}
"#;

/// Under the sysroot a `file_name` read over the boxed
/// (allocation-backed) buffer serves since the
/// unsized-transmute work: the wrapper-chain identity
/// in the transmute conversion carries the fat pointer
/// through the extraction body's cast unchanged, where
/// the shape arms' reinterpretation left the backward
/// parsing reading through a pointer displaced from a
/// value boundary. Over value-form bases the same
/// entry served already (the extraction guest above).
#[test]
fn boxed_file_name_run_std_mir() {
    assert_mir_output(
        "boxed-name-mir",
        BOXED_NAME_GUEST,
        "name=Some(\"r.tar.gz\")\n",
    );
}

const BOXED_STEM_GUEST: &str = r#"
use std::path::PathBuf;

fn main() {
    let boxed = PathBuf::from("/p/q/r.tar.gz").into_boxed_path();
    println!("stem={:?}", boxed.file_stem());
}
"#;

/// The `file_stem` read over the same boxed base serves
/// since the element-block projection translation: its
/// backward parsing reads through pointers displaced in
/// bytes from element positions of the boxed buffer's
/// element block, and the translation folds those
/// displacements into the positions they denote (see
/// `mir_std_path_kind`).
#[test]
fn boxed_file_stem_run_std_mir() {
    assert_mir_output(
        "boxed-stem-mir",
        BOXED_STEM_GUEST,
        "stem=Some(\"r.tar\")\n",
    );
}

const BOXED_SEQ_GUEST: &str = r#"
use std::path::{Path, PathBuf};

fn main() {
    let b: Box<Path> = PathBuf::from(std::hint::black_box("a/b.txt")).into_boxed_path();
    println!("name:{:?}", b.file_name().map(|s| s.to_string_lossy().into_owned()));
    println!("stem:{:?}", b.file_stem().map(|s| s.to_string_lossy().into_owned()));
    println!("ext:{:?}", b.extension().map(|s| s.to_string_lossy().into_owned()));
}
"#;

/// The `extension` read over a boxed base serves in
/// isolation, but after the `file_name` and `file_stem`
/// reads over the same boxed value it still stops: the
/// slice-elements read meets the scalar form the
/// earlier reads leave the name's remainder in. A
/// remainder of the extraction family over boxed bases,
/// outside the mutation family (see `mir_std_path_kind`).
#[test]
fn boxed_extension_after_name_and_stem_stops_std_mir() {
    assert_mir_stops(
        "boxed-seq-mir",
        BOXED_SEQ_GUEST,
        "name:Some(\"b.txt\")\nstem:Some(\"b\")\n",
        "type mismatch in slice elements",
    );
}
