//! The handle-in-aggregate family under the MIR
//! sysroot (phase 2, Issue #1163): values that hold a
//! reference-counted handle or a pointer wrapper
//! inside an aggregate -- the `Arc` inside std's real
//! `DirEntry` layout, the `NonNull` field of a
//! body-built `Rc` -- and the judgements that price
//! their production and consumption.
//!
//! `DirEntryPath` retires on this family's work (see
//! `mir_std_fs_kind` in `sparagmos-interp`). Two
//! measured defects stood between the snapshot
//! producer and the entry's own `path` body:
//!
//! - The root path the producer stored inside the
//!   entry's shared handle was the element-list
//!   fiction (`pathbuf_value`): a `Vec` whose fields
//!   are the bytes themselves. The body's field walk
//!   prices the first byte as the buffer pointer word
//!   and assigns it into a `NonNull` place (`expected
//!   Adt("std::ptr::NonNull"), found unsigned
//!   integer`, the first byte of the root: "listing"
//!   failed with 108 = 'l'). The producer now builds
//!   the root in the real aggregate form
//!   (`pathbuf_real_value`: an element block under a
//!   `[RawVec, len]` vector, the shape
//!   `collected_bytes_value` builds), and
//!   `dir_entry_parts` reads both forms, so the
//!   modelled entry methods and the body agree.
//! - A bare pointer crossing raw storage into a
//!   `NonNull` / `Unique` place kept its bare form, so
//!   a body-built handle's field 0 was the pointer
//!   itself where the handle judgements require the
//!   wrapper's one-field aggregate. The store now
//!   wraps it (`normalize_for_ty`'s pointer-wrapper
//!   arm: the two std wrappers by name, one variant,
//!   one field, no recorded non-pointer field type --
//!   the field table records the generic field as the
//!   type parameter, i.e. nothing). The fat form keeps
//!   its length beside the wrapped pointer, so the
//!   slice length a body-built `Rc<[u8]>` carries
//!   survives the store.
//!
//! The consumption side widens by the same evidence:
//! `rc_handle_id` accepts the fat form of the handle
//! pointer (the length is the pointee's metadata, not
//! the handle's identity), and `rc_inner_loc` /
//! `rc_denoted_id` license a handle whose pointer the
//! raw allocation path left in a walked form -- a
//! descent into the inner's value field and a byte
//! step back to its head, the form a converted
//! `Rc<str>`'s handle carries -- by the allocation's
//! own contents, the inner aggregate the prefix walk
//! finds there. Deref, DerefMut, Clone and the drop
//! glue read the identity through `rc_denoted_id`;
//! their count acts re-judge the contents themselves.
//!
//! `FromFrom` / `IntoInto` have since retired: the
//! bulk-copy denomination closed the conversion
//! bodies' own blockers, and the counted-handle
//! consumption judgements closed the consumption of
//! their products, so the bodies now serve the
//! whole surface the claim covered. The two
//! compositions that stood divergent under the MIR
//! sysroot while the claim was kept -- the model's
//! production consumed by the retired bodies: the
//! `Vec` source reading its length as 2 and
//! stopping at the first element read, and the
//! boxed-slice source stopping in its `Debug`
//! consumption at the same element read -- are
//! exact under the bodies now, pinned in
//! `rc_from_vec_mir_remainder` and
//! `from_boxed_slice_mir_remainder` (their names
//! keep the history). The shapes below pin the
//! surface in both configurations: the model's
//! service in the default configuration, the
//! bodies' under the MIR sysroot. Entry types are
//! read through `metadata()` and through
//! `file_type()`: the latter is served by the
//! `DirEntryFileType` claim in both configurations
//! -- no body is collected for the name in the
//! default configuration, and none under the MIR
//! sysroot either.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! and the panic report on stderr) unless a limit
//! above says otherwise. The MIR sysroot is a host
//! artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration tests
//! need no sysroot and always run.

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-nesthandle-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(src: &Path, cwd: &Path, extra: &[&str]) -> Output {
    Command::new(driver_bin())
        .arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("failed to run sparagmos-driver")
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

/// Write `src` as the guest in a fresh work directory
/// prepared by `setup`, and require the exact exit
/// code and stream contents in both configurations.
fn assert_both(
    tag: &str,
    src: &str,
    setup: &dyn Fn(&Path),
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    setup(&work);
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, stderr);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &work,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, stderr);
}

fn no_setup(_: &Path) {}

fn listing_setup(work: &Path) {
    let listing = work.join("listing");
    std::fs::create_dir_all(&listing).unwrap();
    std::fs::write(listing.join("alpha.txt"), "alpha").unwrap();
    std::fs::write(listing.join("beta.rs"), "").unwrap();
}

#[test]
fn dir_entry_path_body_served() {
    assert_both(
        "dir-entry-path",
        r#"use std::fs;

fn main() {
    let mut rows = Vec::new();
    for entry in fs::read_dir("listing").unwrap() {
        let entry = entry.unwrap();
        rows.push(format!("path={:?}", entry.path()));
    }
    rows.sort();
    for row in rows {
        println!("{row}");
    }
}
"#,
        &listing_setup,
        0,
        "path=\"listing/alpha.txt\"\n\
         path=\"listing/beta.rs\"\n",
        "",
    );
}

