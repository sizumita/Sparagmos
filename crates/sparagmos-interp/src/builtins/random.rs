//! The system randomness source: `std::random::Rng::fill_bytes`
//! for `SystemRng`, and the `libc::syscall` number that names
//! the same source.
//!
//! `SystemRng`'s `Rng` impl lives in std, and Stable MIR
//! exposes no body for the trait instance, so a guest call
//! names the plain trait path (`std::random::Rng::fill_bytes`)
//! with no converted body under it. The model is std's Linux
//! implementation (`std::sys::random::linux`) transcribed
//! onto the interpreter's own state:
//!
//! * The entropy source is the `getrandom` link symbol. A
//!   guest definition exporting that symbol (a `#[no_mangle]`
//!   interposition, the shape `tests/ui/std/linux-getrandom-
//!   fallback.rs` uses) is the definition a native link binds
//!   std's weak reference to, so the model calls the program's
//!   own body for it (through `Program::link_exports`); with
//!   no interposition the host's `getrandom` answers.
//! * The error mapping is std's: `EINTR` retries, `ENOSYS` /
//!   `EPERM` mark the source unavailable for the rest of the
//!   run and fall back to polling `/dev/random` and reading
//!   `/dev/urandom` (both on the host, the pool the guest
//!   shares), and any other errno panics with std's message.
//!   The availability / pool-ready flags are the interpreter's
//!   (see `getrandom_available` in `interp::state`), the
//!   counterpart of std's statics.
//! * The guest's errno is read back from the guest errno cell
//!   after an interposed call, the cell the interposition
//!   writes through `__errno_location`.
//!
//! `libc::syscall(libc::SYS_getrandom, buf, len, flags)` is
//! the raw form of the same source: it bypasses the
//! interposable libc symbol natively, so the model always
//! answers it from the host call, writing the bytes through
//! the guest pointer and returning the host count (or -1
//! with the host errno recorded). Any other syscall number
//! is an explicit unsupported call.

use std::io::Read as _;

use crate::error::{InterpError, InterpResult};
use crate::interp::{Frame, Interpreter};
use crate::value::Value;

use super::*;

/// `EINTR`: the call was interrupted; std retries.
const EINTR: i32 = 4;
/// `ENOSYS`: the source is unavailable; std falls back.
const ENOSYS: i32 = 38;
/// `EPERM`: the source is blocked (seccomp); std falls back.
const EPERM: i32 = 1;

/// The `std::random::Rng` trait method, named by its plain
/// trait path: served only for the `SystemRng` instance (the
/// gate is the call's `Self` generic argument, checked at
/// conversion and again at dispatch), whose impl body Stable
/// MIR does not expose. Deliberately absent from [`lookup`],
/// for the same reason as [`net_trait_method`]: the registry
/// gates driver collection, and a collected impl body (a
/// guest type's own `Rng` impl) is the faithful execution
/// and must win. This lookup is consulted only where the
/// callee is already known to have no converted body —
/// conversion's external-callee path and the `CallBuiltin`
/// dispatch in `exec_builtin`, which carries the same tags.
///
/// [`lookup`]: super::lookup
pub(crate) fn rng_trait_method(canonical: &str) -> Option<Builtin> {
    match canonical {
        "std::random::Rng::fill_bytes" | "core::random::Rng::fill_bytes" => {
            Some(Builtin::RngFillBytes)
        }
        _ => None,
    }
}

/// Whether a rendered `Self` tag names `SystemRng`, through
/// the reference layers a receiver spelling adds (`&mut
/// SystemRng` for the direct impl, `&mut &mut SystemRng` for
/// the forwarding impl on `&mut R`).
pub(crate) fn is_system_rng_self(tag: &str) -> bool {
    let mut tag = tag.trim();
    loop {
        if let Some(rest) = tag.strip_prefix("&mut ") {
            tag = rest.trim();
        } else if let Some(rest) = tag.strip_prefix('&') {
            tag = rest.trim();
        } else {
            return tag == "std::random::SystemRng";
        }
    }
}

/// Registration fragment of the builtin name registry: the
/// raw-syscall entry to the host randomness source.
pub(crate) fn random_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "libc::syscall" | "libc::unix::syscall" | "libc::unix::linux_like::syscall"
        | "libc::unix::linux_like::linux::syscall" => Builtin::LibcSyscall,
        _ => return None,
    })
}

impl<'a> Interpreter<'a> {
    /// The guest's current errno, read back from the errno
    /// cell the interposed `getrandom` wrote through
    /// `__errno_location` (0 when the cell was never seeded
    /// with an integer).
    fn guest_errno(&mut self, frames: &mut Vec<Frame>) -> InterpResult<i32> {
        let cell = self.errno_cell_ref();
        let target = self.deref_value(frames, &cell)?;
        Ok(match self.read_resolved(frames, &target)? {
            Value::Int(v) => v as i32,
            Value::Uint(v) => v as i32,
            _ => 0,
        })
    }

