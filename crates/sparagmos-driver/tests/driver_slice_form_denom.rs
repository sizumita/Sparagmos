// Slice-form denomination tests: shapes where storage the
// model holds in slice form (a byte vector's element list,
// a fat reference over a chunk of elements, a vector in its
// sparse storage form) is accessed under an aggregate or
// array denomination the guest's types declare, and the two
// denominations must reconcile. Before the fix, all three
// stopped with a type mismatch in the interpreter:
//
// * a field read through a Pod struct pointer cast out of
//   a byte slice (the object crate's archive-header read
//   above all): the dereference recorded no denomination,
//   so the field step walked the buffer's byte elements
//   and stopped at the byte it landed on (field projection
//   on _N[8].6: expected tuple or ADT value, found unsigned
//   integer);
// * a whole-value write through the element reference the
//   drop glue forms over a vector in its sparse form (a
//   mem::replace inside the element's drop, the
//   regex-syntax Ast::drop shape): the write navigation
//   had no sparse-vector field step, though the read
//   projector has one (field write on _3.0: expected tuple
//   or ADT value, found vector value);
// * an array value read through an array reference formed
//   over a same-length slice chunk (the chunks_exact +
//   TryInto shape in serde_json's escape scanner): the
//   dereference yielded the slice value itself, which the
//   assignment check refused (expected Array(Uint(U8), 8),
//   found slice reference).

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
        "sparagmos-driver-slice-form-denom-{}-{tag}",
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

const HEADER_SRC: &str = r#"
#[repr(C)]
struct Header {
    name: [u8; 4],
    size: [u8; 2],
    term: [u8; 2],
}

fn main() {
    let mut buf: Vec<u8> = vec![0u8; 24];
    buf[8] = 65;
    buf[14] = 96;
    buf[15] = 10;
    let p = unsafe { buf.as_ptr().add(8) } as *const Header;
    let h = unsafe { &*p };
    assert_eq!(h.name[0], 65);
    assert_eq!(h.size, [0u8, 0]);
    assert_eq!(h.term, [96u8, 10]);
    let pm = p as *mut Header;
    unsafe { (*pm).term = [1u8, 2] };
    assert_eq!(buf[14], 1);
    assert_eq!(buf[15], 2);
    println!("header ok");
}
"#;

#[test]
fn pod_struct_fields_over_byte_vec() {
    let stdout = run_ok("header", "header.rs", HEADER_SRC);
    assert_eq!(stdout, "header ok\n");
}

const CHUNK_SRC: &str = r#"
fn main() {
    let data: Vec<u8> = (0u8..32).collect();
    let mut sum = 0i32;
    for chunk in data.chunks_exact(8) {
        let arr: [u8; 8] = chunk.try_into().unwrap();
        sum += i32::from(arr[0]) + i32::from(arr[7]);
    }
    assert_eq!(sum, 124);
    println!("chunk ok");
}
"#;

#[test]
fn chunk_try_into_array() {
    let stdout = run_ok("chunk", "chunk.rs", CHUNK_SRC);
    assert_eq!(stdout, "chunk ok\n");
}

const DROP_SRC: &str = r#"
struct Node(u32);

impl Drop for Node {
    fn drop(&mut self) {
        let old = std::mem::replace(self, Node(0));
        println!("drop {}", old.0);
        std::mem::forget(old);
    }
}

fn build() -> Vec<Node> {
    let mut v = Vec::new();
    v.push(Node(1));
    v.push(Node(2));
    v.push(Node(3));
    v
}

fn main() {
    let v = build();
    drop(v);
    println!("drop ok");
}
"#;

#[test]
fn drop_replace_write_into_sparse_vec_element() {
    let stdout = run_ok("drop", "drop.rs", DROP_SRC);
    assert_eq!(stdout, "drop 1\ndrop 2\ndrop 3\ndrop ok\n");
}
