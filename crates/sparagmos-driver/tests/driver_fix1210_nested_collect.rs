//! Regression tests for the fix-forward of the PR #1210
//! official-measurement regression (run 47487953888:
//! `tests/ui/impl-trait/example-calendar.rs|exec` and
//! `tests/run-make/crate-loading|procedure`, both lost with
//! the bucket "type mismatch in interp conversion").
//!
//! Root cause: a `Vec::collect` whose chain reaches
//! `SpecFromIter::from_iter` for an instance the driver
//! collected no body for is served, by design, by the
//! `VecFromIterNested` builtin -- the direct call resolution
//! pre-empts the collected bodies of the nested
//! specialization entry (and of the in-place entry) to that
//! builtin, because the collected bodies drive the raw
//! allocation machinery the value model does not serve. The
//! impl-scan resolution path (`resolve_impl_callee`) did not
//! honour that pre-emption: once the generic definition's
//! body (`<Vec<T> as SpecFromIterNested<T, I>>::from_iter`)
//! became a clean resolution target -- which is what PR
//! #1210's `mem::Alignment` transmute conversion changed,
//! by making the bodies on its call path convert without an
//! unsupported rvalue -- the scan bound the body-less
//! instance's call to that generic body. A collected body
//! is one instance's body: its baked builtin tags are that
//! instance's, so the `Iterator::size_hint` inside it ran
//! under another instance's iterator type over the calling
//! instance's state (a `slice::Iter` state read as a
//! `vec::IntoIter` state) and the run stopped with the
//! conversion type mismatch. The impl scan now applies the
//! same pre-emption as the direct path, with the same
//! body-served exception, so these calls reach the builtin
//! whichever resolution path converts them.
//!
//! The guests below exercise that conversion path in
//! miniature, in the default configuration: two distinct
//! `SpecFromIterNested` collect instances in one program,
//! one of them a `Map` over a `slice::Iter` collected inside
//! a hand-written iterator's `next` (the calendar test's
//! shape), the other a `Map` over a `vec::IntoIter`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-fix1210-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(src: &Path) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run sparagmos-driver");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&[])
        .unwrap();
    drop(child.stdin.take());
    child.wait_with_output().expect("failed to run sparagmos-driver")
}

fn assert_default_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest);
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

/// The calendar shape: an iterator of iterators is
/// collected into a vector of iterators (a `Map` over a
/// `vec::IntoIter`), and the composite iterator's `next`
/// collects column widths from a `Map` over the cache's
/// `slice::Iter` into a `Vec<usize>`. Both collects run
/// through the `SpecFromIter` / `SpecFromIterNested`
/// specialization chain; the width collect is the one whose
/// instance has no collected body of its own.
#[test]
fn nested_collect_slice_map_inside_custom_iterator() {
    assert_default_run(
        "paste",
        r#"
fn widen(s: String) -> String {
    s
}

struct Paste {
    iters: Vec<std::iter::Map<std::vec::IntoIter<String>, fn(String) -> String>>,
    cache: Vec<Option<String>>,
    widths: Option<Vec<usize>>,
}

impl Iterator for Paste {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        self.cache.clear();
        self.cache.extend(self.iters.iter_mut().map(|it| it.next()));
        if self.cache.iter().all(|e| e.is_none()) {
            return None;
        }
        let widths = match self.widths {
            Some(ref v) => v.clone(),
            None => {
                let w: Vec<usize> = self
                    .cache
                    .iter()
                    .map(|ms| ms.as_ref().map(|s| s.len()).unwrap_or(0))
                    .collect();
                self.widths = Some(w.clone());
                w
            }
        };
        let mut out = String::new();
        for (i, ms) in self.cache.iter_mut().enumerate() {
            if i > 0 {
                out.push('|');
            }
            let s = ms.take().unwrap_or_else(|| " ".repeat(widths[i]));
            out.push_str(&s);
        }
        Some(out)
    }
}

fn main() {
    let rows: Vec<Vec<String>> = vec![
        vec!["aa".to_string(), "b".to_string()],
        vec!["c".to_string(), "dddd".to_string()],
    ];
    let iters: Vec<_> = rows
        .into_iter()
        .map(|row| row.into_iter().map(widen as fn(String) -> String))
        .collect();
    let paste = Paste {
        iters,
        cache: vec![],
        widths: None,
    };
    let lines: Vec<String> = paste.collect();
    println!("{}", lines.join("\n"));
}
"#,
        0,
        "aa|c\nb|dddd\n",
        "",
    );
}

/// The neighbouring shape the pre-emption must not
/// overreach into: the same collect family reached from a
/// generic helper -- a function generic over the iterator
/// collects a `Map` over a `slice::Iter` into a `Vec<usize>`,
/// while the program also collects a `Map` over a
/// `vec::IntoIter` into a `Vec<String>` at a different call
/// site. Both instances keep their exact values, so the
/// guard cannot be widened into refusing collects the
/// collected bodies or the builtin already serve correctly.
/// (The stop itself is pinned by the test above: both
/// official records fail through the one conversion path
/// it exercises -- the calendar record's `size_hint` state
/// mismatch and the crate-loading recipe's `Map` state
/// mismatch are the same binding seen from two call sites,
/// each verified pass/fail against the fix at record
/// level.)
#[test]
fn nested_collect_slice_map_through_generic_fn() {
    assert_default_run(
        "generic",
        r#"
fn widths_of<'a, I>(it: I) -> Vec<usize>
where
    I: Iterator<Item = &'a Option<String>>,
{
    it.map(|ms| ms.as_ref().map(|s| s.len()).unwrap_or(0))
        .collect()
}

fn shout(s: String) -> String {
    s.to_uppercase()
}

fn main() {
    let cache: Vec<Option<String>> = vec![
        Some("a".to_string()),
        None,
        Some("ccc".to_string()),
    ];
    let widths = widths_of(cache.iter());
    let words: Vec<String> = vec!["x".to_string(), "yy".to_string()]
        .into_iter()
        .map(shout as fn(String) -> String)
        .collect();
    println!("{:?} {:?}", widths, words);
}
"#,
        0,
        "[1, 0, 3] [\"X\", \"YY\"]\n",
        "",
    );
}
