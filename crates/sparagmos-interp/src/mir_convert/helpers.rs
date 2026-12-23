//! Free helpers shared by the converter: type/operand utilities and impl-key parsing.


use sparagmos_mir as mir;

use crate::ir;



// ---------------------------------------------------------------------------

/// Preserve one MIR unwind action in the IR (see [`ir::UnwindAction`]).
pub(super) fn convert_unwind_action(action: &mir::UnwindAction) -> ir::UnwindAction {
    match action {
        mir::UnwindAction::Cleanup(bb) => {
            ir::UnwindAction::Cleanup(ir::BasicBlock(bb.index()))
        }
        mir::UnwindAction::Continue => ir::UnwindAction::Continue,
        mir::UnwindAction::Terminate(reason) => {
            ir::UnwindAction::Terminate(match reason {
                mir::UnwindTerminateReason::InCleanup => {
                    ir::UnwindTerminateReason::InCleanup
                }
                mir::UnwindTerminateReason::Generic => {
                    ir::UnwindTerminateReason::CannotUnwind
                }
            })
        }
        mir::UnwindAction::Unreachable => ir::UnwindAction::Unreachable,
    }
}

pub(super) fn convert_int_ty(ty: mir::IntTy) -> ir::IntTy {
    match ty {
        mir::IntTy::I8 => ir::IntTy::I8,
        mir::IntTy::I16 => ir::IntTy::I16,
        mir::IntTy::I32 => ir::IntTy::I32,
        mir::IntTy::I64 => ir::IntTy::I64,
        mir::IntTy::I128 => ir::IntTy::I128,
        mir::IntTy::Isize => ir::IntTy::Isize,
    }
}

pub(super) fn convert_uint_ty(ty: mir::UintTy) -> ir::UintTy {
    match ty {
        mir::UintTy::U8 => ir::UintTy::U8,
        mir::UintTy::U16 => ir::UintTy::U16,
        mir::UintTy::U32 => ir::UintTy::U32,
        mir::UintTy::U64 => ir::UintTy::U64,
        mir::UintTy::U128 => ir::UintTy::U128,
        mir::UintTy::Usize => ir::UintTy::Usize,
    }
}

/// Whether a `mir` binary operator is a comparison: its result is
/// `bool`, so its destination type is not its operand type.
pub(super) fn is_comparison(op: mir::BinOp) -> bool {
    use mir::BinOp as M;
    matches!(op, M::Eq | M::Ne | M::Lt | M::Le | M::Gt | M::Ge)
}

/// The shared interpretation for two integer literals whose operation
/// has no declared operand type anywhere (a comparison of two
/// literals): the integer type of their common storage width — signed
/// when either bit pattern has the width's sign bit set (the patterns
/// rustc's expanded checks compare against, `-1` and the type
/// minimum, both do), unsigned otherwise. `None` when the two operands
/// are not integer literals of one standard width.
/// The type a literal operand's producer recorded for it, if any.
pub(super) fn constant_recorded_ty(op: &mir::Operand) -> Option<mir::Ty> {
    match op {
        mir::Operand::Constant(c) => c.ty.clone(),
        _ => None,
    }
}

pub(super) fn literal_pair_ty(lhs: &mir::Operand, rhs: &mir::Operand) -> Option<mir::Ty> {
    fn scalar_int(op: &mir::Operand) -> Option<(u128, u8)> {
        let mir::Operand::Constant(c) = op else {
            return None;
        };
        let mir::ConstKind::Value(mir::ConstValue::Scalar(mir::Scalar::Int { data, size })) =
            &c.literal
        else {
            return None;
        };
        Some((*data, *size))
    }
    let (ldata, lsize) = scalar_int(lhs)?;
    let (rdata, rsize) = scalar_int(rhs)?;
    if lsize != rsize {
        return None;
    }
    let bits = u32::from(lsize) * 8;
    let sign_bit = |data: u128| bits > 0 && (data >> (bits - 1)) & 1 == 1;
    if sign_bit(ldata) || sign_bit(rdata) {
        int_ty_of_bits(bits).map(mir::Ty::Int)
    } else {
        uint_ty_of_bits(bits).map(mir::Ty::Uint)
    }
}

fn int_ty_of_bits(bits: u32) -> Option<mir::IntTy> {
    Some(match bits {
        8 => mir::IntTy::I8,
        16 => mir::IntTy::I16,
        32 => mir::IntTy::I32,
        64 => mir::IntTy::I64,
        128 => mir::IntTy::I128,
        _ => return None,
    })
}

fn uint_ty_of_bits(bits: u32) -> Option<mir::UintTy> {
    Some(match bits {
        8 => mir::UintTy::U8,
        16 => mir::UintTy::U16,
        32 => mir::UintTy::U32,
        64 => mir::UintTy::U64,
        128 => mir::UintTy::U128,
        _ => return None,
    })
}

