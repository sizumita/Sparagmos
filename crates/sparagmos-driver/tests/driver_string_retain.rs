//! `String::retain` under the MIR sysroot: the claim
//! (`Builtin::StringRetain`) was already retired by the
//! alloc family's retirement list, so std's own body is
//! demanded -- and the body stopped, or silently lost
//! its compaction, over every string the value model had
//! not itself built in the real aggregate form.
//!
//! The body's shape is the whole difficulty: it takes
//! its buffer pointer out of the receiver through the
//! `as_mut_vec` field chain, compacts the buffer in
//! place with `ptr::copy` over that pointer, and commits
//! the new length through `set_len` (directly, or from
//! the panic guard's `Drop` when the predicate panics).
//! Three mechanism defects stood between that body and
//! native-identical runs:
//!
//! - The chain read that takes the buffer pointer went
//!   through the borrowing read, which never performed
//!   the materialisation preparation the owned read
//!   performs: over the abstract string form (what the
//!   `ToOwned` / `From` conversions leave in the slot)
//!   the structural walk stands still, so the "pointer"
//!   the body took was the string value itself, interned
//!   as a constant block -- and the compaction copy's
//!   destination resolved to a constant aggregate, which
//!   no write may mutate. The borrowing read now prepares
//!   the root exactly as the owned read does, and the
//!   preparation also rebuilds a modelled-form vector
//!   (the element list a conversion or a literal leaves
//!   in the vector position, e.g. inside a string
//!   `from_utf8` built) in its real aggregate form.
//! - A byte-priced write into a handle-held element
//!   block whose held value is a complete byte tuple
//!   (exactly the blocks the string/vector materialisation
//!   mints) was served from guest memory alone, on the
//!   premise that the held value defers to memory at
//!   byte positions; its element readers consult the
//!   held value, so the compaction copy landed in memory
//!   nobody read back and the retained prefix came out
//!   uncompacted. Such a write now falls through to the
//!   projected write whenever the held value covers the
//!   position.
//! - The buffer-chain completion that forms the
//!   pointer at a place walk's end now performs the
//!   same preparation before falling back to a
//!   first-element reference over the abstract form.
//!
//! Raw writes through a vector's own `as_mut_ptr` over
//! the modelled element-list form (a `vec!` literal, a
//! `to_vec` result) were lost by the same second defect
//! and are pinned here as well.
//!
//! Every expectation below is the native compiler's own
//! output for the same guest (exit code, stdout, and
//! stderr), required in the default configuration and
//! under the MIR sysroot alike. The MIR sysroot is a
//! host artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay the
//! default one). The default-configuration tests need
//! no sysroot and always run.
//!
//! Two neighbouring shapes stay as they stand, recorded
//! here so the boundary is explicit: a `String` nested
//! in a guest struct's field -- the place walk loses
//! the declared type at the ADT field step (the
//! interpreter keeps no field-type table for ADT
//! instances), so neither the chain preparation nor the
//! buffer-chain completion, both keyed on the root
//! local's type, engages for it; and a raw pointer
//! formed by `String::as_ptr` / `String::as_mut_ptr`
//! over a string still in the abstract form, whose
//! formation denotes the string value itself (reads
//! through it see the right bytes; its identity
//! compares equal to the source literal's address, and
//! a write through it stops at the place walk).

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
        "sparagmos-driver-retain-{}-{tag}",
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

/// A plain successful guest: exit code 0, the given
/// stdout, empty stderr, in both configurations.
fn assert_ok(tag: &str, src: &str, stdout: &str) {
    assert_both(tag, src, 0, stdout, "");
}

#[test]
fn retain_from_literal() {
    assert_ok(
        "from-literal",
        r#"fn main() {
    let mut s = String::from("hello world");
    s.retain(|c| c != 'l');
    println!("out=[{}] len={}", s, s.len());
}
"#,
        "out=[heo word] len=8\n",
    );
}

