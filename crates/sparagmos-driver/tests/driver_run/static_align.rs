//! Statics whose own alignment attribute exceeds their type's
//! alignment (`#[rustc_align_static(N)]`, the shape of
//! tests/ui/static/static-align.rs in the rustc suite): the
//! storage's address must be a multiple of the declared
//! alignment, for a plain static, for an exported static, for
//! a foreign declaration bound to that exported static's
//! storage, and for a thread-local static (Issue #395).

use super::*;

const ALIGN_SRC: &str = r##"
#![feature(static_align)]

#[rustc_align_static(64)]
static A: u8 = 0;

#[rustc_align_static(4096)]
static B: u8 = 0;

#[rustc_align_static(128)]
#[no_mangle]
static EXPORTED: u64 = 0;

unsafe extern "C" {
    #[rustc_align_static(128)]
    #[link_name = "EXPORTED"]
    static C: u64;
}

thread_local! {
    #[rustc_align_static(4096)]
    static LOCAL: u64 = 0;
}

fn main() {
    assert!(core::ptr::from_ref(&A).addr().is_multiple_of(64));
    assert!(core::ptr::from_ref(&B).addr().is_multiple_of(4096));
    assert!(core::ptr::from_ref(&EXPORTED).addr().is_multiple_of(128));
    unsafe {
        assert!(core::ptr::from_ref(&C).addr().is_multiple_of(128));
        // The foreign declaration denotes the definition's
        // storage, so the two addresses are one.
        assert_eq!(
            core::ptr::from_ref(&C).addr(),
            core::ptr::from_ref(&EXPORTED).addr()
        );
    }
    LOCAL.with(|local| {
        assert!(core::ptr::from_ref(local).addr().is_multiple_of(4096));
    });
    println!("aligned");
}
"##;

#[test]
fn run_mode_static_align_attribute_is_honoured() {
    let dir = temp_dir("static-align");
    let src = fixture(&dir, "align.rs", ALIGN_SRC);
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&src)
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "aligned statics must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "aligned\n",
        "stdout mismatch; stderr={stderr}"
    );
}


/// An over-aligned value whose address is minted by
/// interning the value in the const region (a capturing
/// closure boxed as `dyn FnOnce`, read back through the
/// trait object's self pointer): the carve must satisfy
/// the alignment the value's type demands, not the
/// standing word alignment -- at a non-base offset of the
/// region (a vtable block is interned first here) an
/// under-aligned carve hands the guest an address its own
/// alignment assertion rejects. The shape of
/// tests/ui/fn/dyn-fn-alignment.rs in the rustc suite.
const DYN_FN_ALIGN_SRC: &str = r##"
#[repr(align(256))]
#[derive(Debug)]
struct A(u32);

fn capture() -> Box<dyn FnOnce() -> *const A> {
    let a = A(123);
    let f = move || -> *const A { &a };
    Box::new(f)
}

fn main() {
    let f = capture();
    let p = f();
    assert!((p as usize) % 256 == 0);
    println!("dyn-fn-aligned");
}
"##;

#[test]
fn run_mode_dyn_fn_captured_value_keeps_its_alignment() {
    let dir = temp_dir("dyn-fn-align");
    let src = fixture(&dir, "dyn_fn_align.rs", DYN_FN_ALIGN_SRC);
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&src)
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "dyn fn captured value must stay aligned; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "dyn-fn-aligned\n",
        "stdout mismatch; stderr={stderr}"
    );
}
