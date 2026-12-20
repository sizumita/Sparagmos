//! Filesystem syscall execution and filesystem value constructors.



use crate::error::{InterpError, InterpResult};
use crate::interp::{
    Frame, Interpreter,
};
use crate::value::Value;

use super::*;

impl<'a> Interpreter<'a> {
    /// Execute a `std::sys::fs` leaf operation on the host
    /// filesystem. Every operation first rejects a path
    /// containing a NUL byte with `InvalidInput`, exactly as
    /// std's own CString conversion does before any syscall;
    /// the rest are the host operations themselves, with the
    /// host's errno returned in std's `Os` error shape (the
    /// guest's own `Error::kind` body maps it from there).
    pub(super) fn exec_fs_sys(
        &self,
        frames: &[Frame],
        op: FsSysOp,
        vals: Vec<Value>,
    ) -> InterpResult<Value> {
        let mut vals = vals.into_iter();
        let mut next_path = |vals: &mut std::vec::IntoIter<Value>| -> InterpResult<Vec<u8>> {
            let value = vals.next().ok_or_else(|| {
                InterpError::type_mismatch("fs operation", "path argument", "missing")
            })?;
            self.path_bytes(frames, &value)
        };
        let first = next_path(&mut vals)?;
        if first.contains(&0) {
            return Ok(io_result_err(io_simple_error_value(ERROR_KIND_INVALID_INPUT)));
        }
        let second = if matches!(
            op,
            FsSysOp::Copy | FsSysOp::HardLink | FsSysOp::Rename | FsSysOp::Symlink
        ) {
            let bytes = next_path(&mut vals)?;
            if bytes.contains(&0) {
                return Ok(io_result_err(io_simple_error_value(ERROR_KIND_INVALID_INPUT)));
            }
            Some(bytes)
        } else {
            None
        };
        let first = host_path(&first)?;
        Ok(match op {
            FsSysOp::Metadata => match std::fs::metadata(&first) {
                Ok(md) => io_result_ok(metadata_value(&md)?),
                Err(e) => io_result_err(host_io_error(&e)),
            },
            // std's own body is `fs::metadata` judged by
            // kind: a success is `true`, a `NotFound`
            // failure is `false`, every other failure is
            // the error itself. (The NUL pre-check above
            // already answered an `InvalidInput` error,
            // which is not `NotFound`, exactly as the
            // body's metadata call would surface it.)
            FsSysOp::Exists => match std::fs::metadata(&first) {
                Ok(_) => io_result_ok(Value::Bool(true)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    io_result_ok(Value::Bool(false))
                }
                Err(e) => io_result_err(host_io_error(&e)),
            },
            FsSysOp::SymlinkMetadata => {
                match std::fs::symlink_metadata(&first) {
                    Ok(md) => io_result_ok(metadata_value(&md)?),
                    Err(e) => io_result_err(host_io_error(&e)),
                }
            }
            FsSysOp::Canonicalize => match std::fs::canonicalize(&first) {
                Ok(p) => io_result_ok(pathbuf_value(&host_path_bytes(&p)?)),
                Err(e) => io_result_err(host_io_error(&e)),
            },
            FsSysOp::Copy => {
                let to = host_path(second.as_ref().expect("two-path operation"))?;
                io_result_from_host(std::fs::copy(&first, &to).map(|n| Value::Uint(n as u128)))
            }
            FsSysOp::HardLink => {
                let to = host_path(second.as_ref().expect("two-path operation"))?;
                io_result_from_host(std::fs::hard_link(&first, &to).map(|()| Value::Unit))
            }
            FsSysOp::ReadDir => {
                // The entries are snapshotted eagerly: the
                // modelled `ReadDir` value is the entry list
                // plus the read index (the owned-iterator
                // state), each entry already its
                // `io::Result<DirEntry>` value, so a per-entry
                // host error surfaces at its own position
                // exactly as the native iterator yields it.
                // The directory itself is opened alongside:
                // its file-table id is the stream word each
                // entry carries (see `dir_entry_value`), the
                // descriptor the entry metadata body stats
                // through. A directory the open refuses (a
                // race with the listing) leaves the word
                // zero, the shape entries carried before the
                // stream had a descriptor.
                match std::fs::read_dir(&first) {
                    Ok(entries) => {
                        let dir_id = match std::fs::File::open(&first) {
                            Ok(dir) => {
                                let id = self.register_file(dir);
                                self.register_dir_root(
                                    id,
                                    host_path_bytes(&first)?,
                                );
                                id
                            }
                            Err(_) => 0,
                        };
                        let mut items = Vec::new();
                        for entry in entries {
                            items.push(match entry {
                                Ok(ent) => io_result_ok(self.dir_entry_value(&host_path_bytes(&first)?, dir_id, &ent)?),
                                Err(e) => io_result_err(host_io_error(&e)),
                            });
                        }
                        io_result_ok(read_dir_value(items))
                    }
                    Err(e) => io_result_err(host_io_error(&e)),
                }
            }
            FsSysOp::ReadLink => match std::fs::read_link(&first) {
                Ok(p) => io_result_ok(pathbuf_value(&host_path_bytes(&p)?)),
                Err(e) => io_result_err(host_io_error(&e)),
            },
            FsSysOp::RemoveDir => {
                io_result_from_host(std::fs::remove_dir(&first).map(|()| Value::Unit))
            }
            FsSysOp::RemoveDirAll => {
                io_result_from_host(std::fs::remove_dir_all(&first).map(|()| Value::Unit))
            }
            FsSysOp::RemoveFile => {
                io_result_from_host(std::fs::remove_file(&first).map(|()| Value::Unit))
            }
            FsSysOp::Rename => {
                let to = host_path(second.as_ref().expect("two-path operation"))?;
                io_result_from_host(std::fs::rename(&first, &to).map(|()| Value::Unit))
            }
            FsSysOp::SetPermissions => {
                // The second argument is the `Permissions`
                // value, not a path: { inner: { mode } } in
                // std's shape.
                let perms = vals.next().ok_or_else(|| {
                    InterpError::type_mismatch(
                        "set_permissions",
                        "permissions argument",
                        "missing",
                    )
                })?;
                let mode = permissions_mode(&perms).ok_or_else(|| {
                    unsupported("set_permissions: unrecognised Permissions shape".to_string())
                })?;
                let host_perms =
                    crate::platform::permissions_from_mode(mode).ok_or_else(|| {
                        unsupported(
                            "set_permissions: Unix mode permissions have no equivalent on this host platform",
                        )
                    })?;
                io_result_from_host(
                    std::fs::set_permissions(&first, host_perms)
                        .map(|()| Value::Unit),
                )
            }
            FsSysOp::Symlink => {
                let to = host_path(second.as_ref().expect("two-path operation"))?;
                io_result_from_host(
                    crate::platform::symlink(&first, &to).map(|()| Value::Unit),
                )
            }
        })
    }
}

