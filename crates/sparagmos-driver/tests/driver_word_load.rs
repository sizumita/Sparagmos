//! Word loads over byte-denominated storage, and the
//! `memchr` retirement they unblock (phase 2, Issue
//! #1163, census family (b)-10).
//!
//! The defect, measured on the base commit in every
//! configuration: a load that reads a multi-byte scalar
//! from byte-denominated storage answered the single
//! byte at the load's position, zero-extended --
//! `(*(bytes.as_ptr() as *const u64)).read_unaligned()`
//! over a `[u8; 8]` yielded `0x0000000000000001` where
//! the bytes assemble to `0x0807060504030201` (the
//! `from_le_bytes` assembly of the same bytes was
//! exact). Four shared judgements composed the defect,
//! and the fix is in those judgements, not in any
//! caller:
//!
//! - The layout of a wrapper ADT (`ptr::Unaligned<T>`)
//!   was resolved program-wide by its bare definition
//!   name, which is ambiguous the moment two
//!   instantiations coexist in one program, so the
//!   foreign (byte-view) load declined and the ordinary
//!   projection answered element 0. Conversion now
//!   records, per body, the one concrete instantiation
//!   of each ADT the body itself mentions, and the
//!   foreign walk consults the executing body's table
//!   first.
//! - A span over a modelled collection's storage (a
//!   `Vec` place, an element block) is priced through
//!   the array of its stored elements: an index step
//!   over the collection's ADT birth prices by the
//!   instance's element tag, a sub-slice step prices
//!   its window, and an element block no record
//!   denominates whose stored units are all
//!   byte-sized scalars prices as the byte array of
//!   its length (the denomination the shaped-load
//!   composition reads from a block's units, taken
//!   over every unit).
//! - A shaped load whose target steps denominate in
//!   the load shape's own width (the cast that widened
//!   the pointer re-denominated its target) is judged
//!   against the byte-denominated target those steps
//!   denote.
//! - A shaped load over a string value's storage
//!   composes from the value's consecutive bytes: the
//!   sequence-base composition now covers `Value::Str`
//!   and precedes the single-element flattening, which
//!   answered the byte at the position.
//!
//! With the loads exact, the `Memchr` claim retires
//! under the MIR sysroot (predicate
//! `mir_std_str_search_kind`, which this lane creates
//! covering `StrSearcherNew` and `Memchr` together:
//! PR #1234, which retires the constructor alone, had
//! not landed when this lane branched, so the two
//! predicates union into the one body on rebase, and
//! its unit test's `memchr` non-retirement assertions
//! flip to retirement). The battery pins the
//! body-served scan across the position matrix --
//! lengths 16..=100, a hit at every offset, misses,
//! both directions including the `memrchr_aligned`
//! backward instance the `char` searcher's backward
//! step calls -- over borrowed and owned haystacks.
//!
//! Configuration notes, all measured on the base
//! commit: in the default configuration the forward
//! search is served by the claim's model (exact, and
//! pinned below in both configurations) and the
//! backward `char` search stops on the unconverted
//! `memrchr_aligned` call, so the matrix is pinned
//! under the MIR sysroot only. The plain-deref word
//! loads are likewise pinned under the sysroot only:
//! over modelled storage (a modelled `Vec`'s buffer,
//! a static) the default configuration's aligned-read
//! forms answer the byte at the position on the base
//! commit as well -- a pre-existing remainder of the
//! modelled forms, untouched here.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest. The MIR sysroot is
//! a host artifact, not a repo one: the tests locate
//! it through `SPARAGMOS_MIR_SYSROOT`, falling back
//! to `~/sysroot-mir-1.100.0-rel`, and skip when it
//! is absent (CI has none, and its behaviour must
//! stay the default one). The default-configuration
//! tests need no sysroot and always run.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Fixture directories this test process created under
/// the system temp directory, removed when the process
/// exits.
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-wordload-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The MIR sysroot to test against, when this host has
/// one.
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

fn run_driver(src: &Path, extra: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run sparagmos-driver");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin_bytes)
        .unwrap();
    drop(child.stdin.take());
    child.wait_with_output().expect("failed to run sparagmos-driver")
}