/// The typing context for one argument of a runtime-support call.
/// Most builtin arguments are places or string/byte constants, whose
/// conversion does not depend on a context; the exceptions are
/// literal arguments whose type the callee's signature pins to a
/// generic parameter (`RangeInclusive::new`'s bounds are its `Idx`)
/// or to a fixed type (`Argument::from_usize`'s count is a
/// `usize`, passed by reference).
/// The parameter types of a callable place type, for typing call
/// arguments whose literals carry no type of their own: a function
/// pointer's inputs directly; a closure's parameters through its
/// signature (whose single RustCall input is the parameter tuple).
/// Empty when the type carries no signature (function items).
pub(super) fn callable_param_tys(ty: Option<&mir::Ty>) -> Vec<mir::Ty> {
    match ty {
        Some(mir::Ty::FnPtr(sig)) => sig.inputs.clone(),
        Some(mir::Ty::Closure(_, args)) => match args.get(1) {
            Some(mir::Ty::FnPtr(sig)) => match sig.inputs.first() {
                Some(mir::Ty::Tuple(ts)) => ts.clone(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Whether an operand is the caller-location stamp the driver
/// appends to a `#[track_caller]` call: a constant reference to
/// the `Location` aggregate — its (file, line, column) fields,
/// with line and column 4-byte integers.
pub(super) fn is_caller_location_stamp(op: &mir::Operand) -> bool {
    let mir::Operand::Constant(c) = op else {
        return false;
    };
    let mir::ConstKind::Value(mir::ConstValue::Ref(inner)) = &c.literal else {
        return false;
    };
    let mir::ConstValue::Adt { fields, .. } = &**inner else {
        return false;
    };
    let is_u32 = |v: &mir::ConstValue| {
        matches!(v, mir::ConstValue::Scalar(mir::Scalar::Int { size: 4, .. }))
    };
    fields.len() >= 3 && is_u32(&fields[1]) && is_u32(&fields[2])
}

pub(super) fn builtin_arg_ctx(
    kind: crate::builtins::Builtin,
    raw_generic_args: &[mir::Ty],
    arg_index: usize,
) -> Option<mir::Ty> {
    use crate::builtins::Builtin;
    match kind {
        Builtin::RangeInclusiveNew => {
            if arg_index < 2 {
                raw_generic_args.first().cloned()
            } else {
                None
            }
        }
        Builtin::ArgumentFromUsize => Some(mir::Ty::Uint(mir::UintTy::Usize)),
        // Lane V: the value arguments of these builtins are the
        // callee's first generic parameter (the element / pointee /
        // cell type), so a literal argument takes that type.
        Builtin::BoxNew | Builtin::ManuallyDropNew | Builtin::CellNew | Builtin::RefCellNew => {
            if arg_index == 0 {
                raw_generic_args.first().cloned()
            } else {
                None
            }
        }
        Builtin::CellSet | Builtin::CellReplace | Builtin::VecPush | Builtin::RefCellReplace => {
            if arg_index == 1 {
                raw_generic_args.first().cloned()
            } else {
                None
            }
        }
        // The iterator consumers take the iterator itself, the
        // accumulator and the closure as their arguments: each is
        // typed by the callee's corresponding generic parameter
        // (Self, B, F for fold; Self, F for for_each; Self for
        // count), so a literal accumulator takes the accumulator
        // type instead of the default unsigned rendering.
        Builtin::IteratorCount
        | Builtin::IteratorFold
        | Builtin::IteratorTryFold
        | Builtin::IteratorForEach
        | Builtin::IteratorCollect => raw_generic_args.get(arg_index).cloned(),
        Builtin::FromIteratorFromIter => {
            if arg_index == 0 {
                raw_generic_args.get(2).cloned()
            } else {
                None
            }
        }
        // The index argument of `Index` / `IndexMut` is the trait's
        // `Idx` parameter, the callee's second generic argument.
        Builtin::IndexIndex | Builtin::IndexMut => {
            if arg_index == 1 {
                raw_generic_args.get(1).cloned()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether the context type is a pointer (a reference or a raw
/// pointer) to a byte slice: a byte constant in that position
/// denotes the fat pointer itself, not the pointee data. A bare
/// slice context (a trailing unsized field inside an ADT
/// constant, the `CStr` shape) does not qualify — there the
/// bytes are the field's data.
pub(super) fn ctx_is_u8_slice_ptr(ctx: Option<&mir::Ty>) -> bool {
    match ctx {
        Some(mir::Ty::Ref(_, inner, _) | mir::Ty::RawPtr(inner, _)) => {
            matches!(
                &**inner,
                mir::Ty::Slice(elem)
                    if matches!(&**elem, mir::Ty::Uint(mir::UintTy::U8))
            )
        }
        _ => false,
    }
}

/// The element size in bytes of the pointee of a constant's context
/// type, when it is a scalar-element array/slice behind any number of
/// references. `None` when it cannot be derived.
pub(super) fn pointee_elem_size(ctx: Option<&mir::Ty>) -> Option<u64> {
    match ctx {
        Some(mir::Ty::Ref(_, inner, _) | mir::Ty::RawPtr(inner, _)) => {
            pointee_elem_size(Some(inner))
        }
        Some(mir::Ty::Array(elem, _) | mir::Ty::Slice(elem)) => match &**elem {
            mir::Ty::Bool => Some(1),
            mir::Ty::Char => Some(4),
            mir::Ty::Int(it) => Some(u64::from(it.bits()) / 8),
            mir::Ty::Uint(ut) => Some(u64::from(ut.bits()) / 8),
            _ => None,
        },
        _ => None,
    }
}

/// Sign-extend the low `bits` of `data` into an `i128`.
pub(super) fn sign_extend(data: u128, bits: u32) -> i128 {
    if bits == 0 || bits >= 128 {
        return data as i128;
    }
    let shift = 128 - bits;
    ((data << shift) as i128) >> shift
}

/// Human-readable text for a MIR `Assert` message: the custom
/// string when there is one; for the compiler-generated kinds,
/// the exact message core panics with (these messages are what a
/// `catch_unwind` caller observes as the panic's `&str` payload,
/// so they must match core's text, not a paraphrase). Kinds whose
/// message embeds operand values (bounds checks, misaligned
/// dereferences, invalid enum constructions) keep the stable
/// kind text here: the operands are not rendered in this text,
/// they are formatted at run time (see `AssertFormat`).
pub(super) fn assert_message_text(msg: &mir::AssertMessage) -> String {
    use mir::AssertMessage as A;
    match msg {
        A::Custom(s) => s.clone(),
        A::Overflow(op, _, _) => match op {
            mir::BinOp::Add | mir::BinOp::AddWithOverflow => {
                "attempt to add with overflow".to_string()
            }
            mir::BinOp::Sub | mir::BinOp::SubWithOverflow => {
                "attempt to subtract with overflow".to_string()
            }
            mir::BinOp::Mul | mir::BinOp::MulWithOverflow => {
                "attempt to multiply with overflow".to_string()
            }
            mir::BinOp::Div => "attempt to divide with overflow".to_string(),
            mir::BinOp::Rem => {
                "attempt to calculate the remainder with overflow".to_string()
            }
            mir::BinOp::Shl | mir::BinOp::ShlUnchecked => {
                "attempt to shift left with overflow".to_string()
            }
            mir::BinOp::Shr | mir::BinOp::ShrUnchecked => {
                "attempt to shift right with overflow".to_string()
            }
            other => format!("assertion failed: {other:?}"),
        },
        A::OverflowNeg(_) => "attempt to negate with overflow".to_string(),
        // `core::panicking::panic_null_pointer_dereference`'s
        // fixed text; the message embeds no operand value, so
        // it is exact here as well as at run time.
        A::NullPointerDereference => "null pointer dereference occurred".to_string(),
        A::DivisionByZero(_) => "attempt to divide by zero".to_string(),
        A::RemainderByZero(_) => {
            "attempt to calculate the remainder with a divisor of zero".to_string()
        }
        // The coroutine resume guards: rustc lowers these
        // asserts to the `panic_const_*` entry points whose
        // payloads are the exact strings below (the wording a
        // `catch_unwind` observer downcasts and compares), not
        // to a generic assertion failure.
        A::ResumedAfterReturn(kind) => match kind {
            mir::CoroutineKind::Async => {
                "`async fn` resumed after completion".to_string()
            }
            mir::CoroutineKind::Gen => {
                "`gen fn` should just keep returning `None` after completion".to_string()
            }
            mir::CoroutineKind::Coroutine => {
                "coroutine resumed after completion".to_string()
            }
        },
        A::ResumedAfterPanic(kind) => match kind {
            mir::CoroutineKind::Async => {
                "`async fn` resumed after panicking".to_string()
            }
            mir::CoroutineKind::Gen => {
                "`gen fn` should just keep returning `None` after panicking".to_string()
            }
            mir::CoroutineKind::Coroutine => {
                "coroutine resumed after panicking".to_string()
            }
        },
        A::ResumedAfterDrop(kind) => match kind {
            mir::CoroutineKind::Async => {
                "`async fn` resumed after async drop".to_string()
            }
            mir::CoroutineKind::Gen => {
                "`gen fn` resumed after async drop".to_string()
            }
            mir::CoroutineKind::Coroutine => {
                "coroutine resumed after async drop".to_string()
            }
        },
        other => format!("assertion failed: {}", other.kind_name()),
    }
}

/// The IR operator for a `mir` `*WithOverflow` operator. These yield
/// `(value, overflowed)` both as a plain `BinaryOp` and inside
/// `CheckedBinaryOp`.
pub(super) fn overflow_base(op: mir::BinOp) -> Option<ir::BinOp> {
    use mir::BinOp as M;
    Some(match op {
        M::AddWithOverflow => ir::BinOp::Add,
        M::SubWithOverflow => ir::BinOp::Sub,
        M::MulWithOverflow => ir::BinOp::Mul,
        _ => return None,
    })
}

/// Whether a `mir` binary operator is a shift (`Shl` / `Shr` or an
/// unchecked spelling): the one family whose operands do not share
/// a type, converted by `convert_shift_operands` instead of
/// `convert_binop_operands`.
pub(super) fn is_shift(op: mir::BinOp) -> bool {
    use mir::BinOp as M;
    matches!(op, M::Shl | M::Shr | M::ShlUnchecked | M::ShrUnchecked)
}

/// The IR operator for a plain (non-checked) `mir` binary operator.
/// `Offset` (pointer arithmetic) is converted separately into
/// `ir::Rvalue::PtrOffset` (a `CheckedBinaryOp` with `Offset`, the
/// only way this function could still see it, is never emitted), so
/// it yields `None` here.
pub(super) fn plain_binop(op: mir::BinOp) -> Option<ir::BinOp> {
    use mir::BinOp as M;
    Some(match op {
        M::Add | M::AddUnchecked => ir::BinOp::Add,
        M::Sub | M::SubUnchecked => ir::BinOp::Sub,
        M::Mul | M::MulUnchecked => ir::BinOp::Mul,
        M::Div => ir::BinOp::Div,
        M::Rem => ir::BinOp::Rem,
        M::BitXor => ir::BinOp::BitXor,
        M::BitAnd => ir::BinOp::BitAnd,
        M::BitOr => ir::BinOp::BitOr,
        M::Shl | M::ShlUnchecked => ir::BinOp::Shl,
        M::Shr | M::ShrUnchecked => ir::BinOp::Shr,
        M::Eq => ir::BinOp::Eq,
        M::Lt => ir::BinOp::Lt,
        M::Le => ir::BinOp::Le,
        M::Ne => ir::BinOp::Ne,
        M::Ge => ir::BinOp::Ge,
        M::Gt => ir::BinOp::Gt,
        M::Cmp => ir::BinOp::Cmp,
        M::Offset => return None,
        // *WithOverflow in a plain position is handled by `overflow_base`
        // before this function is consulted.
        M::AddWithOverflow | M::SubWithOverflow | M::MulWithOverflow => return None,
    })
}

/// The size in bytes of a `mir` type whose layout is fixed by the
/// type alone: scalars, arrays of such types with a known length,
/// and pointers (fat when the pointee is unsized). Anything whose
/// layout needs the compiler's layout computation — ADTs, tuples
/// with more than one element, slices, `str` — yields `None`.
/// Whether a `mir` pointee type is dynamically sized, when
/// the type alone decides it: a slice, `str`, a trait object
/// or a foreign type is unsized; a tuple's unsizedness is its
/// tail's; every scalar, pointer, array of sized elements and
/// function pointer is sized. An ADT's unsizedness lives in
/// the driver's DST layout table, which this free function
/// cannot see: it yields `None`, and the caller must consult
/// `Converter::ty_layout` (which can) instead of guessing.
pub(super) fn mir_pointee_unsized(ty: &mir::Ty) -> Option<bool> {
    use mir::Ty as T;
    Some(match ty {
        T::Slice(_) | T::Str | T::Dynamic(..) | T::Foreign(_) => true,
        T::Tuple(ts) => match ts.last() {
            Some(tail) => mir_pointee_unsized(tail)?,
            None => false,
        },
        T::Pat(inner, _) => mir_pointee_unsized(inner)?,
        T::Adt(..) => return None,
        _ => false,
    })
}

pub(super) fn mir_ty_size(ty: &mir::Ty) -> Option<u64> {
    use mir::Ty as T;
    Some(match ty {
        T::Bool => 1,
        T::Char => 4,
        T::Int(t) => u64::from(t.bits() / 8),
        T::Uint(t) => u64::from(t.bits() / 8),
        T::Float(t) => u64::from(t.bits() / 8),
        T::Array(elem, mir::ArrayLen::Known(n)) => n.checked_mul(mir_ty_size(elem)?)?,
        T::Array(_, _) => return None,
        T::RawPtr(pointee, _) | T::Ref(_, pointee, _) => {
            match mir_pointee_unsized(pointee) {
                Some(true) => 16,
                Some(false) => 8,
                None => return None,
            }
        }
        T::FnPtr(_) => 8,
        T::Tuple(ts) if ts.len() <= 1 => match ts.first() {
            Some(t) => mir_ty_size(t)?,
            None => 0,
        },
        // A multi-field tuple's size is its native layout:
        // fields in declaration order, each aligned to its own
        // alignment, the total rounded up to the widest field
        // alignment — the layout the compiler's `size_of` and
        // the allocation layouts the driver records both use,
        // and the stride pointer arithmetic over a tuple-typed
        // pointee (a hashbrown bucket pointer) is computed in.
        // A field whose layout is not structurally known (an
        // ADT, whose layout lives in the layout table the free
        // function cannot see) leaves the size unknown.
        T::Tuple(_) => {
            fn layout(ty: &mir::Ty) -> Option<(u64, u64)> {
                Some(match ty {
                    T::Bool => (1, 1),
                    T::Char => (4, 4),
                    T::Int(t) => {
                        let b = u64::from(t.bits() / 8);
                        (b, b)
                    }
                    T::Uint(t) => {
                        let b = u64::from(t.bits() / 8);
                        (b, b)
                    }
                    T::Float(t) => {
                        let b = u64::from(t.bits() / 8);
                        (b, b)
                    }
                    T::Array(elem, mir::ArrayLen::Known(n)) => {
                        let (es, ea) = layout(elem)?;
                        (es.checked_mul(*n)?, ea)
                    }
                    T::RawPtr(pointee, _) | T::Ref(_, pointee, _) => {
                        match mir_pointee_unsized(pointee) {
                            Some(true) => (16, 8),
                            Some(false) => (8, 8),
                            None => return None,
                        }
                    }
                    T::FnPtr(_) => (8, 8),
                    T::Tuple(ts) => {
                        let mut size = 0u64;
                        let mut align = 1u64;
                        for f in ts {
                            let (fs, fa) = layout(f)?;
                            align = align.max(fa);
                            size = size.checked_add(fa - 1)? / fa * fa;
                            size = size.checked_add(fs)?;
                        }
                        (size.checked_add(align - 1)? / align * align, align)
                    }
                    T::Pat(inner, _) => layout(inner)?,
                    T::Never => (0, 1),
                    _ => return None,
                })
            }
            layout(ty)?.0
        }
        T::Pat(inner, _) => mir_ty_size(inner)?,
        T::Never => 0,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Drop glue construction
// ---------------------------------------------------------------------------

/// A program key with its trailing `#DefId(..)`
/// disambiguator suffix (see `program_keys`) removed, or the
/// key unchanged when it carries no such suffix. Only the
/// trailing suffix goes: a `#` inside the key (a
/// `{closure#0}` segment in a `Self` spelling, above all) is
/// part of the name, not a suffix. Mirrors the copy of the
/// same name in `interp::call::lookup`.
pub(super) fn strip_defid_suffix(key: &str) -> &str {
    match key.rfind("#DefId(") {
        Some(i) if key.ends_with(')') => &key[..i],
        _ => key,
    }
}

/// The impl spelling a program key names its impl by: for a
/// bracket-form key (`std::iter::Iterator::next [<Self as
/// Trait>::next]`) the bracket segment, for a plain key
/// (`<Self as Trait>::next`) the key itself. The compiler
/// demands one body under both forms -- the trait method's
/// definition path and the impl instance path name the same
/// impl -- so the scans that collect impl candidates compare
/// keys by this spelling: the two forms of one instance are
/// one candidate, not two. Mirrors the copy of the same name
/// in `interp::call::lookup`.
pub(super) fn impl_key_spelling(base: &str) -> &str {
    match base.find(" [<") {
        Some(i) if !base.starts_with('<') => {
            let seg = &base[i + 2..];
            seg.strip_suffix(']').unwrap_or(seg)
        }
        _ => base,
    }
}

/// Parse an impl-instance key `<Self as Trait>::method` (the
/// trait may carry a generic argument list, and `Self` may carry
/// one too) into `(Self section, trait path without arguments,
/// method)`. `None` for any other key shape.
pub(super) fn parse_impl_key(base: &str) -> Option<(String, String, String)> {
    // An instance key may carry the impl in a trailing bracket
    // segment instead of leading with it: the compiler names a
    // trait method's own definition path first and the impl
    // instance in brackets after it (`std::iter::Iterator::next
    // [<Self as Trait>::next]`). The bracket segment is the
    // `<Self as Trait>::method` form parsed below, so parse
    // that segment when the key carries one.
    let base = impl_key_spelling(base);
    let (head, method) = base.rsplit_once(">::")?;
    // An instance key spells the method's own generic arguments
    // as a trailing `::<...>` segment (`bar::<'_>` for a method
    // with lifetime parameters); the method a call names is the
    // segment-free name.
    let method = method.split("::<").next().unwrap_or(method);
    if method.is_empty() || method.contains("::") {
        return None;
    }
    let inner = head.strip_prefix('<')?;
    let (self_part, trait_part) = inner.split_once(" as ")?;
    if self_part.is_empty() || trait_part.is_empty() {
        return None;
    }
    let trait_base = trait_part.split('<').next().unwrap_or(trait_part);
    Some((
        self_part.to_string(),
        trait_base.to_string(),
        method.to_string(),
    ))
}

/// Parse an impl body key in the impl-block path form the
/// driver records for impls inside a module (foreign crates in
/// particular): `some::module::<impl Trait<..> for Self>::method`.
/// Returns the `Self` section, the trait path without generic
/// arguments, and the method name, as [`parse_impl_key`] does
/// for the `<Self as Trait>::method` form.
pub(super) fn parse_impl_block_key(base: &str) -> Option<(String, String, String)> {
    let (head, method) = base.rsplit_once(">::")?;
    // An instance key spells the method's own generic arguments
    // as a trailing `::<...>` segment (`bar::<'_>` for a method
    // with lifetime parameters); the method a call names is the
    // segment-free name.
    let method = method.split("::<").next().unwrap_or(method);
    if method.is_empty() || method.contains("::") {
        return None;
    }
    // The `>::` separator consumed the impl's closing `>`, so
    // `head` ends with the `Self` section itself.
    let marker = head.rfind("::<impl ")?;
    let inner = &head[marker + "::<impl ".len()..];
    let (trait_part, self_part) = inner.split_once(" for ")?;
    if self_part.is_empty() || trait_part.is_empty() {
        return None;
    }
    let trait_base = trait_part.split('<').next().unwrap_or(trait_part);
    Some((
        self_part.to_string(),
        trait_base.to_string(),
        method.to_string(),
    ))
}


/// The spelling of a type name with every function-item type
/// in it replaced by the item's own path. The compiler spells
/// a function item's type as its signature followed by the
/// definition path in braces (`fn() -> i32 {crate::f}`, or
/// `fn() {crate::g}` for a unit return), while a rendered
/// concrete type names the item directly (`crate::f` in place
/// of the whole signature). The two spellings denote the same
/// type in different positions of one `Self` section — a tuple
/// element, a generic argument — so canonicalising the
/// signature form away lets the spellings of one type compare
/// equal. A signature whose return type carries braces of its
/// own is left as it stands: the annotation cannot be told
/// apart from the return type there, and the spelling simply
/// stays unmatched, as before. Mirrors the copy of the same
/// name in `interp::call::lookup`.
fn fn_item_spelling(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = String::with_capacity(name.len());
    let mut rest = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let Some((item, end)) = fn_item_at(bytes, i) else {
            i += 1;
            continue;
        };
        out.push_str(&name[rest..i]);
        out.push_str(item);
        rest = end;
        i = end;
    }
    out.push_str(&name[rest..]);
    out
}

/// If a function-item type spelling starts at byte `start`
/// of `bytes`, return the item's path and the byte just past
/// the spelling. The spelling is the item's signature —
/// optional `unsafe` / `extern ".."` qualifiers, the argument
/// list, an optional return type — followed by the definition
/// path in braces.
fn fn_item_at(bytes: &[u8], start: usize) -> Option<(&str, usize)> {
    // A type can begin here only at a boundary of the
    // enclosing spelling (so the `fn` inside an identifier
    // such as `callfn` is not read as a signature).
    if start > 0 && !matches!(bytes[start - 1], b'(' | b',' | b'<' | b'[' | b' ') {
        return None;
    }
    let mut p = start;
    // The qualifiers, in either order (`unsafe extern "C"
    // fn` is the current spelling, `extern "C" unsafe fn`
    // the older one).
    for _ in 0..2 {
        if bytes[p..].starts_with(b"unsafe ") {
            p += "unsafe ".len();
        } else if bytes[p..].starts_with(b"extern ") {
            let quote = p + "extern ".len();
            if bytes.get(quote) != Some(&b'"') {
                return None;
            }
            let close = bytes[quote + 1..].iter().position(|&c| c == b'"')? + quote + 1;
            if bytes.get(close + 1) != Some(&b' ') {
                return None;
            }
            p = close + 2;
        } else {
            break;
        }
    }
    if !bytes[p..].starts_with(b"fn(") {
        return None;
    }
    // The argument list, balanced.
    let mut depth = 0usize;
    let mut q = p + 2;
    loop {
        match bytes.get(q)? {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        q += 1;
    }
    q += 1; // past ')'
    // The annotation: directly after the argument list, or
    // past a return type. A return type carrying braces of
    // its own ends the parse (see `fn_item_spelling`).
    let ann = if bytes[q..].starts_with(b" {") {
        q + 1
    } else if bytes[q..].starts_with(b" -> ") {
        let mut j = q + 4;
        let mut depth = 0usize;
        loop {
            match bytes.get(j)? {
                b'-' if bytes.get(j + 1) == Some(&b'>') => j += 1,
                b'(' | b'[' | b'<' => depth += 1,
                b')' | b']' => {
                    if depth == 0 {
                        return None;
                    }
                    depth -= 1;
                }
                b'>' => {
                    if depth == 0 {
                        return None;
                    }
                    depth -= 1;
                }
                b'{' => {
                    if bytes[j - 1] != b' ' {
                        return None;
                    }
                    break;
                }
                b',' | b';' | b'}' if depth == 0 => return None,
                _ => {}
            }
            j += 1;
        }
        j
    } else {
        return None;
    };
    // `bytes[ann]` is '{': the path runs to the closing '}'.
    let inner = &bytes[ann + 1..];
    let close = inner.iter().position(|&c| c == b'}')?;
    let path = &inner[..close];
    if path.is_empty()
        || !path.iter().all(|&c| {
            c.is_ascii_alphanumeric() || matches!(c, b'_' | b':' | b'.' | b'<' | b'>' | b'#')
        })
    {
        return None;
    }
    let path = std::str::from_utf8(path).ok()?;
    Some((path, ann + 1 + close + 1))
}

/// Whether the `Self` section of an impl key denotes the type
/// named `self_name`: either the name itself, or the name with a
/// generic argument list appended (`YCombinator<F, A, R>` for the
/// type `YCombinator` — an impl body recorded under its generic
/// definition name, while a call's `Self` type renders without
/// the definition's parameter list). The crate prefix may be
/// present on either side or on neither. A function item inside
/// the type may be spelled by its signature on one side and by
/// its path on the other (see `fn_item_spelling`). When both
/// sides spell a generic argument list, the lists must agree as
/// canonical spellings (see `normalize_impl_self`): the base
/// name alone never equates two instantiations of one generic
/// type. Mirrors the copy of the same name in
/// `interp::call::lookup`.
pub(super) fn impl_self_matches(self_part: &str, self_name: &str) -> bool {
    // The section and the queried name can be the very same
    // rendering (a `Self` that is itself an impl-path type,
    // whose base the `<` split below cannot recover).
    if self_part == self_name {
        return true;
    }
    // The two sides can also differ only in how a function
    // item inside the type is spelled.
    if fn_item_spelling(self_part) == fn_item_spelling(self_name) {
        return true;
    }
    // When both sides spell a generic argument list, the
    // lists are part of the type's identity: two
    // instantiations of one generic type are different
    // types, and a body collected for one must never serve
    // a call monomorphised at another (a `Map` over one
    // guest adapter and a `Map` over another share the
    // base name and nothing else). The comparison is
    // therefore the canonical spelling (see
    // `normalize_impl_self`), which erases only the parts
    // the two sides legitimately spell differently,
    // compared argument by argument with the key's bare
    // parameter names standing for any instantiation (see
    // `canonical_self_matches`). The
    // base-name comparison below remains for a side that
    // carries no argument list at all.
    if self_part.contains('<') && self_name.contains('<') {
        return canonical_self_matches(
            &normalize_impl_self(self_part),
            &normalize_impl_self(self_name),
        );
    }
    let self_base = self_part.split('<').next().unwrap_or(self_part);
    // The queried name may itself carry a generic argument list
    // (a fully rendered concrete type); only its base takes part
    // in the comparison, as the key side's list is stripped above.
    let self_name = self_name.split('<').next().unwrap_or(self_name);
    // A generic Self section must be exactly `name<...>` (the
    // argument list runs to the end of the section).
    if self_part != self_base && !self_part.ends_with('>') {
        return false;
    }
    if self_base == self_name {
        return true;
    }
    // A closure type is spelled two ways that share no text:
    // an impl key's `Self` section uses the compiler's span
    // spelling (`{closure@<file>:16:17: 16:23}`), while a
    // rendered type tag names the definition path's indexed
    // segment (`main::{closure#0}`). Neither spelling carries
    // the other's discriminant -- the span has no index and
    // the tag no span -- so the two are equated only under
    // the caller's uniqueness contract: the scans using this
    // match resolve nothing when two distinct candidates
    // match, so two closures holding impls of one trait
    // method in one program stay unresolved rather than
    // mis-dispatched.
    if self_part.starts_with("{closure@") && self_part.ends_with('}') {
        let segment = self_name.rsplit("::").next().unwrap_or(self_name);
        if segment.starts_with("{closure#") && segment.ends_with('}') {
            return true;
        }
    }
    // When both sides carry a crate path they must agree exactly;
    // the short-name comparison is only for a side that omits it
    // (the generic-definition spelling above).
    if self_base.contains("::") && self_name.contains("::") {
        return false;
    }
    let short = self_name.rsplit("::").next().unwrap_or(self_name);
    let self_short = self_base.rsplit("::").next().unwrap_or(self_base);
    self_short == short
}

/// A type spelling with the lifetime of every reference in
/// it removed (`&'a isize` -> `&isize`, `&'a mut isize` ->
/// `&mut isize`): rendered type names drop reference
/// lifetimes entirely, while instance keys keep them, so
/// the two sides of an impl-`Self` comparison legitimately
/// differ in exactly this part. Lifetimes in other
/// positions (generic arguments) are not touched here;
/// `normalize_impl_self`'s list processing handles those.
fn strip_reference_lifetimes(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '&' && chars.peek() == Some(&'\'') {
            // Drop the lifetime token and the space after it.
            while let Some(&n) = chars.peek() {
                chars.next();
                if n == ' ' {
                    break;
                }
            }
        }
    }
    out
}

/// The spelling of an impl `Self` type (or of a queried
/// concrete type) with the parts the two sides legitimately
/// differ in removed, so spellings of one type compare
/// equal: lifetime arguments (`'_`, `'static`, named
/// lifetimes) and reference lifetimes (`&'a isize`), which
/// rendered type names drop and instance keys keep, and
/// the defaulted allocator argument
/// (`std::alloc::Global`), which rendered names spell out
/// and instance keys elide. Argument lists are processed at
/// every nesting level; a list emptied by the removals is
/// dropped with its brackets. A closure-type argument, in
/// either of its two spellings, renders as the bare segment
/// `{closure}` (see `canonical_arg`). Function-item types are first
/// canonicalised to the item's path (see `fn_item_spelling`),
/// which the two sides spell differently. Mirrors the copy
/// of the same name in `interp::call::lookup`.
pub(super) fn normalize_impl_self(name: &str) -> String {
    let name = &strip_reference_lifetimes(&fn_item_spelling(name));
    fn list(chars: &[char], start: usize) -> (String, usize) {
        // `chars[start]` is '<': render the argument list
        // (possibly to nothing) and return the index just
        // past its closing '>'.
        let mut args: Vec<String> = Vec::new();
        let mut current = String::new();
        let mut i = start + 1;
        let mut depth = 0usize;
        while i < chars.len() {
            let c = chars[i];
            if c == '-' && chars.get(i + 1) == Some(&'>') {
                current.push_str("->");
                i += 2;
            } else if c == '<' {
                let (rendered, next) = list(chars, i);
                current.push_str(&rendered);
                i = next;
            } else if c == '>' && depth == 0 {
                let arg = current.trim().to_string();
                if !arg.is_empty() {
                    args.push(canonical_arg(arg));
                }
                let kept: Vec<&str> = args
                    .iter()
                    .map(String::as_str)
                    .filter(|a| {
                        !a.starts_with('\'')
                            && *a != "std::alloc::Global"
                            && *a != "alloc::alloc::Global"
                    })
                    .collect();
                if kept.is_empty() {
                    return (String::new(), i + 1);
                }
                return (format!("<{}>", kept.join(", ")), i + 1);
            } else if c == '(' || c == '[' {
                depth += 1;
                current.push(c);
                i += 1;
            } else if c == ')' || c == ']' {
                depth = depth.saturating_sub(1);
                current.push(c);
                i += 1;
            } else if c == ',' && depth == 0 {
                let arg = current.trim().to_string();
                if !arg.is_empty() {
                    args.push(canonical_arg(arg));
                }
                current = String::new();
                i += 1;
            } else {
                current.push(c);
                i += 1;
            }
        }
        (current, i)
    }
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '<' {
            let (rendered, next) = list(&chars, i);
            out.push_str(&rendered);
            i = next;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    canonical_arg(out.trim().to_string())
}

/// The canonical rendering of one generic argument of a
/// `Self` spelling (or of a whole `Self` spelling): an
/// argument that is a closure type, in either of its two
/// spellings — the span segment an instance key carries
/// (`{closure@<file>:16:17: 16:23}`, with no argument
/// list), the indexed path segment a rendered type
/// carries (`main::{closure#0}`, with the closure's own
/// generic arguments appended) — renders as the bare
/// segment `{closure}`. The two spellings name one type
/// and share no text, and neither carries the other's
/// discriminant (the span has no index, the path no
/// span), so the discriminant is erased here and the
/// scans' uniqueness contract (see `impl_self_matches`)
/// keeps two closures holding impls of one trait method
/// in one program unresolved rather than mis-dispatched.
/// Any other argument renders as itself. Mirrors the copy
/// of the same name in `interp::call::lookup`.
fn canonical_arg(arg: String) -> String {
    let head = arg.split('<').next().unwrap_or(&arg);
    let segment = head
        .rsplit("::")
        .next()
        .unwrap_or(head)
        .trim_start_matches('&')
        .trim();
    if segment.starts_with("{closure@") || segment.starts_with("{closure#") {
        "{closure}".to_string()
    } else {
        arg
    }
}
/// Whether two canonical `Self` spellings (see
/// `normalize_impl_self`) denote the same type, where the
/// first spelling is a recorded key's: an argument of the
/// key that is a bare identifier is the generic
/// definition's parameter standing in that position — a
/// body recorded under its generic definition name
/// (`YCombinator<F, A, R>`, or a partially instantiated
/// `GroupBy<InGroup<...>, F, I>`) serves a call
/// monomorphised at any instantiation of that parameter —
/// and matches any one argument of the query. A bare
/// identifier that names a primitive type is not a
/// parameter: `Foo<i32>` and `Foo<u8>` are different
/// types. Every other part of the two spellings must
/// agree exactly, argument list by argument list.
/// Mirrors the copy of the same name in the other
/// `impl_self_matches` home.
fn canonical_self_matches(key: &str, query: &str) -> bool {
    // A spelling split into its head and, when it carries
    // one that runs to the spelling's end, the arguments
    // of its outermost list.
    fn split(spelling: &str) -> Option<(String, Option<Vec<String>>)> {
        let chars: Vec<char> = spelling.chars().collect();
        let mut i = 0usize;
        let mut head = String::new();
        while i < chars.len() && chars[i] != '<' {
            head.push(chars[i]);
            i += 1;
        }
        if i == chars.len() {
            return Some((head.trim().to_string(), None));
        }
        i += 1;
        let mut args = Vec::new();
        let mut current = String::new();
        let mut angle = 0usize;
        let mut paren = 0usize;
        while i < chars.len() {
            let c = chars[i];
            if c == '-' && chars.get(i + 1) == Some(&'>') {
                current.push_str("->");
                i += 2;
            } else if c == '<' {
                angle += 1;
                current.push(c);
                i += 1;
            } else if c == '>' && angle == 0 && paren == 0 {
                let arg = current.trim().to_string();
                if !arg.is_empty() {
                    args.push(arg);
                }
                i += 1;
                if i != chars.len() {
                    return None;
                }
                return Some((head.trim().to_string(), Some(args)));
            } else if c == '>' && angle == 0 {
                // The '>' of a fn-pointer return inside
                // parentheses, already shielded by the `->`
                // case; a bare one here is unbalanced.
                return None;
            } else if c == '>' {
                angle -= 1;
                current.push(c);
                i += 1;
            } else if c == '(' || c == '[' {
                paren += 1;
                current.push(c);
                i += 1;
            } else if c == ')' || c == ']' {
                paren = paren.saturating_sub(1);
                current.push(c);
                i += 1;
            } else if c == ',' && angle == 0 && paren == 0 {
                let arg = current.trim().to_string();
                if !arg.is_empty() {
                    args.push(arg);
                }
                current = String::new();
                i += 1;
            } else {
                current.push(c);
                i += 1;
            }
        }
        None
    }
    let Some((key_head, key_args)) = split(key) else {
        return false;
    };
    let Some((query_head, query_args)) = split(query) else {
        return false;
    };
    if key_head != query_head {
        // The crate prefix may be present on either side
        // or on neither; two different qualified heads are
        // different types.
        let key_short = key_head.rsplit("::").next().unwrap_or(&key_head);
        let query_short = query_head.rsplit("::").next().unwrap_or(&query_head);
        if (key_head.contains("::") && query_head.contains("::"))
            || key_short != query_short
        {
            return false;
        }
    }
    match (key_args, query_args) {
        (None, None) => true,
        (Some(key_args), Some(query_args)) => {
            key_args.len() == query_args.len()
                && key_args.iter().zip(&query_args).all(|(key_arg, query_arg)| {
                    is_definition_param(key_arg)
                        || canonical_self_matches(key_arg, query_arg)
                })
        }
        _ => false,
    }
}

/// Whether an impl key's `Self` section denotes `self_name`
/// once the regions in the key's spelling are erased: the
/// fallback for a receiver whose rendered concrete type
/// dropped every region (see `erase_regions`). The
/// comparison is the canonical one (see
/// `canonical_self_matches`) between the key's erased
/// canonical spelling and the queried name's canonical
/// spelling, with one structural exclusion: a key whose
/// canonical `Self` spelling carries a binder (a
/// `for<'a> fn(&'a u8)` argument) never matches by
/// erasure. The higher-ranked impl's binder survives in
/// its key, while an erased spelling has no binder to
/// offer, so the erased form cannot select it: among the
/// region variants of one erased shape, only the
/// binderless keys take part, and the scans' uniqueness
/// contract keeps the call unresolved when more than one
/// of them remains. Mirrors the copy of the same name in
/// `interp::call::lookup`.
pub(super) fn impl_self_matches_erased(self_part: &str, self_name: &str) -> bool {
    let key = normalize_impl_self(self_part);
    if key.contains("for<") {
        return false;
    }
    canonical_self_matches(&erase_regions(&key), &normalize_impl_self(self_name))
}

/// The spelling of a type with every lifetime token
/// removed: `'static`, `'a`, `'_` and the like, together
/// with the one space that follows the token in a
/// reference (`&'static u8` renders as `&u8`, `&'a mut u8`
/// as `&mut u8`). This is the erasure a rendered concrete
/// type applies to regions in the positions the canonical
/// spelling keeps -- inside a function pointer's
/// signature above all, where the instance key spells
/// `fn(&'static u8)` and the fat pointer's concrete tag
/// spells `fn(&u8)`. A quote that does not start a
/// lifetime (a character constant's closing quote, an
/// escape) is left as it stands. Mirrors the copy of the same name in
/// `interp::call::lookup`.
pub(super) fn erase_regions(spelling: &str) -> String {
    let chars: Vec<char> = spelling.chars().collect();
    let mut out = String::with_capacity(spelling.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\'' {
            let mut j = i + 1;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '_')
            {
                j += 1;
            }
            // A lifetime token is a non-empty identifier not
            // closed by a second quote (a character constant
            // such as `'a'` keeps both of its quotes).
            if j > i + 1 && chars.get(j) != Some(&'\'') {
                i = j;
                if chars.get(i) == Some(&' ') {
                    i += 1;
                }
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Whether a canonical argument is a generic definition's
/// parameter name standing alone: a single identifier that
/// does not name a primitive type.
fn is_definition_param(arg: &str) -> bool {
    let arg = arg.trim();
    !arg.is_empty()
        && arg.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && arg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !matches!(
            arg,
            "i8" | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "f16"
                | "f32"
                | "f64"
                | "f128"
                | "bool"
                | "char"
                | "str"
        )
}


/// The suffixes that end the driver name of a `Drop` impl:
/// ` as {trait_path}>::{method}` for the two spellings of the
/// trait path (`std::` and `core::`) and the trait's two
/// destructor entry points. `pin_drop` is the same trait's
/// entry point under pin ergonomics: a type that provides it
/// has no `drop` method, and the compiler's glue for dropping
/// the type is a call to it. The four suffixes are constant
/// strings, so testing a name against them allocates nothing.
const DTOR_SUFFIXES: [&str; 4] = [
    " as std::ops::Drop>::drop",
    " as std::ops::Drop>::pin_drop",
    " as core::ops::Drop>::drop",
    " as core::ops::Drop>::pin_drop",
];

/// The head of a destructor name — everything before its
/// [`DTOR_SUFFIXES`] suffix — when `name` ends with one of
/// them. The suffixes are mutually exclusive (none is a tail
/// of another), so the first match is the only match.
fn dtor_name_head(name: &str) -> Option<&str> {
    DTOR_SUFFIXES
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
}

/// Whether the generic-argument group at the start of `rest`
/// (which starts with `<`) is balanced and closes at `rest`'s
/// very end.
fn group_closes_at_end(rest: &str) -> bool {
    let mut depth = 0usize;
    for (i, ch) in rest.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i == rest.len() - 1;
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether `name` is the driver name of `adt_name`'s `Drop` impl:
/// `<{adt_name} as std::ops::Drop>::drop`, with any generic
/// argument list after the type name (the impl of a generic type is
/// recorded with its parameter spellings, e.g. `<probe::G<T> as
/// ...>::drop`). The `core::` spelling of the trait path is
/// accepted as well.
pub(super) fn is_dtor_name(name: &str, adt_name: &str) -> bool {
    let Some(head) = dtor_name_head(name) else {
        return false;
    };
    // The head must be exactly the ADT's own rendering:
    // `<{adt_name}` or `<{adt_name}<args>` with the argument
    // group balanced and closing at the head's very end. A
    // type defined inside the ADT's own items renders
    // `<{adt_name}<..>::method::Local<..>`: its head also
    // starts with `<{adt_name}<` and ends with `>`, but the
    // first group closes long before the end — and the
    // nested type's destructor is not the ADT's, so the
    // resemblance must not attribute it to the ADT.
    let Some(rest) = head
        .strip_prefix('<')
        .and_then(|head| head.strip_prefix(adt_name))
    else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    if !rest.starts_with('<') {
        return false;
    }
    group_closes_at_end(rest)
}

/// The ADT key forms `name` is a destructor of, when it is a
/// destructor name at all: the full self-type rendering (the
/// head's whole contents — the form under which
/// [`is_dtor_name`] accepts the name with `adt_name` equal to
/// it) and, when the head ends with one balanced generic
/// group, the base form before that group (the form under
/// which `is_dtor_name` accepts the name with `adt_name` the
/// generic type's own rendering). At most one base form
/// exists: a group that closes at the head's end cannot
/// contain another group that also closes there, since the
/// inner one would leave the outer group open. The
/// conversion's destructor indexes are keyed by these forms,
/// so a lookup by either spelling of an ADT finds exactly
/// the names `is_dtor_name` accepts for it; the predicate
/// itself stays the authority on which base prefixes qualify.
/// The byte index of the `>` matching the `<` at byte `open`
/// in `s`, or `None` when the group never closes. (The driver's
/// demand pass and the JIT's drop lowering compute the same
/// key with the same helpers.)
fn balanced_group_end(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, ch) in s.char_indices() {
        if i < open {
            continue;
        }
        match ch {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The byte position of the last top-level (outside every
/// `<...>` group) ` as ` separator in `s`, or `None`.
fn top_level_as_pos(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut found = None;
    let mut offset = 0usize;
    let mut rest = s;
    while !rest.is_empty() {
        if depth == 0 && rest.starts_with(" as ") {
            found = Some(offset);
            offset += 4;
            rest = &rest[4..];
            continue;
        }
        let ch = rest.chars().next().expect("non-empty");
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ => {}
        }
        offset += ch.len_utf8();
        rest = &rest[ch.len_utf8()..];
    }
    found
}

/// The canonical key of a rendered type path: every `<...>`
/// group removed, except that a `<X as Trait>` group stands
/// for `X` itself (the rendering of a type whose path passes
/// through an impl). Computed identically from an ADT's
/// rendered name and from a `Drop` impl method's self-type
/// rendering, so the two meet at the bare path -- the driver's
/// `drop_type_key`, which keys the driver's certification of
/// the types with no `Drop` impl (`MirProgram`'s
/// `drop_no_impl_type_keys`).
pub(super) fn drop_type_key(rendered: &str) -> String {
    let mut out = String::with_capacity(rendered.len());
    let mut rest = rendered;
    while !rest.is_empty() {
        if rest.starts_with('<') {
            match balanced_group_end(rest, 0) {
                Some(end) => {
                    let inner = &rest[1..end];
                    if let Some(as_pos) = top_level_as_pos(inner) {
                        out.push_str(&drop_type_key(&inner[..as_pos]));
                    }
                    rest = &rest[end + 1..];
                    continue;
                }
                None => {
                    out.push_str(rest);
                    break;
                }
            }
        }
        let ch = rest.chars().next().expect("non-empty");
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

pub(super) fn dtor_adt_keys(name: &str) -> Vec<&str> {
    let Some(head) = dtor_name_head(name) else {
        return Vec::new();
    };
    let Some(inner) = head.strip_prefix('<') else {
        return Vec::new();
    };
    let mut keys = vec![inner];
    for (i, ch) in inner.char_indices() {
        if ch == '<' && is_dtor_name(name, &inner[..i]) {
            keys.push(&inner[..i]);
            break;
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pre-index implementation of [`is_dtor_name`],
    /// kept as the equivalence reference: it built the
    /// candidate suffixes and the head prefix with `format!`
    /// per call. The current implementation must agree with
    /// it on every input.
    fn is_dtor_name_reference(name: &str, adt_name: &str) -> bool {
        for trait_path in ["std::ops::Drop", "core::ops::Drop"] {
            let suffix = ["drop", "pin_drop"]
                .iter()
                .find_map(|m| name.strip_suffix(&format!(" as {trait_path}>::{m}")));
            let Some(head) = suffix else {
                continue;
            };
            let Some(rest) = head.strip_prefix(&format!("<{adt_name}")) else {
                continue;
            };
            if rest.is_empty() {
                return true;
            }
            if !rest.starts_with('<') {
                continue;
            }
            let mut depth = 0usize;
            let mut closes_at_end = false;
            for (i, ch) in rest.char_indices() {
                match ch {
                    '<' => depth += 1,
                    '>' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            closes_at_end = i == rest.len() - 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if closes_at_end {
                return true;
            }
        }
        false
    }

    /// Synthetic name-table entries: plain and generic ADT
    /// destructors under both trait-path spellings and both
    /// entry points, plus the near-miss shapes the predicate
    /// must reject.
    const NAMES: &[&str] = &[
        "<probe::Plain as std::ops::Drop>::drop",
        "<probe::Plain as core::ops::Drop>::drop",
        "<probe::Plain as std::ops::Drop>::pin_drop",
        "<probe::Plain as core::ops::Drop>::pin_drop",
        "<probe::G<T> as std::ops::Drop>::drop",
        "<probe::G<i32, alloc::string::String> as std::ops::Drop>::drop",
        "<probe::G<probe::H<i32>> as core::ops::Drop>::pin_drop",
        "<probe::G<T>::method::Local as std::ops::Drop>::drop",
        "<probe::G<T>::method::Local<u8> as std::ops::Drop>::drop",
        "<probe::Outer<probe::Inner<T>>::Assoc as std::ops::Drop>::drop",
        "<alloc::vec::Vec<T> as std::ops::Drop>::drop",
        "<probe::G<T> as std::ops::Drop>::drop_in_place",
        "<probe::G<T> as std::ops::Drop>::clone",
        "<probe::G<T> as std::clone::Clone>::clone",
        "probe::G<T>::drop",
        "<probe::G<T> as std::ops::Drop>",
        "<probe::G as std::ops::Drop>::drop",
        "<probe::G<> as std::ops::Drop>::drop",
        "<probe::G<T as std::ops::Drop>::drop",
        "<probe::G<T> as std::ops::Drop>::drop>::drop",
        "probe::Plain",
        "",
        "<",
        "< as std::ops::Drop>::drop",
    ];

    /// ADT spellings probed against every name above: exact
    /// forms, generic bases, nested-type forms, prefixes and
    /// non-matches.
    const ADTS: &[&str] = &[
        "probe::Plain",
        "probe::G",
        "probe::G<T>",
        "probe::G<i32, alloc::string::String>",
        "probe::G<probe::H<i32>>",
        "probe::G<T>::method::Local",
        "probe::G<T>::method::Local<u8>",
        "probe::Outer<probe::Inner<T>>::Assoc",
        "probe::Outer",
        "alloc::vec::Vec",
        "alloc::vec::Vec<T>",
        "probe::",
        "probe::P",
        "probe::PlainX",
        "",
        "T",
    ];

    #[test]
    fn is_dtor_name_matches_the_reference_on_the_corpus() {
        for name in NAMES {
            for adt in ADTS {
                assert_eq!(
                    is_dtor_name(name, adt),
                    is_dtor_name_reference(name, adt),
                    "name={name:?} adt={adt:?}"
                );
            }
        }
    }

    #[test]
    fn dtor_adt_keys_are_exactly_the_accepted_adt_forms() {
        for name in NAMES {
            let keys = dtor_adt_keys(name);
            assert!(keys.len() <= 2, "name={name:?} keys={keys:?}");
            for adt in ADTS {
                assert_eq!(
                    keys.contains(&adt),
                    is_dtor_name(name, adt),
                    "name={name:?} adt={adt:?} keys={keys:?}"
                );
            }
            // Every key the index records must itself be
            // accepted (no phantom attributions).
            for key in &keys {
                assert!(is_dtor_name(name, key), "name={name:?} key={key:?}");
            }
        }
    }
}