#[test]
fn dir_entry_path_accessors() {
    assert_both(
        "dir-entry-accessors",
        r#"use std::fs;

fn main() {
    let mut rows = Vec::new();
    for entry in fs::read_dir("listing").unwrap() {
        let entry = entry.unwrap();
        let p = entry.path();
        rows.push(format!(
            "path={:?} name={:?} stem={:?} ext={:?} len={} file={}",
            p,
            entry.file_name(),
            p.file_stem(),
            p.extension(),
            entry.metadata().unwrap().len(),
            entry.metadata().unwrap().is_file()
        ));
    }
    rows.sort();
    for row in rows {
        println!("{row}");
    }
}
"#,
        &listing_setup,
        0,
        "path=\"listing/alpha.txt\" name=\"alpha.txt\" stem=Some(\"alpha\") ext=Some(\"txt\") len=5 file=true\n\
         path=\"listing/beta.rs\" name=\"beta.rs\" stem=Some(\"beta\") ext=Some(\"rs\") len=0 file=true\n",
        "",
    );
}

#[test]
fn dir_entry_path_subdir_and_short_name() {
    assert_both(
        "dir-entry-subdir",
        r#"use std::fs;

fn main() {
    let mut rows = Vec::new();
    for entry in fs::read_dir("listing").unwrap() {
        let entry = entry.unwrap();
        let p = entry.path();
        rows.push(format!(
            "path={:?} dir={}",
            p,
            fs::metadata(&p).unwrap().is_dir()
        ));
    }
    for entry in fs::read_dir("listing/sub").unwrap() {
        let entry = entry.unwrap();
        rows.push(format!("path={:?}", entry.path()));
    }
    rows.sort();
    for row in rows {
        println!("{row}");
    }
}
"#,
        &|work: &Path| {
            let sub = work.join("listing").join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("ab"), "xy").unwrap();
        },
        0,
        "path=\"listing/sub\" dir=true\n\
         path=\"listing/sub/ab\"\n",
        "",
    );
}

#[test]
fn dir_entry_file_type_kinds() {
    assert_both(
        "dir-entry-file-type",
        r#"use std::fs;

fn main() {
    let mut rows = Vec::new();
    for entry in fs::read_dir("listing").unwrap() {
        let entry = entry.unwrap();
        let ft = entry.file_type().unwrap();
        rows.push(format!(
            "{} dir={} file={} link={}",
            entry.file_name().to_string_lossy(),
            ft.is_dir(),
            ft.is_file(),
            ft.is_symlink()
        ));
    }
    rows.sort();
    for row in rows {
        println!("{row}");
    }
}
"#,
        &|work: &Path| {
            let listing = work.join("listing");
            std::fs::create_dir_all(listing.join("sub")).unwrap();
            std::fs::write(listing.join("alpha.txt"), "alpha").unwrap();
            std::os::unix::fs::symlink(
                "alpha.txt",
                listing.join("link.txt"),
            )
            .unwrap();
            let status = Command::new("mkfifo")
                .arg(listing.join("pipe"))
                .status()
                .unwrap();
            assert!(status.success());
        },
        0,
        "alpha.txt dir=false file=true link=false\n\
         link.txt dir=false file=false link=true\n\
         pipe dir=false file=false link=false\n\
         sub dir=true file=false link=false\n",
        "",
    );
}

#[test]
fn dir_entry_file_type_after_delete() {
    assert_both(
        "dir-entry-file-type-deleted",
        r#"use std::fs;

fn main() {
    let entries: Vec<_> = fs::read_dir("listing")
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for entry in &entries {
        let p = entry.path();
        if p.is_dir() {
            fs::remove_dir(&p).unwrap();
        } else {
            fs::remove_file(&p).unwrap();
        }
    }
    let mut rows = Vec::new();
    for entry in &entries {
        let ft = entry.file_type().unwrap();
        rows.push(format!(
            "{} dir={} file={} link={}",
            entry.file_name().to_string_lossy(),
            ft.is_dir(),
            ft.is_file(),
            ft.is_symlink()
        ));
    }
    rows.sort();
    for row in rows {
        println!("{row}");
    }
}
"#,
        &|work: &Path| {
            let listing = work.join("listing");
            std::fs::create_dir_all(listing.join("sub")).unwrap();
            std::fs::write(listing.join("alpha.txt"), "alpha").unwrap();
            std::os::unix::fs::symlink(
                "alpha.txt",
                listing.join("link.txt"),
            )
            .unwrap();
            let status = Command::new("mkfifo")
                .arg(listing.join("pipe"))
                .status()
                .unwrap();
            assert!(status.success());
        },
        0,
        "alpha.txt dir=false file=true link=false\n\
         link.txt dir=false file=false link=true\n\
         pipe dir=false file=false link=false\n\
         sub dir=true file=false link=false\n",
        "",
    );
}

