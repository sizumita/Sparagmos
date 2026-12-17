//! The dispatch-static family: a function whose only
//! mention in the whole program is as the initial value
//! of a function-pointer static inside another function
//! -- the `unsafe_ifunc!` shape the memchr crate's
//! architecture resolvers use, where a `static FN:
//! AtomicPtr<()>` starts at the resolver fn and the
//! resolver, on first call, picks the real search fn by
//! CPU feature and stores it back.
//!
//! The defect this battery pins the cure of: the
//! constant-function pass converts the resolver's body
//! (conversion materializes the `FnDef` constant the
//! static's initializer allocation holds, and the pass
//! converts exactly those mentions), but in the default
//! configuration the fixpoint rounds never walked the
//! converted body, so the functions only the resolver
//! names -- its feature probe and the search fns behind
//! it -- were collected by nobody. The resolver's body
//! sat in the program and executed, and its first call
//! stopped: the five run-make records whose recipes
//! drive the regex crates' byte search (the linker-flag
//! recipes, `crate-loading-multiple-candidates`,
//! `const-trait-stable-toolchain`) all stopped at
//! `Call to memchr::arch::x86_64::avx2::memchr::One::is_available
//! (no converted body)`, the probe only memchr's
//! resolver calls. The walk was skipped on the stated
//! premise that the entries behind such constants keep
//! a builtin model and are never executed; that premise
//! holds only for the entries a model actually claims.
//!
//! The cure is a collection judgement, not a model: the
//! constant-function pass now returns each converted
//! body with its definition name, and the fixpoint
//! rounds walk the bodies no builtin model claims (in
//! the MIR-std configuration, where the claims retire,
//! all of them, as before). A claimed entry keeps the
//! model exactly as before; an unclaimed entry's body
//! is what the interpreter executes through the
//! materialized pointer, so its chain is demanded like
//! any executed body's.
//!
//! The fixture reproduces the measured shape: the
//! resolver lives in a prebuilt dependency crate, the
//! call into it in a prebuilt support crate's body, and
//! only the assertions in the guest main -- a same-crate
//! shape collects the resolver's chain directly and
//! does not reproduce the stop.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code and
//! stdout). The defect lives in the default
//! configuration; a MIR sysroot retires the claims
//! wholesale and would mask it, so the test removes
//! `SPARAGMOS_MIR_SYSROOT` from the driver's
//! environment.

use std::process::Command;

/// The dependency crate: the dispatch static, its
/// resolver, and the probe / search fns only the
/// resolver names.
const DEP_SRC: &str = r#"
#![crate_type = "rlib"]

use std::sync::atomic::{AtomicPtr, Ordering};

pub struct Probe;

impl Probe {
    /// The feature probe: `#[inline]`, so its body is
    /// in the crate metadata, and called only from
    /// the resolver below.
    #[inline]
    pub fn is_available() -> bool {
        feature_probe()
    }
}

/// One level behind the probe, the way the probe's
/// own feature test stands behind it in the real
/// crate: named by no body but the probe's.
fn feature_probe() -> bool {
    true
}

type SearchFn = unsafe fn(u8, &[u8]) -> Option<usize>;

unsafe fn find_fast(needle: u8, haystack: &[u8]) -> Option<usize> {
    haystack.iter().position(|&b| b == needle)
}

unsafe fn find_slow(needle: u8, haystack: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The resolver: referenced by no call anywhere --
/// its only mention is the dispatch static's initial
/// value inside `search`.
unsafe fn detect(needle: u8, haystack: &[u8]) -> Option<usize> {
    if Probe::is_available() {
        return unsafe { find_fast(needle, haystack) };
    }
    unsafe { find_slow(needle, haystack) }
}

#[inline]
pub fn search(needle: u8, haystack: &[u8]) -> Option<usize> {
    static FN: AtomicPtr<()> = AtomicPtr::new(detect as SearchFn as *mut ());
    let ptr = FN.load(Ordering::Relaxed);
    let f: SearchFn = unsafe { std::mem::transmute(ptr) };
    unsafe { f(needle, haystack) }
}
"#;

/// The support crate: its body makes the call into
/// the dependency, the way the run-make support
/// library's bodies call into the regex crates.
const SUPPORT_SRC: &str = r#"
#![crate_type = "rlib"]

extern crate dispatch_holder;

pub fn search_support(needle: u8, haystack: &[u8]) -> Option<usize> {
    dispatch_holder::search(needle, haystack)
}
"#;

const MAIN_SRC: &str = r#"
extern crate support;

fn main() {
    assert_eq!(support::search_support(b'l', b"hello"), Some(2));
    assert_eq!(support::search_support(b'z', b"hello"), None);
    assert_eq!(support::search_support(b'h', b"hello"), Some(0));
    println!("const-fn-dispatch-ok");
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
fn fn_behind_dispatch_static_executes_its_chain() {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-const-fn-dispatch-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dep = build_rlib(&dir, "dispatch_holder", DEP_SRC, &[]);
    let support = build_rlib(&dir, "support", SUPPORT_SRC, &[("dispatch_holder", &dep)]);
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
        "a fn behind a materialized FnDef constant must execute its chain; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "const-fn-dispatch-ok\n");
}
