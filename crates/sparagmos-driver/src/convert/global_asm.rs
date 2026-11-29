//! Synthetic bodies for extern functions defined by `global_asm!`.
//!
//! An extern declaration whose definition is a `global_asm!` item
//! (the declaration names the symbol, the assembly defines it) has
//! no MIR body anywhere: Stable MIR materializes nothing for it,
//! so every call to it used to end at "call to function with no
//! converted body". The assembly is the function's body, though,
//! and it lives in the local crate's HIR, which the driver reads
//! through the compiler context the same way `mono_check` reads
//! the collector's facts. For a declaration whose symbol one of
//! the crate's `global_asm!` items defines, conversion fabricates
//! the body the assembly spells out: a single destination-less
//! `InlineAsm` terminator holding that symbol's slice of the
//! template (its label line and the directives dropped), which
//! the executors' existing asm classification runs like a naked
//! function's body — a slice ending in `ret` returns, a slice
//! ending in a `jmp` to a `sym` operand tail-calls it.
//!
//! The fabrication is deliberately narrow, matching the class
//! the executors can run: every operand of the item must be a
//! `sym` operand (a register, constant or label operand of a
//! global item has no place in a function's register file), and
//! the slice must be non-empty. Anything else keeps the
//! declaration body-less, exactly as before.
//! Bodies synthesized for functions defined by `global_asm!`.
//!
//! A function whose definition is a `global_asm!` block (declared
//! in an `extern` block and defined by the assembly text under a
//! label in the block) has no MIR body anywhere: the compiler
//! emits the assembly verbatim and links calls to the label. The
//! interpreter model can execute such a function exactly the way
//! it executes a naked function — a single `InlineAsm` block whose
//! register state the enclosing asm `call` step forwards — so the
//! converter synthesizes that body from the `global_asm!` item:
//! the segment of the item template that follows the label naming
//! the function, up to its `ret` (or the next label), becomes the
//! body template under the declared signature of the extern
//! declaration.
//!
//! Only the plain class is synthesized: the segment must classify
//! as an evaluable asm program on its own (see
//! `sm::inline_asm_program`), carry no operand placeholders of its
//! own (a segment naming constants or other symbols is outside
//! the class), and end in a `ret` step. Anything else keeps no
//! body, and a call to it stays the explicit unknown-function
//! error it is today.
//!
//! The label naming a function takes two forms: the placeholder
//! of the item's own `sym` operand for that function, and — for
//! a block with no operand naming it — the literal label equal
//! to the link symbol of an extern declaration in the crate.

use super::*;

/// One piece of a `global_asm!` template, in source order.
enum AsmPiece {
    Text(String),
    Placeholder(usize, Option<char>),
}

/// One line of a template: the pieces between two newlines.
type AsmLine = Vec<AsmPiece>;

/// Split a template into lines of pieces. The pieces come from
/// the HIR template itself, so a placeholder keeps the operand
/// index and modifier the source spelled.
fn template_lines(asm: &rustc_hir::InlineAsm<'_>) -> Vec<AsmLine> {
    let mut lines: Vec<AsmLine> = vec![Vec::new()];
    for piece in asm.template {
        match piece {
            rustc_ast::InlineAsmTemplatePiece::String(sym) => {
                for (i, part) in sym.split('\n').enumerate() {
                    if i > 0 {
                        lines.push(Vec::new());
                    }
                    if !part.is_empty() {
                        lines
                            .last_mut()
                            .unwrap()
                            .push(AsmPiece::Text(part.to_string()));
                    }
                }
            }
            rustc_ast::InlineAsmTemplatePiece::Placeholder {
                operand_idx,
                modifier,
                ..
            } => {
                lines
                    .last_mut()
                    .unwrap()
                    .push(AsmPiece::Placeholder(*operand_idx, *modifier));
            }
        }
    }
    lines
}

/// The label a line defines, when the line's text is exactly
/// `name:` (the shape a `global_asm!` symbol definition takes):
/// the name, provided it is a plain symbol name — a local label
/// (`.L...`) is control flow inside one body, never a symbol a
/// declaration can name.
fn line_label(line: &AsmLine) -> Option<&str> {
    if line.len() != 1 {
        return None;
    }
    let AsmPiece::Text(text) = &line[0] else {
        return None;
    };
    let name = text.trim().strip_suffix(':')?.trim();
    if name.is_empty()
        || name.starts_with('.')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.'))
    {
        return None;
    }
    Some(name)
}

