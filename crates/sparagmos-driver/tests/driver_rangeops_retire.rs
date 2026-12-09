//! The range leaf family under the MIR sysroot
//! (phase 2, Issue #1163): `RangeInclusive::new`
//! and the range `contains` methods retire (see
//! `mir_std_range_kind` in `sparagmos-interp`), and
//! the operator leaves measured alongside them stay
//! claimed.
//!
//! The two retired claims are plain value leaves
//! over the range aggregate. The constructor's body
//! builds the `[start, end, exhausted]` aggregate
//! directly, and each `contains` body is the bound
//! comparison of its type's own `RangeBounds` impl,
//! bottoming out in the already-retired comparison
//! leaves. The battery pins the surface across the
//! bound types the bodies were measured over:
//! signed and unsigned integers, `char`, floats,
//! `&str`, and the `f16` / `f128` bounds whose
//! instances the claim registration expected to
//! reach the interpreter only in generic form --
//! on the current main those instances collect and
//! convert like any other, so the retirement loses
//! no generic-form service. The shapes are pinned
//! through the inherent methods, the
//! `RangeBounds::contains` UFCS spelling, generic
//! guest functions, closures, and method values.
//!
//! `IntBitOp` and `SaturatingArith` stay claimed.
//! They claim only compiler-intrinsic names
//! (`ctpop`, `ctlz`, `cttz`, `bitreverse`, `bswap`,
//! `saturating_add`, `saturating_sub`), and an
//! intrinsic has no MIR body to demand: the service
//! runs through the intrinsic pipeline in every
//! configuration, and the public wrappers
//! (`count_ones`, `leading_zeros`, the
//! `saturating_*` methods, ...) were never claimed
//! and already execute from their collected bodies.
//! Adding the two kinds to the retirement predicate
//! was measured a no-op -- identical guest outputs
//! and identical collection records with it on and
//! off -- so they belong to the intrinsic shim
//! boundary, not to the body-retireable leaves.
//! The battery pins their observable surface (the
//! wrappers and method values, at every integer
//! width including `u128` / `i128`) as it runs
//! today in both configurations.
//!
//! One remainder rides along, pre-existing and
//! identical on the base: under the MIR sysroot an
//! `i128` value's `Display` formatting stops in
//! the panic entry with the stdout capture's
//! borrow-flag report (`RefCell already
//! borrowed`) -- the fmt-sink denomination family,
//! not this one. The saturating value itself is
//! exact; only its rendering stops. The battery
//! pins both halves at exactly that shape.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code,
//! stdout, and the panic report on stderr) unless a
//! limit above says otherwise. The MIR sysroot is a
//! host artifact, not a repo one: the tests locate
//! it through `SPARAGMOS_MIR_SYSROOT`, falling back
//! to `~/sysroot-mir-1.100.0-rel`, and skip when it
//! is absent (CI has none, and its behaviour must
//! stay the default one). The default-configuration
//! tests need no sysroot and always run.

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
        "sparagmos-driver-rangeops-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(src: &Path, cwd: &Path, extra: &[&str]) -> Output {
    run_driver_env(src, cwd, extra, false)
}

