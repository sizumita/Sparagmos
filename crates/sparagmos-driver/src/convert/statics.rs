//! Foreign (extern-block) items and the extern-item-impl (EII) implementations they resolve to.

use super::*;

/// Whether the static `def` is a foreign static (an item of an
/// `extern` block). A foreign static has no initializer by
/// construction, and asking the compiler to evaluate one ICEs
/// inside the typeck query ("can't type-check body of ..."):
/// evaluating a static initializer goes through the item's MIR
/// body, which a foreign item does not have. The ICE diagnostic
/// poisons the whole compilation even when the panic itself is
/// contained, so the evaluation must not be attempted — callers
/// handle the storage without it (a reference decoded against
/// an uninitialized seed, or no decode at all).
/// Outside a compilation callback there is no context to ask;
/// the static is reported non-foreign, preserving the caller's
/// plain behavior.
pub(crate) fn static_is_foreign(def: &mir::mono::StaticDef) -> bool {
    let Some(tcx) = compiler_tcx() else {
        return false;
    };
    let internal = rustc_public::rustc_internal::internal(tcx, def.def_id());
    tcx.is_foreign_item(internal)
}

/// Whether the static `def` can take part in the optimising
/// build's constant merge (see `Converter::merged_static`):
/// it has an initializer of its own (not a foreign item), and
/// its storage is neither mutable nor thread-local. Mutable
/// storage can change after startup, so a constant merged
/// into it would observe writes the native build keeps
/// separate; a thread-local's storage is per-thread, which no
/// constant denotes. Asked of the compiler under the usual
/// screen: a question that cannot be answered answers "not
/// mergeable", keeping the constant at its own address.
pub(crate) fn static_is_mergeable(def: &mir::mono::StaticDef) -> bool {
    if static_is_foreign(def) {
        return false;
    }
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, def.def_id());
        if tcx.is_mutable_static(internal) {
            return Some(false);
        }
        let flags = tcx.codegen_fn_attrs(internal).flags;
        if flags.contains(
            rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags::THREAD_LOCAL,
        ) {
            return Some(false);
        }
        Some(true)
    })
    .unwrap_or(false)
}

/// The alignment the static item `def_id`'s own attributes
/// demand (`#[rustc_align_static(N)]`, recorded by the compiler
/// in the item's codegen attributes alongside its link section
/// and import linkage), in bytes. `None` when the item carries
/// no such attribute, when there is no compilation context to
/// ask, or when the question cannot be answered.
pub(crate) fn static_declared_align(def_id: &rustc_public::DefId) -> Option<u64> {
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, *def_id);
        tcx.codegen_fn_attrs(internal)
            .alignment
            .map(|align| align.bytes())
    })
}

