//! The const-generic SIMD shuffle: a guest crate declares
//! `simd_shuffle_const_generic` itself with `#[rustc_intrinsic]`
//! (the minicore shape), taking the shuffle index as a
//! `const I: &'static [u32]` generic argument instead of a
//! runtime vector argument. The declaration has no body, so
//! the call is served by the interpreter's shuffle execution
//! with the index the driver decoded from the call's const
//! arguments. The fixtures pin the two spellings the suite
//! record (tests/ui/simd/monomorphize-shuffle-index.rs,
//! revision generic_with_fn) uses: the index reached through
//! a trait associated const (`Self::J`, itself defined as
//! `&Self::I.0`), and a direct literal index. The trait
//! fixture's assertions are the record's own: a wrong index
//! denomination shuffles the wrong lanes and fails them.
//!
//! The fixtures follow upstream's `minisimd` shapes: a `.0`
//! field projection into a `#[repr(simd)]` type is banned by
//! MCP#838 and the pinned toolchain's MIR validator ICEs on
//! it (in native rustc too), so `into_array` goes through a
//! pointer cast and `Clone` is written by hand as `*self`.

use super::{fixture, run_driver_extra, temp_dir};

fn check(name: &str, src: &str) {
    let dir = temp_dir(name);
    let src = fixture(&dir, "shuffle_const_generic.rs", src);
    for opt in [false, true] {
        let out = if opt {
            run_driver_extra(&src, &["--rustc-arg", "-O"])
        } else {
            run_driver_extra(&src, &[])
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "shuffle const generic {name} opt={opt} stderr={stderr}"
        );
        assert_eq!(
            stdout, "ok\n",
            "shuffle const generic {name} opt={opt} stdout={stdout} stderr={stderr}"
        );
    }
}

const TRAIT_CONST_INDEX: &str = r#"
#![feature(
    repr_simd,
    intrinsics,
    adt_const_params,
    unsized_const_params,
    generic_const_exprs
)]
#![allow(incomplete_features)]

#[repr(simd)]
#[derive(Copy)]
pub struct Simd<T, const N: usize>(pub [T; N]);

impl<T: Copy, const N: usize> Clone for Simd<T, N> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, const N: usize> Simd<T, N> {
    pub const fn as_array(&self) -> &[T; N] {
        let p: *const Self = self;
        unsafe { &*p.cast::<[T; N]>() }
    }
    pub const fn into_array(self) -> [T; N]
    where
        T: Copy,
    {
        *self.as_array()
    }
}

#[rustc_intrinsic]
unsafe fn simd_shuffle_const_generic<T, U, const I: &'static [u32]>(a: T, b: T) -> U;

trait Shuffle<const N: usize> {
    const I: Simd<u32, N>;
    const J: &'static [u32] = &Self::I.0;

    unsafe fn shuffle<T, const M: usize>(&self, a: Simd<T, M>, b: Simd<T, M>) -> Simd<T, N>
    where
        Thing<{ Self::J }>:,
    {
        return simd_shuffle_const_generic::<_, _, { Self::J }>(a, b);
    }
}

struct Thing<const X: &'static [u32]>;

fn main() {
    struct I1;
    impl Shuffle<4> for I1 {
        const I: Simd<u32, 4> = Simd([0, 2, 4, 6]);
    }

    struct I2;
    impl Shuffle<2> for I2 {
        const I: Simd<u32, 2> = Simd([1, 5]);
    }

    let a = Simd::<u8, 4>([0, 1, 2, 3]);
    let b = Simd::<u8, 4>([4, 5, 6, 7]);
    unsafe {
        let x: Simd<u8, 4> = I1.shuffle(a, b);
        assert_eq!(x.into_array(), [0, 2, 4, 6]);

        let y: Simd<u8, 2> = I2.shuffle(a, b);
        assert_eq!(y.into_array(), [1, 5]);
    }
    println!("ok");
}
"#;

const LITERAL_INDEX: &str = r#"
#![feature(
    repr_simd,
    intrinsics,
    adt_const_params,
    unsized_const_params,
    generic_const_exprs
)]
#![allow(incomplete_features)]

#[repr(simd)]
#[derive(Copy)]
pub struct Simd<T, const N: usize>(pub [T; N]);

impl<T: Copy, const N: usize> Clone for Simd<T, N> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, const N: usize> Simd<T, N> {
    pub const fn as_array(&self) -> &[T; N] {
        let p: *const Self = self;
        unsafe { &*p.cast::<[T; N]>() }
    }
    pub const fn into_array(self) -> [T; N]
    where
        T: Copy,
    {
        *self.as_array()
    }
}

#[rustc_intrinsic]
unsafe fn simd_shuffle_const_generic<T, U, const I: &'static [u32]>(a: T, b: T) -> U;

fn main() {
    let a = Simd::<u8, 4>([0, 1, 2, 3]);
    let b = Simd::<u8, 4>([4, 5, 6, 7]);
    unsafe {
        let x: Simd<u8, 3> =
            simd_shuffle_const_generic::<_, _, { &[7, 0, 3] }>(a, b);
        assert_eq!(x.into_array(), [7, 0, 3]);
    }
    println!("ok");
}
"#;

#[test]
fn simd_shuffle_const_generic_trait_const_index() {
    check("trait_const_index", TRAIT_CONST_INDEX);
}

#[test]
fn simd_shuffle_const_generic_literal_index() {
    check("literal_index", LITERAL_INDEX);
}
