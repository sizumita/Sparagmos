//! The libc filesystem leaves under a MIR sysroot,
//! end to end: with a MIR sysroot configured
//! (`--mir-sysroot`), the open, create and entry
//! metadata entries of the fs entry family are
//! retired (see `mir_std_fs_kind` in
//! `sparagmos-interp`): their bodies are converted
//! from the sysroot's MIR and executed by the
//! interpreter, and they bottom out in libc leaves no
//! body serves -- `open64`, `mkdir`, `dirfd`, the
//! stat leaves and the `statx` syscall -- which the
//! libc shim layer registers as host calls, inside
//! the shim boundary the migration keeps. The guests
//! below run the retired bodies and the modelled
//! entries side by side and assert they agree,
//! except at the one measured divergence the pins
//! record: the modelled `DirEntry::metadata` follows
//! symlinks where std's entry metadata is the
//! entry's `lstat`, so the symlink row of the
//! metadata guest is pinned per configuration.
//!
//! Error lines print the error's kind and raw OS
//! error rather than its Display text: kind and raw
//! code are the native facts in both configurations.
//!
//! The guests work on relative paths inside a fresh
//! temporary directory per test (see `temp_workdir`).

#![cfg(unix)]

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn driver_bin() -> PathBuf {
    if let Ok(path) = std::env::var("SPARAGMOS_DRIVER_BIN") {
        return PathBuf::from(path);
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target = std::env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("target"));
    let candidate = target.join("debug").join("sparagmos-driver");
    if candidate.exists() {
        return candidate;
    }
    target.join("release").join("sparagmos-driver")
}

/// The MIR sysroot for the host toolchain, if it has
/// been built (see the sysroot recipe in the
/// migration notes). Tests that need it skip when it
/// is absent, so a plain `cargo test` stays green on
/// machines without one.
fn mir_sysroot() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("SPARAGMOS_TEST_MIR_SYSROOT") {
        let path = PathBuf::from(path);
        if path.join("lib/rustlib").exists() {
            return Some(path);
        }
    }
    let home = PathBuf::from(std::env::var("HOME").ok()?);
    let release = home.join("sysroot-mir-1.100.0-rel");
    if release.join("lib/rustlib").exists() {
        return Some(release);
    }
    let debug = home.join("sysroot-mir-1.100.0");
    if debug.join("lib/rustlib").exists() {
        return Some(debug);
    }
    None
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_workdir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-libc-fs-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the test workdir");
    dir
}

fn guest_program(tag: &str, source: &str) -> PathBuf {
    let dir = temp_workdir(&format!("{tag}-src"));
    let path = dir.join("guest.rs");
    let mut file = fs::File::create(&path).expect("write the guest source");
    file.write_all(source.as_bytes())
        .expect("write the guest source");
    path
}

fn run_guest(tag: &str, source: &str, mir: bool) -> String {
    let workdir = temp_workdir(tag);
    let guest = guest_program(tag, source);
    let mut command = Command::new(driver_bin());
    command
        .arg("run")
        .arg(&guest)
        .current_dir(&workdir);
    if mir {
        let sysroot = mir_sysroot().expect("mir sysroot present");
        command.arg("--mir-sysroot").arg(sysroot);
    }
    let output = command.output().expect("run the driver");
    let _ = fs::remove_dir_all(&workdir);
    assert!(
        output.status.success(),
        "driver run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("guest stdout is utf-8")
}

fn assert_mir_output(tag: &str, source: &str, expected: &str) {
    if mir_sysroot().is_none() {
        eprintln!("skipping {tag}: no MIR sysroot on this host");
        return;
    }
    assert_eq!(run_guest(tag, source, true), expected);
}

fn assert_default_output(tag: &str, source: &str, expected: &str) {
    assert_eq!(run_guest(tag, source, false), expected);
}

fn assert_both(tag: &str, source: &str, expected: &str) {
    assert_default_output(&format!("{tag}-default"), source, expected);
    assert_mir_output(&format!("{tag}-mir"), source, expected);
}

const OPEN_GUEST: &str = r##"use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};

fn main() {
    std::fs::create_dir("somedir").unwrap();
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open("data.txt")
            .unwrap();
        f.write_all(b"hello-open-world").unwrap();
    }
    let mut f = File::open("data.txt").unwrap();
    let mut buf = [0u8; 5];
    f.read_exact(&mut buf).unwrap();
    println!("first5: {:?}", std::str::from_utf8(&buf).unwrap());
    let mut rest = Vec::new();
    let n = f.read_to_end(&mut rest).unwrap();
    println!("rest n={n}: {:?}", String::from_utf8_lossy(&rest));
    let pos = f.seek(SeekFrom::Start(6)).unwrap();
    let mut b2 = [0u8; 4];
    f.read_exact(&mut b2).unwrap();
    println!("seek {pos}: {:?}", std::str::from_utf8(&b2).unwrap());
    let md = f.metadata().unwrap();
    println!("meta len={} is_file={}", md.len(), md.is_file());
    match File::open("missing.txt") {
        Ok(_) => println!("missing ok"),
        Err(e) => println!(
            "missing err kind={:?} raw={:?}",
            e.kind(),
            e.raw_os_error()
        ),
    }
    match OpenOptions::new().write(true).create_new(true).open("data.txt") {
        Ok(_) => println!("create_new ok"),
        Err(e) => println!(
            "create_new err kind={:?} raw={:?}",
            e.kind(),
            e.raw_os_error()
        ),
    }
    match OpenOptions::new().read(true).open("somedir") {
        Ok(_) => println!("dir open ok"),
        Err(e) => println!(
            "dir open err kind={:?} raw={:?}",
            e.kind(),
            e.raw_os_error()
        ),
    }
}
"##;