fn assert_run(tag: &str, out: &Output, code: i32, stdout: &str, stderr: &str) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "guest {tag} exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        stdout,
        "guest {tag} printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        stderr,
        "guest {tag} printed the wrong stderr"
    );
}

/// Run `src` in both configurations and require the
/// exact exit code and stream contents; `stderr` names
/// the guest file with the placeholder `{path}`.
fn assert_both(
    tag: &str,
    src: &str,
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = stderr.replace("{path}", &guest.display().to_string());
    let out = run_driver(&guest, &[], &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, &stderr);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// Run `src` under the MIR sysroot only (skipped when
/// this host has none) and require the exact exit code
/// and stream contents.
fn assert_mir(tag: &str, src: &str, code: i32, stdout: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, "");
}

#[test]
fn mixed_width_unaligned_loads() {
    // The measured minimal repro, with the second
    // punned width whose coexistence made the wrapper
    // layout ambiguous on the base commit.
    assert_both(
        "mixed-width",
        r#"fn main() {
    let bytes: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    let w = unsafe { (bytes.as_ptr() as *const u64).read_unaligned() };
    let w2 = unsafe { (bytes.as_ptr() as *const u32).read_unaligned() };
    println!("{w:#018x}");
    println!("{w2:#010x}");
}
"#,
        0,
        "0x0807060504030201\n0x04030201\n",
        "",
    );
}

#[test]
fn unaligned_load_shapes() {
    assert_both(
        "shapes",
        r#"fn main() {
    let a4: [u8; 4] = [1, 2, 3, 4];
    let x = unsafe { (a4.as_ptr() as *const u32).read_unaligned() };
    println!("a4u32 {x:#010x}");
    let a8: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    let y = unsafe { (a8.as_ptr() as *const u32).read_unaligned() };
    println!("a8u32 {y:#010x}");
    let a16: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    let z = unsafe { (a16.as_ptr() as *const u64).read_unaligned() };
    println!("a16u64 {z:#018x}");
    let z2 = unsafe { (a16.as_ptr().add(8) as *const u64).read_unaligned() };
    println!("a16u64@8 {z2:#018x}");
    let v: Vec<u8> = (1..=32u8).collect();
    let w = unsafe { (v.as_ptr() as *const usize).read_unaligned() };
    println!("vecusize {w:#018x}");
    let s: &[u8] = &v;
    let w2 = unsafe { (s.as_ptr() as *const u64).read_unaligned() };
    println!("sliceu64 {w2:#018x}");
}
"#,
        0,
        "a4u32 0x04030201\na8u32 0x04030201\na16u64 0x0807060504030201\na16u64@8 0x100f0e0d0c0b0a09\nvecusize 0x0807060504030201\nsliceu64 0x0807060504030201\n",
        "",
    );
}

#[test]
fn unaligned_loads_over_vec_offsets() {
    assert_both(
        "vec-offsets",
        r#"fn main() {
    let v: Vec<u8> = (1..=64u8).collect();
    for off in [0usize, 8, 16, 24, 32, 40, 48, 56] {
        let w = unsafe { (v.as_ptr().add(off) as *const u64).read_unaligned() };
        println!("off{off} {w:#018x}");
    }
}
"#,
        0,
        "off0 0x0807060504030201\noff8 0x100f0e0d0c0b0a09\noff16 0x1817161514131211\noff24 0x201f1e1d1c1b1a19\noff32 0x2827262524232221\noff40 0x302f2e2d2c2b2a29\noff48 0x3837363534333231\noff56 0x403f3e3d3c3b3a39\n",
        "",
    );
}

#[test]
fn plain_deref_word_loads() {
    // The aligned scans' own load form: a plain
    // dereference of a wider pointer over the buffer.
    // Pinned under the sysroot only (see the module
    // docs for the default configuration's modelled
    // forms).
    assert_mir(
        "plain-deref",
        r#"fn main() {
    unsafe {
        let s = String::from_utf8((1u8..=32).collect::<Vec<u8>>()).unwrap();
        let q = s.as_ptr();
        println!("str deref@8 {:#018x}", *(q.add(8) as *const usize));
        let lit = "0123456789abcdefghijklmnopqrstuv";
        let r = lit.as_ptr();
        println!("lit deref@8 {:#018x}", *(r.add(8) as *const usize));
        println!("lit deref@0 {:#018x}", *(r as *const usize));
    }
}
"#,
        0,
        "str deref@8 0x100f0e0d0c0b0a09\nlit deref@8 0x6665646362613938\nlit deref@0 0x3736353433323130\n",
    );
}

