//! `AsRef::as_ref` / `AsMut::as_mut` on a foreign crate's
//! own types, called from inside another foreign crate's
//! bodies: the run-make shape (a recipe's support library
//! calling a dependency's view impls -- the regex-syntax
//! literal's `AsRef<[u8]>` is the measured case).
//!
//! The builtin view serves only the modelled receiver
//! shapes (the string-like types, `Vec`, slices, the
//! wrappers whose view recurses); a foreign type's impl
//! means something the view cannot compute, and the
//! builtin stops the call. Unless the reach walk demands
//! the instance body for such a `Self` type, no collected
//! body exists for conversion to bind and the call stops
//! with "AsRef::as_ref for <type> -> <target> is not
//! runtime-supported". The demand is the driver's half of
//! the judgement (see `consumer_instance_needs_body` in the
//! driver's reach walk); these tests pin it end to end.
//!
//! The fixture mirrors the measured layout: a prebuilt
//! dependency rlib holding the view impls (built with
//! `-Zalways-encode-mir`, the way the subset runner builds
//! the run-make support tree), a prebuilt support rlib
//! whose bodies call them, and a main crate that only calls
//! the support library. Both library crates are foreign to
//! the main compilation, so nothing about the impls is
//! collected wholesale: every body the run executes was
//! demanded through the reach walk.

use std::process::Command;

/// The dependency crate: the byte-wrapper types and their
/// view impls (the `Literal` shape wraps a boxed byte
/// slice and views it through an inherent helper, as
/// regex-syntax's does).
const DEP_SRC: &str = r#"
#![crate_type = "rlib"]

pub struct Literal {
    inner: Box<[u8]>,
}

impl Literal {
    pub fn new(bytes: &[u8]) -> Literal {
        Literal { inner: bytes.into() }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.inner
    }
}

impl AsRef<[u8]> for Literal {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

pub struct Bag {
    pub bytes: Vec<u8>,
}

impl AsRef<[u8]> for Bag {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl AsMut<[u8]> for Bag {
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}
"#;

/// The support crate: its bodies make the view calls, the
/// way the run-make support library's bodies call into
/// its dependencies.
const SUPPORT_SRC: &str = r#"
#![crate_type = "rlib"]

extern crate byte_holder;

pub fn lit_view() -> Vec<u8> {
    let lit = byte_holder::Literal::new(b"hi");
    let view: &[u8] = lit.as_ref();
    view.to_vec()
}

fn take<T: AsRef<[u8]>>(t: &T) -> usize {
    t.as_ref().len()
}

pub fn lit_take() -> usize {
    let lit = byte_holder::Literal::new(b"hello");
    take(&lit)
}

pub fn bag_view() -> Vec<u8> {
    let bag = byte_holder::Bag { bytes: vec![5, 6, 7] };
    let view: &[u8] = bag.as_ref();
    view.to_vec()
}

pub fn bag_mut() -> Vec<u8> {
    let mut bag = byte_holder::Bag { bytes: vec![1, 2, 3] };
    let view: &mut [u8] = bag.as_mut();
    view[0] = 9;
    bag.bytes.clone()
}

pub fn boxed_literal() -> Vec<u8> {
    let boxed = Box::new(byte_holder::Literal::new(b"boxed"));
    let lit: &byte_holder::Literal = boxed.as_ref();
    let view: &[u8] = lit.as_ref();
    view.to_vec()
}

/// The modelled receivers through the same foreign-body
/// route: their views stay the builtin's, so this is the
/// control half of the fixture.
pub fn modelled_views() -> usize {
    let s = String::from("hello");
    let a: &[u8] = s.as_ref();
    let v = vec![1u8, 2, 3];
    let b: &[u8] = v.as_ref();
    let bx: Box<str> = "xy".into();
    let c: &str = bx.as_ref();
    let rc: std::rc::Rc<[u8]> = std::rc::Rc::from(&[4u8, 5][..]);
    let d: &[u8] = rc.as_ref();
    let cow: std::borrow::Cow<str> = std::borrow::Cow::Borrowed("z");
    let e: &str = cow.as_ref();
    a.len() + b.len() + c.len() + d.len() + e.len()
}
"#;

const MAIN_SRC: &str = r#"
extern crate support;

fn main() {
    assert_eq!(support::lit_view(), b"hi".to_vec());
    assert_eq!(support::lit_take(), 5);
    assert_eq!(support::bag_view(), vec![5, 6, 7]);
    assert_eq!(support::bag_mut(), vec![9, 2, 3]);
    assert_eq!(support::boxed_literal(), b"boxed".to_vec());
    assert_eq!(support::modelled_views(), 5 + 3 + 2 + 2 + 1);
    println!("foreign-asref-ok");
}
"#;

fn build_rlib(dir: &std::path::Path, name: &str, src: &str, externs: &[(&str, &std::path::Path)]) -> std::path::PathBuf {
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
fn foreign_asref_views_execute_through_support_bodies() {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-asref-foreign-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dep = build_rlib(&dir, "byte_holder", DEP_SRC, &[]);
    let support = build_rlib(&dir, "support", SUPPORT_SRC, &[("byte_holder", &dep)]);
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
        // a MIR sysroot retires the claim wholesale and
        // would mask it.
        .env_remove("SPARAGMOS_MIR_SYSROOT")
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "foreign AsRef/AsMut views called from foreign bodies must execute; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "foreign-asref-ok\n");
}