/// Whether a line is an assembler directive (`.global`, `.type`,
/// `.section`, ...): a line whose only piece is text starting
/// with a dot and not ending in a colon. Directives steer the
/// assembler, never the register file, so a symbol's slice drops
/// them; a dot-label line ends in a colon and is kept.
fn line_is_directive(line: &AsmLine) -> bool {
    if line.len() != 1 {
        return false;
    }
    let AsmPiece::Text(text) = &line[0] else {
        return false;
    };
    let text = text.trim();
    text.starts_with('.') && !text.ends_with(':')
}

/// Render one symbol's slice of a template as the plain-text
/// template form the executors parse (`{idx}` / `{idx:mod}`
/// placeholders), or `None` when no line of the item defines
/// `symbol`, or the slice holds no instruction at all.
fn symbol_template(asm: &rustc_hir::InlineAsm<'_>, symbol: &str) -> Option<String> {
    let lines = template_lines(asm);
    let mut out: Vec<String> = Vec::new();
    let mut in_symbol = false;
    for line in &lines {
        if let Some(label) = line_label(line) {
            if in_symbol {
                if !out.is_empty() {
                    // A second symbol's label after instructions:
                    // the slice is complete.
                    break;
                }
                // A label with no instruction since the symbol's
                // own label is an alias for the same body (the
                // `foo:` / `_foo:` pair a Mach-O export spells):
                // it starts no new slice.
                continue;
            }
            in_symbol = label == symbol;
            continue;
        }
        if !in_symbol || line_is_directive(line) {
            continue;
        }
        let mut rendered = String::new();
        for piece in line {
            match piece {
                AsmPiece::Text(text) => rendered.push_str(text),
                AsmPiece::Placeholder(idx, modifier) => {
                    rendered.push('{');
                    rendered.push_str(&idx.to_string());
                    if let Some(m) = modifier {
                        rendered.push(':');
                        rendered.push(*m);
                    }
                    rendered.push('}');
                }
            }
        }
        if !rendered.trim().is_empty() {
            out.push(rendered);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out.join("\n"))
    }
}

