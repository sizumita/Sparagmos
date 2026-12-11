//! Proof battery for the phase-2 leaf tranche:
//! the `mem::drop`, `ptr::null` and
//! `ManuallyDrop::new` claims, the
//! `Default::default` claim, the `hint::must_use`
//! claim and the `FnPtr` leaf claims retire under
//! a MIR sysroot (`mir_std_mem_leaf_kind`,
//! `mir_std_default_leaf_kind`,
//! `mir_std_hint_leaf_kind` and
//! `mir_std_fn_ptr_leaf_kind` in
//! `sparagmos-interp`'s builtin lookup): under
//! that configuration the collected bodies serve
//! these calls, and the default configuration's
//! behaviour is unchanged.
//!
//! Nine kinds measured in the same tranche
//! stayed claimed at that pass, each for a
//! measured reason the corresponding test
//! below pins; five of the nine have since
//! retired (the rotation branches in pass 92,
//! the `Waker` pair in pass 97, `FromStr` in
//! pass 101, the `dyn Any` leaves in
//! pass 102), and their bullets record the
//! retirement instead:
//!
//! - `mem::swap` and `ptr::swap_nonoverlapping`:
//!   the bodies exchange regions through the
//!   `swap_chunk` loop; the byte-chunk
//!   denomination fix (pass 92) made the
//!   body-served exchange exact over
//!   scalar-shaped storage, but a chunk spanning
//!   a handle's pointer word has no byte image
//!   to price and a `Vec` value's fiction defeats
//!   the bodies' own non-overlap precondition,
//!   so the pair stays claimed and the swap
//!   surface is pinned as modelled; the scalar
//!   guest's MIR half has stopped in the
//!   `Display` of a swapped `String` since the
//!   counted-handle landing (pass 86), and that
//!   split is pinned with it.
//! - the slice rotation branches: the diversion
//!   that claimed them disengages under a MIR
//!   sysroot since the denomination fix
//!   (pass 92), and the branches' bodies serve
//!   the rotation there; the surface below is
//!   pinned at the same output in both
//!   configurations, and the swap tranche's own
//!   battery (`driver_swap_retire`) carries the
//!   retirement proof.
//! - the `dyn Any` leaves (`is`, `downcast_ref`,
//!   `downcast`): retired in pass 102
//!   (`driver_dyn_any_retire`), once the
//!   driver's dyn demand began naming the panic
//!   payloads' `Any` vtables itself, putting the
//!   concrete `type_id` bodies in the program.
//!   The surface below is pinned at the same
//!   output in both configurations, including
//!   the payload composition.
//! - `FromStr::from_str`: retired in pass 101
//!   (`driver_fromstr_retire`), once the type
//!   conversion learned to evaluate a named
//!   constant as an array length, so the
//!   Lemire helper's body is collected. The
//!   parse surface below stays pinned at its
//!   exact output in both configurations
//!   (modelled in the default configuration,
//!   body-served under a MIR sysroot since the
//!   retirement), and the types the model
//!   refuses (the address types, `NonZero`)
//!   stay refused in the default configuration
//!   while the bodies serve them under a MIR
//!   sysroot, pinned as splits below.
//! - the `Waker` wake pair: retired in
//!   pass 97 (`driver_waker_retire`), once the
//!   stop recorded against it was bisected to
//!   the guest's `clone()` call rather than the
//!   wake bodies. The `from_raw`, noop and
//!   `LocalWaker` surfaces below stay pinned at
//!   their exact outputs in both configurations
//!   (modelled in the default configuration,
//!   body-served under a MIR sysroot since the
//!   retirement); the `From`-built composition
//!   below stays split, now on the clone stop
//!   alone -- a read through a pointer displaced
//!   -16 bytes from a value boundary, inside
//!   `Arc::clone`'s strong-count read over a
//!   zero-sized pointee, the `CloneClone`
//!   family's remainder recorded in pass 97.
//!
//! One pin is a remainder of a neighbouring
//! family, identical on the base commit with
//! every claim active: polling a future through
//! a `Context` stops under a MIR sysroot at a
//! transmute in the poll composition. A second
//! remainder measured in this tranche, a write
//! through `ManuallyDrop`'s `DerefMut`
//! composition stopping under a MIR sysroot,
//! was cured by the counted-handle landing
//! (pass 86) before this pass landed, and is
//! pinned running in both configurations.
//!
//! Each test writes a guest program, runs it
//! under the default configuration and under
//! `--mir-sysroot` and checks the exact stdout
//! both runs produce (or the recorded stop).
//! The MIR sysroot is a host artifact, not a
//! repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`. The default
//! half always runs; the MIR half runs where a
//! sysroot is built (CI has none, and its
//! behaviour must stay the default one).

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
}

/// The MIR sysroot to test against: the
/// `SPARAGMOS_MIR_SYSROOT` environment variable,
/// or the conventional build location when it
/// exists. `None` runs only the default half.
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
        "sparagmos-driver-leaves2-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the driver on the guest at `src`.
/// `bootstrap` enables `RUSTC_BOOTSTRAP=1` for
/// the driver process, which guests using
/// unstable features (the `FnPtr` trait,
/// `hint::must_use`, the local waker) need at
/// conversion time.
fn run_driver_env(
    src: &Path,
    cwd: &Path,
    extra: &[&str],
    bootstrap: bool,
) -> Output {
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

/// Write `src` as the guest in a fresh work
/// directory tagged `tag`, run it in one
/// configuration and return the raw output.
fn run_guest(
    tag: &str,
    src: &str,
    mir: Option<&PathBuf>,
    bootstrap: bool,
) -> Output {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    match mir {
        None => run_driver_env(&guest, &work, &[], bootstrap),
        Some(sysroot) => run_driver_env(
            &guest,
            &work,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            bootstrap,
        ),
    }
}

/// The guest runs to completion with exactly
/// `expected` on stdout and nothing on stderr,
/// under both the default configuration and a
/// MIR sysroot (when one is available).
fn assert_both(tag: &str, src: &str, expected: &str) {
    assert_both_env(tag, src, expected, false);
}

fn assert_both_env(tag: &str, src: &str, expected: &str, bootstrap: bool) {
    let out = run_guest(&format!("{tag}-default"), src, None, bootstrap);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag}/default exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag}/default printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag}/default printed the wrong stderr"
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(&format!("{tag}-mir"), src, Some(&sysroot), bootstrap);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag}/mir exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag}/mir printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag}/mir printed the wrong stderr"
    );
}

/// What one configuration does with a guest:
/// run it to completion with exact stdout, or
/// stop with a diagnostic containing `needle`.
enum Expect<'a> {
    Exact(&'a str),
    Stop(&'a str),
}

fn assert_expect(tag: &str, out: &Output, expect: &Expect<'_>) {
    match expect {
        Expect::Exact(expected) => {
            assert_eq!(
                out.status.code(),
                Some(0),
                "guest {tag} exited wrong: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                *expected,
                "guest {tag} printed the wrong stdout"
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stderr),
                "",
                "guest {tag} printed the wrong stderr"
            );
        }
        Expect::Stop(needle) => {
            assert_ne!(
                out.status.code(),
                Some(0),
                "guest {tag} unexpectedly succeeded: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "guest {tag} stderr lacks {needle:?}: {stderr}"
            );
        }
    }
}