fn run_driver_env(src: &Path, cwd: &Path, extra: &[&str], bootstrap: bool) -> Output {
    let mut cmd = Command::new(driver_bin());
    cmd.arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if bootstrap {
        cmd.env("RUSTC_BOOTSTRAP", "1");
    }
    cmd.output().expect("failed to run sparagmos-driver")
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
/// and require the exact exit code and stream
/// contents in both configurations.
fn assert_both(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    assert_both_env(tag, src, code, stdout, stderr, false);
}

fn assert_both_env(
    tag: &str,
    src: &str,
    code: i32,
    stdout: &str,
    stderr: &str,
    bootstrap: bool,
) {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    let out = run_driver_env(&guest, &work, &[], bootstrap);
    assert_run(&format!("{tag}/default"), &out, code, stdout, stderr);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver_env(
        &guest,
        &work,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        bootstrap,
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, stderr);
}

#[test]
fn range_inclusive_new_and_contains() {
    assert_both(
        "range-new-contains",
        r#"use std::ops::{Range, RangeFrom, RangeInclusive, RangeTo, RangeToInclusive};

fn main() {
    let r = RangeInclusive::new(1, 5);
    println!("{:?} empty={} sum={}", r, r.is_empty(), r.clone().sum::<i32>());
    println!("c3={} c5={} c6={} c0={}", r.contains(&3), r.contains(&5), r.contains(&6), r.contains(&0));
    let e = RangeInclusive::new(5, 1);
    println!("rev empty={} c3={}", e.is_empty(), e.contains(&3));
    let one = RangeInclusive::new(4, 4);
    println!("one empty={} c4={} sum={}", one.is_empty(), one.contains(&4), one.sum::<i32>());
    let lit = 2..=4;
    println!("lit c2={} c4={} c5={}", lit.contains(&2), lit.contains(&4), lit.contains(&5));
    let rr: Range<i32> = 1..5;
    println!("range c0={} c1={} c4={} c5={}", rr.contains(&0), rr.contains(&1), rr.contains(&4), rr.contains(&5));
    let rf: RangeFrom<i32> = 3..;
    println!("from c2={} c3={} c100={}", rf.contains(&2), rf.contains(&3), rf.contains(&100));
    let rt: RangeTo<i32> = ..5;
    println!("to c4={} c5={} c-1={}", rt.contains(&4), rt.contains(&5), rt.contains(&-1));
    let rti: RangeToInclusive<i32> = ..=5;
    println!("toi c5={} c6={}", rti.contains(&5), rti.contains(&6));
    let cr = RangeInclusive::new('a', 'e');
    println!("char c={} z={}", cr.contains(&'c'), cr.contains(&'z'));
    let br = RangeInclusive::new(250u8, 255u8);
    println!("u8 c={} sum={}", br.contains(&252u8), br.clone().map(|v| v as u32).sum::<u32>());
    let fr = 1.0f64..2.0f64;
    println!("float c={} c2={}", fr.contains(&1.5), fr.contains(&2.0));
    let sr = "b".."e";
    println!("str c={} c2={}", sr.contains(&"c"), sr.contains(&"e"));
    use std::ops::RangeBounds;
    println!("rb1={}", RangeBounds::contains(&(1..5), &3));
    println!("rb2={}", RangeBounds::contains(&(1..=5), &5));
    let p = RangeInclusive::new(7, 9);
    println!("se={} {}", p.start(), p.end());
    let q: Range<i32> = 3..8;
    println!("qse={} {}", q.start, q.end);
}
"#,
        0,
        "1..=5 empty=false sum=15\n\
         c3=true c5=true c6=false c0=false\n\
         rev empty=true c3=false\n\
         one empty=false c4=true sum=4\n\
         lit c2=true c4=true c5=false\n\
         range c0=false c1=true c4=true c5=false\n\
         from c2=false c3=true c100=true\n\
         to c4=true c5=false c-1=true\n\
         toi c5=true c6=false\n\
         char c=true z=false\n\
         u8 c=true sum=1515\n\
         float c=true c2=false\n\
         str c=true c2=false\n\
         rb1=true\n\
         rb2=true\n\
         se=7 9\n\
         qse=3 8\n",
        "",
    );
}

#[test]
fn range_inclusive_iteration_surface() {
    assert_both(
        "range-iter",
        r#"use std::ops::RangeInclusive;

fn main() {
    let mut r = RangeInclusive::new(1, 4);
    println!("{:?}", r.next());
    println!("{:?}", r.next_back());
    println!("left={} hint={:?}", r.clone().count(), r.size_hint());
    let v: Vec<i32> = RangeInclusive::new(3, 6).collect();
    println!("{:?}", v);
    let s: i32 = (1..=10).sum();
    println!("sum={s}");
    let c = (1..5).count();
    println!("count={c}");
    let mut it = 10..=12;
    println!("{} {} {}", it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
    println!("{:?}", it.next());
    let mut rit = RangeInclusive::new(1, 3);
    println!("fwd {} back {}", rit.next().unwrap(), rit.next_back().unwrap());
    println!("mid {:?}", rit.next());
    println!("done {:?}", rit.next());
    let strv: Vec<String> = (1..=3).map(|n| format!("n{n}")).collect();
    println!("{:?}", strv);
}
"#,
        0,
        "Some(1)\n\
         Some(4)\n\
         left=2 hint=(2, Some(2))\n\
         [3, 4, 5, 6]\n\
         sum=55\n\
         count=4\n\
         10 11 12\n\
         None\n\
         fwd 1 back 3\n\
         mid Some(2)\n\
         done None\n\
         [\"n1\", \"n2\", \"n3\"]\n",
        "",
    );
}

#[test]
fn range_contains_generic_and_value_shapes() {
    assert_both(
        "range-generic",
        r#"use std::ops::{Range, RangeInclusive};

fn in_range<T: PartialOrd>(r: Range<T>, x: &T) -> bool {
    r.contains(x)
}

fn in_incl<T: PartialOrd>(r: RangeInclusive<T>, x: &T) -> bool {
    r.contains(x)
}

struct Holder {
    r: RangeInclusive<i32>,
}

fn main() {
    println!("gen={}", in_range(1..5, &3));
    println!("gen2={}", in_range(1..5, &9));
    println!("geni={}", in_incl(RangeInclusive::new(2, 6), &6));
    println!("geni2={}", in_incl(RangeInclusive::new(2, 6), &7));
    let h = Holder { r: RangeInclusive::new(10, 20) };
    println!("holder={} {}", h.r.contains(&15), h.r.contains(&21));
    let vals = [1, 3, 5, 7];
    let hits: Vec<bool> = vals.iter().map(|v| (2..=5).contains(v)).collect();
    println!("{:?}", hits);
    let mk = || RangeInclusive::new(0, 2);
    println!("closure={}", mk().contains(&2));
    let f = RangeInclusive::<i32>::contains;
    println!("fnval={}", f(&RangeInclusive::new(1, 3), &3));
    let g = Range::<i32>::contains;
    println!("fnval2={}", g(&(1..4), &4));
    let r = RangeInclusive::new(5, 5);
    println!("pt={} {} {}", r.is_empty(), r.start(), r.end());
}
"#,
        0,
        "gen=true\n\
         gen2=false\n\
         geni=true\n\
         geni2=false\n\
         holder=true false\n\
         [false, true, true, false]\n\
         closure=true\n\
         fnval=true\n\
         fnval2=false\n\
         pt=false 5 5\n",
        "",
    );
}

#[test]
fn range_contains_f16_f128_bounds() {
    assert_both_env(
        "range-f16",
        r#"#![feature(f16, f128)]
fn main() {
    let r = ..=5.0f16;
    println!("c={}", r.contains(&3.0f16));
    println!("c2={}", r.contains(&7.0f16));
    let r2 = 1.0f16..4.0f16;
    println!("c3={}", r2.contains(&4.0f16));
    let r3 = 1.0f16..=4.0f16;
    println!("c4={}", r3.contains(&4.0f16));
    let r4 = 2.0f128..=9.0f128;
    println!("c5={}", r4.contains(&9.0f128));
    println!("c6={}", r4.contains(&1.0f128));
}
"#,
        0,
        "c=true\n\
         c2=false\n\
         c3=false\n\
         c4=true\n\
         c5=true\n\
         c6=false\n",
        "",
        true,
    );
}

#[test]
fn bit_intrinsic_wrappers_run_from_bodies() {
    assert_both(
        "bitops",
        r#"fn main() {
    let x: u32 = 0b1011_0010;
    println!("ones={} zeros={}", x.count_ones(), x.count_zeros());
    println!("lz={} tz={}", x.leading_zeros(), x.trailing_zeros());
    println!("lo={} to={}", x.leading_ones(), x.trailing_ones());
    println!("rev={:032b}", x.reverse_bits());
    println!("swap={:08x}", x.swap_bytes());
    println!("rotl={:08x} rotr={:08x}", x.rotate_left(5), x.rotate_right(5));
    let y: u64 = 0x8000_0000_0000_0001;
    println!("u64 ones={} lz={} tz={}", y.count_ones(), y.leading_zeros(), y.trailing_zeros());
    let z: u8 = 0b1000_0000;
    println!("u8 lz={} tz={} ones={}", z.leading_zeros(), z.trailing_zeros(), z.count_ones());
    let w: i32 = -16;
    println!("i32 lz={} tz={} ones={}", w.leading_zeros(), w.trailing_zeros(), w.count_ones());
    let s: usize = 12345;
    println!("usize rev parity={}", s.reverse_bits() % 2);
    println!("pow2={}", 3u32.checked_next_power_of_two().unwrap());
    println!("pow2b={}", 17u64.next_power_of_two());
    println!("ilog2={} ilog10={}", 1000u32.ilog2(), 1000u32.ilog10());
    let f: fn(u32) -> u32 = u32::count_ones;
    println!("via fn ptr={}", f(0b111));
    let g: fn(u32) -> u32 = u32::leading_zeros;
    println!("via fn ptr2={}", g(1));
    let h: fn(u16) -> u16 = u16::swap_bytes;
    println!("via fn ptr3={:04x}", h(0x1234));
    println!("zero lz={} tz={} ones={}", 0u32.leading_zeros(), 0u32.trailing_zeros(), 0u32.count_ones());
    println!("zero64 lz={} tz={}", 0u64.leading_zeros(), 0u64.trailing_zeros());
}
"#,
        0,
        "ones=4 zeros=28\n\
         lz=24 tz=1\n\
         lo=0 to=0\n\
         rev=01001101000000000000000000000000\n\
         swap=b2000000\n\
         rotl=00001640 rotr=90000005\n\
         u64 ones=2 lz=0 tz=0\n\
         u8 lz=0 tz=7 ones=1\n\
         i32 lz=0 tz=4 ones=28\n\
         usize rev parity=0\n\
         pow2=4\n\
         pow2b=32\n\
         ilog2=9 ilog10=3\n\
         via fn ptr=3\n\
         via fn ptr2=31\n\
         via fn ptr3=3412\n\
         zero lz=32 tz=32 ones=0\n\
         zero64 lz=64 tz=64\n",
        "",
    );
}

#[test]
fn saturating_methods_run_from_bodies() {
    assert_both(
        "saturating",
        r#"fn main() {
    println!("{}", u32::MAX.saturating_add(1));
    println!("{}", 5u32.saturating_sub(9));
    println!("{}", i32::MIN.saturating_sub(1));
    println!("{}", i32::MAX.saturating_add(7));
    println!("{}", 100u32.saturating_mul(100));
    println!("{}", u8::MAX.saturating_mul(2));
    println!("{}", 2u32.saturating_pow(10));
    println!("{}", 3i32.saturating_pow(40));
    println!("{}", (-5i32).saturating_neg());
    println!("{}", i32::MIN.saturating_neg());
    println!("{}", i32::MIN.saturating_abs());
    println!("{}", (-5i32).saturating_abs());
    println!("{}", 7i64.saturating_add(-3));
    println!("{}", 200u8.saturating_add(100));
    println!("{}", 100i8.saturating_sub(-100));
    println!("{}", u64::MAX.saturating_add(u64::MAX));
    println!("{}", 0u32.saturating_sub(1));
    let f: fn(u32, u32) -> u32 = u32::saturating_add;
    println!("via fn ptr={}", f(u32::MAX, 3));
    let g: fn(i32, i32) -> i32 = i32::saturating_sub;
    println!("via fn ptr2={}", g(i32::MIN, 3));
    let h: fn(u16, u16) -> u16 = u16::saturating_mul;
    println!("via fn ptr3={}", h(1000, 1000));
}
"#,
        0,
        "4294967295\n\
         0\n\
         -2147483648\n\
         2147483647\n\
         10000\n\
         255\n\
         1024\n\
         2147483647\n\
         5\n\
         2147483647\n\
         2147483647\n\
         5\n\
         4\n\
         255\n\
         127\n\
         18446744073709551615\n\
         0\n\
         via fn ptr=4294967295\n\
         via fn ptr2=-2147483648\n\
         via fn ptr3=65535\n",
        "",
    );
}

