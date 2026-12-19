//! Sub-slice pointer identity over constant and string-backed
//! byte storage: build small fixture programs in a temp dir,
//! execute them with `sparagmos-driver run`, and check the
//! exit-code contract (0 = normal termination, 101 = guest
//! panic, 2 = could not convert/execute, with the reason on
//! stderr).
//!
//! A windowed sub-slice (a `chunks_exact` yield, a range
//! rest-slice) must keep denoting the storage it was cut from:
//! `offset_from` against the whole slice's data pointer is the
//! arithmetic serde_json's `SliceRead` performs for every
//! string token, and it only gives the right answer when the
//! chunk pointer and the base pointer price as addresses into
//! one allocation. Over a byte-string literal the base slice
//! is a constant whose elements carry no recorded width, and
//! over a `String` the rest slice and the chunks are cut
//! through struct fields and `try_into` array reads; both
//! shapes used to price the two pointers as unrelated identity
//! carves, so the measured index came out as a multiple of
//! 64 KiB and the reader panicked out of bounds.
//!
//! The Vec-backed case pins the same disease over a live
//! allocation: a range window over a `Vec`'s storage was
//! materialised as a snapshot too, so its chunks priced as
//! an unrelated allocation. The control pins the reading
//! that already worked: chunk contents over a whole slice,
//! with no pointer arithmetic.
//!
//! The MIR-configuration case pins the window's other
//! denomination: under the MIR sysroot a chunk step's
//! remaining slice is a fat pointer whose base is the
//! vector's own place with a sub-slice step appended, and
//! reading that window back (a collected chunk's `Debug`
//! print, an `nth` result) applied the step to the
//! vector's aggregate value -- whose fields are its
//! buffer header and length, not its elements -- so the
//! reading panicked out of range or served the header's
//! parts as elements.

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
        "sparagmos-driver-subslice-identity-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, name: &str, src: &str) {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
}

/// `chunks_exact` over the rest of a byte-string literal,
/// each chunk pointer measured against the whole slice:
/// the offsets must be the element positions, for the
/// byte-string source and for the `&str` source alike. On
/// the base build the constant's pointers priced as
/// unrelated identity carves and the guest's own assertions
/// panicked (exit 101) or the run stopped.
#[test]
fn chunks_exact_offset_from_over_a_constant_literal() {
    run_ok(
        "constant-literal",
        "constant_literal.rs",
        r#"
struct R<'a> {
    slice: &'a [u8],
}

impl<'a> R<'a> {
    fn go(&mut self) {
        let rest = &self.slice[3..];
        assert_eq!(
            unsafe { rest.as_ptr().offset_from(self.slice.as_ptr()) },
            3
        );
        for (i, chunk) in rest.chunks_exact(8).enumerate() {
            let off = unsafe { chunk.as_ptr().offset_from(self.slice.as_ptr()) };
            assert_eq!(off, 3 + (i * 8) as isize, "chunk {i}");
        }
    }
}

fn main() {
    let b: &[u8] = b"{\"target-mcount\": \"plain\"}";
    let mut r = R { slice: b };
    r.go();
    let s: &str = "{\"target-mcount\": \"plain\"}";
    let mut r2 = R { slice: s.as_bytes() };
    r2.go();
    println!("done");
}
"#,
    );
}

/// The serde_json `SliceRead::skip_to_escape` shape over a
/// slice held in nested struct fields: the scan reads
/// 8-byte chunks through `try_into`, and on a masked hit
/// it recomputes the index from the chunk pointer with
/// `offset_from`. The recomputed index must land on the
/// closing quote of the key. The storage here is a `Vec`
/// (a live allocation); the same shape over a modelled
/// `String`'s bytes still misprices the window by the
/// modelled aggregate's stride (its `as_bytes` base and
/// its range windows price from different roots), a
/// recorded remainder outside this lane's mechanisms.
#[test]
fn struct_held_rest_chunks_with_try_into_reads() {
    run_ok(
        "struct-held-skip",
        "struct_held_skip.rs",
        r#"
struct SliceRead<'a> {
    slice: &'a [u8],
    index: usize,
}
struct StrRead<'a> {
    delegate: SliceRead<'a>,
}
struct De<'a> {
    read: StrRead<'a>,
}

impl<'a> SliceRead<'a> {
    fn skip_to_escape(&mut self) {
        if self.index == self.slice.len() {
            return;
        }
        let c = self.slice[self.index];
        if c == b'"' || c == b'\\' || c < 0x20 {
            return;
        }
        self.index += 1;
        let rest = &self.slice[self.index..];
        for chunk in rest.chunks_exact(8) {
            let chars = u64::from_le_bytes(chunk.try_into().unwrap());
            let one: u64 = u64::MAX / 255;
            let contains_ctrl = chars.wrapping_sub(one * 0x20) & !chars;
            let chars_quote = chars ^ (one * u64::from(b'"'));
            let contains_quote = chars_quote.wrapping_sub(one) & !chars_quote;
            let chars_bs = chars ^ (one * u64::from(b'\\'));
            let contains_bs = chars_bs.wrapping_sub(one) & !chars_bs;
            let masked = (contains_ctrl | contains_quote | contains_bs) & (one << 7);
            if masked != 0 {
                self.index = unsafe {
                    chunk.as_ptr().offset_from(self.slice.as_ptr())
                } as usize
                    + masked.trailing_zeros() as usize / 8;
                return;
            }
        }
        self.index += rest.len() / 8 * 8;
    }
}

