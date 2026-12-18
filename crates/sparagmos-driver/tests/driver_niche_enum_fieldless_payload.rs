//! A niche-encoded enum carrying a fieldless-enum
//! payload, read back from byte storage.
//!
//! `regex_syntax::hir::HirKind` is niche-encoded: one
//! variant carries the pointer-shaped payload and the
//! tag lives in that payload's first word, while the
//! other variants store their fields behind the word --
//! among them a variant whose only field is the
//! fieldless `hir::Look` enum under a four-byte tag with
//! power-of-two discriminants (1, 2, 4, ..., 131072).
//! When a `Hir` crossed `Hir::into_parts`'s
//! `mem::replace` in the interpreter, the replacement's
//! read reconstructed the kind from its byte image, and
//! the reconstruction returned the niche variant with
//! every field uninitialised, so the next read of the
//! field stopped the run at `read of uninitialized
//! place` inside `regex_automata`'s `Builder::build_many`
//! (the stop shared by the `rust-lld` recipes,
//! `print-target-cpus-native` and
//! `inline-always-many-cgu`). Two further defects sat on
//! the same round trip: the write side priced a
//! field-carrying niche variant as its bare tag word,
//! dropping the payload bytes from the image, and the
//! field's own construction spliced the tag bytes one at
//! a time over a skeleton discriminant, which cannot
//! reach a discriminant like 256 -- laying the first
//! byte over the skeleton's 1 passes through 0, a value
//! naming no variant. The byte view now constructs a
//! niche variant's fields from their spans, prices the
//! whole value on the write side, and judges a direct
//! tag as a whole before splicing.
//!
//! The guest mirrors the shape at reduced size: `Kind`
//! is niche-encoded (the `Class` variant's boxed payload
//! carries the tag word), its `Look` variant holds a
//! fieldless enum with discriminants 1 / 2 / 256 / 512,
//! and the values travel through a `RefCell` stack, a
//! `Vec` collect, an `into_iter` and an `into_parts`
//! built on `mem::replace` before being described. The
//! expected text is the native run of the same program.
//! Both configurations run; the MIR configuration runs
//! when a MIR sysroot is available.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

fn fixture_dir(tag: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-niche-enum-{}-{tag}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create fixture directory");
    dir
}