#[test]
fn wide_bit_and_saturating_leaves() {
    assert_both(
        "wide",
        r#"fn main() {
    let a: u128 = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210;
    println!("ones={} lz={} tz={}", a.count_ones(), a.leading_zeros(), a.trailing_zeros());
    println!("rev={:032x}", a.reverse_bits());
    println!("swap={:032x}", a.swap_bytes());
    let b: i128 = -1;
    println!("i128 ones={} lz={}", b.count_ones(), b.leading_zeros());
    println!("sat128={}", i128::MAX.saturating_add(1) == i128::MAX);
    println!("sat128b={}", i128::MIN.saturating_sub(1) == i128::MIN);
    println!("satu128={:032x}", u128::MAX.saturating_add(u128::MAX));
    let c: u16 = 0b1111_0000_0000_0000;
    println!("u16 lz={} tz={} ones={}", c.leading_zeros(), c.trailing_zeros(), c.count_ones());
    println!("i16 sat={}", i16::MIN.saturating_sub(5));
    println!("u64 sat pow={}", 10u64.saturating_pow(30));
}
"#,
        0,
        "ones=64 lz=7 tz=4\n\
         rev=084c2a6e195d3b7ff7b3d591e6a2c480\n\
         swap=1032547698badcfeefcdab8967452301\n\
         i128 ones=128 lz=0\n\
         sat128=true\n\
         sat128b=true\n\
         satu128=ffffffffffffffffffffffffffffffff\n\
         u16 lz=0 tz=12 ones=4\n\
         i16 sat=-32768\n\
         u64 sat pow=18446744073709551615\n",
        "",
    );
}

/// The `i128` `Display` remainder, identical on the
/// base: the value is exact in both configurations,
/// but under the MIR sysroot its rendering stops
/// in the panic entry with the stdout capture's
/// borrow-flag report. The default half is the
/// native run, exact.
#[test]
fn i128_display_mir_remainder() {
    let src = r#"fn main() {
    println!("before");
    println!("val={}", i128::MAX.saturating_add(1));
    println!("after");
}
"#;
    let dir = temp_dir("i128-display");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &[]);
    assert_run(
        "i128-display/default",
        &out,
        0,
        "before\nval=170141183460469231731687303715884105727\nafter\n",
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
    assert_eq!(
        out.status.code(),
        Some(101),
        "guest i128-display/mir should stop in the panic entry: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "before\n",
        "guest i128-display/mir printed the wrong stdout"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("RefCell already borrowed"),
        "guest i128-display/mir reported the wrong panic: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