impl Converter {
    /// The synthetic body of the extern function `def` when a
    /// local `global_asm!` item defines its symbol, built as a
    /// single destination-less `InlineAsm` terminator over the
    /// item's operands (see the module note). `None` when no
    /// local item defines the symbol, when an operand of the
    /// item is not a `sym` operand, or when the function's
    /// signature does not resolve — the declaration then stays
    /// body-less, as before.
    pub fn global_asm_body(&mut self, def: &FnDef) -> Option<sm::Body> {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, def.0);
        // Only a declaration of this very crate can be defined
        // by this crate's assembly: a foreign declaration that
        // merely shares a name with a local symbol is a
        // different function.
        if !internal.is_local() {
            return None;
        }
        // The names the assembly can define this declaration by:
        // its declared name and the symbol the compiler assigns
        // it (a `#[link_name]` import name included).
        let mut symbols: Vec<String> = vec![tcx.item_name(internal).to_string()];
        if let Some(symbol) = tcx.codegen_fn_attrs(internal).symbol_name {
            let symbol = symbol.to_string();
            if !symbols.contains(&symbol) {
                symbols.push(symbol);
            }
        }
        // The signature, for the body's locals: the return place
        // first, then the arguments in declaration order.
        let sig = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let inst = resolve_instance_guarded(*def, &GenericArgs(vec![]))?;
            Some(guarded_ty_kind(&inst.ty())?.fn_sig()?.skip_binder())
        }))
        .ok()??;
        let (output, inputs) = sig.inputs_and_output.split_last()?;
        let mut local_tys: Vec<Ty> = vec![*output];
        local_tys.extend(inputs.iter().copied());

        for local_def_id in tcx.iter_local_def_id() {
            let def_id = local_def_id.to_def_id();
            if !matches!(tcx.def_kind(def_id), rustc_hir::def::DefKind::GlobalAsm) {
                continue;
            }
            let rustc_hir::Node::Item(item) = tcx.hir_node_by_def_id(local_def_id) else {
                continue;
            };
            let rustc_hir::ItemKind::GlobalAsm { asm, .. } = &item.kind else {
                continue;
            };
            // Every operand must be a `sym` operand: it is the
            // only kind whose meaning survives the move into a
            // function body (it names a function or a static the
            // register model resolves by name).
            let mut operands: Vec<sm::InlineAsmOperand> = Vec::new();
            let mut all_sym = true;
            for (operand, _) in asm.operands {
                let name = match operand {
                    rustc_hir::InlineAsmOperand::SymFn { expr } => {
                        let rustc_hir::ExprKind::Path(rustc_hir::QPath::Resolved(_, path)) =
                            &expr.kind
                        else {
                            all_sym = false;
                            break;
                        };
                        tcx.def_path_str(path.res.def_id())
                    }
                    rustc_hir::InlineAsmOperand::SymStatic { def_id, .. } => {
                        tcx.def_path_str(*def_id)
                    }
                    _ => {
                        all_sym = false;
                        break;
                    }
                };
                let is_fn = matches!(operand, rustc_hir::InlineAsmOperand::SymFn { .. });
                operands.push(sm::InlineAsmOperand {
                    kind: sm::AsmOperandKind::Sym,
                    reg_class: false,
                    width: 0,
                    const_bits: None,
                    in_value: None,
                    out_place: None,
                    reg_name: None,
                    static_name: Some(name.clone()),
                    label_index: None,
                    call_sig: if is_fn {
                        self.asm_call_sig(&name)
                    } else {
                        None
                    },
                    fn_call_sig: None,
                    static_key: if is_fn { None } else { Some(name) },
                });
            }
            if !all_sym {
                continue;
            }
            let Some(template) = symbols
                .iter()
                .find_map(|symbol| symbol_template(asm, symbol))
            else {
                continue;
            };
            let locals: Vec<sm::LocalDecl> = local_tys
                .iter()
                .map(|ty| sm::LocalDecl {
                    ty: self.ty(ty),
                    mutability: sm::Mutability::Not,
                })
                .collect();
            let arg_count = locals.len() - 1;
            let terminator = sm::Terminator::new(sm::TerminatorKind::InlineAsm {
                template,
                operands,
                options: String::new(),
                destination: None,
                targets: Vec::new(),
                unwind: sm::UnwindAction::Unreachable,
            });
            return Some(sm::Body::new(
                locals,
                arg_count,
                vec![sm::BasicBlockData::new(terminator)],
            ));
        }
        None
    }
}


/// The placeholder token the rendered template text carries for
/// operand `idx` while segments are cut (see
/// [`render_global_asm_text`]).
fn placeholder_token(idx: usize) -> String {
    format!("\u{1}{idx}\u{2}")
}

/// Render a `global_asm!` template (HIR pieces) as one text: the
/// literal pieces verbatim, each placeholder as its token. The
/// pieces of one macro argument join with the newline the
/// compiler itself puts between the arguments of an asm template,
/// which the piece boundaries already carry in the string pieces
/// for `global_asm!` (each argument is its own piece run), so a
/// plain concatenation is the text the assembler would read.
fn render_global_asm_text(template: &[rustc_ast::InlineAsmTemplatePiece]) -> String {
    let mut out = String::new();
    for piece in template {
        match piece {
            rustc_ast::InlineAsmTemplatePiece::String(s) => out.push_str(s),
            rustc_ast::InlineAsmTemplatePiece::Placeholder { operand_idx, .. } => {
                out.push_str(&placeholder_token(*operand_idx))
            }
        }
    }
    out
}

/// Whether a trimmed line defines an asm label: a single
/// identifier-shaped token (or a placeholder token) followed by
/// a colon. Directives and instructions never take this shape
/// (an instruction's first token is followed by operands, not a
/// colon at the token's end).
fn label_line_name(line: &str) -> Option<&str> {
    let t = line.trim();
    let (head, _) = t.split_once(':')?;
    let head = head.trim();
    if head.is_empty() || head.contains(char::is_whitespace) {
        return None;
    }
    if head.starts_with('\u{1}') && head.ends_with('\u{2}') {
        return Some(head);
    }
    if head
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$'))
    {
        Some(head)
    } else {
        None
    }
}