struct Output {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

fn run_driver(args: &[&str]) -> Output {
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = Command::new(driver)
        .args(args)
        .output()
        .expect("run sparagmos-driver");
    Output {
        status: out.status,
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn assert_run(args: &[&str], source: &Path, expected_stdout: &str, label: &str) {
    let out = run_driver(args);
    assert!(
        out.status.success(),
        "{label}: driver run failed\nsource: {}\nstdout:\n{}\nstderr:\n{}",
        source.display(),
        out.stdout,
        out.stderr
    );
    assert_eq!(
        out.stdout.trim_end(),
        expected_stdout.trim_end(),
        "{label}: guest stdout differs"
    );
}

/// The configurations a guest runs under: always the
/// default configuration, plus the MIR-sysroot
/// configuration when one is available.
fn configs() -> Vec<(&'static str, Option<String>)> {
    let mut configs = vec![("default", None)];
    if let Ok(sysroot) = std::env::var("SPARAGMOS_MIR_SYSROOT") {
        if !sysroot.is_empty() {
            configs.push(("mir", Some(sysroot)));
            return configs;
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let candidate = Path::new(&home).join("sysroot-mir-1.100.0-rel");
        if candidate.is_dir() {
            configs.push(("mir", Some(candidate.to_string_lossy().into_owned())));
        }
    }
    configs
}

fn assert_configs(source: &Path, expected_stdout: &str) {
    for (label, sysroot) in configs() {
        let source_arg = source.to_string_lossy().into_owned();
        let mut args: Vec<&str> = vec!["run", &source_arg, "--edition", "2021"];
        if let Some(sysroot) = &sysroot {
            args.push("--mir-sysroot");
            args.push(sysroot);
        }
        assert_run(&args, source, expected_stdout, label);
    }
}

const GUEST: &str = r#"
use std::cell::RefCell;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Look {
    Start = 1,
    End = 2,
    Word = 256,
    WordEnd = 512,
}

struct Payload {
    a: u64,
    b: u64,
}

enum Kind {
    Class(Box<Payload>),
    Look(Look),
    Pair(u64, u64),
    Empty,
}

struct Hir {
    kind: Kind,
    props: u64,
}

impl Hir {
    fn into_parts(self) -> (Kind, u64) {
        let mut s = self;
        let kind = std::mem::replace(&mut s.kind, Kind::Empty);
        let props = std::mem::replace(&mut s.props, 0);
        (kind, props)
    }
    fn look(l: Look) -> Hir {
        Hir {
            kind: Kind::Look(l),
            props: 0,
        }
    }
    fn concat(mut subs: Vec<Hir>) -> Hir {
        let mut new: Vec<Hir> = Vec::new();
        let mut props = 0u64;
        for sub in subs.drain(..) {
            let (kind, p) = sub.into_parts();
            props += p;
            new.push(Hir { kind, props: p });
        }
        Hir {
            kind: Kind::Class(Box::new(Payload {
                a: new.len() as u64,
                b: props,
            })),
            props,
        }
    }
}

enum Frame {
    Expr(Hir),
    Marker,
}

struct Trans {
    stack: RefCell<Vec<Frame>>,
}

impl Trans {
    fn push(&self, f: Frame) {
        self.stack.borrow_mut().push(f);
    }
    fn pop(&self) -> Option<Frame> {
        self.stack.borrow_mut().pop()
    }
    fn pop_concat(&self) -> Hir {
        let mut exprs: Vec<Hir> = Vec::new();
        while let Some(f) = self.pop() {
            match f {
                Frame::Marker => break,
                Frame::Expr(h) => exprs.push(h),
            }
        }
        Hir::concat(exprs)
    }
}

fn describe(kind: &Kind, props: u64) -> String {
    match kind {
        Kind::Class(p) => format!("class[{}] props={}", p.a + p.b, props),
        Kind::Look(l) => format!("look {:?} props={}", l, props),
        Kind::Pair(x, y) => format!("pair {} {} props={}", x, y, props),
        Kind::Empty => format!("empty props={}", props),
    }
}

fn main() {
    let t = Trans {
        stack: RefCell::new(Vec::new()),
    };
    t.push(Frame::Marker);
    let mut lit = Hir::look(Look::End);
    lit.props = 8;
    t.push(Frame::Expr(lit));
    let mut w = Hir::look(Look::Word);
    w.props = 7;
    t.push(Frame::Expr(w));
    let top = t.pop_concat();
    let subs = vec![
        Hir {
            kind: Kind::Class(Box::new(Payload { a: 40, b: 2 })),
            props: 1,
        },
        Hir {
            kind: Kind::Look(Look::Word),
            props: 7,
        },
        Hir {
            kind: Kind::Look(Look::End),
            props: 8,
        },
        Hir {
            kind: Kind::Pair(5, 6),
            props: 3,
        },
    ];
    let mut parts = Vec::new();
    for sub in subs {
        let (kind, props) = sub.into_parts();
        parts.push(describe(&kind, props));
    }
    println!("top props={}", top.props);
    println!("{}", parts.join("; "));
}
"#;

#[test]
fn niche_enum_fieldless_payload_survives_into_parts() {
    let dir = fixture_dir("guest");
    let source = dir.join("guest.rs");
    fs::write(&source, GUEST).expect("write guest source");
    assert_configs(
        &source,
        "top props=15\nclass[42] props=1; look Word props=7; look End props=8; pair 5 6 props=3",
    );
    let _ = fs::remove_dir_all(&dir);
}
