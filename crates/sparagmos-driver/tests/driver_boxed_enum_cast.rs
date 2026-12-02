//! Owned slice conversions over a slice cast from a
//! `#[repr(u8)]` enum array: `Box<[u8]>`, `Rc<[u8]>` and
//! `Arc<[u8]>` formed directly from such a slice (and from
//! a `Cow` borrowing it) must carry the elements'
//! discriminant bytes, the values the cast slice denotes
//! -- natively the cast is a reinterpretation, so the
//! converted sequences read `abcd`. Before the fix the
//! conversions completed but carried the elements in
//! their stored enum form into the new sequence, and the
//! first byte-denominated typed read of a converted
//! element stopped the run with `type mismatch in
//! assignment: expected Uint(U8), found ADT value` (in
//! the consumer, e.g. a summation loop over the box). The
//! conversions now convert at the copy, gated on the
//! copy's own byte element tag -- the judgement the
//! byte-denominated slice copies (`to_vec`,
//! `extend_from_slice`) already applied -- because past
//! the copy the storage positions the evidence lives in
//! are gone.
//!
//! The neighbouring routes appear as controls in the
//! same guests: the vector-mediated formation, a direct
//! `copy_nonoverlapping` with bare-local operands and
//! `Box<str>` (whose formation converts at its own
//! boundary) all read natively before and after.
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour
//! must stay the default one). The default-configuration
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
        "sparagmos-driver-boxed-enum-cast-{}-{tag}",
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

/// Run `src` in the default configuration and require
/// the exact exit code and stream contents.
fn assert_default_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(tag, &out, code, stdout, stderr);
}

/// Run `src` under the MIR sysroot and require the exact
/// exit code and stream contents. Skips (returns) when
/// the host has no MIR sysroot.
fn assert_mir_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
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
    assert_run(tag, &out, code, stdout, stderr);
}

/// The direct conversions over the cast slice (boxed,
/// counted, whole and windowed), against the plain-slice
/// control and the neighbouring routes that already read
/// natively.
const BOX_GUEST: &str = r#"#[repr(u8)]
#[derive(Clone, Copy)]
enum E {
    A = b'a',
    B = b'b',
    C = b'c',
    D = b'd',
}

fn byte_sum(b: &[u8]) -> u32 {
    let mut s = 0u32;
    for x in b {
        s += *x as u32;
    }
    s
}

fn main() {
    // Control: a plain byte slice boxes natively.
    let plain: &[u8] = b"abcd";
    let pb: Box<[u8]> = plain.into();
    println!("plain_box={}/{}", pb.len(), byte_sum(&pb));

    let arr = [E::A, E::B, E::C, E::D];
    let bytes: &[u8] = unsafe { &*(&arr[..] as *const [E] as *const [u8]) };
    println!("src={}/{}", bytes.len(), byte_sum(bytes));

    // The direct conversions over the cast slice.
    let bx: Box<[u8]> = bytes.into();
    println!("box={}/{}", bx.len(), byte_sum(&bx));
    let bx2: Box<[u8]> = Box::from(bytes);
    println!("box_from={}/{}", bx2.len(), byte_sum(&bx2));
    let sub: Box<[u8]> = bytes[1..3].into();
    println!("sub_box={}/{}", sub.len(), byte_sum(&sub));
    let rc: std::rc::Rc<[u8]> = bytes.into();
    println!("rc={}/{}", rc.len(), byte_sum(&rc));
    let arc: std::sync::Arc<[u8]> = bytes.into();
    println!("arc={}/{}", arc.len(), byte_sum(&arc));

    // The neighbouring routes the earlier lanes recorded
    // as working, as controls in the same run.
    let v: Vec<u8> = bytes.to_vec();
    let vb: Box<[u8]> = v.into_boxed_slice();
    println!("vec_box={}/{}", vb.len(), byte_sum(&vb));
    let mut buf = [0u8; 4];
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.as_mut_ptr(), 4);
    }
    println!("copy_no={}/{}", buf.len(), byte_sum(&buf));
    let s = unsafe { std::str::from_utf8_unchecked(bytes) };
    let bs: Box<str> = s.into();
    println!("box_str={}/{}", bs.len(), byte_sum(bs.as_bytes()));
}
"#;

