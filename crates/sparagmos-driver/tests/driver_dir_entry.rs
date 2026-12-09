//! The `DirEntry` surface under a MIR sysroot, end to
//! end: the modelled `ReadDir` snapshot now builds each
//! entry in std's real layout -- the public one-field
//! wrapper around the sys entry, whose fields are the
//! shared `Arc<InnerReadDir>` handle (the directory
//! stream word and the root path), the minimal dirent
//! (inode and type byte) and the owned `CString` name
//! (see `dir_entry_value`) -- so the entry bodies read
//! the values they were compiled against.
//!
//! Over that layout two of the three census accessors
//! retire (see `mir_std_fs_kind`):
//!
//! - `DirEntry::file_name`'s body copies the name's
//!   bytes out of the entry's `CString`; it runs under
//!   the sysroot and agrees with the native run byte
//!   for byte, including names that are not valid
//!   UTF-8.
//! - `DirEntry::metadata`'s body reads the layout and
//!   stats the name through the libc leaves the shim
//!   layer serves as host calls (`dirfd`, the statx
//!   syscall and its `fstatat` fallback); it runs
//!   under the sysroot with std's own `lstat`
//!   semantics.
//!
//! The third stays claimed, stopped past the layout
//! read (measured against this layout, in both
//! directions):
//!
//! - `DirEntry::path`'s body copies the entry's `Arc`
//!   field out of the aggregate as its first step, and
//!   that copy reads back as the bare address word
//!   instead of the handle aggregate (`type mismatch
//!   in assignment: expected Adt("std::ptr::NonNull"),
//!   found unsigned integer`). The handle allocation
//!   is nested in a shim-built aggregate; an `Arc`
//!   field a guest body builds itself copies fine.
//!
//! The path accessor stays served by its model in
//! every configuration, so the guests below assert
//! the two driver configurations agree everywhere,
//! with the one measured divergence pinned per
//! configuration: the modelled `DirEntry::metadata`
//! follows symlinks (it answers with the host
//! metadata of the entry's path) where std's entry
//! metadata is the path's `lstat`; the `link.txt`
//! row is the model's followed answer in the default
//! configuration and the native `lstat` answer under
//! the sysroot.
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
        "sparagmos-driver-dir-entry-{}-{tag}",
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

#[cfg(unix)]
fn setup_listing(dir: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let listing = dir.join("listing");
    std::fs::create_dir(&listing).unwrap();
    std::fs::write(listing.join("alpha.txt"), "alpha").unwrap();
    std::fs::write(listing.join("beta.rs"), "").unwrap();
    std::fs::create_dir(listing.join("sub")).unwrap();
    std::os::unix::fs::symlink("alpha.txt", listing.join("link.txt"))
        .unwrap();
    let raw_name =
        std::ffi::OsStr::from_bytes(b"bad-\xff\xfe-name");
    std::fs::write(listing.join(raw_name), "x").unwrap();
    std::fs::write(listing.join("with space.txt"), "y").unwrap();
    let long_name = format!("{}.txt", "a".repeat(100));
    std::fs::write(listing.join(long_name), "z").unwrap();
}

const FILE_NAME_GUEST: &str = r##"use std::fs;

