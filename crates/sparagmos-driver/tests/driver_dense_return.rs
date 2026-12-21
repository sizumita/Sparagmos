//! Regression coverage for the dense byte-vector form: a
//! large byte buffer that crosses a call boundary in
//! element form (a `std::fs::read` result above all) keeps
//! the dense `Value::ByteVec` form, and reads of every
//! shape -- whole-buffer checksums, strided samples,
//! sub-slice windows, byte-indexed reads through a slice --
//! agree with the bytes on disk, instead of the read path
//! re-expanding or copying the buffer per access.
//!
//! The third test pins the aggregate-spelling pairing:
//! a returned buffer in the dense form compared against
//! the same vector in its raw ADT aggregate spelling (the
//! shape a `clone` of a read result takes against the
//! read result itself) must compare by elements, not by
//! the aggregate's header fields -- the equality pre-pass
//! once handed back those fields as the element list and
//! judged the two spellings of one buffer unequal.
//!
//! The second test pins the consumer side (Issue #1368):
//! a dense returned buffer handed to `String::from_utf8`
//! and to value equality / ordering must be served in its
//! dense form -- PR #1367's return-boundary translation
//! regressed fifteen procedure records to the
//! "type mismatch in interp conversion" bucket because
//! those two consumers matched only the sparse and
//! element forms.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-dense-return-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(src: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn pattern_byte(i: usize) -> u8 {
    ((i as u64).wrapping_mul(0x9E3779B97F4A7C15) >> 56) as u8
}

