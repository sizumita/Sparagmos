//! `Terminator` / `TerminatorKind`, unwind and call support types (rustc MIR, 1.100.0).
use crate::operand::Operand;
use crate::place::Place;
use crate::rvalue::BinOp;
use crate::statement::SourceInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BasicBlock(pub u32);
impl BasicBlock {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}
impl From<u32> for BasicBlock {
    fn from(v: u32) -> Self {
        Self(v)
    }
}
impl From<usize> for BasicBlock {
    fn from(v: usize) -> Self {
        Self(v as u32)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchTargets {
    pub values: Vec<u128>,
    pub targets: Vec<BasicBlock>,
    pub otherwise: BasicBlock,
}
impl SwitchTargets {
    pub fn new(values: Vec<u128>, targets: Vec<BasicBlock>, otherwise: BasicBlock) -> Self {
        assert_eq!(
            values.len(),
            targets.len(),
            "SwitchTargets values/targets length mismatch"
        );
        Self {
            values,
            targets,
            otherwise,
        }
    }
    pub fn all_targets(&self) -> Vec<BasicBlock> {
        let mut v = self.targets.clone();
        v.push(self.otherwise);
        v
    }
    pub fn target_for_value(&self, value: u128) -> BasicBlock {
        self.values
            .iter()
            .position(|&v| v == value)
            .map(|i| self.targets[i])
            .unwrap_or(self.otherwise)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnwindTerminateReason {
    Generic,
    InCleanup,
}
#[derive(Clone, Debug, PartialEq)]
pub enum UnwindAction {
    Continue,
    Unreachable,
    Terminate(UnwindTerminateReason),
    Cleanup(BasicBlock),
}
impl UnwindAction {
    pub fn cleanup_block(&self) -> Option<BasicBlock> {
        match self {
            Self::Cleanup(b) => Some(*b),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TerminateKind {
    Resume,
    Abort,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallSource {
    Normal,
    OverloadedOperator,
    DivergingOperator,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoroutineKind {
    Async,
    Gen,
    Coroutine,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AssertMessage {
    BoundsCheck {
        len: Box<Operand>,
        index: Box<Operand>,
    },
    Overflow(BinOp, Box<Operand>, Box<Operand>),
    OverflowNeg(Box<Operand>),
    DivisionByZero(Box<Operand>),
    RemainderByZero(Box<Operand>),
    ResumedAfterReturn(CoroutineKind),
    ResumedAfterPanic(CoroutineKind),
    ResumedAfterDrop(CoroutineKind),
    MisalignedPointerDereference {
        required: Box<Operand>,
        found: Box<Operand>,
    },
    NullPointerDereference,
    InvalidEnumConstruction(Box<Operand>),
    Custom(String),
}
impl AssertMessage {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::BoundsCheck { .. } => "BoundsCheck",
            Self::Overflow(..) => "Overflow",
            Self::OverflowNeg(_) => "OverflowNeg",
            Self::DivisionByZero(_) => "DivisionByZero",
            Self::RemainderByZero(_) => "RemainderByZero",
            Self::ResumedAfterReturn(_) => "ResumedAfterReturn",
            Self::ResumedAfterPanic(_) => "ResumedAfterPanic",
            Self::ResumedAfterDrop(_) => "ResumedAfterDrop",
            Self::MisalignedPointerDereference { .. } => "MisalignedPointerDereference",
            Self::NullPointerDereference => "NullPointerDereference",
            Self::InvalidEnumConstruction(_) => "InvalidEnumConstruction",
            Self::Custom(_) => "Custom",
        }
    }
}

/// The role of one operand of an [`TerminatorKind::InlineAsm`], as
/// recovered by the driver from Stable MIR (whose public operand
/// struct keeps only the value/place pair; the kind and the
/// register come from its raw representation string).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmOperandKind {
    In,
    Out,
    InOut,
    Const,
    Sym,
    Label,
}

/// One operand of an [`TerminatorKind::InlineAsm`], with the facts
/// the executors need about it.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineAsmOperand {
    pub kind: AsmOperandKind,
    /// True when the operand is bound to a register *class*
    /// (`reg`, `reg_byte`, ...); false for an explicit register
    /// (`"eax"`). Only class operands are ever classified as
    /// evaluable: an explicit register could alias another operand
    /// or a register the template names literally, and the virtual
    /// register file does not model either.
    pub reg_class: bool,
    /// The width in bits of the operand's type, as determined by
    /// the driver; 0 when the type is not a plain integer, `bool`
    /// or `char` type. Such an operand keeps the whole terminator
    /// unsupported unless the template has no real instructions.
    pub width: u32,
    /// For [`AsmOperandKind::Const`]: the constant's bits, masked
    /// to `width`. `None` for every other kind, and for constants
    /// the driver could not read as an integer literal.
    pub const_bits: Option<u64>,
    pub in_value: Option<Operand>,
    pub out_place: Option<Place>,
    /// For an operand bound to an explicit register (`reg:
    /// Reg(X86(ax))` in the raw representation): the register's
    /// name as the driver read it (`"ax"`, `"di"`, `"xmm0"`, ...).
    /// `None` for register-class operands and non-register kinds.
    pub reg_name: Option<String>,
    /// For a [`AsmOperandKind::Sym`] operand: the name of the
    /// item it denotes, as rendered in the raw representation
    /// (`SymFn { value: foo }`, `SymStatic { value: BAR }`).
    pub static_name: Option<String>,
    /// For a [`AsmOperandKind::Label`] operand: the operand's
    /// index into the terminator's `targets` list, as read from
    /// the raw representation (`Label { target_index: N }`).
    /// `None` when the driver could not restore the terminator's
    /// label blocks, which keeps any program that would jump
    /// outside the evaluable class.
    pub label_index: Option<usize>,
    /// For a [`AsmOperandKind::Sym`] operand the driver resolved
    /// to a function with a fully scalar signature under a
    /// modelled register-passing ABI: the signature a `call`
    /// step executes through. `None` for every other operand.
    pub call_sig: Option<AsmCallSig>,
    /// For an `In` operand whose value is a function pointer (or
    /// a function item) with a fully scalar register-passing
    /// signature: the signature *shape* a `call` step through the
    /// register executes through. Unlike [`Self::call_sig`] it
    /// carries no callee name (the name field is empty): the
    /// callee is the operand's runtime value, which the executor
    /// resolves when the step runs. `None` for every other
    /// operand.
    pub fn_call_sig: Option<AsmCallSig>,
    /// For a [`AsmOperandKind::Sym`] operand denoting a static:
    /// the static's display name as the driver read it from the
    /// operand. A `lea` step that materializes the static's
    /// address carries this name; the interpreter resolves it
    /// to its static key (whose disambiguating suffix only
    /// conversion knows). `None` for sym operands denoting
    /// functions and for every other kind.
    pub static_key: Option<String>,
}

/// The register-passing ABI family of an [`AsmCallSig`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmAbi {
    /// System V AMD64 — also the `C` and `System` ABIs on
    /// x86_64 Unix: integer arguments in rdi, rsi, rdx, rcx,
    /// r8, r9; float arguments in xmm0..=xmm7; the return value
    /// in rax (integer) or xmm0 (float).
    SysV64,
    /// Microsoft x64: arguments by position — integers in rcx,
    /// rdx, r8, r9, floats in xmm0..=xmm3; the return value in
    /// rax (integer) or xmm0 (float).
    Win64,
    /// AAPCS64 (the AArch64 procedure call standard): integer
    /// arguments in x0..=x7, float arguments in v0..=v7, the
    /// return value in x0 (integer) or v0 (float). A signature
    /// carries this family only for a call an AArch64 asm block
    /// makes (`bl`): the classifier rewrites the family of the
    /// signature the driver resolved, because the block's own
    /// register expectations are AAPCS64's whatever target the
    /// signature was resolved under.
    Aapcs64,
}

/// One scalar of an [`AsmCallSig`]: a value that travels in one
/// register of the ABI's argument or return sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmScalar {
    /// An integer scalar of `width` bits (8, 16, 32 or 64).
    Int { width: u32, signed: bool },
    /// A `bool`: one byte in an integer register.
    Bool,
    /// A float of `width` bits (32 or 64) in an xmm register.
    Float { width: u32 },
}

/// The signature of a function an asm `call` step invokes: the
/// callee's program name, its register-passing ABI family, and
/// the scalar classification of its parameters and return value.
/// The driver resolves it for `Sym` operands denoting a function
/// whose signature is fully scalar and register-passed; anything
/// else (an aggregate parameter, a stack-passed argument, an
/// unmodelled ABI, an ambiguous name) leaves the operand without
/// a signature, and a `call` step naming it stays outside the
/// evaluable class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsmCallSig {
    pub name: String,
    pub abi: AsmAbi,
    pub params: Vec<AsmScalar>,
    pub ret: Option<AsmScalar>,
}

/// An architectural x86-64 register, named literally by an asm
/// template or bound by an explicit-register operand: a
/// general-purpose register or an xmm register at one access
/// width. `index` is the register-file position: 0..16 are rax,
/// rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8..=r15; 16..48 are
/// xmm0..=xmm31. `width` is the access width in bits (8, 16, 32
/// or 64); `high` selects the bits 8..16 form (`ah`..`bh`) and
/// is only set at width 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArchReg {
    pub index: u8,
    pub width: u32,
    pub high: bool,
}

/// The register-file index of the architectural register an
/// explicit-register operand's raw name denotes (`ax`, `di`,
/// `r8`, `xmm0`): the raw name is the register's identity at
/// whatever width the source spelled it — the operand's own
/// `width` field gives the access size. `None` for registers
/// the register file does not model (mask, MMX, x87, ...): an
/// operand naming one can only be an inert clobber.
pub fn arch_reg_index(name: &str) -> Option<u8> {
    // The raw representation names the register at the width
    // the source spelled it (`al`, `ax`, `eax`, `rax` are all
    // register 0): any width spelling identifies the register,
    // and the operand's own `width` field gives the access size.
    arch_reg_named(name).map(|reg| reg.index)
}

/// An AArch64 register named by an operand or a template
/// (`x0`..=`x30`, `w0`..=`w30`, `v0`..=`v31` and the vector
/// element forms `b0`, `h0`, `s0`, `d0`, `q0`, ...): the general
/// registers take their own number as the register-file index
/// and the vector registers share the vector half of the file
/// (index 16 + number, the layout the x86 xmm registers use —
/// an AArch64 block never names an xmm register, and the
/// classifier rejects a block whose AArch64 general registers
/// x16..=x30 would alias its vector registers). `None` for
/// anything else (`sp`, `xzr`, system registers, ...).
fn aarch64_reg_named(name: &str) -> Option<ArchReg> {
    let prefix = name.chars().next()?;
    let digits = &name[prefix.len_utf8()..];
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: u8 = digits.parse().ok()?;
    let (index, width) = match prefix {
        'x' if n <= 30 => (n, 64),
        'w' if n <= 30 => (n, 32),
        'v' if n <= 31 => (16 + n, 64),
        'b' if n <= 31 => (16 + n, 8),
        'h' if n <= 31 => (16 + n, 16),
        's' if n <= 31 => (16 + n, 32),
        'd' if n <= 31 => (16 + n, 64),
        'q' if n <= 31 => (16 + n, 64),
        _ => return None,
    };
    Some(ArchReg {
        index,
        width,
        high: false,
    })
}

/// Whether `name` is an AArch64 general register (`x0`..=`x30`
/// or `w0`..=`w30`): the classifier's alias gate tells these
/// apart from the vector forms, whose register-file indices
/// overlap the general registers numbered 16 and above.
fn aarch64_gp_name(name: &str) -> bool {
    let Some(prefix) = name.chars().next() else {
        return false;
    };
    let digits = &name[prefix.len_utf8()..];
    matches!(prefix, 'x' | 'w')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && digits.parse::<u8>().is_ok_and(|n| n <= 30)
}

/// Whether `name` is an AArch64 vector register form (`v0`..=
/// `v31`, `b0`, `h0`, `s0`, `d0`, `q0`, ...).
fn aarch64_vec_name(name: &str) -> bool {
    let Some(prefix) = name.chars().next() else {
        return false;
    };
    let digits = &name[prefix.len_utf8()..];
    matches!(prefix, 'v' | 'b' | 'h' | 's' | 'd' | 'q')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && digits.parse::<u8>().is_ok_and(|n| n <= 31)
}

/// An architectural register as named literally in a template
/// (`rax`, `eax`, `ax`, `al`, `ah`, `r8d`, `xmm0`, ...): the
/// name fixes both the register and the access width. An xmm
/// name carries no width in the name itself; it is reported at
/// 64 bits and the instruction parser narrows it for the
/// `movd` form.
pub fn arch_reg_named(name: &str) -> Option<ArchReg> {
    if let Some(reg) = aarch64_reg_named(name) {
        return Some(reg);
    }
    const GP64: [&str; 8] = ["rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi"];
    const GP32: [&str; 8] = ["eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi"];
    const GP16: [&str; 8] = ["ax", "cx", "dx", "bx", "sp", "bp", "si", "di"];
    const GP8L: [&str; 8] = ["al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil"];
    const GP8H: [&str; 4] = ["ah", "ch", "dh", "bh"];
    for (names, width, high) in [
        (&GP64[..], 64u32, false),
        (&GP32[..], 32, false),
        (&GP16[..], 16, false),
        (&GP8L[..], 8, false),
        (&GP8H[..], 8, true),
    ] {
        if let Some(i) = names.iter().position(|&n| n == name) {
            return Some(ArchReg {
                index: i as u8,
                width,
                high,
            });
        }
    }
    if let Some(rest) = name.strip_prefix('r') {
        let (digits, width) = if let Some(d) = rest.strip_suffix('d') {
            (d, 32)
        } else if let Some(d) = rest.strip_suffix('w') {
            (d, 16)
        } else if let Some(d) = rest.strip_suffix('b') {
            (d, 8)
        } else {
            (rest, 64)
        };
        if let Ok(n) = digits.parse::<u8>() {
            if (8..=15).contains(&n) {
                return Some(ArchReg {
                    index: n,
                    width,
                    high: false,
                });
            }
        }
    }
    if let Some(rest) = name.strip_prefix("xmm") {
        if let Ok(n) = rest.parse::<u8>() {
            if n < 32 {
                return Some(ArchReg {
                    index: 16 + n,
                    width: 64,
                    high: false,
                });
            }
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
pub enum TerminatorKind {
    Goto {
        target: BasicBlock,
    },
    SwitchInt {
        discr: Operand,
        targets: SwitchTargets,
    },
    Resume,
    Terminate(TerminateKind),
    Return,
    Unreachable,
    Drop {
        place: Place,
        target: BasicBlock,
        unwind: UnwindAction,
        replace: bool,
    },
    Call {
        func: Operand,
        args: Vec<Operand>,
        destination: Place,
        target: Option<BasicBlock>,
        unwind: UnwindAction,
        call_source: CallSource,
    },
    Assert {
        cond: Operand,
        expected: bool,
        msg: Box<AssertMessage>,
        target: BasicBlock,
        unwind: UnwindAction,
    },
    Yield {
        value: Operand,
        resume: BasicBlock,
        resume_arg: Place,
        drop: Option<BasicBlock>,
    },
    CoroutineDrop,
    FalseEdge {
        real_target: BasicBlock,
        imaginary_target: BasicBlock,
    },
    FalseUnwind {
        real_target: BasicBlock,
        unwind: UnwindAction,
    },
    InlineAsm {
        template: String,
        operands: Vec<InlineAsmOperand>,
        options: String,
        destination: Option<BasicBlock>,
        /// The terminator's full successor list as rustc orders
        /// it — the fallthrough `destination` first (when there
        /// is one), then the asm-goto label blocks in operand
        /// order — restored structurally by the driver, because
        /// Stable MIR does not publish the label blocks (see
        /// [`InlineAsmOperand::label_index`]). For a terminator
        /// without label operands this is just the destination
        /// (or empty); it is empty altogether in hand-built
        /// bodies, where `destination` alone stands.
        targets: Vec<BasicBlock>,
        unwind: UnwindAction,
    },
    TailCall {
        func: Operand,
        args: Vec<Operand>,
    },
}
/// Whether an `InlineAsm` terminator is a **no-op**: executing it
/// has no observable effect, so an executor may step over it.
///
/// The template, with block comments (`/* ... */`), line comments
/// (`// ...`) and operand placeholders (`{...}`) removed, must consist
/// only of empty pieces and `nop` instructions (separated by `;` or
/// newlines), and the options must not contain `NORETURN` (a
/// noreturn block never reaches its destination, so stepping over it
/// would invent a continuation the program does not have). Anything
/// else — real instructions, port I/O, fences, `cpuid` — has effects
/// this predicate does not model, and the caller keeps it an explicit
/// error at execution time. Conversion is faithful regardless of
/// this predicate: the driver carries every asm block into the
/// structured form, and the classification lives here, with the
/// executors that consume it.
pub fn inline_asm_is_noop(template: &str, options: &str) -> bool {
    if options.contains("NORETURN") {
        return false;
    }
    let template: &str = &inline_asm_template_text(template);
    let mut stripped = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("/*") {
        stripped.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => {
                rest = "";
                break;
            }
        }
    }
    stripped.push_str(rest);
    let mut body = String::with_capacity(stripped.len());
    for line in stripped.lines() {
        body.push_str(line.split("//").next().unwrap_or(""));
        body.push('\n');
    }
    let mut depth = 0usize;
    let mut visible = String::with_capacity(body.len());
    for c in body.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => visible.push(c),
            _ => {}
        }
    }
    visible
        .split([';', '\n'])
        .all(|piece| piece.trim().is_empty() || piece.trim().eq_ignore_ascii_case("nop"))
}

/// The literal instruction text of an asm template. Stable MIR
/// renders the template as the Debug form of a
/// `Vec<InlineAsmTemplatePiece>` (`[String("nop")]`,
/// `[String("mov "), Placeholder { .. }, String("")]`): the
/// `String("...")` pieces are the literal text and the placeholders
/// are operand references, which contribute no instruction text.
/// A template that is not in that form (hand-built programs) is
/// taken as the literal text itself.
fn inline_asm_template_text(template: &str) -> String {
    let t = template.trim();
    if !t.starts_with('[') {
        return template.to_string();
    }
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find("String(\"") {
        let start = i + "String(\"".len();
        let mut chars = rest[start..].chars();
        let mut consumed = 0usize;
        loop {
            match chars.next() {
                None => break,
                Some('\\') => {
                    if let Some(c) = chars.next() {
                        out.push(match c {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            other => other,
                        });
                        consumed += 1 + c.len_utf8();
                    }
                }
                Some('"') => {
                    consumed += 1;
                    break;
                }
                Some(c) => {
                    out.push(c);
                    consumed += c.len_utf8();
                }
            }
        }
        rest = &rest[start + consumed..];
    }
    out
}

/// One source operand of a classified asm instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmSrc {
    /// A template placeholder: an index into the terminator's
    /// operands, with the placeholder's size modifier (`e` = low
    /// 32 bits, `x` = low 16, `l` = low 8, `h` = bits 8..16), when
    /// the template spelled one.
    Reg(usize, Option<char>),
    /// An integer immediate, as raw bits.
    Imm(u64),
    /// An architectural register named literally by the template
    /// (`mov rcx, rax`): read from the register file at the
    /// register's access width.
    Arch(ArchReg),
}

/// The destination of a classified asm instruction whose target
/// may be an architectural register rather than an operand slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmDst {
    Operand(usize, Option<char>),
    Arch(ArchReg),
}

