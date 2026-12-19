//! The fs entry surface under a MIR sysroot, end to
//! end: with a MIR sysroot configured (`--mir-sysroot`),
//! the fs entry claims are retired -- the whole-file
//! `std::fs::read` / `read_to_string` / `write`
//! inners, the `OpenOptions` open entry, the
//! `DirBuilder` create entry and the `DirEntry`
//! file-name and metadata accessors (see
//! `mir_std_fs_kind`). The bodies are converted from
//! the sysroot's MIR and executed by the interpreter,
//! composing the `File` surface and bottoming out in
//! the libc leaves the shim layer serves as host
//! calls: `open64`, `mkdir`, `dirfd`, the stat leaves
//! and the `statx` syscall. Of the `DirEntry`
//! accessors only the path entry stays claimed (its
//! body stops copying the entry's `Arc` field out of
//! the aggregate the modelled `ReadDir` snapshot
//! builds; see `driver_dir_entry`). The guests below
//! exercise the two arrangements side by side and
//! assert they agree, except at the two measured
//! divergences the pins below record:
//!
//! - in the default configuration the modelled
//!   `read_to_string` failure message is the model's
//!   generic `invalid data`; the retired body builds
//!   std's own error, so under the sysroot the message
//!   is the native `stream did not contain valid
//!   UTF-8` (pinned per configuration);
//! - the modelled `DirEntry::metadata` follows
//!   symlinks (it answers with the host metadata of
//!   the entry's path) where std's entry metadata is
//!   the path's `lstat`: the `link.txt` row is pinned
//!   per configuration -- the model's followed answer
//!   in the default configuration, the native `lstat`
//!   answer under the sysroot.
//!
//! Error lines print the error's kind and raw OS
//! error rather than its Display text: kind and raw
//! code are the native facts in both configurations,
//! and the one Display line kept -- `read_to_string`'s
//! UTF-8 failure -- is a custom error whose Display
//! runs in both.
//!
//! The guests work on relative paths inside a fresh
//! scratch directory per run (the driver runs with
//! that directory as its working directory); the
//! harness removes the directories when the test
//! process exits. The MIR sysroot is a host artifact,
//! not a repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration tests
//! need no sysroot and always run.
//!
//! The large-buffer guests at the end pin the host
//! byte-ingress forms: a file read past the aggregate
//! limit (4096 bytes) takes the vector's real aggregate
//! form (one byte block in an allocation) rather than
//! the per-byte element list, and `read_to_end` /
//! `Write for Vec<u8>` appends cross the same limit
//! without building an element list either -- onto a
//! modelled destination by converting it whole, onto an
//! aggregate destination by extending its block. The
//! guests assert the bytes agree across the forms:
//! indexing, slicing, iteration, equality against a
//! guest-built vector of the same bytes, and hashing.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
        "sparagmos-driver-fs-retire-{}-{tag}",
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

fn run_driver(cwd: &Path, src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Run `src` under the MIR sysroot with `setup` having
/// prepared the working directory, and require success
/// with exactly `expected` on stdout. Skips (returns)
/// when the host has no MIR sysroot.
fn assert_mir_output(
    tag: &str,
    setup: fn(&Path),
    src: &str,
    expected: &str,
) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    setup(&dir);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &dir,
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong text"
    );
}

/// Run `src` with no MIR sysroot, `setup` having
/// prepared the working directory, and require success
/// with exactly `expected` on stdout.
fn assert_default_output(
    tag: &str,
    setup: fn(&Path),
    src: &str,
    expected: &str,
) {
    let dir = temp_dir(tag);
    setup(&dir);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&dir, &guest, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong text"
    );
}

fn setup_none(_dir: &Path) {}

fn setup_write_read(dir: &Path) {
    std::fs::create_dir(dir.join("sub")).unwrap();
}

fn setup_read_to_string(dir: &Path) {
    std::fs::write(
        dir.join("note.txt"),
        "héllo wörld\nsecond line\n",
    )
    .unwrap();
    std::fs::write(dir.join("bad.bin"), [0xff, 0xfe, 0x61]).unwrap();
    std::fs::write(dir.join("empty.txt"), "").unwrap();
}

