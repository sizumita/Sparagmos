//! Run-mode tests for the path-parsing builtins: the
//! lexical `Path` operations (parent, file name, stem,
//! extension, join, starts/ends_with, equality, ordering)
//! are answered by the host's own `std::path`, the same
//! authority the `Components` iterator replay and the
//! `PathBuf` mutation builtins already used.
//!
//! The measured shape behind the unification is the
//! census pair `tests/ui/debuginfo/msvc-strip-debuginfo.rs`
//! / `msvc-strip-symbols.rs`: on the Windows measurement
//! host the guest's `current_exe()` is backslash-spelled,
//! and the byte-level parser the fs fragment's builtins
//! carried understood only `/` separators, so `parent()`
//! of the exe path came back as the empty path and the
//! guest died on `read_dir("")`. Those builtins are gone;
//! the names resolve to the host-std serving instead.
//!
//! The cases below pin the two places where the removed
//! byte parser demonstrably diverged from std on any host
//! (parent of a path with an interior `.` component, and
//! joining an empty path), plus a spread of std answers
//! the unified serving must keep.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-pathparse-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .arg("--guest-process-host")
        .output()
        .expect("failed to run sparagmos-driver")
}

/// The guest's lexical path answers are std's: parent
/// drops a trailing `.` component's directory with it,
/// joining an empty path appends the separator, and the
/// component-wise comparisons agree with std's.
#[test]
fn path_parsing_matches_std() {
    let dir = temp_dir("std");
    let src = fixture(
        &dir,
        "guest.rs",
        r#"
use std::path::{Path, PathBuf};

fn main() {
    // Parent: an interior `.` component is normalised
    // away by std's components parsing, so the parent
    // of `foo/./bar` is `foo`, not `foo/.`.
    assert_eq!(
        Path::new("foo/./bar").parent(),
        Some(Path::new("foo"))
    );
    assert_eq!(
        Path::new("foo/bar/").parent(),
        Some(Path::new("foo"))
    );
    assert_eq!(
        Path::new("/foo/bar").parent(),
        Some(Path::new("/foo"))
    );
    assert_eq!(Path::new("/").parent(), None);
    assert_eq!(
        Path::new("foo.txt").file_name(),
        Some(std::ffi::OsStr::new("foo.txt"))
    );
    assert_eq!(
        Path::new("foo/bar/").file_name(),
        Some(std::ffi::OsStr::new("bar"))
    );
    assert_eq!(
        Path::new("dir/foo.txt").file_stem(),
        Some(std::ffi::OsStr::new("foo"))
    );
    assert_eq!(
        Path::new("dir/foo.txt").extension(),
        Some(std::ffi::OsStr::new("txt"))
    );
    assert_eq!(Path::new("dir/.hidden").extension(), None);
    // Joining an empty path appends the separator, as
    // std's push does.
    assert_eq!(Path::new("foo").join(""), PathBuf::from("foo/"));
    assert_eq!(
        Path::new("foo").join("bar/baz"),
        PathBuf::from("foo/bar/baz")
    );
    assert_eq!(
        Path::new("foo").join("/bar"),
        PathBuf::from("/bar")
    );
    assert!(Path::new("/foo/bar").starts_with("/foo"));
    assert!(!Path::new("/foo/bar").starts_with("/fo"));
    assert!(Path::new("/foo/bar").ends_with("bar"));
    assert!(!Path::new("/foo/bar").ends_with("ar"));
    assert!(Path::new("/").is_absolute());
    assert!(!Path::new("foo/bar").is_absolute());
    // Component-wise equality and ordering, not raw
    // byte order: bytewise `a.b/c` would sort first
    // ('.' < '/'), but the components compare as names
    // ("a" < "a.b"), so `a/c` sorts first.
    assert_eq!(Path::new("foo//bar"), Path::new("foo/bar"));
    assert!(Path::new("a/c") < Path::new("a.b/c"));
}
"#,
    );
    let out = run_driver(&src);
    assert!(
        out.status.success(),
        "guest run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
