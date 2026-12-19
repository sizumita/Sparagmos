//! Run-mode tests for the tool interception's real-artifact
//! materialization: an intercepted compilation whose products
//! are of the kinds a recipe reads as data (a link product
//! other than an rlib or a proc-macro, or an object/text emit)
//! is also served by a real-compiler run, so the file standing
//! at the output path is a genuine object with the true symbol
//! table of the guest compilation, not the zero-length
//! placeholder the conversion session leaves.
//!
//! The measured shape is the run-make symbol-inspection
//! family (`tests/run-make/used`, `symbol-visibility`,
//! `symbols-all-mangled`, ...): the recipe compiles a crate
//! with the intercepted compiler and then parses the produced
//! artifact with the `object` crate, which a placeholder can
//! never satisfy. The guest here plays the recipe: it compiles
//! through the claimed compiler program and then reads the
//! artifacts' bytes itself.
//!
//! The control pins the two behaviours the materialization
//! must not disturb: a produced binary still executes through
//! the registry (the run interprets the recorded source; the
//! real bytes are never executed), and an rlib -- whose bytes
//! only the registry serves -- keeps the placeholder
//! treatment.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-symbol-object-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The pinned toolchain's rustc: the program the run claims
/// for the guest's compiler invocations.
fn tool_rustc() -> PathBuf {
    Path::new(env!("SPARAGMOS_BUILD_SYSROOT"))
        .join("bin")
        .join("rustc")
}

fn run_guest(dir: &Path, src: &Path) -> Output {
    let rustc = tool_rustc();
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .arg("--edition")
        .arg("2021")
        .arg("--tool-program")
        .arg(&rustc)
        .arg("--guest-arg")
        .arg(&rustc)
        .current_dir(dir)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn assert_guest_ok(out: &Output, marker: &str) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains(marker),
        "guest failed: status {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
}