/// The binary operations of a classified asm program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmBinOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Sar,
}

/// The unary operations of a classified asm program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmUnOp {
    Neg,
    Not,
    Inc,
    Dec,
}

/// A condition code a `setcc` instruction tests, over the flag
/// state a preceding `test` / `cmp` (or arithmetic) step left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmCond {
    /// Equal / zero (`sete` / `setz`): ZF = 1.
    E,
    /// Not equal / not zero (`setne` / `setnz`): ZF = 0.
    Ne,
    /// Below / carry (`setb` / `setc` / `setnae`): CF = 1.
    B,
    /// Above or equal / no carry (`setae` / `setnb` / `setnc`): CF = 0.
    Ae,
    /// Less (`setl` / `setnge`): SF != OF.
    L,
    /// Greater or equal (`setge` / `setnl`): SF = OF.
    Ge,
    /// Less or equal (`setle` / `setng`): ZF = 1 or SF != OF.
    Le,
    /// Greater (`setg` / `setnle`): ZF = 0 and SF = OF.
    G,
    /// Above (`seta` / `setnbe`): CF = 0 and ZF = 0.
    A,
    /// Below or equal (`setbe` / `setna`): CF = 1 or ZF = 1.
    Be,
    /// Sign (`sets`): SF = 1.
    S,
    /// No sign (`setns`): SF = 0.
    Ns,
    /// Overflow (`seto`): OF = 1.
    O,
    /// No overflow (`setno`): OF = 0.
    No,
    /// Parity (`setp` / `setpe`): PF = 1.
    P,
    /// No parity (`setnp` / `setpo`): PF = 0.
    Np,
}

/// A memory operand of a classified asm program: a base
/// register (an operand slot or an architectural register), an
/// optional index register (scale 1) and a signed displacement,
/// accessed at `size` bytes (the width a size prefix such as
/// `qword ptr` spelled, or the destination's width).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsmMem {
    pub base: AsmSrc,
    pub index: Option<AsmSrc>,
    pub disp: i64,
    pub size: u32,
}

/// The relocation part of a static an AArch64 asm instruction
/// completes the address of: the part an `add` instruction adds
/// to the value a preceding instruction established for the
/// static (its page for `#:lo12:`, its thread-pointer-relative
/// offset for `:tprel_hi12:` / `:tprel_lo12_nc:`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmSymPart {
    /// `#:lo12:{sym}`: the low 12 bits of the static's address,
    /// completing an `adrp` page address.
    Lo12,
    /// `:tprel_hi12:{sym}`: the high bits of the static's
    /// offset from the thread pointer, applied to the value an
    /// `mrs ..., TPIDR_EL0` established.
    TprelHi12,
    /// `:tprel_lo12_nc:{sym}`: the low 12 bits of the static's
    /// thread-pointer offset, completing a `:tprel_hi12:` add.
    TprelLo12Nc,
    /// `{sym}@tpoff` (x86_64): the static's whole offset from
    /// the thread pointer in one relocation, completing the
    /// value a `mov ..., fs:[0]` established — the x86
    /// counterpart of the `:tprel_*:` pair.
    Tpoff,
}

/// One instruction of a classified asm program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AsmStep {
    /// A `nop` instruction: no effect. Classification drops these
    /// from the program; the variant exists so the parser can
    /// report one.
    Nop,
    Mov {
        dst: usize,
        dst_mod: Option<char>,
        src: AsmSrc,
    },
    Bin {
        op: AsmBinOp,
        dst: usize,
        dst_mod: Option<char>,
        src: AsmSrc,
    },
    Un {
        op: AsmUnOp,
        dst: usize,
        dst_mod: Option<char>,
    },
    /// A `mov` (or `movd` / `movq`) to an architectural register.
    MovArch {
        dst: ArchReg,
        src: AsmSrc,
    },
    /// A binary operation on an architectural register.
    BinArch {
        op: AsmBinOp,
        dst: ArchReg,
        src: AsmSrc,
    },
    /// A unary operation on an architectural register.
    UnArch {
        op: AsmUnOp,
        dst: ArchReg,
    },
    /// A `lea` instruction: address arithmetic only. The bracket
    /// expression is one register (an operand slot or an
    /// architectural register) plus a signed displacement; no
    /// memory is read.
    Lea {
        dst: AsmDst,
        base: AsmSrc,
        disp: i64,
    },
    /// An unconditional jump to one of the terminator's label
    /// blocks (an asm-goto label operand): the block's outputs
    /// are written back, then control transfers there. Always
    /// the last step of its program.
    Jump {
        target: BasicBlock,
    },
    /// A `call` to the function a `sym` operand denotes, through
    /// its register-passing signature: the arguments are
    /// gathered from the architectural register file, the callee
    /// runs to completion, and its return value is scattered
    /// back into the file.
    Call {
        sig: AsmCallSig,
    },
    /// A `call` through a register operand holding a function
    /// pointer: the callee's name is the operand's runtime
    /// value; `sig` is the signature *shape* the driver resolved
    /// from the operand's function-pointer type (its `name`
    /// field is empty and is replaced by the runtime callee at
    /// execution time).
    CallReg {
        idx: usize,
        sig: AsmCallSig,
    },
    /// A `test` instruction: compute the flag state from
    /// `left & src` at the width of `left`. Neither operand is
    /// written.
    Test {
        left: AsmSrc,
        src: AsmSrc,
    },
    /// A `cmp` instruction: compute the flag state from
    /// `left - src` at the width of `left`. Neither operand is
    /// written.
    Cmp {
        left: AsmSrc,
        src: AsmSrc,
    },
    /// A `setcc` instruction: write the byte 1 to the
    /// destination when the condition holds over the current
    /// flag state, 0 otherwise. Only the destination's low byte
    /// is written.
    SetCc {
        cond: AsmCond,
        dst: AsmDst,
    },
    /// A `lea` that materializes the address of the static a
    /// `sym` operand denotes (the `[rip + {sym}]` form): the
    /// destination receives the static's address under the
    /// interpreter's address pricing for its program key.
    LeaSym {
        dst: AsmDst,
        /// The static's display name as the driver read it from
        /// the operand; the executor resolves it to the
        /// program's static key (which adds a disambiguating
        /// suffix when several definitions share the name).
        static_name: String,
    },
    /// An AArch64 `adrp` instruction: the destination receives
    /// the address of the static a `sym` operand denotes. The
    /// register model prices a static's address as one value,
    /// not as a page plus an offset, so the step delivers the
    /// full address and the `#:lo12:` add that completes the
    /// pair is the identity on it (see [`AsmStep::AddSymPart`]).
    AdrpSym {
        dst: AsmDst,
        /// The static's display name, as in [`AsmStep::LeaSym`].
        static_name: String,
    },
    /// An AArch64 `add` whose last operand is a relocation part
    /// of a `sym` static (`#:lo12:{sym}`, `:tprel_hi12:{sym}`,
    /// `:tprel_lo12_nc:{sym}`), or an x86_64 `lea` whose bracket
    /// adds a `{sym}@tpoff` term to a base register: the
    /// destination receives the static's address when the source
    /// holds the value the part completes — the static's own
    /// address (the `adrp` pair, where the add is the identity)
    /// or the thread pointer (the `mrs` / `:tprel_*:` sequence,
    /// or the `mov ..., fs:[0]` / `@tpoff` sequence, for a
    /// thread-local static, where the completed address is the
    /// executing thread's storage for the static). Anything
    /// else in the source is outside the class at execution
    /// time (a named error, never a fabricated address).
    AddSymPart {
        dst: AsmDst,
        src: AsmSrc,
        /// The static's display name, as in [`AsmStep::LeaSym`].
        static_name: String,
        part: AsmSymPart,
    },
    /// A thread-pointer read — an AArch64 `mrs {dst},
    /// TPIDR_EL0` or an x86_64 `mov {dst}, qword ptr fs:[0]`:
    /// the destination receives the thread pointer — the base
    /// the `:tprel_*:` adds (or the `@tpoff` lea) complete into
    /// a thread-local static's address. The value itself is
    /// only ever the source of an [`AsmStep::AddSymPart`] step;
    /// the executor tracks it as provenance, not as bits.
    MrsTlsBase { dst: AsmDst },
    /// An AArch64 `fcvt` instruction: convert the float in the
    /// source register between the two widths the template's
    /// operand modifiers (or the operands' own types) fix —
    /// `h` = 16, `s` = 32, `d` = 64 — and write the result's
    /// bits to the destination operand. The conversion is the
    /// IEEE 754 one (round-to-nearest-even), computed through
    /// `f64`, which is exact for every width pair here.
    Fcvt {
        dst: usize,
        dst_width: u32,
        src: AsmSrc,
        src_width: u32,
    },
    Ret,
    /// A local label definition (`.L7:`): a no-op step a
    /// `JumpLabel` step may transfer control to.
    Label { name: String },
    /// A jump to a local label of the same template, taken
    /// unconditionally (`jmp`) or when `cond` holds over the
    /// current flag state (`je`, `jae`, ...).
    JumpLabel { cond: Option<AsmCond>, label: String },
    /// A load: read `mem.size` bytes at the effective address
    /// and write them (zero-extended) to the destination.
    Load { dst: AsmDst, mem: AsmMem },
    /// A store: write the low `mem.size` bytes of the source
    /// at the effective address.
    Store { mem: AsmMem, src: AsmSrc },
    /// A 128-bit vector store (`movaps`): write the source
    /// register's low 64 bits at the effective address and zero
    /// in the high 64 bits (the register file models only the
    /// low half of a vector register).
    StoreVec { mem: AsmMem, src: AsmSrc },
    /// A binary operation whose source is memory: the
    /// destination is read, combined with the loaded value at
    /// the destination's width, and written back.
    BinMem { op: AsmBinOp, dst: AsmDst, mem: AsmMem },
    /// A `lea` over a base register, an optional index register
    /// and a displacement.
    LeaFull {
        dst: AsmDst,
        base: AsmSrc,
        index: Option<AsmSrc>,
        disp: i64,
    },
    /// A `push`: decrement `rsp` by 8 and store the source
    /// there.
    Push { src: AsmSrc },
    /// A `pop`: load 8 bytes at `rsp`, write the destination
    /// and increment `rsp` by 8.
    Pop { dst: AsmDst },
    /// A `jmp` to the function a `sym` operand denotes: a tail
    /// call through its register-passing signature; the
    /// enclosing function returns whatever the callee leaves.
    TailCall { sig: AsmCallSig },
}

