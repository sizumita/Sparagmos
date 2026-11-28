//! Auxiliary staticlib crates, end to end through the driver binary.
//!
//! A test's auxiliary chain can contain a crate declared
//! `#![crate_type = "staticlib"]`: its build produces a native
//! library, not a linkable crate artifact, and a dependent
//! auxiliary crate names that library in a
//! `#[link(name = ..., kind = "static")]` attribute (the
//! codegen-llvm/dllimports shape, whose wrapper crate links the
//! dummy staticlib). rustc resolves a static native library
//! through its native search paths only, so the auxiliary build
//! directory has to be offered as one; when it was offered only
//! as the `-L dependency=` crate path, the wrapper's build failed
//! with "could not find native static library `dummy`, perhaps an
//! -L flag is missing?" and the whole record was reported as an
//! auxiliary crate build failure.

use std::process::Command;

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

const DUMMY: &str = r#"//@ no-prefer-dynamic
#![crate_type = "staticlib"]
"#;

const WRAPPER: &str = r#"//@ no-prefer-dynamic
#![crate_type = "rlib"]

#[link(name = "dummy", kind = "dylib")]
extern "C" {
    pub fn dylib_func2(x: i32) -> i32;
    pub static dylib_global2: i32;
}

#[link(name = "dummy", kind = "static")]
extern "C" {
    pub fn static_func2(x: i32) -> i32;
    pub static static_global2: i32;
}
"#;

const MAIN: &str = r#"extern crate wrapper;

fn main() {
    unsafe {
        wrapper::dylib_func2(wrapper::dylib_global2);
        wrapper::static_func2(wrapper::static_global2);
    }
}
"#;

#[test]
fn aux_staticlib_is_visible_to_a_dependent_aux_crate() {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-aux-staticlib-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    let dummy = dir.join("dummy.rs");
    std::fs::write(&dummy, DUMMY).unwrap();
    let wrapper = dir.join("wrapper.rs");
    std::fs::write(&wrapper, WRAPPER).unwrap();
    let src = dir.join("main.rs");
    std::fs::write(&src, MAIN).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg(&src)
        .arg("--edition")
        .arg("2021")
        .arg("--aux")
        .arg(format!("dummy={}", dummy.display()))
        .arg("--aux")
        .arg(format!("wrapper={}", wrapper.display()))
        .output()
        .expect("failed to run sparagmos-driver");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("could not find native static library"),
        "the staticlib auxiliary must be findable as a native \
         library by the dependent auxiliary build:\n{stderr}"
    );
    assert!(
        out.status.success(),
        "driver failed: status={:?}\nstdout={stdout}\nstderr={stderr}",
        out.status
    );
    assert!(
        stdout.contains("converted:"),
        "summary should report counts:\n{stdout}"
    );
}