const BOX_STDOUT: &str = "plain_box=4/394\nsrc=4/394\nbox=4/394\nbox_from=4/394\nsub_box=2/197\nrc=4/394\narc=4/394\nvec_box=4/394\ncopy_no=4/394\nbox_str=4/394\n";

/// The conversion shapes around the plain spelling: a
/// union-held source array, windows into the counted
/// conversions, a borrowed `Cow` into all three owned
/// forms, reads and a write through the formed box, the
/// snapshot semantics against a later source mutation,
/// and the empty slice.
const SHAPES_GUEST: &str = r#"#[repr(u8)]
#[derive(Clone, Copy)]
enum E {
    A = b'a',
    B = b'b',
    C = b'c',
    D = b'd',
    E = b'e',
    F = b'f',
}

fn byte_sum(b: &[u8]) -> u32 {
    let mut s = 0u32;
    for x in b {
        s += *x as u32;
    }
    s
}

fn main() {
    // union-held array
    union U {
        seq: [E; 4],
        lit: u32,
    }
    let u = U { seq: [E::A, E::B, E::C, E::D] };
    let ub: &[u8] = unsafe { &*(std::ptr::addr_of!(u.seq) as *const [E] as *const [u8]) };
    let ubox: Box<[u8]> = ub.into();
    println!("union_box={}/{}", ubox.len(), byte_sum(&ubox));
    let urc: std::rc::Rc<[u8]> = ub.into();
    println!("union_rc={}/{}", urc.len(), byte_sum(&urc));

    // subslice into Rc / Arc
    let arr = [E::A, E::B, E::C, E::D, E::E, E::F];
    let bytes: &[u8] = unsafe { &*(&arr[..] as *const [E] as *const [u8]) };
    let sub_rc: std::rc::Rc<[u8]> = bytes[2..5].into();
    println!("sub_rc={}/{}", sub_rc.len(), byte_sum(&sub_rc));
    let sub_arc: std::sync::Arc<[u8]> = bytes[1..4].into();
    println!("sub_arc={}/{}", sub_arc.len(), byte_sum(&sub_arc));

    // Cow spellings
    let cow: std::borrow::Cow<'_, [u8]> = std::borrow::Cow::Borrowed(bytes);
    let cow_box: Box<[u8]> = cow.clone().into();
    println!("cow_box={}/{}", cow_box.len(), byte_sum(&cow_box));
    let cow_rc: std::rc::Rc<[u8]> = cow.clone().into();
    println!("cow_rc={}/{}", cow_rc.len(), byte_sum(&cow_rc));
    let cow_arc: std::sync::Arc<[u8]> = cow.into();
    println!("cow_arc={}/{}", cow_arc.len(), byte_sum(&cow_arc));

    // indexing, equality, mutation of the box itself
    let mut bx: Box<[u8]> = bytes.into();
    println!("idx={}/{}/{}", bx[0], bx[3], bx[5]);
    println!("eq={}", bx[..] == [97u8, 98, 99, 100, 101, 102]);
    bx[0] = 122;
    println!("mut_box={}/{}", bx[0], byte_sum(&bx));

    // source mutation after boxing must not show through
    let mut arr2 = [E::A, E::B];
    let b2: &[u8] = unsafe { &*(&arr2[..] as *const [E] as *const [u8]) };
    let bx2: Box<[u8]> = b2.into();
    arr2[0] = E::F;
    println!("snapshot={}/{}", bx2.len(), byte_sum(&bx2));

    // empty cast slice
    let empty_arr: [E; 0] = [];
    let eb: &[u8] = unsafe { &*(&empty_arr[..] as *const [E] as *const [u8]) };
    let ebox: Box<[u8]> = eb.into();
    println!("empty_box={}/{}", ebox.len(), byte_sum(&ebox));
    let erc: std::rc::Rc<[u8]> = eb.into();
    println!("empty_rc={}/{}", erc.len(), byte_sum(&erc));
}
"#;

const SHAPES_STDOUT: &str = "union_box=4/394\nunion_rc=4/394\nsub_rc=3/300\nsub_arc=3/297\ncow_box=6/597\ncow_rc=6/597\ncow_arc=6/597\nidx=97/100/102\neq=true\nmut_box=122/622\nsnapshot=2/195\nempty_box=0/0\nempty_rc=0/0\n";