/// The static that provides the storage of the extern-item-impl
/// (EII) declaration `def`, when `def` is one. An EII
/// declaration (`#[eii(name)] static X: T;`, or one carrying a
/// default initializer) is a foreign item: it has no
/// initializer of its own and evaluating it panics (see
/// `static_is_foreign`). The value lives in the one
/// implementation registered for the declaration in this
/// compilation - an explicit `#[name] static Y: T = ..;` or
/// the declaration's own default, which the compiler registers
/// as an implementation too - and that implementation is an
/// ordinary static whose storage IS the declaration's storage.
/// The compiler's `externally_implementable_items` registry
/// names them; an explicit implementation overrides the
/// default (see the selection in the body). `None` when the
/// item is not an EII declaration, when no implementation is
/// registered, when the registrations do not resolve to one
/// implementation, or when the implementation cannot be named
/// as a `StaticDef`.
pub(crate) fn eii_impl_static(
    def: &mir::mono::StaticDef,
) -> Option<mir::mono::StaticDef> {
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal =
            rustc_public::rustc_internal::internal(tcx, def.def_id());
        // The registry is per crate: a crate's map names the
        // implementations recorded for that crate, so an
        // implementation defined in a different crate than the
        // declaration -- the declaration in an auxiliary crate,
        // the implementation in the crate being compiled, or
        // the other way round -- appears only in its own
        // crate's map, never in the declaration's. The
        // compiler's own EII check merges every crate's map
        // for exactly this reason (see
        // the check_externally_implementable_items pass in
        // rustc_passes), and the resolution does the same:
        // every registration of this declaration, from the
        // local crate and every external crate, is a candidate.
        let mut impl_ids: Vec<rustc_span::def_id::DefId> = Vec::new();
        for cnum in tcx
            .crates(())
            .iter()
            .chain(std::iter::once(&rustc_span::def_id::LOCAL_CRATE))
        {
            let map = tcx.externally_implementable_items(*cnum);
            if let Some((_, impls)) = map.get(&internal) {
                for id in impls.keys() {
                    if !impl_ids.contains(id) {
                        impl_ids.push(*id);
                    }
                }
            }
        }
        if impl_ids.is_empty() {
            return None;
        }
        // The registrations hold every implementation of the
        // declaration, the declaration's own default among
        // them when it has one: the default is registered
        // under an item carrying the declaration's own name.
        // An explicit implementation overrides the default,
        // so with several registrations the implementation
        // is the one whose name is not the declaration's.
        // Several such registrations are a duplication the
        // compiler itself reports; none at all (a default
        // registered beside a same-named item in another
        // module) leaves the declaration unimplemented here.
        let impl_internal = if impl_ids.len() == 1 {
            impl_ids[0]
        } else {
            let decl_name = tcx.item_name(internal);
            let explicit: Vec<_> = impl_ids
                .iter()
                .filter(|id| tcx.item_name(**id) != decl_name)
                .collect();
            if explicit.len() == 1 {
                *explicit[0]
            } else {
                return None;
            }
        };
        let impl_id = rustc_public::rustc_internal::stable(impl_internal);
        let mut crates = vec![rustc_public::local_crate()];
        crates.extend(rustc_public::external_crates());
        crates
            .iter()
            .flat_map(|krate| krate.statics())
            .find(|candidate| candidate.def_id() == impl_id)
    })
}

/// The instance that provides the body of the extern-item-impl
/// (EII) declaration `inst` names, when it names one. An EII
/// function declaration (`#[eii(name)] pub fn f(..);`, or one
/// carrying a default body) is a foreign item: it has no MIR
/// body of its own, so a call to it stops as a call to a
/// function with no converted body. The body lives in the one
/// implementation registered for the declaration in this
/// compilation - an explicit `#[name] fn g(..) { .. }` or the
/// declaration's own default, which the compiler registers as
/// an implementation too - and that implementation is an
/// ordinary function whose body, instantiated with the
/// declaration's own generic arguments (an implementation
/// carries the declaration's signature), IS the declaration's
/// body. The compiler's `externally_implementable_items`
/// registry names them; an explicit implementation overrides
/// the default (see the selection in the body). `None` when
/// the item is not an EII declaration, when no implementation
/// is registered, or when the registrations do not resolve
/// to one implementation.
pub fn eii_impl_instance(
    inst: &rustc_public::mir::mono::Instance,
) -> Option<rustc_public::mir::mono::Instance> {
    let impl_def = screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal =
            rustc_public::rustc_internal::internal(tcx, inst.def.def_id());
        // The registry is per crate, exactly as for statics
        // (see `eii_impl_static`): a crate's map names the
        // implementations recorded for that crate, so an
        // implementation defined in a different crate than
        // the declaration appears only in its own crate's
        // map. Merge every crate's map, the way the
        // compiler's own EII check does.
        let mut explicit: Vec<rustc_span::def_id::DefId> = Vec::new();
        let mut defaults: Vec<rustc_span::def_id::DefId> = Vec::new();
        for cnum in tcx
            .crates(())
            .iter()
            .chain(std::iter::once(&rustc_span::def_id::LOCAL_CRATE))
        {
            let map = tcx.externally_implementable_items(*cnum);
            if let Some((_, impls)) = map.get(&internal) {
                for (id, imp) in impls {
                    let list = if imp.is_default {
                        &mut defaults
                    } else {
                        &mut explicit
                    };
                    if !list.contains(id) {
                        list.push(*id);
                    }
                }
            }
        }
        // An explicit implementation overrides the default.
        // More than one explicit implementation is a
        // duplication the compiler itself reports, and a
        // declaration carries at most one default, so
        // anything but exactly one chosen registration
        // leaves the declaration unimplemented here.
        let chosen = if explicit.len() == 1 {
            explicit[0]
        } else if explicit.is_empty() && defaults.len() == 1 {
            defaults[0]
        } else {
            return None;
        };
        Some(rustc_public::rustc_internal::stable(chosen))
    })?;
    resolve_instance_guarded(rustc_public::ty::FnDef(impl_def), &inst.args())
}