/// The artifacts a symbol inspection reads -- a cdylib's
/// shared object and an `--emit obj` object file -- carry the
/// real bytes of the compilation: an ELF header and the true
/// symbol names.
#[test]
fn inspected_artifacts_carry_real_object_bytes() {
    let dir = temp_dir("materialized");
    let src = fixture(
        &dir,
        "recipe.rs",
        r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) {
    let out = Command::new(rustc).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "compile {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn has_subslice(bytes: &[u8], needle: &[u8]) -> bool {
    // An indexed loop, not `windows(..)`: the scan only has to
    // reach the symbol string near the start of the artifact,
    // and the plain loop keeps the guest's step count there.
    if needle.len() > bytes.len() {
        return false;
    }
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if bytes[i] == needle[0] {
            let mut j = 1;
            while j < needle.len() && bytes[i + j] == needle[j] {
                j += 1;
            }
            if j == needle.len() {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();

    // A cdylib whose dynamic symbol table the recipe inspects.
    // The guest reads the artifact's head (where the linker
    // places the dynamic string table) rather than the whole
    // multi-megabyte image: the interpreter's byte-at-a-time
    // file read makes a full read of a link product slow, and
    // the head carries the evidence -- the ELF magic and the
    // exported symbol's name.
    std::fs::write(
        "marker_lib.rs",
        "#![crate_type = \"cdylib\"]\n#[no_mangle]\npub extern \"C\" fn materialized_marker() -> i32 { 7 }\n",
    )
    .unwrap();
    compile(&rustc, &["--edition", "2021", "marker_lib.rs"]);
    let size = std::fs::metadata("libmarker_lib.so").unwrap().len();
    assert!(size > 1_000_000, "cdylib is a placeholder ({size} bytes)");
    let mut head = vec![0u8; 65536];
    {
        use std::io::Read as _;
        let mut f = std::fs::File::open("libmarker_lib.so").unwrap();
        f.read_exact(&mut head).unwrap();
    }
    assert_eq!(&head[..4], b"\x7fELF", "cdylib is not an ELF object");
    assert!(
        has_subslice(&head, b"materialized_marker"),
        "cdylib lacks its exported symbol"
    );

    // An `--emit obj` artifact whose symbol table the recipe
    // inspects.
    std::fs::write(
        "used.rs",
        "#![crate_type = \"lib\"]\n#[used]\nstatic MARKER_USED: u32 = 0;\n",
    )
    .unwrap();
    compile(&rustc, &["--edition", "2021", "-Copt-level=3", "--emit=obj", "used.rs"]);
    let obj = std::fs::read("used.o").unwrap();
    assert!(obj.len() > 100, "object emit is a placeholder ({} bytes)", obj.len());
    assert_eq!(&obj[..4], b"\x7fELF", "object emit is not an ELF object");
    assert!(
        has_subslice(&obj, b"MARKER_USED"),
        "object emit lacks the used static's symbol"
    );

    println!("symbol-object-materialized");
}
"##,
    );
    let out = run_guest(&dir, &src);
    assert_guest_ok(&out, "symbol-object-materialized");
}

/// The materialization leaves the registry's two servings
/// untouched: a produced binary executes by interpreting its
/// recorded source, and an rlib keeps the placeholder
/// treatment its registry-only consumption needs.
#[test]
fn registry_servings_unchanged_by_materialization() {
    let dir = temp_dir("control");
    let src = fixture(
        &dir,
        "recipe.rs",
        r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) {
    let out = Command::new(rustc).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "compile {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();

    // A produced binary still executes through the registry:
    // the run is answered by interpreting the recorded
    // source, not by the bytes the materialization wrote.
    std::fs::write("prog.rs", "fn main() { println!(\"materialized-bin-ran\"); }\n").unwrap();
    compile(&rustc, &["--edition", "2021", "prog.rs"]);
    let exe = std::env::current_dir().unwrap().join("prog");
    let run = Command::new(&exe).output().unwrap();
    assert!(
        run.status.success(),
        "produced binary did not run: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "materialized-bin-ran");

    // An rlib's bytes are only ever served through the
    // registry, so it keeps the placeholder treatment.
    std::fs::write("dep.rs", "pub fn dep_fn() -> i32 { 3 }\n").unwrap();
    compile(&rustc, &["--edition", "2021", "--crate-type", "rlib", "dep.rs"]);
    let rlib = std::fs::read("libdep.rlib").unwrap();
    assert!(rlib.is_empty(), "rlib should stay a placeholder, got {} bytes", rlib.len());

    println!("symbol-object-control-ok");
}
"##,
    );
    let out = run_guest(&dir, &src);
    assert_guest_ok(&out, "symbol-object-control-ok");
}

/// A repeated identical build materializes both times: a
/// recipe that compiles one crate twice and compares the
/// two products (the reproducibility recipes) reads real
/// bytes from the second build exactly as from the first.
/// The shape is the run-make one, where the binary's crate
/// is named by prefixing its auxiliary's (`repeated_build`
/// against `repeated_build_aux`): the second invocation
/// must not take the first build up as a closure member --
/// a crate is never its own dependency -- because
/// rebuilding it under the auxiliary build would replay
/// the invocation's own link flags into a build that
/// refuses them, leaving the second product a placeholder.
#[test]
fn repeated_identical_bin_build_materializes_both_times() {
    let dir = temp_dir("repeated");
    let src = fixture(
        &dir,
        "recipe.rs",
        r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) {
    let out = Command::new(rustc).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "compile {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn elf_head(path: &str) -> [u8; 4] {
    use std::io::Read as _;
    let mut head = [0u8; 4];
    let mut f = std::fs::File::open(path).unwrap();
    f.read_exact(&mut head).unwrap();
    head
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let dir = std::env::current_dir().unwrap();
    let search = format!("-L{}", dir.display());

    std::fs::write(
        "repeated-build-aux.rs",
        "#![crate_type = \"lib\"]\npub fn aux_fn() -> i32 { 11 }\n",
    )
    .unwrap();
    compile(&rustc, &["--edition", "2021", "repeated-build-aux.rs"]);

    std::fs::write(
        "repeated-build.rs",
        "extern crate repeated_build_aux;\nfn main() { println!(\"{}\", repeated_build_aux::aux_fn()); }\n",
    )
    .unwrap();
    let build: &[&str] = &[
        "--edition",
        "2021",
        "-Clto=fat",
        &search,
        "repeated-build.rs",
        "-o",
        "prog",
    ];
    compile(&rustc, build);
    let first = std::fs::metadata("prog").unwrap().len();
    assert!(first > 100_000, "first build is a placeholder ({first} bytes)");
    assert_eq!(elf_head("prog"), *b"\x7fELF", "first build is not an ELF object");
    std::fs::rename("prog", "prog-a").unwrap();

    compile(&rustc, build);
    let second = std::fs::metadata("prog").unwrap().len();
    assert_eq!(
        second, first,
        "second identical build was not materialized ({second} bytes vs {first})"
    );
    assert_eq!(elf_head("prog"), *b"\x7fELF", "second build is not an ELF object");

    println!("repeated-build-materialized");
}
"##,
    );
    let out = run_guest(&dir, &src);
    assert_guest_ok(&out, "repeated-build-materialized");
}
