use super::{Command, Path, fixture, run_driver_extra, temp_dir};


const TOOL_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    // The harness passes the tool program's path as the first
    // guest argument; every compile request below is answered
    // by the driver's own conversion machinery (the tool
    // interception), never by a real child process.
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    std::fs::write("t.rs", "pub fn f() -> u32 { 7 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("t.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "good compile failed");
    assert!(std::path::Path::new("libt.rlib").exists(), "rlib artifact missing");

    // dep-info is real text naming the input.
    let out = Command::new(&rustc)
        .arg("--crate-type=rlib")
        .arg("--emit=dep-info")
        .arg("--out-dir")
        .arg(".")
        .arg("t.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "dep-info compile failed");
    let dep = std::fs::read("t.d").unwrap();
    assert!(!dep.is_empty(), "dep-info is empty");

    // A failing source: exit code 1 and diagnostics on stderr.
    std::fs::write("bad.rs", "fn main() { let _x: i32 = \"s\"; }\n").unwrap();
    let out = Command::new(&rustc).arg("bad.rs").output().unwrap();
    assert!(!out.status.success());
    assert_eq!(out.status.code(), Some(1));
    assert!(!out.stderr.is_empty(), "diagnostics missing");

    // `status()` reports the code without an Output value.
    let st = Command::new(&rustc)
        .arg("--crate-type=rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("t.rs")
        .status()
        .unwrap();
    assert!(st.success());

    // A consumer bound through `--extern` resolves the
    // artifact back to its source.
    std::fs::write("u.rs", "extern crate t; fn main() { assert_eq!(t::f(), 7); }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--extern")
        .arg("t=libt.rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("u.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "extern consumer failed");

    // `--print` rides the informational path.
    let out = Command::new(&rustc)
        .arg("--print")
        .arg("target-list")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!out.stdout.is_empty(), "print output missing");

    println!("tool guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_answers_compiler_calls() {
    let dir = temp_dir("tool-intercept");
    let src = fixture(&dir, "tool_guest.rs", TOOL_GUEST_SRC);
    // The tool program is this very driver binary: the string
    // only has to name a program that would start (so the
    // process model lets the call through to the interception),
    // and the handler answers with the driver's own conversion.
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "tool guest ok\n", "stderr={stderr}");
}