impl Converter {
    /// Record the seeds of core's generated unicode skiplist
    /// tables (the `core::unicode::unicode_data` property
    /// modules' `SHORT_OFFSET_RUNS` and `OFFSETS` statics) in
    /// [`Converter::extra_static_seeds`].
    ///
    /// The tables' only reader is each module's
    /// `lookup_slow`, which has no MIR body in the shipped
    /// core, so no converted body ever references these
    /// statics and the ordinary seed path — a seed rides
    /// inside a converted `StaticRef` constant — cannot
    /// reach them. The `lookup_slow` runtime model reads the
    /// tables from the program's seed table by name, so they
    /// are recorded directly: every static of every crate
    /// whose name has the table shape is decoded against its
    /// declared type, exactly as a whole-static reference's
    /// seed is decoded. A table whose initializer cannot be
    /// decoded gets no entry; naming it at run time then
    /// fails with the explicit no-seed error, never a
    /// guessed answer.
    pub fn note_unicode_data_tables(&mut self) {
        let mut crates = vec![rustc_public::local_crate()];
        crates.extend(rustc_public::external_crates());
        for def in crates.iter().flat_map(|krate| crate_statics(krate)) {
            let name = def.name();
            if !is_unicode_data_table(&name) || self.extra_static_seeds.contains_key(&name) {
                continue;
            }
            let Some(ty) = scan_question(|| def.ty()) else {
                continue;
            };
            let Some(alloc) =
                scan_question(|| self.static_initializer(&def)).flatten()
            else {
                continue;
            };
            if let Some(seed) =
                scan_question(|| self.decode_const(&ty, &alloc, 0, 0)).flatten()
            {
                let Some(sm_ty) = scan_question(|| self.ty(&ty)) else {
                    continue;
                };
                self.extra_static_seeds
                    .insert(name, sm::StaticSeedDef { ty: sm_ty, init: seed });
            }
        }
    }
}

/// The statics of one crate, enumerated under the same
/// containment as the demand passes' foreign scans (see
/// `foreign_fn_defs` in the driver binary): enumerating a
/// crate's items asks the compiler for each item's kind, and
/// a kind query an earlier contained panic poisoned aborts
/// with the compiler's fatal error instead of answering,
/// taking the whole compilation with it. A crate that cannot
/// be enumerated contributes no statics here — the unicode
/// tables live in core, so a foreign crate that fails
/// enumeration loses nothing this pass exists to record —
/// and one unenumerable crate must not abort the conversion.
pub(crate) fn crate_statics(krate: &rustc_public::Crate) -> Vec<mir::mono::StaticDef> {
    scan_question(|| krate.statics()).unwrap_or_default()
}