fn setup_open_options(dir: &Path) {
    std::fs::create_dir(dir.join("adir")).unwrap();
}

#[cfg(unix)]
fn setup_dir_entry(dir: &Path) {
    let listing = dir.join("listing");
    std::fs::create_dir(&listing).unwrap();
    std::fs::write(listing.join("alpha.txt"), "alpha").unwrap();
    std::fs::write(listing.join("beta.rs"), "").unwrap();
    std::fs::create_dir(listing.join("sub")).unwrap();
    std::os::unix::fs::symlink("alpha.txt", listing.join("link.txt"))
        .unwrap();
}
const WRITE_READ_GUEST: &str = r##"use std::fs;
use std::io;

fn show(label: &str, r: io::Result<Vec<u8>>) {
    match r {
        Ok(bytes) => println!(
            "{label} ok len={} sum={}",
            bytes.len(),
            bytes.iter().map(|b| *b as u64).sum::<u64>()
        ),
        Err(e) => println!("{label} err kind={:?} raw={:?}", e.kind(), e.raw_os_error()),
    }
}

fn main() {
    fs::write("a.bin", b"hello\0bytes\xff").unwrap();
    show("read-a", fs::read("a.bin"));
    match fs::read("a.bin") {
        Ok(bytes) => println!("read-a bytes={bytes:?}"),
        Err(e) => println!("read-a err kind={:?}", e.kind()),
    }
    fs::write("a.bin", b"hi").unwrap();
    show("read-a2", fs::read("a.bin"));
    fs::write("b.txt", "text content").unwrap();
    show("read-b", fs::read("b.txt"));
    let v = vec![7u8; 1000];
    fs::write("c.bin", &v).unwrap();
    show("read-c", fs::read("c.bin"));
    show("read-missing", fs::read("missing.bin"));
    show("read-dir", fs::read("sub"));
    match fs::write("no/such/dir/f.bin", b"x") {
        Ok(()) => println!("write-nested ok"),
        Err(e) => println!(
            "write-nested err kind={:?} raw={:?}",
            e.kind(),
            e.raw_os_error()
        ),
    }
    let p = std::path::PathBuf::from("sub").join("inner.txt");
    fs::write(&p, b"inner").unwrap();
    show("read-inner", fs::read(&p));
}"##;
const WRITE_READ_EXPECTED: &str = r##"read-a ok len=12 sum=1338
read-a bytes=[104, 101, 108, 108, 111, 0, 98, 121, 116, 101, 115, 255]
read-a2 ok len=2 sum=209
read-b ok len=12 sum=1248
read-c ok len=1000 sum=7000
read-missing err kind=NotFound raw=Some(2)
read-dir err kind=IsADirectory raw=Some(21)
write-nested err kind=NotFound raw=Some(2)
read-inner ok len=5 sum=540
"##;

#[test]
fn write_read_roundtrip_std_mir() {
    assert_mir_output(
        "write-read-mir",
        setup_write_read,
        WRITE_READ_GUEST,
        WRITE_READ_EXPECTED,
    );
}

#[test]
fn write_read_roundtrip_default_config() {
    assert_default_output(
        "write-read-default",
        setup_write_read,
        WRITE_READ_GUEST,
        WRITE_READ_EXPECTED,
    );
}
const READ_TO_STRING_GUEST: &str = r##"use std::fs;
use std::io;

fn show(label: &str, r: io::Result<String>) {
    match r {
        Ok(s) => println!("{label} ok {s:?}"),
        Err(e) => println!("{label} err kind={:?} raw={:?}", e.kind(), e.raw_os_error()),
    }
}

