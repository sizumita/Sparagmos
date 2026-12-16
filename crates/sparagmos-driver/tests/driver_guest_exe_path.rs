//! Run-mode tests for `--guest-exe-path`: the executable
//! name a run gives the guest, which is what the guest's
//! `std::env::current_exe()` answers.
//!
//! The measured shape is the census pair
//! `tests/ui/debuginfo/msvc-strip-debuginfo.rs` /
//! `msvc-strip-symbols.rs`: the guest reads its own
//! executable's directory and requires the related `.pdb`
//! (same file stem) to stand beside it. Natively the `.pdb`
//! stands beside the test binary the harness built; a run
//! that does not name the guest exe path answers
//! `current_exe()` with the driver process's own path, whose
//! directory holds the driver's siblings instead, and the
//! guest fails on a program that is not at fault.
//!
//! The second test pins the companion rule in the process
//! host: a guest re-executing itself under the name
//! `current_exe()` returns is a self-child (interpreted from
//! the same source, with the same exe path replayed), never
//! the file that stands at that path -- in a measured run
//! that file is the native binary the harness built, and
//! starting it would hand the child to the oracle.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-guestexe-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_driver_args(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .output()
        .expect("failed to run sparagmos-driver")
}

/// The guest's `current_exe()` is the path the run names,
/// and the `.pdb` standing beside that path under the same
/// stem is the one the guest finds (the msvc-strip shape,
/// spelled platform-neutrally: the names, not the platform,
/// are what the mechanism turns on).
#[test]
fn guest_exe_path_names_current_exe_and_its_siblings() {
    let dir = temp_dir("siblings");
    let exe = dir.join("prog.exe");
    std::fs::write(dir.join("prog.pdb"), b"").unwrap();
    let src = fixture(
        &dir,
        "guest.rs",
        r#"
use std::path::PathBuf;

fn main() {
    let expected = PathBuf::from(std::env::args().nth(1).unwrap());
    let exe = std::env::current_exe().unwrap();
    assert_eq!(exe, expected);
    let stem = exe.file_stem().unwrap().to_owned();
    let found = std::fs::read_dir(exe.parent().unwrap())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .any(|entry| {
            let path = entry.path();
            path.extension().map(|ext| ext == "pdb").unwrap_or(false)
                && path
                    .file_stem()
                    .map(|s| s == stem)
                    .unwrap_or(false)
        });
    assert!(found, "no related pdb beside {}", exe.display());
}
"#,
    );
    let exe_arg = exe.to_string_lossy().into_owned();
    let out = run_driver_args(
        &src,
        &[
            "--guest-process-host",
            "--guest-exe-path",
            &exe_arg,
            "--guest-arg",
            &exe_arg,
        ],
    );
    assert!(
        out.status.success(),
        "guest run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A guest spawning the path `current_exe()` names is
/// re-executing itself: the child is interpreted from the
/// same source, not started from the file at that path.
/// The file at the path is a shell script that would write
/// a different marker, so the marker's content says which
/// one ran.
#[cfg(unix)]
#[test]
fn guest_exe_self_spawn_stays_interpreted() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = temp_dir("selfspawn");
    let exe = dir.join("prog");
    let marker = dir.join("marker.txt");
    let script = format!(
        "#!/bin/sh\necho host-binary > {}\n",
        marker.display()
    );
    std::fs::write(&exe, script).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755))
        .unwrap();
    let src = fixture(
        &dir,
        "guest.rs",
        r#"
fn main() {
    let exe = std::env::current_exe().unwrap();
    let marker = exe
        .parent()
        .unwrap()
        .join("marker.txt");
    if std::env::args().nth(1).as_deref() == Some("child") {
        std::fs::write(&marker, "interpreted").unwrap();
        return;
    }
    let status = std::process::Command::new(&exe)
        .arg("child")
        .status()
        .unwrap();
    assert!(status.success());
    let content = std::fs::read_to_string(&marker).unwrap();
    assert_eq!(content.trim(), "interpreted");
}
"#,
    );
    let exe_arg = exe.to_string_lossy().into_owned();
    let out = run_driver_args(
        &src,
        &["--guest-process-host", "--guest-exe-path", &exe_arg],
    );
    assert!(
        out.status.success(),
        "guest run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let content = std::fs::read_to_string(&marker).unwrap();
    assert_eq!(content.trim(), "interpreted");
}

/// The same self-spawn, with the stand-in file not
/// executable: the guest's spawn of its own program is the
/// host's self-run whatever the file at the configured path
/// is, so the spawn gate must not judge that file (a native
/// stand-in the filesystem resolution refuses -- the shape
/// the Windows measurement hosts hit in Issue #1312, where
/// the resolution of the configured path did not come back
/// as the path itself and the spawn failed in the parent).
/// The child is interpreted, so the marker says so.
#[cfg(unix)]
#[test]
fn guest_exe_self_spawn_with_unexecutable_stand_in() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = temp_dir("selfspawn-noexec");
    let exe = dir.join("prog");
    let marker = dir.join("marker.txt");
    let script = format!(
        "#!/bin/sh\necho host-binary > {}\n",
        marker.display()
    );
    std::fs::write(&exe, script).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o644))
        .unwrap();
    let src = fixture(
        &dir,
        "guest.rs",
        r#"
fn main() {
    let exe = std::env::current_exe().unwrap();
    let marker = exe
        .parent()
        .unwrap()
        .join("marker.txt");
    if std::env::args().nth(1).as_deref() == Some("child") {
        std::fs::write(&marker, "interpreted").unwrap();
        return;
    }
    let status = std::process::Command::new(&exe)
        .arg("child")
        .status()
        .unwrap();
    assert!(status.success());
    let content = std::fs::read_to_string(&marker).unwrap();
    assert_eq!(content.trim(), "interpreted");
}
"#,
    );
    let exe_arg = exe.to_string_lossy().into_owned();
    let out = run_driver_args(
        &src,
        &["--guest-process-host", "--guest-exe-path", &exe_arg],
    );
    assert!(
        out.status.success(),
        "guest run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let content = std::fs::read_to_string(&marker).unwrap();
    assert_eq!(content.trim(), "interpreted");
}
