// Sub-slice view denomination tests: reads of a
// #[repr(C)] header through a `pod::from_bytes`-style
// reference cast whose pointer is derived from a SUB-SLICE
// of the byte buffer (`&data[offset..offset + size]`, the
// object crate's `ReadRef::read_at` shape), where the
// header's fields include an array field and endian-wrapper
// tuple-struct siblings (`U16<E>([u8; 2], PhantomData<E>)`).
//
// Before the fix, the sub-slice step composed a flat byte
// window for the cast, and the recorded view step over that
// window was a no-op for the structural projector: an array
// field read collapsed to its first element as a scalar
// (`e_ident.magic` read 127 instead of [127, 69, 76, 70]),
// and a following field step stopped with a type mismatch
// (field projection on _1[0..64][0] as view Adt(Header).0.1:
// expected tuple or ADT value, found unsigned integer). The
// same cast through the buffer's base pointer (see
// driver_slice_form_denom) priced the view correctly; only
// the sub-slice-derived pointer collapsed. The window now
// prices its view step by constructing the viewed value
// from the window's bytes, in both the owned and the
// borrowing read.
//
// The layered shape at the end of this file pins the
// companion gate: the same header read through a plain
// fat dereference, where the header type is generic (its
// fields are endian wrappers parameterised by `E`). The
// IR types name the bare definition, whose size the
// layout table -- keyed by instance -- does not price,
// so the dereference's byte-position gate declined and
// the view step was never recorded; the gate now prices
// the pointee through the instance-resolving walk.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
        "sparagmos-driver-pod-subslice-denom-{}-{tag}",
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

// The object crate's ELF header shape in miniature: a
// nested ident struct (array field plus plain scalars)
// followed by endian-wrapper tuple-struct siblings of
// three widths, read through a generic `read_at` that
// slices the buffer before casting -- the exact shape
// File::parse walks. The assertions read the array field
// by value copy, by element, and by PartialEq through the
// reference (the comparison FileHeader::is_supported
// performs).
const HEADER_SRC: &str = r#"
use std::marker::PhantomData;
use std::mem;

#[derive(Clone, Copy)]
struct U16<E>([u8; 2], PhantomData<E>);
#[derive(Clone, Copy)]
struct U32<E>([u8; 4], PhantomData<E>);
#[derive(Clone, Copy)]
struct U64<E>([u8; 8], PhantomData<E>);
#[derive(Clone, Copy)]
struct Native;

#[repr(C)]
#[derive(Clone, Copy)]
struct Ident {
    magic: [u8; 4],
    class: u8,
    data: u8,
    version: u8,
    os_abi: u8,
    abi_version: u8,
    padding: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    e_ident: Ident,
    e_type: U16<Native>,
    e_machine: U16<Native>,
    e_version: U32<Native>,
    e_entry: U64<Native>,
    e_phoff: U64<Native>,
    e_shoff: U64<Native>,
    e_flags: U32<Native>,
    e_ehsize: U16<Native>,
    e_phentsize: U16<Native>,
    e_phnum: U16<Native>,
    e_shentsize: U16<Native>,
    e_shnum: U16<Native>,
    e_shstrndx: U16<Native>,
}

fn from_bytes<T>(data: &[u8]) -> &T {
    unsafe { &*data.as_ptr().cast::<T>() }
}

fn read_at<T>(data: &[u8], offset: usize) -> &T {
    let size = mem::size_of::<T>();
    from_bytes(&data[offset..offset + size])
}

fn main() {
    let mut blob = vec![0u8; 512];
    blob[0] = 0x7f;
    blob[1] = 69;
    blob[2] = 76;
    blob[3] = 70;
    blob[4] = 2;
    blob[6] = 1;
    let data: &[u8] = &blob;
    let header: &Header = read_at(data, 0);
    let ident = &header.e_ident;
    assert_eq!(ident.magic, [0x7f, 69, 76, 70]);
    assert_eq!(ident.class, 2);
    assert_eq!(ident.version, 1);
    let m = ident.magic;
    assert_eq!(m[0], 0x7f);
    assert_eq!(m[1], 69);
    assert_eq!(m[2], 76);
    assert_eq!(m[3], 70);
    assert!(ident.magic == [0x7f, 69, 76, 70]);
    println!("magic: {:?}", ident.magic);
    println!("subslice header ok");
}
"#;

#[test]
fn subslice_view_nested_header() {
    let stdout = run_ok("header", "header.rs", HEADER_SRC);
    assert_eq!(stdout, "magic: [127, 69, 76, 70]\nsubslice header ok\n");
}

// Plain scalar fields only (no wrappers, no nesting)
// through the same sub-slice cast: the collapse is not
// wrapper-specific -- the second field step over the flat
// window stopped the same way. What read correctly before
// the fix is the base-pointer cast of the same shapes (the
// control at the end of this file); the sub-slice-derived
// pointer is the dividing line.
const SCALAR_SRC: &str = r#"
use std::mem;