fn main() {
    show("note", fs::read_to_string("note.txt"));
    match fs::read_to_string("bad.bin") {
        Ok(s) => println!("bad ok {s:?}"),
        Err(e) => println!("bad err kind={:?} msg={e}", e.kind()),
    }
    show("missing", fs::read_to_string("missing.txt"));
    show("empty", fs::read_to_string("empty.txt"));
}"##;
const READ_TO_STRING_MIR_EXPECTED: &str = r##"note ok "héllo wörld\nsecond line\n"
bad err kind=InvalidData msg=stream did not contain valid UTF-8
missing err kind=NotFound raw=Some(2)
empty ok ""
"##;
const READ_TO_STRING_DEFAULT_EXPECTED: &str = r##"note ok "héllo wörld\nsecond line\n"
bad err kind=InvalidData msg=invalid data
missing err kind=NotFound raw=Some(2)
empty ok ""
"##;

#[test]
fn read_to_string_entries_std_mir() {
    assert_mir_output(
        "read-to-string-mir",
        setup_read_to_string,
        READ_TO_STRING_GUEST,
        READ_TO_STRING_MIR_EXPECTED,
    );
}

#[test]
fn read_to_string_entries_default_config() {
    assert_default_output(
        "read-to-string-default",
        setup_read_to_string,
        READ_TO_STRING_GUEST,
        READ_TO_STRING_DEFAULT_EXPECTED,
    );
}
const OPEN_OPTIONS_GUEST: &str = r##"use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};

fn main() {
    match File::open("missing.txt") {
        Err(e) => println!("open-missing kind={:?} raw={:?}", e.kind(), e.raw_os_error()),
        Ok(_) => println!("open-missing ok"),
    }
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open("made.txt")
            .unwrap();
        f.write_all(b"made-content").unwrap();
    }
    println!("made={:?}", fs::read_to_string("made.txt").unwrap());
    match OpenOptions::new().write(true).create_new(true).open("made.txt") {
        Err(e) => println!("create-new kind={:?} raw={:?}", e.kind(), e.raw_os_error()),
        Ok(_) => println!("create-new ok"),
    }
    match OpenOptions::new().write(true).create_new(true).open("fresh.txt") {
        Err(e) => println!(
            "create-new-fresh kind={:?} raw={:?}",
            e.kind(),
            e.raw_os_error()
        ),
        Ok(_) => println!("create-new-fresh ok"),
    }
    fs::write("trunc.txt", b"long-long-long").unwrap();
    {
        let mut f = File::create("trunc.txt").unwrap();
        f.write_all(b"ab").unwrap();
    }
    println!("trunc={:?}", fs::read_to_string("trunc.txt").unwrap());
    {
        let mut f = OpenOptions::new().append(true).open("trunc.txt").unwrap();
        f.write_all(b"cd").unwrap();
    }
    println!("appended={:?}", fs::read_to_string("trunc.txt").unwrap());
    {
        let mut f = File::options().read(true).open("made.txt").unwrap();
        let mut bytes = Vec::new();
        let n = f.read_to_end(&mut bytes).unwrap();
        println!("via-options n={n} bytes={bytes:?}");
    }
    {
        let mut f = File::open("made.txt").unwrap();
        let mut bytes = Vec::new();
        let n = f.read_to_end(&mut bytes).unwrap();
        println!("read-to-end n={n} bytes={bytes:?}");
    }
    match OpenOptions::new().read(true).open("adir") {
        Err(e) => println!("open-dir kind={:?} raw={:?}", e.kind(), e.raw_os_error()),
        Ok(_) => println!("open-dir ok"),
    }
}"##;
const OPEN_OPTIONS_EXPECTED: &str = r##"open-missing kind=NotFound raw=Some(2)
made="made-content"
create-new kind=AlreadyExists raw=Some(17)
create-new-fresh ok
trunc="ab"
appended="abcd"
via-options n=12 bytes=[109, 97, 100, 101, 45, 99, 111, 110, 116, 101, 110, 116]
read-to-end n=12 bytes=[109, 97, 100, 101, 45, 99, 111, 110, 116, 101, 110, 116]
open-dir ok
"##;

#[test]
fn open_options_entries_std_mir() {
    assert_mir_output(
        "open-options-mir",
        setup_open_options,
        OPEN_OPTIONS_GUEST,
        OPEN_OPTIONS_EXPECTED,
    );
}

