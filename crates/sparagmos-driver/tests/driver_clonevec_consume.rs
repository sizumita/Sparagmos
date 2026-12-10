//! Consumption of a body-built `Vec<String>` clone
//! (the slice `to_vec` production) under the MIR
//! sysroot (phase 2, Issue #1163, census family
//! (b)-2): the `CloneClone` claim's blocker (b) in
//! the record at `mir_std_deref_convert_kind`.
//!
//! With the claim experimentally lifted, the
//! body-served product's elements read back wrong:
//! iteration summed 4 where the native sum is 5
//! (every element answered length 2), the `Debug`
//! list walk stopped on a transmute, and a later
//! print panicked in the print machinery. The
//! production was exact -- the body's
//! spare-capacity writes leave each element in its
//! `MaybeUninit` shell in the fresh buffer, and the
//! dereference walk's peel enters that shell
//! correctly. The corruption was the
//! string-position materialisation's: the position
//! walk denominated a position by the payload type
//! the block's record declares (an element block
//! records its elements as `String`), so at a
//! shell-wrapped element it named the shell's own
//! slot as the `String` position, and the chain
//! conversion rewrote the shell's field -- the
//! payload `String` itself -- as if the shell were
//! the string, fabricating a one-element vector out
//! of the payload's own `Vec`; every later read
//! through the peel-entered target then landed one
//! level deep. The position walk now enters the
//! wrapper at the found position on the peel's own
//! evidence (the shared `wrapper_payload_matches`
//! in `find_string_position`), and with it the
//! whole consumption surface below is
//! native-identical with the claim lifted. The
//! hashbrown table clones (blocker (c) in the
//! same record) are cured by the sequence-access
//! judgements recorded in
//! `driver_hashclone_consume.rs`; the kind stays
//! claimed on the bulk and iterator routes over
//! aggregate elements recorded as blocker (d) in
//! the same record, so as shipped the guests
//! below pin the modelled surface, which is
//! native-exact for every shape here except the
//! capacity reads: the abstract
//! string model does not track allocation capacity,
//! so the capacity guest pins that stop in the
//! default configuration and the native output
//! under the MIR sysroot.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest unless a paragraph
//! above says otherwise. The MIR sysroot is a host
//! artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration tests
//! need no sysroot and always run.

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
        "sparagmos-driver-clonevec-{}-{tag}",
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

fn run_mir(src: &Path) -> Option<Output> {
    mir_sysroot().map(|sysroot| {
        run_driver(
            src,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            &[],
        )
    })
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
/// exact exit code and stream contents.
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
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// A guest the driver refuses (exit code 2) with
/// `fragment` in its report.
fn assert_stop(tag: &str, out: &Output, fragment: &str) {
    assert_eq!(
        out.status.code(),
        Some(2),
        "guest {tag} should stop: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(fragment),
        "guest {tag} stop should name {fragment:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Iteration over the product, element by element:
/// each element answers its own length (the lifted
/// measurement answered 2 for every element), and
/// the `Debug` walk completes.
#[test]
fn vec_string_clone_iteration_lengths() {
    assert_both(
        "vec-string-clone-iter",
        r#"fn main() {
    let v = vec![String::from("a"), String::from("bb"), String::from("ccc"), String::from("dddd")];
    let c = v.clone();
    let mut total = 0;
    for s in &c {
        println!("elem len {}", s.len());
        total += s.len();
    }
    println!("total {}", total);
    println!("debug {:?}", c);
}
"#,
        0,
        "elem len 1\n\
         elem len 2\n\
         elem len 3\n\
         elem len 4\n\
         total 10\n\
         debug [\"a\", \"bb\", \"ccc\", \"dddd\"]\n",
        "",
    );
}

/// Index reads after a full iteration (the lifted
/// measurement's iteration poisoned the later
/// reads), and the same consumption over a
/// push-built source's clone.
#[test]
fn vec_string_clone_index_after_iteration() {
    assert_both(
        "vec-string-clone-index",
        r#"fn main() {
    let v = vec![String::from("a"), String::from("bb"), String::from("ccc"), String::from("dddd")];
    let c = v.clone();
    let mut total = 0;
    for s in &c {
        total += s.len();
    }
    println!("total {}", total);
    for i in 0..c.len() {
        println!("idx {} len {} [{}]", i, c[i].len(), c[i]);
    }
    let mut w: Vec<String> = Vec::new();
    w.push(String::from("x"));
    w.push(String::from("yy"));
    let wc = w.clone();
    let mut n = 0;
    for s in &wc {
        n += s.len();
    }
    println!("push total {} debug {:?}", n, wc);
}
"#,
        0,
        "total 10\n\
         idx 0 len 1 [a]\n\
         idx 1 len 2 [bb]\n\
         idx 2 len 3 [ccc]\n\
         idx 3 len 4 [dddd]\n\
         push total 3 debug [\"x\", \"yy\"]\n",
        "",
    );
}

/// The `Debug` walk over the product and the prints
/// that follow it (the lifted measurement stopped
/// on a transmute in the walk and panicked in a
/// later print).
#[test]
fn vec_string_clone_debug_and_print() {
    assert_both(
        "vec-string-clone-debug",
        r#"fn main() {
    let v = vec![String::from("aa"), String::from("bbb")];
    let c = v.clone();
    println!("debug {:?}", c);
    println!("first {}", c[0]);
    println!("joined {}", c.concat());
    println!("done");
}
"#,
        0,
        "debug [\"aa\", \"bbb\"]\n\
         first aa\n\
         joined aabbb\n\
         done\n",
        "",
    );
}