#[test]
fn nonnull_wrapper_store() {
    assert_both(
        "nonnull-wrapper",
        r#"fn main() {
    let mut v = vec![1u8, 2, 3];
    let p = v.as_mut_ptr();
    let nn = unsafe { std::ptr::NonNull::new_unchecked(std::ptr::slice_from_raw_parts_mut(p, 3)) };
    println!("len={}", nn.len());
    println!("slice={:?}", unsafe { nn.as_ref() });
    let nn2 = unsafe { std::ptr::NonNull::new_unchecked(p) };
    println!("thin first={}", unsafe { *nn2.as_ptr() });
    let _casted = nn.cast::<u8>();
    println!("cast ok");
}
"#,
        &no_setup,
        0,
        "len=3\n\
         slice=[1, 2, 3]\n\
         thin first=1\n\
         cast ok\n",
        "",
    );
}

#[test]
fn from_reference_slice_and_str() {
    assert_both(
        "from-ref-slice-str",
        r#"use std::rc::Rc;
use std::sync::Arc;

fn main() {
    let rc: Rc<[u8]> = Rc::from(&b"abc"[..]);
    println!("rc={:?} len={}", &*rc, rc.len());
    let arc: Arc<[u8]> = Arc::from(&b"defg"[..]);
    println!("arc={:?} len={}", &*arc, arc.len());
    let rc2: Rc<str> = Rc::from("hello");
    println!("rc2={:?}", &*rc2);
    let v = vec![10u8, 20, 30];
    let rc3: Rc<[u8]> = Rc::from(v.as_slice());
    println!("rc3={:?}", &*rc3);
}
"#,
        &no_setup,
        0,
        "rc=[97, 98, 99] len=3\n\
         arc=[100, 101, 102, 103] len=4\n\
         rc2=\"hello\"\n\
         rc3=[10, 20, 30]\n",
        "",
    );
}

#[test]
fn from_string_and_into() {
    assert_both(
        "from-string-into",
        r#"use std::rc::Rc;
use std::sync::Arc;

fn main() {
    let into_arc: Arc<str> = "world".into();
    println!("into arc str={:?}", &*into_arc);
    let s: Rc<str> = Rc::from(String::from("owned"));
    println!("from string={:?}", &*s);
    let into_rc: Rc<[u8]> = (&b"xy"[..]).into();
    println!("into={:?}", &*into_rc);
}
"#,
        &no_setup,
        0,
        "into arc str=\"world\"\n\
         from string=\"owned\"\n\
         into=[120, 121]\n",
        "",
    );
}

/// The boxed-slice source: the model's product
/// used to stop in its body-served `Debug`
/// consumption at the first element read under the
/// MIR sysroot (the standing divergence recorded
/// here before). With the `From` / `Into` claims
/// retired on the counted-handle consumption
/// judgements, the bodies serve the whole
/// composition and both configurations are exact.
#[test]
fn from_boxed_slice_mir_remainder() {
    let src = r#"use std::rc::Rc;

fn main() {
    let boxed: Rc<[u8]> = Rc::from(vec![7u8, 8, 9].into_boxed_slice());
    println!("from boxed={:?}", &*boxed);
}
"#;
    let dir = temp_dir("from-boxed-slice");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &[]);
    assert_run(
        "from-boxed-slice/default",
        &out,
        0,
        "from boxed=[7, 8, 9]\n",
        "",
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &work,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_run(
        "from-boxed-slice/mir",
        &out,
        0,
        "from boxed=[7, 8, 9]\n",
        "",
    );
}

#[test]
fn rc_new_clone_counts() {
    assert_both(
        "rc-new-clone",
        r#"use std::rc::Rc;
use std::sync::Arc;

fn main() {
    let rc = Rc::new([10u8, 20, 30]);
    println!("rc_new array deref={:?}", &*rc);
    let rc2 = rc.clone();
    println!("clone deref={:?} strong={}", &*rc2, Rc::strong_count(&rc));
    let arc = Arc::new(vec![1u8, 2]);
    println!("arc deref={:?}", &*arc);
}
"#,
        &no_setup,
        0,
        "rc_new array deref=[10, 20, 30]\n\
         clone deref=[10, 20, 30] strong=2\n\
         arc deref=[1, 2]\n",
        "",
    );
}

/// `Rc::from(Vec<T>)`: the model's production
/// composed with body-served consumption used to
/// read the length as 2 and stop at the first
/// element read under the MIR sysroot (the standing
/// divergence recorded here before). With the
/// `From` / `Into` claims retired on the
/// counted-handle consumption judgements, the
/// bodies serve the whole composition and both
/// configurations are exact.
#[test]
fn rc_from_vec_mir_remainder() {
    let src = r#"use std::rc::Rc;

fn main() {
    let rc: Rc<[u8]> = Rc::from(vec![5u8, 6, 7, 8]);
    println!("from vec len={}", rc.len());
    println!("first={}", rc[0]);
}
"#;
    let dir = temp_dir("rc-from-vec");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &[]);
    assert_run(
        "rc-from-vec/default",
        &out,
        0,
        "from vec len=4\nfirst=5\n",
        "",
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &work,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_run(
        "rc-from-vec/mir",
        &out,
        0,
        "from vec len=4\nfirst=5\n",
        "",
    );
}