#[test]
fn open_options_entries_default_config() {
    assert_default_output(
        "open-options-default",
        setup_open_options,
        OPEN_OPTIONS_GUEST,
        OPEN_OPTIONS_EXPECTED,
    );
}
const DIR_CREATE_GUEST: &str = r##"use std::fs::{self, DirBuilder};
use std::io;

fn res(label: &str, r: io::Result<()>) {
    match r {
        Ok(()) => println!("{label} ok"),
        Err(e) => println!("{label} err kind={:?} raw={:?}", e.kind(), e.raw_os_error()),
    }
}

fn main() {
    res("create sub", fs::create_dir("sub"));
    res("create sub again", fs::create_dir("sub"));
    res("create x/y missing parent", fs::create_dir("x/y"));
    res("create_dir_all a/b/c", fs::create_dir_all("a/b/c"));
    res("create_dir_all a/b/c again", fs::create_dir_all("a/b/c"));
    res("create_dir_all empty", fs::create_dir_all(""));
    res("builder recursive p/q", DirBuilder::new().recursive(true).create("p/q"));
    res("builder recursive p/q again", DirBuilder::new().recursive(true).create("p/q"));
    res("builder plain r", DirBuilder::new().create("r"));
    res("builder plain s/t", DirBuilder::new().create("s/t"));
    println!(
        "sub={} abc={} pq={} r={}",
        fs::metadata("sub").unwrap().is_dir(),
        fs::metadata("a/b/c").unwrap().is_dir(),
        fs::metadata("p/q").unwrap().is_dir(),
        fs::metadata("r").unwrap().is_dir()
    );
    let mut names: Vec<String> = fs::read_dir("a/b")
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    println!("a/b entries={names:?}");
}"##;
const DIR_CREATE_EXPECTED: &str = r##"create sub ok
create sub again err kind=AlreadyExists raw=Some(17)
create x/y missing parent err kind=NotFound raw=Some(2)
create_dir_all a/b/c ok
create_dir_all a/b/c again ok
create_dir_all empty ok
builder recursive p/q ok
builder recursive p/q again ok
builder plain r ok
builder plain s/t err kind=NotFound raw=Some(2)
sub=true abc=true pq=true r=true
a/b entries=["c"]
"##;

#[test]
fn dir_builder_entries_std_mir() {
    assert_mir_output(
        "dir-create-mir",
        setup_none,
        DIR_CREATE_GUEST,
        DIR_CREATE_EXPECTED,
    );
}

#[test]
fn dir_builder_entries_default_config() {
    assert_default_output(
        "dir-create-default",
        setup_none,
        DIR_CREATE_GUEST,
        DIR_CREATE_EXPECTED,
    );
}
const DIR_ENTRY_GUEST: &str = r##"use std::fs;

fn main() {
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
            "name={:?} path={:?} len={} file={} dir={} sym={}",
            entry.file_name(),
            entry.path(),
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
    for entry in fs::read_dir("listing").unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "alpha.txt" {
            let bytes = fs::read(entry.path()).unwrap();
            println!("alpha via entry path: {bytes:?}");
            println!("alpha name again: {:?}", entry.file_name());
        }
    }
    match fs::read_dir("missing-dir") {
        Ok(_) => println!("read_dir missing ok"),
        Err(e) => println!(
            "read_dir missing kind={:?} raw={:?}",
            e.kind(),
            e.raw_os_error()
        ),
    }
}"##;
const DIR_ENTRY_EXPECTED: &str = r##"name="alpha.txt" path="listing/alpha.txt" len=5 file=true dir=false sym=false
name="beta.rs" path="listing/beta.rs" len=0 file=true dir=false sym=false
name="link.txt" path="listing/link.txt" len=5 file=true dir=false sym=false
name="sub" path="listing/sub" len=dir file=false dir=true sym=false
alpha via entry path: [97, 108, 112, 104, 97]
alpha name again: "alpha.txt"
read_dir missing kind=NotFound raw=Some(2)
"##;