/// One speculative question of the statics scans, asked
/// under the containment the driver's speculative questions
/// require (compare `with_instance_resolution_contained` in
/// `guard.rs`, which covers the same ground for instance
/// resolution): the scans interrogate statics of every
/// crate in the graph -- items the compilation itself may
/// never touch -- so a question's failure is the scan's own
/// bookkeeping outcome, never the compilation's verdict.
/// Three side channels are kept clean:
///
/// - A panic is contained and answered as "no answer": a
///   static (or crate) that cannot be interrogated names
///   no constructor and seeds no table. The containment
///   covers every call the scan makes into the compiler,
///   including the ones that look like pure data access:
///   reading a fetched type's kind can evaluate the
///   constant a generic argument carries, which drives
///   the query engine like any other question.
/// - The panic's hook record is consumed (cleared before,
///   taken after): a record left standing is read by the
///   run's final report as a panic that escaped the run
///   (`report_failed_run` in the driver binary), which
///   misreports an ordinary failed compilation as a
///   conversion panic. Asking after one sysroot crate's
///   statics trips exactly this: the bridge's kind query
///   for an item whose kind the metadata does not carry
///   raises the compiler's `bug!`, whose diagnostic
///   formatting then panics inside the metadata decoder --
///   a contained cascade that, unconsumed, turned every
///   lint-failing test whose crate graph holds that crate
///   into a compiler-crash verdict.
/// - Diagnostics the question emits are discounted (the
///   session error count is restored when the question
///   added to it, the same snapshot-and-restore the
///   collector replay applies to its speculative forces in
///   `mono_check`): evaluating a sysroot
///   initialiser-section static's initialiser drives the
///   query engine past the crate's own recursion limit, an
///   error the reference compilation -- which never asks
///   -- does not produce. The discount applies only when
///   the count was clean when the question was asked: a
///   count a genuine diagnostic already raised is the
///   compilation's own verdict and is left standing, and
///   the scan's questions build no bodies, so they can
///   emit no lint verdicts of their own -- every
///   diagnostic they add is their own machinery's.
///
/// A compiler-bug panic the question trips is still noted
/// in the bug-witness list by the panic hook; no verdict
/// authority scopes these scans, so the note is never read
/// (see `note_panic_observation`).
fn scan_question<R>(question: impl FnOnce() -> R) -> Option<R> {
    let errors_before = compiler_tcx().map(|tcx| tcx.dcx().err_count());
    clear_captured_panic();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(question));
    let _ = take_captured_panic();
    if let (Some(tcx), Some(0)) = (compiler_tcx(), errors_before) {
        let dcx = tcx.dcx();
        if dcx.err_count() > 0 {
            dcx.reset_err_count();
        }
    }
    result.ok()
}

/// Whether the item name is one of core's generated unicode
/// skiplist tables: a `SHORT_OFFSET_RUNS` or `OFFSETS`
/// static inside a `unicode_data` property module.
fn is_unicode_data_table(name: &str) -> bool {
    name.contains("::unicode_data::")
        && (name.ends_with("::SHORT_OFFSET_RUNS") || name.ends_with("::OFFSETS"))
}

/// The link symbol the compiler assigns to the static `def`,
/// when it can be asked: `#[no_mangle]` / `#[export_name]`
/// definitions carry their export name, foreign declarations
/// the name they import (a `#[link_name]` included), and every
/// other static its mangled name, which no other static
/// shares. Asking can panic for shapes the compiler cannot
/// name; the question is contained and such a static simply
/// has no symbol here.
fn static_link_symbol(def: &mir::mono::StaticDef) -> Option<String> {
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, def.def_id());
        let instance = rustc_middle::ty::Instance::mono(tcx, internal);
        Some(tcx.symbol_name(instance).name.to_string())
    })
}

/// The defined static whose storage a foreign static's import
/// binds to, when the session contains one: a declaration in
/// an `extern` block (or a `#[linkage]` declaration) names a
/// link symbol, and a definition anywhere in the session's
/// crates — the auxiliary crates a test links included —
/// carrying the same symbol is the storage the declaration's
/// references denote. The match is by the compiler's own
/// symbol names, so it holds across crate boundaries and
/// export attributes. A foreign static with no definition in
/// the session (a C library's variable, say) gets `None`.
pub(crate) fn foreign_static_definition(
    def: &mir::mono::StaticDef,
) -> Option<mir::mono::StaticDef> {
    let symbol = static_link_symbol(def)?;
    for krate in
        std::iter::once(rustc_public::local_crate()).chain(rustc_public::external_crates())
    {
        for candidate in crate_statics(&krate) {
            if candidate.def_id() == def.def_id() {
                continue;
            }
            if static_link_symbol(&candidate).as_deref() != Some(symbol.as_str()) {
                continue;
            }
            if static_is_foreign(&candidate) {
                continue;
            }
            return Some(candidate);
        }
    }
    None
}