#[test]
fn retain_to_owned() {
    assert_ok(
        "to-owned",
        r#"fn main() {
    let mut s = "hello world".to_owned();
    s.retain(|c| c != 'l');
    println!("out=[{}] len={}", s, s.len());
}
"#,
        "out=[heo word] len=8\n",
    );
}

#[test]
fn retain_to_string() {
    assert_ok(
        "to-string",
        r#"fn main() {
    let mut s = "hello world".to_string();
    s.retain(|c| c != 'l');
    println!("out=[{}] len={}", s, s.len());
}
"#,
        "out=[heo word] len=8\n",
    );
}

#[test]
fn retain_from_utf8_vec() {
    assert_ok(
        "from-utf8-vec",
        r#"fn main() {
    let mut s = String::from_utf8(vec![104, 101, 108, 108, 111]).unwrap();
    s.retain(|c| c != 'l');
    println!("out=[{}] len={}", s, s.len());
}
"#,
        "out=[heo] len=3\n",
    );
}

#[test]
fn retain_collected() {
    assert_ok(
        "collected",
        r#"fn main() {
    let mut s: String = "hello world".chars().collect();
    s.retain(|c| c != 'l');
    println!("out=[{}] len={}", s, s.len());
}
"#,
        "out=[heo word] len=8\n",
    );
}

#[test]
fn retain_push_str_built() {
    assert_ok(
        "push-str-built",
        r#"fn main() {
    let mut s = String::new();
    s.push_str("hello world");
    s.retain(|c| c != 'l');
    println!("out=[{}] len={}", s, s.len());
}
"#,
        "out=[heo word] len=8\n",
    );
}

#[test]
fn retain_format_built() {
    assert_ok(
        "format-built",
        r#"fn main() {
    let mut s = format!("hello {}", "world");
    s.retain(|c| c != 'l');
    println!("out=[{}] len={}", s, s.len());
}
"#,
        "out=[heo word] len=8\n",
    );
}

#[test]
fn retain_capturing_closure() {
    assert_ok(
        "capturing",
        r#"fn main() {
    let mut seen = 0usize;
    let mut s = String::from("a1b2c3");
    s.retain(|c| {
        seen += 1;
        c.is_alphabetic()
    });
    println!("a=[{}] seen={}", s, seen);
    let limit = 'm';
    let mut t = String::from("abcdefghijklmnopqrstuvwxyz");
    t.retain(|c| c <= limit);
    println!("b=[{}]", t);
}
"#,
        "a=[abc] seen=6\nb=[abcdefghijklm]\n",
    );
}

#[test]
fn retain_remove_all_and_none() {
    assert_ok(
        "all-none",
        r#"fn main() {
    let mut a = String::from("abc");
    a.retain(|_| false);
    println!("a=[{}] len={}", a, a.len());
    let mut b = String::from("abc");
    b.retain(|_| true);
    println!("b=[{}] len={}", b, b.len());
}
"#,
        "a=[] len=0\nb=[abc] len=3\n",
    );
}

#[test]
fn retain_empty() {
    assert_ok(
        "empty",
        r#"fn main() {
    let mut a = String::new();
    a.retain(|c| c != 'x');
    println!("a=[{}] len={}", a, a.len());
    let mut b = String::from("");
    b.retain(|_| false);
    println!("b=[{}] len={}", b, b.len());
}
"#,
        "a=[] len=0\nb=[] len=0\n",
    );
}

#[test]
fn retain_multibyte() {
    assert_ok(
        "multibyte",
        r#"fn main() {
    let mut s = String::from("aé日b本c");
    s.retain(|c| c.is_ascii_alphabetic());
    println!("a=[{}] bytes={}", s, s.len());
    let mut t = String::from("aé日b本c");
    t.retain(|c| !c.is_ascii());
    println!("b=[{}] bytes={}", t, t.len());
    let mut u = String::from("aé日b");
    u.retain(|c| !c.is_ascii_alphabetic());
    println!("c=[{}] bytes={}", u, u.len());
}
"#,
        "a=[abc] bytes=3\nb=[é日本] bytes=8\nc=[é日] bytes=5\n",
    );
}