fn main() {
    let mut rows = Vec::new();
    for entry in fs::read_dir("listing").unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        rows.push(format!(
            "name={name:?} len={} text={}",
            name.len(),
            name.to_str().map(|s| s.to_string()).unwrap_or_else(|| "non-utf8".to_string())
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
}"##;

#[cfg(unix)]
const FILE_NAME_EXPECTED: &str = concat!(
    "name=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.txt\" len=104 text=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.txt\n",
    "name=\"alpha.txt\" len=9 text=alpha.txt\n",
    "name=\"bad-\\xFF\\xFE-name\" len=11 text=non-utf8\n",
    "name=\"beta.rs\" len=7 text=beta.rs\n",
    "name=\"link.txt\" len=8 text=link.txt\n",
    "name=\"sub\" len=3 text=sub\n",
    "name=\"with space.txt\" len=14 text=with space.txt\n",
    "alpha via entry path: [97, 108, 112, 104, 97]\n",
    "alpha name again: \"alpha.txt\"\n",
);

#[cfg(unix)]
#[test]
fn dir_entry_file_name_std_mir() {
    assert_mir_output(
        "file-name-mir",
        setup_listing,
        FILE_NAME_GUEST,
        FILE_NAME_EXPECTED,
    );
}

#[cfg(unix)]
#[test]
fn dir_entry_file_name_default_config() {
    assert_default_output(
        "file-name-default",
        setup_listing,
        FILE_NAME_GUEST,
        FILE_NAME_EXPECTED,
    );
}

const ACCESSORS_GUEST: &str = r##"use std::fs;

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
    match fs::read_dir("missing-dir") {
        Ok(_) => println!("read_dir missing ok"),
        Err(e) => println!(
            "read_dir missing kind={:?} raw={:?}",
            e.kind(),
            e.raw_os_error()
        ),
    }
}"##;

// The `link.txt` row is the modelled metadata's
// symlink-following answer (the target's facts), not
// the native `lstat` row: pinned for the default
// configuration, as in `driver_fs_retire`. Under the
// sysroot the retired body answers with the native
// `lstat` row (see `ACCESSORS_EXPECTED_MIR`).
#[cfg(unix)]
const ACCESSORS_EXPECTED: &str = concat!(
    "name=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.txt\" path=\"listing/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.txt\" len=1 file=true dir=false sym=false\n",
    "name=\"alpha.txt\" path=\"listing/alpha.txt\" len=5 file=true dir=false sym=false\n",
    "name=\"bad-\\xFF\\xFE-name\" path=\"listing/bad-\\xFF\\xFE-name\" len=1 file=true dir=false sym=false\n",
    "name=\"beta.rs\" path=\"listing/beta.rs\" len=0 file=true dir=false sym=false\n",
    "name=\"link.txt\" path=\"listing/link.txt\" len=5 file=true dir=false sym=false\n",
    "name=\"sub\" path=\"listing/sub\" len=dir file=false dir=true sym=false\n",
    "name=\"with space.txt\" path=\"listing/with space.txt\" len=1 file=true dir=false sym=false\n",
    "read_dir missing kind=NotFound raw=Some(2)\n",
);

#[cfg(unix)]
const ACCESSORS_EXPECTED_MIR: &str = concat!(
    "name=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.txt\" path=\"listing/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.txt\" len=1 file=true dir=false sym=false\n",
    "name=\"alpha.txt\" path=\"listing/alpha.txt\" len=5 file=true dir=false sym=false\n",
    "name=\"bad-\\xFF\\xFE-name\" path=\"listing/bad-\\xFF\\xFE-name\" len=1 file=true dir=false sym=false\n",
    "name=\"beta.rs\" path=\"listing/beta.rs\" len=0 file=true dir=false sym=false\n",
    "name=\"link.txt\" path=\"listing/link.txt\" len=9 file=false dir=false sym=true\n",
    "name=\"sub\" path=\"listing/sub\" len=dir file=false dir=true sym=false\n",
    "name=\"with space.txt\" path=\"listing/with space.txt\" len=1 file=true dir=false sym=false\n",
    "read_dir missing kind=NotFound raw=Some(2)\n",
);

#[cfg(unix)]
#[test]
fn dir_entry_accessors_std_mir() {
    assert_mir_output(
        "accessors-mir",
        setup_listing,
        ACCESSORS_GUEST,
        ACCESSORS_EXPECTED_MIR,
    );
}

#[cfg(unix)]
#[test]
fn dir_entry_accessors_default_config() {
    assert_default_output(
        "accessors-default",
        setup_listing,
        ACCESSORS_GUEST,
        ACCESSORS_EXPECTED,
    );
}