    /// One `getrandom(ptr, want, flags)` draw for the
    /// `fill_bytes` model, into the byte slice `fat` at
    /// element `offset`: the interposed guest body when the
    /// program exports the symbol (its bytes are already in
    /// place when it reports success — it writes through the
    /// pointer itself), the host call otherwise (its bytes
    /// are written into the slice here). The `Err` half is
    /// the errno the draw failed with.
    fn getrandom_draw(
        &mut self,
        frames: &mut Vec<Frame>,
        fat: &Value,
        offset: usize,
        want: usize,
        flags: u32,
    ) -> InterpResult<Result<usize, i32>> {
        if let Some(body) = self.program().link_exports.get("getrandom").cloned() {
            let Value::FatRef { base, .. } = fat else {
                return Err(InterpError::type_mismatch(
                    "getrandom buffer",
                    "a byte slice pointer",
                    fat.kind_name(),
                ));
            };
            let ptr = if offset == 0 {
                (**base).clone()
            } else {
                self.ptr_offset_value(frames, (**base).clone(), offset as i128, Some(1), true, None)?
            };
            let result = self.call_to_completion(
                frames,
                &body,
                vec![
                    ptr,
                    Value::Uint(want as u128),
                    Value::Uint(u128::from(flags)),
                ],
            )?;
            return Ok(match result {
                Value::Int(n) if n >= 0 => Ok(n as usize),
                Value::Uint(n) => Ok(n as usize),
                Value::Int(_) => Err(self.guest_errno(frames)?),
                other => {
                    return Err(InterpError::type_mismatch(
                        "interposed getrandom",
                        "an integer result",
                        other.kind_name(),
                    ))
                }
            });
        }
        let mut buf = vec![0u8; want];
        match crate::platform::host_getrandom(&mut buf, flags) {
            Some(n) if n >= 0 => {
                let n = n as usize;
                self.write_bytes_into_slice(frames, fat, offset, &buf[..n])?;
                Ok(Ok(n))
            }
            Some(_) => Ok(Err(std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(ENOSYS))),
            // No host `getrandom` on this platform: report the
            // draw as unavailable, so the caller takes std's
            // /dev/urandom fallback (which names the failure
            // itself where the device does not exist either).
            None => Ok(Err(ENOSYS)),
        }
    }

    /// `std::random::Rng::fill_bytes(&mut SystemRng, &mut [u8])`:
    /// std's Linux `sys::random::fill_bytes` (see the module
    /// comment). The receiver is the unit `SystemRng` and is
    /// not read.
    pub(super) fn exec_rng_fill_bytes(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        generic_args: &[String],
        vals: &[Value],
    ) -> InterpResult<Value> {
        let self_ty = generic_args.first().map(String::as_str).unwrap_or("");
        if !is_system_rng_self(self_ty) {
            return Err(unsupported(format!(
                "call to {name}: Rng::fill_bytes is modelled only for SystemRng, not {self_ty}"
            )));
        }
        let fat = &vals[1];
        let Value::FatRef { len, .. } = fat else {
            return Err(InterpError::type_mismatch(
                format!("builtin {name}"),
                "a byte slice pointer",
                fat.kind_name(),
            ));
        };
        let total = *len as usize;
        let mut offset = 0usize;
        if self.getrandom_available() {
            while offset < total {
                match self.getrandom_draw(frames, fat, offset, total - offset, 0)? {
                    Ok(n) => offset += n,
                    Err(EINTR) => continue,
                    Err(ENOSYS) | Err(EPERM) => {
                        self.set_getrandom_available(false);
                        break;
                    }
                    Err(other) => {
                        return Err(InterpError::Panic {
                            message: format!(
                                "failed to generate random data: errno={other}, flags=0"
                            ),
                            payload: None,
                        });
                    }
                }
            }
        }
        if offset < total {
            // The fallback: wait for the pool by polling
            // /dev/random (once per run), then read the
            // remaining bytes from /dev/urandom.
            if !self.urandom_ready() {
                if !crate::platform::host_random_pool_ready() {
                    return Err(InterpError::Panic {
                        message: "poll(\"/dev/random\") failed".to_string(),
                        payload: None,
                    });
                }
                self.set_urandom_ready();
            }
            let mut buf = vec![0u8; total - offset];
            let filled =
                std::fs::File::open("/dev/urandom").and_then(|mut dev| dev.read_exact(&mut buf));
            if filled.is_err() {
                return Err(InterpError::Panic {
                    message: "failed to generate random data".to_string(),
                    payload: None,
                });
            }
            self.write_bytes_into_slice(frames, fat, offset, &buf)?;
        }
        Ok(Value::Unit)
    }

    /// `libc::syscall(number, ...) -> c_long`: only
    /// `SYS_getrandom(buf, len, flags)` is modelled (see the
    /// module comment) — the host call itself, whose bytes go
    /// through the guest pointer `buf` denotes and whose
    /// count (or -1 with the host errno recorded) is the
    /// result, exactly as the raw syscall reports.
    pub(super) fn exec_libc_syscall(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let number = as_i128(&vals[0], name)?;
        if number == super::SYS_STATX {
            return self.exec_syscall_statx(frames, name, vals);
        }
        if Some(number) != crate::platform::host_sys_getrandom() {
            return Err(unsupported(format!(
                "call to {name}: syscall number {number} is not modelled"
            )));
        }
        let arg = |i: usize| vals.get(i).cloned().unwrap_or(Value::Uint(0));
        let len = as_u128(&arg(2), name)? as usize;
        let flags = as_u128(&arg(3), name)? as u32;
        let mut buf = vec![0u8; len];
        match crate::platform::host_getrandom(&mut buf, flags) {
            Some(n) if n >= 0 => {
                let n = n as usize;
                if n > 0 {
                    self.write_read_bytes(frames, &arg(1), &buf[..n])?;
                }
                Ok(Value::Int(n as i128))
            }
            Some(_) => {
                let code = std::io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(ENOSYS);
                self.set_errno(frames, code)?;
                Ok(Value::Int(-1))
            }
            None => Err(unsupported(format!(
                "call to {name}: getrandom is not modelled on this host platform"
            ))),
        }
    }
}