#[test]
fn forward_search_both_configurations() {
    // The forward scan: the claim's model in the
    // default configuration, the collected body under
    // the sysroot; both exact.
    assert_both(
        "forward-search",
        r#"fn main() {
    for len in [16usize, 25, 32, 64, 100] {
        for k in [len / 3, len - 1] {
            let v: Vec<u8> = (0..len).map(|i| if i == k { b'b' } else { b'a' }).collect();
            let s = std::str::from_utf8(&v).unwrap();
            println!("len={len} k={k} find={:?} contains={}", s.find('b'), s.contains('b'));
        }
        let v: Vec<u8> = vec![b'a'; len];
        let s = std::str::from_utf8(&v).unwrap();
        println!("len={len} miss find={:?} contains={}", s.find('b'), s.contains('b'));
    }
}
"#,
        0,
        "len=16 k=5 find=Some(5) contains=true\nlen=16 k=15 find=Some(15) contains=true\nlen=16 miss find=None contains=false\nlen=25 k=8 find=Some(8) contains=true\nlen=25 k=24 find=Some(24) contains=true\nlen=25 miss find=None contains=false\nlen=32 k=10 find=Some(10) contains=true\nlen=32 k=31 find=Some(31) contains=true\nlen=32 miss find=None contains=false\nlen=64 k=21 find=Some(21) contains=true\nlen=64 k=63 find=Some(63) contains=true\nlen=64 miss find=None contains=false\nlen=100 k=33 find=Some(33) contains=true\nlen=100 k=99 find=Some(99) contains=true\nlen=100 miss find=None contains=false\n",
        "",
    );
}

#[test]
fn memchr_position_matrix() {
    // The body-served scan across the position
    // matrix: lengths 16..=100, a hit at every
    // offset, misses, both directions (the backward
    // direction rides the `memrchr_aligned` instance),
    // over borrowed haystacks, with owned-`String`
    // spot checks and a two-hit haystack whose last
    // occurrence the backward scan must take.
    assert_mir(
        "memchr-matrix",
        r#"fn main() {
    let mut bad = 0;
    for len in 16..=100usize {
        for k in 0..len {
            let v: Vec<u8> = (0..len).map(|i| if i == k { b'b' } else { b'a' }).collect();
            let s = std::str::from_utf8(&v).unwrap();
            if s.find('b') != Some(k) || s.rfind('b') != Some(k) || !s.contains('b') {
                println!("BAD len={len} k={k} find={:?} rfind={:?}", s.find('b'), s.rfind('b'));
                bad += 1;
            }
        }
        let v: Vec<u8> = vec![b'a'; len];
        let s = std::str::from_utf8(&v).unwrap();
        if s.find('b') != None || s.rfind('b') != None || s.contains('b') {
            println!("BADMISS len={len}");
            bad += 1;
        }
        let mut v2: Vec<u8> = (0..len).map(|i| if i == len / 2 { b'b' } else { b'a' }).collect();
        let s2 = String::from_utf8(std::mem::take(&mut v2)).unwrap();
        if s2.find('b') != Some(len / 2) || s2.rfind('b') != Some(len / 2) {
            println!("BADOWN len={len} find={:?} rfind={:?}", s2.find('b'), s2.rfind('b'));
            bad += 1;
        }
    }
    let v: Vec<u8> = (0..64).map(|i| if i == 10 || i == 50 { b'b' } else { b'a' }).collect();
    let s = std::str::from_utf8(&v).unwrap();
    println!("two find={:?} rfind={:?}", s.find('b'), s.rfind('b'));
    println!("bad={bad}");
}
"#,
        0,
        "two find=Some(10) rfind=Some(50)\nbad=0\n",
    );
}
