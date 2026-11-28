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