const ARTIFACT_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    // The harness passes the tool program's path as the first
    // guest argument; compiler calls are answered by the tool
    // interception, and running a binary built during the run
    // is answered from the interception's artifact registry:
    // the recorded source is interpreted with the bindings its
    // build invocation carried.
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // A library, then a binary that uses it through `--extern`.
    std::fs::write("t.rs", "pub fn f() -> u32 { 7 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("t.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "library compile failed");
    std::fs::write(
        "u.rs",
        "extern crate t; fn main() { println!(\"u says {}\", t::f()); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--extern")
        .arg("t=libt.rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("u.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "binary compile failed");
    let out = Command::new(dir.join("u")).output().unwrap();
    assert!(out.status.success(), "running u failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "u says 7\n");

    // Arguments, stderr, and `status()` ride the same path.
    std::fs::write(
        "b.rs",
        "fn main() { let a: Vec<String> = std::env::args().collect(); println!(\"b args: {}\", a[1..].join(\",\")); eprintln!(\"b err\"); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("b.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "b compile failed");
    let out = Command::new(dir.join("b")).arg("x").arg("y").output().unwrap();
    assert!(out.status.success(), "running b failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "b args: x,y\n");
    assert_eq!(String::from_utf8(out.stderr).unwrap(), "b err\n");
    let st = Command::new(dir.join("b")).status().unwrap();
    assert!(st.success(), "status on b failed");

    // A nonzero exit code is the program's own.
    std::fs::write("c.rs", "fn main() { std::process::exit(3); }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("c.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "c compile failed");
    let out = Command::new(dir.join("c")).output().unwrap();
    assert_eq!(out.status.code(), Some(3));

    println!("artifact guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_runs_built_binaries() {
    let dir = temp_dir("tool-artifact");
    let src = fixture(&dir, "artifact_guest.rs", ARTIFACT_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // The guest's one `status()` run (the `b` binary)
    // inherits the guest's streams, so the binary's own
    // line stands in the guest's stdout ahead of the
    // final marker.
    assert_eq!(stdout, "b args: \nartifact guest ok\n", "stderr={stderr}");
}

const ARTIFACT_FIDELITY_GUEST_SRC: &str = r#"
use std::process::Command;

fn build(rustc: &str, name: &str, src: &str, extra: &[&str]) {
    std::fs::write(format!("{name}.rs"), src).unwrap();
    let mut cmd = Command::new(rustc);
    cmd.arg("--edition=2021").arg("--out-dir").arg(".");
    for a in extra {
        cmd.arg(a);
    }
    cmd.arg(format!("{name}.rs"));
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "build of {name} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // The producing invocation's compilation options ride
    // along: a binary built with `--cfg foo` runs its cfg
    // branch when the recipe executes it.
    build(
        &rustc,
        "cfgprobe",
        "fn main() { if cfg!(foo) { println!(\"cfg foo on\"); } else { println!(\"cfg foo off\"); } }\n",
        &["--cfg", "foo"],
    );
    let out = Command::new(dir.join("cfgprobe")).output().unwrap();
    assert!(out.status.success(), "running cfgprobe failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "cfg foo on\n");

    // A built program's exit code 2 is the program's own,
    // not a driver failure: both the `process::exit` form
    // and the `ExitCode` form reach the recipe as code 2.
    build(&rustc, "exit2", "fn main() { std::process::exit(2); }\n", &[]);
    let out = Command::new(dir.join("exit2")).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    build(
        &rustc,
        "exit2b",
        "fn main() -> std::process::ExitCode { std::process::ExitCode::from(2) }\n",
        &[],
    );
    let out = Command::new(dir.join("exit2b")).output().unwrap();
    assert_eq!(out.status.code(), Some(2));

    // The built program's stderr is relayed byte for byte:
    // no newline is invented, CRLF survives, and a guest
    // line that begins with the driver's own prefix is
    // still the guest's.
    build(&rustc, "errprobe", "fn main() { eprint!(\"error\"); }\n", &[]);
    let out = Command::new(dir.join("errprobe")).output().unwrap();
    assert_eq!(out.stderr, b"error".to_vec());
    build(
        &rustc,
        "errprobe2",
        "fn main() { eprint!(\"a\\r\\nb\\n\"); eprintln!(\"sparagmos-driver impostor\"); }\n",
        &[],
    );
    let out = Command::new(dir.join("errprobe2")).output().unwrap();
    assert_eq!(
        out.stderr,
        b"a\r\nb\nsparagmos-driver impostor\n".to_vec()
    );

    // A panicking built program: its own stderr comes
    // first, then the panic report, and the code is the
    // panic code.
    build(
        &rustc,
        "panicprobe",
        "fn main() { eprintln!(\"before panic\"); panic!(\"artifact boom\"); }\n",
        &[],
    );
    let out = Command::new(dir.join("panicprobe")).output().unwrap();
    assert_eq!(out.status.code(), Some(101));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!(
            "before panic\n\nthread 'main' (1) panicked at {}:1:40:\n\
             artifact boom\n\
             note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n",
            dir.join("panicprobe.rs").display()
        )
    );

    // The built program's argv[0] is the name it was
    // invoked under, not the source path the run is
    // reconstructed from.
    build(
        &rustc,
        "argvprobe",
        "fn main() { println!(\"argv0={}\", std::env::args().next().unwrap()); }\n",
        &[],
    );
    let expect0 = dir.join("argvprobe");
    let out = Command::new(&expect0).output().unwrap();
    assert!(out.status.success(), "running argvprobe failed");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("argv0={}\n", expect0.display())
    );

    // The compilation environment and the run environment
    // are kept apart: `option_env!` sees the value the
    // build was invoked with, the program's own `env::var`
    // sees the value it was invoked with, and a variable
    // set only for the build does not leak into the run.
    std::fs::write(
        "envprobe.rs",
        "fn main() { println!(\"baked={:?} runtime={:?} leak={:?}\", option_env!(\"BUILD_VALUE\"), std::env::var(\"BUILD_VALUE\").unwrap_or_default(), std::env::var(\"BUILD_ONLY\").ok()); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("envprobe.rs")
        .env("BUILD_VALUE", "old")
        .env("BUILD_ONLY", "build-secret")
        .output()
        .unwrap();
    assert!(out.status.success(), "envprobe build failed");
    let out = Command::new(dir.join("envprobe"))
        .env("BUILD_VALUE", "new")
        .output()
        .unwrap();
    assert!(out.status.success(), "running envprobe failed");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "baked=Some(\"old\") runtime=\"new\" leak=None\n"
    );

    // A built binary denotes the source its build
    // converted: rewriting the source afterwards does not
    // change what an earlier artifact runs, and deleting
    // the source does not orphan it.
    std::fs::write("ver.rs", "fn main() { println!(\"version 1\"); }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("-o")
        .arg("ver1")
        .arg("ver.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "ver1 build failed");
    std::fs::write("ver.rs", "fn main() { println!(\"version 2\"); }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("-o")
        .arg("ver2")
        .arg("ver.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "ver2 build failed");
    let out = Command::new(dir.join("ver1")).output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "version 1\n");
    let out = Command::new(dir.join("ver2")).output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "version 2\n");
    build(&rustc, "gone", "fn main() { println!(\"still here\"); }\n", &[]);
    std::fs::remove_file("gone.rs").unwrap();
    let out = Command::new(dir.join("gone")).output().unwrap();
    assert!(out.status.success(), "running gone failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "still here\n");

    // The same holds for a library the binary was built
    // against: the library's recorded source, not the
    // file as it later stands, is what the binary's run
    // converts.
    std::fs::write("libv.rs", "pub fn f() -> u32 { 1 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("libv.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "libv build failed");
    std::fs::write(
        "useslib.rs",
        "extern crate libv; fn main() { println!(\"lib says {}\", libv::f()); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--extern")
        .arg("libv=liblibv.rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("useslib.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "useslib build failed");
    std::fs::write("libv.rs", "pub fn f() -> u32 { 2 }\n").unwrap();
    let out = Command::new(dir.join("useslib")).output().unwrap();
    assert!(out.status.success(), "running useslib failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "lib says 1\n");

    // A binary keeps the library version it was built
    // against: rebuilding the library at the same output
    // path afterwards does not change what the earlier
    // binary runs.
    build(
        &rustc,
        "libw",
        "pub fn f() -> u32 { 1 }\n",
        &["--crate-type=rlib"],
    );
    build(
        &rustc,
        "usesw",
        "extern crate libw; fn main() { println!(\"lib says {}\", libw::f()); }\n",
        &["--extern", "libw=liblibw.rlib"],
    );
    build(
        &rustc,
        "libw",
        "pub fn f() -> u32 { 2 }\n",
        &["--crate-type=rlib"],
    );
    let out = Command::new(dir.join("usesw")).output().unwrap();
    assert!(out.status.success(), "running usesw failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "lib says 1\n");

    // Two library outputs built from one source at
    // different times bind by the artifact each binary
    // named, not by whichever artifact the source path
    // resolves to later: a binary linked against the
    // second build runs the second build's code.
    build(
        &rustc,
        "libx",
        "pub fn f() -> u32 { 1 }\n",
        &["--crate-type=rlib", "-o", "libx_a.rlib"],
    );
    build(
        &rustc,
        "libx",
        "pub fn f() -> u32 { 2 }\n",
        &["--crate-type=rlib", "-o", "libx_b.rlib"],
    );
    build(
        &rustc,
        "usesx",
        "extern crate libx; fn main() { println!(\"lib says {}\", libx::f()); }\n",
        &["--extern", "libx=libx_b.rlib"],
    );
    let out = Command::new(dir.join("usesx")).output().unwrap();
    assert!(out.status.success(), "running usesx failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "lib says 2\n");

    // A binary bound through the `extern crate` scan (the
    // recipe passes no `--extern`) keeps the library
    // version its build bound: rebuilding the library at
    // the same output path afterwards does not change
    // what the earlier binary runs.
    build(
        &rustc,
        "scanlib",
        "pub fn f() -> u32 { 1 }\n",
        &["--crate-type=rlib"],
    );
    build(
        &rustc,
        "usesscan",
        "extern crate scanlib; fn main() { println!(\"lib says {}\", scanlib::f()); }\n",
        &[],
    );
    build(
        &rustc,
        "scanlib",
        "pub fn f() -> u32 { 2 }\n",
        &["--crate-type=rlib"],
    );
    let out = Command::new(dir.join("usesscan")).output().unwrap();
    assert!(out.status.success(), "running usesscan failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "lib says 1\n");

    // The same through a source rewrite with no rebuild:
    // the scan-bound pin is the tree the binary's build
    // converted, not the file as it later stands.
    build(
        &rustc,
        "rewlib",
        "pub fn f() -> u32 { 1 }\n",
        &["--crate-type=rlib"],
    );
    build(
        &rustc,
        "usesrew",
        "extern crate rewlib; fn main() { println!(\"lib says {}\", rewlib::f()); }\n",
        &[],
    );
    std::fs::write("rewlib.rs", "pub fn f() -> u32 { 2 }\n").unwrap();
    let out = Command::new(dir.join("usesrew")).output().unwrap();
    assert!(out.status.success(), "running usesrew failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "lib says 1\n");

    // A built binary denotes its whole source tree, not
    // just the crate root: rewriting the root AND its
    // module file after the build changes nothing the
    // earlier binary runs.
    let mtree = dir.join("mtree");
    std::fs::create_dir_all(&mtree).unwrap();
    std::fs::write(
        mtree.join("modprobe.rs"),
        "mod helper; fn main() { println!(\"value {}\", helper::v()); }\n",
    )
    .unwrap();
    std::fs::write(mtree.join("helper.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(&mtree)
        .arg(mtree.join("modprobe.rs"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "modprobe build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        mtree.join("modprobe.rs"),
        "mod helper; fn main() { println!(\"value {} newroot\", helper::v()); }\n",
    )
    .unwrap();
    std::fs::write(mtree.join("helper.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
    let out = Command::new(mtree.join("modprobe")).output().unwrap();
    assert!(out.status.success(), "running modprobe failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "value 1\n");

    // Modifying only the module file leaves the root's
    // bytes untouched, and still must not change what
    // the earlier binary runs: the snapshot compares
    // the whole tree, not the root alone.
    let htree = dir.join("htree");
    std::fs::create_dir_all(&htree).unwrap();
    std::fs::write(
        htree.join("modprobe.rs"),
        "mod helper; fn main() { println!(\"value {}\", helper::v()); }\n",
    )
    .unwrap();
    std::fs::write(htree.join("helper.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(&htree)
        .arg(htree.join("modprobe.rs"))
        .output()
        .unwrap();
    assert!(out.status.success(), "htree modprobe build failed");
    std::fs::write(htree.join("helper.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
    let out = Command::new(htree.join("modprobe")).output().unwrap();
    assert!(out.status.success(), "running htree modprobe failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "value 1\n");

    // An `include!` input is part of the tree too: the
    // root that only includes its `main` builds a binary,
    // and modifying only the included file afterwards
    // does not change what it runs.
    let itree = dir.join("itree");
    std::fs::create_dir_all(&itree).unwrap();
    std::fs::write(itree.join("incprobe.rs"), "include!(\"part.rs\");\n").unwrap();
    std::fs::write(
        itree.join("part.rs"),
        "fn main() { println!(\"part 1\"); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(&itree)
        .arg(itree.join("incprobe.rs"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "incprobe build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        itree.join("part.rs"),
        "fn main() { println!(\"part 2\"); }\n",
    )
    .unwrap();
    let out = Command::new(itree.join("incprobe")).output().unwrap();
    assert!(out.status.success(), "running incprobe failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "part 1\n");

    // Deleting the whole tree after the build does not
    // orphan the binary: the snapshot holds every file.
    let dtree = dir.join("dtree");
    std::fs::create_dir_all(&dtree).unwrap();
    std::fs::write(
        dtree.join("modprobe.rs"),
        "mod helper; fn main() { println!(\"value {}\", helper::v()); }\n",
    )
    .unwrap();
    std::fs::write(dtree.join("helper.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(&dtree)
        .arg(dtree.join("modprobe.rs"))
        .output()
        .unwrap();
    assert!(out.status.success(), "dtree modprobe build failed");
    std::fs::remove_file(dtree.join("modprobe.rs")).unwrap();
    std::fs::remove_file(dtree.join("helper.rs")).unwrap();
    let out = Command::new(dtree.join("modprobe")).output().unwrap();
    assert!(out.status.success(), "running dtree modprobe failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "value 1\n");

    // A library's tree rides its pin the same way:
    // modifying only the library's module file after the
    // binary was built, or deleting the library's tree,
    // does not change what the binary runs.
    let tlib = dir.join("tlib");
    std::fs::create_dir_all(&tlib).unwrap();
    std::fs::write(
        tlib.join("treelib.rs"),
        "mod helper; pub fn f() -> u32 { helper::v() }\n",
    )
    .unwrap();
    std::fs::write(tlib.join("helper.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=rlib")
        .arg("--out-dir")
        .arg(&tlib)
        .arg(tlib.join("treelib.rs"))
        .output()
        .unwrap();
    assert!(out.status.success(), "treelib build failed");
    std::fs::write(
        tlib.join("uses.rs"),
        "extern crate treelib; fn main() { println!(\"lib says {}\", treelib::f()); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--extern")
        .arg(format!("treelib={}", tlib.join("libtreelib.rlib").display()))
        .arg("--out-dir")
        .arg(&tlib)
        .arg(tlib.join("uses.rs"))
        .output()
        .unwrap();
    assert!(out.status.success(), "tlib uses build failed");
    std::fs::write(tlib.join("helper.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
    let out = Command::new(tlib.join("uses")).output().unwrap();
    assert!(out.status.success(), "running tlib uses failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "lib says 1\n");
    std::fs::remove_file(tlib.join("treelib.rs")).unwrap();
    std::fs::remove_file(tlib.join("helper.rs")).unwrap();
    let out = Command::new(tlib.join("uses")).output().unwrap();
    assert!(out.status.success(), "running tlib uses after delete failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "lib says 1\n");

    // A bare program name invoked under a
    // command-specific `PATH` denotes the artifact that
    // search finds, not a namesake in the working
    // directory; the spelled name stays its argv[0].
    // Without the `PATH` entry the same bare name does
    // not resolve at all -- the working directory is not
    // searched.
    let pbin = dir.join("pbin");
    std::fs::create_dir_all(&pbin).unwrap();
    std::fs::write(
        pbin.join("pathprobe.rs"),
        "fn main() { println!(\"bin prog argv0={}\", std::env::args().next().unwrap()); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(&pbin)
        .arg(pbin.join("pathprobe.rs"))
        .output()
        .unwrap();
    assert!(out.status.success(), "pbin pathprobe build failed");
    build(
        &rustc,
        "pathprobe",
        "fn main() { println!(\"cwd prog\"); }\n",
        &[],
    );
    let out = Command::new("pathprobe")
        .env("PATH", &pbin)
        .output()
        .unwrap();
    assert!(out.status.success(), "running pathprobe via PATH failed");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "bin prog argv0=pathprobe\n"
    );
    assert!(Command::new("pathprobe").output().is_err());

    println!("artifact fidelity guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_built_binary_fidelity() {
    let dir = temp_dir("tool-artifact-fidelity");
    let src = fixture(&dir, "artifact_fidelity_guest.rs", ARTIFACT_FIDELITY_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "artifact fidelity guest ok\n", "stderr={stderr}");
}


const STATUS_RELAY_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write(
        "p.rs",
        "fn main() { println!(\"child out\"); eprintln!(\"child err\"); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("p.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    println!("before");
    let st = Command::new(dir.join("p")).status().unwrap();
    assert!(st.success(), "status failed");
    println!("after");
}"#;

const CURRENT_EXE_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write(
        "p.rs",
        "fn main() { println!(\"{}\", std::env::current_exe().unwrap().display()); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("p.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(dir.join("p")).output().unwrap();
    assert!(out.status.success(), "run failed");
    println!("exe: {}", String::from_utf8(out.stdout).unwrap().trim());
}"#;

#[test]
fn run_mode_tool_interception_built_binary_current_exe() {
    let dir = temp_dir("tool-artifact-current-exe");
    let src = fixture(&dir, "current_exe_guest.rs", CURRENT_EXE_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // The built program's `current_exe()` is its own
    // registered artifact path, not the driver subprocess's
    // executable that interprets it.
    assert_eq!(
        stdout,
        format!("exe: {}\n", dir.join("p").display()),
        "stderr={stderr}"
    );
}

#[test]
fn run_mode_tool_interception_status_relays_inherited_streams() {
    let dir = temp_dir("tool-status-relay");
    let src = fixture(&dir, "status_relay_guest.rs", STATUS_RELAY_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // `status()` inherits the child's streams: the built
    // program's lines stand in the guest's own streams,
    // in invocation order around the guest's prints.
    assert_eq!(stdout, "before\nchild out\nafter\n", "stderr={stderr}");
    assert_eq!(stderr, "child err\n", "stdout={stdout}");
}

const FILE_SNAPSHOT_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    let fbin = dir.join("fbin");
    std::fs::create_dir_all(&fbin).unwrap();
    std::fs::write(
        fbin.join("fprobe.rs"),
        "fn main() { println!(\"{}\", file!()); }\n",
    )
    .unwrap();
    std::fs::write(fbin.join("other.txt"), "one\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(&fbin)
        .arg(fbin.join("fprobe.rs"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(fbin.join("fprobe")).output().unwrap();
    assert!(out.status.success(), "first run failed");
    println!("first: {}", String::from_utf8(out.stdout).unwrap().trim());
    // Change a recorded file of the tree (not the root): the
    // next run converts from the snapshot.
    std::fs::write(fbin.join("other.txt"), "two\n").unwrap();
    let out = Command::new(fbin.join("fprobe")).output().unwrap();
    assert!(out.status.success(), "second run failed");
    println!("second: {}", String::from_utf8(out.stdout).unwrap().trim());
}"#;

#[test]
fn run_mode_tool_interception_snapshot_keeps_source_spellings() {
    let dir = temp_dir("tool-file-snapshot");
    let src = fixture(&dir, "file_snapshot_guest.rs", FILE_SNAPSHOT_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // The second run converts from the source snapshot
    // (the guest rewrote a file of the tree); its
    // `file!()` spelling stays the recorded source's.
    let probe = dir.join("fbin").join("fprobe.rs");
    assert_eq!(
        stdout,
        format!("first: {0}\nsecond: {0}\n", probe.display()),
        "stderr={stderr}"
    );
}

const CWD_SEPARATION_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write(
        "prog.rs",
        "extern crate dep; fn main() { println!(\"prog cwd {}\", std::env::current_dir().unwrap().display()); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--extern")
        .arg("dep=libs/libdep.rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("prog.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let other = dir.join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let out = Command::new(dir.join("prog"))
        .current_dir(&other)
        .output()
        .unwrap();
    assert!(out.status.success(), "run failed");
    println!("ran: {}", String::from_utf8(out.stdout).unwrap().trim());
}"#;

#[test]
fn run_mode_tool_interception_artifact_run_separates_directories() {
    let dir = temp_dir("tool-artifact-cwd");
    // A prebuilt dependency the run did not produce: a
    // real rlib from the pinned toolchain's own rustc,
    // which the guest names by a path relative to its
    // build directory.
    let libs = dir.join("libs");
    std::fs::create_dir_all(&libs).unwrap();
    let dep = fixture(&dir, "dep.rs", "pub fn f() -> u32 { 7 }\n");
    let rustc = Path::new(env!("SPARAGMOS_BUILD_SYSROOT"))
        .join("bin")
        .join("rustc");
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=rlib")
        .arg("--crate-name")
        .arg("dep")
        .arg("-o")
        .arg(libs.join("libdep.rlib"))
        .arg(&dep)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "dep build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let src = fixture(&dir, "cwd_guest.rs", CWD_SEPARATION_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // The run re-converts in the build's directory (the
    // relative `--extern` resolves there) and executes
    // in the directory the invocation requested.
    assert_eq!(
        stdout,
        format!("ran: prog cwd {}\n", dir.join("elsewhere").display()),
        "stderr={stderr}"
    );
}

const NEVER_BUILT_GUEST_SRC: &str = r#"
fn main() {
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    // The file exists and is executable, so the process
    // model's spawn gate passes; the run just never produced
    // it, so the interception cannot answer for it.
    let _out = std::process::Command::new(dir.join("never-built"))
        .output()
        .unwrap();
    println!("never-built guest unexpectedly ran the program");
}
"#;

#[test]
fn run_mode_tool_interception_unproduced_program_stays_unsupported() {
    let dir = temp_dir("tool-unproduced");
    let src = fixture(&dir, "never_built_guest.rs", NEVER_BUILT_GUEST_SRC);
    let fake = dir.join("never-built");
    std::fs::write(&fake, b"").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("is not an artifact this run produced"),
        "stderr={stderr}"
    );
}

const RELATIVE_CHILD_DIR_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::create_dir_all("sub").unwrap();
    std::fs::write("sub/prog.rs", "fn main() { println!(\"child five\"); }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg("sub")
        .arg("sub/prog.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new("./prog").current_dir("sub").output().unwrap();
    assert!(out.status.success(), "run failed");
    println!("got: {}", String::from_utf8(out.stdout).unwrap().trim());
}"#;

#[test]
fn run_mode_tool_interception_relative_child_dir_resolves_once() {
    let dir = temp_dir("tool-relative-child-dir");
    let src = fixture(
        &dir,
        "relative_child_dir_guest.rs",
        RELATIVE_CHILD_DIR_GUEST_SRC,
    );
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // The spawn resolution applies the child's directory
    // to the spelled `./prog` once: the artifact lookup
    // stands the resolved `sub/./prog` on the directory the
    // resolution ran in, not on the execution directory
    // (which would look under `sub/sub/`).
    assert_eq!(stdout, "got: child five\n", "stderr={stderr}");
}

const STDIO_NULL_GUEST_SRC: &str = r#"use std::process::{Command, Stdio};

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write(
        "p.rs",
        "fn main() { println!(\"child out\"); eprintln!(\"child err\"); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("p.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    println!("before");
    let st = Command::new(dir.join("p"))
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success());
    let st = Command::new(dir.join("p"))
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success());
    println!("after");
}"#;

#[test]
fn run_mode_tool_interception_status_honors_stdio_null() {
    let dir = temp_dir("tool-stdio-null");
    let src = fixture(&dir, "stdio_null_guest.rs", STDIO_NULL_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // Each `status()` call relays only the stream it
    // inherits: the stdout-nulled call contributes its
    // stderr line, the stderr-nulled call its stdout line,
    // and the nulled streams' bytes appear nowhere.
    assert_eq!(stdout, "before\nchild out\nafter\n", "stderr={stderr}");
    assert_eq!(stderr, "child err\n", "stdout={stdout}");
}

const STDIO_OUTPUT_GUEST_SRC: &str = r#"use std::process::{Command, Stdio};

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write(
        "p.rs",
        "fn main() { println!(\"child out\"); eprintln!(\"child err\"); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("p.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(dir.join("p"))
        .stdout(Stdio::inherit())
        .output()
        .unwrap();
    println!(
        "inherit collected stdout: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    println!(
        "inherit collected stderr: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(dir.join("p"))
        .stderr(Stdio::null())
        .output()
        .unwrap();
    println!(
        "null collected stdout: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    println!(
        "null collected stderr: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(dir.join("p"))
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    println!(
        "piped collected stdout: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}"#;

#[test]
fn run_mode_tool_interception_output_honors_stdio_overrides() {
    let dir = temp_dir("tool-stdio-output");
    let src = fixture(&dir, "stdio_output_guest.rs", STDIO_OUTPUT_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // Under `output()`, an inherited stream joins the
    // guest's own stream instead of the `Output`, a nulled
    // stream is neither collected nor shown, and an
    // explicit pipe collects as the default does.
    assert_eq!(
        stdout,
        "child out\n\
         inherit collected stdout: \"\"\n\
         inherit collected stderr: \"child err\\n\"\n\
         null collected stdout: \"child out\\n\"\n\
         null collected stderr: \"\"\n\
         piped collected stdout: \"child out\\n\"\n",
        "stderr={stderr}"
    );
    assert_eq!(stderr, "", "stdout={stdout}");
}

const NON_UTF8_ARG_GUEST_SRC: &str = r#"use std::os::unix::ffi::OsStringExt;
use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write(
        "p.rs",
        "use std::os::unix::ffi::OsStrExt; fn main() { let arg = std::env::args_os().nth(1).unwrap(); println!(\"child arg bytes: {:?}\", arg.as_bytes()); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("p.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let arg = std::ffi::OsString::from_vec(vec![b'a', 0xff, b'b']);
    let out = Command::new(dir.join("p")).arg(arg).output().unwrap();
    assert!(out.status.success(), "run failed");
    // The child observes the argument byte for byte.
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "child arg bytes: [97, 255, 98]\n"
    );
    println!("arg guest ran the program");
}"#;

#[test]
fn run_mode_tool_interception_non_utf8_argument_is_carried() {
    let dir = temp_dir("tool-non-utf8-arg");
    let src = fixture(&dir, "non_utf8_arg_guest.rs", NON_UTF8_ARG_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The argument's bytes are carried to the run unchanged
    // (in an arguments file, since they are not valid UTF-8),
    // and the child observes them byte for byte -- never a
    // lossy replacement. The guest itself asserts the bytes
    // the child prints; the run's success and the guest's
    // completion marker are what is observable here.
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "arg guest ran the program\n", "stderr={stderr}");
}

const ADDED_MODULE_CANDIDATE_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    let tree = dir.join("mtree");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(
        tree.join("modprobe.rs"),
        "mod helper; fn main() { println!(\"value {}\", helper::v()); }\n",
    )
    .unwrap();
    std::fs::write(tree.join("helper.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(&tree)
        .arg(tree.join("modprobe.rs"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Every recorded file stands unchanged, but a second
    // module candidate appears beside the one the build
    // resolved: the live tree no longer describes the
    // recorded conversion (a fresh conversion of it fails
    // with E0761), while the program the build produced
    // is unchanged.
    std::fs::create_dir_all(tree.join("helper")).unwrap();
    std::fs::write(
        tree.join("helper").join("mod.rs"),
        "pub fn v() -> u32 { 2 }\n",
    )
    .unwrap();
    let out = Command::new(tree.join("modprobe")).output().unwrap();
    assert!(out.status.success(), "run failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "value 1\n");
    println!("added module candidate guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_added_module_candidate_uses_snapshot() {
    let dir = temp_dir("tool-added-module-candidate");
    let src = fixture(
        &dir,
        "added_module_candidate_guest.rs",
        ADDED_MODULE_CANDIDATE_GUEST_SRC,
    );
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // The added `helper/mod.rs` ends the recorded tree's
    // intact reading, so the run converts the recorded
    // snapshot (which holds only `helper.rs`) and the
    // built program runs as built.
    assert_eq!(
        stdout, "added module candidate guest ok\n",
        "stderr={stderr}"
    );
}

const OVERSIZED_NEIGHBOUR_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    let tree = dir.join("bigtree");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(
        tree.join("bigprobe.rs"),
        "fn main() { println!(\"value {}\", 7); }\n",
    )
    .unwrap();
    // An unrelated file far past the snapshot byte budget
    // stands in the crate's directory. The build's snapshot
    // of the tree must leave it unread -- its size alone
    // ends the whole-tree reading, before any of its bytes
    // are allocated -- and the artifact must still run as
    // built.
    let blob = std::fs::File::create(tree.join("blob.bin")).unwrap();
    blob.set_len(128 << 20).unwrap();
    drop(blob);
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(&tree)
        .arg(tree.join("bigprobe.rs"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(tree.join("bigprobe")).output().unwrap();
    assert!(out.status.success(), "run failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "value 7\n");
    println!("oversized neighbour guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_oversized_neighbour_file_stays_unread() {
    let dir = temp_dir("tool-oversized-neighbour");
    let src = fixture(
        &dir,
        "oversized_neighbour_guest.rs",
        OVERSIZED_NEIGHBOUR_GUEST_SRC,
    );
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // The oversized neighbour ends the snapshot's
    // whole-tree reading on its size alone (the recorded
    // tree keeps the root alone), the intact reading still
    // holds for the recorded root, and the built program
    // runs as built.
    assert_eq!(stdout, "oversized neighbour guest ok\n", "stderr={stderr}");
}

const RENAMED_BINARY_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write("a.rs", "fn main() { println!(\"from a\"); }\n").unwrap();
    std::fs::write("b.rs", "fn main() { println!(\"from b\"); }\n").unwrap();
    for name in ["a", "b"] {
        let out = Command::new(&rustc)
            .arg("--edition=2021")
            .arg("--out-dir")
            .arg(".")
            .arg(format!("{name}.rs"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "build failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // Move b over a: the file at a's path is now b's file,
    // and executing the path must run b's program, as it
    // would natively.
    std::fs::rename(dir.join("b"), dir.join("a")).unwrap();
    let out = Command::new(dir.join("a")).output().unwrap();
    assert!(
        out.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    println!("ran a: {}", String::from_utf8(out.stdout).unwrap().trim());
}
"#;

#[test]
fn run_mode_tool_interception_renamed_binary_runs_the_replacement() {
    let dir = temp_dir("tool-renamed-binary");
    let src = fixture(&dir, "renamed_binary_guest.rs", RENAMED_BINARY_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver, "--guest-arg", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    // The registry follows the file's identity across the
    // rename: the path `a` now holds b's file, so the run
    // executes b's program, not the program originally
    // recorded under `a`.
    assert_eq!(stdout, "ran a: from b\n", "stderr={stderr}");
}

const ENV_FILE_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write("p.rs", "fn main() { println!(\"child ran\"); }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("p.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(dir.join("p")).output().unwrap();
    assert!(out.status.success(), "run failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "child ran\n");
    println!("env file guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_guest_env_file_is_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = temp_dir("tool-env-file");
    let src = fixture(&dir, "env_file_guest.rs", ENV_FILE_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let started = std::time::SystemTime::now();
    // The driver is spawned with its temporary directory
    // pointed at a watch directory of this test's own: the
    // shared temporary directory can hold millions of
    // entries on a busy host, and sweeping it can take
    // longer than the run itself, which would leave the
    // file unobserved even though it stood owner-only for
    // the whole run.
    let watch = dir.join("tmp-watch");
    std::fs::create_dir_all(&watch).unwrap();
    let mut child = Command::new(driver)
        .arg("run")
        .arg(&src)
        .arg("--tool-program")
        .arg(driver)
        .arg("--guest-arg")
        .arg(driver)
        .env("TMPDIR", &watch)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn sparagmos-driver");
    // The guest environment file stands in the driver's
    // temporary directory for the whole artifact run; watch
    // for it while the driver works and record the
    // permissions of every one created during this run.
    let mut seen: Vec<(String, u32)> = Vec::new();
    while child
        .try_wait()
        .expect("failed to poll the driver")
        .is_none()
    {
        if let Ok(entries) = std::fs::read_dir(&watch) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("sparagmos-artifact-env-") {
                    continue;
                }
                let Ok(md) = entry.metadata() else { continue };
                if md.modified().map(|m| m < started).unwrap_or(true) {
                    continue; // a leftover of an earlier run
                }
                let mode = md.permissions().mode() & 0o777;
                if !seen.contains(&(name.clone(), mode)) {
                    seen.push((name, mode));
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let out = child
        .wait_with_output()
        .expect("failed to read the driver's output");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "env file guest ok\n", "stderr={stderr}");
    assert!(
        !seen.is_empty(),
        "no guest environment file was observed during the run"
    );
    // The file holds the driver's whole environment,
    // credentials included: every one observed must be
    // owner-only.
    assert!(
        seen.iter().all(|(_, mode)| *mode == 0o600),
        "guest environment files were not owner-only: {seen:?}"
    );
}

const STDERR_FILE_GUEST_SRC: &str = r#"use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write(
        "p.rs",
        "fn main() { print!(\"child out\"); eprint!(\"child err\"); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg("p.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(dir.join("p")).output().unwrap();
    assert!(out.status.success(), "run failed");
    // The built program's streams arrive byte for byte:
    // its stderr in particular keeps its missing trailing
    // newline on the way through the stderr channel.
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "child out");
    assert_eq!(String::from_utf8(out.stderr).unwrap(), "child err");
    println!("stderr file guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_guest_stderr_file_is_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = temp_dir("tool-stderr-file");
    let src = fixture(&dir, "stderr_file_guest.rs", STDERR_FILE_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let started = std::time::SystemTime::now();
    // As in the environment-file test: watch a temporary
    // directory of this test's own (see there for why).
    let watch = dir.join("tmp-watch");
    std::fs::create_dir_all(&watch).unwrap();
    let mut child = Command::new(driver)
        .arg("run")
        .arg(&src)
        .arg("--tool-program")
        .arg(driver)
        .arg("--guest-arg")
        .arg(driver)
        .env("TMPDIR", &watch)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn sparagmos-driver");
    // The guest stderr channel stands in the driver's
    // temporary directory for the whole artifact run; watch
    // for it while the driver works and record the
    // permissions of every one created during this run.
    let mut seen: Vec<(String, u32)> = Vec::new();
    while child
        .try_wait()
        .expect("failed to poll the driver")
        .is_none()
    {
        if let Ok(entries) = std::fs::read_dir(&watch) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("sparagmos-artifact-stderr-") {
                    continue;
                }
                let Ok(md) = entry.metadata() else { continue };
                if md.modified().map(|m| m < started).unwrap_or(true) {
                    continue; // a leftover of an earlier run
                }
                let mode = md.permissions().mode() & 0o777;
                if !seen.contains(&(name.clone(), mode)) {
                    seen.push((name, mode));
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let out = child
        .wait_with_output()
        .expect("failed to read the driver's output");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "stderr file guest ok\n", "stderr={stderr}");
    assert!(
        !seen.is_empty(),
        "no guest stderr channel was observed during the run"
    );
    // The channel carries the guest's stderr -- the
    // recipe's diagnostics and any secrets among them:
    // every one observed must be owner-only.
    assert!(
        seen.iter().all(|(_, mode)| *mode == 0o600),
        "guest stderr channels were not owner-only: {seen:?}"
    );
}

#[test]
fn run_mode_tool_interception_snapshot_tree_is_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = temp_dir("tool-snapshot-privacy");
    let src = fixture(
        &dir,
        "snapshot_privacy_guest.rs",
        ADDED_MODULE_CANDIDATE_GUEST_SRC,
    );
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let started = std::time::SystemTime::now();
    let mut child = Command::new(driver)
        .arg("run")
        .arg(&src)
        .arg("--tool-program")
        .arg(driver)
        .arg("--guest-arg")
        .arg(driver)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn sparagmos-driver");
    // The guest's added module candidate ends the recorded
    // tree's intact reading, so the artifact run converts a
    // materialised snapshot of the recorded tree under the
    // shared temporary directory. The snapshot copies every
    // recorded neighbouring file verbatim -- a private file
    // beside the crate root among them -- so the whole
    // materialised tree must stand owner-only. It outlives
    // the driver, so sweep for it while the driver works
    // and once more after it exits.
    let sweep = |seen: &mut Vec<(String, u32, bool)>| {
        let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("sparagmos-artifact-sources-") {
                continue;
            }
            let Ok(md) = entry.metadata() else { continue };
            if md.modified().map(|m| m < started).unwrap_or(true) {
                continue; // a leftover of an earlier run
            }
            let mut stack = vec![entry.path()];
            while let Some(p) = stack.pop() {
                let Ok(md) = std::fs::metadata(&p) else {
                    continue;
                };
                let item = (
                    p.to_string_lossy().into_owned(),
                    md.permissions().mode() & 0o777,
                    md.is_dir(),
                );
                if !seen.contains(&item) {
                    seen.push(item);
                }
                if md.is_dir() {
                    if let Ok(entries) = std::fs::read_dir(&p) {
                        stack.extend(entries.flatten().map(|e| e.path()));
                    }
                }
            }
        }
    };
    let mut seen: Vec<(String, u32, bool)> = Vec::new();
    while child
        .try_wait()
        .expect("failed to poll the driver")
        .is_none()
    {
        sweep(&mut seen);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let out = child
        .wait_with_output()
        .expect("failed to read the driver's output");
    sweep(&mut seen);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        stdout, "added module candidate guest ok\n",
        "stderr={stderr}"
    );
    assert!(
        seen.iter().any(|(_, _, is_dir)| *is_dir) && seen.iter().any(|(_, _, is_dir)| !*is_dir),
        "no materialised snapshot tree was observed during the run: {seen:?}"
    );
    assert!(
        seen.iter()
            .all(|(_, mode, is_dir)| *mode == if *is_dir { 0o700 } else { 0o600 }),
        "materialised snapshot entries were not owner-only: {seen:?}"
    );
}

const TEST_CRATE_GUEST_SRC: &str = r##"
use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // A `--test` build of a root with no `main` (the
    // harness supplies it): the primary artifact is the
    // test binary named after the crate, not a library.
    std::fs::write(
        "t.rs",
        "#[test]\nfn a() { assert_eq!(1 + 1, 2); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--test")
        .arg("--out-dir")
        .arg(".")
        .arg("t.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "test compile failed");
    assert!(std::path::Path::new("t").exists(), "test binary artifact missing");
    assert!(
        !std::path::Path::new("libt.rlib").exists(),
        "test build recorded a library"
    );

    // The recorded binary runs through the artifact seam:
    // libtest's own main drives the one test.
    let out = Command::new("./t").output().unwrap();
    assert!(out.status.success(), "test binary run failed");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("test result: ok"),
        "libtest summary missing: {text}"
    );
    assert!(text.contains("1 passed"), "pass count missing: {text}");

    println!("test crate guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_test_crate_binary() {
    let dir = temp_dir("tool-test-crate");
    let src = fixture(&dir, "test_crate_guest.rs", TEST_CRATE_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "test crate guest ok\n", "stderr={stderr}");
}

const ARTIFACT_NAMING_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // A crate name declared in the source and a glued
    // `-Cextra-filename` suffix: the artifact file carries
    // both (libdependency2.rlib, not a file named after the
    // source), and a consumer naming that file resolves it.
    std::fs::write(
        "dep.rs",
        "#![crate_name = \"dependency\"]\n#![crate_type = \"rlib\"]\npub fn f() -> u32 { 5 }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "dep.rs", "-Cextra-filename=2"]);
    assert!(
        out.status.success(),
        "dep build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        std::path::Path::new("libdependency2.rlib").exists(),
        "declared-name artifact missing"
    );
    std::fs::write(
        "use_dep.rs",
        "extern crate dependency; fn main() { assert_eq!(dependency::f(), 5); }\n",
    )
    .unwrap();
    let out = compile(
        &rustc,
        &["--edition=2021", "use_dep.rs", "--extern", "dependency=libdependency2.rlib"],
    );
    assert!(
        out.status.success(),
        "declared-name consumer failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A crate type declared in the source: the artifact is
    // the dylib file a real rustc writes for it.
    std::fs::write(
        "dy.rs",
        "#![crate_type = \"dylib\"]\npub fn g() -> u32 { 6 }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "dy.rs"]);
    assert!(
        out.status.success(),
        "dylib build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        std::path::Path::new("libdy.so").exists(),
        "declared dylib artifact missing"
    );

    // A metadata-only build writes only the .rmeta (no rlib
    // beside it), and the recorded artifact still binds a
    // consumer -- under the build's own crate type, not an
    // `rmeta` pseudo-type the session would reject.
    std::fs::write("meta.rs", "pub fn h() -> u32 { 7 }\n").unwrap();
    let out = compile(
        &rustc,
        &["--edition=2021", "meta.rs", "--crate-type", "lib", "--emit", "metadata"],
    );
    assert!(
        out.status.success(),
        "metadata build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        std::path::Path::new("libmeta.rmeta").exists(),
        "rmeta artifact missing"
    );
    assert!(
        !std::path::Path::new("libmeta.rlib").exists(),
        "metadata build left an rlib"
    );
    std::fs::write(
        "use_meta.rs",
        "extern crate meta; fn main() { assert_eq!(meta::h(), 7); }\n",
    )
    .unwrap();
    let out = compile(
        &rustc,
        &["--edition=2021", "use_meta.rs", "--extern", "meta=libmeta.rmeta"],
    );
    assert!(
        out.status.success(),
        "metadata consumer failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // An explicit `--extern` is the binding for its name:
    // a source file (or a missing path) named as the extern
    // fails on its own, even though a library of that name
    // was built earlier in the run.
    std::fs::write("bar.rs", "pub fn b() -> u32 { 8 }\n").unwrap();
    let out = compile(&rustc, &["--edition=2021", "bar.rs", "--crate-type", "rlib"]);
    assert!(out.status.success(), "bar build failed");
    std::fs::write(
        "foo.rs",
        "extern crate bar; fn main() { bar::b(); }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "foo.rs", "--extern", "bar=foo.rs"]);
    assert!(!out.status.success(), "source-file extern unexpectedly bound");
    let out = compile(&rustc, &["--edition=2021", "foo.rs", "--extern", "bar=no-exist"]);
    assert!(!out.status.success(), "missing extern unexpectedly bound");

    // A chain bound by `extern crate` scanning alone: the
    // middle crate's build named no `--extern`, so the final
    // conversion only finds the leaf if a binding carries
    // the dependencies its own build recorded.
    std::fs::write("leaf.rs", "pub fn l() -> u32 { 9 }\n").unwrap();
    let out = compile(&rustc, &["--edition=2021", "leaf.rs", "--crate-type", "rlib"]);
    assert!(out.status.success(), "leaf build failed");
    std::fs::write(
        "mid.rs",
        "extern crate leaf; pub fn m() -> u32 { leaf::l() }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "mid.rs", "--crate-type", "rlib"]);
    assert!(
        out.status.success(),
        "mid build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        "top.rs",
        "extern crate mid; fn main() { assert_eq!(mid::m(), 9); }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "top.rs"]);
    assert!(
        out.status.success(),
        "top build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A crate built with `-Zforce-unstable-if-unmarked`
    // keeps that stability marking when a later invocation
    // binds the artifact: the consumer meets the
    // rustc_private gate the real artifact raises.
    std::fs::write("unstable.rs", "pub fn u() {}\n").unwrap();
    let out = compile(
        &rustc,
        &[
            "--edition=2021",
            "unstable.rs",
            "-Zforce-unstable-if-unmarked",
            "--crate-type",
            "rlib",
        ],
    );
    assert!(
        out.status.success(),
        "unstable build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write("gated.rs", "extern crate alloc; fn main() {}\n").unwrap();
    let out = compile(
        &rustc,
        &["--edition=2021", "gated.rs", "--extern", "alloc=libunstable.rlib"],
    );
    assert!(
        !out.status.success(),
        "force-unstable consumer unexpectedly bound"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("rustc_private"),
        "rustc_private diagnostic missing: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    println!("artifact naming guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_artifact_naming_and_binding() {
    let dir = temp_dir("tool-artifact-naming");
    let src = fixture(&dir, "artifact_naming_guest.rs", ARTIFACT_NAMING_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "artifact naming guest ok\n", "stderr={stderr}");
}

const OUTPUT_NAMING_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn exists(path: &str) -> bool {
    std::path::Path::new(path).exists()
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    std::fs::write("foo.rs", "pub fn f() -> u32 { 3 }\n").unwrap();

    // Every `--emit` kind lands at its explicitly named
    // path, including the kinds the interception used to
    // drop on the floor (llvm-bc, obj) and a `link` emit
    // naming its own file.
    std::fs::create_dir("emit").unwrap();
    for (kind, file) in [
        ("asm", "emit/libfoo.s"),
        ("llvm-bc", "emit/libfoo.bc"),
        ("llvm-ir", "emit/libfoo.ll"),
        ("obj", "emit/libfoo.o"),
        ("metadata", "emit/libfoo.rmeta"),
        ("link", "emit/libfoo.rlib"),
        ("dep-info", "emit/libfoo.d"),
        ("mir", "emit/libfoo.mir"),
    ] {
        let out = compile(
            &rustc,
            &["--edition=2021", "foo.rs", "--crate-type", "lib", &format!("--emit={kind}={file}")],
        );
        assert!(
            out.status.success(),
            "emit {kind} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(exists(file), "emit {kind} did not write {file}");
    }

    // With `-o` and several emits, the emit files are named
    // from the `-o` stem, not the crate name.
    let out = compile(
        &rustc,
        &["--edition=2021", "foo.rs", "--crate-type", "lib", "--emit", "asm,llvm-ir", "-o", "out"],
    );
    assert!(out.status.success(), "multi-emit -o failed");
    assert!(exists("out.ll"), "-o stem llvm-ir missing");
    assert!(exists("out.s"), "-o stem asm missing");
    assert!(!exists("foo.ll"), "crate-named llvm-ir written beside -o stem files");
    let out = compile(
        &rustc,
        &["--edition=2021", "foo.rs", "--crate-type", "lib", "--emit", "asm,llvm-ir", "-o", "out2.ext"],
    );
    assert!(out.status.success(), "multi-emit -o.ext failed");
    assert!(exists("out2.ll"), "-o out2.ext llvm-ir missing");
    assert!(exists("out2.s"), "-o out2.ext asm missing");

    // With `-o` and exactly one output, the output is the
    // `-o` file itself, whatever its kind.
    let out = compile(
        &rustc,
        &["--edition=2021", "foo.rs", "--crate-type", "lib", "--emit", "asm", "-o", "single"],
    );
    assert!(out.status.success(), "single-emit -o failed");
    assert!(exists("single"), "single-output -o file missing");
    let out = compile(
        &rustc,
        &["--edition=2021", "foo.rs", "--crate-type", "lib", "--emit", "dep-info", "-o", "custom"],
    );
    assert!(out.status.success(), "single dep-info -o failed");
    assert!(exists("custom"), "dep-info did not land at the -o path");
    assert!(!exists("foo.d"), "dep-info written at the default name beside the -o file");

    // `-C extra-filename` suffixes the emit files too.
    let out = compile(
        &rustc,
        &["--edition=2021", "foo.rs", "--crate-type", "lib", "-Cextra-filename=-abcd", "--emit", "llvm-ir,asm"],
    );
    assert!(out.status.success(), "extra-filename emits failed");
    assert!(exists("foo-abcd.ll"), "extra-filename llvm-ir missing");
    assert!(exists("foo-abcd.s"), "extra-filename asm missing");

    // A source declaring several crate types builds one
    // artifact per declared type.
    std::fs::write(
        "two.rs",
        "#![crate_type = \"rlib\"]\n#![crate_type = \"dylib\"]\npub fn g() -> u32 { 4 }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "two.rs"]);
    assert!(out.status.success(), "multi-declared-type build failed");
    assert!(exists("libtwo.rlib"), "declared rlib artifact missing");
    assert!(exists("libtwo.so"), "declared dylib artifact missing");

    // One `--crate-type` flag carrying a comma list builds
    // one artifact per listed type.
    std::fs::write("three.rs", "pub fn h() -> u32 { 5 }\n").unwrap();
    let out = compile(
        &rustc,
        &["--edition=2021", "three.rs", "--crate-type", "rlib,dylib,staticlib"],
    );
    assert!(out.status.success(), "comma crate-type build failed");
    assert!(exists("libthree.rlib"), "comma-list rlib artifact missing");
    assert!(exists("libthree.so"), "comma-list dylib artifact missing");
    assert!(exists("libthree.a"), "comma-list staticlib artifact missing");

    // A binary is named after the input file's stem
    // verbatim (hyphens kept) when the crate name came from
    // that stem; the library form uses the underscored
    // crate name.
    std::fs::write("foo-bar.rs", "fn main() {}\n").unwrap();
    let out = compile(&rustc, &["--edition=2021", "foo-bar.rs", "--crate-type", "bin"]);
    assert!(out.status.success(), "hyphen bin build failed");
    assert!(exists("foo-bar"), "hyphenated binary missing");
    let out = compile(&rustc, &["--edition=2021", "foo-bar.rs", "--crate-type", "lib"]);
    assert!(out.status.success(), "hyphen lib build failed");
    assert!(exists("libfoo_bar.rlib"), "underscored rlib missing");

    println!("output naming guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_output_naming() {
    let dir = temp_dir("tool-output-naming");
    let src = fixture(&dir, "output_naming_guest.rs", OUTPUT_NAMING_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "output naming guest ok\n", "stderr={stderr}");
}

const DEP_INFO_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    // The harness passes the tool program's path as the first
    // guest argument; every compile request below is answered
    // by the driver's tool interception.
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // A type error lies past the dep-info phase boundary: the
    // real compiler answers a dep-info-only invocation on
    // this source with success and a `.d` file, and the type
    // error is never even computed, so it cannot appear on
    // stderr either.
    std::fs::write("erroneous.rs", "fn main() {\n    let a: u8 = \"a\";\n}\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--emit=dep-info")
        .arg("erroneous.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "dep-info-only on a type-error source failed");
    assert!(std::path::Path::new("erroneous.d").exists(), "dep-info file missing");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!stderr.contains("E0308"), "type error leaked into dep-info stderr: {stderr}");

    // A borrow error is past the boundary too.
    std::fs::write("borrowerr.rs", "fn main() {\n    let v = vec![1, 2, 3];\n    let r = &v;\n    let w = v;\n    let _ = (r, w);\n}\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--emit=dep-info")
        .arg("borrowerr.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "dep-info-only on a borrow-error source failed");

    // A parse error is at the boundary: it still fails, with
    // the diagnostics on stderr.
    std::fs::write("parsebad.rs", "fn main() {\n    let a: u8 = ;\n}\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--emit=dep-info")
        .arg("parsebad.rs")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "dep-info-only on a parse-error source succeeded");
    assert!(!out.stderr.is_empty(), "parse diagnostics missing");

    // An unresolved import is settled by resolution, before
    // the boundary: it still fails.
    std::fs::write("resolvebad.rs", "use totally_nonexistent_crate::Thing;\nfn main() {}\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--emit=dep-info")
        .arg("resolvebad.rs")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "dep-info-only on an unresolved-import source succeeded");

    // Any further emit kind restores the full judgement: the
    // same type-error source fails with dep-info,link and
    // with metadata alone.
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--emit=dep-info,link")
        .arg("erroneous.rs")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "dep-info,link on a type-error source succeeded");
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--emit=metadata")
        .arg("erroneous.rs")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "metadata on a type-error source succeeded");

    println!("dep-info guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_dep_info_verdict() {
    let dir = temp_dir("tool-dep-info");
    let src = fixture(&dir, "dep_info_guest.rs", DEP_INFO_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "dep-info guest ok\n", "stderr={stderr}");
}

const DYLIB_EXISTENCE_GUEST_SRC: &str = r##"
use std::process::Command;

fn build(rustc: &str, name: &str, src: &str) {
    std::fs::write(format!("{name}.rs"), src).unwrap();
    let out = Command::new(rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg(format!("{name}.rs"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build of {name} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // A binary linked against a recorded dylib runs while
    // the library stands. Once the recipe removes the
    // library, the run is the loader's failure, as a
    // native execution reports it: a failure status and a
    // diagnostic naming the library that is gone.
    build(
        &rustc,
        "chainlib",
        "#![crate_type = \"dylib\"]\npub fn v() -> u32 { 7 }\n",
    );
    build(
        &rustc,
        "useslib",
        "extern crate chainlib; fn main() { println!(\"v={}\", chainlib::v()); }\n",
    );
    let out = Command::new(dir.join("useslib")).output().unwrap();
    assert!(out.status.success(), "first run of useslib failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "v=7\n");

    std::fs::remove_file("libchainlib.so").unwrap();
    let out = Command::new(dir.join("useslib")).output().unwrap();
    assert!(
        !out.status.success(),
        "run of useslib survived its library's removal"
    );
    assert_eq!(out.status.code(), Some(127));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("libchainlib.so"),
        "loader diagnostic does not name the library: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A statically linked dependency is not the loader's
    // concern: removing its rlib after the build changes
    // nothing a run can observe.
    build(&rustc, "staticlib", "#![crate_type = \"rlib\"]\npub fn w() -> u32 { 9 }\n");
    build(
        &rustc,
        "usesstatic",
        "extern crate staticlib; fn main() { println!(\"w={}\", staticlib::w()); }\n",
    );
    let out = Command::new(dir.join("usesstatic")).output().unwrap();
    assert!(out.status.success(), "first run of usesstatic failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "w=9\n");

    std::fs::remove_file("libstaticlib.rlib").unwrap();
    let out = Command::new(dir.join("usesstatic")).output().unwrap();
    assert!(
        out.status.success(),
        "run of usesstatic broke with its rlib removed"
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "w=9\n");

    println!("dylib existence guest ok");
}
"##;

const CONSUMED_FORM_GUEST_SRC: &str = r##"
use std::process::Command;

fn build(rustc: &str, name: &str, src: &str, extra: &[&str]) {
    std::fs::write(format!("{name}.rs"), src).unwrap();
    let out = Command::new(rustc)
        .arg("--edition=2021")
        .arg("--out-dir")
        .arg(".")
        .arg(format!("{name}.rs"))
        .args(extra)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "build of {name} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    let run = |prog: &str| Command::new(dir.join(prog)).output().unwrap();

    // One invocation produces both forms of the library:
    // a dylib and an rlib of the same crate, recorded
    // side by side.
    build(
        &rustc,
        "bothlib",
        "pub fn v() -> u32 { 11 }\n",
        &["--crate-type", "dylib", "--crate-type", "rlib"],
    );
    build(
        &rustc,
        "usesboth",
        "extern crate bothlib; fn main() { println!(\"v={}\", bothlib::v()); }\n",
        &[],
    );
    build(
        &rustc,
        "usesdyn",
        "extern crate bothlib; fn main() { println!(\"v={}\", bothlib::v()); }\n",
        &["-Cprefer-dynamic"],
    );

    let out = run("usesboth");
    assert!(out.status.success(), "first run of usesboth failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "v=11\n");
    let out = run("usesdyn");
    assert!(out.status.success(), "first run of usesdyn failed");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "v=11\n");

    std::fs::remove_file("libbothlib.so").unwrap();
    std::fs::remove_file("libbothlib.rlib").unwrap();

    // The plain build linked the rlib form: removing
    // both forms changes nothing its run can observe.
    let out = run("usesboth");
    assert!(
        out.status.success(),
        "run of usesboth broke with both forms removed"
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "v=11\n");

    // The prefer-dynamic build loads the dylib form: its
    // run is the loader's failure, naming the library.
    let out = run("usesdyn");
    assert!(
        !out.status.success(),
        "run of usesdyn survived its library's removal"
    );
    assert_eq!(out.status.code(), Some(127));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("libbothlib.so"),
        "loader diagnostic does not name the library: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    println!("consumed form guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_consumed_form_decides_loader_failure() {
    let dir = temp_dir("tool-consumed-form");
    let src = fixture(&dir, "consumed_form_guest.rs", CONSUMED_FORM_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "consumed form guest ok\n", "stderr={stderr}");
}

#[test]
fn run_mode_tool_interception_deleted_dylib_fails_the_run() {
    let dir = temp_dir("tool-dylib-existence");
    let src = fixture(&dir, "dylib_existence_guest.rs", DYLIB_EXISTENCE_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "dylib existence guest ok\n", "stderr={stderr}");
}

const SAME_STEM_GUEST_SRC: &str = r##"
use std::process::Command;

fn main() {
    // The harness passes the tool program's path as the first
    // guest argument; every compile request below is answered
    // by the driver's own conversion machinery.
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // Two versions of one crate name, `dependency`: v1's
    // `Marker` is a tuple struct, v2's is a unit struct.
    std::fs::write(
        "dependency-1.rs",
        "#![crate_name = \"dependency\"]\n#![crate_type = \"rlib\"]\npub struct Marker(pub u32);\n",
    )
    .unwrap();
    std::fs::write(
        "dependency-2.rs",
        "#![crate_name = \"dependency\"]\n#![crate_type = \"rlib\"]\npub struct Marker;\n",
    )
    .unwrap();
    // The re-export crate constructs v2's `Marker` as a unit
    // struct: it builds only against v2.
    std::fs::write(
        "dep-2-reexport.rs",
        "#![crate_name = \"foo\"]\n#![crate_type = \"rlib\"]\nextern crate dependency;\npub use dependency::Marker;\npub fn marker() -> Marker { Marker }\n",
    )
    .unwrap();
    // The consumer directly passes v1 and uses its tuple
    // constructor: it builds only if `dependency` binds the
    // directly passed v1, not the v2 reached transitively
    // through the re-export crate.
    std::fs::write(
        "consumer.rs",
        "extern crate dependency;\nextern crate dep_2_reexport;\nfn main() { let m = dependency::Marker(3); let _ = m.0; let _v = dep_2_reexport::marker(); }\n",
    )
    .unwrap();

    let out = Command::new(&rustc)
        .args(["--edition=2021", "--crate-type=rlib", "--out-dir", ".", "dependency-1.rs"])
        .output()
        .unwrap();
    assert!(out.status.success(), "dep1 failed: {}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(&rustc)
        .args(["--edition=2021", "--crate-type=rlib", "-Cextra-filename=2", "--out-dir", ".", "dependency-2.rs"])
        .output()
        .unwrap();
    assert!(out.status.success(), "dep2 failed: {}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(&rustc)
        .args(["--edition=2021", "--crate-type=rlib", "--extern", "dependency=libdependency2.rlib", "--out-dir", ".", "dep-2-reexport.rs"])
        .output()
        .unwrap();
    assert!(out.status.success(), "re-export failed: {}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(&rustc)
        .args(["--edition=2021", "--extern", "dependency=libdependency.rlib", "--extern", "dep_2_reexport=libfoo.rlib", "--out-dir", ".", "consumer.rs"])
        .output()
        .unwrap();
    assert!(out.status.success(), "consumer failed: {}", String::from_utf8_lossy(&out.stderr));

    println!("same-stem guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_binds_direct_extern_over_transitive_same_stem() {
    let dir = temp_dir("tool-same-stem");
    let src = fixture(&dir, "same_stem_guest.rs", SAME_STEM_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "same-stem guest ok\n", "stderr={stderr}");
}

const SYSROOT_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    let out = Command::new(&rustc)
        .arg("--print")
        .arg("sysroot")
        .output()
        .unwrap();
    assert!(out.status.success(), "print sysroot failed");
    let sysroot = String::from_utf8(out.stdout).unwrap();
    let sysroot = sysroot.trim().to_string();
    assert!(!sysroot.is_empty(), "print sysroot empty");

    std::fs::write("t.rs", "pub fn f() -> u32 { 7 }\n").unwrap();

    // Two-token spelling (the spelling run-make-support's
    // `.sysroot()` emits): the compilation resolves against
    // the named sysroot and succeeds; before, the value was
    // taken for a second input and the forwarded flag met
    // the conversion's own `--sysroot` as a duplicate
    // ("Option 'sysroot' given more than once").
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("--sysroot")
        .arg(&sysroot)
        .arg("t.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "two-token sysroot compile failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(std::path::Path::new("libt.rlib").exists(), "rlib artifact missing");

    // Glued spelling: the same override, one token.
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=rlib")
        .arg("--out-dir")
        .arg(".")
        .arg(format!("--sysroot={sysroot}"))
        .arg("t.rs")
        .output()
        .unwrap();
    assert!(out.status.success(), "glued sysroot compile failed: {}", String::from_utf8_lossy(&out.stderr));

    // A sysroot that does not resolve: the compilation
    // fails, as under real rustc (the shape recipes use to
    // check that resolution really reads the named sysroot).
    let out = Command::new(&rustc)
        .arg("--crate-type=rlib")
        .arg("--out-dir")
        .arg(".")
        .arg("--sysroot")
        .arg("./no_exists")
        .arg("t.rs")
        .output()
        .unwrap();
    assert!(!out.status.success(), "bogus sysroot compile unexpectedly succeeded");

    println!("sysroot guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_honours_sysroot_override() {
    let dir = temp_dir("tool-intercept-sysroot");
    let src = fixture(&dir, "sysroot_guest.rs", SYSROOT_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "sysroot guest ok\n", "stderr={stderr}");
}

// ------------------------------------------------------------------
// The no-input shapes (the help family, an unrecognized
// option, a valid option set with nothing to compile): the
// compiler answers all of them from its option parsing
// alone, and the interception answers them the same way --
// the informational ones from the conversion session, the
// failures with the compiler's own verdicts.

const NO_INPUT_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();

    // `--help` is answered with the compiler's help text.
    let help = Command::new(&rustc).arg("--help").output().unwrap();
    assert!(help.status.success(), "--help failed");
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("Usage: rustc"),
        "--help text missing"
    );

    // A bare invocation prints the same help text and
    // succeeds, exactly as the real compiler's does.
    let bare = Command::new(&rustc).output().unwrap();
    assert!(bare.status.success(), "bare invocation failed");
    assert_eq!(bare.stdout, help.stdout, "bare output differs from --help");

    // `-C help` lists the codegen options and succeeds.
    let chelp = Command::new(&rustc)
        .args(["-C", "help"])
        .output()
        .unwrap();
    assert!(chelp.status.success(), "-C help failed");
    assert!(
        String::from_utf8_lossy(&chelp.stdout).contains("codegen options"),
        "-C help text missing"
    );

    // An unrecognized option is the invocation's own
    // failure: exit code 1 and the compiler's diagnostic.
    let bad = Command::new(&rustc)
        .arg("--invalid-arg-foo")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1), "unrecognized option must fail");
    assert!(
        String::from_utf8_lossy(&bad.stderr)
            .contains("Unrecognized option: 'invalid-arg-foo'"),
        "unrecognized-option diagnostic missing: {}",
        String::from_utf8_lossy(&bad.stderr)
    );

    // A valid option set with no input file fails the way
    // the compiler fails it.
    let noinput = Command::new(&rustc)
        .args(["-C", "opt-level=2"])
        .output()
        .unwrap();
    assert_eq!(noinput.status.code(), Some(1), "no-input must fail");
    assert!(
        String::from_utf8_lossy(&noinput.stderr)
            .starts_with("error: no input filename given"),
        "no-input diagnostic missing: {}",
        String::from_utf8_lossy(&noinput.stderr)
    );

    println!("no-input guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_answers_no_input_invocations() {
    let dir = temp_dir("tool-intercept-no-input");
    let src = fixture(&dir, "no_input_guest.rs", NO_INPUT_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "no-input guest ok\n", "stderr={stderr}");
}

// ------------------------------------------------------------------
// The host's `uname`: answered by running the host's own
// program, the one fallback answer that is a host fact
// rather than a produced artifact.

const UNAME_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    let out = Command::new("uname").output().unwrap();
    assert!(out.status.success(), "uname failed");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Linux\n");
    println!("uname guest ok");
}
"#;

#[test]
#[cfg(target_os = "linux")]
fn run_mode_tool_interception_answers_uname_from_the_host() {
    let dir = temp_dir("tool-intercept-uname");
    let src = fixture(&dir, "uname_guest.rs", UNAME_GUEST_SRC);
    // A tool program is named, as the harness's runs name
    // one: the interception (and with it the artifact
    // fallback that answers `uname`) is installed only for
    // such a run.
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "uname guest ok\n", "stderr={stderr}");
}

// ------------------------------------------------------------------
// A named rustdoc program: the invocation is answered by
// running the real rustdoc program (its `main.rs` from the
// artifact tree) as a guest of a nested run. The test
// stands a tiny program in for rustdoc itself -- an empty
// artifact tree (the conversion never loads the unreferenced
// externs) and a `main.rs` that reports its arguments -- so
// what is exercised is the routing: the spawn reaches the
// rustdoc answer, and the nested program's output and exit
// state come back as the invocation's outcome.

const RUSTDOC_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    let rustdoc = std::env::args().nth(1).unwrap();
    let out = Command::new(&rustdoc)
        .arg("--check-me")
        .output()
        .unwrap();
    assert!(out.status.success(), "rustdoc invocation failed");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "tiny rustdoc: --check-me\n"
    );
    println!("rustdoc guest ok");
}
"#;

const TINY_RUSTDOC_MAIN_SRC: &str = r#"
fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    println!("tiny rustdoc: {arg}");
}
"#;

#[test]
fn run_mode_tool_interception_routes_rustdoc_programs() {
    let dir = temp_dir("tool-intercept-rustdoc");
    let tree = dir.join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(tree.join("librustdoc.rlib"), "").unwrap();
    std::fs::write(tree.join("librustc_driver.so"), "").unwrap();
    let main_rs = fixture(&dir, "tiny_rustdoc_main.rs", TINY_RUSTDOC_MAIN_SRC);
    let src = fixture(&dir, "rustdoc_guest.rs", RUSTDOC_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = Command::new(driver)
        .arg("run")
        .arg(&src)
        .arg("--edition")
        .arg("2021")
        .arg("--rustdoc-program")
        .arg(driver)
        .arg("--guest-arg")
        .arg(driver)
        .env("SPARAGMOS_RUSTDOC_ARTIFACTS", &tree)
        .env("SPARAGMOS_RUSTDOC_MAIN_RS", &main_rs)
        .output()
        .expect("failed to run sparagmos-driver");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "rustdoc guest ok\n", "stderr={stderr}");
}

#[test]
fn run_mode_tool_interception_rustdoc_without_a_tree_is_named() {
    let dir = temp_dir("tool-intercept-rustdoc-no-tree");
    let tree = dir.join("empty-tree");
    std::fs::create_dir_all(&tree).unwrap();
    let src = fixture(&dir, "rustdoc_guest.rs", RUSTDOC_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = Command::new(driver)
        .arg("run")
        .arg(&src)
        .arg("--edition")
        .arg("2021")
        .arg("--rustdoc-program")
        .arg(driver)
        .arg("--guest-arg")
        .arg(driver)
        .env("SPARAGMOS_RUSTDOC_ARTIFACTS", &tree)
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("rustdoc artifact tree unavailable"),
        "stderr={stderr}"
    );
}

const DUAL_FORM_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn exists(path: &str) -> bool {
    std::path::Path::new(path).exists()
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // A source declaring two crate types builds both
    // artifacts (the output plan's rule), and a consumer
    // naming the crate binds it once: the forms are one
    // dependency offered in several shapes, not several
    // candidates. Binding every form built the crate once
    // per form inside the consumer's conversion -- each
    // build taking the source's first linkable declared
    // type -- and the compilation refused the duplicates
    // with E0464 (the mixing-deps and
    // lto-linkage-used-attr recipes' regression).
    std::fs::write(
        "both.rs",
        "#![crate_type = \"rlib\"]\n#![crate_type = \"dylib\"]\npub static foo: isize = 4;\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "both.rs", "-Cprefer-dynamic"]);
    assert!(out.status.success(), "dual-form build failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(exists("libboth.rlib"), "rlib form missing");
    assert!(exists("libboth.so"), "dylib form missing");

    // A dylib consumer of the dual-form crate binds it
    // once (its own build records the binding the next
    // consumer's expansion replays).
    std::fs::write(
        "dylib.rs",
        "#![crate_type = \"dylib\"]\nextern crate both;\npub fn addr() -> usize { unsafe { std::mem::transmute(&both::foo) } }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "dylib.rs", "-Cprefer-dynamic"]);
    assert!(out.status.success(), "dylib consumer failed: {}", String::from_utf8_lossy(&out.stderr));

    // A binary consuming both crates binds each once,
    // and its recorded run replays the same bindings.
    std::fs::write(
        "prog.rs",
        "extern crate both;\nextern crate dylib;\nfn main() { assert_eq!(unsafe { std::mem::transmute::<&isize, usize>(&both::foo) }, dylib::addr()); }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "prog.rs"]);
    assert!(out.status.success(), "prog consumer failed: {}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(dir.join("prog")).output().unwrap();
    assert!(out.status.success(), "running prog failed");

    // The rlib + cdylib declaration pair binds the same
    // way (the lto-linkage-used-attr shape).
    std::fs::write(
        "lib.rs",
        "#![crate_type = \"rlib\"]\n#![crate_type = \"cdylib\"]\npub fn f() -> u32 { 9 }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "lib.rs"]);
    assert!(out.status.success(), "rlib+cdylib build failed: {}", String::from_utf8_lossy(&out.stderr));
    std::fs::write(
        "user.rs",
        "extern crate lib;\nfn main() { assert_eq!(lib::f(), 9); }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "user.rs"]);
    assert!(out.status.success(), "cdylib-pair consumer failed: {}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(dir.join("user")).output().unwrap();
    assert!(out.status.success(), "running user failed");

    // An explicit `--extern` naming one form's file binds
    // that form, as before.
    std::fs::write(
        "explicit.rs",
        "extern crate both;\nfn main() { assert_eq!(both::foo, 4); }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2021", "explicit.rs", "--extern", "both=libboth.so"]);
    assert!(out.status.success(), "explicit-form consumer failed: {}", String::from_utf8_lossy(&out.stderr));

    println!("dual form guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_dual_form_binding() {
    let dir = temp_dir("tool-dual-form");
    let src = fixture(&dir, "dual_form_guest.rs", DUAL_FORM_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "dual form guest ok\n", "stderr={stderr}");
}

const DESIGNATED_BINDING_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    std::fs::write(
        "my_lib.rs",
        "#![crate_type = \"lib\"]\npub fn value() -> u32 { 11 }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["-L", ".", "--crate-type", "rlib", "my_lib.rs"]);
    assert!(
        out.status.success(),
        "lib build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A 2018-path consumer: no `extern crate` item anywhere;
    // the crate is named only in a path. The explicit
    // `--extern` designation alone must put the designated
    // build in the compilation's extern prelude (without it
    // this fails with E0433).
    std::fs::write(
        "main.rs",
        "fn main() { assert_eq!(my_lib::value(), 11); }\n",
    )
    .unwrap();
    let out = compile(
        &rustc,
        &[
            "--edition=2021",
            "main.rs",
            "--extern",
            "my_lib=libmy_lib.rlib",
            "-L",
            ".",
        ],
    );
    assert!(
        out.status.success(),
        "designated consumer failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    println!("designated binding guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_designated_binding_binds_path_consumer() {
    let dir = temp_dir("tool-designated-binding");
    let src = fixture(&dir, "designated_binding_guest.rs", DESIGNATED_BINDING_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "designated binding guest ok\n", "stderr={stderr}");
}

const PATHLESS_EXTERN_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // One build standing in both linkable forms.
    std::fs::write("bar.rs", "pub fn value() -> u32 { 5 }\n").unwrap();
    let out = compile(
        &rustc,
        &["-L", ".", "bar.rs", "--crate-type", "rlib", "--crate-type", "dylib"],
    );
    assert!(
        out.status.success(),
        "bar build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    std::fs::write(
        "main.rs",
        "extern crate bar;\nfn main() { assert_eq!(bar::value(), 5); }\n",
    )
    .unwrap();

    // A pathless `--extern <name>`: the compiler resolves
    // the name against the search directories, exactly as a
    // native invocation does (forwarding the bare name to a
    // session with nothing to resolve it against fails with
    // E0786 on the placeholder).
    let out = compile(&rustc, &["--edition=2021", "main.rs", "--extern", "bar", "-L", "."]);
    assert!(
        out.status.success(),
        "pathless consumer failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // With `-Cprefer-dynamic` the dynamic form is the one
    // the resolution binds.
    let out = compile(
        &rustc,
        &["--edition=2021", "main.rs", "--extern", "bar", "-Cprefer-dynamic", "-L", "."],
    );
    assert!(
        out.status.success(),
        "pathless prefer-dynamic consumer failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A valued binding for the same name beats the pathless
    // form.
    let out = compile(
        &rustc,
        &[
            "--edition=2021",
            "main.rs",
            "--extern",
            "bar=libbar.rlib",
            "--extern",
            "bar",
            "-L",
            ".",
        ],
    );
    assert!(
        out.status.success(),
        "valued+pathless consumer failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    println!("pathless extern guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_pathless_extern_resolves() {
    let dir = temp_dir("tool-pathless-extern");
    let src = fixture(&dir, "pathless_extern_guest.rs", PATHLESS_EXTERN_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "pathless extern guest ok\n", "stderr={stderr}");
}

const SDYLIB_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    std::fs::write(
        "libr.rs",
        "#![feature(export_stable)]\n#![crate_type = \"sdylib\"]\n#[export_stable]\npub mod m {\n    #[repr(C)]\n    pub struct S { pub x: i32 }\n    pub extern \"C\" fn foo1(x: S) -> i32 { x.x }\n}\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2015", "-L", ".", "libr.rs"]);
    assert!(
        out.status.success(),
        "sdylib build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The build's library file carries the dynamic-library
    // name, not an rlib name.
    assert!(
        std::path::Path::new("liblibr.so").exists(),
        "sdylib library file missing"
    );

    // The consumer binds the crate through its interface,
    // as a native consumer does.
    std::fs::write(
        "app.rs",
        "extern crate libr;\nuse libr::m;\nfn main() { let _s = m::S { x: 3 }; let _f = m::foo1; }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2015", "-L", ".", "app.rs"]);
    assert!(
        out.status.success(),
        "sdylib consumer failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    println!("sdylib guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_sdylib_build_and_consumer() {
    let dir = temp_dir("tool-sdylib");
    let src = fixture(&dir, "sdylib_guest.rs", SDYLIB_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "sdylib guest ok\n", "stderr={stderr}");
}

const PRINT_WITH_DEP_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    std::fs::write(
        "bar.rs",
        "#[no_mangle] pub extern \"C\" fn my_bar_add(l: i32, r: i32) -> i32 { l + r }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["-L", ".", "bar.rs", "--crate-type", "rlib"]);
    assert!(
        out.status.success(),
        "bar build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // An informational invocation is still answered only
    // after its input's dependencies resolve: the `extern
    // crate` scan must bind the recorded build for these
    // invocations too (without it this fails with E0786 on
    // the placeholder).
    std::fs::write(
        "foo.rs",
        "extern crate bar;\n#[no_mangle] pub extern \"C\" fn my_foo_add(l: i32, r: i32) -> i32 { bar::my_bar_add(l, r) }\n",
    )
    .unwrap();
    let out = compile(
        &rustc,
        &["-L", ".", "foo.rs", "--crate-type", "staticlib", "--print", "native-static-libs"],
    );
    assert!(
        out.status.success(),
        "--print native-static-libs failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    std::fs::write(
        "main.rs",
        "extern crate bar;\nfn main() { assert_eq!(bar::my_bar_add(1, 2), 3); }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["-L", ".", "main.rs", "-Clto", "--print", "link-args"]);
    assert!(
        out.status.success(),
        "--print link-args failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    println!("print with dep guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_print_binds_scanned_dependencies() {
    let dir = temp_dir("tool-print-dep");
    let src = fixture(&dir, "print_with_dep_guest.rs", PRINT_WITH_DEP_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "print with dep guest ok\n", "stderr={stderr}");
}

const PRINT_LINK_ARGS_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn assert_ordered(text: &str, needles: &[&str]) {
    let mut at = 0;
    for needle in needles {
        match text[at..].find(needle) {
            Some(pos) => at += pos + needle.len(),
            None => panic!("missing or out-of-order {needle} in printed link args: {text}"),
        }
    }
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // The `-l` order of the invocation itself, CLI form
    // (tests/run-make/pass-linker-flags): the printed link
    // argument line names the libraries and the link-arg
    // entries in the order they were given, rendered for
    // the default (cc) flavor.
    std::fs::write("empty.rs", "fn main() {}\n").unwrap();
    let out = compile(
        &rustc,
        &[
            "empty.rs",
            "-Zunstable-options",
            "-lstatic=l1",
            "-llink-arg=a1",
            "-lstatic=l2",
            "-llink-arg=a2",
            "-ldylib=d1",
            "-llink-arg=a3",
            "--print",
            "link-args",
        ],
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_ordered(&text, &["-ll1", "-Wl,a1", "-ll2", "-Wl,a2", "-ld1", "-Wl,a3"]);

    // The same order from `#[link]` attributes in the
    // source (the same test's attribute variant).
    std::fs::write(
        "attribute.rs",
        "#![feature(link_arg_attribute)]

#[link(kind = \"static\", name = \"l1\")]\n#[link(kind = \"link-arg\", name = \"a1\")]\n#[link(kind = \"static\", name = \"l2\")]\n#[link(kind = \"link-arg\", name = \"a2\")]\n#[link(kind = \"dylib\", name = \"d1\")]\n#[link(kind = \"link-arg\", name = \"a3\")]\nextern \"C\" {}\nfn main() {}\n",
    )
    .unwrap();
    let out = compile(&rustc, &["attribute.rs", "--print", "link-args"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_ordered(&text, &["-ll1", "-Wl,a1", "-ll2", "-Wl,a2", "-ld1", "-Wl,a3"]);

    // A bare-linker flavor renders link-arg entries
    // verbatim, quoted (tests/run-make/pass-linker-flags-flavor).
    let out = compile(
        &rustc,
        &[
            "empty.rs",
            "-Zunstable-options",
            "-Clinker-flavor=ld",
            "-lstatic=l1",
            "-llink-arg=a1",
            "-lstatic=l2",
            "-llink-arg=a2",
            "-ldylib=d1",
            "-llink-arg=a3",
            "--print",
            "link-args",
        ],
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_ordered(&text, &["l1", "\"a1\"", "l2", "\"a2\"", "d1", "\"a3\""]);

    // A dependency's own `-l` entries, in its build's
    // order, reach the consumer's printed line
    // (tests/run-make/pass-linker-flags-from-dep).
    std::fs::write("native_dep_1.rs", "pub fn f1() {}\n").unwrap();
    std::fs::write("native_dep_2.rs", "pub fn f2() {}\n").unwrap();
    let out = compile(&rustc, &["native_dep_1.rs", "--crate-type", "staticlib"]);
    assert!(
        out.status.success(),
        "native_dep_1 build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = compile(&rustc, &["native_dep_2.rs", "--crate-type", "staticlib"]);
    assert!(
        out.status.success(),
        "native_dep_2 build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        "rust_dep_flag.rs",
        "extern \"C\" { pub fn foo(); }\npub fn f() { unsafe { foo() } }\n",
    )
    .unwrap();
    let out = compile(
        &rustc,
        &[
            "rust_dep_flag.rs",
            "-Zunstable-options",
            "-lstatic:-bundle=native_dep_1",
            "-llink-arg=some_flag",
            "-lstatic:-bundle=native_dep_2",
            "--crate-type",
            "lib",
        ],
    );
    assert!(
        out.status.success(),
        "rust_dep_flag build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write("main.rs", "fn main() { lib::f(); }\n").unwrap();
    let out = compile(
        &rustc,
        &[
            "main.rs",
            "--extern",
            "lib=librust_dep_flag.rlib",
            "--crate-type",
            "bin",
            "--print",
            "link-args",
        ],
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_ordered(&text, &["native_dep_1", "some_flag", "native_dep_2"]);

    println!("print link-args guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_print_link_args_content() {
    let dir = temp_dir("tool-print-link-args");
    let src = fixture(&dir, "print_link_args_guest.rs", PRINT_LINK_ARGS_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "print link-args guest ok\n", "stderr={stderr}");
}

const LINKER_MESSAGES_GUEST_SRC: &str = r##"
use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // run-make-support's linker helpers run a full compile+link
    // with `-Wlinker-messages` and `-Clink-arg=-Wl,-v` and read
    // the linker's own output back out of the compiler's stderr,
    // wrapped as `warning: linker std(out|err): ...`. The
    // invocation must therefore reach a real link stage: its
    // stderr carries the wrapper lines and the named output
    // binary stands and runs.
    std::fs::write(
        "hello.rs",
        "fn main() { println!(\"hello from linked\"); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .args([
            "hello.rs",
            "-Wlinker-messages",
            "-Clink-arg=-Wl,-v",
            "-o",
            "hello",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "linker-messages compile failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.contains("warning: linker std"),
        "no linker message wrapper in stderr: {stderr}"
    );
    let run = Command::new("./hello").output().unwrap();
    assert!(
        run.status.success(),
        "linked binary failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "hello from linked\n");

    println!("linker messages guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_linker_messages_run_the_link_stage() {
    let dir = temp_dir("tool-linker-messages");
    let src = fixture(&dir, "linker_messages_guest.rs", LINKER_MESSAGES_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "linker messages guest ok\n", "stderr={stderr}");
}

const LS_INSPECTION_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn compile_in(rustc: &str, dir: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn texts_differ(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return true;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return true;
        }
        i += 1;
    }
    false
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    std::fs::write(
        "foo.rs",
        "#![crate_type = \"rlib\"]\npub fn z() -> i32 { 3 }\n",
    )
    .unwrap();
    let out = compile(&rustc, &["-L", ".", "--emit", "link", "foo.rs"]);
    assert!(
        out.status.success(),
        "foo build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(std::path::Path::new("libfoo.rlib").exists(), "rlib missing");

    // The input of this invocation is the build's own
    // placeholder file: the inspection is answered from a
    // real rebuild of the recorded crate, on stdout.
    let out = compile(&rustc, &["-Zls=root", "libfoo.rlib"]);
    assert!(
        out.status.success(),
        "-Zls failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("name foo"), "listing lacks the crate name");
    assert!(text.contains("hash "), "listing lacks the crate hash");

    // The same build inspected twice reports the same listing.
    let out = compile(&rustc, &["-Zls=root", "libfoo.rlib"]);
    assert!(out.status.success());
    let text2 = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(!texts_differ(&text, &text2), "inspection is not deterministic");

    // A build that dropped the metadata crate hash reports a
    // different listing: the rebuild replays the producing
    // invocation's own arguments.
    let out = compile(
        &rustc,
        &["-L", ".", "--emit", "link", "foo.rs", "-Zmetadata-crate-hash=no"],
    );
    assert!(
        out.status.success(),
        "alt build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = compile(&rustc, &["-Zls=root", "libfoo.rlib"]);
    assert!(
        out.status.success(),
        "alt -Zls failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text3 = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(texts_differ(&text, &text3), "metadata-crate-hash=no listing did not move");

    println!("ls inspection guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_ls_inspection_on_built_artifact() {
    let dir = temp_dir("tool-ls-inspection");
    let src = fixture(&dir, "ls_inspection_guest.rs", LS_INSPECTION_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "ls inspection guest ok\n", "stderr={stderr}");
}

const OUTPUT_REFUSAL_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) -> std::process::Output {
    Command::new(rustc).args(args).output().unwrap()
}

fn stderr_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    std::fs::write("foo.rs", "fn main() {}\n").unwrap();

    // An output standing on the input file is refused, in
    // the compiler's words, and the input is left intact.
    let out = compile(&rustc, &["foo.rs", "-o", "foo.rs"]);
    assert_eq!(out.status.code(), Some(1), "output==input succeeded");
    let err = stderr_of(&out);
    assert!(
        err.contains("the input file \"foo.rs\" would be overwritten by the generated executable"),
        "overwrite wording missing: {err}"
    );
    assert_eq!(std::fs::read_to_string("foo.rs").unwrap(), "fn main() {}\n");

    // The same refusal for a library output and for an
    // explicit dep-info path naming the input.
    std::fs::write("lib.rs", "pub fn f() {}\n").unwrap();
    let out = compile(&rustc, &["lib.rs", "--crate-type=rlib", "-o", "lib.rs"]);
    assert_eq!(out.status.code(), Some(1), "rlib output==input succeeded");
    let out = compile(&rustc, &["foo.rs", "--emit=dep-info=foo.rs"]);
    assert_eq!(out.status.code(), Some(1), "dep-info path==input succeeded");
    assert!(
        stderr_of(&out).contains("would be overwritten"),
        "dep-info overwrite wording missing"
    );

    // An output standing on an existing directory is
    // refused the same way.
    std::fs::create_dir("foodir").unwrap();
    let out = compile(&rustc, &["foo.rs", "-o", "foodir"]);
    assert_eq!(out.status.code(), Some(1), "output==directory succeeded");
    let err = stderr_of(&out);
    assert!(
        err.contains("conflicts with the existing directory \"foodir\""),
        "directory-conflict wording missing: {err}"
    );

    // A dep-info invocation whose output directory chain
    // does not stand fails at the dep-info write, and the
    // chain is not created for it.
    let out = compile(
        &rustc,
        &["foo.rs", "--emit=dep-info", "--out-dir", "no/such/dir"],
    );
    assert_eq!(out.status.code(), Some(1), "dep-info into a missing chain succeeded");
    let err = stderr_of(&out);
    assert!(
        err.contains("error writing dependencies to `no/such/dir/foo.d`"),
        "dep-info wording missing: {err}"
    );
    assert!(!std::path::Path::new("no").exists(), "dep-info created its directory chain");

    // An `-o` into a directory that does not stand fails
    // the write; the directory is not created for it.
    let out = compile(&rustc, &["foo.rs", "-o", "missing/out"]);
    assert_eq!(out.status.code(), Some(1), "-o into a missing directory succeeded");
    let err = stderr_of(&out);
    assert!(
        err.contains("failed to write file missing/out"),
        "write-failure wording missing: {err}"
    );
    assert!(!std::path::Path::new("missing").exists(), "-o created its parent directory");

    // An sdylib build into a directory that does not stand
    // fails at its interface write.
    std::fs::write(
        "libr.rs",
        "#![feature(export_stable)]\n#![crate_type = \"sdylib\"]\n#[export_stable]\npub mod m {\n    #[repr(C)]\n    pub struct S { pub x: i32 }\n    pub extern \"C\" fn foo1(x: S) -> i32 { x.x }\n}\n",
    )
    .unwrap();
    let out = compile(&rustc, &["--edition=2015", "libr.rs", "-o", "gone/output"]);
    assert_eq!(out.status.code(), Some(1), "sdylib into a missing directory succeeded");
    let err = stderr_of(&out);
    assert!(
        err.contains("failed to write file gone/liboutput.rs"),
        "sdylib write-failure wording missing: {err}"
    );
    assert!(!std::path::Path::new("gone").exists(), "sdylib created its parent directory");

    // The standing-directory sdylib build produces both the
    // library and its interface file.
    std::fs::create_dir("present").unwrap();
    let out = compile(&rustc, &["--edition=2015", "libr.rs", "-o", "present/output"]);
    assert!(
        out.status.success(),
        "sdylib build failed: {}",
        stderr_of(&out)
    );
    assert!(std::path::Path::new("present/output").exists(), "sdylib library missing");
    assert!(
        std::path::Path::new("present/liboutput.rs").exists(),
        "sdylib interface file missing"
    );

    // Positive control: the output directory of a primary
    // output is created, a chain included, as the real
    // compiler creates it.
    let out = compile(&rustc, &["foo.rs", "--out-dir", "made/chain"]);
    assert!(
        out.status.success(),
        "out-dir chain build failed: {}",
        stderr_of(&out)
    );
    assert!(std::path::Path::new("made/chain/foo").exists(), "chained output missing");

    println!("output refusal guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_output_refusals() {
    let dir = temp_dir("tool-output-refusals");
    let src = fixture(&dir, "output_refusal_guest.rs", OUTPUT_REFUSAL_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "output refusal guest ok\n", "stderr={stderr}");
}

const EMIT_NAMING_GUEST_SRC: &str = r##"
use std::process::Command;

fn compile(rustc: &str, args: &[&str]) {
    let out = Command::new(rustc).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "compile failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn main() {
    // The harness passes the tool program's path as the first
    // guest argument; every compile request below is answered
    // by the driver's own conversion machinery (the tool
    // interception), never by a real child process.
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // Text emits are named from the output stem (the input
    // file's stem verbatim, hyphens kept), not from the
    // underscored crate name: the reference compiler writes
    // `foo-bar.s` for `foo-bar.rs`.
    std::fs::write("foo-bar.rs", "fn main() { println!(\"x\"); }\n").unwrap();
    compile(&rustc, &["--emit", "asm", "foo-bar.rs"]);
    assert!(std::path::Path::new("foo-bar.s").exists(), "asm emit missing under its stem name");
    assert!(!std::path::Path::new("foo_bar.s").exists(), "asm emit written under the crate name");

    // The library artifact keeps the crate-name spelling.
    compile(&rustc, &["--crate-type", "lib", "foo-bar.rs"]);
    assert!(std::path::Path::new("libfoo_bar.rlib").exists(), "rlib missing under the crate name");

    // Dep-info is named from the stem plus the build's
    // extra-filename suffix; the metadata emit beside it
    // keeps the lib-prefixed crate name with the same
    // suffix.
    std::fs::write("dash-separated.rs", "pub fn f() -> u32 { 1 }\n").unwrap();
    compile(
        &rustc,
        &[
            "--emit",
            "metadata,dep-info",
            "--crate-type",
            "lib",
            "-Cextra-filename=_something-extra",
            "dash-separated.rs",
        ],
    );
    assert!(
        std::path::Path::new("dash-separated_something-extra.d").exists(),
        "dep-info missing under stem + extra-filename"
    );
    assert!(
        std::path::Path::new("libdash_separated_something-extra.rmeta").exists(),
        "metadata missing under the crate name"
    );

    // A `-Zunpretty` run prints and stops: with the
    // `expanded` print the dep-info is still written (under
    // the stem name, naming the input); with the `normal`
    // print -- which runs right after parsing, before the
    // dep-info write -- it is not.
    std::fs::write("with-dep.rs", "fn main() {}\n").unwrap();
    compile(&rustc, &["--emit", "dep-info", "-Zunpretty=expanded", "with-dep.rs"]);
    assert!(std::path::Path::new("with-dep.d").exists(), "dep-info missing after the expanded print");
    let dep = std::fs::read_to_string("with-dep.d").unwrap();
    assert!(dep.contains("with-dep.rs"), "dep-info does not name the input");
    std::fs::remove_file("with-dep.d").unwrap();
    compile(&rustc, &["--emit", "dep-info", "-Zunpretty=normal", "with-dep.rs"]);
    assert!(!std::path::Path::new("with-dep.d").exists(), "dep-info written after the normal print");

    println!("emit naming guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_emit_naming() {
    let dir = temp_dir("tool-emit-naming");
    let src = fixture(&dir, "emit_naming_guest.rs", EMIT_NAMING_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "emit naming guest ok\n", "stderr={stderr}");
}

/// The guest of `run_mode_tool_interception_dep_info_contents`:
/// compilations whose dep-info the interception serves, each
/// checked against the file the real compiler writes for the
/// same invocation (verified byte for byte against the
/// reference compiler when this test was written).
const DEP_INFO_CONTENTS_GUEST_SRC: &str = r##"
use std::process::Command;

fn run(rustc: &str, args: &[&str], envs: &[(&str, &str)]) {
    let mut cmd = Command::new(rustc);
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "spawn {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn check(path: &str, expected: &str) {
    let actual = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
    assert_eq!(actual, expected, "dep-info content of {path}");
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();
    let rustc = rustc.as_str();

    // The checksum shape: a module file and an `include_bytes!`
    // target join the input, in load order, and every file
    // carries its blake3 checksum line.
    std::fs::write("lib.rs", "// lib\nmod foo;\nstatic BINARY_FILE: &[u8] = include_bytes!(\"binary_file\");\npub fn sum(a: i32, b: i32) -> i32 { a + b }\n").unwrap();
    std::fs::write("foo.rs", "pub fn subtract(a: i32, b: i32) -> i32 { a - b }\n").unwrap();
    std::fs::write("binary_file", [0xffu8, 0x00, 0x01, 0x61, 0x62, 0x63, 0x64]).unwrap();
    run(rustc, &["--edition=2021", "lib.rs", "-Zchecksum-hash-algorithm=blake3", "--emit", "dep-info"], &[]);
    check(
        "lib.d",
        "lib.d: lib.rs foo.rs binary_file\n\nlib.rs:\nfoo.rs:\nbinary_file:\n# checksum:blake3=9b0609d76eeeaffdad0ccd56e197f4775bdad01a645cb310596fd2212ea6ba84 file_len:119 lib.rs\n# checksum:blake3=2021652b62e4114825658b91fc0f6b5392897eeb2dc53910098163a6297fe60d file_len:49 foo.rs\n# checksum:blake3=60ede17b95bdeef65fc7ae106787b2fe922b0e66def228b6d74a09ecdf4d604d file_len:7 binary_file\n",
    );

    // The environment shape: the variables the expansion read
    // are appended, sorted on their escaped forms, the name
    // with a literal newline and backslash escaped.
    std::fs::write("envmain.rs", "fn main() {\n    env!(\"EXISTING_ENV\");\n    option_env!(\"EXISTING_OPT_ENV\");\n    option_env!(\"NONEXISTENT_OPT_ENV\");\n    option_env!(\"ESCAPE\\nESCAPE\\\\\");\n}\n").unwrap();
    run(rustc, &["--edition=2021", "--emit", "dep-info", "envmain.rs"], &[("EXISTING_ENV", "1"), ("EXISTING_OPT_ENV", "1")]);
    check(
        "envmain.d",
        "envmain.d: envmain.rs\n\nenvmain.rs:\n\n# env-dep:ESCAPE\\nESCAPE\\\\\n# env-dep:EXISTING_ENV=1\n# env-dep:EXISTING_OPT_ENV=1\n# env-dep:NONEXISTENT_OPT_ENV\n",
    );

    // The include shape: `include_str!`/`include_bytes!`
    // targets are dependencies in expansion order.
    std::fs::write("incmain.rs", "#[doc = include_str!(\"input.md\")]\npub struct SomeStruct;\n\npub fn main() {\n    const INPUT_TXT: &'static str = include_str!(\"input.txt\");\n    const INPUT_BIN: &'static [u8] = include_bytes!(\"input.bin\");\n    println!(\"{}\", INPUT_TXT);\n    println!(\"{:?}\", INPUT_BIN);\n}\n").unwrap();
    std::fs::write("input.txt", "hello\n").unwrap();
    std::fs::write("input.bin", [1u8, 2, 3]).unwrap();
    std::fs::write("input.md", "# doc\n").unwrap();
    run(rustc, &["--edition=2021", "--emit", "dep-info", "incmain.rs"], &[]);
    check(
        "incmain.d",
        "incmain.d: incmain.rs input.md input.txt input.bin\n\nincmain.rs:\ninput.md:\ninput.txt:\ninput.bin:\n",
    );

    // A metadata emit beside the dep-info: one rule per
    // output, the dep-info first, each in its spelled name.
    std::fs::write("dash-separated.rs", "pub struct Foo;\n").unwrap();
    run(rustc, &["--edition=2021", "--emit", "metadata,dep-info", "--crate-type", "lib", "dash-separated.rs", "-Cextra-filename=_something-extra"], &[]);
    check(
        "dash-separated_something-extra.d",
        "dash-separated_something-extra.d: dash-separated.rs\n\nlibdash_separated_something-extra.rmeta: dash-separated.rs\n\ndash-separated.rs:\n",
    );

    // A debugger visualizer file is a dependency.
    std::fs::write("vizmain.rs", "#![debugger_visualizer(gdb_script_file = \"my_gdb_script.py\")]\nfn main() {}\n").unwrap();
    std::fs::write("my_gdb_script.py", "# gdb\n").unwrap();
    run(rustc, &["--edition=2021", "--emit", "dep-info", "vizmain.rs"], &[]);
    check(
        "vizmain.d",
        "vizmain.d: vizmain.rs my_gdb_script.py\n\nvizmain.rs:\nmy_gdb_script.py:\n",
    );

    // A derive from a proc-macro auxiliary contributes no
    // file of its own: the dep-info names the input alone.
    std::fs::write("foo.rs", "#![crate_type = \"proc-macro\"]\n\nextern crate proc_macro;\n\nuse proc_macro::TokenStream;\n\n#[proc_macro_derive(A)]\npub fn derive(input: TokenStream) -> TokenStream {\n    let input = input.to_string();\n    assert!(input.contains(\"struct A;\"));\n    \"struct B;\".parse().unwrap()\n}\n").unwrap();
    std::fs::write("bar.rs", "#![no_std]\n#![crate_type = \"lib\"]\n\n#[macro_use]\nextern crate foo;\n\n#[derive(A)]\nstruct A;\n").unwrap();
    run(rustc, &["--edition=2021", "foo.rs"], &[]);
    run(rustc, &["--edition=2021", "--emit", "dep-info", "bar.rs"], &[]);
    check("bar.d", "bar.d: bar.rs\n\nbar.rs:\n");

    // A path a proc macro tracks is a dependency.
    std::fs::write("macro_def.rs", "#![feature(proc_macro_tracked_path)]\n#![crate_type = \"proc-macro\"]\n\nextern crate proc_macro;\nuse proc_macro::*;\n\n#[proc_macro]\npub fn access_tracked_paths(_: TokenStream) -> TokenStream {\n    tracked::path(\"emojis.txt\");\n    TokenStream::new()\n}\n").unwrap();
    std::fs::write("macro_use.rs", "#[macro_use]\nextern crate macro_def;\n\naccess_tracked_paths!();\n\nfn main() {}\n").unwrap();
    run(rustc, &["--edition=2021", "macro_def.rs"], &[]);
    run(rustc, &["--edition=2021", "--emit", "dep-info", "macro_use.rs"], &[]);
    check(
        "macro_use.d",
        "macro_use.d: macro_use.rs emojis.txt\n\nmacro_use.rs:\nemojis.txt:\n",
    );

    // The environment variables a proc macro tracks are
    // environment dependencies of the compilation it ran in.
    std::fs::write("envdef.rs", "#![feature(proc_macro_tracked_env)]\n#![crate_type = \"proc-macro\"]\n\nextern crate proc_macro;\nuse proc_macro::*;\n\n#[proc_macro]\npub fn access_env_vars(_: TokenStream) -> TokenStream {\n    let _ = tracked::env_var(\"EXISTING_PROC_MACRO_ENV\");\n    let _ = tracked::env_var(\"NONEXISTENT_PROC_MACEO_ENV\");\n    TokenStream::new()\n}\n").unwrap();
    std::fs::write("envuse.rs", "#[macro_use]\nextern crate envdef;\n\naccess_env_vars!();\n\nfn main() {}\n").unwrap();
    run(rustc, &["--edition=2021", "envdef.rs"], &[]);
    run(rustc, &["--edition=2021", "--emit", "dep-info", "envuse.rs"], &[("EXISTING_PROC_MACRO_ENV", "1")]);
    check(
        "envuse.d",
        "envuse.d: envuse.rs\n\nenvuse.rs:\n\n# env-dep:EXISTING_PROC_MACRO_ENV=1\n# env-dep:NONEXISTENT_PROC_MACEO_ENV\n",
    );

    println!("dep-info contents guest ok");
}
"##;

#[test]
fn run_mode_tool_interception_dep_info_contents() {
    let dir = temp_dir("tool-dep-info-contents");
    let src = fixture(&dir, "dep_info_contents_guest.rs", DEP_INFO_CONTENTS_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "dep-info contents guest ok\n", "stderr={stderr}");
}

const INSPECTOR_SRC: &str = r#"
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("fail") {
        eprintln!("inspector diagnostic");
        std::process::exit(3);
    }
    let bytes = std::fs::read(&args[1]).unwrap();
    let magic: String = bytes.iter().take(4).map(|b| format!("{b:02x}")).collect();
    println!("len={} magic={}", bytes.len(), magic);
}
"#;

/// Build the host-program fixture (a small native program
/// standing outside every guest tree) into `dir`, or
/// `None` when the `rustc` on PATH cannot build it (the
/// test is inert then, in the style of the real-ffi
/// fixture builders).
fn build_inspector(dir: &Path) -> Option<std::path::PathBuf> {
    let src = fixture(dir, "inspector.rs", INSPECTOR_SRC);
    let path = dir.join("inspector");
    let built = Command::new("rustc")
        .arg("--edition")
        .arg("2021")
        .arg("-o")
        .arg(&path)
        .arg(&src)
        .output()
        .ok()?;
    if !built.status.success() {
        return None;
    }
    Some(path)
}

const HOST_PROGRAM_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let inspector = std::env::args().nth(2).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // A dylib build's product stands as the real compiler's
    // own bytes (the inspected kinds are materialised), so
    // a host program the recipe runs over it reports on the
    // real file: the inspector is a program of the host,
    // standing outside the run's world, and its answer is
    // a function of those bytes.
    std::fs::write("lib.rs", "pub fn f() -> u32 { 7 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=dylib")
        .arg("lib.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "dylib build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(&inspector).arg("liblib.so").output().unwrap();
    assert!(
        out.status.success(),
        "inspector over the dylib failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("magic=7f454c46"),
        "inspector did not see the ELF bytes: {text}"
    );
    assert!(
        !text.contains("len=0 "),
        "inspector saw an empty file: {text}"
    );

    // An operand that is no artifact at all does not gate
    // the run, and a failing host program's outcome is
    // relayed verbatim.
    std::fs::write("note.txt", "hello\n").unwrap();
    let out = Command::new(&inspector).arg("note.txt").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("len=6"),
        "inspector misread the plain file: {text}"
    );
    let out = Command::new(&inspector).arg("fail").output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("inspector diagnostic"),
        "the host program's stderr was not relayed"
    );

    println!("host program guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_host_program_runs_for_real() {
    let dir = temp_dir("tool-host-program");
    let idir = temp_dir("tool-host-program-inspector");
    let Some(inspector) = build_inspector(&idir) else {
        return;
    };
    let inspector = inspector.to_string_lossy().into_owned();
    let src = fixture(&dir, "host_program_guest.rs", HOST_PROGRAM_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &[
            "--tool-program",
            driver,
            "--guest-arg",
            driver,
            "--guest-arg",
            &inspector,
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "host program guest ok\n", "stderr={stderr}");
}

const HOST_PROGRAM_PLACEHOLDER_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let inspector = std::env::args().nth(2).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    std::fs::write("p.rs", "pub fn g() -> u32 { 1 }\n").unwrap();
    let out = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=rlib")
        .arg("p.rs")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "rlib build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // libp.rlib stands as a zero-length placeholder: a host
    // program judging it would judge a file the run
    // invented, so the spawn stays unanswered.
    let _out = Command::new(&inspector).arg("libp.rlib").output().unwrap();
    println!("host program over placeholder unexpectedly ran");
}
"#;

#[test]
fn run_mode_tool_interception_host_program_over_placeholder_stays_unsupported() {
    let dir = temp_dir("tool-host-program-placeholder");
    let idir = temp_dir("tool-host-program-placeholder-inspector");
    let Some(inspector) = build_inspector(&idir) else {
        return;
    };
    let inspector = inspector.to_string_lossy().into_owned();
    let src = fixture(
        &dir,
        "host_program_placeholder_guest.rs",
        HOST_PROGRAM_PLACEHOLDER_GUEST_SRC,
    );
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &[
            "--tool-program",
            driver,
            "--guest-arg",
            driver,
            "--guest-arg",
            &inspector,
        ],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("is not an artifact this run produced"),
        "stderr={stderr}"
    );
}

const PRINT_RECORDS_BUILD_GUEST_SRC: &str = r#"
use std::process::Command;

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // A link-stage `--print` is a build before it is a
    // print: the real compiler computes the line from the
    // link it performs, the link's product stands where
    // the invocation spells it, and the recipe can run it
    // next (tests/run-make/instrument-mcount-link-pg's
    // shape).
    std::fs::write(
        "prog.rs",
        "fn main() { println!(\"printed build runs\"); }\n",
    )
    .unwrap();
    let out = Command::new(&rustc)
        .arg("prog.rs")
        .arg("--print")
        .arg("link-args")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "print build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("\"cc\""),
        "the printed link line is missing: {text}"
    );
    assert!(
        std::path::Path::new("prog").exists(),
        "the print build produced no binary"
    );
    let out = Command::new(dir.join("prog")).output().unwrap();
    assert!(
        out.status.success(),
        "running the print build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "printed build runs\n"
    );

    println!("print records build guest ok");
}
"#;

#[test]
fn run_mode_tool_interception_print_link_args_records_the_build() {
    let dir = temp_dir("tool-print-records-build");
    let src = fixture(&dir, "print_records_build_guest.rs", PRINT_RECORDS_BUILD_GUEST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "print records build guest ok\n", "stderr={stderr}");
}