const DIR_ENTRY_EXPECTED_MIR: &str = r##"name="alpha.txt" path="listing/alpha.txt" len=5 file=true dir=false sym=false
name="beta.rs" path="listing/beta.rs" len=0 file=true dir=false sym=false
name="link.txt" path="listing/link.txt" len=9 file=false dir=false sym=true
name="sub" path="listing/sub" len=dir file=false dir=true sym=false
alpha via entry path: [97, 108, 112, 104, 97]
alpha name again: "alpha.txt"
read_dir missing kind=NotFound raw=Some(2)
"##;

#[cfg(unix)]
#[test]
fn dir_entry_accessors_std_mir() {
    assert_mir_output(
        "dir-entry-mir",
        setup_dir_entry,
        DIR_ENTRY_GUEST,
        DIR_ENTRY_EXPECTED_MIR,
    );
}

#[cfg(unix)]
#[test]
fn dir_entry_accessors_default_config() {
    assert_default_output(
        "dir-entry-default",
        setup_dir_entry,
        DIR_ENTRY_GUEST,
        DIR_ENTRY_EXPECTED,
    );
}

fn setup_large_read(dir: &Path) {
    let big: Vec<u8> = (0..8_001usize)
        .map(|i| ((i * 31 + 7) % 251) as u8)
        .collect();
    std::fs::write(dir.join("big.bin"), &big).unwrap();
}

fn setup_large_append(dir: &Path) {
    setup_large_read(dir);
    let small: Vec<u8> = (0..5_000usize)
        .map(|i| ((i * 17 + 3) % 241) as u8)
        .collect();
    std::fs::write(dir.join("small.bin"), &small).unwrap();
}

const LARGE_READ_GUEST: &str = r##"use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};

fn pat(i: usize) -> u8 {
    ((i * 31 + 7) % 251) as u8
}

