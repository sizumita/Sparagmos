//! TypeId-word and zero-sized-index denomination tests:
//! build small fixture programs in a temp dir, execute them
//! with `sparagmos-driver run`, and check the exit-code
//! contract (0 = normal termination, 101 = guest panic,
//! 2 = could not convert/execute, with the reason on stderr).
//!
//! Two denomination boundaries are covered:
//!
//! * A read through a pointer cast to an integer type
//!   (`ptr::read_unaligned(p.cast::<u64>().offset(1))`, the
//!   shape `TypeId`'s `Hash` impl uses to read the second
//!   pointer word of its `[*const (); 2]` storage as a `u64`):
//!   the deref read yields the stored pointer word itself,
//!   and the integer place it is assigned to holds that
//!   word's address bits. Before the fix the store stopped
//!   at the assignment boundary with "expected Uint(U64),
//!   found reference".
//! * An index step into a zero-sized element sequence whose
//!   base is storage-less (a `Vec<()>` never allocates, so
//!   its data pointer is dangling by construction, and a
//!   slice over it has no element storage to index): the
//!   element the step denotes is the element type's single
//!   value. Before the fix the step stopped with "index
//!   projection: expected array, byte or string value, found
//!   reference", and a slice iterator over such a sequence
//!   could not be stepped or measured once its end pointer
//!   materialised as the element value itself.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
/// Tests spawn the driver per case and used to leave every
/// fixture directory behind (#537); the registry keeps the
/// per-test `temp_dir` shape and sweeps at exit instead.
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

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

fn run_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-typeid-zst-index-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, name: &str, src: &str) -> String {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const PTR_WORDS: &str = r#"fn words() -> [*const (); 2] {
    [
        std::ptr::without_provenance(0x1122334455667788),
        std::ptr::without_provenance(0x99aabbccddeeff00),
    ]
}
"#;

/// The `TypeId` hash shape: the second pointer word of a
/// `[*const (); 2]` storage, read as a `u64` through a cast
/// pointer at an offset, unaligned.
#[test]
fn cast_read_unaligned_offset_word() {
    let stdout = run_ok(
        "cast-unaligned-offset",
        "cast_unaligned_offset.rs",
        &format!(
            r#"{PTR_WORDS}
fn main() {{
    let data = words();
    let v = unsafe {{ std::ptr::read_unaligned(data.as_ptr().cast::<u64>().offset(1)) }};
    println!("{{:x}}", v);
}}
"#
        ),
    );
    assert_eq!(stdout, "99aabbccddeeff00\n");
}

/// The same cast read at offset zero, through the aligned
/// `ptr::read`.
#[test]
fn cast_read_first_word() {
    let stdout = run_ok(
        "cast-read-first",
        "cast_read_first.rs",
        &format!(
            r#"{PTR_WORDS}
fn main() {{
    let data = words();
    let v = unsafe {{ std::ptr::read(data.as_ptr().cast::<u64>()) }};
    println!("{{:x}}", v);
}}
"#
        ),
    );
    assert_eq!(stdout, "1122334455667788\n");
}

/// The same read spelled as a dereference of the stepped
/// cast pointer.
#[test]
fn cast_deref_add_word() {
    let stdout = run_ok(
        "cast-deref-add",
        "cast_deref_add.rs",
        &format!(
            r#"{PTR_WORDS}
fn main() {{
    let data = words();
    let v = unsafe {{ *data.as_ptr().cast::<u64>().add(1) }};
    println!("{{:x}}", v);
}}
"#
        ),
    );
    assert_eq!(stdout, "99aabbccddeeff00\n");
}

/// The signed form of the cast read: the word's bits are
/// reinterpreted at the signed type's width.
#[test]
fn cast_read_signed_word() {
    let stdout = run_ok(
        "cast-read-signed",
        "cast_read_signed.rs",
        &format!(
            r#"{PTR_WORDS}
fn main() {{
    let data = words();
    let v = unsafe {{ std::ptr::read_unaligned(data.as_ptr().cast::<i64>().offset(1)) }};
    println!("{{}}", v < 0);
}}
"#
        ),
    );
    assert_eq!(stdout, "true\n");
}