#[repr(C)]
#[derive(Clone, Copy)]
struct Scalars {
    a: u8,
    b: u8,
    c: u16,
    d: u32,
}

fn from_bytes<T>(data: &[u8]) -> &T {
    unsafe { &*data.as_ptr().cast::<T>() }
}

fn read_at<T>(data: &[u8], offset: usize) -> &T {
    let size = mem::size_of::<T>();
    from_bytes(&data[offset..offset + size])
}

fn main() {
    let mut blob = vec![0u8; 64];
    blob[0] = 9;
    blob[1] = 8;
    blob[2] = 7;
    blob[3] = 6;
    blob[4] = 5;
    blob[5] = 4;
    blob[6] = 3;
    blob[7] = 2;
    let data: &[u8] = &blob;
    let s: &Scalars = read_at(data, 0);
    assert_eq!(s.a, 9);
    assert_eq!(s.b, 8);
    assert_eq!(s.c.to_ne_bytes(), [7, 6]);
    assert_eq!(s.d.to_ne_bytes(), [5, 4, 3, 2]);
    println!("scalar ok");
}
"#;

#[test]
fn subslice_view_plain_scalar_control() {
    let stdout = run_ok("scalar", "scalar.rs", SCALAR_SRC);
    assert_eq!(stdout, "scalar ok\n");
}

// The wrapper sibling BEFORE the array field: the cast
// must price the array field at its own offset, not at
// the window's first byte.
const WRAPPER_FIRST_SRC: &str = r#"
use std::marker::PhantomData;
use std::mem;

#[derive(Clone, Copy)]
struct U16<E>([u8; 2], PhantomData<E>);
#[derive(Clone, Copy)]
struct Native;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: U16<Native>,
    magic: [u8; 4],
    tail: [u8; 2],
}

fn from_bytes<T>(data: &[u8]) -> &T {
    unsafe { &*data.as_ptr().cast::<T>() }
}

fn read_at<T>(data: &[u8], offset: usize) -> &T {
    let size = mem::size_of::<T>();
    from_bytes(&data[offset..offset + size])
}

fn main() {
    let mut blob = vec![0u8; 64];
    blob[2] = 0x7f;
    blob[3] = 69;
    blob[4] = 76;
    blob[5] = 70;
    let data: &[u8] = &blob;
    let h: &Header = read_at(data, 0);
    assert_eq!(h.magic, [0x7f, 69, 76, 70]);
    println!("magic: {:?}", h.magic);
    println!("wrapper first ok");
}
"#;

#[test]
fn subslice_view_wrapper_before_array() {
    let stdout = run_ok("wrapper-first", "wrapper_first.rs", WRAPPER_FIRST_SRC);
    assert_eq!(stdout, "magic: [127, 69, 76, 70]\nwrapper first ok\n");
}

// The array field first with a wider (U32) wrapper sibling
// and no nesting: before the fix this shape read the array
// field's first element silently (no error, wrong value).
const WIDE_WRAPPER_SRC: &str = r#"
use std::marker::PhantomData;
use std::mem;

#[derive(Clone, Copy)]
struct U32<E>([u8; 4], PhantomData<E>);
#[derive(Clone, Copy)]
struct Native;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    magic: [u8; 4],
    wide: U32<Native>,
    tail: [u8; 2],
}

fn from_bytes<T>(data: &[u8]) -> &T {
    unsafe { &*data.as_ptr().cast::<T>() }
}

fn read_at<T>(data: &[u8], offset: usize) -> &T {
    let size = mem::size_of::<T>();
    from_bytes(&data[offset..offset + size])
}

fn main() {
    let mut blob = vec![0u8; 64];
    blob[0] = 0x7f;
    blob[1] = 69;
    blob[2] = 76;
    blob[3] = 70;
    blob[8] = 42;
    blob[9] = 43;
    let data: &[u8] = &blob;
    let h: &Header = read_at(data, 0);
    assert_eq!(h.magic, [0x7f, 69, 76, 70]);
    assert_eq!(h.tail, [42, 43]);
    println!("magic: {:?}", h.magic);
    println!("wide wrapper ok");
}
"#;

#[test]
fn subslice_view_array_before_wide_wrapper() {
    let stdout = run_ok("wide-wrapper", "wide_wrapper.rs", WIDE_WRAPPER_SRC);
    assert_eq!(stdout, "magic: [127, 69, 76, 70]\nwide wrapper ok\n");
}

// The control: the full header shape of HEADER_SRC read
// through the buffer's BASE pointer (no sub-slice step).
// This shape priced the view correctly before the fix and
// must stay correct -- the dividing line is the sub-slice
// step in the pointer's derivation, not the header shape.
const CONTROL_SRC: &str = r#"
use std::marker::PhantomData;