const OPEN_EXPECTED: &str = r##"first5: "hello"
rest n=11: "-open-world"
seek 6: "open"
meta len=16 is_file=true
missing err kind=NotFound raw=Some(2)
create_new err kind=AlreadyExists raw=Some(17)
dir open ok
"##;

#[test]
fn open_options_and_file_bodies() {
    // The directory fixture the open guest reads.
    assert_both("open", OPEN_GUEST, OPEN_EXPECTED);
}

const CREATE_GUEST: &str = r##"use std::fs::{self, File, OpenOptions};
use std::io::Write;

fn main() {
    let mut f = File::create("made.txt").unwrap();
    f.write_all(b"abc").unwrap();
    drop(f);
    println!("created len={}", fs::metadata("made.txt").unwrap().len());
    let mut f = OpenOptions::new().append(true).open("made.txt").unwrap();
    f.write_all(b"def").unwrap();
    drop(f);
    println!("appended: {:?}", fs::read_to_string("made.txt").unwrap());
    let mut f = File::create("made.txt").unwrap();
    f.write_all(b"z").unwrap();
    drop(f);
    println!("truncated: {:?}", fs::read_to_string("made.txt").unwrap());
}
"##;

const CREATE_EXPECTED: &str = r##"created len=3
appended: "abcdef"
truncated: "z"
"##;

#[test]
fn file_create_append_truncate_bodies() {
    assert_both("create", CREATE_GUEST, CREATE_EXPECTED);
}

const MKDIR_GUEST: &str = r##"use std::fs;

fn main() {
    fs::create_dir("one").unwrap();
    println!("mkdir one ok");
    match fs::create_dir("one") {
        Ok(()) => println!("mkdir again ok"),
        Err(e) => println!(
            "mkdir again err kind={:?} raw={:?}",
            e.kind(),
            e.raw_os_error()
        ),
    }
    match fs::create_dir("no/parent") {
        Ok(()) => println!("mkdir orphan ok"),
        Err(e) => println!(
            "mkdir orphan err kind={:?} raw={:?}",
            e.kind(),
            e.raw_os_error()
        ),
    }
    fs::create_dir_all("a/b/c").unwrap();
    fs::create_dir_all("a/b/c").unwrap();
    println!("create_dir_all ok");
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    builder.create("p/q").unwrap();
    println!(
        "is_dir one={} abc={} pq={}",
        fs::metadata("one").unwrap().is_dir(),
        fs::metadata("a/b/c").unwrap().is_dir(),
        fs::metadata("p/q").unwrap().is_dir()
    );
}
"##;

const MKDIR_EXPECTED: &str = r##"mkdir one ok
mkdir again err kind=AlreadyExists raw=Some(17)
mkdir orphan err kind=NotFound raw=Some(2)
create_dir_all ok
is_dir one=true abc=true pq=true
"##;

#[test]
fn dir_create_bodies() {
    assert_both("mkdir", MKDIR_GUEST, MKDIR_EXPECTED);
}

const ENTRY_METADATA_GUEST: &str = r##"use std::fs;

fn main() {
    fs::create_dir("listing").unwrap();
    fs::write("listing/alpha.txt", "alpha").unwrap();
    fs::write("listing/beta.rs", "").unwrap();
    fs::create_dir("listing/sub").unwrap();
    std::os::unix::fs::symlink("alpha.txt", "listing/link.txt").unwrap();
    let mut rows = Vec::new();
    for entry in fs::read_dir("listing").unwrap() {
        let entry = entry.unwrap();
        let md = entry.metadata().unwrap();
        let len = if md.is_dir() {
            "dir".to_string()
        } else {
            md.len().to_string()
        };
        rows.push(format!(
            "name={:?} len={} file={} dir={} sym={}",
            entry.file_name(),
            len,
            md.is_file(),
            md.is_dir(),
            md.is_symlink()
        ));
    }
    rows.sort();
    for row in rows {
        println!("{row}");
    }
}
"##;

const ENTRY_METADATA_EXPECTED_DEFAULT: &str = r##"name="alpha.txt" len=5 file=true dir=false sym=false
name="beta.rs" len=0 file=true dir=false sym=false
name="link.txt" len=5 file=true dir=false sym=false
name="sub" len=dir file=false dir=true sym=false
"##;

const ENTRY_METADATA_EXPECTED_MIR: &str = r##"name="alpha.txt" len=5 file=true dir=false sym=false
name="beta.rs" len=0 file=true dir=false sym=false
name="link.txt" len=9 file=false dir=false sym=true
name="sub" len=dir file=false dir=true sym=false
"##;

#[test]
fn dir_entry_metadata_default_config() {
    assert_default_output(
        "entry-metadata-default",
        ENTRY_METADATA_GUEST,
        ENTRY_METADATA_EXPECTED_DEFAULT,
    );
}

#[test]
fn dir_entry_metadata_std_mir() {
    assert_mir_output(
        "entry-metadata-mir",
        ENTRY_METADATA_GUEST,
        ENTRY_METADATA_EXPECTED_MIR,
    );
}