impl Converter {
    /// Record the program's pre-main constructors in
    /// [`Converter::init_constructors`]: for every static in
    /// every crate of the compilation whose `#[link_section]`
    /// places it in an initialiser section (`.init_array` and
    /// its platform spellings), decode the static's
    /// initialiser and record the name of each function body
    /// it names, in the order the sections run them.
    ///
    /// These are the `#[used]` function-pointer statics a
    /// crate graph leaves for the platform to call before
    /// `main` (the shapes of
    /// `tests/ui/runtime/stdout-before-main.rs` and
    /// `tests/ui/attributes/used_with_archive.rs`): nothing in
    /// a converted body references them, so without this
    /// record the interpreter has no way to know they exist.
    /// A constructor whose body the collection did not hold
    /// is not recorded -- it names nothing the interpreter
    /// could run, the same policy as the crate graph's
    /// `panic_handler` record.
    pub fn note_init_constructors(&mut self, body_names: &sparagmos_mir::FastSet<&str>) {
        let mut found: Vec<((u8, u64), String)> = Vec::new();
        let mut crates = vec![rustc_public::local_crate()];
        crates.extend(rustc_public::external_crates());
        for def in crates.iter().flat_map(|krate| crate_statics(krate)) {
            // An anonymous static the compiler generated
            // for a nested allocation cannot be asked for
            // its type (see `static_is_nested`), and it
            // cannot name a constructor either: skip it
            // before any question is asked of it.
            if scan_question(|| static_is_nested(&def)).unwrap_or(false) {
                continue;
            }
            // An initialiser section holds function pointers:
            // any other static shape cannot name a
            // constructor, and asking after its section is
            // wasted work over the whole crate graph's
            // statics. The classification is part of the
            // question: reading the fetched type's kind can
            // itself drive the query engine (a generic
            // argument's constant is evaluated on the way),
            // so it belongs inside the containment, not
            // after it.
            let Some(ty) = scan_question(|| {
                let ty = def.ty();
                init_section_candidate_ty(&ty).then_some(ty)
            })
            .flatten()
            else {
                continue;
            };
            let Some(section) = scan_question(|| static_link_section(&def)).flatten()
            else {
                continue;
            };
            let Some(order) = init_section_order(&section) else {
                continue;
            };
            let Some(alloc) =
                scan_question(|| self.static_initializer(&def)).flatten()
            else {
                continue;
            };
            let Some(value) =
                scan_question(|| self.decode_const(&ty, &alloc, 0, 0)).flatten()
            else {
                continue;
            };
            for target in const_fn_targets(&value) {
                if target.krate != 0 {
                    continue;
                }
                let Some(name) = self.def_names.get(target.index as usize) else {
                    continue;
                };
                if body_names.contains(name.as_str()) {
                    found.push((order, name.clone()));
                }
            }
        }
        // Stable: entries of one order class keep the
        // enumeration order (the local crate first, then the
        // external crates in session order).
        found.sort_by_key(|(order, _)| *order);
        self.init_constructors = found.into_iter().map(|(_, name)| name).collect();
    }
}

/// Whether a static's declared type can hold initialiser
/// entries: a function pointer, or an array of function
/// pointers.
fn init_section_candidate_ty(ty: &rustc_public::ty::Ty) -> bool {
    use rustc_public::ty::{RigidTy, TyKind};
    match ty.kind() {
        TyKind::RigidTy(RigidTy::FnPtr(_)) => true,
        TyKind::RigidTy(RigidTy::Array(elem, _)) => {
            matches!(elem.kind(), TyKind::RigidTy(RigidTy::FnPtr(_)))
        }
        _ => false,
    }
}

