//! Heap boxes of highly aligned pointees: the address a guest
//! observes for a `Box<T>` must be a multiple of
//! `align_of::<T>()`, however the heap is fragmented when the
//! box is created (the shape of tests/ui/structs-enums/
//! align-struct.rs in the rustc suite, which aborted with a
//! misaligned pointer dereference after the heap moved into
//! guest memory: a handle-held allocation starts on a
//! placeholder carve that carries neither the pointee's size
//! nor its alignment, and the promotion that grows the carve
//! to the recorded type must re-carve at the type's alignment,
//! not at a fixed word alignment).

use super::*;

const HEAP_ALIGN_SRC: &str = r#"
#[repr(align(65536))]
struct Big {
    stuff: [u8; 65536],
}

#[repr(align(256))]
struct Small(u8);

fn is_aligned<T>(p: *const T, align: usize) -> bool {
    (p as usize) % align == 0
}

fn main() {
    // Fragment the heap first: live allocations of assorted
    // sizes, so the carves for the boxes below cannot just
    // land on a fresh, conveniently aligned free range.
    let keep1 = vec![7u8; 1];
    let keep2 = Box::new(123u32);
    let keep3 = vec![9u8; 5000];
    let keep4 = Box::new([3u8; 100]);

    // A pointee whose size and alignment both exceed the
    // placeholder carve: the box address must be a multiple
    // of the type's alignment, and the storage behind it must
    // hold the value across its whole extent.
    let mut big = Box::new(Big { stuff: [0; 65536] });
    assert!(
        is_aligned(&*big as *const Big, 65536),
        "big box address is not 65536-aligned"
    );
    big.stuff[0] = 132;
    *big.stuff.last_mut().unwrap() = 102;
    assert_eq!(big.stuff[0], 132);
    assert_eq!(big.stuff.last(), Some(&102));

    // A small pointee whose alignment alone exceeds the
    // placeholder carve's: the address must honour it too.
    let small = Box::new(Small(42));
    assert!(
        is_aligned(&*small as *const Small, 256),
        "small box address is not 256-aligned"
    );
    assert_eq!(small.0, 42);

    println!(
        "heap aligned {} {} {} {}",
        keep1[0], keep2, keep3.len(), keep4[0]
    );
}
"#;

#[test]
fn run_mode_boxed_high_align_pointee_address_is_aligned() {
    let dir = temp_dir("heap-align");
    let src = fixture(&dir, "heap_align.rs", HEAP_ALIGN_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "boxed highly aligned pointees must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "heap aligned 7 123 5000 3\n",
        "stdout mismatch; stderr={stderr}"
    );
}