#[test]
fn retain_panic_midway() {
    assert_both(
        "panic-midway",
        r#"fn main() {
    let mut s = String::from("hello world");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.retain(|c| {
            if c == 'w' {
                panic!("boom");
            }
            c != 'l'
        });
    }));
    println!("panicked={} s=[{}] len={}", r.is_err(), s, s.len());
}
"#,
        0,
        "panicked=true s=[heo ] len=4\n",
        "\nthread 'main' (1) panicked at {path}:6:17:\nboom\n\
         note: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
    );
}

#[test]
fn retain_panic_on_first_char() {
    assert_both(
        "panic-first",
        r#"fn main() {
    let mut s = String::from("hello");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.retain(|c| {
            if c == 'h' {
                panic!("first");
            }
            true
        });
    }));
    println!("panicked={} s=[{}] len={}", r.is_err(), s, s.len());
}
"#,
        0,
        "panicked=true s=[hello] len=5\n",
        "\nthread 'main' (1) panicked at {path}:6:17:\nfirst\n\
         note: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
    );
}

#[test]
fn retain_panic_on_last_char() {
    assert_both(
        "panic-last",
        r#"fn main() {
    let mut t = String::from("hello");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        t.retain(|c| {
            if c == 'o' {
                panic!("last");
            }
            c != 'l'
        });
    }));
    println!("panicked={} s=[{}] len={}", r.is_err(), t, t.len());
}
"#,
        0,
        "panicked=true s=[he] len=2\n",
        "\nthread 'main' (1) panicked at {path}:6:17:\nlast\n\
         note: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
    );
}

#[test]
fn retain_via_deref_chains() {
    assert_ok(
        "deref-chains",
        r#"fn helper(s: &mut String) {
    s.retain(|c| c != 'x');
}
fn main() {
    let mut b = Box::new(String::from("axbxc"));
    helper(&mut b);
    let r = &mut *b;
    r.retain(|c| c != 'a');
    println!("a=[{}]", b);
    let mut s = String::from("xox");
    helper(&mut s);
    println!("b=[{}]", s);
}
"#,
        "a=[bc]\nb=[o]\n",
    );
}

#[test]
fn retain_composed_with_push_pop() {
    assert_ok(
        "composed",
        r#"fn main() {
    let mut s = String::from("hello world");
    s.retain(|c| c != 'l');
    s.push_str("!");
    let p = s.pop();
    s.push('?');
    println!("out=[{}] pop={:?}", s, p);
}
"#,
        "out=[heo word?] pop=Some('!')\n",
    );
}

#[test]
fn retain_capacity_and_shrunk() {
    assert_ok(
        "capacity-shrunk",
        r#"fn main() {
    let mut t = String::with_capacity(32);
    t.push_str("hello world");
    t.retain(|c| c != 'l');
    println!("a=[{}]", t);
    let mut u = String::from("hello world");
    u.pop();
    u.pop();
    u.retain(|c| c != 'l');
    println!("b=[{}]", u);
}
"#,
        "a=[heo word]\nb=[heo wor]\n",
    );
}

#[test]
fn string_into_bytes_raw_write() {
    assert_ok(
        "into-bytes-raw",
        r#"fn main() {
    let s = String::from("hello world");
    let mut v = s.into_bytes();
    unsafe {
        *v.as_mut_ptr().add(2) = b'x';
    }
    let back = String::from_utf8(v).unwrap();
    println!("out=[{}]", back);
}
"#,
        "out=[hexlo world]\n",
    );
}

#[test]
fn vec_literal_raw_write() {
    assert_ok(
        "vec-literal-raw",
        r#"fn main() {
    let mut v = vec![104u8, 101, 108, 108, 111];
    unsafe {
        *v.as_mut_ptr().add(2) = 120;
    }
    println!("out={:?}", v);
}
"#,
        "out=[104, 101, 120, 108, 111]\n",
    );
}