/// A guest `std::fs::File` value denoting file-table id
/// `id`: the public wrapper chain, one single-field struct
/// per layer — `File { inner: sys File { inner: FileDesc {
/// fd: OwnedFd { fd } } }` — with the table id in the
/// descriptor slot.
/// Read from `file` one byte at a time until `delim` has
/// been read or the stream ends, appending the bytes read:
/// a line read over an unbuffered host file, where reading
/// past the delimiter in a chunk could not be handed back
/// to the stream for the next read.
pub(super) fn read_until_byte(
    file: &mut std::fs::File,
    bytes: &mut Vec<u8>,
    delim: u8,
) -> std::io::Result<()> {
    let mut byte = [0u8; 1];
    loop {
        match <std::fs::File as std::io::Read>::read(file, &mut byte) {
            Ok(0) => return Ok(()),
            Ok(_) => {
                bytes.push(byte[0]);
                if byte[0] == delim {
                    return Ok(());
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
}

pub(super) fn file_value(id: u64) -> Value {
    let mut value = Value::Int(id as i128);
    for _ in 0..4 {
        value = Value::Enum {
            variant: 0,
            fields: vec![value],
        };
    }
    value
}

/// A guest `std::sys::fd::FileDesc` value denoting
/// file-table id `id`: the bottom two layers of the
/// chain [`file_value`] builds -- `FileDesc { fd:
/// OwnedFd { fd } }` -- with the table id in the
/// descriptor slot.
pub(super) fn file_desc_value(id: u64) -> Value {
    Value::Enum {
        variant: 0,
        fields: vec![Value::Enum {
            variant: 0,
            fields: vec![Value::Int(id as i128)],
        }],
    }
}

/// The flags and platform parameters of a guest `OpenOptions`
/// value: the public struct wraps the sys options in a single
/// field; the sys value's fields in order are `read`, `write`,
/// `append`, `truncate`, `create`, `create_new` (booleans),
/// then the unix `custom_flags` and `mode`. `None` for any
/// other shape.
pub(super) fn open_options_of(
    value: &Value,
) -> Option<(bool, bool, bool, bool, bool, bool, i32, u32)> {
    let inner = match value {
        Value::Enum { fields, .. } | Value::Tuple(fields)
            if fields.len() == 1 =>
        {
            &fields[0]
        }
        _ => value,
    };
    let fields = match inner {
        Value::Enum { fields, .. } | Value::Tuple(fields) => fields,
        _ => return None,
    };
    if fields.len() != 8 {
        return None;
    }
    let flag = |i: usize| match fields[i] {
        Value::Bool(v) => Some(v),
        _ => None,
    };
    let custom_flags = match fields[6] {
        Value::Int(v) => v as i32,
        Value::Uint(v) => v as i32,
        _ => return None,
    };
    let mode = match fields[7] {
        Value::Uint(v) => v as u32,
        Value::Int(v) => v as u32,
        _ => return None,
    };
    Some((
        flag(0)?,
        flag(1)?,
        flag(2)?,
        flag(3)?,
        flag(4)?,
        flag(5)?,
        custom_flags,
        mode,
    ))
}

/// `value` (an element sequence: an array tuple, a vector's
/// element list, a sparse vector, a byte block) with the
/// elements at `offset..offset + bytes.len()` replaced by
/// `bytes` as `u8` values, preserving the container's shape;
/// `None` when the range is out of bounds or the value is not
/// an element sequence. A sparse vector's stored prefix grows
/// to meet a write that ends exactly at its tail; a write past
/// a gap is refused (the gap's elements are not materialised).
pub(super) fn replace_slice_bytes(
    value: &Value,
    offset: usize,
    bytes: &[u8],
) -> Option<Value> {
    fn splice(elems: &[Value], offset: usize, bytes: &[u8]) -> Option<Vec<Value>> {
        if offset + bytes.len() > elems.len() {
            return None;
        }
        let mut out = elems.to_vec();
        for (i, b) in bytes.iter().enumerate() {
            out[offset + i] = Value::Uint(*b as u128);
        }
        Some(out)
    }
    match value {
        Value::Tuple(items) => Some(Value::Tuple(splice(items, offset, bytes)?)),
        Value::Enum { variant, fields } => Some(Value::Enum {
            variant: *variant,
            fields: splice(fields, offset, bytes)?,
        }),
        Value::SparseVec { elems, len, cap } => {
            if offset + bytes.len() > *len as usize {
                return None;
            }
            let mut out = elems.clone();
            for (i, b) in bytes.iter().enumerate() {
                let idx = offset + i;
                if idx < out.len() {
                    out[idx] = Value::Uint(*b as u128);
                } else if idx == out.len() {
                    out.push(Value::Uint(*b as u128));
                } else {
                    return None;
                }
            }
            let cap = (*cap).max(*len).max(out.len() as u128);
            Some(Value::SparseVec {
                elems: out,
                len: *len,
                cap,
            })
        }
        Value::Bytes(data) => {
            if offset + bytes.len() > data.len() {
                return None;
            }
            let mut out = data.clone();
            out[offset..offset + bytes.len()].copy_from_slice(bytes);
            Some(Value::Bytes(out))
        }
        _ => None,
    }
}

/// A `std::sys::fs::Metadata` value in std's shape:
/// `{ stat, statx_extra }` — the stat with its fields in
/// libc's order (the mode is the fourth field, which is what
/// `permissions()` reads), and the statx extra-fields option
/// std's statx-based constructor fills: `Some` with the
/// file's birth time and the full statx mask when the host
/// reports a birth time, `None` otherwise (the same fallback
/// std takes when the birth time is unavailable).
/// A guest `stat` struct value from host metadata, in
/// libc's field order: the value the descriptor stat
/// leaves (`fstatat` / `fstat`, in `builtins::libc_sys`)
/// write through the caller's pointer, and the first
/// half of the pair [`metadata_value`] returns.
#[cfg(unix)]
pub(super) fn stat_struct_value(md: &std::fs::Metadata) -> Value {
    use std::os::unix::fs::MetadataExt;
    Value::Enum {
        variant: 0,
        fields: vec![
            Value::Uint(md.dev() as u128),
            Value::Uint(md.ino() as u128),
            Value::Uint(md.nlink() as u128),
            Value::Uint(md.mode() as u128),
            Value::Uint(md.uid() as u128),
            Value::Uint(md.gid() as u128),
            Value::Uint(0),
            Value::Uint(md.rdev() as u128),
            Value::Int(md.size() as i128),
            Value::Int(md.blksize() as i128),
            Value::Int(md.blocks() as i128),
            Value::Int(md.atime() as i128),
            Value::Int(md.atime_nsec() as i128),
            Value::Int(md.mtime() as i128),
            Value::Int(md.mtime_nsec() as i128),
            Value::Int(md.ctime() as i128),
            Value::Int(md.ctime_nsec() as i128),
            Value::Tuple(vec![Value::Int(0), Value::Int(0), Value::Int(0)]),
        ],
    }
}

#[cfg(unix)]
pub(super) fn metadata_value(md: &std::fs::Metadata) -> InterpResult<Value> {
    let stat = stat_struct_value(md);
    let statx_extra = match md.created() {
        Ok(created) => {
            let since_epoch = created
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .unwrap_or_default();
            let timestamp = Value::Enum {
                variant: 0,
                fields: vec![
                    Value::Int(since_epoch.as_secs() as i128),
                    Value::Int(since_epoch.subsec_nanos() as i128),
                ],
            };
            Value::Enum {
                variant: 1,
                fields: vec![Value::Enum {
                    variant: 0,
                    fields: vec![timestamp, Value::Uint(0x1fff)],
                }],
            }
        }
        Err(_) => Value::Enum {
            variant: 0,
            fields: vec![],
        },
    };
    Ok(Value::Enum {
        variant: 0,
        fields: vec![stat, statx_extra],
    })
}

/// A guest `statx` struct value from host metadata, in
/// libc's field order, for the `SYS_statx` answer (see
/// `exec_libc_syscall` in `builtins::libc_sys`): the
/// basic fields and the birth time -- the fields std's
/// statx-based `FileAttr` constructor reads -- with the
/// mask naming exactly the fields filled. The mount id
/// and the DIO alignment fields are zero: the host
/// metadata API does not report them, and std's
/// constructor does not read them.
#[cfg(unix)]
pub(super) fn statx_struct_value(md: &std::fs::Metadata) -> Value {
    use std::os::unix::fs::MetadataExt;
    fn timestamp(sec: i64, nsec: i64) -> Value {
        Value::Enum {
            variant: 0,
            fields: vec![
                Value::Int(sec as i128),
                Value::Int(nsec as i128),
                Value::Int(0),
            ],
        }
    }
    // The `dev_t` major/minor split, in the kernel's
    // encoding (see `makedev` in the host headers).
    fn major(dev: u64) -> u128 {
        (((dev >> 8) & 0xfff) | ((dev >> 32) & 0xffff_f000)) as u128
    }
    fn minor(dev: u64) -> u128 {
        ((dev & 0xff) | ((dev >> 12) & 0xffff_ff00)) as u128
    }
    let (btime, mask) = match md.created() {
        Ok(created) => {
            let since_epoch = created
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .unwrap_or_default();
            (
                timestamp(
                    since_epoch.as_secs() as i64,
                    since_epoch.subsec_nanos() as i64,
                ),
                0x0fff,
            )
        }
        Err(_) => (timestamp(0, 0), 0x07ff),
    };
    Value::Enum {
        variant: 0,
        fields: vec![
            Value::Uint(mask),
            Value::Uint(md.blksize() as u128),
            Value::Uint(0),
            Value::Uint(md.nlink() as u128),
            Value::Uint(md.uid() as u128),
            Value::Uint(md.gid() as u128),
            Value::Uint(md.mode() as u128),
            Value::Tuple(vec![Value::Uint(0)]),
            Value::Uint(md.ino() as u128),
            Value::Uint(md.size() as u128),
            Value::Uint(md.blocks() as u128),
            Value::Uint(0),
            timestamp(md.atime(), md.atime_nsec()),
            btime,
            timestamp(md.ctime(), md.ctime_nsec()),
            timestamp(md.mtime(), md.mtime_nsec()),
            Value::Uint(major(md.rdev())),
            Value::Uint(minor(md.rdev())),
            Value::Uint(major(md.dev())),
            Value::Uint(minor(md.dev())),
            Value::Uint(0),
            Value::Uint(0),
            Value::Uint(0),
            Value::Tuple((0..12).map(|_| Value::Uint(0)).collect()),
        ],
    }
}

/// A `std::fs::Metadata` value on a non-Unix host: the
/// modelled shape is the host Unix `stat` struct, which
/// has no equivalent on this platform, so the operation
/// is named unsupported rather than filled with invented
/// field values.
#[cfg(not(unix))]
pub(super) fn metadata_value(md: &std::fs::Metadata) -> InterpResult<Value> {
    let _ = md;
    Err(unsupported(
        "fs metadata: the modelled stat shape is the host Unix one; this host platform has no equivalent",
    ))
}

/// A `std::fs::FileType` value from a mode word: the
/// public wrapper around the sys value, whose one field
/// is the mode itself. The guest's own `FileType` bodies
/// mask the word with `S_IFMT`, so the word a producer
/// stores is the kind bits alone when the kind is all
/// that is known (std's dirent answer) and the full
/// `st_mode` when it comes from a stat (std's metadata
/// answer) -- the two shapes std's own constructors
/// store.
pub(super) fn file_type_value(mode: u32) -> Value {
    Value::Enum {
        variant: 0,
        fields: vec![Value::Enum {
            variant: 0,
            fields: vec![Value::Uint(mode as u128)],
        }],
    }
}

/// The `FileType` value of a host metadata: std's own
/// `FileAttr::file_type`, the full `st_mode` word in
/// the sys shape.
#[cfg(unix)]
pub(super) fn metadata_file_type_value(md: &std::fs::Metadata) -> InterpResult<Value> {
    use std::os::unix::fs::MetadataExt;
    Ok(file_type_value(md.mode()))
}

/// A `FileType` value on a non-Unix host: the modelled
/// shape is the Unix mode word, which has no equivalent
/// on this platform, so the operation is named
/// unsupported rather than filled with an invented
/// field value (the `metadata_value` discipline).
#[cfg(not(unix))]
pub(super) fn metadata_file_type_value(md: &std::fs::Metadata) -> InterpResult<Value> {
    let _ = md;
    Err(unsupported(
        "fs file type: the modelled shape is the host Unix mode word; this host platform has no equivalent",
    ))
}

/// The mode of a `std::fs::Permissions` value. std's shape
/// is a chain of single-field wrappers - the public
/// `Permissions { inner }`, the sys `Permissions`, and its
/// `FilePermissions { mode }` - and how many of those layers
/// a given construction denominates varies with the path
/// that built the value: `Permissions::from_mode` arrives as
/// one wrapper around the scalar, while a value copied out
/// of a `Metadata` keeps more of the chain. Unwrap
/// single-field wrappers until the scalar mode itself.
fn permissions_mode(value: &Value) -> Option<u32> {
    match value {
        Value::Uint(mode) => Some(*mode as u32),
        Value::Int(mode) => Some(*mode as u32),
        Value::Enum { fields, .. } | Value::Tuple(fields)
            if fields.len() == 1 =>
        {
            permissions_mode(&fields[0])
        }
        _ => None,
    }
}

/// Registration fragment of the builtin name registry: the filesystem and path query surface.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn fs_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::fs::read::inner" => Builtin::FsReadInner,
        "std::fs::read_to_string::inner" => Builtin::FsReadToStringInner,
        "std::string::String::from_utf8" => Builtin::StringFromUtf8,
        "std::fs::write::inner" => Builtin::FsWriteInner,
        "std::path::Path::is_absolute" => Builtin::PathIsAbsolute,
        "std::path::Path::is_file" => Builtin::PathIsFile,
        "std::path::Path::is_dir" => Builtin::PathIsDir,
        "std::path::Path::to_path_buf" => Builtin::PathToPathBuf,
        "std::path::Path::_join" => Builtin::PathJoin,
        "std::path::Path::parent" => Builtin::PathParent,
        "std::path::Path::file_name" => Builtin::PathFileName,
        "std::path::Path::file_stem" => Builtin::PathFileStem,
        "std::path::Path::extension" => Builtin::PathExtension,
        "std::path::Path::_starts_with" => Builtin::PathStartsWith,
        "std::path::Path::_ends_with" => Builtin::PathEndsWith,
        "std::fs::OpenOptions::_open" => Builtin::FsOpen,
        "std::fs::DirBuilder::_create" => Builtin::FsDirCreate,
        "std::string::String::from_utf8_lossy" => Builtin::StringFromUtf8Lossy,
        "std::str::from_utf8" => Builtin::StrFromUtf8,
        "core::str::from_utf8" => Builtin::StrFromUtf8,
        _ => return None,
    })
}

/// Registration fragment of the builtin name registry: the `std::sys::fs` leaf operations.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn fs_sys_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::fs::DirEntry::path" => Builtin::DirEntryPath,
        "std::fs::DirEntry::file_name" => Builtin::DirEntryFileName,
        "std::fs::DirEntry::metadata" => Builtin::DirEntryMetadata,
        "std::fs::DirEntry::file_type" => Builtin::DirEntryFileType,
        "std::sys::fs::metadata" => Builtin::FsSys(FsSysOp::Metadata),
        "std::sys::fs::exists" => Builtin::FsSys(FsSysOp::Exists),
        "std::sys::fs::symlink_metadata" => Builtin::FsSys(FsSysOp::SymlinkMetadata),
        "std::sys::fs::canonicalize" => Builtin::FsSys(FsSysOp::Canonicalize),
        "std::sys::fs::copy" => Builtin::FsSys(FsSysOp::Copy),
        "std::sys::fs::hard_link" => Builtin::FsSys(FsSysOp::HardLink),
        "std::sys::fs::read_dir" => Builtin::FsSys(FsSysOp::ReadDir),
        "std::sys::fs::read_link" => Builtin::FsSys(FsSysOp::ReadLink),
        "std::sys::fs::remove_dir" => Builtin::FsSys(FsSysOp::RemoveDir),
        "std::sys::fs::remove_dir_all" => Builtin::FsSys(FsSysOp::RemoveDirAll),
        "std::sys::fs::remove_file" => Builtin::FsSys(FsSysOp::RemoveFile),
        "std::sys::fs::rename" => Builtin::FsSys(FsSysOp::Rename),
        "std::sys::fs::set_permissions" => Builtin::FsSys(FsSysOp::SetPermissions),
        "std::sys::fs::symlink" => Builtin::FsSys(FsSysOp::Symlink),
        _ => return None,
    })
}
