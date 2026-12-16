//! A foreign crate's enum whose single-payload variant is
//! viewed through `slice::from_ref` (the `Utf8Sequence::
//! as_slice` shape in regex-syntax): the slice's base
//! denotes the payload element itself, not an element
//! sequence, and consumers that hand the element's own
//! fields out as the slice's elements -- or append an
//! element step onto the element's own position -- read
//! the payload's first field where the element belongs.
//! The run then stops on the field step behind the index
//! (`_16 as variant 0.0[0].1: expected tuple or ADT value,
//! found unsigned integer`), the stop the run-make
//! pass-linker-flags family converged on.
//!
//! The fixture is the measured shape in miniature: a
//! prebuilt rlib (built with `-Zalways-encode-mir`, the
//! way the subset runner builds the run-make support
//! tree) holding the sequence type, its `as_slice` view
//! and an iterator over a vector stack, plus a consumer
//! that reads the view both by indexing and by iteration;
//! the main crate only calls the consumer.

use std::process::Command;

const SEQ_SRC: &str = r#"
#![crate_type = "rlib"]

use std::slice;

#[derive(Copy, Clone)]
pub struct Range {
    pub start: u8,
    pub end: u8,
}

#[derive(Copy, Clone)]
pub enum Seq {
    One(Range),
    Two([Range; 2]),
}

impl Seq {
    pub fn as_slice(&self) -> &[Range] {
        match *self {
            Seq::One(ref r) => slice::from_ref(r),
            Seq::Two(ref r) => &r[..],
        }
    }
}

pub struct Ranges {
    stack: Vec<(u32, u32)>,
}

impl Ranges {
    pub fn new(start: u32, end: u32) -> Ranges {
        Ranges { stack: vec![(start, end)] }
    }
}

impl Iterator for Ranges {
    type Item = Seq;

    fn next(&mut self) -> Option<Seq> {
        let (start, end) = self.stack.pop()?;
        if end - start <= 1 {
            Some(Seq::One(Range {
                start: start as u8,
                end: end as u8,
            }))
        } else {
            let mid = (start + end) / 2;
            self.stack.push((mid + 1, end));
            Some(Seq::Two([
                Range {
                    start: start as u8,
                    end: mid as u8,
                },
                Range {
                    start: (mid + 1) as u8,
                    end: end as u8,
                },
            ]))
        }
    }
}

pub fn total_indexed(start: u32, end: u32) -> u32 {
    let mut total = 0;
    for seq in Ranges::new(start, end) {
        let s = seq.as_slice();
        if !s.is_empty() {
            total += (s[0].end - s[0].start) as u32;
        }
    }
    total
}

pub fn total_iterated(start: u32, end: u32) -> u32 {
    let mut total = 0;
    for seq in Ranges::new(start, end) {
        for r in seq.as_slice() {
            total += (r.end - r.start) as u32;
        }
    }
    total
}
"#;

const MAIN_SRC: &str = r#"
extern crate seq_lib;

fn main() {
    assert_eq!(seq_lib::total_indexed(0, 9), 7);
    assert_eq!(seq_lib::total_iterated(0, 9), 12);
    assert_eq!(seq_lib::total_indexed(97, 122), 21);
    assert_eq!(seq_lib::total_iterated(97, 122), 40);
    println!("foreign-fromref-slice-ok");
}
"#;

fn build_rlib(dir: &std::path::Path, name: &str, src: &str) -> std::path::PathBuf {
    let src_path = dir.join(format!("{name}.rs"));
    std::fs::write(&src_path, src).unwrap();
    let rlib = dir.join(format!("lib{name}.rlib"));
    let build = Command::new("rustup")
        .args(["run", "1.100.0", "rustc"])
        .arg(&src_path)
        .arg("--edition")
        .arg("2021")
        .arg("--crate-type")
        .arg("rlib")
        .arg("--crate-name")
        .arg(name)
        .arg("-Zalways-encode-mir")
        .arg("-o")
        .arg(&rlib)
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to build a fixture rlib");
    assert!(
        build.status.success(),
        "the {name} fixture must compile: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    rlib
}

#[test]
fn foreign_from_ref_slice_reads_the_payload_element_whole() {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-fromref-slice-foreign-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let seq_lib = build_rlib(&dir, "seq_lib", SEQ_SRC);
    let main_src = dir.join("main.rs");
    std::fs::write(&main_src, MAIN_SRC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&main_src)
        .arg("--edition")
        .arg("2021")
        .arg("--aux-lib")
        .arg(format!("seq_lib={}", seq_lib.display()))
        // The defect lives in the default configuration;
        // a MIR sysroot retires the claim wholesale and
        // would mask it.
        .env_remove("SPARAGMOS_MIR_SYSROOT")
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a from_ref slice over a foreign enum payload must execute; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "foreign-fromref-slice-ok\n"
    );
}
