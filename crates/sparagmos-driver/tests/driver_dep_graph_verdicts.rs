//! The dep-graph assertion verdict, end to end through
//! the driver binary.
//!
//! rustc's dep-graph assertion pass
//! (`rustc_incremental::assert_dep_graph`) runs at the
//! session finish of an incremental compilation: under
//! `-Z query-dep-graph` with the `rustc_attrs` feature
//! enabled, it reports an error for every
//! `#[rustc_then_this_would_need]` annotation in the
//! crate -- "OK" when a dep-graph path from a
//! `#[rustc_if_this_changed]` source exists, "no path"
//! when it does not, and a missing-source error when no
//! source annotation exists at all -- so the compilation
//! always fails. compiletest supplies the incremental
//! premise for every UI test declaring `//@ incremental`
//! (the dep-graph tests of Issue #509: dep-graph/*),
//! in check compilations as well as builds, but the
//! subset runner does not forward compiletest's
//! generated `-C incremental` argument for UI tests, so
//! the driver's session never reaches the pass and
//! conversion accepted these programs. The driver
//! replays the verdict in `mono_check` over the
//! annotation evidence itself; each test below pins one
//! rejection shape and the nearby acceptances that guard
//! it against over-rejection.

use std::process::Command;

struct Case {
    dir: std::path::PathBuf,
}

impl Case {
    fn new(tag: &str) -> Case {
        let dir = std::env::temp_dir().join(format!(
            "sparagmos-driver-dep-graph-verdicts-{}-{}",
            std::process::id(),
            tag
        ));
        std::fs::create_dir_all(&dir).unwrap();
        register_scratch_dir(&dir);
        Case { dir }
    }

    fn write(&self, name: &str, source: &str) -> std::path::PathBuf {
        let path = self.dir.join(name);
        std::fs::write(&path, source).unwrap();
        path
    }

    /// Run the driver in convert mode (no subcommand) on
    /// `src` with the given extra arguments; these sources
    /// are feature-gated on `rustc_attrs`, so
    /// RUSTC_BOOTSTRAP=1 is always set.
    fn convert(&self, src: &std::path::Path, extra: &[&str]) -> (i32, String, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"));
        cmd.arg(src).arg("--edition").arg("2021");
        for a in extra {
            cmd.arg(a);
        }
        cmd.env("RUSTC_BOOTSTRAP", "1");
        let out = cmd.output().expect("failed to run sparagmos-driver");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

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

const QUERY_DEP_GRAPH: &[&str] = &["--rustc-arg", "-Zquery-dep-graph"];

#[test]
fn dep_graph_path_assertions_rejected() {
    // The dep-graph-caller-callee shape: a source, a
    // target whose path exists (reported "OK") and a
    // target whose path does not (reported "no path");
    // both reports are errors, so the compilation fails.
    let case = Case::new("caller-callee");
    let src = case.write(
        "case.rs",
        "#![feature(rustc_attrs)]\n\
         #![allow(dead_code)]\n\
         mod x {\n\
             #[rustc_if_this_changed]\n\
             pub fn x() {}\n\
         }\n\
         mod y {\n\
             #[rustc_then_this_would_need(typeck_root)]\n\
             pub fn y() { crate::x::x(); }\n\
         }\n\
         mod z {\n\
             #[rustc_then_this_would_need(typeck_root)]\n\
             pub fn z() { crate::y::y(); }\n\
         }\n\
         fn main() {}\n",
    );
    let (code, _stdout, stderr) = case.convert(&src, QUERY_DEP_GRAPH);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(stderr.contains("compilation failed"), "stderr={stderr}");
    assert!(stderr.contains("dep-graph"), "stderr={stderr}");
    assert!(
        stderr.contains("rustc_then_this_would_need"),
        "stderr={stderr}"
    );
}

#[test]
fn dep_graph_target_without_source_rejected() {
    // With no `#[rustc_if_this_changed]` source at all,
    // the pass reports a missing-source error per target:
    // still a rejection.
    let case = Case::new("missing-source");
    let src = case.write(
        "case.rs",
        "#![feature(rustc_attrs)]\n\
         #[rustc_then_this_would_need(typeck_root)]\n\
         pub fn y() {}\n\
         fn main() {}\n",
    );
    let (code, _stdout, stderr) = case.convert(&src, QUERY_DEP_GRAPH);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(stderr.contains("dep-graph"), "stderr={stderr}");
}

#[test]
fn dep_graph_target_on_impl_method_rejected() {
    // The pass walks every crate owner, impl items
    // included (the shape of the dep-graph trait-impl
    // records, whose targets sit on impl methods).
    let case = Case::new("impl-method");
    let src = case.write(
        "case.rs",
        "#![feature(rustc_attrs)]\n\
         #![allow(dead_code)]\n\
         pub trait Foo { fn method(self) {} }\n\
         mod x {\n\
             #[rustc_if_this_changed]\n\
             impl crate::Foo for char {}\n\
         }\n\
         struct S;\n\
         impl S {\n\
             #[rustc_then_this_would_need(typeck_root)]\n\
             pub fn with_char(&self) { char::method('a'); }\n\
         }\n\
         fn main() {}\n",
    );
    let (code, _stdout, stderr) = case.convert(&src, QUERY_DEP_GRAPH);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(stderr.contains("dep-graph"), "stderr={stderr}");
}

#[test]
fn dep_graph_annotations_without_query_flag_rejected_by_frontend() {
    // Without `-Z query-dep-graph` the annotations are
    // not the dep-graph pass's rejection: rustc's own
    // attribute checking refuses them ("attribute
    // requires -Z query-dep-graph to be enabled") before
    // any verdict replay, and the driver's finding --
    // gated on the flag -- stays silent.
    let case = Case::new("no-flag");
    let src = case.write(
        "case.rs",
        "#![feature(rustc_attrs)]\n\
         #![allow(dead_code)]\n\
         #[rustc_if_this_changed]\n\
         pub fn x() {}\n\
         #[rustc_then_this_would_need(typeck_root)]\n\
         pub fn y() { x(); }\n\
         fn main() { y(); }\n",
    );
    let (code, _stdout, stderr) = case.convert(&src, &[]);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(
        stderr.contains("requires -Z query-dep-graph"),
        "stderr={stderr}"
    );
    assert!(
        !stderr.contains("dep-graph assertion pass"),
        "stderr={stderr}"
    );
}

#[test]
fn dep_graph_source_without_target_converts() {
    // A source annotation alone reports nothing: the
    // pass emits only per-target errors.
    let case = Case::new("source-only");
    let src = case.write(
        "case.rs",
        "#![feature(rustc_attrs)]\n\
         #[rustc_if_this_changed]\n\
         pub fn x() {}\n\
         fn main() { x(); }\n",
    );
    let (code, stdout, stderr) = case.convert(&src, QUERY_DEP_GRAPH);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("converted:"), "stdout={stdout}");
}

#[test]
fn query_dep_graph_without_annotations_converts() {
    // The flag alone is not the rejection either: with
    // no dep-graph annotation anywhere, the pass reports
    // nothing.
    let case = Case::new("no-annotations");
    let src = case.write(
        "case.rs",
        "#![feature(rustc_attrs)]\n\
         fn plain() {}\n\
         fn main() { plain(); }\n",
    );
    let (code, stdout, stderr) = case.convert(&src, QUERY_DEP_GRAPH);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("converted:"), "stdout={stdout}");
}
