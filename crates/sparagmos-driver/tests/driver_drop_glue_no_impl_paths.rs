//! Drop glue for a foreign type with no `Drop` impl whose
//! instantiation the driver's certification candidate walk
//! cannot produce: the container's field is spelled through
//! an associated-type projection over the container's
//! parameter (`Inner<<S as Source>::Item>`), so the walk
//! reaches the field's type only in its declared, generic
//! spelling -- a candidate the certification rightly skips
//! as parameter-mentioning -- while the glue builder plans
//! the concrete instantiation from the converted shape.
//! The certification's evidence (no `Drop` impl for the type
//! in any crate, the orphan rule making its own crate the
//! only possible home) is a property of the type, so the
//! driver also certifies by canonical type path
//! (`MirProgram::drop_no_impl_type_keys`), and the builder
//! consults that set for an instantiation the walk never
//! produced.
//!
//! The measured case is run-make's `repr128-dwarf`: gimli's
//! `EntriesCursor` field `DebuggingInformationEntry<R,
//! <R as Reader>::Offset>` declined the same way, and the
//! record stopped at an unsupported `Drop` terminator. The
//! fixture mirrors that layout -- a recipe crate, a support
//! crate, and the support crate's dependency holding the
//! container -- because a directly-linked dependency's
//! types render under the entry crate's own prefix and the
//! builder (correctly) treats them as local.
//!
//! The negative side -- a type whose `Drop` impl exists but
//! whose body the default configuration cannot obtain --
//! stays refused: it is pinned by the
//! `driver_buf_guard_retire` battery (the `BufGuard` stop
//! in the default configuration), whose key the path
//! certification must not certify (the impl puts the type's
//! path in the merged impl-name set, which blocks the path
//! verdict as it blocks the instantiation verdict).

use std::process::Command;

/// The dependency crate: the projection-spelled container
/// and its field type, neither with a `Drop` impl.
const DEP_SRC: &str = r#"
#![crate_type = "rlib"]

pub trait Source {
    type Item;
}

pub struct Concrete;

impl Source for Concrete {
    type Item = u32;
}

/// An owned bag with no `Drop` impl: its glue is exactly
/// its field's glue (the vector's buffer release).
pub struct Inner<T> {
    pub values: Vec<T>,
}

/// A container with no `Drop` impl, one of whose fields is
/// spelled through an associated-type projection over the
/// container's parameter.
pub struct Outer<S: Source> {
    pub inner: Inner<S::Item>,
    pub tag: u64,
}

pub fn make_outer() -> Outer<Concrete> {
    Outer {
        inner: Inner {
            values: vec![10, 20, 12],
        },
        tag: 100,
    }
}

pub fn outer_total(o: &Outer<Concrete>) -> u64 {
    o.tag + o.inner.values.iter().map(|v| *v as u64).sum::<u64>()
}
"#;

/// The support crate: the drop the certification must serve
/// is planned from this crate's body (the `Outer` local's
/// scope-end drop), the way the run-make support library's
/// bodies drop its dependencies' machinery.
const SUPPORT_SRC: &str = r#"
#![crate_type = "rlib"]

extern crate holder;

pub fn scoped_total() -> u64 {
    let o = holder::make_outer();
    holder::outer_total(&o)
}
"#;

const MAIN_SRC: &str = r#"
extern crate support;

fn main() {
    assert_eq!(support::scoped_total(), 142);
    println!("drop-glue-no-impl-ok");
}
"#;

fn build_rlib(
    dir: &std::path::Path,
    name: &str,
    src: &str,
    externs: &[(&str, &std::path::Path)],
) -> std::path::PathBuf {
    let src_path = dir.join(format!("{name}.rs"));
    std::fs::write(&src_path, src).unwrap();
    let rlib = dir.join(format!("lib{name}.rlib"));
    let mut cmd = Command::new("rustup");
    cmd.args(["run", "1.100.0", "rustc"])
        .arg(&src_path)
        .arg("--edition")
        .arg("2021")
        .arg("--crate-type")
        .arg("rlib")
        .arg("--crate-name")
        .arg(name)
        .arg("-Zalways-encode-mir")
        .arg("-o")
        .arg(&rlib)
        .env("RUSTC_BOOTSTRAP", "1");
    for (extern_name, extern_path) in externs {
        cmd.arg("--extern")
            .arg(format!("{extern_name}={}", extern_path.display()))
            .arg("-L")
            .arg(format!("dependency={}", dir.display()));
    }
    let build = cmd.output().expect("failed to build a fixture rlib");
    assert!(
        build.status.success(),
        "the {name} fixture must compile: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    rlib
}

#[test]
fn projection_spelled_field_drop_executes() {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-drop-glue-no-impl-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dep = build_rlib(&dir, "holder", DEP_SRC, &[]);
    let support = build_rlib(&dir, "support", SUPPORT_SRC, &[("holder", &dep)]);
    let main_src = dir.join("main.rs");
    std::fs::write(&main_src, MAIN_SRC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&main_src)
        .arg("--edition")
        .arg("2021")
        .arg("--aux-lib")
        .arg(format!("support={}", support.display()))
        // The defect lives in the default configuration;
        // a MIR sysroot serves std's own bodies wholesale
        // and would mask it.
        .env_remove("SPARAGMOS_MIR_SYSROOT")
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a no-`Drop`-impl foreign type reached only through a \
         projection-spelled field must get its field glue; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "drop-glue-no-impl-ok\n"
    );
}