/// The signed byte denomination: a `#[repr(i8)]` enum
/// whose discriminants are negative as well as positive,
/// converted element by element so a coincidental sum
/// cannot mask a wrong byte.
const I8_GUEST: &str = r#"#[repr(i8)]
#[derive(Clone, Copy)]
enum S {
    N = -2,
    M = -1,
    Z = 0,
    P = 1,
    Q = 2,
}

fn show(tag: &str, b: &[i8]) {
    println!("{}={}/{}/{}/{}/{}", tag, b[0], b[1], b[2], b[3], b[4]);
}

fn main() {
    let arr = [S::N, S::M, S::Z, S::P, S::Q];
    let bytes: &[i8] = unsafe { &*(&arr[..] as *const [S] as *const [i8]) };
    show("src", bytes);
    let bx: Box<[i8]> = bytes.into();
    show("ibox", &bx);
    let rc: std::rc::Rc<[i8]> = bytes.into();
    show("irc", &rc);
    let arc: std::sync::Arc<[i8]> = bytes.into();
    show("iarc", &arc);
}
"#;

const I8_STDOUT: &str =
    "src=-2/-1/0/1/2\nibox=-2/-1/0/1/2\nirc=-2/-1/0/1/2\niarc=-2/-1/0/1/2\n";

/// The owned sources of the same conversions: a vector
/// (whose elements entered it through byte-denominated
/// copies already), an owned `Cow`, and a box formed over
/// the cast slice handed on to the counted conversions.
const OWNED_GUEST: &str = r#"#[repr(u8)]
#[derive(Clone, Copy)]
enum E {
    A = b'a',
    B = b'b',
    C = b'c',
    D = b'd',
}

fn byte_sum(b: &[u8]) -> u32 {
    let mut s = 0u32;
    for x in b {
        s += *x as u32;
    }
    s
}

fn main() {
    let arr = [E::A, E::B, E::C, E::D];
    let bytes: &[u8] = unsafe { &*(&arr[..] as *const [E] as *const [u8]) };

    let v: Vec<u8> = vec![97u8, 98, 99, 100];
    let vb: Box<[u8]> = v.into();
    println!("vec_from={}/{}", vb.len(), byte_sum(&vb));

    let cow: std::borrow::Cow<'_, [u8]> = std::borrow::Cow::Owned(vec![97u8, 98, 99, 100]);
    let cb: Box<[u8]> = cow.into();
    println!("cow_owned_box={}/{}", cb.len(), byte_sum(&cb));

    let bx: Box<[u8]> = bytes.into();
    let rc: std::rc::Rc<[u8]> = bx.into();
    println!("box_to_rc={}/{}", rc.len(), byte_sum(&rc));

    let bx2: Box<[u8]> = bytes.into();
    let arc: std::sync::Arc<[u8]> = bx2.into();
    println!("box_to_arc={}/{}", arc.len(), byte_sum(&arc));
}
"#;

const OWNED_STDOUT: &str =
    "vec_from=4/394\ncow_owned_box=4/394\nbox_to_rc=4/394\nbox_to_arc=4/394\n";

#[test]
fn boxed_enum_cast_slice_default_config() {
    assert_default_run("box-default", BOX_GUEST, 0, BOX_STDOUT, "");
}

#[test]
fn boxed_enum_cast_slice_mir_sysroot() {
    assert_mir_run("box-mir", BOX_GUEST, 0, BOX_STDOUT, "");
}

#[test]
fn boxed_enum_cast_shapes_default_config() {
    assert_default_run("shapes-default", SHAPES_GUEST, 0, SHAPES_STDOUT, "");
}

#[test]
fn boxed_enum_cast_shapes_mir_sysroot() {
    assert_mir_run("shapes-mir", SHAPES_GUEST, 0, SHAPES_STDOUT, "");
}

#[test]
fn boxed_enum_cast_i8_default_config() {
    assert_default_run("i8-default", I8_GUEST, 0, I8_STDOUT, "");
}

#[test]
fn boxed_enum_cast_i8_mir_sysroot() {
    assert_mir_run("i8-mir", I8_GUEST, 0, I8_STDOUT, "");
}

#[test]
fn boxed_enum_cast_owned_default_config() {
    assert_default_run("owned-default", OWNED_GUEST, 0, OWNED_STDOUT, "");
}

#[test]
fn boxed_enum_cast_owned_mir_sysroot() {
    assert_mir_run("owned-mir", OWNED_GUEST, 0, OWNED_STDOUT, "");
}