/// Whether `section` (a `#[link_section]` spelling) names an
/// initialiser section whose entries the platform runs
/// before `main`, with the order key the section carries:
/// ELF `.init_array.<priority>` sections run first, in
/// ascending priority order, ahead of the plain
/// `.init_array`; the legacy `.ctors` sections fold in after
/// them; the Mach-O (`__mod_init_func`) and PE (`.CRT$XCU`)
/// spellings keep enumeration order among themselves.
/// `None` for any other section.
fn init_section_order(section: &str) -> Option<(u8, u64)> {
    if let Some(suffix) = section.strip_prefix(".init_array.") {
        return Some(match suffix.parse::<u64>() {
            Ok(priority) => (0, priority),
            Err(_) => (1, 0),
        });
    }
    if section == ".init_array" {
        return Some((1, 0));
    }
    if let Some(suffix) = section.strip_prefix(".ctors.") {
        return Some(match suffix.parse::<u64>() {
            Ok(priority) => (2, priority),
            Err(_) => (3, 0),
        });
    }
    if section == ".ctors" {
        return Some((3, 0));
    }
    if section.contains("__mod_init_func") || section.starts_with(".CRT$XCU") {
        return Some((4, 0));
    }
    None
}

/// Whether the foreign static `def` imports its symbol with
/// weak linkage (`#[linkage = "extern_weak"]`): the symbol is
/// allowed to be undefined, and an undefined weak symbol's
/// address is the null address, so a program that takes the
/// declaration's value reads the null pointer rather than
/// storage contents.
/// The initial value of a foreign static whose contents are
/// fixed by the `rust_test_helpers` C library, when the static
/// is one of that library's modelled globals: the C source
/// (`tests/auxiliary/rust_test_helpers.c`) defines
/// `int rust_dbg_static_mut = 3;`, so a declaration importing
/// that symbol denotes storage holding 3 before the program
/// runs, exactly as the modelled helper *functions* in
/// `foreign_helper_lookup` carry the C bodies' fixed semantics.
/// Any other foreign static gets `None` here and keeps the
/// uninitialised seed `foreign_static_seed` otherwise decides:
/// inventing an initial value for a C library variable the
/// session knows nothing about would fabricate program state.
pub(crate) fn foreign_helper_static_seed(
    def: &mir::mono::StaticDef,
) -> Option<sm::ConstValue> {
    let symbol = static_link_symbol(def);
    let item = screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, def.def_id());
        Some(tcx.item_name(internal).to_string())
    });
    let is_dbg_static_mut = symbol.as_deref() == Some("rust_dbg_static_mut")
        || item.as_deref() == Some("rust_dbg_static_mut");
    if is_dbg_static_mut {
        return Some(sm::ConstValue::Scalar(sm::Scalar::Int {
            data: 3,
            size: 4,
        }));
    }
    None
}

pub(crate) fn static_is_extern_weak(def: &mir::mono::StaticDef) -> bool {
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, def.def_id());
        // A foreign item's `#[linkage]` is recorded in the
        // codegen attrs' import linkage (the field the
        // compiler's own `get_static` applies when it declares
        // the import); the plain linkage field carries the
        // attribute of definitions only.
        Some(
            tcx.codegen_fn_attrs(internal).import_linkage
                == Some(rustc_attr_ir::Linkage::ExternalWeak),
        )
    })
    .unwrap_or(false)
}