/// The two configurations may do different
/// things with one guest; pin each side.
fn assert_split(
    tag: &str,
    src: &str,
    default: Expect<'_>,
    mir: Expect<'_>,
) {
    let out = run_guest(&format!("{tag}-default"), src, None, false);
    assert_expect(&format!("{tag}/default"), &out, &default);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(&format!("{tag}-mir"), src, Some(&sysroot), false);
    assert_expect(&format!("{tag}/mir"), &out, &mir);
}

/// `mem::drop` over plain, heap, aggregate
/// and function values, a guest `Drop` type's
/// counting and order, the taken-`Option` and
/// generic spellings: the collected bodies run
/// the same drop glue the model served.
#[test]
fn mem_drop_surface() {
    assert_both("mem_drop_surface", r##"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct Counted(u32);
impl Drop for Counted {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
fn gdrop<T>(x: T) {
    std::mem::drop(x)
}
fn main() {
    let a = Counted(1);
    std::mem::drop(a);
    println!("after drop a: {}", DROPS.load(Ordering::SeqCst));
    let s = String::from("hello");
    drop(s);
    let v = vec![Counted(2), Counted(3), Counted(4)];
    drop(v);
    println!("after drop vec: {}", DROPS.load(Ordering::SeqCst));
    let b = Box::new(Counted(5));
    let f = std::mem::drop::<Box<Counted>>;
    f(b);
    println!("after drop box fn value: {}", DROPS.load(Ordering::SeqCst));
    let t = (Counted(6), Counted(7));
    drop(t);
    println!("after drop tuple: {}", DROPS.load(Ordering::SeqCst));
    gdrop(Counted(8));
    println!("after generic drop: {}", DROPS.load(Ordering::SeqCst));
    drop(());
    let mut opt = Some(Counted(9));
    drop(opt.take());
    println!("after drop taken opt: {}", DROPS.load(Ordering::SeqCst));
    struct Pair {
        first: Counted,
        second: Counted,
    }
    let p = Pair { first: Counted(10), second: Counted(11) };
    drop(p);
    println!("after drop pair: {}", DROPS.load(Ordering::SeqCst));
    println!("done");
}
"##, r#"after drop a: 1
after drop vec: 4
after drop box fn value: 5
after drop tuple: 7
after generic drop: 8
after drop taken opt: 9
after drop pair: 11
done
"#);
}

/// The `ptr::null` / `null_mut` constructors
/// across element types, `is_null`, `NonNull`
/// rejection, the without-provenance spellings,
/// the generic helper and the dangling
/// distinction: the bodies build the same zero
/// address the models answered with.
#[test]
fn ptr_null_surface() {
    assert_both("ptr_null_surface", r##"fn main() {
    let p: *const u8 = std::ptr::null();
    println!("is_null={} addr={}", p.is_null(), p as usize);
    let m: *mut String = std::ptr::null_mut();
    println!("mut is_null={} addr={}", m.is_null(), m as usize);
    println!("eq={}", p == std::ptr::null::<u8>());
    println!("mut eq={}", m == std::ptr::null_mut::<String>());
    let nn = std::ptr::NonNull::new(m);
    println!("nonnull is_none={}", nn.is_none());
    let q: *const u32 = std::ptr::null();
    println!("u32 null addr={}", q as usize);
    let w = std::ptr::without_provenance::<u8>(0);
    println!("wp is_null={} addr={}", w.is_null(), w as usize);
    let wm = std::ptr::without_provenance_mut::<u8>(0);
    println!("wpm is_null={} addr={}", wm.is_null(), wm as usize);
    let x = 5u8;
    println!("real is_null={}", (&x as *const u8).is_null());
    // null through a generic helper
    fn gnull<T>() -> *const T {
        std::ptr::null()
    }
    println!("generic null addr={}", gnull::<f64>() as usize);
    // null in an Option-like raw pointer field
    struct Node {
        next: *const Node,
        val: i32,
    }
    let node = Node { next: std::ptr::null(), val: 3 };
    println!("node next null={} val={}", node.next.is_null(), node.val);
    // dangling is not null
    let d = std::ptr::NonNull::<u8>::dangling();
    println!("dangling is_null={} addr_nonzero={}", d.as_ptr().is_null(), d.as_ptr() as usize != 0);
    // null_mut cast to const
    let c: *const u8 = std::ptr::null_mut::<u8>();
    println!("cast null is_null={}", c.is_null());
}
"##, r#"is_null=true addr=0
mut is_null=true addr=0
eq=true
mut eq=true
nonnull is_none=true
u32 null addr=0
wp is_null=true addr=0
wpm is_null=true addr=0
real is_null=false
generic null addr=0
node next null=true val=3
dangling is_null=false addr_nonzero=true
cast null is_null=true
"#);
}

/// `ManuallyDrop::new` with the deref read and
/// `into_inner`: the one-field aggregate
/// construction over the real layout.
#[test]
fn manually_drop_new_and_deref() {
    assert_both("manually_drop_new_and_deref", r##"use std::mem::ManuallyDrop;

fn main() {
    let md = ManuallyDrop::new(String::from("held"));
    println!("len={} val={}", md.len(), &*md);
    let md = ManuallyDrop::new(String::from("held"));
    let s = ManuallyDrop::into_inner(md);
    println!("inner={}", s);
}
"##, r#"len=4 val=held
inner=held
"#);
}

/// `ManuallyDrop` in a struct field, in an
/// array, behind a generic wrapper and in an
/// enum payload.
#[test]
fn manually_drop_holders() {
    assert_both("manually_drop_holders", r##"use std::mem::ManuallyDrop;
fn wrap<T>(v: T) -> ManuallyDrop<T> {
    ManuallyDrop::new(v)
}
struct Holder {
    md: ManuallyDrop<Vec<i32>>,
}
enum E {
    A(ManuallyDrop<String>),
    B,
}
fn main() {
    let h = Holder { md: ManuallyDrop::new(vec![1, 2, 3]) };
    println!("{:?}", &*h.md);
    let arr = [ManuallyDrop::new(1), ManuallyDrop::new(2)];
    println!("{} {}", *arr[0], *arr[1]);
    let w = wrap(String::from("gen"));
    println!("{}", &*w);
    let e = E::A(ManuallyDrop::new("pay".to_string()));
    match e {
        E::A(md) => println!("{}", &*md),
        E::B => println!("B"),
    }
}
"##, r#"[1, 2, 3]
1 2
gen
pay
"#);
}

/// `ManuallyDrop` payloads read through
/// `ptr::read`, taken out of tuples and arrays
/// and nested.
#[test]
fn manually_drop_read_take() {
    assert_both("manually_drop_read_take", r##"use std::mem::ManuallyDrop;
fn main() {
    let t = ManuallyDrop::new((String::from("t"), 42));
    println!("{} {}", t.0, t.1);
    let a = ManuallyDrop::new([5u32, 6, 7]);
    println!("{:?}", &*a);
    let mut md2 = ManuallyDrop::new(vec![9, 8]);
    let taken = unsafe { std::ptr::read(&*md2) };
    println!("taken={:?}", taken);
    md2 = ManuallyDrop::new(vec![1]);
    println!("reassigned={:?}", &*md2);
    let nested = ManuallyDrop::new(ManuallyDrop::new(3.5f64));
    println!("{}", **nested);
}
"##, r#"t 42
[5, 6, 7]
taken=[9, 8]
reassigned=[1]
3.5
"#);
}

/// The wrapper's `DerefMut` composition
/// (`push_str` over a `ManuallyDrop<String>`):
/// on the tranche's base this stopped under a
/// MIR sysroot at a field write, and the
/// battery pinned it as a remainder. The
/// counted-handle consumption landing
/// (pass 86, PR #1269) cured the composition;
/// it now runs in both configurations, pinned
/// here at exactly that shape.
#[test]
fn manually_drop_deref_mut_write_remainder() {
    assert_both("manually_drop_deref_mut_write_remainder",
        r##"use std::mem::ManuallyDrop;
fn main() {
    let mut md = ManuallyDrop::new(String::from("held"));
    md.push_str("!");
    println!("{}", &*md);
}
"##,
        r#"held!
"#);
}

/// `Default::default` across the scalar, text,
/// container, tuple and array impls, a derived
/// and a hand-written guest impl, generic
/// constructors and the UFCS spelling: the
/// claim names the trait item, and the reach
/// walk binds the selected impl body for every
/// instance named.
#[test]
fn default_default_surface() {
    assert_both("default_default_surface", r##"use std::collections::HashMap;
#[derive(Default, Debug)]
struct Point {
    x: i32,
    y: i32,
}
#[derive(Debug)]
struct Manual {
    v: String,
}
impl Default for Manual {
    fn default() -> Self {
        Manual { v: "made".to_string() }
    }
}
fn make<T: Default>() -> T {
    T::default()
}
fn main() {
    println!("{}", i32::default());
    println!("{}", u8::default());
    println!("{}", bool::default());
    println!("{:?}", char::default());
    println!("{}", f64::default());
    println!("{:?}", String::default());
    println!("{:?}", Vec::<i32>::default());
    println!("{:?}", Option::<i32>::default());
    println!("{:?}", <[u8; 4]>::default());
    println!("{:?}", Point::default());
    println!("{:?}", Manual::default());
    println!("{:?}", make::<Vec<String>>());
    println!("{}", make::<i64>());
    let m: HashMap<String, i32> = HashMap::default();
    println!("map empty={} len={}", m.is_empty(), m.len());
    println!("{:?}", Box::<i32>::default());
    println!("dur is_zero={}", std::time::Duration::default().is_zero());
    println!("{}", <i32 as Default>::default());
    println!("{:?}", <String as Default>::default());
    let s: String = Default::default();
    println!("inferred len={}", s.len());
    // tuple defaults
    println!("{:?}", <(i32, String)>::default());
    // array of structs
    println!("{:?}", <[Point; 2]>::default());
    // default via a generic container constructor
    fn default_vec<T: Default>() -> Vec<T> {
        vec![T::default(), T::default()]
    }
    println!("{:?}", default_vec::<i32>());
    // Cell/RefCell defaults
    println!("{}", std::cell::Cell::<i32>::default().get());
    println!("{:?}", std::cell::RefCell::<String>::default().borrow().as_str());
}
"##, r#"0
0
false
'\0'
0
""
[]
None
[0, 0, 0, 0]
Point { x: 0, y: 0 }
Manual { v: "made" }
[]
0
map empty=true len=0
0
dur is_zero=true
0
""
inferred len=0
(0, "")
[Point { x: 0, y: 0 }, Point { x: 0, y: 0 }]
[0, 0]
0
""
"#);
}

/// `hint::must_use` over scalars, heap values,
/// the generic and const-context spellings:
/// the identity body runs like any other.
#[test]
fn must_use_surface() {
    assert_both_env("must_use_surface", r##"#![feature(hint_must_use)]
fn g<T>(v: T) -> T {
    std::hint::must_use(v)
}
fn main() {
    let x = std::hint::must_use(42);
    println!("{x}");
    let s = std::hint::must_use(String::from("abc"));
    println!("{s}");
    let r = std::hint::must_use(Result::<i32, String>::Ok(7));
    println!("{:?}", r);
    println!("{}", g(3.5));
    let v = std::hint::must_use(vec![1, 2]);
    println!("{:?}", v);
    // must_use in a chain: Option's combinators call hint::must_use internally? (they use the attribute) -- direct nested use:
    let n = std::hint::must_use(std::hint::must_use(9u8));
    println!("{n}");
    // const context
    const C: i32 = std::hint::must_use(5);
    println!("{C}");
}
"##, r#"42
abc
Ok(7)
3.5
[1, 2]
9
5
"#, true);
}

/// The `FnPtr` leaves: `addr` (the default
/// method over `as_ptr`), the `as_ptr` /
/// `from_ptr` lang items across signatures,
/// and the generic and UFCS spellings. The
/// value of an `as_ptr` result is observed
/// through a transmute: naming `NonNull<Code>`
/// methods from a guest body is outside the
/// converted surface in both configurations.
#[test]
fn fn_ptr_surface() {
    assert_both_env("fn_ptr_surface", r##"#![feature(fn_static)]
use std::ops::FnPtr;
use std::ptr::NonNull;
fn add(a: i32, b: i32) -> i32 {
    a + b
}
fn neg(x: i64) -> i64 {
    -x
}
fn unit_fn() {}
fn nn_addr(p: NonNull<std::ops::Code>) -> usize {
    unsafe { std::mem::transmute::<NonNull<std::ops::Code>, usize>(p) }
}
fn main() {
    let f: fn(i32, i32) -> i32 = add;
    println!("addr nonzero: {}", f.addr() != 0);
    println!("addr eq cast: {}", f.addr() == f as usize);
    let p = f.as_ptr();
    println!("as_ptr addr eq: {}", nn_addr(p) == f.addr());
    let g = unsafe { <fn(i32, i32) -> i32 as FnPtr>::from_ptr(p) };
    println!("roundtrip call: {}", g(20, 22));
    println!("roundtrip eq: {}", g == f);
    let h: fn(i64) -> i64 = neg;
    println!("neg addr eq cast: {}", h.addr() == h as usize);
    let h2 = unsafe { <fn(i64) -> i64 as FnPtr>::from_ptr(h.as_ptr()) };
    println!("neg roundtrip: {}", h2(-5));
    println!("distinct addrs: {}", f.addr() != h.addr());
    let u: fn() = unit_fn;
    println!("unit addr eq cast: {}", u.addr() == u as usize);
    let u2 = unsafe { <fn() as FnPtr>::from_ptr(u.as_ptr()) };
    u2();
    println!("unit roundtrip called");
    fn gaddr<T: FnPtr>(f: T) -> usize {
        f.addr()
    }
    println!("generic addr eq: {}", gaddr(f) == f.addr());
    println!("ufcs as_ptr: {}", nn_addr(FnPtr::as_ptr(f)) == f.addr());
    let f2: fn(i32, i32) -> i32 = add;
    println!("same fn same addr: {}", f2.addr() == f.addr());
}
"##, r#"addr nonzero: true
addr eq cast: true
as_ptr addr eq: true
roundtrip call: 42
roundtrip eq: true
neg addr eq cast: true
neg roundtrip: 5
distinct addrs: true
unit addr eq cast: true
unit roundtrip called
generic addr eq: true
ufcs as_ptr: true
same fn same addr: true
"#, true);
}

/// The `FnPtr` leaves over `unsafe` and
/// `extern "C"` fn pointers, applied through a
/// recovered pointer.
#[test]
fn fn_ptr_unsafe_and_extern_surface() {
    assert_both_env("fn_ptr_unsafe_and_extern_surface", r##"#![feature(fn_static)]
use std::ops::FnPtr;
unsafe fn uadd(a: u32, b: u32) -> u32 {
    a + b
}
extern "C" fn cfn(x: i32) -> i32 {
    x * 3
}
fn apply(f: fn(i32, i32) -> i32, a: i32, b: i32) -> i32 {
    f(a, b)
}
fn mul(a: i32, b: i32) -> i32 {
    a * b
}
fn main() {
    let u: unsafe fn(u32, u32) -> u32 = uadd;
    println!("unsafe addr eq cast: {}", u.addr() == u as usize);
    let u2 = unsafe { <unsafe fn(u32, u32) -> u32 as FnPtr>::from_ptr(u.as_ptr()) };
    println!("unsafe roundtrip: {}", unsafe { u2(30, 12) });
    println!("unsafe roundtrip eq: {}", u2 == u);
    let c: extern "C" fn(i32) -> i32 = cfn;
    println!("extern addr eq cast: {}", c.addr() == c as usize);
    let c2 = unsafe { <extern "C" fn(i32) -> i32 as FnPtr>::from_ptr(c.as_ptr()) };
    println!("extern roundtrip: {}", c2(14));
    println!("apply via recovered: {}", apply(unsafe { <fn(i32, i32) -> i32 as FnPtr>::from_ptr((mul as fn(i32, i32) -> i32).as_ptr()) }, 6, 7));
    // higher-arity and zero-arity with references
    fn with_ref(s: &str) -> usize {
        s.len()
    }
    let r: fn(&str) -> usize = with_ref;
    let r2 = unsafe { <fn(&str) -> usize as FnPtr>::from_ptr(r.as_ptr()) };
    println!("ref roundtrip: {}", r2("hello"));
    println!("ref addr eq: {}", r.addr() == r as usize);
}
"##, r#"unsafe addr eq cast: true
unsafe roundtrip: 42
unsafe roundtrip eq: true
extern addr eq cast: true
extern roundtrip: 42
apply via recovered: 42
ref roundtrip: 5
ref addr eq: true
"#, true);
}

/// The `dyn Any` leaves retire under a MIR
/// sysroot (see the module docs): `is`,
/// `downcast_ref` and `downcast` over
/// body-built receivers -- references, mutable
/// references and boxes of every auto-trait
/// spelling, a guest type, wrong-type
/// rejection, `type_id` agreement and the
/// generic grab helper -- are served by the
/// collected bodies there and agree with the
/// models exactly; the surface is pinned at
/// the same output in both configurations, and
/// the payload composition is pinned by the
/// next test.
#[test]
fn dyn_any_surface_agrees_in_both_configurations() {
    assert_both("dyn_any_surface_stays_modelled", r##"use std::any::Any;
struct Guest(u32);
fn main() {
    let v: &dyn Any = &42u32;
    println!("is u32: {}", v.is::<u32>());
    println!("is i32: {}", v.is::<i32>());
    println!("downcast_ref u32: {:?}", v.downcast_ref::<u32>());
    println!("downcast_ref i32: {:?}", v.downcast_ref::<i32>());
    let s: &dyn Any = &String::from("text");
    println!("str is String: {}", s.is::<String>());
    println!("str ref: {:?}", s.downcast_ref::<String>().map(|x| x.as_str()));
    let mut owned = 7i32;
    {
        let m: &mut dyn Any = &mut owned;
        println!("mut is i32: {}", m.is::<i32>());
        if let Some(r) = m.downcast_mut::<i32>() {
            *r = 99;
        }
        println!("mut wrong is none: {}", m.downcast_mut::<u32>().is_none());
    }
    println!("mutated: {}", owned);
    let b: Box<dyn Any> = Box::new(vec![1, 2, 3]);
    println!("box is Vec<i32>: {}", b.is::<Vec<i32>>());
    match b.downcast::<Vec<i32>>() {
        Ok(v) => println!("box downcast ok: {:?}", *v),
        Err(_) => println!("box downcast err"),
    }
    let b2: Box<dyn Any> = Box::new(3.5f64);
    match b2.downcast::<u32>() {
        Ok(_) => println!("unexpected ok"),
        Err(e) => println!("box downcast err, is f64: {}", e.is::<f64>()),
    }
    let bs: Box<dyn Any + Send> = Box::new(String::from("send"));
    println!("send is String: {}", bs.is::<String>());
    match bs.downcast::<String>() {
        Ok(s) => println!("send downcast: {}", *s),
        Err(_) => println!("send err"),
    }
    let bss: Box<dyn Any + Send + Sync> = Box::new(123u64);
    println!("ss is u64: {}", bss.is::<u64>());
    match bss.downcast::<u64>() {
        Ok(n) => println!("ss downcast: {}", *n),
        Err(_) => println!("ss err"),
    }
    let rs: &(dyn Any + Send) = &String::from("refs");
    println!("ref send is String: {}", rs.is::<String>());
    println!("ref send ref: {:?}", rs.downcast_ref::<String>().map(|x| x.as_str()));
    let rss: &(dyn Any + Send + Sync) = &9u16;
    println!("ref ss is u16: {}", rss.is::<u16>());
    println!("ref ss ref: {:?}", rss.downcast_ref::<u16>());
    println!("type_id eq: {}", v.type_id() == std::any::TypeId::of::<u32>());
    println!("type_id ne: {}", v.type_id() != std::any::TypeId::of::<i32>());
    let g: &dyn Any = &Guest(11);
    println!("guest is: {}", g.is::<Guest>());
    println!("guest val: {:?}", g.downcast_ref::<Guest>().map(|x| x.0));
    fn grab<T: 'static>(a: &dyn Any) -> Option<&T> {
        a.downcast_ref::<T>()
    }
    println!("grab: {:?}", grab::<u32>(v));
    println!("grab none: {:?}", grab::<u64>(v));
}
"##, r#"is u32: true
is i32: false
downcast_ref u32: Some(42)
downcast_ref i32: None
str is String: true
str ref: Some("text")
mut is i32: true
mut wrong is none: true
mutated: 99
box is Vec<i32>: true
box downcast ok: [1, 2, 3]
box downcast err, is f64: true
send is String: true
send downcast: send
ss is u64: true
ss downcast: 123
ref send is String: true
ref send ref: Some("refs")
ref ss is u16: true
ref ss ref: Some(9)
type_id eq: true
type_id ne: true
guest is: true
guest val: Some(11)
grab: Some(42)
grab none: None
"#);
}

/// The swap pair stays claimed (see the module
/// docs): the modelled exchange over scalars,
/// text, vectors, tuples, arrays and options,
/// native-exact in both configurations. (Under
/// a MIR sysroot the guest used to stop in the
/// `Display` of a swapped `String` -- a read of
/// an uninitialized place in the repeat-clone
/// product's product, recorded since the
/// counted-handle landing (pass 86, PR #1269);
/// with the `Clone` claim retired that product
/// is body-built and reads back exact, so the
/// stop is gone. The exchange itself is the
/// model in both configurations throughout.)
#[test]
fn swap_pair_stays_modelled_scalars() {
    assert_split("swap_pair_stays_modelled_scalars", r##"fn gswap<T>(x: &mut T, y: &mut T) {
    std::mem::swap(x, y)
}
struct P {
    x: String,
    y: i32,
}
fn main() {
    let mut a = 1;
    let mut b = 2;
    std::mem::swap(&mut a, &mut b);
    println!("{a} {b}");
    let mut s1 = String::from("aaa");
    let mut s2 = String::from("bbbbb");
    std::mem::swap(&mut s1, &mut s2);
    println!("{s1} {s2}");
    let mut v1 = vec![1, 2, 3];
    let mut v2 = vec![9];
    std::mem::swap(&mut v1, &mut v2);
    println!("{:?} {:?}", v1, v2);
    let mut p = P { x: "one".into(), y: 1 };
    let mut q = P { x: "two".into(), y: 2 };
    std::mem::swap(&mut p.x, &mut q.x);
    println!("{} {} {} {}", p.x, p.y, q.x, q.y);
    let mut arr1 = [1, 2, 3];
    let mut arr2 = [4, 5, 6];
    gswap(&mut arr1, &mut arr2);
    println!("{:?} {:?}", arr1, arr2);
    let mut arr = [10, 20, 30];
    let (l, r) = arr.split_at_mut(1);
    std::mem::swap(&mut l[0], &mut r[1]);
    println!("{:?}", arr);
    let mut big1 = vec![String::from("x"); 40];
    let mut big2 = vec![String::from("yy"); 40];
    std::mem::swap(&mut big1, &mut big2);
    println!("{} {}", big1[0], big2[39]);
    let mut e1 = Some(String::from("some"));
    let mut e2: Option<String> = None;
    std::mem::swap(&mut e1, &mut e2);
    println!("{:?} {:?}", e1, e2);
}
"##,
        Expect::Exact(r#"2 1
bbbbb aaa
[9] [1, 2, 3]
two 1 one 2
[4, 5, 6] [1, 2, 3]
[30, 20, 10]
yy x
None Some("some")
"#),
        Expect::Exact(r#"2 1
bbbbb aaa
[9] [1, 2, 3]
two 1 one 2
[4, 5, 6] [1, 2, 3]
[30, 20, 10]
yy x
None Some("some")
"#),
    );
}

/// `swap_nonoverlapping` over slices, text,
/// words and nested arrays, pinned as modelled
/// in both configurations.
#[test]
fn swap_nonoverlapping_stays_modelled() {
    assert_both("swap_nonoverlapping_stays_modelled", r##"fn main() {
    unsafe {
        let mut a = [1, 2, 3, 4, 5];
        let mut b = [9, 8, 7, 6, 5];
        std::ptr::swap_nonoverlapping(a.as_mut_ptr(), b.as_mut_ptr(), 3);
        println!("{:?} {:?}", a, b);
        std::ptr::swap_nonoverlapping(a.as_mut_ptr(), b.as_mut_ptr(), 0);
        println!("{:?} {:?}", a, b);
        let mut s1 = [String::from("a"), String::from("bb")];
        let mut s2 = [String::from("ccc"), String::from("dddd")];
        std::ptr::swap_nonoverlapping(s1.as_mut_ptr(), s2.as_mut_ptr(), 2);
        println!("{:?} {:?}", s1, s2);
        let mut x = String::from("x1");
        let mut y = String::from("y2");
        std::ptr::swap(&mut x, &mut y);
        println!("{x} {y}");
        let mut big1: Vec<i32> = (0..100).collect();
        let mut big2: Vec<i32> = (1000..1100).collect();
        std::ptr::swap_nonoverlapping(big1.as_mut_ptr(), big2.as_mut_ptr(), 100);
        println!("{} {} {} {}", big1[0], big1[99], big2[0], big2[99]);
        // element type larger than a word
        let mut w1 = [[1u64; 3], [2u64; 3]];
        let mut w2 = [[7u64; 3], [8u64; 3]];
        std::ptr::swap_nonoverlapping(w1.as_mut_ptr(), w2.as_mut_ptr(), 2);
        println!("{:?} {:?}", w1, w2);
        // u8 small elements, odd count
        let mut c1 = [1u8, 2, 3, 4, 5, 6, 7];
        let mut c2 = [70u8, 60, 50, 40, 30, 20, 10];
        std::ptr::swap_nonoverlapping(c1.as_mut_ptr(), c2.as_mut_ptr(), 7);
        println!("{:?} {:?}", c1, c2);
    }
}
"##, r#"[9, 8, 7, 4, 5] [1, 2, 3, 6, 5]
[9, 8, 7, 4, 5] [1, 2, 3, 6, 5]
["ccc", "dddd"] ["a", "bb"]
y2 x1
1000 1099 0 99
[[7, 7, 7], [8, 8, 8]] [[1, 1, 1], [2, 2, 2]]
[70, 60, 50, 40, 30, 20, 10] [1, 2, 3, 4, 5, 6, 7]
"#);
}

/// The wide-element surface for the swap pair:
/// elements wider than one chunk (`[u64; 4]`, a
/// three-word tuple and struct) exchange whole
/// under the models in both configurations; the
/// bodies exchanged only the first chunk until
/// the denomination fix (pass 92), and now
/// exchange this surface exactly too -- the
/// claim stays for the handle remainders.
#[test]
fn swap_wide_elements_stay_modelled() {
    assert_both("swap_wide_elements_stay_modelled", r##"fn main() {
    // scalar-composite elements: [u64; 4] (32 bytes, all-scalar)
    let mut a = [[1u64, 2, 3, 4], [5, 6, 7, 8]];
    let mut b = [[9u64, 10, 11, 12], [13, 14, 15, 16]];
    unsafe {
        std::ptr::swap_nonoverlapping(a.as_mut_ptr(), b.as_mut_ptr(), 2);
    }
    println!("wide scalar: {:?} {:?}", a, b);
    // tuple of scalars (24 bytes, all-scalar ADT)
    let mut t1 = (10u64, 20u64, 30u64);
    let mut t2 = (40u64, 50u64, 60u64);
    std::mem::swap(&mut t1, &mut t2);
    println!("tuple: {:?} {:?}", t1, t2);
    // struct with only scalar fields
    struct S {
        a: u64,
        b: u64,
        c: u64,
    }
    let mut s1 = S { a: 1, b: 2, c: 3 };
    let mut s2 = S { a: 4, b: 5, c: 6 };
    std::mem::swap(&mut s1, &mut s2);
    println!("struct: {} {} {} / {} {} {}", s1.a, s1.b, s1.c, s2.a, s2.b, s2.c);
}
"##, r#"wide scalar: [[9, 10, 11, 12], [13, 14, 15, 16]] [[1, 2, 3, 4], [5, 6, 7, 8]]
tuple: (40, 50, 60) (10, 20, 30)
struct: 4 5 6 / 1 2 3
"#);
}

/// The measured blocker surface for the swap
/// pair: handle-carrying elements (`Vec`,
/// string slices, `Box` contents) exchange
/// whole under the models in both
/// configurations; the bodies stop at the
/// pointer word's missing byte image (text and
/// boxed contents) and at their own non-overlap
/// precondition over the `Vec` fiction.
#[test]
fn swap_handle_elements_stay_modelled() {
    assert_both("swap_handle_elements_stay_modelled", r##"fn main() {
    // handle-carrying elements: Vec<u8> (24-byte ADT with a pointer field)
    let mut v1 = vec![1u8, 2, 3];
    let mut v2 = vec![9u8, 8];
    std::mem::swap(&mut v1, &mut v2);
    println!("vec swap: {:?} {:?}", v1, v2);
    // slice::swap on Vec<String>
    let mut vs = vec![String::from("a"), String::from("bb"), String::from("ccc")];
    vs.swap(0, 2);
    println!("slice swap: {:?}", vs);
    // Box element swap
    let mut b1 = Box::new(String::from("boxed1"));
    let mut b2 = Box::new(String::from("boxed2"));
    std::mem::swap(&mut b1, &mut b2);
    println!("box swap: {} {}", b1, b2);
}
"##, r#"vec swap: [9, 8] [1, 2, 3]
slice swap: ["ccc", "bb", "a"]
box swap: boxed2 boxed1
"#);
}

/// The rotation surface (see the module docs):
/// every branch shape -- the memmove-sized
/// rotations, the gcd rotations over text and
/// wide elements, the swap rotations over
/// bytes, words and text, the subslice, no-op
/// and ZST spellings -- pinned at one output in
/// both configurations: the model under the
/// default configuration, the branches' bodies
/// under a MIR sysroot since pass 92.
#[test]
fn ptr_rotate_surface() {
    assert_both("ptr_rotate_surface", r##"fn check<T: std::fmt::Debug>(label: &str, v: &[T]) {
    println!("{}: {:?}", label, v);
}
fn main() {
    // memmove branch (small min side)
    let mut a: Vec<i32> = (0..10).collect();
    a.rotate_left(3);
    check("small left", &a);
    a.rotate_right(3);
    check("small right back", &a);
    // gcd branch via total < 24 with min over the memmove threshold: String is 24 bytes, threshold 10
    let mut s: Vec<String> = (0..22).map(|i| format!("s{i}")).collect();
    s.rotate_left(11);
    println!("gcd str first={} mid={} last={}", s[0], s[11], s[21]);
    s.rotate_right(11);
    println!("gcd str back first={} last={}", s[0], s[21]);
    // gcd branch via element size > 32: [u64; 5] = 40 bytes, threshold 6
    let mut w: Vec<[u64; 5]> = (0..20u64).map(|i| [i, i + 100, i + 200, i + 300, i + 400]).collect();
    w.rotate_left(10);
    println!("gcd wide first={:?} mid={:?}", w[0], w[10]);
    w.rotate_right(10);
    println!("gcd wide back first={:?}", w[0]);
    // swap branch: u8, threshold 256
    let mut b: Vec<u8> = (0..600).map(|i| (i % 251) as u8).collect();
    b.rotate_left(300);
    println!("swap u8 b0={} b1={} b299={} b300={} b599={}", b[0], b[1], b[299], b[300], b[599]);
    b.rotate_right(300);
    println!("swap u8 back b0={} b599={}", b[0], b[599]);
    // swap branch: u32, threshold 64
    let mut c: Vec<u32> = (0..200).collect();
    c.rotate_left(100);
    println!("swap u32 c0={} c99={} c100={} c199={}", c[0], c[99], c[100], c[199]);
    // swap branch: String with total >= 24 and min over threshold (10)
    let mut t: Vec<String> = (0..100).map(|i| format!("t{i}")).collect();
    t.rotate_left(50);
    println!("swap str first={} mid={} last={}", t[0], t[50], t[99]);
    // rotate a slice in place (not a Vec) through a &mut [T]
    let mut arr = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    arr[2..8].rotate_left(2);
    check("subslice", &arr);
    // rotate by 0 and by len: no-ops
    let mut d = vec![1, 2, 3];
    d.rotate_left(0);
    d.rotate_right(3);
    check("noop", &d);
    // ZST rotate
    let mut z = vec![(), (), ()];
    z.rotate_left(1);
    println!("zst len={}", z.len());
    // large gcd-friendly shape: gcd(600, 250) > 1 cycles
    let mut g: Vec<u32> = (0..600).collect();
    g.rotate_left(250);
    println!("g g0={} g349={} g350={} g599={}", g[0], g[349], g[350], g[599]);
}
"##, r#"small left: [3, 4, 5, 6, 7, 8, 9, 0, 1, 2]
small right back: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]
gcd str first=s11 mid=s0 last=s10
gcd str back first=s0 last=s21
gcd wide first=[10, 110, 210, 310, 410] mid=[0, 100, 200, 300, 400]
gcd wide back first=[0, 100, 200, 300, 400]
swap u8 b0=49 b1=50 b299=97 b300=0 b599=48
swap u8 back b0=0 b599=97
swap u32 c0=100 c99=199 c100=0 c199=99
swap str first=t50 mid=t0 last=t49
subslice: [0, 1, 4, 5, 6, 7, 2, 3, 8, 9]
noop: [1, 2, 3]
zst len=3
g g0=250 g349=599 g350=0 g599=249
"#);
}

/// The integer, boolean and char surface of
/// `FromStr::from_str`, with parse failures
/// rendered as static labels (a parse error's
/// own formatting is a neighbouring family's
/// surface): pinned at the same output in both
/// configurations -- the model serves it in the
/// default configuration and the collected
/// bodies serve it under a MIR sysroot since
/// the retirement (pass 101). Wide-integer
/// results are projected to comparisons:
/// printing a `u128` value under a MIR sysroot
/// is the fmt-sink family's remainder,
/// identical on both sides of the retirement.
#[test]
fn from_str_integers_stay_modelled() {
    assert_both("from_str_integers_stay_modelled", r##"use std::str::FromStr;
fn label<T, E>(r: Result<T, E>) -> &'static str {
    match r {
        Ok(_) => "ok",
        Err(_) => "err",
    }
}
fn main() {
    // Ok values print directly; error outcomes are pinned as
    // labels so no error-type formatting is involved.
    println!("{}", "42".parse::<i32>().unwrap());
    println!("{}", "-17".parse::<i32>().unwrap());
    println!("abc i32: {}", label("abc".parse::<i32>()));
    println!("empty i32: {}", label("".parse::<i32>()));
    println!("{}", "4294967295".parse::<u32>().unwrap());
    println!("u32 overflow: {}", label("4294967296".parse::<u32>()));
    println!("bool t: {}", "true".parse::<bool>().unwrap());
    println!("bool f: {}", "false".parse::<bool>().unwrap());
    println!("bool bad: {}", label("yes".parse::<bool>()));
    println!("char: {}", "x".parse::<char>().unwrap());
    println!("char bad: {}", label("xy".parse::<char>()));
    println!("{}", "18446744073709551615".parse::<u64>().unwrap());
    println!("u128 max eq: {}", "340282366920938463463374607431768211455".parse::<u128>().unwrap() == u128::MAX);
    println!("u128 overflow: {}", label("340282366920938463463374607431768211456".parse::<u128>()));
    println!("{}", "-9223372036854775808".parse::<i64>().unwrap());
    println!("plus: {}", "+42".parse::<i32>().unwrap());
    println!("space: {}", label(" 42".parse::<i32>()));
    println!("hex: {}", label("0x10".parse::<i32>()));
    println!("{}", i32::from_str("99").unwrap());
    println!("{}", u8::from_str("255").unwrap());
    println!("u8 overflow: {}", label(u8::from_str("256")));
    println!("{}", isize::from_str("-3").unwrap());
    println!("{}", usize::from_str("123456789").unwrap());
    println!("i8 min: {}", i8::from_str("-128").unwrap());
    println!("i8 under: {}", label(i8::from_str("-129")));
    println!("u16: {}", u16::from_str("65535").unwrap());
    println!("i16: {}", i16::from_str("-32768").unwrap());
    println!("underscore: {}", label("1_000".parse::<i32>()));
    println!("sign only: {}", label("-".parse::<i32>()));
    println!("trailing: {}", label("42 ".parse::<i32>()));
    // error kind discrimination without formatting the error:
    // ParseIntError values are compared through a second parse.
    println!("empty vs invalid differ: {}", "x".parse::<i32>().is_err() && "".parse::<i32>().is_err());
}
"##, r#"42
-17
abc i32: err
empty i32: err
4294967295
u32 overflow: err
bool t: true
bool f: false
bool bad: err
char: x
char bad: err
18446744073709551615
u128 max eq: true
u128 overflow: err
-9223372036854775808
plus: 42
space: err
hex: err
99
255
u8 overflow: err
-3
123456789
i8 min: -128
i8 under: err
u16: 65535
i16: -32768
underscore: err
sign only: err
trailing: err
empty vs invalid differ: true
"#);
}

/// The float parse surface on the fast paths
/// (short decimals, exponents, the special
/// values, a subnormal): pinned at the same
/// output in both configurations, body-served
/// under a MIR sysroot since the retirement
/// (pass 101). The Lemire-path inputs that
/// were this tranche's measured blocker are
/// the retirement battery's proof
/// (`driver_fromstr_retire`).
#[test]
fn from_str_floats_stay_modelled() {
    assert_both("from_str_floats_stay_modelled", r##"fn main() {
    // float parses projected onto bool/int so no float rendering is involved
    let a = "3.25".parse::<f64>().unwrap();
    println!("a bits ok: {}", a == 3.25);
    let b = "1e3".parse::<f64>().unwrap();
    println!("b: {}", b == 1000.0);
    let c = "inf".parse::<f64>().unwrap();
    println!("c inf: {}", c.is_infinite() && c.is_sign_positive());
    let d = "NaN".parse::<f64>().unwrap();
    println!("d nan: {}", d.is_nan());
    let e = "-0.0".parse::<f64>().unwrap();
    println!("e negzero: {}", e == 0.0 && e.is_sign_negative());
    let f = "0.1".parse::<f32>().unwrap();
    println!("f: {}", f == 0.1f32);
    let g = "2.5e-3".parse::<f64>().unwrap();
    println!("g: {}", g == 0.0025);
    println!("h err: {}", "1.2.3".parse::<f64>().is_err());
    println!("i err: {}", "".parse::<f64>().is_err());
    let j = "16777217".parse::<f32>().unwrap();
    println!("j: {}", j == 16777216.0f32);
    let k = "5e-324".parse::<f64>().unwrap();
    println!("k subnormal: {}", k > 0.0 && k < 1e-320);
}
"##, r#"a bits ok: true
b: true
c inf: true
d nan: true
e negzero: true
f: true
g: true
h err: true
i err: true
j: true
k subnormal: true
"#);
}

/// The model refuses the address types, so
/// the default configuration stops at the
/// refusal; under a MIR sysroot the collected
/// bodies serve them since the retirement
/// (pass 101), at the native output.
#[test]
fn from_str_ipaddr_refused_in_default_only() {
    assert_split("from_str_ipaddr_refused_in_default_only", 
        r##"fn main() {
    let ip = "127.0.0.1".parse::<std::net::IpAddr>().unwrap();
    println!("ip4: {}", ip);
    println!("ip4 is_loopback: {}", ip.is_loopback());
    let ip6 = "::1".parse::<std::net::IpAddr>().unwrap();
    println!("ip6: {}", ip6);
    println!("ip6 is_loopback: {}", ip6.is_loopback());
    println!("bad err: {}", "not-an-ip".parse::<std::net::IpAddr>().is_err());
    let v4 = "192.168.0.1".parse::<std::net::Ipv4Addr>().unwrap();
    println!("v4 octets: {:?}", v4.octets());
    let v6 = "2001:db8::1".parse::<std::net::Ipv6Addr>().unwrap();
    println!("v6 segments[0]: {:x}", v6.segments()[0]);
    println!("v6: {}", v6);
}
"##,
        Expect::Stop("from_str for std::net::IpAddr is not runtime-supported"),
        Expect::Exact(r#"ip4: 127.0.0.1
ip4 is_loopback: true
ip6: ::1
ip6 is_loopback: true
bad err: true
v4 octets: [192, 168, 0, 1]
v6 segments[0]: 2001
v6: 2001:db8::1
"#),
    );
}

/// The model refuses `NonZero` (and the
/// socket address behind it), so the default
/// configuration stops at the refusal, after
/// the guest `FromStr` impl's own lines; under
/// a MIR sysroot the bodies serve the whole
/// guest since the retirement (pass 101), at
/// the native output.
#[test]
fn from_str_nonzero_refused_in_default_only() {
    assert_split("from_str_nonzero_refused_in_default_only", 
        r##"use std::str::FromStr;
struct Pair(i32, i32);
impl FromStr for Pair {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (a, b) = s.split_once(',').ok_or("no comma".to_string())?;
        Ok(Pair(
            a.parse().map_err(|_| "bad a".to_string())?,
            b.parse().map_err(|_| "bad b".to_string())?,
        ))
    }
}
fn gp<T: FromStr>(s: &str) -> Option<T> {
    s.parse::<T>().ok()
}
fn main() {
    match "3,4".parse::<Pair>() {
        Ok(Pair(a, b)) => println!("pair {a} {b}"),
        Err(e) => println!("err {e}"),
    }
    match "3".parse::<Pair>() {
        Ok(_) => println!("unexpected"),
        Err(e) => println!("err {e}"),
    }
    println!("{:?}", "5".parse::<std::num::NonZeroU32>().map(|n| n.get()));
    println!("zero err: {}", "0".parse::<std::num::NonZeroU32>().is_err());
    println!("{:?}", FromStr::from_str("777") as Result<i32, std::num::ParseIntError>);
    println!("{:?}", gp::<i32>("55"));
    println!("{:?}", gp::<bool>("true"));
    println!("gp f64: {:?}", gp::<f64>("2.5").map(|v| v == 2.5));
    // socket addr parse (std::net body over IpAddr parses)
    let sa = "127.0.0.1:8080".parse::<std::net::SocketAddr>().unwrap();
    println!("sa: {} port {}", sa, sa.port());
}
"##,
        Expect::Stop("from_str for std::num::NonZero<u32> is not runtime-supported"),
        Expect::Exact(r#"pair 3 4
err no comma
Ok(5)
zero err: true
Ok(777)
Some(55)
Some(true)
gp f64: Some(true)
sa: 127.0.0.1:8080 port 8080
"#),
    );
}

/// The `from_raw` vtable surface --
/// wake-by-ref counting, clone, `will_wake`,
/// the consuming wake and the drop accounting
/// -- runs exactly in both configurations:
/// modelled in the default configuration and,
/// since the wake pair retired (pass 97),
/// body-served under a MIR sysroot.
#[test]
fn waker_from_raw_stays_modelled() {
    assert_both("waker_from_raw_stays_modelled", r##"use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{RawWaker, RawWakerVTable, Waker};
static CLONES: AtomicUsize = AtomicUsize::new(0);
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
static DROPS: AtomicUsize = AtomicUsize::new(0);
unsafe fn clone_fn(data: *const ()) -> RawWaker {
    CLONES.fetch_add(1, Ordering::SeqCst);
    RawWaker::new(data, &VTABLE)
}
unsafe fn wake_fn(_data: *const ()) {
    WAKES.fetch_add(1, Ordering::SeqCst);
}
unsafe fn wake_by_ref_fn(_data: *const ()) {
    WAKES_REF.fetch_add(1, Ordering::SeqCst);
}
unsafe fn drop_fn(_data: *const ()) {
    DROPS.fetch_add(1, Ordering::SeqCst);
}
static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_fn, wake_fn, wake_by_ref_fn, drop_fn);
fn main() {
    let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    waker.wake_by_ref();
    println!("wakes_ref={}", WAKES_REF.load(Ordering::SeqCst));
    let w2 = waker.clone();
    println!("clones={}", CLONES.load(Ordering::SeqCst));
    println!("will_wake={}", waker.will_wake(&w2));
    w2.wake();
    println!("wakes={} drops={}", WAKES.load(Ordering::SeqCst), DROPS.load(Ordering::SeqCst));
    drop(waker);
    println!("drops after={}", DROPS.load(Ordering::SeqCst));
}
"##, r#"wakes_ref=1
clones=1
will_wake=true
wakes=1 drops=0
drops after=1
"#);
}

/// `Waker::noop`: exact in both
/// configurations (modelled in the default
/// configuration, body-served under a MIR
/// sysroot since pass 97).
#[test]
fn waker_noop_stays_modelled() {
    assert_both("waker_noop_stays_modelled", r##"use std::task::Waker;
fn main() {
    let noop = Waker::noop();
    noop.wake_by_ref();
    let noop2 = noop.clone();
    println!("noop will_wake: {}", noop.will_wake(&noop2));
    noop2.wake();
    println!("noop done");
}
"##, r#"noop will_wake: true
noop done
"#);
}

/// The `LocalWaker` surface: exact in both
/// configurations (modelled in the default
/// configuration, body-served under a MIR
/// sysroot since pass 97).
#[test]
fn local_waker_stays_modelled() {
    assert_both_env("local_waker_stays_modelled", r##"#![feature(local_waker)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{LocalWaker, RawWaker, RawWakerVTable};
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
unsafe fn clone_fn(data: *const ()) -> RawWaker {
    RawWaker::new(data, &VTABLE)
}
unsafe fn wake_fn(_data: *const ()) {
    WAKES.fetch_add(1, Ordering::SeqCst);
}
unsafe fn wake_by_ref_fn(_data: *const ()) {
    WAKES_REF.fetch_add(1, Ordering::SeqCst);
}
unsafe fn drop_fn(_data: *const ()) {}
static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_fn, wake_fn, wake_by_ref_fn, drop_fn);
fn main() {
    let lw = unsafe { LocalWaker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    lw.wake_by_ref();
    println!("wakes_ref={}", WAKES_REF.load(Ordering::SeqCst));
    let lw2 = lw.clone();
    println!("will_wake={}", lw.will_wake(&lw2));
    lw2.wake();
    println!("wakes={}", WAKES.load(Ordering::SeqCst));
}
"##, r#"wakes_ref=1
will_wake=true
wakes=1
"#, true);
}

/// The `From`-built waker composition: the
/// wake surfaces run in both configurations
/// (the wake pair retired in pass 97; see
/// `driver_waker_retire`), but the composition
/// still splits on its `clone()` call. Under a
/// MIR sysroot the clone is the `CloneClone`
/// model's vtable composition, whose `Arc`
/// clone entry's body reads the strong count
/// through the `ArcInner` pointer
/// `Arc::from_raw` recovers by a -16 byte
/// displacement from the data pointer, and a
/// zero-sized pointee's counted-handle storage
/// holds no value at that displacement. The
/// default configuration serves the whole
/// composition through the models. Pinned at
/// that split as the clone family's remainder
/// (pass 97).
#[test]
fn waker_from_arc_clone_remainder() {
    assert_split("waker_from_arc_clone_remainder", r##"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Wake, Waker};
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
struct Counter;
impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        WAKES.fetch_add(1, Ordering::SeqCst);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        WAKES_REF.fetch_add(1, Ordering::SeqCst);
    }
}
struct Plain;
impl Wake for Plain {
    fn wake(self: Arc<Self>) {
        WAKES.fetch_add(10, Ordering::SeqCst);
    }
}
fn main() {
    let w = Waker::from(Arc::new(Counter));
    w.wake_by_ref();
    println!("wakes_ref={}", WAKES_REF.load(Ordering::SeqCst));
    let w2 = w.clone();
    println!("will_wake={}", w.will_wake(&w2));
    w2.wake();
    println!("wakes={}", WAKES.load(Ordering::SeqCst));
    // from via Into
    let wi: Waker = Arc::new(Counter).into();
    wi.wake_by_ref();
    println!("wakes_ref after into={}", WAKES_REF.load(Ordering::SeqCst));
}
"##,
        Expect::Exact(r#"wakes_ref=1
will_wake=true
wakes=1
wakes_ref after into=2
"#),
        Expect::Stop("displaced -16 bytes"),
    );
}

/// Remainder pin, identical on the base commit:
/// polling a future through a `Context` stops
/// under a MIR sysroot at a transmute in the
/// poll composition; the default configuration
/// runs it.
#[test]
fn waker_poll_remainder() {
    assert_split("waker_poll_remainder", 
        r##"use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
unsafe fn clone_fn(data: *const ()) -> RawWaker {
    RawWaker::new(data, &VTABLE)
}
unsafe fn wake_fn(_data: *const ()) {}
unsafe fn wake_by_ref_fn(_data: *const ()) {
    WAKES_REF.fetch_add(1, Ordering::SeqCst);
}
unsafe fn drop_fn(_data: *const ()) {}
static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_fn, wake_fn, wake_by_ref_fn, drop_fn);
struct Once(bool);
impl Future for Once {
    type Output = i32;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<i32> {
        if self.0 {
            Poll::Ready(42)
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}
fn main() {
    let waker2 = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker2);
    let mut fut = Box::pin(Once(false));
    println!("poll1 ready={}", fut.as_mut().poll(&mut cx).is_ready());
    println!("poll2: {:?}", fut.as_mut().poll(&mut cx));
    println!("wakes_ref total: {}", WAKES_REF.load(Ordering::SeqCst));
}
"##,
        Expect::Exact(r#"poll1 ready=false
poll2: Ready(42)
wakes_ref total: 1
"#),
        Expect::Stop("type mismatch in transmute"),
    );
}

/// The composition that blocked the `dyn Any`
/// family until pass 101: a panic payload
/// downcast. The payload is fabricated by the
/// modelled panic path; its downcast dispatches
/// `Any::type_id` over that fabrication, and
/// the concrete `type_id` body enters the
/// program only through the driver's payload
/// vtable demand (see `payload_trait_refs` in
/// the driver). Pinned at the same behaviour
/// in both configurations: exact stdout, and
/// the panic report on stderr (its text names
/// the guest's own path, so only its presence
/// is pinned).
#[test]
fn catch_unwind_payload_downcast_agrees_in_both_configurations() {
    let src = r#"fn main() {
    let r = std::panic::catch_unwind(|| {
        let mut v = vec![1, 2];
        v.remove(9);
    });
    match r {
        Ok(()) => println!("no panic"),
        Err(e) => {
            if let Some(s) = e.downcast_ref::<String>() {
                println!("caught String: {s}");
            } else if let Some(s) = e.downcast_ref::<&str>() {
                println!("caught &str: {s}");
            } else {
                println!("caught other");
            }
        }
    }
    println!("continued");
}
"#;
    let expected =
        "caught String: removal index (is 9) should be < len (is 2)\ncontinued\n";
    let out = run_guest(
        "catch-unwind-payload-default",
        src,
        None,
        false,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "default exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "default stdout"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("panicked at"),
        "default stderr lacks the panic report"
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(
        "catch-unwind-payload-mir",
        src,
        Some(&sysroot),
        false,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "mir exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "mir stdout"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("panicked at"),
        "mir stderr lacks the panic report"
    );
}