fn digest(v: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn main() {
    let a = fs::read("big.bin").unwrap();
    let b = fs::read("big.bin").unwrap();
    assert_eq!(a.len(), 8_001);
    assert_eq!(a, b);
    for i in [0usize, 1, 4095, 4096, 4097, 8_000] {
        assert_eq!(a[i], pat(i), "index {i}");
    }
    assert_eq!(&a[100..200], &b[100..200]);
    assert_eq!(&a[4090..4100], &b[4090..4100]);
    let window: u64 = a[5000..6000].iter().map(|x| *x as u64).sum();
    let expect_window: u64 = (5000..6000).map(|i| pat(i) as u64).sum();
    assert_eq!(window, expect_window);
    let total: u64 = a.iter().map(|x| *x as u64).sum();
    let expect_total: u64 = (0..8_001).map(|i| pat(i) as u64).sum();
    assert_eq!(total, expect_total);
    // A guest-built vector of the same bytes, in the
    // guest's own form: the two forms must compare and
    // hash as one.
    let mut v: Vec<u8> = Vec::new();
    v.extend((0..8_001).map(|i| pat(i)));
    assert_eq!(v, a);
    assert_eq!(digest(&v), digest(&a));
    // A clone is a second handle on the same bytes.
    let c = a.clone();
    assert_eq!(c, a);
    println!("large-read ok total={total}");
}
"##;


// The MIR-sysroot variant of the large-read guest: the
// same reads and byte assertions, without the
// guest-built twin. Building 8,001 elements through
// std's own MIR bodies (the `extend` in the default
// guest) costs minutes under the interpreter --
// measured past a 120-second timeout, where the reads
// and comparisons below take ~30 seconds -- and the
// twin's form is the default configuration's subject,
// not this one's: under the sysroot both vectors are
// std-body products, and what this variant pins is
// that the retired fs bodies deliver the same bytes.
const LARGE_READ_MIR_GUEST: &str = r##"use std::fs;

fn pat(i: usize) -> u8 {
    ((i * 31 + 7) % 251) as u8
}

fn main() {
    let a = fs::read("big.bin").unwrap();
    let b = fs::read("big.bin").unwrap();
    assert_eq!(a.len(), 8_001);
    assert_eq!(a, b);
    for i in [0usize, 1, 4095, 4096, 4097, 8_000] {
        assert_eq!(a[i], pat(i), "index {i}");
    }
    assert_eq!(&a[100..200], &b[100..200]);
    assert_eq!(&a[4090..4100], &b[4090..4100]);
    let window: u64 = a[5000..6000].iter().map(|x| *x as u64).sum();
    let expect_window: u64 = (5000..6000).map(|i| pat(i) as u64).sum();
    assert_eq!(window, expect_window);
    let total: u64 = a.iter().map(|x| *x as u64).sum();
    let expect_total: u64 = (0..8_001).map(|i| pat(i) as u64).sum();
    assert_eq!(total, expect_total);
    println!("large-read ok total={total}");
}
"##;

const LARGE_APPEND_GUEST: &str = r##"use std::fs::File;
use std::io::{Read, Write};

fn pat(i: usize) -> u8 {
    ((i * 31 + 7) % 251) as u8
}

fn pat2(i: usize) -> u8 {
    ((i * 17 + 3) % 241) as u8
}

fn main() {
    // read_to_end onto a small modelled destination: the
    // combined length crosses the aggregate limit, so the
    // destination converts whole; its prefix survives.
    let mut f = File::open("big.bin").unwrap();
    let mut buf = vec![1u8, 2, 3];
    let n = f.read_to_end(&mut buf).unwrap();
    assert_eq!(n, 8_001);
    assert_eq!(buf.len(), 8_004);
    assert_eq!(buf[0], 1);
    assert_eq!(buf[1], 2);
    assert_eq!(buf[2], 3);
    for i in [0usize, 4093, 4096, 8_000] {
        assert_eq!(buf[3 + i], pat(i), "rte index {i}");
    }
    // read_to_end onto an aggregate-form destination
    // (the fs::read result): the bytes land in its block
    // and the head is unchanged.
    let mut g = File::open("small.bin").unwrap();
    let mut buf2 = std::fs::read("big.bin").unwrap();
    let n2 = g.read_to_end(&mut buf2).unwrap();
    assert_eq!(n2, 5_000);
    assert_eq!(buf2.len(), 13_001);
    assert_eq!(buf2[0], pat(0));
    assert_eq!(buf2[8_000], pat(8_000));
    for i in [0usize, 1, 4_999] {
        assert_eq!(buf2[8_001 + i], pat2(i), "rte2 index {i}");
    }
    // Write::write_all onto a Vec<u8> across the limit.
    let mut v: Vec<u8> = Vec::new();
    let chunk: Vec<u8> = (0..5_000).map(|i| pat2(i)).collect();
    v.write_all(&chunk).unwrap();
    v.write_all(&chunk).unwrap();
    assert_eq!(v.len(), 10_000);
    assert_eq!(v[4_999], pat2(4_999));
    assert_eq!(v[5_000], pat2(0));
    assert_eq!(v[9_999], pat2(4_999));
    let total: u64 = buf.iter().map(|x| *x as u64).sum();
    println!("large-append ok total={total}");
}
"##;

fn large_read_expected() -> String {
    let total: u64 = (0..8_001usize)
        .map(|i| ((i * 31 + 7) % 251) as u64)
        .sum();
    format!("large-read ok total={total}\n")
}

fn large_append_expected() -> String {
    let total: u64 = 1 + 2 + 3
        + (0..8_001usize)
            .map(|i| ((i * 31 + 7) % 251) as u64)
            .sum::<u64>();
    format!("large-append ok total={total}\n")
}

#[test]
fn large_read_roundtrip_default_config() {
    assert_default_output(
        "large-read-default",
        setup_large_read,
        LARGE_READ_GUEST,
        &large_read_expected(),
    );
}

#[test]
fn large_read_roundtrip_std_mir() {
    assert_mir_output(
        "large-read-mir",
        setup_large_read,
        LARGE_READ_MIR_GUEST,
        &large_read_expected(),
    );
}

#[test]
fn large_append_roundtrip_default_config() {
    assert_default_output(
        "large-append-default",
        setup_large_append,
        LARGE_APPEND_GUEST,
        &large_append_expected(),
    );
}

#[test]
fn large_append_roundtrip_std_mir() {
    assert_mir_output(
        "large-append-mir",
        setup_large_append,
        LARGE_APPEND_GUEST,
        &large_append_expected(),
    );
}