/// Whether the static is an anonymous one the compiler
/// generated for a nested allocation inside another
/// item's initialiser (the promoted temporary of
/// `static X: &T = &expr;`): its HIR node is synthetic
/// and the compiler's `type_of` has no case for it — it
/// ICEs, and the bug diagnostic the ICE emits fails the
/// compilation even though the panic itself is
/// contained, so the question must not be asked at all.
/// A generated static cannot name a pre-main
/// constructor either: an initialiser section comes
/// from a `#[link_section]` attribute on a named item,
/// which a generated def never carries.
fn static_is_nested(def: &mir::mono::StaticDef) -> bool {
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, def.def_id());
        match tcx.def_kind(internal) {
            rustc_hir::def::DefKind::Static { nested, .. } => Some(nested),
            _ => Some(false),
        }
    })
    .unwrap_or(false)
}

/// The `#[link_section]` spelling of a static, from the
/// compiler's codegen attributes for the item: the fact the
/// pre-main constructor record rests on, which Stable MIR
/// does not carry.
fn static_link_section(def: &mir::mono::StaticDef) -> Option<String> {
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, def.def_id());
        tcx.codegen_fn_attrs(internal)
            .link_section
            .map(|section| section.as_str().to_string())
    })
}

/// The callable items a decoded initialiser value names: a
/// function item or non-capturing closure value itself, or
/// the elements of an array of them (an initialiser section
/// is an array of function pointers by construction, and a
/// static may spell it as one array instead of one pointer
/// per static).
fn const_fn_targets(value: &sm::ConstValue) -> Vec<sm::DefId> {
    match value {
        sm::ConstValue::FnDef(def) => vec![*def],
        sm::ConstValue::Closure(def, env) => {
            let mut out = vec![*def];
            out.extend(env.iter().flat_map(const_fn_targets));
            out
        }
        sm::ConstValue::Tuple(elems) => elems.iter().flat_map(const_fn_targets).collect(),
        _ => Vec::new(),
    }
}

/// Whether this compilation is optimised (its opt-level is
/// above 0): the session's own resolution of its argument
/// list, asked under the screening the driver's speculative
/// questions require. Outside a compilation context the
/// answer is no -- the unoptimised reading, under which
/// `identify_static_copy` identifies nothing.
fn session_merges_constants() -> bool {
    screen_question(|| {
        let tcx = compiler_tcx()?;
        Some(tcx.sess.opts.optimize != rustc_session::config::OptLevel::No)
    })
    .unwrap_or(false)
}

/// The largest initialiser a detached constant copy is
/// identified against (see `identify_static_copy`): the copies
/// this identification exists for are the scalar and small
/// aggregate constants a const generic argument or a constant
/// propagation step materialises, and a larger allocation is
/// a table or buffer whose contents repeating a static's would
/// be a coincidence of bulk data, not a lost identity.
const MAX_STATIC_COPY_BYTES: usize = 512;