/// An inline-asm template classified as evaluable by
/// [`inline_asm_program`]: a straight-line sequence of register
/// operations over the terminator's operands. An empty `steps`
/// list is the step-over class (the template held no real
/// instructions: empty, comment-only or `nop`-only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsmProgram {
    pub steps: Vec<AsmStep>,
    /// The terminator has no destination and the program's last
    /// step is `Ret` (the naked-function shape): after the steps
    /// and the output write-back, execution returns from the
    /// enclosing function.
    pub returns: bool,
}

/// One piece of an asm template: literal instruction text, or an
/// operand placeholder.
#[derive(Clone, Debug, PartialEq)]
enum AsmPiece {
    Text(String),
    Placeholder(usize, Option<char>),
}

/// Split a template into literal text and placeholders. Accepts
/// both the Stable MIR Debug form (`[String("..."), Placeholder {
/// operand_idx: N, modifier: Some('e'), .. }, ...]`) and the
/// plain-text form hand-built programs use, where placeholders are
/// written `{N}`, `{N:modifier}` or `{}` (the next unnamed index).
fn asm_pieces(template: &str) -> Vec<AsmPiece> {
    let t = template.trim();
    if t.starts_with('[') {
        asm_pieces_debug_form(t)
    } else {
        asm_pieces_plain_form(template)
    }
}

fn asm_pieces_debug_form(t: &str) -> Vec<AsmPiece> {
    let bytes = t.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if t[i..].starts_with("String(\"") {
            let start = i + "String(\"".len();
            let mut text = String::new();
            let mut j = start;
            let chars: Vec<(usize, char)> = t[start..].char_indices().collect();
            let mut k = 0usize;
            while k < chars.len() {
                let (off, c) = chars[k];
                j = start + off + c.len_utf8();
                match c {
                    '\\' => {
                        if let Some(&(_, esc)) = chars.get(k + 1) {
                            text.push(match esc {
                                'n' => '\n',
                                't' => '\t',
                                'r' => '\r',
                                other => other,
                            });
                            j = start + chars[k + 1].0 + esc.len_utf8();
                            k += 2;
                        } else {
                            k += 1;
                        }
                    }
                    '"' => {
                        break;
                    }
                    _ => {
                        text.push(c);
                        k += 1;
                    }
                }
            }
            out.push(AsmPiece::Text(text));
            i = j;
        } else if t[i..].starts_with("Placeholder") {
            let Some(open) = t[i..].find('{') else {
                break;
            };
            let Some(close) = t[i + open..].find('}') else {
                break;
            };
            let inner = &t[i + open + 1..i + open + close];
            let idx = inner.split("operand_idx:").nth(1).and_then(|rest| {
                rest.trim()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<usize>()
                    .ok()
            });
            let modifier = inner.split("modifier:").nth(1).and_then(|rest| {
                let rest = rest.trim();
                if rest.starts_with("None") {
                    None
                } else if rest.starts_with("Some('") {
                    rest.chars().nth(6)
                } else {
                    None
                }
            });
            if let Some(idx) = idx {
                out.push(AsmPiece::Placeholder(idx, modifier));
            }
            i = i + open + close + 1;
        } else {
            i += t[i..].chars().next().map_or(1, |c| c.len_utf8());
        }
    }
    out
}

fn asm_pieces_plain_form(template: &str) -> Vec<AsmPiece> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut unnamed = 0usize;
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '{' {
            if chars.get(i + 1) == Some(&'{') {
                text.push('{');
                i += 2;
                continue;
            }
            // Try `{N}`, `{N:mod}` or `{}`.
            let mut j = i + 1;
            let mut digits = String::new();
            while j < chars.len() && chars[j].is_ascii_digit() {
                digits.push(chars[j]);
                j += 1;
            }
            let mut modifier = None;
            let mut ok = true;
            if chars.get(j) == Some(&':') {
                j += 1;
                let start = j;
                while j < chars.len() && chars[j] != '}' {
                    j += 1;
                }
                let mod_str: String = chars[start..j].iter().collect();
                if mod_str.chars().count() == 1 {
                    modifier = mod_str.chars().next();
                } else {
                    ok = false;
                }
            }
            if ok && chars.get(j) == Some(&'}') {
                if !text.is_empty() {
                    out.push(AsmPiece::Text(std::mem::take(&mut text)));
                }
                let idx = if digits.is_empty() {
                    let v = unnamed;
                    unnamed += 1;
                    v
                } else {
                    digits.parse::<usize>().unwrap_or(usize::MAX)
                };
                out.push(AsmPiece::Placeholder(idx, modifier));
                i = j + 1;
                continue;
            }
            text.push('{');
            i += 1;
        } else if chars[i] == '}' && chars.get(i + 1) == Some(&'}') {
            text.push('}');
            i += 2;
        } else {
            text.push(chars[i]);
            i += 1;
        }
    }
    if !text.is_empty() {
        out.push(AsmPiece::Text(text));
    }
    out
}

/// The pieces of a template with comments removed. A placeholder
/// inside a comment is substituted text in the rendered assembly
/// and has no effect there, so it is dropped with the comment.
fn asm_stream(template: &str) -> Vec<AsmPiece> {
    let mut out: Vec<AsmPiece> = Vec::new();
    let mut block_comment = false;
    let mut line_comment = false;
    // Whether the current line already holds a non-whitespace
    // character or a placeholder: a `#` opens a comment only at
    // the start of a line (the x86 template style), never in
    // operand position, where a `#` is the AArch64 relocation
    // prefix (`#:lo12:`) instead.
    let mut line_has_content = false;
    for piece in asm_pieces(template) {
        match piece {
            AsmPiece::Placeholder(..) => {
                if !block_comment && !line_comment {
                    line_has_content = true;
                    out.push(piece);
                }
            }
            AsmPiece::Text(text) => {
                let chars: Vec<char> = text.chars().collect();
                let mut cur = String::new();
                let mut i = 0usize;
                while i < chars.len() {
                    if block_comment {
                        if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                            block_comment = false;
                            i += 2;
                        } else {
                            i += 1;
                        }
                        continue;
                    }
                    if line_comment {
                        if chars[i] == '\n' {
                            line_comment = false;
                            line_has_content = false;
                            cur.push('\n');
                        }
                        i += 1;
                        continue;
                    }
                    if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                        block_comment = true;
                        i += 2;
                        continue;
                    }
                    if chars[i] == '/' && chars.get(i + 1) == Some(&'/') {
                        line_comment = true;
                        i += 2;
                        continue;
                    }
                    if chars[i] == '#' && !line_has_content {
                        line_comment = true;
                        i += 1;
                        continue;
                    }
                    if chars[i] == '\n' {
                        line_has_content = false;
                    } else if !chars[i].is_whitespace() {
                        line_has_content = true;
                    }
                    cur.push(chars[i]);
                    i += 1;
                }
                if !cur.is_empty() {
                    out.push(AsmPiece::Text(cur));
                }
            }
        }
    }
    out
}

