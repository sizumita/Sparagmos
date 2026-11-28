//! The system randomness source: `std::random::Rng::
//! fill_bytes` for `SystemRng` (no converted body exists
//! for the trait instance), the interposed `getrandom`
//! binding, and the raw `libc::syscall(SYS_getrandom)` form.

use super::{fixture, run_driver_extra, temp_dir};

const FILL_SRC: &str = r#"
#![feature(random)]
use std::random::{SystemRng, Rng};

fn main() {
    let mut buf = [0u8; 32];
    SystemRng.fill_bytes(&mut buf);
    println!("filled {}", buf != [0u8; 32]);

    // A guest `Rng` impl keeps its own body: the model
    // serves the `SystemRng` instance only.
    struct Seq(u8);
    impl Rng for Seq {
        fn fill_bytes(&mut self, bytes: &mut [u8]) {
            for b in bytes.iter_mut() {
                *b = self.0;
                self.0 += 1;
            }
        }
    }
    let mut seq = Seq(7);
    let mut buf2 = [0u8; 4];
    seq.fill_bytes(&mut buf2);
    println!("guest {:?}", buf2);
}
"#;

#[test]
fn run_mode_system_rng_fill_bytes_draws_from_the_host_source() {
    let dir = temp_dir("system-rng-fill");
    let src = fixture(&dir, "fill.rs", FILL_SRC);
    let out = run_driver_extra(&src, &["--edition", "2021"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "filled true\nguest [7, 8, 9, 10]\n", "stderr={stderr}");
}

// A miniature of `tests/ui/std/linux-getrandom-fallback.rs`:
// the guest interposes the `getrandom` symbol std's weak
// reference binds to. An `ENOMEM` answer makes `fill_bytes`
// panic (caught here); an `ENOSYS` answer marks the source
// unavailable and the /dev/urandom fallback fills; the raw
// syscall form bypasses the interposition and succeeds.
const INTERPOSED_SRC: &str = r#"
#![feature(random)]
#![feature(rustc_private)]

extern crate libc;

use std::ffi::{c_void, c_uint, c_int};
use std::random::{SystemRng, Rng};
use std::cell::Cell;
use std::panic::catch_unwind;

thread_local! {
    static GETRANDOM_ERROR: Cell<c_int> = const { Cell::new(libc::ENOMEM) };
}

#[unsafe(no_mangle)]
fn getrandom(_buf: *const c_void, _size: usize, _flags: c_uint) -> isize {
    let errno = GETRANDOM_ERROR.get();
    unsafe { libc::__errno_location().write(errno) };
    -1
}

fn main() {
    GETRANDOM_ERROR.set(libc::ENOMEM);
    let panicked = catch_unwind(|| {
        let mut buf = [0; 16];
        SystemRng.fill_bytes(&mut buf);
    })
    .is_err();
    println!("enomem-panics {panicked}");

    GETRANDOM_ERROR.set(libc::ENOSYS);
    let mut buf = [0; 16];
    SystemRng.fill_bytes(&mut buf);
    println!("fallback-filled {}", buf != [0; 16]);

    let r = unsafe {
        libc::syscall(libc::SYS_getrandom, buf.as_mut_ptr(), buf.len(), libc::GRND_NONBLOCK)
    };
    println!("syscall-ok {}", r != -1);
}
"#;

#[test]
fn run_mode_system_rng_fill_bytes_honours_interposed_getrandom() {
    let dir = temp_dir("system-rng-interposed");
    let src = fixture(&dir, "interposed.rs", INTERPOSED_SRC);
    let out = run_driver_extra(&src, &["--edition", "2021"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        stdout,
        "enomem-panics true\nfallback-filled true\nsyscall-ok true\n",
        "stderr={stderr}"
    );
}