impl Converter {
    /// The local static whose storage a detached constant
    /// allocation copies, when the identification is exact.
    ///
    /// A reference constant's provenance usually names its
    /// pointee allocation directly, and a pointee in a static
    /// resolves to the static itself (the static arm of
    /// `decode_ref`). But a value that passed through a const
    /// generic argument -- or another constant evaluation the
    /// compiler materialised as its own allocation -- can carry
    /// a plain memory allocation holding a byte-for-byte copy
    /// of a static's initialiser instead: the identity that the
    /// value is a reference *to that static* is lost in the
    /// materialisation, and the decoded reference denotes a
    /// detached snapshot, so an address comparison against the
    /// static itself (a `ptr::eq` the guest performs) answers
    /// false. Native codegen merges such a constant with the
    /// identical static it duplicates (the merged-globals
    /// behaviour the `const_generics` ui test's optimised
    /// revision pins), so the copy and the static share an
    /// address there. This identification restores the same
    /// sharing in the conversion: a qualifying allocation is
    /// decoded as a reference to the one static it copies.
    ///
    /// The identification is deliberately narrow. The target
    /// must be a whole, immutable, provenance-free allocation
    /// no larger than `MAX_STATIC_COPY_BYTES` (a copy carrying
    /// pointers names its pointees, and its identity question
    /// is theirs, not a byte comparison's), the pointee type
    /// must be the static's declared type, and exactly one
    /// local static may carry the contents: two statics with
    /// identical initialisers leave the copy unidentified,
    /// since it names neither. Foreign statics have no
    /// initialiser to compare against and never participate.
    /// Mutable statics never participate either: a copy of a
    /// mutable static's initial contents is a snapshot of one
    /// moment, not the storage.
    pub(crate) fn identify_static_copy(
        &mut self,
        inner: &rustc_public::ty::Ty,
        target: &Allocation,
    ) -> Option<mir::mono::StaticDef> {
        if target.bytes.is_empty()
            || target.bytes.len() > MAX_STATIC_COPY_BYTES
            || !target.provenance.ptrs.is_empty()
            || target.mutability != mir::Mutability::Not
        {
            return None;
        }
        if self.static_copy_index.is_none() {
            // The merging this identification models is an
            // optimising codegen step: an unoptimised build
            // keeps a constant copy and the static it duplicates
            // at distinct addresses, and the guest can observe
            // the distinction, so in such a session nothing is
            // ever identified (the index stays empty).
            self.static_copy_index = Some(if session_merges_constants() {
                self.build_static_copy_index()
            } else {
                sparagmos_mir::FastMap::default()
            });
        }
        let index = self.static_copy_index.as_ref()?;
        index
            .get(&(*inner, target.align, target.bytes.clone()))?
            .clone()
    }

    /// Build the content index `identify_static_copy`
    /// consults: every local static whose initialiser is
    /// immutable, provenance-free and within the size cap,
    /// keyed by its declared type, alignment and exact
    /// initialiser bytes. Evaluating the initialisers charges
    /// the materialisation-work budget of the decode in
    /// flight, so the budgets are snapshotted before and
    /// restored after: the build is the conversion's own
    /// bookkeeping, invisible to the decode that triggered it.
    /// The evaluations themselves stay in the initialiser
    /// cache, where the decodes that follow reuse them.
    fn build_static_copy_index(
        &mut self,
    ) -> sparagmos_mir::FastMap<
        (rustc_public::ty::Ty, u64, Vec<Option<u8>>),
        Option<mir::mono::StaticDef>,
    > {
        let mut index = sparagmos_mir::FastMap::default();
        let saved_budget = self.const_budget;
        let saved_scan_budget = self.const_scan_budget;
        let saved_work_budget = self.const_work_budget;
        let saved_budget_failed = self.const_budget_failed;
        let saved_scan_failed = self.const_scan_failed;
        let saved_work_failed = self.const_work_failed;
        let items = scan_question(|| rustc_public::all_local_items()).unwrap_or_default();
        for item in items.iter() {
            if !matches!(item.kind(), rustc_public::ItemKind::Static) {
                continue;
            }
            let Ok(def) = mir::mono::StaticDef::try_from(item.clone()) else {
                continue;
            };
            if static_is_foreign(&def) {
                continue;
            }
            let Some(alloc) =
                scan_question(|| self.static_initializer(&def)).flatten()
            else {
                continue;
            };
            if alloc.bytes.is_empty()
                || alloc.bytes.len() > MAX_STATIC_COPY_BYTES
                || !alloc.provenance.ptrs.is_empty()
                || alloc.mutability != mir::Mutability::Not
            {
                continue;
            }
            let id = self.crate_def_id(&def);
            let Some(ty) = self.static_tys.get(&id).cloned() else {
                continue;
            };
            let key = (ty, alloc.align, alloc.bytes.clone());
            match index.entry(key) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    // A second static with the same contents:
                    // the key names no single static.
                    *e.get_mut() = None;
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(Some(def));
                }
            }
        }
        self.const_budget = saved_budget;
        self.const_scan_budget = saved_scan_budget;
        self.const_work_budget = saved_work_budget;
        self.const_budget_failed = saved_budget_failed;
        self.const_scan_failed = saved_scan_failed;
        self.const_work_failed = saved_work_failed;
        index
    }
}