fn main() {
    let owned: Vec<u8> = b"{\"target-mcount\": \"plain\"}".to_vec();
    let mut de = De {
        read: StrRead {
            delegate: SliceRead { slice: &owned[..], index: 0 },
        },
    };
    // Opening quote of the key is at 1; parse_str_bytes
    // starts with index at the first content byte.
    de.read.delegate.index = 2;
    de.read.delegate.skip_to_escape();
    let idx = de.read.delegate.index;
    assert_eq!(idx, 15, "closing quote position");
    assert_eq!(de.read.delegate.slice[idx], b'"');
    println!("done");
}
"#,
    );
}

/// The same windowing over a Vec-backed slice: the range
/// window over the vector's storage was a materialised
/// snapshot on the base build, and the first chunk's
/// `offset_from` came back as an unrelated-address
/// difference instead of 1.
#[test]
fn vec_backed_rest_chunks_offset_from() {
    run_ok(
        "vec-backed",
        "vec_backed.rs",
        r#"
fn main() {
    let data: Vec<u8> = (0..40u8).map(|i| b'a' + (i % 26)).collect();
    let slice = &data[..];
    let rest = &slice[1..];
    assert_eq!(
        unsafe { rest.as_ptr().offset_from(slice.as_ptr()) },
        1
    );
    for (k, chunk) in rest.chunks_exact(8).enumerate() {
        let d = unsafe { chunk.as_ptr().offset_from(slice.as_ptr()) };
        assert_eq!(d, 1 + (k * 8) as isize, "chunk {k}");
    }
    println!("done");
}
"#,
    );
}

/// Control: chunk contents over a whole slice, read back
/// element by element. No pointer arithmetic is involved;
/// this reading was already exact on the base build and
/// must stay exact.
#[test]
fn whole_slice_chunk_contents_control() {
    run_ok(
        "whole-slice-contents",
        "whole_slice_contents.rs",
        r#"
fn main() {
    let data: Vec<u8> = (0..40u8).map(|i| b'a' + (i % 26)).collect();
    let slice = &data[..];
    let mut total = 0u32;
    for chunk in slice.chunks_exact(8) {
        assert_eq!(chunk.len(), 8);
        for (j, b) in chunk.iter().enumerate() {
            assert_eq!(*b, data[total as usize + j]);
        }
        total += 8;
    }
    assert_eq!(total, 40);
    let (a, b) = slice.split_at(16);
    assert_eq!(a.len(), 16);
    assert_eq!(b.len(), 24);
    assert_eq!(a[15], data[15]);
    assert_eq!(b[0], data[16]);
    println!("done");
}
"#,
    );
}


/// The MIR sysroot to test against, when this host has
/// one: the harness falls back to
/// `~/sysroot-mir-1.100.0-rel`, and the MIR test below
/// skips when neither is present.
fn mir_sysroot() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("SPARAGMOS_MIR_SYSROOT") {
        let path = PathBuf::from(path);
        if path.is_dir() {
            return Some(path);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let path = PathBuf::from(home).join("sysroot-mir-1.100.0-rel");
    path.is_dir().then_some(path)
}

/// Chunk windows over a vector's place under the MIR
/// sysroot: collecting the chunks, taking the second by
/// `nth`, and counting them must read the windows back as
/// the buffer's elements. On the base build the collected
/// print panicked out of range (the window step applied
/// to the vector aggregate's two fields) and the `nth`
/// result printed the header's parts as elements.
#[test]
fn vec_chunks_windows_under_the_mir_sysroot() {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir("mir-chunks");
    let path = fixture(
        &dir,
        "mir_chunks.rs",
        r#"
fn main() {
    let v: Vec<i32> = vec![10, 20, 30, 40];
    let chunks: Vec<&[i32]> = v.chunks(2).collect();
    println!("chunks={chunks:?}");
    let second: Vec<i32> = v.chunks(2).nth(1).unwrap().to_vec();
    println!("nth1={second:?}");
    println!("count={}", v.chunks(2).count());
}
"#,
    );
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg("--mir-sysroot")
        .arg(&sysroot)
        .arg(&path)
        .output()
        .expect("failed to run sparagmos-driver");
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "chunks=[[10, 20], [30, 40]]\nnth1=[30, 40]\ncount=2\n",
        "the windows must read back as the buffer's elements"
    );
}