/// Clones whose elements carry the strings one
/// level down: tuple elements and nested vectors,
/// consumed by `Debug` and by indexed length reads.
#[test]
fn vec_string_clone_tuple_and_nested() {
    assert_both(
        "vec-string-clone-nested",
        r#"fn main() {
    let vt = vec![(1, String::from("x")), (2, String::from("yy"))];
    let c = vt.clone();
    println!("vecT {:?}", c);
    let mut total = 0;
    for (n, s) in &c {
        total += n * s.len();
    }
    println!("weighted {}", total);
    let vv = vec![vec![String::from("a")], vec![String::from("bb"), String::from("ccc")]];
    let vc = vv.clone();
    println!("vecV {:?}", vc);
    println!("inner {} {}", vc[1][0].len(), vc[1][1].len());
}
"#,
        0,
        "vecT [(1, \"x\"), (2, \"yy\")]\n\
         weighted 5\n\
         vecV [[\"a\"], [\"bb\", \"ccc\"]]\n\
         inner 2 3\n",
        "",
    );
}

/// Capacity reads over the product: through the
/// iterator, through raw-pointer element references,
/// and through a slice iterator. The default
/// configuration's abstract string model does not
/// track allocation capacity and stops; the MIR
/// configuration answers natively in both services.
#[test]
fn vec_string_clone_capacity_reads() {
    let src = r#"fn main() {
    let v = vec![String::from("a"), String::from("bb"), String::from("ccc"), String::from("dddd")];
    let c = v.clone();
    for s in &c {
        println!("elem len {} cap {}", s.len(), s.capacity());
    }
    unsafe {
        let p = c.as_ptr();
        for i in 0..4 {
            let r = &*p.add(i);
            println!("raw{} len {} cap {}", i, r.len(), r.capacity());
        }
    }
    let s: &[String] = &c;
    for (i, e) in s.iter().enumerate() {
        println!("slice{} len {} cap {}", i, e.len(), e.capacity());
    }
}
"#;
    let dir = temp_dir("vec-string-clone-capacity");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(
        "vec-string-clone-capacity/default",
        &out,
        "allocation capacity is not tracked by the abstract string model",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "vec-string-clone-capacity/mir",
        &out,
        0,
        "elem len 1 cap 1\n\
         elem len 2 cap 2\n\
         elem len 3 cap 3\n\
         elem len 4 cap 4\n\
         raw0 len 1 cap 1\n\
         raw1 len 2 cap 2\n\
         raw2 len 3 cap 3\n\
         raw3 len 4 cap 4\n\
         slice0 len 1 cap 1\n\
         slice1 len 2 cap 2\n\
         slice2 len 3 cap 3\n\
         slice3 len 4 cap 4\n",
        "",
    );
}