/// Split the comment-free stream into instructions (separated by
/// `;` or newlines). Each instruction is rendered as text with
/// placeholders replaced by `\u{1}<idx>[:<mod>]\u{2}` sentinels.
fn asm_instructions(template: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for piece in asm_stream(template) {
        match piece {
            AsmPiece::Text(text) => {
                for c in text.chars() {
                    if c == ';' || c == '\n' {
                        out.push(std::mem::take(&mut cur));
                    } else {
                        cur.push(c);
                    }
                }
            }
            AsmPiece::Placeholder(idx, modifier) => {
                cur.push('\u{1}');
                cur.push_str(&idx.to_string());
                if let Some(m) = modifier {
                    cur.push(':');
                    cur.push(m);
                }
                cur.push('\u{2}');
            }
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Parse an integer immediate: an optional sign, then a decimal,
/// `0x`, `0b` or `0o` literal. Returns the raw bits.
fn asm_immediate(text: &str) -> Option<u64> {
    let (neg, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (radix, digits) = if let Some(d) = digits.strip_prefix("0x") {
        (16, d)
    } else if let Some(d) = digits.strip_prefix("0b") {
        (2, d)
    } else if let Some(d) = digits.strip_prefix("0o") {
        (8, d)
    } else {
        (10, digits)
    };
    if digits.is_empty() {
        return None;
    }
    let v = i128::from_str_radix(digits, radix).ok()?;
    let v = if neg { -v } else { v };
    Some(v as u64)
}

/// Parse one operand token of an instruction: a placeholder
/// sentinel or an immediate. Anything else (a literal register
/// name, a memory reference, a label) is outside the class.
fn asm_src(token: &str, operands: &[InlineAsmOperand]) -> Option<AsmSrc> {
    let token = token.trim();
    if let Some(inner) = token
        .strip_prefix('\u{1}')
        .and_then(|t| t.strip_suffix('\u{2}'))
    {
        let (idx, modifier) = match inner.split_once(':') {
            Some((n, m)) => {
                let mut cs = m.chars();
                let c = cs.next()?;
                if cs.next().is_some() {
                    return None;
                }
                (n.parse::<usize>().ok()?, Some(c))
            }
            None => (inner.parse::<usize>().ok()?, None),
        };
        if idx >= operands.len() {
            return None;
        }
        if let Some(m) = modifier {
            if !matches!(m, 'e' | 'x' | 'l' | 'h') {
                return None;
            }
        }
        // A label or sym operand is not a value source: labels
        // are jump targets and syms are call targets, each read
        // by its own instruction arm. A function-pointer operand
        // is not a value source either: its slot carries no bits
        // (the executor resolves the callee by name), so only a
        // `call` step may consume it.
        if matches!(
            operands[idx].kind,
            AsmOperandKind::Label | AsmOperandKind::Sym
        ) || operands[idx].fn_call_sig.is_some()
        {
            return None;
        }
        return Some(AsmSrc::Reg(idx, modifier));
    }
    if token.contains('\u{1}') {
        // A placeholder fused with literal text (e.g. `[{}]` or
        // `x{}`) is a memory reference or a sized register name:
        // outside the class.
        return None;
    }
    if let Some(reg) = arch_reg_named(token) {
        return Some(AsmSrc::Arch(reg));
    }
    asm_immediate(token).map(AsmSrc::Imm)
}

/// The operand index a lone placeholder token names, when the
/// token is exactly one placeholder sentinel (the shape a `jmp`
/// or `call` target takes).
fn asm_placeholder_idx(token: &str) -> Option<usize> {
    let inner = token
        .trim()
        .strip_prefix('\u{1}')
        .and_then(|t| t.strip_suffix('\u{2}'))?;
    if inner.contains(':') {
        return None;
    }
    inner.parse::<usize>().ok()
}

/// The operand index and modifier a lone placeholder token
/// names, when the token is exactly one placeholder sentinel.
/// Unlike [`asm_placeholder_idx`] any single-character modifier
/// is reported (the AArch64 float modifiers `h` / `s` / `d`
/// among them); the caller decides which modifiers it admits.
fn asm_placeholder_full(token: &str) -> Option<(usize, Option<char>)> {
    let inner = token
        .trim()
        .strip_prefix('\u{1}')
        .and_then(|t| t.strip_suffix('\u{2}'))?;
    match inner.split_once(':') {
        Some((n, m)) => {
            let mut cs = m.chars();
            let c = cs.next()?;
            if cs.next().is_some() {
                return None;
            }
            Some((n.parse::<usize>().ok()?, Some(c)))
        }
        None => Some((inner.parse::<usize>().ok()?, None)),
    }
}

/// Whether `token` is the x86_64 thread-pointer load source
/// `fs:[0]`, with or without its `qword ptr` size prefix: the
/// read that establishes the base an `@tpoff` lea completes
/// (the counterpart of the AArch64 `mrs ..., TPIDR_EL0`).
fn asm_is_fs_thread_ptr_load(token: &str) -> bool {
    let lower = token.trim().to_ascii_lowercase();
    let t = lower.strip_prefix("qword ptr ").unwrap_or(&lower);
    t == "fs:[0]"
}

/// The relocation part and the static a fused `add` operand
/// token names (`#:lo12:{sym}`, `:tprel_hi12:{sym}`,
/// `:tprel_lo12_nc:{sym}`): the token is a relocation prefix
/// fused with exactly one placeholder for a `sym` operand.
/// Returns the part, the destination-ready static name (the
/// operand's recorded static key) — and nothing for any other
/// token shape.
fn asm_sym_part(token: &str, operands: &[InlineAsmOperand]) -> Option<(AsmSymPart, String)> {
    let token = token.trim();
    let (part, rest) = if let Some(r) = token.strip_prefix("#:lo12:") {
        (AsmSymPart::Lo12, r)
    } else if let Some(r) = token.strip_prefix(":tprel_hi12:") {
        (AsmSymPart::TprelHi12, r)
    } else if let Some(r) = token.strip_prefix(":tprel_lo12_nc:") {
        (AsmSymPart::TprelLo12Nc, r)
    } else {
        return None;
    };
    let idx = asm_placeholder_idx(rest)?;
    let op = operands.get(idx)?;
    if op.kind != AsmOperandKind::Sym {
        return None;
    }
    Some((part, op.static_key.clone()?))
}

/// Narrow the xmm registers of a `mov` / `movd` / `movq` step's
/// source to the instruction's transfer width (`movd` moves 32
/// bits, the others 64 in the scalar register-file model).
fn asm_mov_src(src: AsmSrc, mnemonic: &str) -> AsmSrc {
    if let AsmSrc::Arch(mut reg) = src {
        if reg.index >= 16 {
            reg.width = if mnemonic == "movd" { 32 } else { 64 };
        }
        return AsmSrc::Arch(reg);
    }
    src
}

/// Parse the bracket expression of a `lea` instruction: one
/// register term (a placeholder or an architectural register)
/// plus immediate terms, joined by `+` / `-`. Anything else —
/// a scaled index, a second register, a bare displacement with
/// no register — is outside the class.
fn asm_lea_base(token: &str, operands: &[InlineAsmOperand]) -> Option<(AsmSrc, i64)> {
    let inner = token.trim().strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.contains('*') {
        return None;
    }
    let mut base: Option<AsmSrc> = None;
    let mut disp: i64 = 0;
    // Split into signed terms.
    let mut terms: Vec<(bool, String)> = Vec::new();
    let mut cur = String::new();
    let mut neg = false;
    for c in inner.chars() {
        if c == '+' || c == '-' {
            if !cur.trim().is_empty() {
                terms.push((neg, std::mem::take(&mut cur)));
            } else if !terms.is_empty() {
                return None;
            }
            neg = c == '-';
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        terms.push((neg, cur));
    }
    if terms.is_empty() {
        return None;
    }
    for (neg, term) in terms {
        let term = term.trim();
        match asm_src(term, operands)? {
            AsmSrc::Imm(bits) => {
                let v = bits as i64;
                disp = if neg { disp.wrapping_sub(v) } else { disp.wrapping_add(v) };
            }
            src @ (AsmSrc::Reg(..) | AsmSrc::Arch(_)) => {
                if neg || base.is_some() {
                    return None;
                }
                base = Some(src);
            }
        }
    }
    Some((base?, disp))
}

fn asm_writable(operands: &[InlineAsmOperand], src: &AsmSrc) -> bool {
    match src {
        AsmSrc::Reg(idx, _) => matches!(
            operands[*idx].kind,
            AsmOperandKind::Out | AsmOperandKind::InOut
        ),
        AsmSrc::Imm(_) | AsmSrc::Arch(_) => false,
    }
}


/// Whether `text` is a local label name (`.L7`, `.LBB0_1`, or a
/// plain identifier): letters, digits, `_`, `.` and `$`, not
/// starting with a digit unless it starts with `.`.
fn asm_label_name(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty()
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$'))
        && (t.starts_with('.') || t.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_'))
}

/// Split a bracket expression into signed terms, like
/// `asm_lea_base` does, returning the register terms and the
/// summed displacement. At most two register terms (base and
/// index, scale 1) are admitted.
fn asm_mem_terms(
    inner: &str,
    operands: &[InlineAsmOperand],
) -> Option<(Vec<AsmSrc>, i64)> {
    let mut regs: Vec<AsmSrc> = Vec::new();
    let mut disp: i64 = 0;
    let mut terms: Vec<(bool, String)> = Vec::new();
    let mut cur = String::new();
    let mut neg = false;
    for c in inner.chars() {
        if c == '+' || c == '-' {
            if !cur.trim().is_empty() {
                terms.push((neg, std::mem::take(&mut cur)));
            } else if !terms.is_empty() {
                return None;
            }
            neg = c == '-';
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        terms.push((neg, cur));
    }
    if terms.is_empty() {
        return None;
    }
    for (neg, term) in terms {
        let term = term.trim();
        match asm_src(term, operands)? {
            AsmSrc::Imm(bits) => {
                let v = bits as i64;
                disp = if neg { disp.wrapping_sub(v) } else { disp.wrapping_add(v) };
            }
            src @ (AsmSrc::Reg(..) | AsmSrc::Arch(_)) => {
                if neg || regs.len() >= 2 {
                    return None;
                }
                regs.push(src);
            }
        }
    }
    Some((regs, disp))
}

/// Parse a memory operand token: an optional size prefix
/// (`byte ptr`, `word ptr`, `dword ptr`, `qword ptr` or
/// `xmmword ptr`, any case) followed by a bracket expression.
/// A token without a size prefix takes `default_size`.
fn asm_mem(
    token: &str,
    operands: &[InlineAsmOperand],
    default_size: u32,
) -> Option<AsmMem> {
    let token = token.trim();
    let lower = token.to_ascii_lowercase();
    let (size, rest) = if let Some(r) = lower.strip_prefix("byte ptr ") {
        (1, r)
    } else if let Some(r) = lower.strip_prefix("word ptr ") {
        (2, r)
    } else if let Some(r) = lower.strip_prefix("dword ptr ") {
        (4, r)
    } else if let Some(r) = lower.strip_prefix("qword ptr ") {
        (8, r)
    } else if let Some(r) = lower.strip_prefix("xmmword ptr ") {
        (16, r)
    } else {
        (default_size, lower.as_str())
    };
    let rest = rest.trim();
    // The bracket text is sliced from the lowercased copy: size
    // prefixes and register names are case-insensitive in the
    // templates this class admits, and placeholders never appear
    // inside a bracket in them.
    let inner = rest.strip_prefix('[')?.strip_suffix(']')?.trim();
    let (regs, disp) = asm_mem_terms(inner, operands)?;
    // Memory through an operand-slot register stays outside
    // the class (the existing boundary): the modelled memory
    // is the stack area the architectural register file
    // addresses, so base and index must be architectural
    // registers.
    if regs.iter().any(|r| matches!(r, AsmSrc::Reg(..))) {
        return None;
    }
    let mut regs = regs.into_iter();
    let base = regs.next()?;
    let index = regs.next();
    if regs.next().is_some() {
        return None;
    }
    Some(AsmMem { base, index, disp, size })
}

/// The destination a token names, as an `AsmDst`.
fn asm_dst(token: &str, operands: &[InlineAsmOperand]) -> Option<AsmDst> {
    match asm_src(token, operands)? {
        AsmSrc::Reg(idx, m) => {
            if !asm_writable(operands, &AsmSrc::Reg(idx, m)) {
                return None;
            }
            Some(AsmDst::Operand(idx, m))
        }
        AsmSrc::Arch(reg) => Some(AsmDst::Arch(reg)),
        AsmSrc::Imm(_) => None,
    }
}

/// Parse one instruction of the stream. `None` for anything
/// outside the supported class.
fn asm_step(
    text: &str,
    operands: &[InlineAsmOperand],
    targets: &[BasicBlock],
) -> Option<AsmStep> {
    let trimmed = text.trim();
    if let Some(name) = trimmed.strip_suffix(':') {
        if asm_label_name(name) {
            return Some(AsmStep::Label { name: name.trim().to_string() });
        }
        return None;
    }
    let mut segments = text.split(',');
    let first = segments.next()?.trim();
    let mut words = first.splitn(2, char::is_whitespace);
    let mnemonic = words.next()?.to_ascii_lowercase();
    let first_operand = words.next().map(str::trim).filter(|w| !w.is_empty());
    let mut args: Vec<&str> = Vec::new();
    if let Some(op) = first_operand {
        args.push(op);
    }
    for seg in segments {
        args.push(seg.trim());
    }
    let dst_src = |args: &[&str]| -> Option<(AsmSrc, AsmSrc)> {
        if args.len() != 2 {
            return None;
        }
        Some((asm_src(args[0], operands)?, asm_src(args[1], operands)?))
    };
    match mnemonic.as_str() {
        "nop" => {
            if args.is_empty() {
                Some(AsmStep::Nop)
            } else {
                None
            }
        }
        "ret" => {
            if args.is_empty() {
                Some(AsmStep::Ret)
            } else {
                None
            }
        }
        "mov" | "movd" | "movq" | "movabs" => {
            if args.len() == 2 && asm_is_fs_thread_ptr_load(args[1]) {
                // The x86_64 thread-pointer read: it establishes
                // the base an `@tpoff` lea completes, exactly as
                // the AArch64 `mrs ..., TPIDR_EL0` does.
                let dst = asm_dst(args[0], operands)?;
                return Some(AsmStep::MrsTlsBase { dst });
            }
            if args.len() == 2 {
                if let Some(mem) = asm_mem(args[0], operands, 8) {
                    let src = asm_src(args[1], operands)?;
                    if mem.size == 16 && matches!(src, AsmSrc::Arch(r) if r.index >= 16) {
                        return Some(AsmStep::StoreVec { mem, src });
                    }
                    return Some(AsmStep::Store { mem, src });
                }
                if let Some(mem) = asm_mem(args[1], operands, 8) {
                    let dst = asm_dst(args[0], operands)?;
                    return Some(AsmStep::Load { dst, mem });
                }
            }
            let (dst, src) = dst_src(&args)?;
            let src = asm_mov_src(src, &mnemonic);
            match dst {
                AsmSrc::Reg(didx, dmod) => {
                    if !asm_writable(operands, &dst) {
                        return None;
                    }
                    Some(AsmStep::Mov {
                        dst: didx,
                        dst_mod: dmod,
                        src,
                    })
                }
                AsmSrc::Arch(mut reg) => {
                    if reg.index >= 16 {
                        reg.width = if mnemonic == "movd" { 32 } else { 64 };
                    }
                    Some(AsmStep::MovArch { dst: reg, src })
                }
                AsmSrc::Imm(_) => None,
            }
        }
        "movaps" => {
            if args.len() != 2 {
                return None;
            }
            if let Some(mem) = asm_mem(args[0], operands, 16) {
                let src = asm_src(args[1], operands)?;
                return Some(AsmStep::StoreVec { mem, src });
            }
            if let Some(mem) = asm_mem(args[1], operands, 16) {
                let dst = asm_dst(args[0], operands)?;
                return Some(AsmStep::Load { dst, mem });
            }
            None
        }
        "push" => {
            if args.len() != 1 {
                return None;
            }
            let src = asm_src(args[0], operands)?;
            Some(AsmStep::Push { src })
        }
        "pop" => {
            if args.len() != 1 {
                return None;
            }
            let dst = asm_dst(args[0], operands)?;
            Some(AsmStep::Pop { dst })
        }
        "add" | "sub" | "and" | "or" | "xor" | "shl" | "shr" | "sar" => {
            if mnemonic == "add" && args.len() == 3 {
                // An AArch64 `add` completing a static's address
                // with a relocation part of a `sym` operand.
                if let Some((part, key)) = asm_sym_part(args[2], operands) {
                    let dst = asm_dst(args[0], operands)?;
                    let src = asm_src(args[1], operands)?;
                    return Some(AsmStep::AddSymPart {
                        dst,
                        src,
                        static_name: key,
                        part,
                    });
                }
                return None;
            }
            if args.len() == 2 {
                if let Some(mem) = asm_mem(args[1], operands, 8) {
                    let op = match mnemonic.as_str() {
                        "add" => AsmBinOp::Add,
                        "sub" => AsmBinOp::Sub,
                        "and" => AsmBinOp::And,
                        "or" => AsmBinOp::Or,
                        "xor" => AsmBinOp::Xor,
                        "shl" => AsmBinOp::Shl,
                        "shr" => AsmBinOp::Shr,
                        _ => AsmBinOp::Sar,
                    };
                    let dst = asm_dst(args[0], operands)?;
                    return Some(AsmStep::BinMem { op, dst, mem });
                }
            }
            let (dst, src) = dst_src(&args)?;
            let op = match mnemonic.as_str() {
                "add" => AsmBinOp::Add,
                "sub" => AsmBinOp::Sub,
                "and" => AsmBinOp::And,
                "or" => AsmBinOp::Or,
                "xor" => AsmBinOp::Xor,
                "shl" => AsmBinOp::Shl,
                "shr" => AsmBinOp::Shr,
                _ => AsmBinOp::Sar,
            };
            match dst {
                AsmSrc::Reg(didx, dmod) => {
                    if !asm_writable(operands, &dst) {
                        return None;
                    }
                    Some(AsmStep::Bin {
                        op,
                        dst: didx,
                        dst_mod: dmod,
                        src,
                    })
                }
                AsmSrc::Arch(reg) => Some(AsmStep::BinArch {
                    op,
                    dst: reg,
                    src,
                }),
                AsmSrc::Imm(_) => None,
            }
        }
        "neg" | "not" | "inc" | "dec" => {
            if args.len() != 1 {
                return None;
            }
            let dst = asm_src(args[0], operands)?;
            let op = match mnemonic.as_str() {
                "neg" => AsmUnOp::Neg,
                "not" => AsmUnOp::Not,
                "inc" => AsmUnOp::Inc,
                _ => AsmUnOp::Dec,
            };
            match dst {
                AsmSrc::Reg(didx, dmod) => {
                    if !asm_writable(operands, &dst) {
                        return None;
                    }
                    Some(AsmStep::Un {
                        op,
                        dst: didx,
                        dst_mod: dmod,
                    })
                }
                AsmSrc::Arch(reg) => Some(AsmStep::UnArch {
                    op,
                    dst: reg,
                }),
                AsmSrc::Imm(_) => None,
            }
        }
        "lea" => {
            if args.len() != 2 {
                return None;
            }
            if let Some(mem) = asm_mem(args[1], operands, 8) {
                if mem.index.is_some() {
                    let dst = asm_dst(args[0], operands)?;
                    return Some(AsmStep::LeaFull {
                        dst,
                        base: mem.base,
                        index: mem.index,
                        disp: mem.disp,
                    });
                }
            }
            // The `[{base} + {sym}@tpoff]` form (x86_64): the
            // destination receives the address of the executing
            // thread's storage for the thread-local static the
            // sym operand denotes, completed from the thread
            // pointer the base register holds — the counterpart
            // of the AArch64 `:tprel_*:` adds. The two bracket
            // terms may appear in either order.
            {
                let inner = args[1]
                    .trim()
                    .strip_prefix('[')
                    .and_then(|t| t.strip_suffix(']'));
                if let Some(inner) = inner {
                    let terms: Vec<&str> = inner.split('+').map(str::trim).collect();
                    if terms.len() == 2 {
                        let tpoff_idx = |term: &str| -> Option<usize> {
                            let lower = term.to_ascii_lowercase();
                            let ph = lower.strip_suffix("@tpoff")?;
                            // The placeholder encoding is ASCII,
                            // so the prefix byte length carries
                            // over to the original term.
                            asm_placeholder_idx(&term[..ph.len()])
                        };
                        let resolved = match (tpoff_idx(terms[0]), tpoff_idx(terms[1])) {
                            (Some(idx), None) => Some((idx, terms[1])),
                            (None, Some(idx)) => Some((idx, terms[0])),
                            _ => None,
                        };
                        if let Some((idx, base_term)) = resolved {
                            let op = operands.get(idx)?;
                            if op.kind == AsmOperandKind::Sym {
                                let key = op.static_key.clone()?;
                                let dst = asm_dst(args[0], operands)?;
                                let src = asm_src(base_term, operands)?;
                                if matches!(src, AsmSrc::Imm(_)) {
                                    return None;
                                }
                                return Some(AsmStep::AddSymPart {
                                    dst,
                                    src,
                                    static_name: key,
                                    part: AsmSymPart::Tpoff,
                                });
                            }
                        }
                    }
                }
            }
            // The `[rip + {sym}]` form: the destination receives
            // the address of the static the sym operand denotes.
            // The bracket holds exactly the `rip` term and the
            // sym placeholder, in either order, joined by `+`.
            {
                let inner = args[1].trim().strip_prefix('[').and_then(|t| t.strip_suffix(']'));
                if let Some(inner) = inner {
                    let terms: Vec<&str> = inner.split('+').map(str::trim).collect();
                    if terms.len() == 2 {
                        let sym_idx = if terms[0] == "rip" {
                            asm_placeholder_idx(terms[1])
                        } else if terms[1] == "rip" {
                            asm_placeholder_idx(terms[0])
                        } else {
                            None
                        };
                        if let Some(idx) = sym_idx {
                            let op = operands.get(idx)?;
                            if op.kind == AsmOperandKind::Sym {
                                let key = op.static_key.clone()?;
                                return match asm_src(args[0], operands)? {
                                    AsmSrc::Reg(didx, dmod) => {
                                        if !asm_writable(operands, &AsmSrc::Reg(didx, dmod)) {
                                            None
                                        } else {
                                            Some(AsmStep::LeaSym {
                                                dst: AsmDst::Operand(didx, dmod),
                                                static_name: key,
                                            })
                                        }
                                    }
                                    AsmSrc::Arch(reg) => Some(AsmStep::LeaSym {
                                        dst: AsmDst::Arch(reg),
                                        static_name: key,
                                    }),
                                    AsmSrc::Imm(_) => None,
                                };
                            }
                        }
                    }
                }
            }
            let (base, disp) = asm_lea_base(args[1], operands)?;
            match asm_src(args[0], operands)? {
                AsmSrc::Reg(didx, dmod) => {
                    if !asm_writable(operands, &AsmSrc::Reg(didx, dmod)) {
                        return None;
                    }
                    Some(AsmStep::Lea {
                        dst: AsmDst::Operand(didx, dmod),
                        base,
                        disp,
                    })
                }
                AsmSrc::Arch(reg) => Some(AsmStep::Lea {
                    dst: AsmDst::Arch(reg),
                    base,
                    disp,
                }),
                AsmSrc::Imm(_) => None,
            }
        }
        "jmp" => {
            if args.len() != 1 {
                return None;
            }
            if asm_label_name(args[0]) {
                return Some(AsmStep::JumpLabel {
                    cond: None,
                    label: args[0].trim().to_string(),
                });
            }
            let idx = asm_placeholder_idx(args[0])?;
            let op = operands.get(idx)?;
            if op.kind == AsmOperandKind::Sym {
                let sig = op.call_sig.clone()?;
                return Some(AsmStep::TailCall { sig });
            }
            if op.kind != AsmOperandKind::Label {
                return None;
            }
            let target = targets.get(op.label_index?)?;
            Some(AsmStep::Jump { target: *target })
        }
        _ if mnemonic.starts_with('j') => {
            if args.len() != 1 || !asm_label_name(args[0]) {
                return None;
            }
            let cond = match mnemonic.as_str() {
                "je" | "jz" => AsmCond::E,
                "jne" | "jnz" => AsmCond::Ne,
                "jb" | "jc" | "jnae" => AsmCond::B,
                "jae" | "jnb" | "jnc" => AsmCond::Ae,
                "jl" | "jnge" => AsmCond::L,
                "jge" | "jnl" => AsmCond::Ge,
                "jle" | "jng" => AsmCond::Le,
                "jg" | "jnle" => AsmCond::G,
                "ja" | "jnbe" => AsmCond::A,
                "jbe" | "jna" => AsmCond::Be,
                "js" => AsmCond::S,
                "jns" => AsmCond::Ns,
                "jo" => AsmCond::O,
                "jno" => AsmCond::No,
                "jp" | "jpe" => AsmCond::P,
                "jnp" | "jpo" => AsmCond::Np,
                _ => return None,
            };
            Some(AsmStep::JumpLabel {
                cond: Some(cond),
                label: args[0].trim().to_string(),
            })
        }
        "bl" => {
            // The AArch64 branch-with-link: a `call` to the
            // function a `sym` operand denotes, through the
            // AAPCS64 register assignment the block's own
            // register expectations follow (its result arrives
            // in w0/x0, its arguments in x0.. / v0..), whatever
            // family the driver resolved the signature under.
            if args.len() != 1 {
                return None;
            }
            let idx = asm_placeholder_idx(args[0])?;
            let op = operands.get(idx)?;
            if op.kind != AsmOperandKind::Sym {
                return None;
            }
            let mut sig = op.call_sig.clone()?;
            sig.abi = AsmAbi::Aapcs64;
            Some(AsmStep::Call { sig })
        }
        "adrp" => {
            if args.len() != 2 {
                return None;
            }
            let idx = asm_placeholder_idx(args[1])?;
            let op = operands.get(idx)?;
            if op.kind != AsmOperandKind::Sym {
                return None;
            }
            let key = op.static_key.clone()?;
            let dst = asm_dst(args[0], operands)?;
            Some(AsmStep::AdrpSym {
                dst,
                static_name: key,
            })
        }
        "mrs" => {
            // Only the thread-pointer read is in the class: it
            // establishes the base the `:tprel_*:` adds complete.
            // Any other system register is outside it.
            if args.len() != 2 || !args[1].trim().eq_ignore_ascii_case("TPIDR_EL0") {
                return None;
            }
            let dst = asm_dst(args[0], operands)?;
            Some(AsmStep::MrsTlsBase { dst })
        }
        "fcvt" => {
            if args.len() != 2 {
                return None;
            }
            let float_width = |m: Option<char>, idx: usize| -> Option<u32> {
                match m {
                    Some('h') => Some(16),
                    Some('s') => Some(32),
                    Some('d') => Some(64),
                    None => match operands.get(idx)?.width {
                        w @ (16 | 32 | 64) => Some(w),
                        _ => None,
                    },
                    _ => None,
                }
            };
            let (didx, dmod) = asm_placeholder_full(args[0])?;
            if !asm_writable(operands, &AsmSrc::Reg(didx, dmod)) {
                return None;
            }
            let dst_width = float_width(dmod, didx)?;
            let (sidx, smod) = asm_placeholder_full(args[1])?;
            if matches!(
                operands.get(sidx)?.kind,
                AsmOperandKind::Label | AsmOperandKind::Sym
            ) || operands[sidx].fn_call_sig.is_some()
            {
                return None;
            }
            let src_width = float_width(smod, sidx)?;
            Some(AsmStep::Fcvt {
                dst: didx,
                dst_width,
                src: AsmSrc::Reg(sidx, smod),
                src_width,
            })
        }
        "call" => {
            if args.len() != 1 {
                return None;
            }
            let idx = asm_placeholder_idx(args[0])?;
            let op = operands.get(idx)?;
            if op.kind == AsmOperandKind::Sym {
                let sig = op.call_sig.clone()?;
                return Some(AsmStep::Call { sig });
            }
            // A call through a register operand holding a
            // function pointer: the signature shape comes from
            // the operand's type; the callee is its runtime
            // value.
            if matches!(op.kind, AsmOperandKind::In | AsmOperandKind::InOut) {
                let sig = op.fn_call_sig.clone()?;
                return Some(AsmStep::CallReg { idx, sig });
            }
            None
        }
        "test" | "cmp" => {
            let (left, src) = dst_src(&args)?;
            // The left operand is read, never written, and must
            // be a register form (an immediate has no width to
            // test at and no flags are defined for it).
            if matches!(left, AsmSrc::Imm(_)) {
                return None;
            }
            if mnemonic == "test" {
                Some(AsmStep::Test { left, src })
            } else {
                Some(AsmStep::Cmp { left, src })
            }
        }
        _ if mnemonic.starts_with("set") => {
            if args.len() != 1 {
                return None;
            }
            let cond = match mnemonic.as_str() {
                "sete" | "setz" => AsmCond::E,
                "setne" | "setnz" => AsmCond::Ne,
                "setb" | "setc" | "setnae" => AsmCond::B,
                "setae" | "setnb" | "setnc" => AsmCond::Ae,
                "setl" | "setnge" => AsmCond::L,
                "setge" | "setnl" => AsmCond::Ge,
                "setle" | "setng" => AsmCond::Le,
                "setg" | "setnle" => AsmCond::G,
                "seta" | "setnbe" => AsmCond::A,
                "setbe" | "setna" => AsmCond::Be,
                "sets" => AsmCond::S,
                "setns" => AsmCond::Ns,
                "seto" => AsmCond::O,
                "setno" => AsmCond::No,
                "setp" | "setpe" => AsmCond::P,
                "setnp" | "setpo" => AsmCond::Np,
                _ => return None,
            };
            match asm_src(args[0], operands)? {
                AsmSrc::Reg(didx, dmod) => {
                    if !asm_writable(operands, &AsmSrc::Reg(didx, dmod)) {
                        return None;
                    }
                    Some(AsmStep::SetCc {
                        cond,
                        dst: AsmDst::Operand(didx, dmod),
                    })
                }
                AsmSrc::Arch(reg) => Some(AsmStep::SetCc {
                    cond,
                    dst: AsmDst::Arch(reg),
                }),
                AsmSrc::Imm(_) => None,
            }
        }
        _ => None,
    }
}

/// Whether an `InlineAsm` terminator is in the evaluable class,
/// and if so its program. The class is deliberately narrow:
///
/// * the template, comments removed, is a straight-line sequence
///   of `mov` / `movd` / `movq` / `add` / `sub` / `and` / `or` /
///   `xor` / `shl` / `shr` / `sar` / `neg` / `not` / `inc` / `dec`
///   / `test` / `cmp` / `setcc` / `nop` instructions whose
///   operands are template placeholders, integer immediates and
///   literal architectural register names, plus the control
///   forms below — no memory references but the `lea` bracket
///   forms (address arithmetic over one register and a
///   displacement, or the address of a `sym` static in the
///   `[rip + {sym}]` form); or the template holds no real
///   instructions at all (empty, comment-only or `nop`-only:
///   the step-over class, where the operands are inert and
///   never inspected);
/// * a `lea` computes an address from one register operand and
///   a signed displacement, or materializes a `sym` static's
///   address; a `jmp` to a label operand (whose blocks the
///   driver restored into `targets`) may appear as the
///   program's last step; a `call` to a `sym` operand with a
///   resolved [`AsmCallSig`], or through a register operand
///   holding a function pointer with a resolved signature
///   shape, may appear anywhere; a `test` / `cmp` step leaves
///   a flag state a later `setcc` step reads;
/// * every operand of a non-empty program is a register-class
///   or explicit-register integer operand of width 8, 16, 32 or
///   64, a constant with known bits, a `sym` operand, or a label
///   operand with restored blocks — no aggregates — so each
///   value operand is one slot of the interpreter's operand
///   file or of its architectural register file; pure clobber
///   operands (no place) are inert. The one float shape is the
///   AArch64 `fcvt` form, whose operands are float registers of
///   width 16, 32 or 64 the instruction converts between;
/// * the AArch64 forms `bl` (a `call` through the AAPCS64
///   assignment), `adrp` / `add` with a `#:lo12:` part (a
///   static's address), `mrs ..., TPIDR_EL0` with `:tprel_*:`
///   adds (a thread-local static's address) and `fcvt` are in
///   the class with their x86 counterparts, as are the x86_64
///   forms `mov ..., qword ptr fs:[0]` with a
///   `[{base} + {sym}@tpoff]` `lea` (the same thread-local
///   static's address); an AArch64 general
///   register numbered 16 or above may not share its
///   register-file index with a vector register of the same
///   block (the file's shared layout would alias them);
/// * a `ret` may appear only as the last instruction of a
///   destination-less terminator (the naked-function shape);
/// * a `noreturn` terminator is in the class only as an
///   asm-goto whose last step is the label jump; any other
///   destination-less terminator with real instructions but no
///   `ret` is outside the class, as is AT&T syntax.
///
/// Anything else is outside the class: the executors keep it a
/// named explicit error at execution time.
pub fn inline_asm_program(
    template: &str,
    options: &str,
    operands: &[InlineAsmOperand],
    targets: &[BasicBlock],
    has_destination: bool,
) -> Option<AsmProgram> {
    if options.contains("ATT_SYNTAX") {
        return None;
    }
    let instructions = asm_instructions(template);
    let mut steps: Vec<AsmStep> = Vec::new();
    let mut real = 0usize;
    for text in &instructions {
        match asm_step(text, operands, targets)? {
            AsmStep::Nop => {}
            step => {
                real += 1;
                steps.push(step);
            }
        }
    }
    if real == 0 {
        // The step-over class: no instruction reads or writes any
        // operand, so the operands are not gated.
        return Some(AsmProgram {
            steps: Vec::new(),
            returns: false,
        });
    }
    // A non-empty program runs on the operand slots and the
    // architectural register file: gate every operand.
    for op in operands {
        match op.kind {
            AsmOperandKind::Sym => {
                // A sym operand is only ever a call target; the
                // call arm required its signature. A sym the
                // template never calls is inert.
            }
            AsmOperandKind::Label => {
                // The terminator's label blocks must have been
                // restored: an unrestored label keeps the whole
                // terminator outside the class, jumped to or not.
                let idx = op.label_index?;
                if idx >= targets.len() {
                    return None;
                }
            }
            AsmOperandKind::Const => {
                if op.const_bits.is_none() || !matches!(op.width, 8 | 16 | 32 | 64) {
                    return None;
                }
            }
            AsmOperandKind::In | AsmOperandKind::Out | AsmOperandKind::InOut => {
                if op.fn_call_sig.is_some() {
                    // A function-pointer operand: consumed only
                    // by a `call` step (the parser gives it no
                    // value-source use), so its slot carries no
                    // integer width to gate.
                    continue;
                }
                if op.kind == AsmOperandKind::Out && op.out_place.is_none() {
                    // A pure clobber (a `clobber_abi` expansion):
                    // inert whatever register it names.
                    continue;
                }
                if op.reg_class {
                    if !matches!(op.width, 8 | 16 | 32 | 64) {
                        return None;
                    }
                } else if let Some(name) = &op.reg_name {
                    // An explicit-register operand: the register
                    // must be one the register file models, at a
                    // plain integer width.
                    arch_reg_index(name)?;
                    if !matches!(op.width, 8 | 16 | 32 | 64) {
                        return None;
                    }
                } else {
                    // Neither a register class nor an explicit
                    // register (a memory operand): outside the
                    // class.
                    return None;
                }
            }
        }
    }
    // The AArch64 register file shares its indices between the
    // general registers and the vector registers (x16..=x30
    // land on the vector half): a block that binds both a
    // general register numbered 16 or above and a vector
    // register at the same index would alias two architectural
    // registers the hardware keeps apart, so it stays outside
    // the class. A pure clobber (an `Out` operand with no
    // place, the `clobber_abi` expansion) binds no slot and is
    // inert — the operand gate above treats it the same way —
    // so it takes no part in the aliasing: a `clobber_abi`
    // block on AArch64 names every caller-saved register,
    // general and vector alike, without binding any of them.
    {
        let mut gp_idx: Vec<u8> = Vec::new();
        let mut vec_idx: Vec<u8> = Vec::new();
        for op in operands {
            if op.kind == AsmOperandKind::Out && op.out_place.is_none() {
                continue;
            }
            if let Some(name) = &op.reg_name {
                if let Some(reg) = arch_reg_named(name) {
                    if aarch64_gp_name(name) {
                        gp_idx.push(reg.index);
                    }
                    if aarch64_vec_name(name) {
                        vec_idx.push(reg.index);
                    }
                }
            }
        }
        if gp_idx.iter().any(|i| vec_idx.contains(i)) {
            return None;
        }
    }
    // `push` / `pop` are in the class only for destination-less
    // (naked) programs: in a block with a continuation they
    // would unbalance the caller's stack, which the register
    // model does not track.
    if has_destination
        && steps
            .iter()
            .any(|t| matches!(t, AsmStep::Push { .. } | AsmStep::Pop { .. }))
    {
        return None;
    }
    // A jump is always the program's last step: the class has no
    // conditional control flow, so nothing may precede one but
    // straight-line steps, and nothing may follow one.
    if steps[..steps.len() - 1]
        .iter()
        .any(|t| matches!(t, AsmStep::Jump { .. }))
    {
        return None;
    }
    if options.contains("NORETURN") {
        // A noreturn asm-goto: control leaves through the label
        // jump and never falls through to the destination.
        let has_labels = operands.iter().any(|op| op.kind == AsmOperandKind::Label);
        if !has_labels
            || !matches!(steps.last(), Some(AsmStep::Jump { .. }))
            || steps.iter().any(|t| matches!(t, AsmStep::Ret))
        {
            return None;
        }
        return Some(AsmProgram {
            steps,
            returns: false,
        });
    }
    // Local labels: every label jump must name a label the
    // template itself defines.
    let has_local = steps.iter().any(|t| {
        matches!(
            t,
            AsmStep::Label { .. } | AsmStep::JumpLabel { .. }
        )
    });
    if has_local {
        for t in &steps {
            if let AsmStep::JumpLabel { label, .. } = t {
                if !steps
                    .iter()
                    .any(|l| matches!(l, AsmStep::Label { name } if name == label))
                {
                    return None;
                }
            }
        }
    }
    let tail_ok = matches!(steps.last(), Some(AsmStep::TailCall { .. }))
        && !steps[..steps.len() - 1]
            .iter()
            .any(|t| matches!(t, AsmStep::TailCall { .. }));
    let rets = steps.iter().filter(|t| matches!(t, AsmStep::Ret)).count();
    if rets > 0 || tail_ok {
        if has_destination {
            return None;
        }
        if !has_local && !tail_ok
            && (rets != 1 || !matches!(steps.last(), Some(AsmStep::Ret)))
        {
            return None;
        }
        return Some(AsmProgram {
            steps,
            returns: true,
        });
    }
    if !has_destination {
        return None;
    }
    Some(AsmProgram {
        steps,
        returns: false,
    })
}

impl TerminatorKind {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Goto { .. } => "Goto",
            Self::SwitchInt { .. } => "SwitchInt",
            Self::Resume => "Resume",
            Self::Terminate(_) => "Terminate",
            Self::Return => "Return",
            Self::Unreachable => "Unreachable",
            Self::Drop { .. } => "Drop",
            Self::Call { .. } => "Call",
            Self::Assert { .. } => "Assert",
            Self::Yield { .. } => "Yield",
            Self::CoroutineDrop => "CoroutineDrop",
            Self::FalseEdge { .. } => "FalseEdge",
            Self::FalseUnwind { .. } => "FalseUnwind",
            Self::InlineAsm { .. } => "InlineAsm",
            Self::TailCall { .. } => "TailCall",
        }
    }
    /// All basic blocks this terminator can transfer control to (incl. unwind cleanup).
    pub fn successors(&self) -> Vec<BasicBlock> {
        match self {
            Self::Goto { target } => vec![*target],
            Self::SwitchInt { targets, .. } => targets.all_targets(),
            Self::Resume
            | Self::Terminate(_)
            | Self::Return
            | Self::Unreachable
            | Self::CoroutineDrop
            | Self::TailCall { .. } => vec![],
            Self::Drop { target, unwind, .. } => {
                let mut v = vec![*target];
                if let Some(c) = unwind.cleanup_block() {
                    v.push(c);
                }
                v
            }
            Self::Call { target, unwind, .. } => {
                let mut v = Vec::new();
                if let Some(t) = target {
                    v.push(*t);
                }
                if let Some(c) = unwind.cleanup_block() {
                    v.push(c);
                }
                v
            }
            Self::Assert { target, unwind, .. } => {
                let mut v = vec![*target];
                if let Some(c) = unwind.cleanup_block() {
                    v.push(c);
                }
                v
            }
            Self::Yield { resume, drop, .. } => {
                let mut v = vec![*resume];
                if let Some(d) = drop {
                    v.push(*d);
                }
                v
            }
            Self::FalseEdge {
                real_target,
                imaginary_target,
            } => vec![*real_target, *imaginary_target],
            Self::FalseUnwind {
                real_target,
                unwind,
            } => {
                let mut v = vec![*real_target];
                if let Some(c) = unwind.cleanup_block() {
                    v.push(c);
                }
                v
            }
            Self::InlineAsm {
                destination,
                targets,
                unwind,
                ..
            } => {
                let mut v = Vec::new();
                if !targets.is_empty() {
                    v.extend(targets.iter().copied());
                } else if let Some(d) = destination {
                    v.push(*d);
                }
                if let Some(c) = unwind.cleanup_block() {
                    v.push(c);
                }
                v
            }
        }
    }
    pub fn samples() -> Vec<TerminatorKind> {
        use crate::operand::Constant;
        use crate::place::Local;
        let bb = |n: u32| BasicBlock(n);
        let op = || Operand::constant(Constant::bool(true));
        let pl = || Place::from_local(Local(1));
        vec![
            Self::Goto { target: bb(1) },
            Self::SwitchInt {
                discr: op(),
                targets: SwitchTargets::new(vec![0], vec![bb(1)], bb(2)),
            },
            Self::Resume,
            Self::Terminate(TerminateKind::Abort),
            Self::Return,
            Self::Unreachable,
            Self::Drop {
                place: pl(),
                target: bb(1),
                unwind: UnwindAction::Continue,
                replace: false,
            },
            Self::Call {
                func: op(),
                args: vec![],
                destination: pl(),
                target: Some(bb(1)),
                unwind: UnwindAction::Continue,
                call_source: CallSource::Normal,
            },
            Self::Assert {
                cond: op(),
                expected: true,
                msg: Box::new(AssertMessage::NullPointerDereference),
                target: bb(1),
                unwind: UnwindAction::Continue,
            },
            Self::Yield {
                value: op(),
                resume: bb(1),
                resume_arg: pl(),
                drop: None,
            },
            Self::CoroutineDrop,
            Self::FalseEdge {
                real_target: bb(1),
                imaginary_target: bb(2),
            },
            Self::FalseUnwind {
                real_target: bb(1),
                unwind: UnwindAction::Continue,
            },
            Self::InlineAsm {
                template: String::new(),
                operands: vec![],
                options: String::new(),
                destination: None,
                targets: vec![],
                unwind: UnwindAction::Continue,
            },
            Self::TailCall {
                func: op(),
                args: vec![],
            },
        ]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Terminator {
    pub source_info: SourceInfo,
    pub kind: TerminatorKind,
}
impl Terminator {
    pub fn new(kind: TerminatorKind) -> Self {
        Self {
            source_info: SourceInfo::DUMMY,
            kind,
        }
    }
    pub fn goto(target: BasicBlock) -> Self {
        Self::new(TerminatorKind::Goto { target })
    }
    pub fn return_() -> Self {
        Self::new(TerminatorKind::Return)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coverage;
    #[test]
    fn terminator_samples_cover_table() {
        let names: Vec<&str> = TerminatorKind::samples()
            .iter()
            .map(|t| t.kind_name())
            .collect();
        assert_eq!(names.len(), coverage::TERMINATOR_KINDS.len());
        for n in coverage::TERMINATOR_KINDS {
            assert!(names.contains(n), "missing {n}");
        }
    }
    #[test]
    fn successors_include_cleanup() {
        let t = TerminatorKind::Call {
            func: Operand::constant(crate::operand::Constant::int(0)),
            args: vec![],
            destination: Place::from_local(crate::place::Local(0)),
            target: Some(BasicBlock(2)),
            unwind: UnwindAction::Cleanup(BasicBlock(9)),
            call_source: CallSource::Normal,
        };
        assert_eq!(t.successors(), vec![BasicBlock(2), BasicBlock(9)]);
        // Diverging call (e.g. to a `!` function, stable in 1.100.0): no return target.
        let d = TerminatorKind::Call {
            func: Operand::constant(crate::operand::Constant::int(0)),
            args: vec![],
            destination: Place::from_local(crate::place::Local(0)),
            target: None,
            unwind: UnwindAction::Continue,
            call_source: CallSource::Normal,
        };
        assert!(d.successors().is_empty());
    }

    #[test]
    fn inline_asm_noop_classification() {
        // Empty, comment-only and nop-only templates are no-ops.
        assert!(inline_asm_is_noop("", ""));
        assert!(inline_asm_is_noop("nop", ""));
        assert!(inline_asm_is_noop("nop; nop", "NOMEM"));
        assert!(inline_asm_is_noop("/* {0} */", ""));
        assert!(inline_asm_is_noop("// just a comment", ""));
        // Stable MIR's Debug-form template pieces.
        assert!(inline_asm_is_noop("[]", ""));
        assert!(inline_asm_is_noop("[String(\"nop\")]", ""));
        assert!(inline_asm_is_noop(
            "[String(\"/* \"), Placeholder { operand_idx: 0 }, String(\" */\")]",
            ""
        ));
        // Real instructions, fences and queries are not.
        assert!(!inline_asm_is_noop("mov eax, 1", ""));
        assert!(!inline_asm_is_noop("cpuid", ""));
        assert!(!inline_asm_is_noop("mfence", ""));
        assert!(!inline_asm_is_noop("[String(\"nop; cpuid\")]", ""));
        // A noreturn block never reaches its destination.
        assert!(!inline_asm_is_noop("", "NORETURN"));
    }

    fn asm_op(kind: AsmOperandKind, width: u32) -> InlineAsmOperand {
        InlineAsmOperand {
            kind,
            reg_class: true,
            width,
            const_bits: None,
            in_value: None,
            out_place: None,
            reg_name: None,
            static_name: None,
            label_index: None,
            call_sig: None,
            fn_call_sig: None,
            static_key: None,
        }
    }

    fn asm_op_named(kind: AsmOperandKind, width: u32, reg: &str) -> InlineAsmOperand {
        let mut op = asm_op(kind, width);
        op.reg_class = false;
        op.reg_name = Some(reg.to_string());
        op
    }

    fn asm_sym_op(name: &str, key: &str) -> InlineAsmOperand {
        let mut op = asm_op(AsmOperandKind::Sym, 0);
        op.reg_class = false;
        op.static_name = Some(name.to_string());
        op.static_key = Some(key.to_string());
        op
    }

    #[test]
    fn inline_asm_program_aarch64_dialect() {
        use AsmOperandKind::*;
        // `bl {sym}`: the call step carries the AAPCS64
        // assignment whatever ABI the callee's own signature
        // resolved to.
        let sig = AsmCallSig {
            name: "test::f1".to_string(),
            abi: AsmAbi::SysV64,
            params: vec![],
            ret: Some(AsmScalar::Int {
                width: 32,
                signed: true,
            }),
        };
        let mut sym = asm_op(Sym, 0);
        sym.reg_class = false;
        sym.static_name = Some("f1".to_string());
        sym.call_sig = Some(sig);
        let mut out_w0 = asm_op_named(Out, 32, "w0");
        out_w0.out_place = Some(Place::from_local(crate::Local(2)));
        let clobber = asm_op_named(Out, 64, "x20");
        let prog = inline_asm_program("bl {0}", "", &[sym, out_w0, clobber], &[], true)
            .expect("bl program is in the class");
        assert_eq!(
            prog.steps,
            vec![AsmStep::Call {
                sig: AsmCallSig {
                    name: "test::f1".to_string(),
                    abi: AsmAbi::Aapcs64,
                    params: vec![],
                    ret: Some(AsmScalar::Int {
                        width: 32,
                        signed: true,
                    }),
                },
            }]
        );
        // `adrp` + `add #:lo12:`: the static's address pair.
        let prog = inline_asm_program(
            "adrp {0}, {1}\nadd {0}, {0}, #:lo12:{1}",
            "",
            &[asm_op(Out, 64), asm_sym_op("S1", "test::S1")],
            &[],
            true,
        )
        .expect("adrp program is in the class");
        assert_eq!(
            prog.steps,
            vec![
                AsmStep::AdrpSym {
                    dst: AsmDst::Operand(0, None),
                    static_name: "test::S1".to_string(),
                },
                AsmStep::AddSymPart {
                    dst: AsmDst::Operand(0, None),
                    src: AsmSrc::Reg(0, None),
                    static_name: "test::S1".to_string(),
                    part: AsmSymPart::Lo12,
                },
            ]
        );
        // `mrs TPIDR_EL0` + the `:tprel_*:` adds: a thread-local
        // static's address.
        let prog = inline_asm_program(
            "mrs {0}, TPIDR_EL0\nadd {0}, {0}, :tprel_hi12:{1}\nadd {0}, {0}, :tprel_lo12_nc:{1}",
            "",
            &[asm_op(Out, 64), asm_sym_op("S2", "test::S2")],
            &[],
            true,
        )
        .expect("mrs program is in the class");
        assert_eq!(
            prog.steps,
            vec![
                AsmStep::MrsTlsBase {
                    dst: AsmDst::Operand(0, None),
                },
                AsmStep::AddSymPart {
                    dst: AsmDst::Operand(0, None),
                    src: AsmSrc::Reg(0, None),
                    static_name: "test::S2".to_string(),
                    part: AsmSymPart::TprelHi12,
                },
                AsmStep::AddSymPart {
                    dst: AsmDst::Operand(0, None),
                    src: AsmSrc::Reg(0, None),
                    static_name: "test::S2".to_string(),
                    part: AsmSymPart::TprelLo12Nc,
                },
            ]
        );
        // `fcvt {ret:h}, {a:s}`: the modifiers fix both widths.
        let mut out_h = asm_op(Out, 16);
        out_h.out_place = Some(Place::from_local(crate::Local(2)));
        let prog = inline_asm_program(
            "fcvt {1:h}, {0:s}",
            "",
            &[asm_op(In, 32), out_h],
            &[],
            true,
        )
        .expect("fcvt program is in the class");
        assert_eq!(
            prog.steps,
            vec![AsmStep::Fcvt {
                dst: 1,
                dst_width: 16,
                src: AsmSrc::Reg(0, Some('s')),
                src_width: 32,
            }]
        );
        // A general register numbered 16 or above sharing its
        // register-file index with a vector register stays out.
        let mut gp = asm_op_named(Out, 64, "x20");
        gp.out_place = Some(Place::from_local(crate::Local(2)));
        let mut vec = asm_op_named(Out, 64, "v4");
        vec.out_place = Some(Place::from_local(crate::Local(3)));
        assert!(
            inline_asm_program("mov {0}, {2}", "", &[gp, vec, asm_op(In, 64)], &[], true)
                .is_none()
        );
        // An `mrs` of anything but the thread pointer stays out.
        assert!(inline_asm_program(
            "mrs {0}, CNTVCT_EL0",
            "",
            &[asm_op(Out, 64)],
            &[],
            true,
        )
        .is_none());
        // The x86_64 thread-local pair: `mov ..., qword ptr
        // fs:[0]` establishes the thread pointer and the
        // `@tpoff` lea completes it — the same two steps as the
        // `mrs` / `:tprel_*:` sequence above.
        let prog = inline_asm_program(
            "mov {0}, qword ptr fs:[0]\nlea {0}, [{0} + {1}@tpoff]",
            "",
            &[asm_op(Out, 64), asm_sym_op("S2", "test::S2")],
            &[],
            true,
        )
        .expect("x86 tls program is in the class");
        assert_eq!(
            prog.steps,
            vec![
                AsmStep::MrsTlsBase {
                    dst: AsmDst::Operand(0, None),
                },
                AsmStep::AddSymPart {
                    dst: AsmDst::Operand(0, None),
                    src: AsmSrc::Reg(0, None),
                    static_name: "test::S2".to_string(),
                    part: AsmSymPart::Tpoff,
                },
            ]
        );
        // A `mov` from any other segment address stays out.
        assert!(inline_asm_program(
            "mov {0}, qword ptr gs:[0]",
            "",
            &[asm_op(Out, 64)],
            &[],
            true,
        )
        .is_none());
        // The shape the x86_64 `sym` test's TLS block arrives in:
        // `#` comment lines around the same pair of instructions
        // are comments, not instructions.
        let prog = inline_asm_program(
            "\n # Load TLS base address\n mov {0}, qword ptr fs:[0]\n # the @tpoff offset\n lea {0}, [{0} + {1}@tpoff]\n",
            "",
            &[asm_op(Out, 64), asm_sym_op("S2", "test::S2")],
            &[],
            true,
        )
        .expect("x86 tls program with comment lines is in the class");
        assert_eq!(prog.steps.len(), 2);
    }

    #[test]
    fn inline_asm_program_arch_registers() {
        // A naked body writing the return register literally.
        let prog = inline_asm_program("mov rax, 5\nret", "", &[], &[], false)
            .expect("arch register program is in the class");
        assert!(prog.returns);
        assert_eq!(
            prog.steps,
            vec![
                AsmStep::MovArch {
                    dst: ArchReg {
                        index: 0,
                        width: 64,
                        high: false,
                    },
                    src: AsmSrc::Imm(5),
                },
                AsmStep::Ret,
            ]
        );
        // A 32-bit write to a named register in a fallthrough block.
        let prog = inline_asm_program("mov eax, 0x3F800000", "", &[], &[], true)
            .expect("eax write is in the class");
        assert_eq!(
            prog.steps,
            vec![AsmStep::MovArch {
                dst: ArchReg {
                    index: 0,
                    width: 32,
                    high: false,
                },
                src: AsmSrc::Imm(0x3F80_0000),
            }]
        );
        // movd into an xmm register narrows the transfer to 32 bits.
        let prog = inline_asm_program("movd xmm0, eax", "", &[], &[], true)
            .expect("movd is in the class");
        assert_eq!(
            prog.steps,
            vec![AsmStep::MovArch {
                dst: ArchReg {
                    index: 16,
                    width: 32,
                    high: false,
                },
                src: AsmSrc::Arch(ArchReg {
                    index: 0,
                    width: 32,
                    high: false,
                }),
            }]
        );
        // An unmodelled register named literally stays out.
        assert!(inline_asm_program("mov k0, 1", "", &[], &[], true).is_none());
    }

    #[test]
    fn inline_asm_program_explicit_operands_and_call() {
        use AsmOperandKind::*;
        let sig = AsmCallSig {
            name: "test::foo".to_string(),
            abi: AsmAbi::SysV64,
            params: vec![AsmScalar::Int {
                width: 32,
                signed: true,
            }],
            ret: Some(AsmScalar::Int {
                width: 32,
                signed: true,
            }),
        };
        let mut sym = asm_op(Sym, 0);
        sym.reg_class = false;
        sym.static_name = Some("foo".to_string());
        sym.call_sig = Some(sig.clone());
        let in_di = asm_op_named(In, 32, "di");
        let mut out_ax = asm_op_named(Out, 32, "ax");
        out_ax.out_place = Some(Place::from_local(crate::Local(2)));
        // A pure clobber naming an unmodelled register is inert.
        let clobber = asm_op_named(Out, 0, "k0");
        let prog = inline_asm_program(
            "call {0}",
            "",
            &[sym, in_di, out_ax, clobber],
            &[],
            true,
        )
        .expect("call program is in the class");
        assert_eq!(prog.steps, vec![AsmStep::Call { sig }]);
        // A call to a sym without a resolved signature is out.
        let mut bare = asm_op(Sym, 0);
        bare.reg_class = false;
        assert!(inline_asm_program("call {0}", "", &[bare], &[], true).is_none());
        // An explicit operand naming an unmodelled register is out.
        let bad = asm_op_named(In, 32, "k0");
        assert!(
            inline_asm_program("mov {0}, {1}", "", &[asm_op(Out, 32), bad], &[], true)
                .is_none()
        );
    }

    #[test]
    fn inline_asm_program_test_setcc_and_cmp() {
        use AsmOperandKind::*;
        // The naked `is_even` shape: test a literal register and
        // set a byte from the flags, then return.
        let prog = inline_asm_program("test al, 1\nsete al\nret", "", &[], &[], false)
            .expect("test/sete program is in the class");
        assert!(prog.returns);
        assert_eq!(
            prog.steps,
            vec![
                AsmStep::Test {
                    left: AsmSrc::Arch(ArchReg {
                        index: 0,
                        width: 8,
                        high: false,
                    }),
                    src: AsmSrc::Imm(1),
                },
                AsmStep::SetCc {
                    cond: AsmCond::E,
                    dst: AsmDst::Arch(ArchReg {
                        index: 0,
                        width: 8,
                        high: false,
                    }),
                },
                AsmStep::Ret,
            ]
        );
        // cmp against an immediate, setcc into an operand slot.
        let mut out = asm_op(InOut, 8);
        out.out_place = Some(Place::from_local(crate::Local(2)));
        let prog = inline_asm_program(
            "cmp {0}, 5\nsetl {1}",
            "",
            &[asm_op(In, 32), out],
            &[],
            true,
        )
        .expect("cmp/setl program is in the class");
        assert_eq!(
            prog.steps,
            vec![
                AsmStep::Cmp {
                    left: AsmSrc::Reg(0, None),
                    src: AsmSrc::Imm(5),
                },
                AsmStep::SetCc {
                    cond: AsmCond::L,
                    dst: AsmDst::Operand(1, None),
                },
            ]
        );
        // An unknown setcc spelling and a memory-form test stay out.
        assert!(inline_asm_program("test al, 1\nsetzz al\nret", "", &[], &[], false).is_none());
        assert!(inline_asm_program("test {}, 1", "", &[asm_op(In, 32)], &[], true).is_some());
    }

    #[test]
    fn inline_asm_program_call_reg_and_lea_sym() {
        use AsmOperandKind::*;
        // A call through a function-pointer register operand.
        let shape = AsmCallSig {
            name: String::new(),
            abi: AsmAbi::SysV64,
            params: vec![],
            ret: None,
        };
        let mut fp = asm_op(In, 64);
        fp.fn_call_sig = Some(shape.clone());
        let prog = inline_asm_program("call {0}", "", &[fp], &[], true)
            .expect("call-through-register program is in the class");
        assert_eq!(prog.steps, vec![AsmStep::CallReg { idx: 0, sig: shape }]);
        // The same operand read as a value stays out.
        let mut fp2 = asm_op(In, 64);
        fp2.fn_call_sig = Some(AsmCallSig {
            name: String::new(),
            abi: AsmAbi::SysV64,
            params: vec![],
            ret: None,
        });
        assert!(inline_asm_program("mov {0}, {1}", "", &[asm_op(Out, 64), fp2], &[], true).is_none());
        // A rip-relative lea of a static's address.
        let mut sym = asm_op(Sym, 0);
        sym.reg_class = false;
        sym.static_name = Some("S1".to_string());
        sym.static_key = Some("test::S1".to_string());
        let mut out = asm_op(Out, 64);
        out.out_place = Some(Place::from_local(crate::Local(2)));
        let prog = inline_asm_program("lea {0}, [rip + {1}]", "", &[out, sym.clone()], &[], true)
            .expect("lea-sym program is in the class");
        assert_eq!(
            prog.steps,
            vec![AsmStep::LeaSym {
                dst: AsmDst::Operand(0, None),
                static_name: "test::S1".to_string(),
            }]
        );
        // Without a resolved static key the form stays out.
        let mut unresolved = sym;
        unresolved.static_key = None;
        let mut out2 = asm_op(Out, 64);
        out2.out_place = Some(Place::from_local(crate::Local(2)));
        assert!(inline_asm_program("lea {0}, [rip + {1}]", "", &[out2, unresolved], &[], true).is_none());
    }

    #[test]
    fn inline_asm_program_stack_memory_and_labels() {
        // The c-variadic naked shape: spill a register to a
        // stack slot, branch over a vector spill on a flag test,
        // and read the slot back, with a local label.
        let prog = inline_asm_program(
            "sub rsp, 96\n mov QWORD PTR [rsp-88], rdi\n test al, al\n je .L7\n movaps XMMWORD PTR [rsp-40], xmm0\n.L7:\n mov rcx, QWORD PTR [rsp-40]\n add rsp, 96\n ret",
            "",
            &[],
            &[],
            false,
        )
        .expect("stack-memory labelled program is in the class");
        assert!(prog.returns);
        assert!(prog.steps.iter().any(|t| matches!(t, AsmStep::Store { .. })));
        assert!(prog.steps.iter().any(|t| matches!(t, AsmStep::StoreVec { .. })));
        assert!(prog.steps.iter().any(|t| matches!(t, AsmStep::Load { .. })));
        assert!(prog
            .steps
            .iter()
            .any(|t| matches!(t, AsmStep::JumpLabel { cond: Some(AsmCond::E), label } if label == ".L7")));
        assert!(prog
            .steps
            .iter()
            .any(|t| matches!(t, AsmStep::Label { name } if name == ".L7")));
        // Multiple `ret`s on labelled paths are in the class.
        let prog = inline_asm_program(
            "cmp rdx, 41\n jae .L1\n ret\n.L1:\n mov eax, 1\n ret",
            "",
            &[],
            &[],
            false,
        )
        .expect("multi-ret labelled program is in the class");
        assert!(prog.returns);
        // A jump to an undefined label stays out.
        assert!(inline_asm_program("je .L9\n ret", "", &[], &[], false).is_none());
        // push/pop and a base+index load and `movabs`.
        let prog = inline_asm_program(
            "push rax\n movabs rax, 206158430216\n mov eax, dword ptr [rax + rdx]\n pop rcx\n ret",
            "",
            &[],
            &[],
            false,
        )
        .expect("push/pop and indexed load are in the class");
        assert!(prog.steps.iter().any(|t| matches!(t, AsmStep::Push { .. })));
        assert!(prog.steps.iter().any(|t| matches!(t, AsmStep::Pop { .. })));
        // A memory operand through a placeholder register stays
        // out (the modelled memory is addressed by architectural
        // registers only).
        assert!(inline_asm_program(
            "mov {0}, [{1}]",
            "",
            &[asm_op(AsmOperandKind::Out, 64), asm_op(AsmOperandKind::In, 64)],
            &[],
            true,
        )
        .is_none());
    }

    #[test]
    fn inline_asm_program_goto() {
        use AsmOperandKind::*;
        let mut label = asm_op(Label, 0);
        label.reg_class = false;
        label.label_index = Some(1);
        let targets = [BasicBlock(1), BasicBlock(2)];
        let prog = inline_asm_program("jmp {0}", "", &[label.clone()], &targets, true)
            .expect("goto program is in the class");
        assert_eq!(
            prog.steps,
            vec![AsmStep::Jump {
                target: BasicBlock(2)
            }]
        );
        // The noreturn form: the same program under NORETURN.
        let prog = inline_asm_program("jmp {0}", "NORETURN", &[label.clone()], &targets, true)
            .expect("noreturn goto is in the class");
        assert_eq!(
            prog.steps,
            vec![AsmStep::Jump {
                target: BasicBlock(2)
            }]
        );
        // An unrestored label is out.
        let mut lost = label.clone();
        lost.label_index = None;
        assert!(inline_asm_program("jmp {0}", "", &[lost], &targets, true).is_none());
        // A jump that is not the last step is out.
        assert!(inline_asm_program(
            "jmp {0}\nmov {1}, 1",
            "",
            &[label, asm_op(Out, 64)],
            &targets,
            true,
        )
        .is_none());
    }

    #[test]
    fn inline_asm_program_lea() {
        use AsmOperandKind::*;
        let prog = inline_asm_program(
            "lea {0}, [{1} + 1]",
            "",
            &[asm_op(Out, 64), asm_op(In, 64)],
            &[],
            true,
        )
        .expect("lea program is in the class");
        assert_eq!(
            prog.steps,
            vec![AsmStep::Lea {
                dst: AsmDst::Operand(0, None),
                base: AsmSrc::Reg(1, None),
                disp: 1,
            }]
        );
        // A scaled index is out.
        assert!(inline_asm_program(
            "lea {0}, [{1} + {1}*4]",
            "",
            &[asm_op(Out, 64), asm_op(In, 64)],
            &[],
            true,
        )
        .is_none());
        // A memory mov (not lea) is out.
        assert!(inline_asm_program(
            "mov {0}, [{1}]",
            "",
            &[asm_op(Out, 64), asm_op(In, 64)],
            &[],
            true,
        )
        .is_none());
    }

    #[test]
    fn inline_asm_program_classification() {
        use AsmOperandKind::*;
        let out32 = asm_op(Out, 32);
        let in32 = asm_op(In, 32);
        // The Debug-form mov/add program from a real body.
        let tmpl = "[String(\"mov \"), Placeholder { operand_idx: 0, modifier: Some('e'), span: x }, String(\", \"), Placeholder { operand_idx: 1, modifier: Some('e'), span: y }, String(\"\\n\"), String(\"add \"), Placeholder { operand_idx: 0, modifier: Some('e'), span: z }, String(\", 2\")]";
        let prog = inline_asm_program(tmpl, "", &[out32.clone(), in32.clone()], &[], true)
            .expect("mov/add program is in the class");
        assert_eq!(
            prog.steps,
            vec![
                AsmStep::Mov {
                    dst: 0,
                    dst_mod: Some('e'),
                    src: AsmSrc::Reg(1, Some('e')),
                },
                AsmStep::Bin {
                    op: AsmBinOp::Add,
                    dst: 0,
                    dst_mod: Some('e'),
                    src: AsmSrc::Imm(2),
                },
            ]
        );
        assert!(!prog.returns);
        // Plain-text form with {} placeholders and a hex immediate.
        let prog = inline_asm_program(
            "sub {}, 0x10",
            "",
            &[asm_op(InOut, 64)],
            &[],
            true,
        )
        .expect("sub program is in the class");
        assert_eq!(
            prog.steps,
            vec![AsmStep::Bin {
                op: AsmBinOp::Sub,
                dst: 0,
                dst_mod: None,
                src: AsmSrc::Imm(16),
            }]
        );
        // Comment-only templates are the step-over class, and their
        // operands are not gated (explicit registers are inert).
        let mut explicit = asm_op(Out, 32);
        explicit.reg_class = false;
        let prog = inline_asm_program("/* {0} */", "", &[explicit], &[], true)
            .expect("comment-only template steps over");
        assert!(prog.steps.is_empty());
        // A destination-less empty template (noreturn) also steps
        // over (to the unreachable continuation).
        assert!(inline_asm_program("", "NORETURN", &[], &[], false).is_some());
        // The naked `ret` shape.
        let prog = inline_asm_program("ret", "", &[], &[], false).expect("naked ret");
        assert!(prog.returns);
        assert_eq!(prog.steps, vec![AsmStep::Ret]);
        // Outside the class:
        // memory reference
        assert!(inline_asm_program("mov {}, [{}]", "", &[out32.clone(), in32.clone()], &[], true).is_none());
        // a memory reference through a literal register name is
        // in the class since the stack-memory shapes (its
        // executor models the memory an architectural register
        // addresses); a placeholder base stays outside (above).
        assert!(inline_asm_program("mov eax, [rcx]", "", &[], &[], true).is_some());
        // control flow / calls / unknown mnemonics
        assert!(inline_asm_program("call {}", "", &[in32.clone()], &[], true).is_none());
        assert!(inline_asm_program("jmp {}", "", &[in32.clone()], &[], true).is_none());
        assert!(inline_asm_program("cpuid", "", &[], &[], true).is_none());
        // ret with a destination, and a destination-less program
        // without ret (noreturn with real instructions)
        assert!(inline_asm_program("ret", "", &[], &[], true).is_none());
        assert!(inline_asm_program("mov {}, 1", "NORETURN", &[out32.clone()], &[], false).is_none());
        // a sym operand in a real program
        assert!(inline_asm_program("mov {}, {}", "", &[out32.clone(), asm_op(Sym, 0)], &[], true).is_none());
        // a float-width operand (width 0 from the driver)
        assert!(inline_asm_program("mov {}, {}", "", &[out32.clone(), asm_op(In, 0)], &[], true).is_none());
        // an unknown modifier
        assert!(inline_asm_program("mov {0:w}, {1:w}", "", &[out32.clone(), in32.clone()], &[], true).is_none());
        // writing to an in-only operand
        assert!(inline_asm_program("mov {}, {}", "", &[in32.clone(), in32.clone()], &[], true).is_none());
        // AT&T syntax
        assert!(inline_asm_program("mov {}, {}", "ATT_SYNTAX", &[out32, in32], &[], true).is_none());
        // A const operand has no register: it is gated on its
        // literal bits, not on the register class.
        let mut konst = asm_op(Const, 32);
        konst.reg_class = false;
        konst.const_bits = Some(7);
        assert!(inline_asm_program(
            "mov {}, {1}",
            "",
            &[asm_op(Out, 32), konst.clone()],
            &[],
            true,
        )
        .is_some());
        konst.const_bits = None;
        assert!(inline_asm_program("mov {}, {1}", "", &[asm_op(Out, 32), konst], &[], true).is_none());
    }
}