/// `TypeId`'s own consistency, the originating record's
/// core: equality of ids for the same type, distinctness
/// across types, and a stable hash (the hash read is the
/// cast read above, inside core's `Hash for TypeId`).
#[test]
fn typeid_eq_and_hash_consistency() {
    let stdout = run_ok(
        "typeid-hash",
        "typeid_hash.rs",
        r#"use std::any::TypeId;
use std::hash::{Hash, Hasher, SipHasher};
#[allow(deprecated)]
fn main() {
    let a = TypeId::of::<usize>();
    let b = TypeId::of::<usize>();
    assert_eq!(a, b);
    assert_ne!(a, TypeId::of::<u32>());
    assert_ne!(a, TypeId::of::<&'static str>());
    assert_eq!(TypeId::of::<&'static str>(), TypeId::of::<&'static str>());
    let mut s1 = SipHasher::new();
    a.hash(&mut s1);
    let mut s2 = SipHasher::new();
    b.hash(&mut s2);
    assert_eq!(s1.finish(), s2.finish());
    println!("ok");
}
"#,
    );
    assert_eq!(stdout, "ok\n");
}

/// The originating zero-sized record's shape: a
/// `BinaryHeap<()>` built with `with_capacity`, pushed to
/// the requested length, measured through its iterator,
/// and cleared, for several lengths.
#[test]
fn binary_heap_zst_with_capacity_loop() {
    let stdout = run_ok(
        "heap-zst-loop",
        "heap_zst_loop.rs",
        r#"use std::collections::BinaryHeap;
fn main() {
    const N: usize = 8;
    for len in 0..N {
        let mut tester = BinaryHeap::with_capacity(len);
        assert_eq!(tester.len(), 0);
        assert!(tester.capacity() >= len);
        for _ in 0..len {
            tester.push(());
        }
        assert_eq!(tester.len(), len);
        assert_eq!(tester.iter().count(), len);
        tester.clear();
        assert_eq!(tester.len(), 0);
    }
    println!("ok");
}
"#,
    );
    assert_eq!(stdout, "ok\n");
}

/// A `BinaryHeap<()>` from `new`: pushes sift through the
/// storage-less buffer, and the iterator counts the
/// elements back.
#[test]
fn binary_heap_zst_new_push_iter() {
    let stdout = run_ok(
        "heap-zst-new",
        "heap_zst_new.rs",
        r#"use std::collections::BinaryHeap;
fn main() {
    let mut h: BinaryHeap<()> = BinaryHeap::new();
    h.push(());
    h.push(());
    h.push(());
    assert_eq!(h.len(), 3);
    assert_eq!(h.iter().count(), 3);
    assert_eq!(h.peek(), Some(&()));
    println!("ok");
}
"#,
    );
    assert_eq!(stdout, "ok\n");
}

/// Indexing a slice over a dangling pointer: every index
/// denotes the zero-sized element's single value.
#[test]
fn dangling_slice_zst_index() {
    let stdout = run_ok(
        "dangling-index",
        "dangling_index.rs",
        r#"fn main() {
    let s: &[()] = unsafe {
        std::slice::from_raw_parts(std::ptr::NonNull::dangling().as_ptr(), 3)
    };
    println!("{:?} {:?} {:?}", s[0], s[1], s[2]);
}
"#,
    );
    assert_eq!(stdout, "() () ()\n");
}

/// Iterating a slice over a dangling pointer: the count is
/// the fat length, read off the iterator's bounds.
#[test]
fn dangling_slice_zst_iter_count() {
    let stdout = run_ok(
        "dangling-iter",
        "dangling_iter.rs",
        r#"fn main() {
    let s: &[()] = unsafe {
        std::slice::from_raw_parts(std::ptr::NonNull::dangling().as_ptr(), 3)
    };
    println!("{} {}", s.iter().count(), s.iter().len());
}
"#,
    );
    assert_eq!(stdout, "3 3\n");
}

/// A `Vec<()>` with reserved capacity: pushes, an index
/// read, and an iterator count over the storage-less
/// buffer.
#[test]
fn zst_vec_with_capacity_iter() {
    let stdout = run_ok(
        "vec-zst-cap",
        "vec_zst_cap.rs",
        r#"fn main() {
    let mut v: Vec<()> = Vec::with_capacity(2);
    v.push(());
    v.push(());
    println!("{:?} {}", v[1], v.iter().count());
}
"#,
    );
    assert_eq!(stdout, "() 2\n");
}

/// A zero-sized array element type: the elements are
/// single-valued like the unit elements above.
#[test]
fn zst_array_elem_vec() {
    let stdout = run_ok(
        "vec-zst-array",
        "vec_zst_array.rs",
        r#"fn main() {
    let mut v: Vec<[u8; 0]> = Vec::with_capacity(2);
    v.push([]);
    v.push([]);
    println!("{} {} {:?}", v.len(), v.iter().count(), v[0]);
}
"#,
    );
    assert_eq!(stdout, "2 2 []\n");
}

/// A unit-struct element type: its single value is the
/// empty aggregate, fabricated by the same rescue.
#[test]
fn zst_unit_struct_vec() {
    let stdout = run_ok(
        "vec-zst-struct",
        "vec_zst_struct.rs",
        r#"#[derive(Debug)]
struct Z;
fn main() {
    let mut v: Vec<Z> = Vec::with_capacity(2);
    v.push(Z);
    v.push(Z);
    println!("{} {:?} {}", v.len(), v[0], v.iter().count());
}
"#,
    );
    assert_eq!(stdout, "2 Z 2\n");
}