/// The template segment a label heads: the lines after the label
/// line (plus any instruction sharing that line), up to and
/// including the first `ret` line, or up to the next label line
/// when the segment has no `ret`. `None` when the label does not
/// head a segment in the text.
fn global_asm_segment(text: &str, label: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut start: Option<(usize, &str)> = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some(name) = label_line_name(line) {
            if name == label {
                let rest = line.trim().split_once(':').map(|(_, r)| r).unwrap_or("");
                start = Some((i, rest));
                break;
            }
        }
    }
    let (head_idx, first_rest) = start?;
    let mut segment: Vec<&str> = Vec::new();
    if !first_rest.trim().is_empty() {
        segment.push(first_rest.trim());
    }
    // Stacked labels (`foo:` / `_foo:` on consecutive lines)
    // name one segment: the lines that are only a label, before
    // the first instruction line, are aliases of the same head.
    let mut body_start = head_idx + 1;
    if segment.is_empty() {
        while body_start < lines.len() {
            let l = lines[body_start].trim();
            if !l.is_empty() && label_line_name(l).is_some() && l.ends_with(':') {
                body_start += 1;
            } else {
                break;
            }
        }
    }
    for line in &lines[body_start..] {
        if label_line_name(line).is_some() {
            break;
        }
        segment.push(line);
        let t = line.trim().to_ascii_lowercase();
        if t == "ret" || t.starts_with("ret ") {
            break;
        }
    }
    let text = segment.join("\n");
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

impl Converter {
    /// Synthesize bodies for the local `global_asm!`-defined
    /// functions that conversion collected no body for (see the
    /// module comment). Returns `(name, body, def_id, def_name)`
    /// entries in the shape the collection appends to its body
    /// list. A function whose segment is outside the plain class
    /// is skipped silently: it keeps no body, exactly as today.
    pub fn global_asm_bodies(
        &mut self,
        existing: &sparagmos_mir::FastSet<&str>,
    ) -> Vec<(String, sm::Body, sm::DefId, String)> {
        let Some(tcx) = compiler_tcx() else {
            return Vec::new();
        };
        let mut out: Vec<(String, sm::Body, sm::DefId, String)> = Vec::new();
        let mut texts: Vec<String> = Vec::new();
        for local_def_id in tcx.iter_local_def_id() {
            let def_id = local_def_id.to_def_id();
            if !matches!(tcx.def_kind(def_id), rustc_hir::def::DefKind::GlobalAsm) {
                continue;
            }
            let node = tcx.hir_node_by_def_id(local_def_id);
            let rustc_hir::Node::Item(item) = node else {
                continue;
            };
            let rustc_hir::ItemKind::GlobalAsm { asm, .. } = item.kind else {
                continue;
            };
            let text = render_global_asm_text(asm.template);
            texts.push(text.clone());
            for (op_idx, (operand, _span)) in asm.operands.iter().enumerate() {
                let rustc_hir::InlineAsmOperand::SymFn { expr } = operand else {
                    continue;
                };
                let rustc_hir::ExprKind::Path(rustc_hir::QPath::Resolved(_, path)) = expr.kind
                else {
                    continue;
                };
                let fn_def_id = path.res.def_id();
                let Some(entry) = self.global_asm_fn_body(tcx, fn_def_id, op_idx, &text, existing)
                else {
                    continue;
                };
                if out.iter().any(|(n, _, _, _)| n == &entry.0) {
                    continue;
                }
                out.push(entry);
            }
        }
        // A `global_asm!` block with no `sym` operand at all
        // defines its functions by literal label alone: an
        // extern declaration whose link symbol is one of the
        // items' labels is defined by that label's segment.
        for def in rustc_public::local_crate().fn_defs() {
            let name = def.name();
            if existing.contains(name.as_str()) || out.iter().any(|(n, _, _, _)| n == &name) {
                continue;
            }
            let tcx_id = rustc_public::rustc_internal::internal(tcx, def.def_id());
            if !tcx.is_foreign_item(tcx_id) {
                continue;
            }
            // The same guard as the `sym` pass above: a
            // declaration that requires monomorphization has
            // no mono symbol to look a label up by (and
            // asking `Instance::mono` for one panics).
            if tcx.generics_of(tcx_id).requires_monomorphization(tcx) {
                continue;
            }
            let symbol = tcx
                .symbol_name(rustc_middle::ty::Instance::mono(tcx, tcx_id))
                .name
                .to_string();
            for text in &texts {
                let Some(segment) = global_asm_segment(text, &symbol) else {
                    continue;
                };
                if let Some(entry) = self.global_asm_segment_body(tcx_id, segment, existing) {
                    out.push(entry);
                    break;
                }
            }
        }
        out
    }