#[test]
fn dense_returned_buffer_reads_agree() {
    let dir = temp_dir("reads");
    let data_path = dir.join("data.bin");
    let len = 100_003usize;
    let mut data = Vec::with_capacity(len);
    for i in 0..len {
        data.push(pattern_byte(i));
    }
    std::fs::File::create(&data_path)
        .unwrap()
        .write_all(&data)
        .unwrap();

    let src = format!(
        r#"
fn read_all() -> Vec<u8> {{
    std::fs::read({path:?}).unwrap()
}}

fn pattern(i: usize) -> u8 {{
    ((i as u64).wrapping_mul(0x9E3779B97F4A7C15) >> 56) as u8
}}

fn main() {{
    let buf = read_all();
    assert_eq!(buf.len(), {len});
    // Whole-buffer checksum by index.
    let mut sum: u64 = 0;
    for i in 0..buf.len() {{
        sum = sum.wrapping_add((buf[i] as u64) << (i % 8));
    }}
    println!("sum {{}}", sum);
    // Strided samples against the pattern.
    let mut ok = true;
    let mut i = 0usize;
    while i < buf.len() {{
        if buf[i] != pattern(i) {{ ok = false; break; }}
        i += 977;
    }}
    println!("strided {{}}", ok);
    // A sub-slice window checksum.
    let win = &buf[12_345..87_654];
    let mut wsum: u64 = 0;
    for j in 0..win.len() {{
        wsum = wsum.wrapping_add((win[j] as u64) + (j as u64));
    }}
    println!("window {{}}", wsum);
    // Byte-indexed reads through a re-slice of a slice.
    let tail = &win[1000..2000];
    println!("tail-first {{}} tail-last {{}}", tail[0], tail[999]);
    // Mutation after the return: push, poke, pop.
    let mut buf = buf;
    buf.push(0xAB);
    buf[5] = 0xCD;
    let popped = buf.pop();
    println!("mutated {{}} {{}} {{}}", buf[5], popped.unwrap(), buf.len());
}}
"#,
        path = data_path.to_string_lossy(),
        len = len,
    );
    let src_path = dir.join("guest.rs");
    std::fs::write(&src_path, src).unwrap();

    let mut sum: u64 = 0;
    for i in 0..len {
        sum = sum.wrapping_add((pattern_byte(i) as u64) << (i % 8));
    }
    let mut wsum: u64 = 0;
    for j in 0..(87_654usize - 12_345) {
        wsum = wsum
            .wrapping_add((pattern_byte(12_345 + j) as u64) + (j as u64));
    }
    let expected = format!(
        "sum {sum}\nstrided true\nwindow {wsum}\ntail-first {} tail-last {}\nmutated 205 171 {}\n",
        pattern_byte(12_345 + 1000),
        pattern_byte(12_345 + 1999),
        len,
    );

    let out = run_driver(&src_path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(stdout, expected);
}

#[test]
fn dense_returned_buffer_from_utf8_and_equality() {
    let dir = temp_dir("consumers");
    let data_path = dir.join("data.bin");
    let len = 100_003usize;
    let mut data = Vec::with_capacity(len);
    for i in 0..len {
        data.push(b'a' + (i % 26) as u8);
    }
    std::fs::File::create(&data_path)
        .unwrap()
        .write_all(&data)
        .unwrap();

    let src = format!(
        r#"
fn read_all() -> Vec<u8> {{
    std::fs::read({path:?}).unwrap()
}}

fn main() {{
    let buf = read_all();
    // `String::from_utf8` over the dense returned buffer.
    let text = String::from_utf8(buf.clone()).unwrap();
    let bytes = text.as_bytes();
    let mut tsum: u64 = 0;
    for i in 0..bytes.len() {{
        tsum = tsum.wrapping_add(bytes[i] as u64);
    }}
    println!("utf8 {{}} {{}}", text.len(), tsum);
    // An invalid buffer takes the error path and hands
    // the vector back.
    let mut bad = buf.clone();
    bad[42] = 0xFF;
    match String::from_utf8(bad) {{
        Ok(_) => println!("bad ok"),
        Err(e) => println!("bad err {{}}", e.into_bytes().len()),
    }}
    // Equality and ordering between two dense returned
    // buffers, and against a mutated copy.
    let other = read_all();
    println!("eq {{}}", buf == other);
    let mut changed = read_all();
    changed[7] ^= 0x01;
    println!("ne {{}}", buf != changed);
    println!("ord {{}}", buf.cmp(&other) == std::cmp::Ordering::Equal);
    println!("lt {{}}", buf < changed);
}}
"#,
        path = data_path.to_string_lossy(),
    );
    let src_path = dir.join("guest.rs");
    std::fs::write(&src_path, src).unwrap();

    let mut tsum: u64 = 0;
    for i in 0..len {
        tsum = tsum.wrapping_add((b'a' + (i % 26) as u8) as u64);
    }
    let expected = format!(
        "utf8 {len} {tsum}\nbad err {len}\neq true\nne true\nord true\nlt true\n"
    );

    let out = run_driver(&src_path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(stdout, expected);
}

#[test]
fn dense_returned_buffer_clone_equality() {
    let dir = temp_dir("clone-eq");
    let data_path = dir.join("data.bin");
    let len = 8_001usize;
    let mut data = Vec::with_capacity(len);
    for i in 0..len {
        data.push(((i * 31 + 7) % 251) as u8);
    }
    std::fs::File::create(&data_path)
        .unwrap()
        .write_all(&data)
        .unwrap();

    let src = format!(
        r#"
fn pattern(i: usize) -> u8 {{
    ((i * 31 + 7) % 251) as u8
}}

fn main() {{
    let a = std::fs::read({path:?}).unwrap();
    // The clone crosses into the dense form; the read
    // result it is compared against keeps the aggregate
    // spelling. The two spellings of the one buffer are
    // equal, in both orders.
    let c = a.clone();
    println!("clone eq {{}}", c == a);
    println!("clone eq rev {{}}", a == c);
    println!("self eq {{}} {{}}", a == a, c == c);
    // A guest-built twin of the same bytes agrees with
    // both spellings.
    let mut v: Vec<u8> = Vec::new();
    v.extend((0..a.len()).map(|i| pattern(i)));
    println!("twin {{}} {{}}", v == a, v == c);
    println!("slices {{}}", &a[..] == &c[..]);
    // A mutated clone is unequal in both orders.
    let mut m = a.clone();
    m[7] ^= 0x01;
    println!("mut ne {{}} {{}}", m != a, a != m);
}}
"#,
        path = data_path.to_string_lossy(),
    );
    let src_path = dir.join("guest.rs");
    std::fs::write(&src_path, src).unwrap();

    let expected = "clone eq true\nclone eq rev true\nself eq true true\ntwin true true\nslices true\nmut ne true true\n";

    let out = run_driver(&src_path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(stdout, expected);
}