#[derive(Clone, Copy)]
struct U16<E>([u8; 2], PhantomData<E>);
#[derive(Clone, Copy)]
struct U32<E>([u8; 4], PhantomData<E>);
#[derive(Clone, Copy)]
struct U64<E>([u8; 8], PhantomData<E>);
#[derive(Clone, Copy)]
struct Native;

#[repr(C)]
#[derive(Clone, Copy)]
struct Ident {
    magic: [u8; 4],
    class: u8,
    data: u8,
    version: u8,
    os_abi: u8,
    abi_version: u8,
    padding: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    e_ident: Ident,
    e_type: U16<Native>,
    e_machine: U16<Native>,
    e_version: U32<Native>,
    e_entry: U64<Native>,
    e_phoff: U64<Native>,
    e_shoff: U64<Native>,
    e_flags: U32<Native>,
    e_ehsize: U16<Native>,
    e_phentsize: U16<Native>,
    e_phnum: U16<Native>,
    e_shentsize: U16<Native>,
    e_shnum: U16<Native>,
    e_shstrndx: U16<Native>,
}

fn main() {
    let mut blob = vec![0u8; 512];
    blob[0] = 0x7f;
    blob[1] = 69;
    blob[2] = 76;
    blob[3] = 70;
    blob[4] = 2;
    blob[6] = 1;
    let header: &Header = unsafe { &*blob.as_ptr().cast::<Header>() };
    let ident = &header.e_ident;
    assert_eq!(ident.magic, [0x7f, 69, 76, 70]);
    assert_eq!(ident.class, 2);
    assert_eq!(ident.version, 1);
    println!("magic: {:?}", ident.magic);
    println!("base pointer control ok");
}
"#;

#[test]
fn base_pointer_view_control() {
    let stdout = run_ok("control", "control.rs", CONTROL_SRC);
    assert_eq!(stdout, "magic: [127, 69, 76, 70]\nbase pointer control ok\n");
}

// The layered generic shape: a full ELF-style header
// (nested ident struct, endian-wrapper fields parameterised
// by a generic `E`) read in a separate function through a
// sub-slice cast over a caller-owned buffer -- the object
// crate's `FileHeader::parse` over `fs::read` bytes. At the
// base the magic check read the ident through the collapsed
// denomination and `is_supported` came out false.
const LAYERED_SRC: &str = r#"
use std::marker::PhantomData;
use std::mem;
#[derive(Clone, Copy)]
struct U16<E>([u8; 2], PhantomData<E>);
#[derive(Clone, Copy)]
struct U32<E>([u8; 4], PhantomData<E>);
#[derive(Clone, Copy)]
struct U64<E>([u8; 8], PhantomData<E>);
#[derive(Clone, Copy)]
struct Native;
#[repr(C)]
#[derive(Clone, Copy)]
struct Ident { magic: [u8; 4], class: u8, data: u8, version: u8, os_abi: u8, abi_version: u8, padding: [u8; 7] }
#[repr(C)]
#[derive(Clone, Copy)]
struct Header { e_ident: Ident, e_type: U16<Native>, e_machine: U16<Native>, e_version: U32<Native>, e_entry: U64<Native>, e_phoff: U64<Native>, e_shoff: U64<Native>, e_flags: U32<Native>, e_ehsize: U16<Native>, e_phentsize: U16<Native>, e_phnum: U16<Native>, e_shentsize: U16<Native>, e_shnum: U16<Native>, e_shstrndx: U16<Native> }
impl Header {
    fn e_ident(&self) -> &Ident { &self.e_ident }
    fn is_supported(&self) -> bool {
        let ident = self.e_ident();
        ident.magic == [0x7f, 69, 76, 70] && ident.class == 2 && (ident.data == 1 || ident.data == 2) && ident.version == 1
    }
}
fn from_bytes<T>(data: &[u8]) -> &T { unsafe { &*data.as_ptr().cast::<T>() } }
fn read_at<T>(data: &[u8], offset: usize) -> &T { let size = mem::size_of::<T>(); from_bytes(&data[offset..offset + size]) }
fn parse(data: &[u8]) -> bool {
    let header: &Header = read_at(data, 0);
    header.is_supported()
}
fn main() {
    let mut blob: Vec<u8> = vec![0; 64];
    blob[0] = 0x7f; blob[1] = 69; blob[2] = 76; blob[3] = 70;
    blob[4] = 2; blob[5] = 1; blob[6] = 1;
    let ok = parse(&*blob);
    println!("supported: {ok}");
    assert!(ok);
    println!("layered header ok");
}
"#;

#[test]
fn subslice_view_layered_generic_header() {
    let stdout = run_ok("layered", "layered.rs", LAYERED_SRC);
    assert_eq!(stdout, "supported: true\nlayered header ok\n");
}