    /// The synthesized body of one `global_asm!`-defined
    /// function: `fn_def_id` is the extern declaration the item's
    /// `sym` operand `op_idx` names, and `text` is the item's
    /// rendered template.
    fn global_asm_fn_body(
        &mut self,
        tcx: rustc_middle::ty::TyCtxt<'_>,
        fn_def_id: rustc_span::def_id::DefId,
        op_idx: usize,
        text: &str,
        existing: &sparagmos_mir::FastSet<&str>,
    ) -> Option<(String, sm::Body, sm::DefId, String)> {
        // A generic target is outside the plain class: it has
        // no single monomorphic symbol to name a segment by
        // (asking `Instance::mono` for one panics), and the
        // body this pass synthesizes is keyed by the plain
        // declaration name, which no single instantiation
        // owns. It keeps no synthesized body, exactly as
        // before this pass existed.
        if tcx.generics_of(fn_def_id).requires_monomorphization(tcx) {
            return None;
        }
        // The label naming the function in the template: the
        // placeholder of its own `sym` operand, or the literal
        // symbol the compiler assigns it.
        let token = placeholder_token(op_idx);
        let symbol = tcx
            .symbol_name(rustc_middle::ty::Instance::mono(tcx, fn_def_id))
            .name
            .to_string();
        let segment =
            global_asm_segment(text, &token).or_else(|| global_asm_segment(text, &symbol))?;
        self.global_asm_segment_body(fn_def_id, segment, existing)
    }

    /// The synthesized body for one extern declaration from
    /// the `global_asm!` segment that defines it.
    fn global_asm_segment_body(
        &mut self,
        fn_def_id: rustc_span::def_id::DefId,
        segment: String,
        existing: &sparagmos_mir::FastSet<&str>,
    ) -> Option<(String, sm::Body, sm::DefId, String)> {
        // A segment naming operands of its own (constants, other
        // symbols) is outside the plain class: the synthesized
        // body carries no operands to bind them to.
        if segment.contains('\u{1}') {
            return None;
        }
        // The segment must classify as an evaluable asm program
        // that returns, the naked-body shape the interpreter
        // executes through an asm `call` step.
        let program = sm::inline_asm_program(&segment, "", &[], &[], false)?;
        if !program.returns {
            return None;
        }
        // The extern declaration as a Stable MIR function
        // definition: its name is the program key the call
        // sites resolve, and its declared signature gives the
        // body its locals. (Foreign declarations are not local
        // items, so the item scan never enumerated this one;
        // the crate fn definitions do carry it.)
        let stable_id = rustc_public::rustc_internal::stable(fn_def_id);
        let def = rustc_public::local_crate()
            .fn_defs()
            .into_iter()
            .find(|d| d.def_id() == stable_id)?;
        let name = def.name();
        if existing.contains(name.as_str()) {
            return None;
        }
        let instance = resolve_instance_guarded(def, &GenericArgs(vec![]))?;
        let ty = instance.ty();
        let sig = guarded_ty_kind(&ty)?.fn_sig()?.skip_binder();
        if sig.c_variadic {
            return None;
        }
        let (output, inputs) = sig.inputs_and_output.split_last()?;
        let mut local_decls = vec![sm::LocalDecl::new(self.ty(output))];
        for input in inputs {
            local_decls.push(sm::LocalDecl::new(self.ty(input)));
        }
        let def_id = self.instance_def_id(def.def_id(), &instance);
        let terminator = sm::Terminator::new(sm::TerminatorKind::InlineAsm {
            template: segment,
            operands: Vec::new(),
            options: String::new(),
            destination: None,
            targets: Vec::new(),
            unwind: sm::UnwindAction::Continue,
        });
        let body = sm::Body::new(
            local_decls,
            inputs.len(),
            vec![sm::BasicBlockData::new(terminator)],
        );
        Some((name.clone(), body, def_id, name))
    }
}
