//! Regression battery for the byte-pointer displaced-write
//! family: a pointer offset denominated against a container
//! that is not materialised yet.
//!
//! An `Arc::new_uninit_slice` allocation's data field is
//! `Uninit` until the first element lands, but the slice
//! iterator advances its data pointer past element 0 before
//! any write: the offset's denomination walk
//! (`absorb_displacement`) found no element count to absorb
//! into -- an unmaterialised container answers no count --
//! so the displacement was carried as a trailing
//! `ByteOffset` step over element 0's slot, and the write
//! navigation then had no way to price a whole-element
//! displacement against the element value itself: every
//! element past the first stopped with `write through a
//! pointer displaced {elem_size} bytes from a value
//! boundary`. The denomination now advances the index over
//! an unmaterialised container exactly as over a
//! materialised one when the storage grows on access (the
//! position is already element-denominated by the index
//! step that stands), bounded by the same materialisation
//! limit as a grown tuple container.
//!
//! The guests exercise, in one program: element-wise writes
//! through `iter_mut` over an `Arc` uninit slice (the
//! reported shape), writes through a raw pointer advanced
//! before the first element lands (including the
//! one-past-the-end pointer), and a wider element type.
//! Before the fix the program stops at the second element's
//! write (exit 2); the one-element and `Arc::from([..])`
//! shapes already served.
//!
//! The sibling shape is a shaped store into the unwritten
//! tail of a wider allocation: a hash table's buffer is an
//! element block whose stored value is the written prefix
//! of the block (the unwritten tail pads only in the
//! element reading), and the byte view priced the block by
//! that prefix, so a control byte set during
//! `RawTableInner::resize_inner` -- while the bucket region
//! below the control region was still partly
//! unmaterialised -- judged outside the priced array
//! though it lands inside the allocation the guest
//! created. The shaped store now extends the base to the
//! creation layout's count (the padding the element
//! reading itself applies) when the layout denominates in
//! the priced element width to a wider count. The churn
//! guest below grows pair-keyed tables through that resize
//! forty times; before the fix it stopped intermittently
//! (hash-order dependent) with `write through a byte
//! pointer at position N, outside the value's storage` for
//! N in the table's control region.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-byteptr-write-{}-{tag}",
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

const GUEST: &str = r##"use std::sync::Arc;

fn main() {
    // Element-wise writes through `iter_mut` over an
    // uninit slice: the iterator's pointer advances past
    // element 0 while the data field is still uninit.
    let mut a = Arc::new_uninit_slice(4);
    {
        let slots = Arc::get_mut(&mut a).unwrap();
        for (i, slot) in slots.iter_mut().enumerate() {
            slot.write((i as i32) * 10 + 1);
        }
    }
    let a = unsafe { a.assume_init() };
    let mut sum = 0;
    for v in a.iter() {
        sum += v;
    }
    assert_eq!(sum, 64);
    println!("arc slice sum={}", sum);

    // A raw pointer advanced before the first element
    // lands, written back to front, and the
    // one-past-the-end pointer formed along the way.
    let mut b = Arc::new_uninit_slice(4);
    {
        let slots = Arc::get_mut(&mut b).unwrap();
        let base = slots.as_mut_ptr();
        unsafe {
            let end = base.add(4);
            assert!(end > base);
            for i in (0..4).rev() {
                base.add(i)
                    .write(std::mem::MaybeUninit::new((i as i32) + 7));
            }
        }
    }
    let b = unsafe { b.assume_init() };
    let bsum: i32 = b.iter().sum();
    assert_eq!(bsum, 34);
    println!("raw slice sum={}", bsum);

    // A wider element: the displacement denominates in
    // eight-byte elements.
    let mut c = Arc::new_uninit_slice(3);
    {
        let slots = Arc::get_mut(&mut c).unwrap();
        for (i, slot) in slots.iter_mut().enumerate() {
            slot.write((i as u64) * 3 + 2);
        }
    }
    let c = unsafe { c.assume_init() };
    let csum: u64 = c.iter().sum();
    assert_eq!(csum, 15);
    println!("wide slice sum={}", csum);

    println!("byteptr displaced write ok");
}
"##;

const EXPECTED: &str = "arc slice sum=64\nraw slice sum=34\nwide slice sum=15\nbyteptr displaced write ok\n";

#[test]
fn uninit_slice_displaced_writes() {
    let dir = temp_dir("slice");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(GUEST.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &[]);
    assert_run("default", &out, 0, EXPECTED, "");
}

const CHURN_GUEST: &str = r##"use std::collections::HashMap;

fn one() {
    let mut p: HashMap<(i32, i32), i32> = HashMap::new();
    for i in 0..40 {
        p.insert((i, i * 2), i + 100);
    }
    for i in (0..40).step_by(3) {
        p.remove(&(i, i * 2));
    }
    for i in (0..40).step_by(3) {
        p.insert((i, i * 2), -i);
    }
    // 4780 - sum_{i in S}(i + 100) - sum_{i in S} i with
    // S = {0, 3, .., 39} (sum_{i in S} i = 273).
    let s: i32 = p.values().sum();
    assert_eq!(s, 2834);
    assert_eq!(p.len(), 40);
}

fn main() {
    for _ in 0..40 {
        one();
    }
    println!("pair churn ok");
}
"##;

#[test]
fn hash_table_control_byte_past_the_written_prefix() {
    let dir = temp_dir("churn");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(CHURN_GUEST.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &[]);
    assert_run("churn", &out, 0, "pair churn ok\n", "");
}
