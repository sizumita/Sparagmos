//! Reachability collection of non-local function bodies.
//!
//! The driver converts the local crate's items; calls from those
//! bodies into library functions (std / core / alloc, trait impls in
//! other crates, ...) otherwise have no body in the resulting
//! program, so the interpreter can only run them when it models them
//! as builtins. This module walks the call graph of the converted
//! local bodies on the Stable MIR side, resolves every `FnDef` call
//! target to a monomorphic instance, and fetches the bodies Stable
//! MIR can provide, so they are converted and included in the
//! program like local functions.
//!
//! What can and cannot be obtained (measured against Rust 1.100.0):
//! - Generic functions and `#[inline]` / const functions of other
//!   crates: a body is available, eagerly monomorphized with all
//!   constants evaluated (`Vec::push`, `Option::unwrap`,
//!   `core::panicking::assert_failed`, trait impl methods, ...).
//! - Non-generic, non-inline functions of other crates: no body is
//!   shipped in the crate metadata, so they stay body-less
//!   (`core::panicking::panic`, `std::rt::panic_fmt`, the
//!   `__rust_alloc*` allocation symbols, `str::to_uppercase`, ...).
//! - Compiler intrinsics: no body, except the few that carry a
//!   fallback body (e.g. `integer_max`), which is collected like any
//!   other body.
//! - Dynamic dispatch has no `FnDef` call target at all and is not
//!   affected by this collection.
//!
//! Boundaries:
//! - Functions the interpreter implements as builtins
//!   (`sparagmos_interp::builtins`) are not collected: the runtime's
//!   modelled implementation owns those definition names, and the
//!   interpreter prefers converted bodies over builtins, so a
//!   collected body would shadow the model. The exclusion is per
//!   definition, matching the builtin registry's granularity. One
//!   family is excepted under the driver's MIR-sysroot
//!   configuration (`--mir-sysroot`): the print/`fmt` entry
//!   family's claims retire (see
//!   `sparagmos_interp::builtins::mir_std_retires_claim`), and
//!   its bodies are collected from std's own MIR like any other
//!   definition's.
//!   The one exception is a definition demanded *as a value* of a
//!   kind the value-demand exception covers (see
//!   `value_demand_needs_body`): a call through the value names
//!   the plain definition with no call site for conversion to
//!   bake a builtin into, so the real body is collected for it.
//! - Targets whose resolved instance belongs to the local crate are
//!   the local item loop's business and are skipped here.
//! - One function's conversion failure never stops the others: each
//!   collected body is converted on its own and failures are
//!   recorded per function in the report.
//! - Collection is capped at [`MAX_COLLECTED_BODIES`] bodies per
//!   program; the caller passes the remaining budget to each pass
//!   (the driver runs further passes over bodies the first pass
//!   unlocked), and targets past the cap are recorded with that
//!   reason instead of being collected, so the cutoff is visible
//!   in the report.
//! - The order bodies are scanned in is the pass's
//!   [`CollectionOrder`]: convert mode walks first-in-first-out,
//!   while the executing modes walk execution-first (demand
//!   distance from the entry, call edges before value mentions),
//!   so when the cap binds the bodies cut are the weakest-demand
//!   periphery rather than whatever the walk reached last.
//! - `FnDef` constants a body materializes as *values* are demand
//!   targets on equal footing with call targets (Lane CP): an
//!   external constructor or function used as a value (`let f =
//!   Some;`) gets its instance collected the same way, subject to
//!   the same builtin exclusion and cap.
//! - The Stable MIR bodies obtained during the walk are returned
//!   alongside the converted bodies ([`CollectedFns::walked_bodies`]):
//!   targets resolving to local items are skipped here, but a
//!   collected foreign body can be the only place that demands a
//!   monomorphic instance of a generic local definition, and the
//!   caller's local-instance collection scans these bodies for
//!   exactly those demands.

use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};

use rustc_public::mir::mono::{Instance, InstanceKind};
use rustc_public::mir::{self, AggregateKind, Operand, Rvalue, StatementKind, TerminatorKind};
use rustc_public::ty::{
    ClosureDef, GenericArgKind, GenericArgs, RigidTy, Ty, TyKind, UintTy,
};
use rustc_public::{CrateDef, CrateDefType as _};

use sparagmos_mir as sm;

use crate::convert::{
    args_mention_params, closure_kind, guarded_ty_kind, stable_mir_panic_reason, Converter,
};
use crate::report::{FnOutcome, FnReport};

/// Cap on collected bodies per program; see the module docs.
pub const MAX_COLLECTED_BODIES: usize = 8192;

/// Cap on the expanded size (node count) of one demanded
/// instance's generic arguments, where the size of a type is the
/// number of nodes in its full expansion: a tuple `(T, T)` counts
/// one plus twice the size of `T`, an ADT counts one plus the
/// sizes of its generic arguments, a reference counts one plus
/// the size of its pointee, and a leaf type counts one.
///
/// rustc interns types, so its recursion limit — a bound on how
/// deep one definition's instantiations nest along a demand
/// path — is all it needs: each nesting level costs it O(1) new
/// type nodes. This driver instead materializes types as trees
/// when it converts a body, so a size-increasing recursion (each
/// instantiation of a definition demanding the next with a
/// doubled type, as in `fn recurse(&self) { (self,
/// self).recurse() }`) costs memory exponential in the nesting
/// depth: the depth and instance-count caps are reached only
/// after the process has allocated more than any machine has.
/// The expanded-size cap is the bound that actually binds for
/// such programs, and tripping it is reported through the same
/// recursion-limit channel as the depth cap, since the
/// situation is exactly rustc's "reached the recursion limit
/// while instantiating". The cap value is set by conversion
/// cost, not by what a type can theoretically reach: converting
/// a type re-resolves the closure and function instances among
/// its nodes, so conversion time grows superlinearly in the
/// expanded size. At 32768 nodes a worst-case size-increasing
/// chain still finishes in seconds with its memory bounded,
/// while legitimate local programs stay far below it (no test
/// in the rustc suite demands a local instance past a few
/// thousand nodes).
///
/// The cap guards the LOCAL collection passes in the driver
/// only. Foreign demands are deliberately not capped: their
/// argument spellings grow by substitution composition even
/// for a finite instance set — collecting
/// tests/ui/iterators/iter-map-fold-type-length.rs demands
/// `Iterator::fold` at expansions up to 540,651 nodes for a
/// twelve-deep `Map` tower, and the base driver completes it —
/// so a per-instance cap there refuses legitimate collection.
/// The unbounded growth this cap exists to stop is driven by
/// local instantiation, and a local size failure aborts the
/// conversion before foreign bodies are converted.
pub const MAX_INSTANTIATION_EXPANDED_SIZE: usize = 1 << 15;

/// The largest expanded type tree the converter materializes
/// (see [`MAX_INSTANTIATION_EXPANDED_SIZE`] for how an expanded
/// size is counted).
///
/// The collection cap guards which instances get demanded, but
/// conversion itself walks whatever types the collected bodies
/// carry: a body whose locals spell a type tree past every
/// collection bound would still materialize it node by node
/// into the owned `sparagmos_mir::Ty` tree. Nested closures
/// are the sharp case: a closure type spells its captured type
/// twice, so each nesting level doubles the tree the converter
/// builds, and a chain of independent calls (thirty `dup`
/// calls in one `main`, tests/ui/closures/issue-72408-nested-
/// closures-exponential.rs) reaches the doubling without any
/// single demand tripping the collection cap first. The
/// converter therefore erases a type whose expanded tree
/// exceeds this bound to the `Ty::Error` placeholder instead
/// of materializing it: the type is finite and the compiler
/// accepted the body that carries it, so the body converts
/// whole, with only this one spelling unmaterialized.
///
/// The value is set by what legitimate conversion reaches, not
/// by the collection cap: bodies converted for the iterator
/// adapter towers spell types of several hundred thousand
/// nodes, so the bound sits well above those, while the
/// exponential chains cross it at a nesting depth whose total
/// materialization is still small.
pub const MAX_TY_EXPANDED_SIZE: usize = 1 << 21;

/// Whether the expanded size of `args` (see
/// [`MAX_INSTANTIATION_EXPANDED_SIZE`]) stays within `limit`.
/// The walk counts nodes against a budget and stops as soon as
/// the budget is spent, so deciding the question costs
/// O(min(expanded size, limit)): the walk itself can never be
/// the runaway allocation it guards against.
pub fn generic_args_within_expanded_size(args: &GenericArgs, limit: usize) -> bool {
    struct Walk {
        budget: usize,
    }
    impl Walk {
        fn node(&mut self) -> bool {
            if self.budget == 0 {
                return false;
            }
            self.budget -= 1;
            true
        }
        fn args(&mut self, args: &GenericArgs) -> bool {
            args.0.iter().all(|arg| self.arg(arg))
        }
        fn arg(&mut self, arg: &GenericArgKind) -> bool {
            match arg {
                GenericArgKind::Type(ty) => self.ty(ty),
                GenericArgKind::Const(konst) => match konst.kind() {
                    rustc_public::ty::TyConstKind::Unevaluated(_, inner) => {
                        self.node() && self.args(&inner)
                    }
                    rustc_public::ty::TyConstKind::Value(ty, _)
                    | rustc_public::ty::TyConstKind::ZSTValue(ty) => self.ty(&ty),
                    _ => self.node(),
                },
                GenericArgKind::Lifetime(_) => true,
            }
        }
        fn ty(&mut self, ty: &Ty) -> bool {
            if let Some(size) = EXPANDED_SIZE_CACHE.with(|cache| cache.borrow().get(ty).copied())
            {
                if size > self.budget {
                    return false;
                }
                self.budget -= size;
                return true;
            }
            // A type already known to exceed some budget (see
            // EXPANDED_SIZE_LOWER_BOUNDS) exceeds every
            // smaller-or-equal budget without a re-walk.
            if let Some(bound) = EXPANDED_SIZE_LOWER_BOUNDS
                .with(|cache| cache.borrow().get(ty).copied())
            {
                if bound >= self.budget {
                    return false;
                }
            }
            let budget_before = self.budget;
            if !self.node() {
                return false;
            }
            // A type passing through a coroutine-closure type
            // cannot be asked its kind (see `guarded_ty_kind`);
            // it counts as one node, like any other leaf.
            let Some(kind) = guarded_ty_kind(ty) else {
                EXPANDED_SIZE_CACHE.with(|cache| {
                    cache.borrow_mut().insert(*ty, 1);
                });
                return true;
            };
            let within = match kind {
                TyKind::RigidTy(RigidTy::Tuple(elems)) => {
                    elems.iter().all(|elem| self.ty(elem))
                }
                TyKind::RigidTy(RigidTy::Ref(_, inner, _))
                | TyKind::RigidTy(RigidTy::RawPtr(inner, _))
                | TyKind::RigidTy(RigidTy::Slice(inner))
                | TyKind::RigidTy(RigidTy::Pat(inner, _)) => self.ty(&inner),
                TyKind::RigidTy(RigidTy::Array(inner, _)) => self.ty(&inner),
                TyKind::RigidTy(RigidTy::FnPtr(sig)) => {
                    sig.value.inputs_and_output.iter().all(|t| self.ty(t))
                }
                TyKind::RigidTy(RigidTy::Adt(_, args))
                | TyKind::RigidTy(RigidTy::FnDef(_, args))
                | TyKind::RigidTy(RigidTy::Closure(_, args))
                | TyKind::RigidTy(RigidTy::Coroutine(_, args))
                | TyKind::RigidTy(RigidTy::CoroutineClosure(_, args))
                | TyKind::RigidTy(RigidTy::CoroutineWitness(_, args)) => self.args(&args),
                TyKind::RigidTy(RigidTy::Dynamic(bounds, _)) => bounds.iter().all(|bound| {
                    match &bound.value {
                        rustc_public::ty::ExistentialPredicate::Trait(t) => {
                            self.args(&t.generic_args)
                        }
                        rustc_public::ty::ExistentialPredicate::Projection(p) => {
                            self.args(&p.generic_args)
                        }
                        rustc_public::ty::ExistentialPredicate::AutoTrait(_) => true,
                    }
                }),
                TyKind::Alias(_, alias) => self.args(&alias.args),
                _ => true,
            };
            if within {
                let size = budget_before - self.budget;
                EXPANDED_SIZE_CACHE.with(|cache| {
                    cache.borrow_mut().insert(*ty, size);
                });
            } else {
                // The walk ran out of budget inside this type:
                // the nodes it consumed plus the child that
                // would not fit prove the expanded size exceeds
                // the budget this type was entered with, so
                // that budget is a sound lower bound (see
                // EXPANDED_SIZE_LOWER_BOUNDS).
                EXPANDED_SIZE_LOWER_BOUNDS.with(|cache| {
                    let mut cache = cache.borrow_mut();
                    let slot = cache.entry(*ty).or_insert(0);
                    *slot = (*slot).max(budget_before);
                });
            }
            within
        }
    }
    Walk { budget: limit }.args(args)
}

/// Whether the expanded size of `ty` (see
/// [`MAX_TY_EXPANDED_SIZE`]) stays within `limit`. Shares the
/// memoized walk with [`generic_args_within_expanded_size`],
/// so deciding the question costs O(min(expanded size, limit))
/// plus cache hits: the walk itself can never be the runaway
/// allocation it guards against.
pub fn ty_within_expanded_size(ty: &Ty, limit: usize) -> bool {
    generic_args_within_expanded_size(
        &GenericArgs(vec![GenericArgKind::Type(*ty)]),
        limit,
    )
}

thread_local! {
    /// Exact expanded sizes of types already measured by
    /// [`generic_args_within_expanded_size`], keyed by the
    /// type handle and shared by every check of one
    /// compilation. The argument graph is a DAG (an interned
    /// type cannot be a proper subterm of itself), and a
    /// deeply nested instance shares its subterms across
    /// every occurrence and every demand pass: re-expanding
    /// them per check makes the guard cost the full expanded
    /// size per demanded instance, which dwarfs the
    /// conversion it guards. Only exact sizes are stored
    /// here: a type whose measurement ran out of budget has
    /// no exact size to store - what is known about it (that
    /// its size exceeds the budget it was measured against)
    /// is memoized separately, as a lower bound (see
    /// [`EXPANDED_SIZE_LOWER_BOUNDS`]). Cleared whenever a
    /// fresh `Converter` starts a compilation (see
    /// [`clear_expanded_size_cache`]), so handles from an
    /// earlier compilation in the same process are never
    /// read back.
    static EXPANDED_SIZE_CACHE: std::cell::RefCell<sparagmos_mir::FastMap<Ty, usize>> =
        std::cell::RefCell::new(sparagmos_mir::FastMap::default());

    /// Lower bounds on expanded sizes, keyed by the type
    /// handle like EXPANDED_SIZE_CACHE: an entry ty -> b
    /// records that the expanded size of ty is known to
    /// exceed b (a measurement of ty ran out of budget
    /// after being entered with budget b). Exact sizes are
    /// unknowable for such types without the full expansion,
    /// but the bound alone decides every later check whose
    /// budget does not exceed it — and those are the checks
    /// that matter, because a body that spells an over-limit
    /// type mentions it (and its over-limit subterms) dozens
    /// of times, and re-walking to the limit for every mention
    /// costs the full limit per mention. Cleared together
    /// with EXPANDED_SIZE_CACHE.
    static EXPANDED_SIZE_LOWER_BOUNDS: std::cell::RefCell<sparagmos_mir::FastMap<Ty, usize>> =
        std::cell::RefCell::new(sparagmos_mir::FastMap::default());
}

/// Drop every memoized expanded size (see
/// [`EXPANDED_SIZE_CACHE`]). Called when a new compilation
/// starts, because type handles are only meaningful within
/// the compilation that interned them.
pub fn clear_expanded_size_cache() {
    EXPANDED_SIZE_CACHE.with(|cache| cache.borrow_mut().clear());
    EXPANDED_SIZE_LOWER_BOUNDS.with(|cache| cache.borrow_mut().clear());
}


/// The outcome of one reachability pass: the converted foreign
/// bodies (in discovery order) and a report entry for every
/// distinct foreign target that was considered.
pub struct CollectedFns {
    /// `(display name, body)` for each successfully converted body.
    pub bodies: Vec<(String, sm::Body)>,
    /// Sparagmos `DefId` of each entry of `bodies` (same order).
    pub body_def_ids: Vec<sm::DefId>,
    /// Definition name of each entry of `bodies` (same order); the
    /// display name is the definition name for the first converted
    /// instance of a definition and carries the instance name as a
    /// suffix for further instances, while this stays the plain
    /// definition name.
    pub body_def_names: Vec<String>,
    /// One report entry per distinct foreign target considered.
    pub reports: Vec<FnReport>,
    /// The Stable MIR bodies of the successfully converted foreign
    /// functions, parallel to `bodies`. Callers that need to walk
    /// the foreign call graph once more (the trait-key alias pass
    /// in the driver) use these; the converted bodies alone no
    /// longer carry the `(referenced definition, instance)` pairs
    /// their call targets were resolved through.
    pub stable_bodies: Vec<mir::Body>,
    /// Whether the collection cap stopped further collection.
    pub limit_reached: bool,
    /// The first body fetch whose whole-body normalization
    /// overflowed the trait solver's recursion limit, in the
    /// compilation-failure form rustc's collector reports
    /// ("reached the recursion limit while instantiating
    /// `...`"), if any. The instance's body cannot be
    /// materialized by the compiler itself, so this is a
    /// compilation failure, not a body-less record; the
    /// caller folds it into the compile verdict.
    pub recursion_limit: Option<String>,
    /// The Stable MIR bodies obtained from foreign instances
    /// during the walk, in discovery order (the seeds are not
    /// included). A body is listed whether or not its conversion
    /// succeeded: its call targets were walked either way.
    pub walked_bodies: Vec<mir::Body>,
}

enum RecordKind {
    /// A Stable MIR body was obtained; conversion is attempted
    /// after the walk.
    WithBody { inst: Instance, body: mir::Body },
    /// No Stable MIR body exists for this target, but the target
    /// is a data constructor and its body — a one-block aggregate
    /// of the arguments, the same shape the compiler synthesizes
    /// for a local constructor — was synthesized directly in
    /// sparagmos-mir form by [`synthetic_ctor_body`].
    SyntheticCtor { inst: Instance, body: sm::Body },
    /// No Stable MIR body exists for this target either, but
    /// the target is an extern declaration a `global_asm!` item
    /// of its own crate defines, and its body was synthesized
    /// directly in sparagmos-mir form by
    /// `Converter::global_asm_body`.
    SyntheticAsm { inst: Instance, body: sm::Body },
    /// No body is included for this target; `reason` says why.
    NoBody { reason: String },
}

struct Record {
    /// The `FnDef` definition the target was reached through.
    def: rustc_public::DefId,
    def_name: String,
    /// Detail used to disambiguate instances of one definition in
    /// display names (the resolved instance's name, or the generic
    /// arguments when resolution failed).
    detail: String,
    kind: RecordKind,
}

/// Fetch one instance's body, containing the panics of
/// rustc_public 1.100.0's known unimplemented conversions
/// whose payloads identify them (`stable_mir_panic_reason`):
/// materializing a foreign body can hit the bridge's
/// unreachable instance-constant evaluation, among others.
/// A contained panic is reported as the named reason (the
/// caller records the instance as body-less with it); any
/// other panic is resumed — this containment must never paper
/// over an unrelated compiler failure.
///
/// One further class is contained: the trait solver's
/// overflow inside whole-body normalization after erasing
/// regions (`crate::convert::BODY_FETCH_NORMALIZE_OVERFLOW`).
/// That failure is not a body-less outcome — the compiler
/// itself cannot materialize the instance, and rustc's
/// collector reports the same overflow as the recursion-limit
/// compilation error — so the caller additionally records it
/// as the pass's recursion-limit failure (see
/// [`CollectedFns::recursion_limit`]).
fn fetch_body_contained(
    inst: &Instance,
) -> Result<Option<mir::Body>, &'static str> {
    // The panic-capture slot is read back after the fetch to
    // classify a contained panic by its recorded location;
    // clear it first, so the record read back is this fetch's
    // own (the discipline the capture slot documents).
    crate::convert::clear_captured_panic();
    // An instance whose types mention a projection that
    // does not normalize: fetching its body would pose that
    // normalization and poison the compilation (see
    // `crate::convert::unnormalizable_projection_in_instance`).
    // Record it body-less with the screen's reason instead.
    if crate::convert::unnormalizable_projection_in_instance(inst).is_some() {
        return Err(crate::convert::UNNORMALIZABLE_PROJECTION_REASON);
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::convert::with_body_materialization(&inst.name(), || inst.body())
    })) {
        Ok(body) => Ok(body),
        Err(payload) => {
            if let Some(text) = crate::convert::peek_captured_panic() {
                if crate::convert::captured_panic_is_normalize_overflow(&text) {
                    return Err(crate::convert::BODY_FETCH_NORMALIZE_OVERFLOW);
                }
                // A MIR validation failure is contained only
                // for a compiler-generated impl body over a
                // SIMD type, whose materialization trips the
                // MCP#838 projection ban by construction (see
                // `crate::convert::BODY_FETCH_SIMD_VALIDATOR`).
                if crate::convert::generated_simd_impl_method(inst)
                    && crate::convert::captured_panic_is_mir_validator_fail(
                        &text,
                    )
                {
                    return Err(crate::convert::BODY_FETCH_SIMD_VALIDATOR);
                }
            }
            if let Some(reason) = stable_mir_panic_reason(&*payload) {
                Err(reason)
            } else {
                std::panic::resume_unwind(payload);
            }
        }
    }
}

/// How one [`collect_reachable`] pass orders the bodies it
/// scans. The order decides both the order bodies are recorded
/// (and so converted) in and — when the collection cap binds —
/// which bodies the cap cuts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CollectionOrder {
    /// First-in-first-out breadth-first order: entry seeds,
    /// then seeds, then bodies in the order their demand was
    /// first recorded. This is the historical behaviour, and
    /// convert mode always uses it: its conversion report is a
    /// published measurement contract (the demand accounting
    /// included), and it must not change.
    Fifo,
    /// Execution-first order, for the executing modes: bodies
    /// are scanned by demand distance from the entry seeds
    /// (the entry body itself first, the remaining seeds one
    /// tier below it), and at equal distance a body demanded
    /// through a call edge is scanned before one demanded only
    /// as a value (an `FnDef` constant). The set collected when
    /// the cap does not bind is the same as
    /// [`CollectionOrder::Fifo`]; when the cap binds, the
    /// bodies cut are the weakest-demand periphery instead of
    /// whatever the breadth-first walk happened to reach last,
    /// so the executable core is complete before speculative
    /// periphery is collected.
    ExecutionFirst,
}

/// The strength of the edge that demanded a body. A call edge
/// is stronger than a value mention: a body materializes an
/// `FnDef` constant for many reasons (a comparison, a function
/// table entry) that never call it, while a call target runs
/// whenever its caller runs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Demand {
    Call = 0,
    Value = 1,
}

/// One queued body in execution-first order.
struct FrontierEntry<B> {
    distance: u32,
    demand: Demand,
    /// Insertion sequence; makes the order total and stable
    /// (equal keys pop in insertion order, as the FIFO does).
    seq: u64,
    body: B,
}

impl<B> PartialEq for FrontierEntry<B> {
    fn eq(&self, other: &Self) -> bool {
        (self.distance, self.demand, self.seq)
            == (other.distance, other.demand, other.seq)
    }
}

impl<B> Eq for FrontierEntry<B> {}

impl<B> PartialOrd for FrontierEntry<B> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<B> Ord for FrontierEntry<B> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // `BinaryHeap` pops the greatest element; the walk
        // wants the smallest (distance, demand, seq) first.
        (other.distance, other.demand, other.seq)
            .cmp(&(self.distance, self.demand, self.seq))
    }
}

/// The walk frontier of one [`collect_reachable`] pass: the
/// bodies still to scan, popped in the pass's
/// [`CollectionOrder`].
struct Frontier<B> {
    order: CollectionOrder,
    fifo: VecDeque<B>,
    heap: BinaryHeap<FrontierEntry<B>>,
    seq: u64,
}

impl<B> Frontier<B> {
    fn new(order: CollectionOrder) -> Frontier<B> {
        Frontier {
            order,
            fifo: VecDeque::new(),
            heap: BinaryHeap::new(),
            seq: 0,
        }
    }

    fn push(&mut self, distance: u32, demand: Demand, body: B) {
        match self.order {
            CollectionOrder::Fifo => self.fifo.push_back(body),
            CollectionOrder::ExecutionFirst => {
                let seq = self.seq;
                self.seq += 1;
                self.heap.push(FrontierEntry {
                    distance,
                    demand,
                    seq,
                    body,
                });
            }
        }
    }

    /// Pop the next body to scan, with the demand distance it
    /// was pushed at. The distance is meaningful only in
    /// execution-first order; the FIFO does not track it and
    /// this returns 0 there.
    fn pop(&mut self) -> Option<(u32, B)> {
        match self.order {
            CollectionOrder::Fifo => self.fifo.pop_front().map(|body| (0, body)),
            CollectionOrder::ExecutionFirst => self
                .heap
                .pop()
                .map(|entry| (entry.distance, entry.body)),
        }
    }
}

/// Collect the bodies of non-local functions reachable from the
/// converted local bodies (`seeds`, Stable MIR form). `local_defs`
/// holds the `DefId`s of the local crate's items; targets resolving
/// to one of them are skipped (they are collected as local items).
/// At most `cap` bodies are collected in this pass; the caller
/// passes the program's remaining budget ([`MAX_COLLECTED_BODIES`]
/// minus what earlier passes collected).
///
/// `order` is the pass's [`CollectionOrder`]. In
/// execution-first order the caller also passes the entry
/// point's body as `entry_seeds` (empty when the crate has no
/// entry point, and always empty in FIFO order's callers): it
/// is scanned ahead of `seeds`, and the remaining seeds sit
/// one demand tier below it.
pub fn collect_reachable(
    conv: &mut Converter,
    seeds: &[mir::Body],
    local_defs: &sparagmos_mir::FastSet<rustc_public::DefId>,
    cap: usize,
    order: CollectionOrder,
    entry_seeds: &[mir::Body],
) -> CollectedFns {
    let mut records: Vec<Record> = Vec::new();
    let mut by_instance: sparagmos_mir::FastMap<(rustc_public::DefId, Instance), ()> = sparagmos_mir::FastMap::default();
    let mut unresolved_seen: sparagmos_mir::FastSet<(rustc_public::DefId, String)> = sparagmos_mir::FastSet::default();
    let mut builtin_seen: sparagmos_mir::FastSet<rustc_public::DefId> = sparagmos_mir::FastSet::default();
    let mut frontier = Frontier::new(order);
    for body in entry_seeds {
        frontier.push(0, Demand::Call, body.clone());
    }
    // With entry seeds, the remaining seeds sit one demand
    // tier below the entry: their demands must not crowd out
    // the entry's own closure under the cap. Without entry
    // seeds they are the walk's roots, at distance 0.
    let seed_distance = if entry_seeds.is_empty() { 0 } else { 1 };
    for body in seeds {
        frontier.push(seed_distance, Demand::Call, body.clone());
    }
    let mut bodies_taken = 0usize;
    let mut limit_reached = false;
    let mut recursion_limit: Option<String> = None;
    let mut walked_bodies: Vec<mir::Body> = Vec::new();

    while let Some((distance, body)) = frontier.pop() {
        // Demand targets of this body: its `FnDef` call targets,
        // plus every `FnDef` constant it materializes. A foreign
        // function or constructor used *as a value* (assigned to a
        // local, passed to a higher-order function, returned) never
        // appears as a call target of the body that demands it, so
        // call targets alone miss the demand — `let f = Some; f(3)`
        // is the common case. The per-target pipeline below is
        // unchanged: builtin-owned definitions stay excluded,
        // local targets stay the item loop's business, instances
        // are deduplicated, and the shared cap applies.
        let mut targets: Vec<(rustc_public::ty::FnDef, GenericArgs, Demand)> =
            call_targets(&body)
                .into_iter()
                .map(|(def, args)| (def, args, Demand::Call))
                .collect();
        targets.extend(
            fndef_constants(&body)
                .into_iter()
                .map(|(def, args)| (def, args, Demand::Value)),
        );
        for (def, args, demand) in targets {
            let def_id = def.def_id();
            let def_name = def_id.name();
            if def_name == "std::clone::Clone::clone" {
                let d = match demand { Demand::Call => "Call", Demand::Value => "Value" };
            }
            // Builtin-owned definitions are not collected (see the
            // module docs). The registry is keyed by canonical
            // definition name, so this check is per definition.
            let canonical = sparagmos_interp::builtins::canonical_name(&def_name);
            if sparagmos_interp::builtins::lookup_qualified(&canonical).is_some()
                && !(conv.mir_std
                    && sparagmos_interp::builtins::mir_std_retires_claim(&canonical))
                && !consumer_instance_needs_body(&def, &canonical, &args, conv.mir_std)
                && !partial_eq_ref_instance_needs_body(&canonical, &args)
                && !partial_eq_adt_instance_needs_body(&canonical, &args)
                && !value_demand_needs_body(&canonical, &args, demand)
            {
                if builtin_seen.insert(def_id) {
                    records.push(Record {
                        def: def_id,
                        def_name: def_name.clone(),
                        detail: def_name.clone(),
                        kind: RecordKind::NoBody {
                            reason: "implemented as an interpreter builtin; body not collected"
                                .to_string(),
                        },
                    });
                }
                // `core::fmt`'s argument constructors are builtins,
                // but the formatter function each one stores — and,
                // through that function's body, the `fmt` method of
                // the type being formatted — is real code whose
                // body the interpreter needs: formatting runs the
                // type's own `Debug`/`Display` implementation
                // against a captured `Formatter`. Walk the
                // constructor's body (never collected: the builtin
                // serves the call) so the formatter function it
                // names is demanded through the normal pipeline
                // below, and the trait method through the formatter
                // function's own body in turn.
                if is_fmt_argument_constructor(&canonical) {
                    if let Some(inst) = crate::convert::resolve_instance_guarded(def, &args) {
                        if let Ok(Some(ctor_body)) = fetch_body_contained(&inst) {
                            // The walk queue demands the formatter
                            // function through the pipeline above;
                            // `walked_bodies` is what the caller's
                            // local-instance pass scans, and the
                            // trait method the formatter names is a
                            // local instance when the type is local.
                            frontier.push(distance + 1, demand, ctor_body.clone());
                            walked_bodies.push(ctor_body);
                        }
                    }
                }
                // `ToString::to_string` is a builtin too, but
                // the demand for the `Display` body it formats
                // its receiver through exists only inside its
                // own body: the blanket implementation builds
                // `core::fmt` arguments naming the `Self`
                // type's `fmt` method (through the reference
                // forwarding impls), and no converted body ever
                // names it -- call sites name only `to_string`
                // itself. Walk the excluded body (never
                // collected: the builtin serves the call) so
                // those references are demanded through the
                // normal pipeline, exactly as for the argument
                // constructors above. Without this, formatting
                // a dependency crate's type through `to_string`
                // (a support library's `TextDiff` rendering is
                // the shape that exposed it) reaches the fmt
                // engine with no collected body to run.
                if matches!(
                    sparagmos_interp::builtins::lookup_qualified(&canonical),
                    Some(sparagmos_interp::builtins::Builtin::ToStringToString)
                ) {
                    if let Some(inst) = crate::convert::resolve_instance_guarded(def, &args) {
                        if let Ok(Some(to_string_body)) = fetch_body_contained(&inst) {
                            frontier.push(distance + 1, demand, to_string_body.clone());
                            walked_bodies.push(to_string_body);
                        }
                    }
                }
                // The excluded body is also where the demand for
                // the closures handed to it would have come from:
                // a generic consumer's body calls its closure
                // through an Fn-trait shim, and collecting that
                // call is what used to bring the closure's body
                // into the program (the interpreter's consumers —
                // `Iterator::fold` and friends — call the closure
                // value directly). Create the same demand from
                // the call site instead: the concrete closure
                // types among the call's generic arguments get
                // their bodies collected here. Local closures are
                // the closure-demand pass's business, and mentions
                // still mentioning parameters are left to the
                // monomorphic instance bodies.
                for (cdef, cargs) in closures_in_args(&args) {
                    let cdef_id = cdef.def_id();
                    if local_defs.contains(&cdef_id) || args_mention_params(&cargs) {
                        continue;
                    }
                    let Some(kind) = closure_kind(&cargs) else {
                        continue;
                    };
                    let inst = match crate::convert::resolve_closure_guarded(cdef, &cargs, kind) {
                        Some(inst) => inst,
                        None => {
                            let key = (cdef_id, format!("{cargs:?}"));
                            if unresolved_seen.insert(key) {
                                records.push(Record {
                                    def: cdef_id,
                                    def_name: cdef_id.name(),
                                    detail: truncate(&format!("{cargs:?}"), 100),
                                    kind: RecordKind::NoBody {
                                        reason: "closure instance resolution failed"
                                            .to_string(),
                                    },
                                });
                            }
                            continue;
                        }
                    };
                    if by_instance.contains_key(&(cdef_id, inst)) {
                        continue;
                    }
                    by_instance.insert((cdef_id, inst), ());
                    let detail = inst.name().to_string();
                    let kind = if !inst.has_body() {
                        RecordKind::NoBody {
                            reason: "no MIR body available".to_string(),
                        }
                    } else if bodies_taken >= cap {
                        limit_reached = true;
                        RecordKind::NoBody {
                            reason: "collection limit reached".to_string(),
                        }
                    } else if let Some(reason) =
                        crate::convert::unnormalizable_projection_in_instance(
                            &inst,
                        )
                    {
                        RecordKind::NoBody { reason }
                    } else if let Some(cbody) = crate::convert::with_body_materialization(
                        &inst.name(),
                        || inst.body(),
                    ) {
                        bodies_taken += 1;
                        frontier.push(distance + 1, demand, cbody.clone());
                        walked_bodies.push(cbody.clone());
                        RecordKind::WithBody { inst, body: cbody }
                    } else {
                        RecordKind::NoBody {
                            reason: "no MIR body available".to_string(),
                        }
                    };
                    records.push(Record {
                        def: cdef_id,
                        def_name: cdef_id.name(),
                        detail,
                        kind,
                    });
                }
                continue;
            }
            let inst = match crate::convert::resolve_instance_guarded(def, &args) {
                Some(inst) => inst,
                None => {
                    let key = (def_id, format!("{args:?}"));
                    if unresolved_seen.insert(key) {
                        records.push(Record {
                            def: def_id,
                            detail: truncate(&format!("{args:?}"), 100),
                            def_name,
                            kind: RecordKind::NoBody {
                                reason: "instance resolution failed".to_string(),
                            },
                        });
                    }
                    continue;
                }
            };
            // A target that resolves to a local-crate item is
            // collected by the local item loop, not here.
            if local_defs.contains(&inst.def.def_id()) {
                continue;
            }
            if def_name == "std::clone::Clone::clone" {
            }
            if by_instance.contains_key(&(def_id, inst)) {
                continue;
            }
            by_instance.insert((def_id, inst), ());
            let detail = inst.name().to_string();
            let no_body = |reason: &str| RecordKind::NoBody {
                reason: reason.to_string(),
            };
            let kind = match inst.kind {
                InstanceKind::Virtual { .. } => {
                    no_body("dynamic dispatch target (virtual instance)")
                }
                _ if !inst.has_body() => match inst.kind {
                    InstanceKind::Intrinsic => {
                        conv.note_intrinsic(&inst);
                        // A compiler intrinsic the interpreter
                        // models is served by the builtin, like
                        // the builtin-owned definitions excluded
                        // above; the model is looked up by the
                        // intrinsic's own name (see
                        // `builtins::intrinsic_lookup`), because
                        // an intrinsic declared by another crate
                        // is named by its declaration site, which
                        // the qualified registry never matches.
                        let canonical =
                            sparagmos_interp::builtins::canonical_name(&def_name);
                        if sparagmos_interp::builtins::intrinsic_lookup(&canonical)
                            .is_some()
                        {
                            no_body(
                                "implemented as an interpreter builtin; body not collected",
                            )
                        } else {
                            no_body("compiler intrinsic (no fallback body)")
                        }
                    }
                    _ if bodies_taken >= cap => {
                        limit_reached = true;
                        no_body("collection limit reached")
                    }
                    // A data constructor of another crate has no
                    // MIR body in the crate metadata (the compiler
                    // synthesizes the shim only for local defs);
                    // synthesize the equivalent body directly.
                    _ => match synthetic_ctor_body(conv, &def, &inst) {
                        Some(body) => {
                            bodies_taken += 1;
                            RecordKind::SyntheticCtor { inst, body }
                        }
                        // An extern-item-impl (EII) function
                        // declaration has no body of its own;
                        // the registered implementation's body,
                        // instantiated with the declaration's
                        // own arguments, is its body (see
                        // `crate::convert::eii_impl_instance`).
                        // It is recorded under the declaration's
                        // instance, the key its call sites
                        // resolve through, and walked like any
                        // other collected body.
                        None => match crate::convert::eii_impl_instance(&inst)
                            .and_then(|impl_inst| {
                                fetch_body_contained(&impl_inst).ok().flatten()
                            }) {
                            Some(body) => {
                                bodies_taken += 1;
                                frontier.push(distance + 1, demand, body.clone());
                                walked_bodies.push(body.clone());
                                RecordKind::WithBody { inst, body }
                            }
                            // An extern declaration defined by
                            // a `global_asm!` item of its own
                            // crate has no body of its own
                            // either; the assembly is its body
                            // (see `Converter::global_asm_body`).
                            // It is recorded under the
                            // declaration's instance, the key
                            // its call sites resolve through.
                            None => match conv.global_asm_body(&def) {
                                Some(body) => {
                                    bodies_taken += 1;
                                    RecordKind::SyntheticAsm { inst, body }
                                }
                                // A compiler-generated `Clone`
                                // shim instance (a tuple type's
                                // `Clone` impl) has no Stable MIR
                                // body either; its body
                                // materializes through the
                                // internal MIR (see
                                // `convert::clone_shim_body`), and
                                // is walked like any other
                                // collected body.
                                None => match crate::convert::clone_shim_body(&inst) {
                                    Some(body) => {
                                        bodies_taken += 1;
                                        frontier.push(distance + 1, demand, body.clone());
                                        walked_bodies.push(body.clone());
                                        RecordKind::WithBody { inst, body }
                                    }
                                    None => no_body("no MIR body available"),
                                },
                            },
                        },
                    },
                },
                _ if bodies_taken >= cap => {
                    limit_reached = true;
                    no_body("collection limit reached")
                }
                _ => match fetch_body_contained(&inst) {
                    Ok(Some(body)) => {
                        bodies_taken += 1;
                        frontier.push(distance + 1, demand, body.clone());
                        walked_bodies.push(body.clone());
                        RecordKind::WithBody { inst, body }
                    }
                    Ok(None) => no_body("no MIR body available"),
                    Err(reason) => {
                        if reason
                            == crate::convert::BODY_FETCH_NORMALIZE_OVERFLOW
                            && recursion_limit.is_none()
                        {
                            recursion_limit = Some(format!(
                                "reached the recursion limit while \
                                 instantiating `{}`",
                                inst.name()
                            ));
                        }
                        no_body(reason)
                    }
                },
            };
            if def_name == "std::clone::Clone::clone" {
                let k = match &kind {
                    RecordKind::NoBody { reason } => format!("NoBody({reason})"),
                    RecordKind::WithBody { .. } => "WithBody".to_string(),
                    RecordKind::SyntheticCtor { .. } => "SyntheticCtor".to_string(),
                    RecordKind::SyntheticAsm { .. } => "SyntheticAsm".to_string(),
                };
            }
            records.push(Record {
                def: def_id,
                def_name,
                detail,
                kind,
            });
        }
    }

    // Convert each collected body on its own; a failure is recorded
    // for that function and never stops the others.
    let mut converted: Vec<Option<sm::Body>> = Vec::with_capacity(records.len());
    let mut failed: Vec<Option<std::collections::BTreeMap<String, usize>>> =
        Vec::with_capacity(records.len());
    for rec in &records {
        match &rec.kind {
            RecordKind::SyntheticCtor { body, .. }
            | RecordKind::SyntheticAsm { body, .. } => {
                match unrepresentable_local(body) {
                    Some(what) => {
                        let mut reasons: std::collections::BTreeMap<String, usize> =
                            Default::default();
                        reasons.insert(
                            format!(
                                "body uses a type the runtime cannot represent ({what})"
                            ),
                            1,
                        );
                        converted.push(None);
                        failed.push(Some(reasons));
                    }
                    None => {
                        converted.push(Some(body.clone()));
                        failed.push(None);
                    }
                }
            }
            RecordKind::WithBody { body, .. } => match conv.convert_body_contained(body) {
                Ok(b) => match unrepresentable_local(&b) {
                    Some(what) => {
                        let mut reasons: std::collections::BTreeMap<String, usize> =
                            Default::default();
                        reasons.insert(
                            format!(
                                "body uses a type the runtime cannot represent ({what})"
                            ),
                            1,
                        );
                        converted.push(None);
                        failed.push(Some(reasons));
                    }
                    None => {
                        converted.push(Some(b));
                        failed.push(None);
                    }
                },
                Err(errs) => {
                    let mut reasons: std::collections::BTreeMap<String, usize> =
                        Default::default();
                    for e in errs {
                        *reasons.entry(e).or_default() += 1;
                    }
                    converted.push(None);
                    failed.push(Some(reasons));
                }
            },
            RecordKind::NoBody { .. } => {
                converted.push(None);
                failed.push(None);
            }
        }
    }

    // Display names: within one definition, the first successfully
    // converted instance carries the plain definition name (the
    // name call sites and coverage tooling use); other instances
    // are suffixed with their instance name. If nothing converted,
    // the first record of the definition carries the plain name.
    let mut plain_owner: sparagmos_mir::FastMap<rustc_public::DefId, usize> = sparagmos_mir::FastMap::default();
    for (i, rec) in records.iter().enumerate() {
        let rank = if converted[i].is_some() {
            0
        } else if matches!(
            rec.kind,
            RecordKind::WithBody { .. } | RecordKind::SyntheticCtor { .. } | RecordKind::SyntheticAsm { .. }
        ) {
            1
        } else {
            2
        };
        match plain_owner.get(&rec.def) {
            None => {
                plain_owner.insert(rec.def, i);
            }
            Some(&cur) => {
                let cur_rank = if converted[cur].is_some() {
                    0
                } else if matches!(
                    records[cur].kind,
                    RecordKind::WithBody { .. } | RecordKind::SyntheticCtor { .. } | RecordKind::SyntheticAsm { .. }
                ) {
                    1
                } else {
                    2
                };
                if rank < cur_rank {
                    plain_owner.insert(rec.def, i);
                }
            }
        }
    }
    let display_name = |i: usize, rec: &Record| -> String {
        if plain_owner.get(&rec.def) == Some(&i) {
            rec.def_name.clone()
        } else {
            format!("{} [{}]", rec.def_name, rec.detail)
        }
    };

    let mut out = CollectedFns {
        bodies: Vec::new(),
        body_def_ids: Vec::new(),
        body_def_names: Vec::new(),
        reports: Vec::new(),
        stable_bodies: Vec::new(),
        limit_reached,
        recursion_limit,
        walked_bodies,
    };
    for (i, rec) in records.iter().enumerate() {
        let name = display_name(i, rec);
        let (blocks, locals, arg_count) = match &rec.kind {
            RecordKind::WithBody { body, .. } => {
                (body.blocks.len(), body.locals().len(), body.arg_locals().len())
            }
            RecordKind::SyntheticCtor { body, .. }
            | RecordKind::SyntheticAsm { body, .. } => (
                body.basic_blocks.len(),
                body.local_decls.len(),
                body.arg_count,
            ),
            RecordKind::NoBody { .. } => (0, 0, 0),
        };
        let outcome = match (&rec.kind, &converted[i], &failed[i]) {
            (RecordKind::WithBody { inst, body }, Some(_), _) => {
                out.bodies.push((name.clone(), converted[i].clone().unwrap()));
                out.body_def_ids.push(conv.instance_def_id(rec.def, inst));
                out.body_def_names.push(rec.def_name.clone());
                out.stable_bodies.push(body.clone());
                FnOutcome::Converted
            }
            (RecordKind::SyntheticCtor { inst, .. }, Some(_), _)
            | (RecordKind::SyntheticAsm { inst, .. }, Some(_), _) => {
                out.bodies.push((name.clone(), converted[i].clone().unwrap()));
                out.body_def_ids.push(conv.instance_def_id(rec.def, inst));
                out.body_def_names.push(rec.def_name.clone());
                FnOutcome::Converted
            }
            (RecordKind::WithBody { .. }, None, Some(reasons)) => {
                FnOutcome::Skipped {
                    reasons: reasons.clone(),
                }
            }
            (RecordKind::SyntheticCtor { .. }, None, Some(reasons))
            | (RecordKind::SyntheticAsm { .. }, None, Some(reasons)) => {
                FnOutcome::Skipped {
                    reasons: reasons.clone(),
                }
            }
            (RecordKind::NoBody { reason }, _, _) => {
                let mut reasons = std::collections::BTreeMap::new();
                reasons.insert(reason.clone(), 1);
                FnOutcome::Skipped { reasons }
            }
            _ => unreachable!("record state mismatch"),
        };
        out.reports.push(FnReport {
            name,
            blocks,
            locals,
            arg_count,
            outcome,
        });
    }
    out
}

/// Synthesize the body of a foreign data constructor (a
/// tuple-struct or tuple-variant constructor of another crate).
///
/// Such a constructor has no MIR body in the crate metadata —
/// `Instance::has_body` is false for it — because the compiler
/// synthesizes the constructor shim only for definitions of the
/// local crate (Lane CF converts those from the synthesized Stable
/// MIR body). The shim's shape is fixed: one block that aggregates
/// the arguments into the ADT and returns it, so the equivalent
/// body is built here directly in sparagmos-mir form.
///
/// Identification is conservative. The target must have an
/// instantiated signature whose output is an ADT (not a union: a
/// union constructor writes a single field, a different aggregate
/// shape), the definition's last path segment must name the
/// variant the constructor builds (the only variant of a struct,
/// or the matching variant of an enum), and the signature's input
/// count must equal that variant's field count. Anything else
/// returns `None` and the target keeps its "no MIR body available"
/// record.
pub fn synthetic_ctor_body(
    conv: &mut Converter,
    def: &rustc_public::ty::FnDef,
    inst: &Instance,
) -> Option<sm::Body> {
    let sig = guarded_ty_kind(&inst.ty())?.fn_sig()?.skip_binder();
    let (output, inputs) = sig.inputs_and_output.split_last()?;
    let TyKind::RigidTy(RigidTy::Adt(adt_def, adt_args)) =
        guarded_ty_kind(output)? else {
        return None;
    };
    if matches!(adt_def.kind(), rustc_public::ty::AdtKind::Union) {
        return None;
    }
    let def_name = def.def_id().name();
    let last = def_name.rsplit("::").next()?;
    let variants = adt_def.variants();
    let (variant_index, variant) = if variants.len() == 1 {
        (0u32, variants.first()?)
    } else {
        variants
            .iter()
            .enumerate()
            .find(|(_, v)| v.name() == last)
            .map(|(i, v)| (i as u32, v))?
    };
    if variant.name() != last || variant.fields().len() != inputs.len() {
        return None;
    }
    let mut local_decls = vec![sm::LocalDecl::new(conv.ty(output))];
    for input in inputs {
        local_decls.push(sm::LocalDecl::new(conv.ty(input)));
    }
    let generic_args = adt_args
        .0
        .iter()
        .filter_map(|a| match a {
            rustc_public::ty::GenericArgKind::Type(t) => Some(conv.ty(t)),
            _ => None,
        })
        .collect();
    let operands = (1..=inputs.len())
        .map(|i| sm::Operand::Move(sm::Place::from_local(sm::Local(i as u32))))
        .collect();
    let stmt = sm::Statement::new(sm::StatementKind::Assign(Box::new((
        sm::Place::from_local(sm::Local(0)),
        sm::Rvalue::Aggregate(
            Box::new(sm::AggregateKind::Adt {
                def: conv.crate_def_id(&adt_def),
                variant_index,
                generic_args,
                user_ty: None,
                field_index: None,
            }),
            operands,
        ),
    ))));
    let mut block = sm::BasicBlockData::new(sm::Terminator::new(sm::TerminatorKind::Return));
    block.statements.push(stmt);
    Some(sm::Body::new(local_decls, inputs.len(), vec![block]))
}

/// The `FnDef` call targets of one Stable MIR body: every `Call`
/// terminator whose func operand is a constant of `FnDef` type.
/// Calls through places (function pointers, closures) have no
/// `FnDef` target and are not call-graph edges here.
pub fn call_targets(body: &mir::Body) -> Vec<(rustc_public::ty::FnDef, GenericArgs)> {
    let mut out = Vec::new();
    for bb in &body.blocks {
        let TerminatorKind::Call { func, .. } = &bb.terminator.kind else {
            continue;
        };
        let Operand::Constant(c) = func else {
            continue;
        };
        // A constant whose type passes through a coroutine-
        // closure type cannot be asked its kind (see
        // `guarded_ty_kind`); it names no FnDef target that
        // could be extracted here.
        if let Some(TyKind::RigidTy(RigidTy::FnDef(def, args))) =
            guarded_ty_kind(&c.const_.ty())
        {
            out.push((def, args));
        }
    }
    out
}

/// Whether a `Call` terminator's `func` operand names a
/// `From::from` / `Into::into` instance — the two kinds
/// whose directly called instances `fndef_constants` does
/// not report as value demands (see `visit_call_func`
/// there). An unaskable constant type names no instance.
fn call_func_is_from_into(op: &Operand) -> bool {
    let Operand::Constant(c) = op else {
        return false;
    };
    let Some(TyKind::RigidTy(RigidTy::FnDef(def, _))) =
        guarded_ty_kind(&c.const_.ty())
    else {
        return false;
    };
    let canonical =
        sparagmos_interp::builtins::canonical_name(&def.def_id().name());
    matches!(
        sparagmos_interp::builtins::lookup_qualified(&canonical),
        Some(
            sparagmos_interp::builtins::Builtin::FromFrom
                | sparagmos_interp::builtins::Builtin::IntoInto
        )
    )
}

/// The `FnDef` constants materialized anywhere in one Stable MIR
/// body: every constant operand of `FnDef` type, in statement
/// rvalues and terminator operands alike — with one refinement:
/// a `Call` terminator's `func` operand naming a `From` /
/// `Into` instance contributes only the descent into its
/// generic arguments, not its own instance, which is the
/// direct-call demand [`call_targets`] reports and not a
/// value demand (see `visit_call_func` below). Unlike
/// [`call_targets`],
/// this also finds function items used *as values* — assigned to a
/// local, passed as an argument, stored in an aggregate — whose
/// instances a body can demand without ever naming them in a
/// `Call` terminator of its own. (A tuple-struct constructor is
/// the common case: direct construction is an aggregate rvalue,
/// so the constructor item only ever appears as an `FnDef`
/// constant when it is used as a value.)
///
/// A function item named only inside the *generic arguments* of
/// another constant's type is materialized the same way: the
/// `Fn`-trait shim constants (`FnMut::call_mut` and its siblings)
/// carry the callable they forward to as their first generic
/// argument, and a generic consumer's body hands the item to the
/// shim without ever materializing it as an operand of its own —
/// a sort's generic core calling the default comparator it was
/// given is the standing shape. Conversion names that item as
/// the callable value the shim call executes, so its instance is
/// demanded here exactly as a direct constant's is; without the
/// descent the demand is invisible and the value resolves by
/// plain name to whatever instance of the item the program
/// happens to hold.
pub fn fndef_constants(body: &mir::Body) -> Vec<(rustc_public::ty::FnDef, GenericArgs)> {
    fn visit(op: &Operand, out: &mut Vec<(rustc_public::ty::FnDef, GenericArgs)>) {
        let Operand::Constant(c) = op else { return };
        // As in `call_targets`: an unaskable constant type
        // names no extractable FnDef target.
        match guarded_ty_kind(&c.const_.ty()) {
            Some(TyKind::RigidTy(RigidTy::FnDef(def, args))) => {
                out.push((def, args.clone()));
                visit_args_fndefs(&args, 0, out);
            }
            // A closure constant materializes its captured
            // environment with it: a function item captured by
            // the closure (or by a closure it captures, as in
            // the consumer closure chains a destructor body
            // builds -- `for_each`'s call closure capturing
            // `drop` through an adapter's wrapper closure) is
            // demanded as a value exactly as a direct `FnDef`
            // constant is, so the descent below reports it the
            // same way; without it the item's body is never
            // collected and the call through the innermost
            // closure names a function the program does not
            // hold.
            Some(TyKind::RigidTy(RigidTy::Closure(_, args))) => {
                visit_closure_captures(&args, 0, out);
                visit_args_fndefs(&args, 0, out);
            }
            _ => {}
        }
    }

    /// The `FnDef` targets named inside a generic argument
    /// list: a type argument that is itself a function item
    /// (the callable an `Fn`-trait shim constant forwards to,
    /// above all) or a closure type (whose captures and own
    /// arguments are followed the same way), recursively. The
    /// recursion is depth-capped, as in the closure-capture
    /// descent above.
    fn visit_args_fndefs(
        args: &GenericArgs,
        depth: u32,
        out: &mut Vec<(rustc_public::ty::FnDef, GenericArgs)>,
    ) {
        if depth > 1024 {
            return;
        }
        for arg in &args.0 {
            let GenericArgKind::Type(ty) = arg else {
                continue;
            };
            match guarded_ty_kind(ty) {
                Some(TyKind::RigidTy(RigidTy::FnDef(def, fargs))) => {
                    out.push((def, fargs.clone()));
                    visit_args_fndefs(&fargs, depth + 1, out);
                }
                Some(TyKind::RigidTy(RigidTy::Closure(_, cargs))) => {
                    visit_closure_captures(&cargs, depth + 1, out);
                    visit_args_fndefs(&cargs, depth + 1, out);
                }
                _ => {}
            }
        }
    }

    /// The `FnDef` targets named by a closure type's captured
    /// environment (its last generic argument, the upvars
    /// tuple), recursively: a capture whose type is itself a
    /// closure type names its own captures the same way. The
    /// recursion is depth-capped, as on the conversion side
    /// (see `closure_capture_constant` in the interpreter's
    /// constant conversion, the mirror of this descent).
    fn visit_closure_captures(
        args: &GenericArgs,
        depth: u32,
        out: &mut Vec<(rustc_public::ty::FnDef, GenericArgs)>,
    ) {
        if depth > 1024 {
            return;
        }
        let Some(GenericArgKind::Type(tuple)) = args.0.last() else {
            return;
        };
        let Some(TyKind::RigidTy(RigidTy::Tuple(captures))) =
            guarded_ty_kind(tuple)
        else {
            return;
        };
        for capture in captures {
            match guarded_ty_kind(&capture) {
                Some(TyKind::RigidTy(RigidTy::FnDef(def, fargs))) => {
                    out.push((def, fargs));
                }
                Some(TyKind::RigidTy(RigidTy::Closure(_, cargs))) => {
                    visit_closure_captures(&cargs, depth + 1, out);
                }
                _ => {}
            }
        }
    }
    /// A `Call` terminator's `func` operand naming a `From` /
    /// `Into` instance, descended without reporting the
    /// operand's own instance: the instance is the direct-call
    /// demand [`call_targets`] reports, and reporting it here
    /// as well would report the directly called instance as
    /// value-demanded too. For the `From` / `Into` kinds —
    /// the kinds whose value-demand collection is new — that
    /// distinction is load-bearing, since a body collected
    /// for an instance that is only ever called directly can
    /// fail the whole program's conversion (a JIT program
    /// converts every collected body) where the model would
    /// have served the call, as `String::from(&str)` dragging
    /// in the unconvertible `ConvertVec::to_vec` body showed.
    /// Every other `func` operand is reported whole by
    /// `visit`, as it always was: the remaining kinds
    /// `value_demand_needs_body` collects under a value
    /// demand — `Deref` above all — have been collected for
    /// directly called instances across the whole suite, and
    /// bodies depend on that demand (run-make recipes stop
    /// with unconverted `Deref` and formatter bodies without
    /// it, and a JIT guest calling `Deref::deref` has no
    /// collected body to lower). The function items named
    /// inside the operand's generic arguments are another
    /// matter: the callable an `Fn`-trait shim forwards to is
    /// demanded as a value exactly as a statement constant's
    /// arguments are, and this descent is its only demand
    /// path — a sort's generic core calling the comparator it
    /// was given through the shim is the standing shape, and
    /// without the descent the comparator's instance is never
    /// collected and the shim call resolves it by plain name.
    fn visit_call_func(op: &Operand, out: &mut Vec<(rustc_public::ty::FnDef, GenericArgs)>) {
        let Operand::Constant(c) = op else { return };
        // As in `visit`: an unaskable constant type names no
        // extractable FnDef target.
        match guarded_ty_kind(&c.const_.ty()) {
            Some(TyKind::RigidTy(RigidTy::FnDef(_, args))) => {
                visit_args_fndefs(&args, 0, out);
            }
            Some(TyKind::RigidTy(RigidTy::Closure(_, args))) => {
                visit_closure_captures(&args, 0, out);
                visit_args_fndefs(&args, 0, out);
            }
            _ => {}
        }
    }

    fn visit_rvalue(rv: &mir::Rvalue, out: &mut Vec<(rustc_public::ty::FnDef, GenericArgs)>) {
        use mir::Rvalue as R;
        match rv {
            R::Use(op, _) | R::Cast(_, op, _) | R::Repeat(op, _) | R::UnaryOp(_, op) => {
                visit(op, out)
            }
            R::BinaryOp(_, l, r) | R::CheckedBinaryOp(_, l, r) => {
                visit(l, out);
                visit(r, out);
            }
            R::Aggregate(_, ops) => {
                for op in ops {
                    visit(op, out);
                }
            }
            // The remaining rvalues read places, not operands.
            _ => {}
        }
    }
    let mut out = Vec::new();
    for bb in &body.blocks {
        for stmt in &bb.statements {
            match &stmt.kind {
                mir::StatementKind::Assign(_, rv) => visit_rvalue(rv, &mut out),
                mir::StatementKind::Intrinsic(intr) => match intr {
                    mir::NonDivergingIntrinsic::Assume(op) => visit(op, &mut out),
                    mir::NonDivergingIntrinsic::CopyNonOverlapping(cno) => {
                        visit(&cno.src, &mut out);
                        visit(&cno.dst, &mut out);
                        visit(&cno.count, &mut out);
                    }
                },
                _ => {}
            }
        }
        match &bb.terminator.kind {
            TerminatorKind::Call { func, args, .. } => {
                // A `From` / `Into` func operand's own
                // instance is the direct-call demand
                // `call_targets` reports; only its generic
                // arguments are descended (see
                // `visit_call_func`). Every other func
                // operand is reported whole.
                if call_func_is_from_into(func) {
                    visit_call_func(func, &mut out);
                } else {
                    visit(func, &mut out);
                }
                for arg in args {
                    visit(arg, &mut out);
                }
            }
            TerminatorKind::Assert { cond, .. } => visit(cond, &mut out),
            TerminatorKind::SwitchInt { discr, .. } => visit(discr, &mut out),
            _ => {}
        }
    }
    out
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() > max {
        format!("{}...", &s[..max])
    } else {
        s.to_string()
    }
}

/// A converted body is only collected when every local's type has a
/// runtime representation. The interpreter (and the JIT) reject the
/// remaining types — trait objects, closures, coroutines, function
/// items and pointers, `f16` / `f128`, arrays of unknown length —
/// when converting a program, so a body using one could never
/// execute; including it would also fail the conversion of the
/// whole program, even for callers that never reach it. Such
/// functions stay body-less, with the offending type recorded as
/// the reason. ADT types are accepted without inspecting their
/// arguments, matching how the runtime converts them (by name).
pub fn unrepresentable_local(body: &sm::Body) -> Option<String> {
    /// The kind name of the first type inside `ty` that has no
    /// runtime representation, if any.
    fn offending(ty: &sm::Ty) -> Option<String> {
        match ty {
            sm::Ty::Bool
            | sm::Ty::Int(_)
            | sm::Ty::Uint(_)
            | sm::Ty::Char
            | sm::Ty::Never
            | sm::Ty::Str
            // Callable values are representable: the interpreter
            // models function items and closures as values, and a
            // body that merely holds one in a local (the shape of
            // every generic adapter in core, e.g. `Iterator::fold`
            // holding the closure it was given) converts like a
            // local body does — local bodies are not screened at
            // all. The closure/function bodies such a value names
            // are demanded through the call graph as usual.
            | sm::Ty::FnDef(..)
            | sm::Ty::FnPtr(..)
            | sm::Ty::Closure(..)
            | sm::Ty::Dynamic(..)
            // A coroutine type is representable: the interpreter
            // models the state object the coroutine transform
            // produces (its generic arguments - upvars, resume /
            // yield / return types, witness - are not themselves
            // locals and need no representation).
            | sm::Ty::Coroutine(..)
            | sm::Ty::Adt(..) => None,
            sm::Ty::Float(ft) => match ft {
                sm::FloatTy::F32 | sm::FloatTy::F64 | sm::FloatTy::F128 => None,
                _ => Some(ty.kind_name().to_string()),
            },
            sm::Ty::Tuple(ts) => ts.iter().find_map(offending),
            sm::Ty::Ref(_, inner, _) | sm::Ty::RawPtr(inner, _) => offending(inner),
            sm::Ty::Array(elem, len) => {
                if matches!(len, sm::ArrayLen::Known(_)) {
                    offending(elem)
                } else {
                    Some(ty.kind_name().to_string())
                }
            }
            sm::Ty::Slice(elem) => offending(elem),
            _ => Some(ty.kind_name().to_string()),
        }
    }
    body.local_decls
        .iter()
        .enumerate()
        .find_map(|(i, decl)| offending(&decl.ty).map(|kind| format!("{kind} in local _{i}")))
}

/// The closure types one Stable MIR body mentions: every
/// `Closure(def, args)` type reachable from the body's local
/// declarations, its operands' types, and its closure aggregate
/// rvalues, walking nested types (a closure captured by another
/// closure, a closure in a call target's generic arguments, ...).
/// The arguments are the body's own substitution applied — inside
/// a monomorphic instance body they are concrete; inside the
/// generic definition's body they still mention parameters, and
/// the caller decides what that means for each entry.
fn walk_closure_args(
    args: &GenericArgs,
    out: &mut Vec<(ClosureDef, GenericArgs)>,
    seen: &mut sparagmos_mir::FastSet<Ty>,
) {
    for arg in &args.0 {
        match arg {
            GenericArgKind::Type(ty) => walk_closure_ty(ty, out, seen),
            GenericArgKind::Const(konst) => match konst.kind() {
                rustc_public::ty::TyConstKind::Unevaluated(_, inner) => {
                    walk_closure_args(&inner, out, seen)
                }
                rustc_public::ty::TyConstKind::Value(ty, _)
                | rustc_public::ty::TyConstKind::ZSTValue(ty) => walk_closure_ty(&ty, out, seen),
                _ => {}
            },
            GenericArgKind::Lifetime(_) => {}
        }
    }
}

fn walk_closure_ty(
    ty: &Ty,
    out: &mut Vec<(ClosureDef, GenericArgs)>,
    seen: &mut sparagmos_mir::FastSet<Ty>,
) {
    // Types are walked by identity, not by occurrence: the
    // result is the set of closure types a body mentions, and
    // a type already walked has already contributed every
    // closure in its tree. Walking by occurrence is not just
    // wasteful on shared trees - a closure type spells its
    // captured type twice in its arguments, so a chain of
    // nested closures is a DAG whose occurrence tree doubles
    // per level, and the walk (and the `out` vec it fills)
    // grows exponentially in the nesting depth.
    if !seen.insert(*ty) {
        return;
    }
    // A type whose conversion tree passes through a coroutine-
    // closure type cannot be asked its kind at all (the bridge
    // leaves that conversion unimplemented). The aggregate that
    // creates an async closure's value carries the demand
    // instead (see `closure_targets`) - but an async closure
    // whose captures are all zero-sized is created by a
    // zero-sized constant, not by an aggregate, and then the
    // type mention itself (a local's declaration, an operand,
    // a call target's generic arguments) is the only carrier of
    // the demand. For that case the definition and arguments
    // are read through the compiler context.
    let Some(kind) = guarded_ty_kind(ty) else {
        if let Some((def, args, _)) =
            crate::convert::coroutine_closure_const_parts(ty)
        {
            out.push((ClosureDef(def), args.clone()));
            walk_closure_args(&args, out, seen);
        }
        return;
    };
    match kind {
        TyKind::RigidTy(RigidTy::Closure(def, args)) => {
            out.push((def, args.clone()));
            walk_closure_args(&args, out, seen);
        }
        TyKind::RigidTy(RigidTy::Ref(_, inner, _))
        | TyKind::RigidTy(RigidTy::RawPtr(inner, _))
        | TyKind::RigidTy(RigidTy::Slice(inner)) => walk_closure_ty(&inner, out, seen),
        TyKind::RigidTy(RigidTy::Array(inner, _)) => walk_closure_ty(&inner, out, seen),
        TyKind::RigidTy(RigidTy::Pat(inner, _)) => walk_closure_ty(&inner, out, seen),
        TyKind::RigidTy(RigidTy::Tuple(elems)) => {
            for elem in &elems {
                walk_closure_ty(elem, out, seen);
            }
        }
        TyKind::RigidTy(RigidTy::FnPtr(sig)) => {
            for t in &sig.value.inputs_and_output {
                walk_closure_ty(t, out, seen);
            }
        }
        TyKind::RigidTy(RigidTy::Adt(_, args))
        | TyKind::RigidTy(RigidTy::FnDef(_, args))
        | TyKind::RigidTy(RigidTy::Coroutine(_, args))
        | TyKind::RigidTy(RigidTy::CoroutineClosure(_, args))
        | TyKind::RigidTy(RigidTy::CoroutineWitness(_, args)) => {
            walk_closure_args(&args, out, seen)
        }
        TyKind::RigidTy(RigidTy::Dynamic(bounds, _)) => {
            for bound in &bounds {
                match &bound.value {
                    rustc_public::ty::ExistentialPredicate::Trait(t) => {
                        walk_closure_args(&t.generic_args, out, seen)
                    }
                    rustc_public::ty::ExistentialPredicate::Projection(p) => {
                        walk_closure_args(&p.generic_args, out, seen)
                    }
                    rustc_public::ty::ExistentialPredicate::AutoTrait(_) => {}
                }
            }
        }
        TyKind::Alias(_, alias) => walk_closure_args(&alias.args, out, seen),
        _ => {}
    }
}

/// Whether a builtin-owned definition demanded *as a value*
/// still needs its body collected. A direct call to such a
/// definition is converted to the builtin, but a call *through*
/// the value (`.map(std::mem::drop)`, `.map(Deref::deref)`, a
/// function pointer formed from the item) reaches the runtime
/// as a bare name with no instance attached: conversion had no
/// call site at which to bake a `CallBuiltin`, so the only
/// faithful execution is the definition's own body, collected
/// under the plain definition name the value carries.
///
/// The exception is deliberately limited to the kinds whose
/// value call the runtime cannot serve by name *and* whose
/// bodies do not shadow a model that owns a representation:
/// `mem::drop` (the body runs the argument's drop glue, which
/// no name-served model computes) and `Deref::deref` (a plain
/// projection). Collecting the body of a representation-owning
/// model instead — the `fmt` argument construction, `Box`
/// allocation, `_print`, the panic formatting path — makes the
/// interpreter prefer the real body over the model and breaks
/// the representation agreement between them (the async-closure
/// corpus tests are the regression that pins this). The bodies
/// this exception collects are bound only to calls through the
/// value: at conversion, a direct call is pre-empted back to
/// the builtin model whenever the model owns the call's shape
/// (for `mem::drop`, every direct call; for `Deref::deref`,
/// the calls whose `Self` the model serves -- see
/// `value_demand_builtin_preempts` in the converter), because
/// a concrete impl body collected here -- a lock guard's or
/// an `Rc`'s `deref`, say -- projects the real value layout
/// the model does not reproduce, and binding direct calls to
/// it breaks every modelled deref in the program (the
/// dyn-dispatch, lock-guard and SmallVec corpus tests pin
/// this).
///
/// `From::from` / `Into::into` join the list for every
/// pair. The conversion model's dispatch serves a direct
/// call from the call's own type tags, but it is not one
/// of the value-semantics models the runtime name
/// fallback serves (`runtime_name_fallback` does not list
/// it, and the instance name a value carries names no
/// source type for the model to dispatch on), so a call
/// through the value has no server at all and stops as an
/// unknown function -- the section wrappers a DWARF
/// reader's loader is handed as `From` items (gimli's
/// `Section::load`, which passes each section type's
/// `from` to `Result::map`) are the standing shape. The
/// collected body is the conversion's own semantics; the
/// conversion pre-emption keeps direct calls on the
/// model for exactly the pairs the model serves, so the
/// body binds the value call and the pairs the model
/// declines (whose bodies a direct call already binds
/// through `consumer_instance_needs_body`).
///
/// The comparison kinds (`PartialEq` / `PartialOrd` / `Ord`)
/// join the list for one `Self` shape: a thin raw pointer.
/// The builtin models judge a comparison from the call's type
/// tags, and a call through a value carries none -- the
/// runtime name fallback has no instance attached -- so a
/// `Vec<*const T>` sort, whose ordering reaches
/// `PartialOrd::lt` only as a function item handed to the
/// sort's generic core, silently compares pointees instead of
/// addresses. Core's own bodies for a raw pointer compare the
/// pointer values themselves (a primitive comparison the
/// interpreter prices from the body's operands), so
/// collecting the body is the faithful execution; the
/// pre-emption keeps direct calls on the builtin, whose tags
/// name the subject exactly. A fat pointee (slice, `str`,
/// `dyn`) stays excluded, mirroring the builtin's own gate:
/// its native comparison also weighs the metadata.
///
/// Extend the kind list only with a value-call
/// regression test per kind, and extend the conversion
/// pre-emption's list with it.
fn value_demand_needs_body(canonical: &str, args: &GenericArgs, demand: Demand) -> bool {
    if demand != Demand::Value {
        return false;
    }
    match sparagmos_interp::builtins::lookup_qualified(canonical) {
        Some(kind) => {
            matches!(
                kind,
                sparagmos_interp::builtins::Builtin::MemDrop
                    | sparagmos_interp::builtins::Builtin::Deref
                    | sparagmos_interp::builtins::Builtin::FromFrom
                    | sparagmos_interp::builtins::Builtin::IntoInto
            ) || (matches!(
                kind,
                sparagmos_interp::builtins::Builtin::PartialEqEq
                    | sparagmos_interp::builtins::Builtin::PartialEqNe
                    | sparagmos_interp::builtins::Builtin::PartialCmp
                    | sparagmos_interp::builtins::Builtin::OrdCmp
                    | sparagmos_interp::builtins::Builtin::PartialOrdRel(_)
            ) && thin_raw_pointer_self(args))
        }
        None => false,
    }
}

/// Whether a demand's `Self` type (its first generic
/// argument) is a thin raw pointer: a `*const T` / `*mut T`
/// whose pointee is sized, so the pointer is a bare address.
/// A slice, `str` or `dyn` pointee makes it a fat
/// (address, metadata) pair, which the raw-pointer
/// comparison bodies do not model.
fn thin_raw_pointer_self(args: &GenericArgs) -> bool {
    let Some(GenericArgKind::Type(ty)) = args.0.first() else {
        return false;
    };
    let Some(TyKind::RigidTy(RigidTy::RawPtr(pointee, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    !matches!(
        guarded_ty_kind(&pointee),
        Some(
            TyKind::RigidTy(RigidTy::Slice(_))
                | TyKind::RigidTy(RigidTy::Str)
                | TyKind::RigidTy(RigidTy::Dynamic(..))
        )
    )
}

/// Whether a call target naming one of the iterator-consumer
/// builtins (`Iterator::count` / `fold` / `try_fold` /
/// `for_each` / `collect` / `nth`,
/// `FromIterator::from_iter`) must still have its
/// instance body collected: the builtins drive the modelled
/// `next` state machine, which only the builtin-produced
/// iterator states satisfy, so for any other iterator type the
/// instance body (including its specializations) is the
/// faithful execution and conversion prefers it when present.
/// The iterator type is the call's first generic argument, or
/// the third for `from_iter` (whose first is the collection).
///
/// `try_fold` and `nth` belong to the same rule as the other
/// consumers: core's `all` / `any` (and every other default
/// consumer that delegates to `try_fold`) reach the iterator
/// only through the `try_fold` instance, and `nth`'s own
/// default body is a plain `next` loop, so when the state
/// machine cannot step the iterator -- a hash table's walk, a
/// concrete collection iterator, a user-defined iterator --
/// the collected bodies are the only faithful execution,
/// exactly as for `count` / `fold`.
fn consumer_instance_needs_body(
    def: &rustc_public::ty::FnDef,
    canonical: &str,
    args: &GenericArgs,
    mir_std: bool,
) -> bool {
    // `Index` / `IndexMut`: the builtins read the receiver as a
    // sequence (slices, arrays, `Vec`, `String`), which is the
    // faithful semantics only for those receivers. Any other
    // `Self` type — a map's key lookup above all — has an impl
    // body that means something else entirely, and the
    // interpreter's impl-call resolution prefers a collected
    // body over the builtin, so the instance must be collected.
    // The `Self` type is the call's first generic argument.
    //
    // The index type needs the same judgement: the builtins
    // serve an integer index and the `ops::Range` family (and
    // core's `(Bound, Bound)` pair keeps the builtin path),
    // which are the index types of core's own impls for the
    // modelled receivers. A foreign impl for those same receivers with
    // its own index type — regex-automata's `IndexMut<StateID>
    // for Vec<T>` above all, whose index arrives as the ID
    // newtype's ADT value and stops `expect_index` outright —
    // is a different impl under the same canonical name, and
    // its body (which indexes again with the unwrapped integer)
    // is the only faithful execution. The index type is the
    // call's second generic argument.
    if matches!(
        canonical,
        "std::ops::Index::index" | "std::ops::IndexMut::index_mut"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.first() else {
            return false;
        };
        if !index_self_modelled(ty) {
            return true;
        }
        let Some(GenericArgKind::Type(idx)) = args.0.get(1) else {
            return false;
        };
        return !index_index_modelled(idx);
    }
    // The comparison builtins (`PartialEq::eq` and family)
    // compare values structurally — the derived semantics.
    // A manual impl that compares something else is silently
    // wrong under the builtin, but demanding every unmodelled
    // type's body is not safe either: a derived body may
    // lower its comparison to shapes the conversion leaves
    // unsupported (a whole-value transmute, a discriminant
    // `BinaryOp Cmp`), and a collected body then replaces a
    // working builtin with a runtime failure. The demand is
    // therefore limited to the measured case: `Cow`, whose
    // manual impl compares the borrowed and owned contents
    // across variants — a comparison the structural builtin
    // gets wrong (different variants are never structurally
    // equal), and the common manual-equality hash key. The
    // `Self` type is the call's first generic argument.
    if matches!(
        canonical,
        "std::cmp::PartialEq::eq"
            | "std::cmp::PartialEq::ne"
            | "std::cmp::PartialOrd::partial_cmp"
            | "std::cmp::PartialOrd::lt"
            | "std::cmp::PartialOrd::le"
            | "std::cmp::PartialOrd::gt"
            | "std::cmp::PartialOrd::ge"
            | "std::cmp::Ord::cmp"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.first() else {
            return false;
        };
        return matches!(
            guarded_ty_kind(ty),
            Some(TyKind::RigidTy(RigidTy::Adt(def, _)))
                if def.name() == "std::borrow::Cow"
        );
    }
    // `Default::default`: the builtin constructs the pure
    // shapes (`default_value_for_tag`: primitives, `String`,
    // `Vec`, `Option`, cells, tuples, arrays) and the
    // allocating wrappers (`Box` / `Rc` / `Arc`, `RandomState`)
    // only. A derived (or manual) `Default` for any other ADT
    // -- the regex builders above all -- is not served by the
    // builtin at runtime, so the instance body is the only
    // faithful execution and must be collected.
    if matches!(
        canonical,
        "std::default::Default::default" | "core::default::Default::default"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.first() else {
            return false;
        };
        return !default_self_served(ty);
    }
    // `AsRef::as_ref` / `AsMut::as_mut`: the builtins view
    // the receiver's modelled data (see `Builtin::AsRef` in
    // sparagmos-interp), which is the faithful semantics
    // only for the receiver shapes the view machinery
    // denominates -- the string-like types, `Vec`, arrays
    // and slices, the wrappers whose view recurses into the
    // wrapped type (`Box` / `Rc` / `Arc` / `Cow`), and the
    // identity view. Any other `Self` type -- a foreign
    // crate's byte wrapper above all (the regex-syntax
    // literal whose `as_ref` the run-make recipes reach
    // through the support library is the measured case) --
    // has an impl body that means something the view cannot
    // compute, and the builtin stops the call outright, so
    // the instance body is the only faithful execution and
    // must be collected (the interpreter's impl-call
    // resolution binds it in place of the builtin, exactly
    // as for `Index`). The `Self` type is the call's first
    // generic argument and the target the second.
    if matches!(
        canonical,
        "std::convert::AsRef::as_ref" | "core::convert::AsRef::as_ref"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.first() else {
            return false;
        };
        let target = match args.0.get(1) {
            Some(GenericArgKind::Type(t)) => Some(t),
            _ => None,
        };
        return !as_ref_view_served(ty, target);
    }
    if matches!(
        canonical,
        "std::convert::AsMut::as_mut" | "core::convert::AsMut::as_mut"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.first() else {
            return false;
        };
        return !as_mut_view_served(ty);
    }
    // `Deref::deref` / `DerefMut::deref_mut`: the builtins
    // serve an enumerated list of receiver shapes (see
    // `deref_self_served` / `deref_mut_self_served`). Any
    // other `Self` type -- a foreign crate's guard above
    // all (regex-automata's `PoolGuard`, whose `deref_mut`
    // projects the pooled value out of the guard's own
    // fields, is the measured case) -- has an impl body
    // that means something no model computes, and the
    // builtin stops the call outright, so the instance
    // body is the only faithful execution and must be
    // collected (conversion binds it in place of the
    // builtin, exactly as for `AsRef`; for `Deref` the
    // converter's value-demand pre-emption already passes
    // a guest `Self` through to the body the same way).
    // The `Self` type is the call's first generic
    // argument.
    if matches!(
        canonical,
        "std::ops::Deref::deref" | "core::ops::Deref::deref"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.first() else {
            return false;
        };
        return !deref_self_served(ty);
    }
    if matches!(
        canonical,
        "std::ops::DerefMut::deref_mut" | "core::ops::DerefMut::deref_mut"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.first() else {
            return false;
        };
        return !deref_mut_self_served(ty);
    }
    // Hash-collection iteration: the `next` / `into_iter`
    // builtins model iterator states for sequences, not a raw
    // table's control-byte walk, so hash iterator and hash
    // collection instances keep their bodies (the interpreter's
    // conversion prefers a collected body for these shapes).
    // `Peekable` joins the `next` shapes for a different
    // reason: the modelled state machine has no `Peekable`
    // step at all -- its state is the genuine struct the
    // collected `peek` body manipulates -- so the instance
    // body is the only faithful execution, preferred by
    // conversion when present and run by the machine's
    // unclaimed-tag fallback for builtin-drained states.
    if matches!(
        canonical,
        "std::iter::Iterator::next" | "std::iter::IntoIterator::into_iter"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.first() else {
            return false;
        };
        return if canonical.ends_with("next") {
            body_served_iterator_ty(ty)
                || btree_iterator_ty(ty)
                || (mir_std && btree_body_served_iter_ty(ty))
                || (mir_std && str_lossy_body_served_iter_ty(ty))
                || (mir_std && enrolled_source_body_served_iter_ty(ty))
                || (mir_std && path_body_served_iter_ty(ty))
                || (str_iter_ty(ty) && !str_split_char_ty(ty))
                || foreign_adt_ty(ty)
                || peekable_ty(ty)
                || body_stepped_iterator_ty(ty)
                // A standard adapter over a guest iterator:
                // the modelled machine steps the adapter by
                // stepping the inner iterator through its
                // collected body (the unclaimed-tag fallback),
                // exactly as for a directly foreign `Self`, so
                // the adapter instance's body is collected and
                // its inner `next` edge demands the guest
                // instance under the foreign-type arm above.
                // The fn-def-stepped adapter is excepted:
                // its `next` body hands `Iterator::next`
                // itself to a helper as a function item, a
                // value no runtime dispatch serves, so a
                // collected body cannot run end to end -- the
                // modelled machine steps their states
                // directly instead, composing the inner steps
                // (see `fn_def_stepped_adapter_ty`).
                || (guest_stepped_iterator_ty(ty) && !fn_def_stepped_adapter_ty(ty))
        } else {
            hash_collection_ty(ty)
                || collection_collection_ty(ty)
                || drain_ty(ty)
                || str_iter_ty(ty)
                || foreign_adt_ty(ty)
                || (mir_std && vec_container_ty(ty))
                || (mir_std && array_container_ty(ty))
                || (mir_std && vec_ref_container_ty(ty))
                || (mir_std && btree_ref_container_ty(ty))
                || (mir_std && str_lossy_iter_ty(ty))
                || (mir_std && path_components_iter_ty(ty))
        };
    }
    // The nested / in-place collect entries for `Vec`: the
    // builtin pre-empts them for iterators the modelled
    // state machine drains, but for a body-served iterator
    // (a hash iterator or a concrete collection iterator,
    // possibly wrapped in adapter types whose steps compose
    // the inner step) the entry's own body chain -- which
    // steps the source
    // through its collected `next` body -- is the only
    // faithful execution, so the instance is collected (the
    // conversion side lifts the pre-emption for the same
    // shapes; see `body_served_iterator_arg`). A guest-stepped
    // source (see `guest_stepped_iterator_ty`) is collected
    // for a different reason: the entry's own body is not run
    // for such a source -- the conversion pre-emption stands,
    // since the body drives the raw allocation machinery --
    // but collecting it walks its call edges, and the `next`
    // edge inside it demands the source's own `next` instance
    // under the foreign-type arm of the `Iterator::next`
    // judgement above. The builtin's drain then steps the
    // source through that body at the modelled machine's
    // unclaimed-tag fallback. Only the last type argument is
    // judged for the guest shape: it is the iterator, while
    // the earlier ones are the element type and the collected
    // `Vec` itself, whose guest-ness says nothing about how
    // the source steps.
    if matches!(
        canonical,
        "std::vec::spec_from_iter_nested::SpecFromIterNested::from_iter"
            | "std::vec::in_place_collect::from_iter_in_place"
            | "alloc::vec::in_place_collect::from_iter_in_place"
    ) {
        let last_ty = args.0.iter().rev().find_map(|arg| match arg {
            GenericArgKind::Type(ty) => Some(ty),
            _ => None,
        });
        return args.0.iter().any(|arg| {
            matches!(arg, GenericArgKind::Type(ty)
                if body_served_iterator_ty(ty)
                    || (mir_std && btree_body_served_iter_ty(ty))
                    || (mir_std && str_lossy_body_served_iter_ty(ty))
                    || (mir_std && enrolled_source_body_served_iter_ty(ty))
                    || (mir_std && path_body_served_iter_ty(ty)))
        }) || last_ty.is_some_and(|ty| guest_stepped_iterator_ty(ty));
    }
    // `Vec::extend_trusted`: the builtin drains the iterator
    // through the modelled `next` state machine, which cannot
    // step a body-served iterator, so when the entry's own
    // body chain runs for such a source (the `TrustedLen`
    // collect path above), the trusted-extend body -- which
    // steps the source through its collected `next` body and
    // writes through the modelled buffer pointers -- is the
    // faithful execution and is demanded here. The iterator
    // type is one of the definition's generic arguments (the
    // Vec's own parameters come first), so every argument is
    // judged, as for the nested entry above. The judgement
    // is the recursive body-served predicate, so an adapter
    // over such an iterator -- whose step composes the inner
    // step -- is judged by its source. A guest-stepped
    // source (see `guest_stepped_iterator_ty`) is demanded
    // for the edge-walking reason given at the nested entry
    // above: the source's `next` instance must be in the
    // program for the builtin drain's fallback step, and
    // only the last type argument -- the iterator -- is
    // judged for it.
    if canonical.starts_with("std::vec::Vec") && canonical.ends_with("::extend_trusted") {
        let last_ty = args.0.iter().rev().find_map(|arg| match arg {
            GenericArgKind::Type(ty) => Some(ty),
            _ => None,
        });
        return args.0.iter().any(|arg| {
            matches!(arg, GenericArgKind::Type(ty)
                if body_served_iterator_ty(ty)
                    || (mir_std && btree_body_served_iter_ty(ty))
                    || (mir_std && str_lossy_body_served_iter_ty(ty))
                    || (mir_std && enrolled_source_body_served_iter_ty(ty))
                    || (mir_std && path_body_served_iter_ty(ty)))
        }) || last_ty.is_some_and(|ty| guest_stepped_iterator_ty(ty));
    }
    // `SpecExtend::spec_extend`: the builtin serves only the
    // `vec::IntoIter` instance -- the specialization body
    // projects the iterator's real buffer fields, which the
    // builtin-produced state form does not carry -- so every
    // other instance keeps its collected body, which
    // conversion prefers (see `consumer_prefers_body` in
    // sparagmos-interp). The iterator type is the call's
    // third generic argument (the target `Vec` type and the
    // element type come first); an instance whose arguments
    // do not name it keeps its body, as the faithful default.
    if matches!(
        canonical,
        "std::vec::spec_extend::SpecExtend::spec_extend"
            | "alloc::vec::spec_extend::SpecExtend::spec_extend"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.get(2) else {
            return true;
        };
        return !vec_into_iter_ty(ty);
    }
    // `Write::write_fmt`: the builtin serves the call itself
    // only for the receivers whose writes it models -- the
    // standard streams and their locks, `File`, and the
    // in-place `Vec<u8>` append (see `Builtin::WriteFmt` in
    // sparagmos-interp). For every other `Self` type the
    // builtin stops the call outright, so the instance body
    // -- the trait's default (`core::io::write::
    // default_write_fmt`, an adapter streaming the pieces
    // through the type's own `write_all`) or the type's own
    // override -- is the only faithful execution and must be
    // collected. The `Self` type is the call's first generic
    // argument.
    if matches!(
        canonical,
        "std::io::Write::write_fmt" | "core::io::Write::write_fmt"
    ) {
        let Some(GenericArgKind::Type(ty)) = args.0.first() else {
            return false;
        };
        return !write_fmt_self_served(ty);
    }
    // `From::from` / `Into::into`: the builtin model
    // serves the identity conversion and the
    // integer-to-integer conversions (the stored value
    // already denotes the result), but the remaining
    // scalar pairs -- a `u8` to a `char`, a boolean to
    // an integer, an integer to a float, a narrower
    // float to a wider one -- are plain `as` casts in
    // core that the model declines. Those bodies are
    // one-line casts that collect and convert like any
    // other instance (under a MIR sysroot the whole
    // claim retires and they run), so for exactly those
    // pairs the instance body is the faithful execution
    // and must be collected. A scalar source with a
    // scalar target is always core's own impl (the
    // orphan rule leaves no other), so no modelled
    // conversion is displaced.
    //
    // The same holds for the foreign pairs (see
    // `foreign_from_needs_body`): a conversion one
    // side of which is a type defined outside the
    // standard library is that crate's own impl --
    // `From<Range<usize>>` for regex-automata's
    // `Span` above all -- and the model's dispatch,
    // an enumerated list of standard-library shapes,
    // stops it at the fallthrough, so the instance
    // body is again the only faithful execution.
    //
    // The same holds for the array constructions
    // (see `array_collection_from_needs_body`): std's
    // `From<[T; N]>` impls for the map, set, heap and
    // list collections delegate to the collection's
    // own `from_iter`, which the conversion serves
    // when a guest names it directly, so the instance
    // body is again the only faithful execution.
    // `From` renders its generic arguments as
    // [target, source]; `Into` (whose `Self` is the
    // source) as [source, target].
    if matches!(
        canonical,
        "std::convert::From::from"
            | "core::convert::From::from"
            | "std::convert::Into::into"
            | "core::convert::Into::into"
    ) {
        let (target, source) = if canonical.ends_with("Into::into") {
            (args.0.get(1), args.0.first())
        } else {
            (args.0.first(), args.0.get(1))
        };
        let (
            Some(GenericArgKind::Type(target)),
            Some(GenericArgKind::Type(source)),
        ) = (target, source)
        else {
            return false;
        };
        return scalar_cast_needs_body(target, source)
            || foreign_from_needs_body(target, source)
            || array_collection_from_needs_body(target, source);
    }
    let iter_arg = match canonical {
        "std::iter::Iterator::count"
        | "std::iter::Iterator::fold"
        | "std::iter::Iterator::try_fold"
        | "std::iter::Iterator::for_each"
        | "std::iter::Iterator::collect"
        | "std::iter::Iterator::nth" => 0,
        "std::iter::FromIterator::from_iter" => 2,
        "std::iter::DoubleEndedIterator::next_back" => {
            // `next_back` differs from the consumers above: the
            // builtin serves the call directly, so a collected
            // body is needed exactly for the iterator types the
            // builtin's back step does not model — every other
            // type (adapters whose bodies compose modelled
            // steps, and user-defined iterators) keeps its body
            // as the primary execution, with the builtin as the
            // fallback when no clean body is available.
            let Some(GenericArgKind::Type(ty)) = args.0.first() else {
                return false;
            };
            return (mir_std && btree_body_served_iter_ty(ty))
                || (mir_std && enrolled_source_body_served_iter_ty(ty))
                || (mir_std && path_body_served_iter_ty(ty))
                || !iterator_back_modelled(ty);
        }
        "std::iter::Iterator::size_hint" => {
            // `size_hint` likewise: the builtin serves the
            // call directly for the iterators whose states it
            // models, computing the exact pair from the state,
            // but a body-served iterator's state is the real
            // layout, which the builtin does not read -- it
            // answers the trait default `(0, None)` there.
            // That answer is contract-valid in general, yet
            // the collected `TrustedLen` collect entry (the
            // nested `Vec::from_iter` body) reads the upper
            // bound as an exact capacity and panics with
            // `capacity overflow` when it is `None`, so for
            // the body-served iterators (possibly wrapped in
            // adapter types, judged by the recursive
            // predicate) the instance body --
            // the type's own override -- is the only faithful
            // execution and is demanded here.
            let Some(GenericArgKind::Type(ty)) = args.0.first() else {
                return false;
            };
            // The B-tree set-operation iterators are carved
            // out of the body-served rule: their `size_hint`
            // bodies read the inner iterators' lengths
            // through the wrapper fields (the length chain
            // is inlined into the stored bodies), which is
            // only faithful while the inner states keep the
            // real layout -- once a modelled step has
            // replaced an inner state with the snapshot
            // layout, the projection reads the snapshot's
            // end pointer as a length. The builtin's
            // `(0, None)` answer is contract-valid for them
            // (they are not `TrustedLen`, so no collect
            // entry reads the bound as an exact capacity).
            return (body_served_iterator_ty(ty)
                && !btree_set_op_iterator_ty(ty))
                || (mir_std && btree_body_served_iter_ty(ty))
                || (mir_std && enrolled_source_body_served_iter_ty(ty))
                || (mir_std && path_body_served_iter_ty(ty));
        }
        "std::iter::ExactSizeIterator::len" => {
            // `len` likewise: the builtin serves the call
            // directly, reading the remaining count off the
            // slice-state iterators' unified bounds, so a
            // collected body is needed exactly for the
            // iterator types it does not model — every other
            // type (the trait default, which delegates to
            // `size_hint`, and the types' own overrides) keeps
            // its body as the primary execution.
            let Some(GenericArgKind::Type(ty)) = args.0.first() else {
                return false;
            };
            return !slice_iter_len_modelled(ty)
                || (mir_std && btree_body_served_iter_ty(ty))
                || (mir_std && enrolled_source_iter_ty(ty))
                || (mir_std && path_body_served_iter_ty(ty));
        }
        _ => return false,
    };
    let Some(GenericArgKind::Type(ty)) = args.0.get(iter_arg) else {
        return false;
    };
    // Hash- and B-tree-collection targets of `collect` /
    // `from_iter`: the consumer builtins drain the iterator
    // themselves and can only build the target shapes they
    // model natively -- a hash table or a sorted tree is not
    // one of them -- while the instance bodies (for a hash
    // target, `with_hasher` + `extend` over the raw-table
    // memory model; for a B-tree target, collect into a
    // `Vec` + sort + the bulk bottom-up build) are plain
    // collected code that executes faithfully for any
    // iterator, modelled or not. The body is therefore
    // demanded whenever the target is a hash or B-tree
    // collection, ahead of the modelled-iterator rule below.
    // The target is the call's second generic argument for
    // `collect` (whose first is the iterator) and its first
    // for `from_iter` (whose first is the collection itself).
    if matches!(
        canonical,
        "std::iter::Iterator::collect" | "std::iter::FromIterator::from_iter"
    ) {
        let target_arg = if canonical == "std::iter::Iterator::collect" {
            1
        } else {
            0
        };
        if let Some(GenericArgKind::Type(target)) = args.0.get(target_arg) {
            if hash_collection_ty(target) || btree_collection_ty(target) {
                return true;
            }
        }
    }
    // A `Vec` target collected from the vector's own
    // by-value iterator, under the MIR sysroot: std carries
    // a dedicated `SpecFromIter<T, IntoIter<T>> for Vec<T>`
    // impl -- the `Vec::from_parts` short circuit that
    // reuses the source allocation (sliding an advanced
    // iterator's remainder to the front when at least half
    // the capacity remains) -- alongside the trait-default
    // impl the generic `FromIterator` body names. The
    // dedicated impl is discovered only by resolving the
    // `SpecFromIter` call inside a demanded instance body
    // with the concrete iterator type; the modelled-source
    // rule below skips the instance body for `vec::IntoIter`,
    // so the generic chain's default impl serves and the
    // allocation reuse -- observable through `capacity()` --
    // is lost. Demand the instance body for exactly this
    // (target, source) pair under the MIR sysroot; the
    // default configuration keeps the modelled chain.
    if mir_std
        && matches!(
            canonical,
            "std::iter::Iterator::collect" | "std::iter::FromIterator::from_iter"
        )
        && vec_into_iter_ty(ty)
    {
        let target_arg = if canonical == "std::iter::Iterator::collect" {
            1
        } else {
            0
        };
        if let Some(GenericArgKind::Type(target)) = args.0.get(target_arg) {
            if vec_container_ty(target) {
                return true;
            }
        }
    }
    if iterator_self_modelled(ty)
        && !(mir_std && btree_borrowed_iter_ty(ty))
        && !(mir_std && enrolled_source_iter_ty(ty))
        && !(mir_std && path_body_served_iter_ty(ty))
    {
        return false;
    }
    // A `fold` / `try_fold` instance whose body drives the
    // iterator through the `TrustedRandomAccess`
    // specialization (core's adapter
    // helpers reach `__iterator_get_unchecked` and read the
    // sides through stored index/length counters) cannot run on
    // a modelled adapter state: the state machine maintains no
    // such counters, and the sides' unchecked-access bodies
    // address their real layouts, not the model states. The
    // builtin's fold — the same `next` loop the trait's default
    // body spells out — is the faithful execution for those
    // instances, and every other consumer (`count`, `for_each`,
    // `last`, `sum`, `reduce`, ...) reaches it through its own
    // collected default body, which delegates to `fold` (or to
    // `try_fold`, for `all` / `any` and their kin). The
    // remaining instances — the default body itself and the
    // composition overrides that delegate to the inner
    // iterator's consumers — keep their bodies as today.
    if matches!(
        canonical,
        "std::iter::Iterator::fold" | "std::iter::Iterator::try_fold"
    ) && iterator_adapter_modelled(ty)
        && consumer_instance_tra_specialized(def, args)
    {
        return false;
    }
    true
}

/// Whether a `From` / `Into` conversion from `source` to
/// `target` is one of the scalar cast pairs the conversion
/// model does not serve (see the `From::from` arm of
/// `consumer_instance_needs_body`): both types are
/// primitive scalars, and the pair is neither the identity
/// conversion nor an integer-to-integer conversion (the
/// two shapes the model serves).
fn scalar_cast_needs_body(target: &Ty, source: &Ty) -> bool {
    #[derive(PartialEq)]
    enum Scalar {
        Bool,
        Char,
        Int(rustc_public::ty::IntTy),
        Uint(UintTy),
        Float(rustc_public::ty::FloatTy),
    }
    fn scalar(ty: &Ty) -> Option<Scalar> {
        match guarded_ty_kind(ty) {
            Some(TyKind::RigidTy(RigidTy::Bool)) => Some(Scalar::Bool),
            Some(TyKind::RigidTy(RigidTy::Char)) => Some(Scalar::Char),
            Some(TyKind::RigidTy(RigidTy::Int(i))) => Some(Scalar::Int(i)),
            Some(TyKind::RigidTy(RigidTy::Uint(u))) => Some(Scalar::Uint(u)),
            Some(TyKind::RigidTy(RigidTy::Float(f))) => Some(Scalar::Float(f)),
            _ => None,
        }
    }
    let (Some(t), Some(s)) = (scalar(target), scalar(source)) else {
        return false;
    };
    let int_pair = matches!(t, Scalar::Int(_) | Scalar::Uint(_))
        && matches!(s, Scalar::Int(_) | Scalar::Uint(_));
    !(t == s || int_pair)
}

/// Whether a `From` / `Into` conversion from `source`
/// to `target` is a foreign implementation the
/// conversion model does not serve (see the
/// `From::from` arm of
/// `consumer_instance_needs_body`): one side's head
/// type -- leading references peeled, as the blanket
/// reference impls forward to the pointee's impl --
/// is an ADT defined outside the standard library,
/// so the impl is that crate's own (the orphan rule
/// leaves it nowhere else) and the model's dispatch,
/// which serves an enumerated list of
/// standard-library shapes, stops the pair at its
/// fallthrough. The shapes the dispatch does serve
/// for foreign-involved pairs are judged first and
/// keep the model:
///
/// - the identity conversion: the reflexive impl is
///   core's, and the model returns the value as-is;
/// - a target among core's generic wrappers --
///   `Box`, `Rc`, `Arc`, `Cell`, `RefCell`, `Pin` --
///   whose `From` impls are core's own constructions
///   for every pointee (the dispatch's box
///   catch-all, counted-handle, cell and pin arms);
/// - the trivial guest-struct construction the
///   model itself performs (see `guest_struct_from`
///   in sparagmos-interp): a foreign struct target
///   whose single variant carries exactly one
///   non-`PhantomData` field, filled with the
///   source value;
/// - the named `CompletedProcess` conversion, the
///   one foreign pair the dispatch serves by name
///   for the run-make recipes' process model.
///
/// Every other foreign-involved pair -- a core
/// `Range` into a foreign crate's span type above
/// all -- has its impl body as the only faithful
/// execution.
fn foreign_from_needs_body(target: &Ty, source: &Ty) -> bool {
    if target == source {
        return false;
    }
    if let Some(name) = from_head_adt_name(target) {
        if matches!(
            name.as_str(),
            "std::boxed::Box"
                | "alloc::boxed::Box"
                | "std::rc::Rc"
                | "alloc::rc::Rc"
                | "std::sync::Arc"
                | "alloc::sync::Arc"
                | "std::cell::Cell"
                | "core::cell::Cell"
                | "std::cell::RefCell"
                | "core::cell::RefCell"
                | "std::pin::Pin"
                | "core::pin::Pin"
        ) {
            return false;
        }
        if name == "run_make_support::CompletedProcess"
            && from_head_adt_name(source)
                == Some("std::process::Output".to_string())
        {
            return false;
        }
    }
    if guest_struct_wrap_served(target) {
        return false;
    }
    foreign_adt_ty(&peel_refs(target)) || foreign_adt_ty(&peel_refs(source))
}

/// Whether a `From` / `Into` conversion from an
/// array source to a standard-library collection
/// target is one of std's array construction impls
/// (see the `From::from` arm of
/// `consumer_instance_needs_body`): `From<[T; N]>`
/// for the map, set, heap and list collections is a
/// one-line delegation to the collection's own
/// `from_iter` over the array, a body that collects
/// and converts like any other instance (the
/// `from_iter` instance it calls is demanded by the
/// same judgements that serve a direct `collect`),
/// while the model's dispatch serves an enumerated
/// list of conversion shapes and stops this pair at
/// its fallthrough. The two array constructions the
/// dispatch does serve -- `Vec` and `VecDeque` --
/// keep the model, so they are not named here.
fn array_collection_from_needs_body(target: &Ty, source: &Ty) -> bool {
    if !matches!(
        guarded_ty_kind(source),
        Some(TyKind::RigidTy(RigidTy::Array(..)))
    ) {
        return false;
    }
    let Some(name) = from_head_adt_name(target) else {
        return false;
    };
    matches!(
        name.as_str(),
        "std::collections::HashMap"
            | "std::collections::HashSet"
            | "std::collections::BTreeMap"
            | "std::collections::BTreeSet"
            | "std::collections::BinaryHeap"
            | "std::collections::LinkedList"
            | "alloc::collections::BTreeMap"
            | "alloc::collections::BTreeSet"
            | "alloc::collections::BinaryHeap"
            | "alloc::collections::LinkedList"
    )
}

/// The type with leading references peeled (the
/// blanket `&T` / `&mut T` conversion impls forward
/// to the pointee's impl, and the conversion model
/// dispatches on the pointee's shape the same way).
fn peel_refs(ty: &Ty) -> Ty {
    let mut ty = ty.clone();
    loop {
        match guarded_ty_kind(&ty) {
            Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => {
                ty = inner;
            }
            _ => return ty,
        }
    }
}

/// The name of the ADT at a conversion side's head
/// (leading references peeled), when the head is an
/// ADT at all.
fn from_head_adt_name(ty: &Ty) -> Option<String> {
    let peeled = peel_refs(ty);
    match guarded_ty_kind(&peeled) {
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => Some(def.name()),
        _ => None,
    }
}

/// Whether the conversion model itself constructs
/// this target from the source value (see
/// `guest_struct_from` in sparagmos-interp): a
/// foreign struct with a single variant carrying
/// exactly one non-`PhantomData` field.
fn guest_struct_wrap_served(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty)
    else {
        return false;
    };
    if !foreign_adt_ty(ty) {
        return false;
    }
    if !matches!(def.kind(), rustc_public::ty::AdtKind::Struct) {
        return false;
    }
    let variants = def.variants();
    let [variant] = variants.as_slice() else {
        return false;
    };
    variant
        .fields()
        .into_iter()
        .filter(|field| !phantom_data_ty(&field.ty()))
        .count()
        == 1
}

/// Whether `ty` is a `PhantomData` marker type.
fn phantom_data_ty(ty: &Ty) -> bool {
    matches!(
        guarded_ty_kind(ty),
        Some(TyKind::RigidTy(RigidTy::Adt(def, _)))
            if matches!(
                def.name().as_str(),
                "std::marker::PhantomData" | "core::marker::PhantomData"
            )
    )
}

/// Whether this type is one of the core adapter types whose
/// state the interpreter's modelled `next` machine steps by
/// composition (the adapter arms of `next_on_state` in
/// sparagmos-interp): their states are produced by the builtin
/// machinery, so a consumer body that bypasses `next` cannot
/// run on them. Judged by the iterator type's ADT name, as in
/// `iterator_self_modelled`.
fn iterator_adapter_modelled(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    matches!(
        def.name().as_str(),
        "std::iter::Chain"
            | "std::iter::Copied"
            | "std::iter::Enumerate"
            | "std::iter::Map"
            | "std::iter::Rev"
            | "std::iter::Skip"
            | "std::iter::SkipWhile"
            | "std::iter::Take"
            | "std::iter::Zip"
    )
}

/// Whether the resolved `Iterator::fold` / `try_fold`
/// instance is served by core's `TrustedRandomAccess`
/// specialization: the instance
/// body, followed through the adapter-helper bodies it
/// delegates to (the `*Impl` / `Spec*` traits under
/// `core::iter::adapters`), calls an unchecked-access entry
/// (`__iterator_get_unchecked`, or an adapter's own
/// `get_unchecked`). Composition overrides delegate to the
/// inner iterator's trait consumers instead and never reach
/// those entries. The walk is bounded; any resolution or body
/// failure answers "not specialized", keeping today's
/// collection.
fn consumer_instance_tra_specialized(
    def: &rustc_public::ty::FnDef,
    args: &GenericArgs,
) -> bool {
    let mut queue: VecDeque<(rustc_public::ty::FnDef, GenericArgs)> =
        VecDeque::from([(def.clone(), args.clone())]);
    let mut visited: sparagmos_mir::FastSet<String> = sparagmos_mir::FastSet::default();
    let mut scanned = 0usize;
    while let Some((d, a)) = queue.pop_front() {
        if scanned >= 16 {
            break;
        }
        let Some(inst) = crate::convert::resolve_instance_guarded(d, &a) else {
            continue;
        };
        if !visited.insert(inst.name().to_string()) {
            continue;
        }
        scanned += 1;
        let Ok(Some(body)) = fetch_body_contained(&inst) else {
            continue;
        };
        for (tdef, targs) in call_targets(&body) {
            let tname =
                sparagmos_interp::builtins::canonical_name(&tdef.def_id().name());
            if tname.contains("__iterator_get_unchecked")
                || tname.ends_with("::get_unchecked")
            {
                return true;
            }
            if tname.contains("::adapters::") {
                queue.push_back((tdef, targs));
            }
        }
    }
    false
}

/// Whether a call target naming `PartialEq::eq` / `ne` whose
/// `Self` type is an ADT defined outside std / core / alloc must
/// still have its instance body collected: that instance is the
/// impl the ADT's own crate wrote for it, hand-written or
/// derived. The builtin's structural comparison is a model of
/// derived equality only, so it silently replaces the semantics
/// of a hand-written impl whose result differs from a field-wise
/// comparison (an equality that relates values across enum
/// variants is the shape that exposed this: the `similar`
/// crate's token-interning key compares equal across its `Old`
/// and `New` variants, and the structural model calls every
/// cross-variant pair unequal, so no token ever interned across
/// the two sides of a diff). The modelled std types keep the
/// builtin, whose special cases (paths, strings, collections)
/// are written against them; an impl body that does not convert
/// cleanly costs nothing, because call resolution only binds a
/// clean target and otherwise keeps the builtin (see
/// `resolve_impl_callee` in the interpreter's converter).
fn partial_eq_adt_instance_needs_body(canonical: &str, args: &GenericArgs) -> bool {
    if !matches!(
        canonical,
        "std::cmp::PartialEq::eq"
            | "core::cmp::PartialEq::eq"
            | "std::cmp::PartialEq::ne"
            | "core::cmp::PartialEq::ne"
    ) {
        return false;
    }
    let Some(GenericArgKind::Type(ty)) = args.0.first() else {
        return false;
    };
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    let name = def.name();
    !(name.starts_with("std::")
        || name.starts_with("core::")
        || name.starts_with("alloc::"))
}

/// Whether a call target naming `PartialEq::eq` / `ne` whose
/// `Self` type is a reference must still have its instance body
/// collected: that instance is core's blanket impl for `&A`,
/// whose body is a dereference plus a call to `A`'s own `eq`.
/// The builtin's structural comparison cannot serve it — it
/// compares the pointees field by field, which is a different
/// result whenever `A`'s `eq` is hand-written or derived over a
/// field with a hand-written `eq` (a derived `PartialEq` compares
/// its fields through exactly this blanket impl). The blanket
/// body is tiny and its inner call resolves by the ordinary
/// rules, so collecting it is the faithful execution; every
/// non-reference `Self` keeps the builtin model.
fn partial_eq_ref_instance_needs_body(canonical: &str, args: &GenericArgs) -> bool {
    if !matches!(
        canonical,
        "std::cmp::PartialEq::eq"
            | "core::cmp::PartialEq::eq"
            | "std::cmp::PartialEq::ne"
            | "core::cmp::PartialEq::ne"
    ) {
        return false;
    }
    let Some(GenericArgKind::Type(ty)) = args.0.first() else {
        return false;
    };
    matches!(
        guarded_ty_kind(ty),
        Some(TyKind::RigidTy(RigidTy::Ref(..)))
    )
}
/// The receiver types the `Index` builtins serve directly:
/// the sequence types whose elements the builtin reads —
/// arrays, slices, `str`, references to them, `Vec` and
/// `String`. Judged on the `Self` type of the indexing impl.
fn index_self_modelled(ty: &Ty) -> bool {
    match guarded_ty_kind(ty) {
        Some(
            TyKind::RigidTy(RigidTy::Array(..))
            | TyKind::RigidTy(RigidTy::Slice(..))
            | TyKind::RigidTy(RigidTy::Str)
            | TyKind::RigidTy(RigidTy::Ref(..))
            | TyKind::RigidTy(RigidTy::RawPtr(..)),
        ) => true,
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => matches!(
            def.name().as_str(),
            "std::vec::Vec" | "alloc::vec::Vec" | "std::string::String"
        ),
        _ => false,
    }
}

/// The index types the `Index` builtins serve directly:
/// the integers (read by `expect_index`) and the
/// `ops::Range` family (read by the range branch), which
/// are exactly the index types of core's impls for the
/// modelled receivers. The `(Bound, Bound)` pair — core's
/// remaining `SliceIndex` impl for those receivers — is
/// judged the same way: the builtin path stays (it
/// declines the pair at runtime in the default
/// configuration, as `bound_pair_indexing` pins).
/// Judged on the index type of the indexing impl.
/// A parameter or alias index type cannot
/// be judged here and keeps the builtin, as for the
/// `AsRef` view.
fn index_index_modelled(ty: &Ty) -> bool {
    match guarded_ty_kind(ty) {
        Some(
            TyKind::RigidTy(RigidTy::Uint(..))
            | TyKind::RigidTy(RigidTy::Int(..)),
        ) => true,
        Some(TyKind::RigidTy(RigidTy::Tuple(elems))) => {
            elems.len() == 2
                && elems.iter().all(|elem| {
                    matches!(
                        guarded_ty_kind(elem),
                        Some(TyKind::RigidTy(RigidTy::Adt(def, _)))
                            if matches!(
                                def.name().as_str(),
                                "std::ops::Bound" | "core::ops::Bound"
                            )
                    )
                })
        }
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => matches!(
            def.name().as_str(),
            "std::ops::Range"
                | "core::ops::Range"
                | "std::ops::RangeFrom"
                | "core::ops::RangeFrom"
                | "std::ops::RangeTo"
                | "core::ops::RangeTo"
                | "std::ops::RangeFull"
                | "core::ops::RangeFull"
                | "std::ops::RangeInclusive"
                | "core::ops::RangeInclusive"
                | "std::ops::RangeToInclusive"
                | "core::ops::RangeToInclusive"
        ),
        Some(
            TyKind::Param(..)
            | TyKind::Alias(..)
            | TyKind::RigidTy(RigidTy::Dynamic(..)),
        ) => true,
        _ => false,
    }
}

/// Whether this `Write::write_fmt` `Self` type is one the
/// interpreter's builtin serves itself: the standard streams
/// and their locks (including the `std::sys` stdio handles
/// std's own code writes through), `File`, or a `Vec<u8>`
/// (the in-place append). A reference `Self` (the blanket
/// `impl Write for &mut W`) is judged by its pointee. A `dyn`
/// receiver counts as served here: the vtable demand, not
/// this judgement, collects its concrete instances, and the
/// conversion binds the call to the vtable dispatch.
fn write_fmt_self_served(ty: &Ty) -> bool {
    match guarded_ty_kind(ty) {
        Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => write_fmt_self_served(&inner),
        Some(TyKind::RigidTy(RigidTy::Dynamic(..))) => true,
        Some(TyKind::RigidTy(RigidTy::Adt(def, args))) => match def.name().as_str() {
            "std::io::Stdout"
            | "std::io::StdoutLock"
            | "std::io::Stderr"
            | "std::io::StderrLock"
            | "std::sys::stdio::unix::Stdout"
            | "std::sys::stdio::unix::Stderr"
            | "std::fs::File" => true,
            "std::vec::Vec" | "alloc::vec::Vec" => matches!(
                args.0.first(),
                Some(GenericArgKind::Type(elem))
                    if matches!(
                        guarded_ty_kind(elem),
                        Some(TyKind::RigidTy(RigidTy::Uint(UintTy::U8)))
                    )
            ),
            _ => false,
        },
        _ => false,
    }
}

/// Whether this type is an iterator the modelled consumers
/// cannot drain -- a hash-collection iterator or one of the
/// concrete collection iterators -- possibly wrapped in
/// adapter types whose steps compose the inner iterator's
/// step, so an adapter over a body-served iterator is itself
/// body-served. The Stable MIR counterpart of
/// `builtins::body_served_iterator_tag` in sparagmos-interp,
/// judged recursively over the ADT's generic arguments.
fn body_served_iterator_ty(ty: &Ty) -> bool {
    if hash_iterator_ty(ty) || collection_iterator_ty(ty) {
        return true;
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(_, args))) = guarded_ty_kind(ty) else {
        return false;
    };
    args.0.iter().any(|arg| {
        matches!(arg, GenericArgKind::Type(inner)
            if body_served_iterator_ty(inner))
    })
}

/// Whether this type's `Iterator::next` step bottoms out in
/// an impl the modelled state machine does not serve: the
/// head type is a foreign ADT (its definition is in neither
/// `std` nor `core` nor `alloc` -- a user-defined iterator),
/// possibly wrapped in adapter types whose steps compose the
/// inner step, so an adapter over a guest iterator is itself
/// guest-stepped. A reference names the blanket impl, whose
/// step is the pointee's, so it is peeled first. Unlike
/// `body_served_iterator_ty`, whose recursion ranges over
/// every ADT argument (a hash iterator can sit in any
/// argument slot of the wrappers it appears under), the
/// recursion here ranges only over `iter` adapter arguments:
/// a guest type in any other slot -- the element type of a
/// `Vec` being collected into, say -- is stepped by the
/// modelled machine like any other element and must not
/// mark its container guest-stepped.
pub fn guest_stepped_iterator_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return guest_stepped_iterator_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, args))) = guarded_ty_kind(ty) else {
        return false;
    };
    let name = def.name();
    if !name.starts_with("std::") && !name.starts_with("core::") && !name.starts_with("alloc::") {
        return true;
    }
    if name.starts_with("std::iter::") || name.starts_with("core::iter::") {
        return args.0.iter().any(|arg| {
            matches!(arg, GenericArgKind::Type(inner) if guest_stepped_iterator_ty(inner))
        });
    }
    false
}

/// Whether this type is a core adapter whose `Iterator::next`
/// body steps the inner iterator through a function item and
/// whose state the modelled state machine steps end to end
/// over a guest inner iterator. `Chain`'s `next` passes
/// `Iterator::next` itself to the `and_then_or_clear` helper
/// as an `FnOnce` value instead of calling the inner `next`
/// directly, so a collected body for it cannot run end to
/// end -- the function item reaches the interpreter as a
/// value naming the plain trait path, and no runtime
/// dispatch serves a trait method held as a value. A demand
/// judgement must therefore not claim `Chain`'s `next` body
/// on the strength of a guest-stepped inner iterator: the
/// modelled state machine steps the `Chain` state directly,
/// composing the two sides' steps (a guest side through its
/// own collected body, via the machine's unclaimed-tag
/// fallback). (`Fuse` and `Flatten` share the function-item
/// source shape, but the machine has no end-to-end step for
/// them over a guest-stepped composition, so their claiming
/// is unchanged.) Judged on the head ADT, as the demand pass
/// consumes the candidate; a reference names the blanket
/// impl, whose step is the pointee's, so it is peeled first.
pub fn fn_def_stepped_adapter_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return fn_def_stepped_adapter_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    def.name().as_str() == "std::iter::Chain"
}

/// Whether this type is a core iterator whose `Iterator::next`
/// step the modelled state machine does not serve, so a
/// modelled consumer's drain must step its collected `next`
/// body through the machine's unclaimed-tag fallback, exactly
/// as for a guest-stepped iterator (see
/// `guest_stepped_iterator_ty`). The family is: `Peekable`,
/// whose state carries a slot no builtin-produced state has
/// (its peeked item); the closure-state sources (`FromFn`,
/// `Successors`, `OnceWith`), whose step is a call through the
/// closure only their own body performs; and the adapters with
/// no modelled step (`RepeatN`, `Fuse`, `Inspect`, `Cycle`,
/// `MapWhile`, `Scan`, `TakeWhile`), whose states are the
/// genuine structs their constructor bodies build and whose
/// steps compose an inner step with a counter, a flag or a
/// closure. The interpreter's `IntoIterator::into_iter` model
/// returns these types' values unchanged (the blanket
/// identity), so the collected body is the only faithful
/// execution of their steps. Judged on the head ADT, as the
/// demand pass consumes the candidate; a reference names the
/// blanket impl, whose step is the pointee's, so it is peeled
/// first.
pub fn body_stepped_iterator_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return body_stepped_iterator_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    matches!(
        def.name().as_str(),
        "std::iter::Peekable"
            | "std::iter::FromFn"
            | "std::iter::Successors"
            | "std::iter::OnceWith"
            | "std::iter::RepeatN"
            | "std::iter::Fuse"
            | "std::iter::Inspect"
            | "std::iter::Cycle"
            | "std::iter::MapWhile"
            | "std::iter::Scan"
            | "std::iter::TakeWhile"
    )
}

/// Whether this type is a hash-collection iterator (the
/// `hash_map` / `hash_set` view types or hashbrown's raw
/// iterators), judged by the ADT definition name.
fn hash_iterator_ty(ty: &Ty) -> bool {
    // The `&mut I` blanket `Iterator` impl names the reference
    // as its `Self` type.
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return hash_iterator_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    let name = def.name();
    name.starts_with("std::collections::hash_map::")
        || name.starts_with("std::collections::hash_set::")
        || name.starts_with("hashbrown::map::")
        || name.starts_with("hashbrown::set::")
        || name.starts_with("hashbrown::raw::RawIter")
        || name.starts_with("hashbrown::raw::RawIntoIter")
        || name.starts_with("hashbrown::raw::RawDrain")
        || name.starts_with("hashbrown::raw::RawExtractIf")
}

/// Whether this `IntoIterator` `Self` type is a hash
/// collection, or a reference to one, or a reference to a
/// hash-collection iterator (the `&mut I` blanket impl).
/// Whether this type is a `Vec`'s by-value iterator
/// (`alloc::vec::IntoIter`), judged by the ADT definition
/// name, as in `hash_collection_ty`.
fn vec_into_iter_ty(ty: &Ty) -> bool {
    matches!(
        guarded_ty_kind(ty),
        Some(TyKind::RigidTy(RigidTy::Adt(def, _)))
            if matches!(
                def.name().as_str(),
                "alloc::vec::IntoIter" | "std::vec::IntoIter"
            )
    )
}

fn hash_collection_ty(ty: &Ty) -> bool {
    if hash_iterator_ty(ty) {
        return true;
    }
    match guarded_ty_kind(ty) {
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => matches!(
            def.name().as_str(),
            "std::collections::HashMap" | "std::collections::HashSet"
        ),
        Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => {
            hash_collection_ty(&inner) || hash_iterator_ty(&inner)
        }
        _ => false,
    }
}

/// Whether this `IntoIterator` `Self` type is a B-tree
/// collection, or a reference to one: their `collect` /
/// `from_iter` instance bodies are plain collected code, as
/// with the hash collections (see `hash_collection_ty`).
fn btree_collection_ty(ty: &Ty) -> bool {
    match guarded_ty_kind(ty) {
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => matches!(
            def.name().as_str(),
            "std::collections::BTreeMap" | "std::collections::BTreeSet"
        ),
        Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => {
            btree_collection_ty(&inner)
        }
        _ => false,
    }
}

/// Whether this type is the B-tree sorted-build iterator
/// (`DedupSortedIter`), judged by the ADT definition name,
/// as in `hash_iterator_ty`. A reference is peeled before
/// judging (the `&mut I` blanket `Iterator` impl names the
/// reference as its `Self` type).
/// Whether this type is a borrowed B-tree iterator (the
/// `Iter` of `BTreeMap` / `BTreeSet`, the map's `Keys` /
/// `Values` projections, and the range iterators -- the
/// map's `Range` / `RangeMut` and the set's `Range`, which
/// wraps the map's), judged by the ADT definition name, as
/// in `btree_iterator_ty`. The `&mut I` / `&I` blanket
/// impls name the reference as their `Self` type, so a
/// reference is peeled before judging. Under a MIR sysroot
/// the family's claims are retired (see
/// `mir_std_retires_claim` in sparagmos-interp), so the
/// step and consumer instances are demanded like the
/// body-served iterators'; in every other configuration
/// the modelled state machine serves them and this
/// predicate is not consulted. The range constructors
/// were never claimed and their bodies are demanded as
/// ordinary generic call edges in every configuration;
/// what this predicate adds for them under the sysroot is
/// the step and consumer instances, which no model steps.
fn btree_borrowed_iter_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return btree_borrowed_iter_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    matches!(
        def.name().as_str(),
        "std::collections::btree_set::Iter"
            | "alloc::collections::btree_set::Iter"
            | "std::collections::btree_map::Iter"
            | "alloc::collections::btree_map::Iter"
            | "std::collections::btree_map::Keys"
            | "alloc::collections::btree_map::Keys"
            | "std::collections::btree_map::Values"
            | "alloc::collections::btree_map::Values"
            | "std::collections::btree_set::Range"
            | "alloc::collections::btree_set::Range"
            | "std::collections::btree_map::Range"
            | "alloc::collections::btree_map::Range"
            | "std::collections::btree_map::RangeMut"
            | "alloc::collections::btree_map::RangeMut"
    )
}

/// Whether this type's step bottoms out in a borrowed
/// B-tree iterator: the iterator itself, or an adapter
/// whose generic arguments recursively contain one,
/// judged exactly as `body_served_iterator_ty` judges the
/// hash and concrete-collection iterators. Under a MIR
/// sysroot such an adapter's own step instance is
/// demanded alongside the B-tree iterator's (see
/// `btree_borrowed_iter_ty`): the modelled state machine
/// composes an adapter's step out of the inner steps it
/// models, and the retired B-tree state is not one of
/// them.
fn btree_body_served_iter_ty(ty: &Ty) -> bool {
    if btree_borrowed_iter_ty(ty) {
        return true;
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(_, args))) = guarded_ty_kind(ty) else {
        return false;
    };
    args.0.iter().any(|arg| {
        matches!(arg, GenericArgKind::Type(inner)
            if btree_body_served_iter_ty(inner))
    })
}

/// Whether this type is the lossy UTF-8 chunk iterator
/// (`Utf8Chunks`), judged by the ADT definition name, as
/// in `btree_borrowed_iter_ty`. A reference is peeled
/// before judging (the `&mut I` / `&I` blanket impls name
/// the reference as their `Self` type). Under a MIR
/// sysroot the `String::from_utf8_lossy` claim is retired
/// (see `mir_std_retires_claim` in sparagmos-interp), so
/// the step and entry instances are demanded like the
/// body-served iterators'; in every other configuration
/// the claim serves the conversion and this predicate is
/// not consulted.
fn str_lossy_iter_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return str_lossy_iter_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    matches!(
        def.name().as_str(),
        "core::str::Utf8Chunks" | "std::str::Utf8Chunks"
    )
}

/// Whether this type's step bottoms out in the lossy
/// UTF-8 chunk iterator: the iterator itself, or an
/// adapter whose generic arguments recursively contain
/// one, judged exactly as `btree_body_served_iter_ty`
/// judges the borrowed B-tree iterators. Under a MIR
/// sysroot such an adapter's own step instance is
/// demanded alongside the chunk iterator's (see
/// `str_lossy_iter_ty`): the modelled state machine
/// composes an adapter's step out of the inner steps it
/// models, and the retired chunk state is not one of
/// them.
fn str_lossy_body_served_iter_ty(ty: &Ty) -> bool {
    if str_lossy_iter_ty(ty) {
        return true;
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(_, args))) = guarded_ty_kind(ty) else {
        return false;
    };
    args.0.iter().any(|arg| {
        matches!(arg, GenericArgKind::Type(inner)
            if str_lossy_body_served_iter_ty(inner))
    })
}

/// Whether this type is an enrolled source iterator (the
/// `slice::Iter` / `IterMut` pair and the `Windows` view,
/// `str::Chars` / `str::Bytes`, `iter::Empty`, and the
/// owned by-value iterator `array::IntoIter`), judged
/// by the ADT definition name, as in
/// `btree_borrowed_iter_ty`. A reference is peeled before
/// judging (the `&mut I` / `&I` blanket impls name the
/// reference as their `Self` type). Under a MIR sysroot
/// the family's constructor claims are retired (see
/// `mir_std_retires_claim` in sparagmos-interp), so the
/// step and consumer instances are demanded like the
/// body-served iterators'; in every other configuration
/// the modelled state machine serves them and this
/// predicate is not consulted. The `IterMut` constructor
/// was never claimed -- its body is demanded as an
/// ordinary call edge in every configuration -- so the
/// mutable iterator enrols through its step and consumer
/// instances alone.
fn enrolled_source_iter_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return enrolled_source_iter_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    matches!(
        def.name().as_str(),
        "std::array::IntoIter"
            | "core::array::IntoIter"
            | "std::slice::Iter"
            | "core::slice::Iter"
            | "std::slice::IterMut"
            | "core::slice::IterMut"
            | "std::slice::Windows"
            | "core::slice::Windows"
            | "std::iter::Empty"
            | "core::iter::Empty"
            | "std::str::Chars"
            | "core::str::Chars"
            | "std::str::Bytes"
            | "core::str::Bytes"
    )
}

/// Whether this type's step bottoms out in an enrolled
/// source iterator: the iterator itself, or an adapter
/// whose generic arguments recursively contain one,
/// judged exactly as `btree_body_served_iter_ty` judges
/// the borrowed B-tree iterators. Under a MIR sysroot
/// such an adapter's own step instance is demanded
/// alongside the source iterator's (see
/// `enrolled_source_iter_ty`): the modelled state machine
/// composes an adapter's step out of the inner steps it
/// models, and the enrolled source's real-layout state is
/// not one of them.
fn enrolled_source_body_served_iter_ty(ty: &Ty) -> bool {
    if enrolled_source_iter_ty(ty) {
        return true;
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(_, args))) = guarded_ty_kind(ty) else {
        return false;
    };
    args.0.iter().any(|arg| {
        matches!(arg, GenericArgKind::Type(inner)
            if enrolled_source_body_served_iter_ty(inner))
    })
}

/// Whether this type is one of the path component
/// iterators (the `Components` state `Path::components`
/// builds and the `Iter` projection over it), judged by
/// the ADT definition name,
/// as in `btree_borrowed_iter_ty`. A reference is peeled
/// before judging (the `&mut I` / `&I` blanket impls name
/// the reference as their `Self` type). Under a MIR
/// sysroot the `components` constructor's claim is retired
/// (see `mir_std_retires_claim` in sparagmos-interp), so
/// the step and consumer instances are demanded like the
/// body-served iterators'; in every other configuration
/// the modelled state machine serves them and this
/// predicate is not consulted.
fn path_components_iter_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return path_components_iter_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    matches!(
        def.name().as_str(),
        "std::path::Components" | "std::path::Iter"
    )
}

/// Whether this type's step bottoms out in a path
/// component iterator: the iterator itself, or an adapter
/// whose generic arguments recursively contain one,
/// judged exactly as `btree_body_served_iter_ty` judges
/// the borrowed B-tree iterators. Under a MIR sysroot
/// such an adapter's own step instance is demanded
/// alongside the component iterator's (see
/// `path_components_iter_ty`): the modelled state machine
/// composes an adapter's step out of the inner steps it
/// models, and the retired component state is not one of
/// them.
fn path_body_served_iter_ty(ty: &Ty) -> bool {
    if path_components_iter_ty(ty) {
        return true;
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(_, args))) = guarded_ty_kind(ty) else {
        return false;
    };
    args.0.iter().any(|arg| {
        matches!(arg, GenericArgKind::Type(inner)
            if path_body_served_iter_ty(inner))
    })
}

/// Whether this `IntoIterator` `Self` type is a reference
/// to a B-tree collection: the borrowed iteration entry
/// the retired constructors serve (see
/// `btree_borrowed_iter_ty`). An owned collection is a
/// different entry -- its by-value iterator state is the
/// modelled one in every configuration -- so only the
/// reference form is judged here.
fn btree_ref_container_ty(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(&inner) else {
        return false;
    };
    matches!(
        def.name().as_str(),
        "std::collections::BTreeMap"
            | "alloc::collections::BTreeMap"
            | "std::collections::BTreeSet"
            | "alloc::collections::BTreeSet"
    )
}

fn btree_iterator_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return btree_iterator_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    let name = def.name();
    name.starts_with("alloc::collections::btree::dedup_sorted_iter::DedupSortedIter")
        || name.starts_with("std::collections::btree::dedup_sorted_iter::DedupSortedIter")
}

/// Whether this type is one of the B-tree set-operation
/// iterators (`Difference` / `Intersection` /
/// `SymmetricDifference` / `Union`), judged by the ADT
/// definition name with a reference peeled, as in
/// `collection_iterator_ty`.
fn btree_set_op_iterator_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return btree_set_op_iterator_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    let name = def.name();
    [
        "std::collections::btree_set::Difference",
        "std::collections::btree_set::Intersection",
        "std::collections::btree_set::SymmetricDifference",
        "std::collections::btree_set::Union",
        "alloc::collections::btree::set::Difference",
        "alloc::collections::btree::set::Intersection",
        "alloc::collections::btree::set::SymmetricDifference",
        "alloc::collections::btree::set::Union",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

/// Whether this type is a concrete collection iterator
/// (the `LinkedList` / `VecDeque` / `BinaryHeap` iterator
/// forms and the B-tree set-operation iterators), judged
/// by the ADT definition name, as in `hash_iterator_ty`.
/// The `&mut I` / `&I` blanket `Iterator` impls name the
/// reference as their `Self` type, so a reference is
/// peeled before judging.
fn collection_iterator_ty(ty: &Ty) -> bool {
    if let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) {
        return collection_iterator_ty(&inner);
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    let name = def.name();
    [
        "std::collections::linked_list::Iter",
        "std::collections::linked_list::IntoIter",
        "alloc::collections::linked_list::Iter",
        "alloc::collections::linked_list::IntoIter",
        "std::collections::vec_deque::Iter",
        "std::collections::vec_deque::IntoIter",
        "alloc::collections::vec_deque::Iter",
        "alloc::collections::vec_deque::IntoIter",
        "std::collections::binary_heap::Iter",
        "std::collections::binary_heap::IntoIter",
        // The B-tree set-operation iterators: their steps
        // compose the inner set iterator's step and set
        // membership, which the modelled state machine does
        // not serve, so the collected body is the faithful
        // execution (its inner steps are modelled).
        "std::collections::btree_set::Difference",
        "std::collections::btree_set::Intersection",
        "std::collections::btree_set::SymmetricDifference",
        "std::collections::btree_set::Union",
        "alloc::collections::btree::set::Difference",
        "alloc::collections::btree::set::Intersection",
        "alloc::collections::btree::set::SymmetricDifference",
        "alloc::collections::btree::set::Union",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

/// Whether this `IntoIterator` `Self` type is a concrete
/// collection container (`LinkedList` / `VecDeque` /
/// `BinaryHeap`), or a reference to one, or a reference to
/// a concrete collection iterator (the `&mut I` blanket
/// impl) -- the shapes whose conversion builds a
/// real-layout iterator the builtin does not model, as
/// with `hash_collection_ty`.
fn collection_collection_ty(ty: &Ty) -> bool {
    if collection_iterator_ty(ty) {
        return true;
    }
    match guarded_ty_kind(ty) {
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => matches!(
            def.name().as_str(),
            "std::collections::LinkedList"
                | "alloc::collections::LinkedList"
                | "std::collections::VecDeque"
                | "alloc::collections::VecDeque"
                | "std::collections::BinaryHeap"
        ),
        Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => {
            collection_collection_ty(&inner) || collection_iterator_ty(&inner)
        }
        _ => false,
    }
}

/// Whether `canonical` (a builtin lookup name) is one of
/// `core::fmt::rt::Argument`'s value constructors — the functions
/// that pair a reference to the value being formatted with the
/// formatting function for its type. `from_usize` is not one: it
/// formats an argument index and stores no formatter function.
fn is_fmt_argument_constructor(canonical: &str) -> bool {
    canonical.starts_with("core::fmt::rt::Argument::new_")
}


/// Whether the `Default` builtin serves this `Self` type
/// structurally: the pure shapes of `default_value_for_tag`
/// (anything that is not an ADT -- primitives, references,
/// tuples, arrays -- recurses into element calls, which are
/// judged on their own instances) plus the ADT names the
/// builtin constructs directly.
fn default_self_served(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return true;
    };
    matches!(
        def.name().as_str(),
        "std::string::String"
            | "alloc::string::String"
            | "std::vec::Vec"
            | "alloc::vec::Vec"
            | "std::option::Option"
            | "core::option::Option"
            | "std::marker::PhantomData"
            | "core::marker::PhantomData"
            | "std::cell::Cell"
            | "core::cell::Cell"
            | "std::cell::RefCell"
            | "core::cell::RefCell"
            | "std::boxed::Box"
            | "alloc::boxed::Box"
            | "std::rc::Rc"
            | "alloc::rc::Rc"
            | "std::sync::Arc"
            | "alloc::sync::Arc"
            | "std::hash::RandomState"
    )
}

/// Whether the `AsRef::as_ref` builtin's view serves a
/// call with this `Self` type and target type: the Stable
/// MIR counterpart of `view_value_as` in sparagmos-interp,
/// judged structurally. Leading references are peeled
/// first (the blanket `&T` / `&mut T` impls forward to the
/// pointee's impl, and the builtin strips them the same
/// way). A `Self` type this judgement cannot see into (a
/// parameter, a projection, a `dyn` receiver) keeps the
/// builtin: no monomorphic instance could be resolved for
/// it here, and a `dyn` call dispatches through the vtable
/// demand instead.
fn as_ref_view_served(ty: &Ty, target: Option<&Ty>) -> bool {
    let mut self_ty = ty.clone();
    loop {
        match guarded_ty_kind(&self_ty) {
            Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => {
                self_ty = inner;
            }
            _ => break,
        }
    }
    // The identity view: any type viewed as itself.
    if target == Some(&self_ty) {
        return true;
    }
    match guarded_ty_kind(&self_ty) {
        Some(TyKind::RigidTy(RigidTy::Str)) => {
            as_ref_string_like_target(target)
        }
        Some(
            TyKind::RigidTy(RigidTy::Array(..))
            | TyKind::RigidTy(RigidTy::Slice(..)),
        ) => matches!(
            target.and_then(guarded_ty_kind),
            Some(
                TyKind::RigidTy(RigidTy::Array(..))
                    | TyKind::RigidTy(RigidTy::Slice(..))
            )
        ),
        Some(TyKind::RigidTy(RigidTy::Adt(def, args))) => {
            match def.name().as_str() {
                "std::string::String" | "alloc::string::String"
                | "std::ffi::OsString" | "std::ffi::OsStr"
                | "std::path::PathBuf" | "std::path::Path" => {
                    as_ref_string_like_target(target)
                }
                "std::vec::Vec" | "alloc::vec::Vec" => {
                    matches!(
                        target.and_then(guarded_ty_kind),
                        Some(
                            TyKind::RigidTy(RigidTy::Array(..))
                                | TyKind::RigidTy(RigidTy::Slice(..))
                        )
                    ) || target.is_some_and(vec_container_ty)
                }
                // The wrappers' views recurse into the
                // wrapped type (a `Box` whose target is the
                // wrapped type itself is the field view).
                "std::boxed::Box" => {
                    let inner = args.0.iter().find_map(|arg| match arg {
                        GenericArgKind::Type(t) => Some(t),
                        _ => None,
                    });
                    match inner {
                        Some(inner) => {
                            target == Some(inner)
                                || as_ref_view_served(inner, target)
                        }
                        None => true,
                    }
                }
                "std::rc::Rc" | "std::sync::Arc" => {
                    let inner = args.0.iter().find_map(|arg| match arg {
                        GenericArgKind::Type(t) => Some(t),
                        _ => None,
                    });
                    match inner {
                        Some(inner) => as_ref_view_served(inner, target),
                        None => true,
                    }
                }
                "std::borrow::Cow" => {
                    let inner = args.0.iter().rev().find_map(|arg| match arg {
                        GenericArgKind::Type(t) => Some(t),
                        _ => None,
                    });
                    match inner {
                        Some(inner) => as_ref_view_served(inner, target),
                        None => true,
                    }
                }
                _ => false,
            }
        }
        Some(
            TyKind::Param(..)
            | TyKind::Alias(..)
            | TyKind::RigidTy(RigidTy::Dynamic(..)),
        ) => true,
        _ => false,
    }
}

/// The target types a string-like receiver's `AsRef` view
/// serves (see `view_value_as`): its bytes, its text, and
/// the OS-string / path views of the same bytes. The
/// identity view is judged by the caller.
fn as_ref_string_like_target(target: Option<&Ty>) -> bool {
    match target.and_then(guarded_ty_kind) {
        Some(TyKind::RigidTy(RigidTy::Slice(elem))) => matches!(
            guarded_ty_kind(&elem),
            Some(TyKind::RigidTy(RigidTy::Uint(UintTy::U8)))
        ),
        Some(TyKind::RigidTy(RigidTy::Str)) => true,
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => matches!(
            def.name().as_str(),
            "std::ffi::OsStr" | "std::path::Path"
        ),
        _ => false,
    }
}

/// Whether the `AsMut::as_mut` builtin's view serves a
/// call with this `Self` type: the mutable counterpart of
/// `as_ref_view_served`, mirroring the mutable branch of
/// `as_ref_view` in sparagmos-interp -- the string-like
/// types, `Vec`, arrays and slices (the receiver place
/// itself is the viewed storage) and `Box` (its allocation
/// pointer). There is no identity arm: core has no
/// identity `AsMut` blanket impl.
fn as_mut_view_served(ty: &Ty) -> bool {
    let mut self_ty = ty.clone();
    loop {
        match guarded_ty_kind(&self_ty) {
            Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => {
                self_ty = inner;
            }
            _ => break,
        }
    }
    match guarded_ty_kind(&self_ty) {
        Some(TyKind::RigidTy(RigidTy::Str)) => true,
        Some(
            TyKind::RigidTy(RigidTy::Array(..))
            | TyKind::RigidTy(RigidTy::Slice(..)),
        ) => true,
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => matches!(
            def.name().as_str(),
            "std::string::String" | "alloc::string::String"
                | "std::ffi::OsString" | "std::ffi::OsStr"
                | "std::path::PathBuf" | "std::path::Path"
                | "std::vec::Vec" | "alloc::vec::Vec"
                | "std::boxed::Box"
        ),
        Some(
            TyKind::Param(..)
            | TyKind::Alias(..)
            | TyKind::RigidTy(RigidTy::Dynamic(..)),
        ) => true,
        _ => false,
    }
}

/// Whether the `Deref::deref` builtin serves a call with
/// this `Self` type: the Stable MIR counterpart of the
/// `Builtin::Deref` dispatch in sparagmos-interp, judged
/// structurally. The dispatch serves an enumerated list of
/// receiver shapes -- the string-like owning types, `Vec`,
/// `Cow`, the refcount handles, the cell and lock guards,
/// the one-field wrappers (`Pin`, `ManuallyDrop`,
/// `ThinBox`, `AssertUnwindSafe`), `SmallVec` -- plus
/// references themselves. A `Self` type this judgement
/// cannot see into (a parameter, a projection, a `dyn`
/// receiver) keeps the builtin, as in `as_ref_view_served`.
fn deref_self_served(ty: &Ty) -> bool {
    match guarded_ty_kind(ty) {
        Some(TyKind::RigidTy(RigidTy::Ref(..))) => true,
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => matches!(
            def.name().as_str(),
            "std::string::String" | "alloc::string::String"
                | "std::path::PathBuf"
                | "std::ffi::OsString"
                | "std::ffi::CString"
                | "std::borrow::Cow" | "alloc::borrow::Cow"
                | "std::vec::Vec" | "alloc::vec::Vec"
                | "smallvec::SmallVec"
                | "std::boxed::Box" | "alloc::boxed::Box"
                | "std::boxed::ThinBox" | "alloc::boxed::ThinBox"
                | "std::rc::Rc" | "alloc::rc::Rc"
                | "std::sync::Arc" | "alloc::sync::Arc"
                | "std::cell::Ref" | "core::cell::Ref"
                | "std::cell::RefMut" | "core::cell::RefMut"
                | "std::sync::MutexGuard"
                | "std::sync::RwLockReadGuard"
                | "std::sync::RwLockWriteGuard"
                | "std::sync::MappedMutexGuard"
                | "std::sync::MappedRwLockReadGuard"
                | "std::sync::MappedRwLockWriteGuard"
                | "std::sync::nonpoison::MappedMutexGuard"
                | "std::sync::nonpoison::MappedRwLockReadGuard"
                | "std::sync::nonpoison::MappedRwLockWriteGuard"
                | "std::pin::Pin" | "core::pin::Pin"
                | "std::mem::ManuallyDrop" | "core::mem::ManuallyDrop"
                | "std::panic::AssertUnwindSafe"
                | "core::panic::AssertUnwindSafe"
        ),
        Some(
            TyKind::Param(..)
            | TyKind::Alias(..)
            | TyKind::RigidTy(RigidTy::Dynamic(..)),
        ) => true,
        _ => false,
    }
}

/// Whether the `DerefMut::deref_mut` builtin serves a
/// call with this `Self` type: the mutable counterpart of
/// `deref_self_served`, mirroring the `Builtin::DerefMut`
/// dispatch in sparagmos-interp -- the same enumerated
/// shapes minus the read-only ones (`PathBuf`, `Cow`,
/// `Ref`, the read guards), which have no arm there.
fn deref_mut_self_served(ty: &Ty) -> bool {
    match guarded_ty_kind(ty) {
        Some(TyKind::RigidTy(RigidTy::Ref(..))) => true,
        Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => matches!(
            def.name().as_str(),
            "std::string::String" | "alloc::string::String"
                | "std::ffi::OsString"
                | "std::ffi::CString"
                | "std::vec::Vec" | "alloc::vec::Vec"
                | "smallvec::SmallVec"
                | "std::boxed::Box" | "alloc::boxed::Box"
                | "std::boxed::ThinBox" | "alloc::boxed::ThinBox"
                | "std::rc::Rc" | "alloc::rc::Rc"
                | "std::sync::Arc" | "alloc::sync::Arc"
                | "std::cell::RefMut" | "core::cell::RefMut"
                | "std::sync::MutexGuard"
                | "std::sync::RwLockWriteGuard"
                | "std::sync::MappedMutexGuard"
                | "std::sync::MappedRwLockWriteGuard"
                | "std::sync::nonpoison::MappedMutexGuard"
                | "std::sync::nonpoison::MappedRwLockWriteGuard"
                | "std::pin::Pin" | "core::pin::Pin"
                | "std::mem::ManuallyDrop" | "core::mem::ManuallyDrop"
                | "std::panic::AssertUnwindSafe"
                | "core::panic::AssertUnwindSafe"
        ),
        Some(
            TyKind::Param(..)
            | TyKind::Alias(..)
            | TyKind::RigidTy(RigidTy::Dynamic(..)),
        ) => true,
        _ => false,
    }
}

/// Whether `ty` is an ADT from outside the standard library
/// (a crate's own iterator wrapper, a support crate's type):
/// no builtin models its iteration step, so the real body is
/// the only route.
/// Whether `ty` is a `Peekable` iterator (references
/// peeled): see the `Iterator::next` arm of
/// `consumer_instance_needs_body`.
fn peekable_ty(ty: &Ty) -> bool {
    let mut peeled = ty.clone();
    loop {
        match guarded_ty_kind(&peeled) {
            Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => peeled = inner,
            Some(TyKind::RigidTy(RigidTy::Adt(def, _))) => {
                return def.name() == "std::iter::Peekable";
            }
            _ => return false,
        }
    }
}

/// Whether this `IntoIterator` `Self` type is a by-value
/// array: the owned `array::IntoIter` construction, whose
/// real body builds the iterator's real field layout (the
/// element array plus the alive range) under a MIR
/// sysroot, as the `Vec` by-value instance does for
/// `vec::IntoIter` (see `enrolled_source_iter_ty`).
fn array_container_ty(ty: &Ty) -> bool {
    matches!(
        guarded_ty_kind(ty),
        Some(TyKind::RigidTy(RigidTy::Array(..)))
    )
}

/// Whether `ty` is a `Vec` (references not peeled): the
/// by-value `IntoIterator` instance whose real body builds
/// the iterator's real field layout.
fn vec_container_ty(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    matches!(def.name().as_str(), "std::vec::Vec" | "alloc::vec::Vec")
}

/// Whether this `IntoIterator` `Self` type is a reference
/// to a `Vec`: the borrowed iteration entry (`for x in
/// &vec` / `&mut vec`), whose impl body delegates to the
/// enrolled `iter` / `iter_mut` constructors. Without the
/// body the conversion serves the builtin's modelled
/// `slice::Iter` state, which the enrolled (body-served)
/// step machinery then reads as the real layout -- the
/// two denominations never meet, and the step's
/// emptiness comparison never fires.
fn vec_ref_container_ty(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    vec_container_ty(&inner)
}

fn foreign_adt_ty(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    let name = def.name();
    !name.starts_with("std::") && !name.starts_with("alloc::") && !name.starts_with("core::")
}

/// Whether `ty` is one of the `str` pattern iterators
/// (`Split`, `Matches`, `Lines`, ...) whose `IntoIterator`
/// identity the builtin does not serve: the blanket body is
/// collected for them instead. `Chars` / `Bytes` are served
/// by the builtin and stay excluded.
fn str_iter_ty(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    let name = def.name();
    if !name.contains("::str::") {
        return false;
    }
    matches!(
        name.rsplit("::").next(),
        Some(
            "Split"
                | "RSplit"
                | "SplitTerminator"
                | "RSplitTerminator"
                | "SplitN"
                | "RSplitN"
                | "SplitInclusive"
                | "RSplitInclusive"
                | "Matches"
                | "MatchIndices"
                | "CharIndices"
                | "Lines"
                | "SplitWhitespace"
                | "SplitAsciiWhitespace"
                | "EncodeUtf16"
        )
    )
}

/// Whether `ty` is one of the `str` split iterators over a
/// `char` pattern (`Split`, `RSplit`, `SplitTerminator`,
/// `RSplitTerminator`, `SplitInclusive`): the interpreter's
/// builtin replays both steps of this family for char
/// patterns (`str_split_step` in sparagmos-interp), so their
/// `next` instances stay builtin-served and out of
/// `str_iter_ty`'s body demand. Collecting the real body
/// replaces the replay with an execution that dies inside
/// `core::slice::memchr::memrchr_aligned`, which has no
/// converted body. Non-char patterns keep the collected
/// body: the replay rejects non-char searcher shapes.
fn str_split_char_ty(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, args))) = guarded_ty_kind(ty) else {
        return false;
    };
    let name = def.name();
    if !name.contains("::str::") {
        return false;
    }
    if !matches!(
        name.rsplit("::").next(),
        Some(
            "Split"
                | "RSplit"
                | "SplitTerminator"
                | "RSplitTerminator"
                | "SplitInclusive"
        )
    ) {
        return false;
    }
    // The pattern is the ADT's type argument (after the
    // haystack lifetime); the replay serves exactly `char`.
    let pattern = args.0.iter().find_map(|arg| match arg {
        GenericArgKind::Type(ty) => Some(ty),
        _ => None,
    });
    matches!(
        pattern,
        Some(ty) if matches!(guarded_ty_kind(ty), Some(TyKind::RigidTy(RigidTy::Char)))
    )
}

/// Whether this `IntoIterator` `Self` type is a `Drain`-class
/// iterator: its `into_iter` is the identity over a state the
/// builtin sequence models do not produce, so the instance
/// body is the faithful execution.
fn drain_ty(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    def.name().rsplit("::").next() == Some("Drain")
}

/// The Stable MIR counterpart of the interpreter's modelled
/// `next` shapes (see `iterator_next_modelled` in
/// sparagmos-interp): ranges, the `[items, index]` iterators,
/// `Empty`, and the mpsc channel iterators, judged by the
/// iterator type's ADT name.
fn iterator_self_modelled(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    matches!(
        def.name().as_str(),
        "std::ops::Range"
            | "std::ops::RangeInclusive"
            | "std::slice::Iter"
            | "std::collections::btree_set::Iter"
            | "alloc::collections::btree_set::Iter"
            | "std::collections::btree_map::Iter"
            | "alloc::collections::btree_map::Iter"
            | "std::collections::btree_map::Keys"
            | "alloc::collections::btree_map::Keys"
            | "std::collections::btree_map::Values"
            | "alloc::collections::btree_map::Values"
            | "std::collections::btree_set::IntoIter"
            | "alloc::collections::btree_set::IntoIter"
            | "std::collections::btree_map::IntoIter"
            | "alloc::collections::btree_map::IntoIter"
            | "std::vec::IntoIter"
            | "alloc::vec::IntoIter"
            | "std::env::Args"
            | "std::env::ArgsOs"
            | "std::array::IntoIter"
            | "std::iter::Empty"
            | "std::sync::mpsc::Iter"
            | "std::sync::mpsc::IntoIter"
            | "std::str::Chars"
            | "core::str::Chars"
            | "std::str::Bytes"
            | "core::str::Bytes"
    )
}

/// Whether this type is a slice-state iterator whose
/// `ExactSizeIterator::len` the interpreter's builtin
/// serves (see `iterator_len_modelled` in
/// sparagmos-interp): the `slice::Iter` / `IterMut` pair
/// and the B-tree iterators sharing their state layout.
fn slice_iter_len_modelled(ty: &Ty) -> bool {
    let Some(TyKind::RigidTy(RigidTy::Adt(def, _))) = guarded_ty_kind(ty) else {
        return false;
    };
    matches!(
        def.name().as_str(),
        "std::slice::Iter"
            | "std::slice::IterMut"
            | "std::collections::btree_set::Iter"
            | "alloc::collections::btree_set::Iter"
            | "std::collections::btree_map::Iter"
            | "alloc::collections::btree_map::Iter"
            | "std::collections::btree_map::Keys"
            | "alloc::collections::btree_map::Keys"
            | "std::collections::btree_map::Values"
            | "alloc::collections::btree_map::Values"
    )
}

/// The Stable MIR counterpart of the interpreter's modelled
/// `next_back` shapes (see `iterator_next_back_modelled` in
/// sparagmos-interp): the leaf iterators whose states the
/// builtin's back step transitions directly. Adapter types
/// (`Rev`, `Enumerate`, `Map`, ...) are deliberately absent:
/// their bodies compose the modelled steps and stay the
/// primary execution.
fn iterator_back_modelled(ty: &Ty) -> bool {
    let TyKind::RigidTy(RigidTy::Adt(def, args)) = ty.kind() else {
        return false;
    };
    match def.name().as_str() {
        "std::ops::Range"
        | "std::ops::RangeInclusive"
        | "std::slice::Iter"
        | "std::slice::IterMut"
        | "std::collections::btree_set::Iter"
        | "alloc::collections::btree_set::Iter"
        | "std::collections::btree_map::Iter"
        | "alloc::collections::btree_map::Iter"
        | "std::collections::btree_map::Keys"
        | "alloc::collections::btree_map::Keys"
        | "std::collections::btree_map::Values"
        | "alloc::collections::btree_map::Values"
        | "std::collections::btree_set::IntoIter"
        | "alloc::collections::btree_set::IntoIter"
        | "std::collections::btree_map::IntoIter"
        | "alloc::collections::btree_map::IntoIter"
        | "std::vec::IntoIter"
        | "alloc::vec::IntoIter"
        | "std::array::IntoIter"
        | "std::boxed::BoxedArrayIntoIter"
        | "std::option::IntoIter"
        | "std::result::IntoIter"
        | "std::option::Iter"
        | "std::option::IterMut"
        | "std::iter::Empty"
        | "std::iter::Once"
        | "std::env::Args"
        | "std::env::ArgsOs"
        | "std::str::Chars"
        | "core::str::Chars"
        | "std::str::Bytes"
        | "core::str::Bytes"
        | "std::str::Split"
        | "core::str::Split"
        | "std::str::RSplit"
        | "core::str::RSplit"
        | "std::str::SplitTerminator"
        | "core::str::SplitTerminator"
        | "std::str::RSplitTerminator"
        | "core::str::RSplitTerminator"
        | "std::str::SplitInclusive"
        | "core::str::SplitInclusive"
        | "std::string::Drain"
        | "alloc::string::Drain" => true,
        // A `Rev`'s back step is its inner iterator's front
        // step, so it is modelled exactly when the inner
        // iterator's `next` is.
        "std::iter::Rev" => first_type_arg(&args).is_some_and(iterator_self_modelled),
        // These adapters' back steps compose the inner back
        // step, so they are modelled exactly when it is. (An
        // `Enumerate` body would also work when collected, but
        // it computes the index through the inner iterator's
        // `len` body, which for a pointer-pair state such as
        // `slice::Iter`'s is not executable; the builtin
        // computes it from the modelled size hint instead.)
        "std::iter::Enumerate" | "std::iter::Copied" | "std::iter::Cloned" | "std::iter::Map" | "std::iter::Filter" | "std::iter::FilterMap" => {
            first_type_arg(&args).is_some_and(iterator_back_modelled)
        }
        // A `Zip`'s back step composes the two sides' back
        // steps, so it is modelled exactly when both sides'
        // are.
        "std::iter::Zip" => {
            let mut type_args = args.0.iter().filter_map(|arg| match arg {
                GenericArgKind::Type(ty) => Some(ty),
                _ => None,
            });
            match (type_args.next(), type_args.next()) {
                (Some(a), Some(b)) => {
                    iterator_back_modelled(a) && iterator_back_modelled(b)
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// The first type among a set of generic arguments.
fn first_type_arg(args: &GenericArgs) -> Option<&Ty> {
    args.0.iter().find_map(|arg| match arg {
        GenericArgKind::Type(ty) => Some(ty),
        _ => None,
    })
}

/// The closure types among one set of generic arguments.
pub fn closures_in_args(args: &GenericArgs) -> Vec<(ClosureDef, GenericArgs)> {
    let mut out = Vec::new();
    let mut seen = sparagmos_mir::FastSet::default();
    walk_closure_args(args, &mut out, &mut seen);
    out
}

pub fn closure_targets(body: &mir::Body) -> Vec<(ClosureDef, GenericArgs)> {
    let locals = body.locals();
    let mut out = Vec::new();
    let mut seen = sparagmos_mir::FastSet::default();
    for decl in locals {
        walk_closure_ty(&decl.ty, &mut out, &mut seen);
    }
    let mut operand_ty = |op: &Operand,
                          out: &mut Vec<(ClosureDef, GenericArgs)>,
                          seen: &mut sparagmos_mir::FastSet<Ty>| {
        if let Ok(ty) = op.ty(&locals) {
            walk_closure_ty(&ty, out, seen);
        }
    };
    for bb in &body.blocks {
        for stmt in &bb.statements {
            let StatementKind::Assign(_, rvalue) = &stmt.kind else {
                continue;
            };
            match rvalue {
                Rvalue::Aggregate(AggregateKind::Closure(def, args), ops) => {
                    out.push((*def, args.clone()));
                    walk_closure_args(args, &mut out, &mut seen);
                    for op in ops {
                        operand_ty(op, &mut out, &mut seen);
                    }
                }
                Rvalue::Aggregate(AggregateKind::CoroutineClosure(def, args), ops) => {
                    // An async closure's value is created here, and
                    // the aggregate is the one place that carries
                    // its definition and arguments: the closure's
                    // *type* cannot be asked for them (the bridge
                    // leaves coroutine-closure type conversion
                    // unimplemented). The demand is recorded under
                    // the same `ClosureDef` key the closure
                    // collection resolves, since an async closure
                    // is instantiated through the closure machinery
                    // like any other closure.
                    out.push((ClosureDef(def.def_id()), args.clone()));
                    walk_closure_args(args, &mut out, &mut seen);
                    for op in ops {
                        operand_ty(op, &mut out, &mut seen);
                    }
                }
                Rvalue::Aggregate(_, ops) => {
                    for op in ops {
                        operand_ty(op, &mut out, &mut seen);
                    }
                }
                Rvalue::Use(op, _)
                | Rvalue::Repeat(op, _)
                | Rvalue::UnaryOp(_, op) => operand_ty(op, &mut out, &mut seen),
                Rvalue::Cast(_, op, ty) => {
                    operand_ty(op, &mut out, &mut seen);
                    walk_closure_ty(ty, &mut out, &mut seen);
                }
                Rvalue::BinaryOp(_, a, b) | Rvalue::CheckedBinaryOp(_, a, b) => {
                    operand_ty(a, &mut out, &mut seen);
                    operand_ty(b, &mut out, &mut seen);
                }
                _ => {}
            }
        }
        match &bb.terminator.kind {
            TerminatorKind::Call { func, args, .. } => {
                operand_ty(func, &mut out, &mut seen);
                for op in args {
                    operand_ty(op, &mut out, &mut seen);
                }
            }
            TerminatorKind::Assert { cond, .. } => operand_ty(cond, &mut out, &mut seen),
            TerminatorKind::SwitchInt { discr, .. } => {
                operand_ty(discr, &mut out, &mut seen)
            }
            _ => {}
        }
    }
    out
}

/// The coroutine types one Stable MIR body mentions: every
/// `Coroutine(def, args)` type reachable from the body's local
/// declarations, its operands' types, and its coroutine aggregate
/// rvalues, walking nested types. This is the coroutine counterpart
/// of [`closure_targets`]: a coroutine (an `async` block, an
/// `async fn`'s future, a `gen` block) is created by an
/// `AggregateKind::Coroutine` rvalue in the enclosing body and held
/// in locals of coroutine type, but it is neither a call target nor
/// a closure, so neither the instance demand nor the closure demand
/// ever sees it — without this scan a demanded coroutine stays
/// unconverted however concrete its context is. The arguments are
/// the body's own substitution applied, as in [`closure_targets`].
pub fn coroutine_targets(body: &mir::Body) -> Vec<(rustc_public::ty::CoroutineDef, GenericArgs)> {
    fn walk_args(
        args: &GenericArgs,
        out: &mut Vec<(rustc_public::ty::CoroutineDef, GenericArgs)>,
        seen: &mut sparagmos_mir::FastSet<Ty>,
    ) {
        for arg in &args.0 {
            match arg {
                GenericArgKind::Type(ty) => walk_ty(ty, out, seen),
                GenericArgKind::Const(konst) => match konst.kind() {
                    rustc_public::ty::TyConstKind::Unevaluated(_, inner) => {
                        walk_args(&inner, out, seen)
                    }
                    rustc_public::ty::TyConstKind::Value(ty, _)
                    | rustc_public::ty::TyConstKind::ZSTValue(ty) => walk_ty(&ty, out, seen),
                    _ => {}
                },
                GenericArgKind::Lifetime(_) => {}
            }
        }
    }

    fn walk_ty(
        ty: &Ty,
        out: &mut Vec<(rustc_public::ty::CoroutineDef, GenericArgs)>,
        seen: &mut sparagmos_mir::FastSet<Ty>,
    ) {
        // Walked by identity, not by occurrence, like
        // `walk_closure_ty`: the result is a set of mentions,
        // and occurrence-walking a shared type tree whose
        // expansion doubles per nesting level is exponential.
        if !seen.insert(*ty) {
            return;
        }
        // A type passing through a coroutine-closure type
        // cannot be asked its kind (see `guarded_ty_kind`);
        // nothing can be extracted from it here either.
        let Some(kind) = guarded_ty_kind(ty) else {
            return;
        };
        match kind {
            TyKind::RigidTy(RigidTy::Coroutine(def, args)) => {
                out.push((def, args.clone()));
                walk_args(&args, out, seen);
            }
            TyKind::RigidTy(RigidTy::Ref(_, inner, _))
            | TyKind::RigidTy(RigidTy::RawPtr(inner, _))
            | TyKind::RigidTy(RigidTy::Slice(inner)) => walk_ty(&inner, out, seen),
            TyKind::RigidTy(RigidTy::Array(inner, _)) => walk_ty(&inner, out, seen),
            TyKind::RigidTy(RigidTy::Pat(inner, _)) => walk_ty(&inner, out, seen),
            TyKind::RigidTy(RigidTy::Tuple(elems)) => {
                for elem in &elems {
                    walk_ty(elem, out, seen);
                }
            }
            TyKind::RigidTy(RigidTy::FnPtr(sig)) => {
                for t in &sig.value.inputs_and_output {
                    walk_ty(t, out, seen);
                }
            }
            TyKind::RigidTy(RigidTy::Adt(_, args))
            | TyKind::RigidTy(RigidTy::FnDef(_, args))
            | TyKind::RigidTy(RigidTy::Closure(_, args))
            | TyKind::RigidTy(RigidTy::CoroutineClosure(_, args))
            | TyKind::RigidTy(RigidTy::CoroutineWitness(_, args)) => {
                walk_args(&args, out, seen)
            }
            TyKind::RigidTy(RigidTy::Dynamic(bounds, _)) => {
                for bound in &bounds {
                    match &bound.value {
                        rustc_public::ty::ExistentialPredicate::Trait(t) => {
                            walk_args(&t.generic_args, out, seen)
                        }
                        rustc_public::ty::ExistentialPredicate::Projection(p) => {
                            walk_args(&p.generic_args, out, seen)
                        }
                        rustc_public::ty::ExistentialPredicate::AutoTrait(_) => {}
                    }
                }
            }
            TyKind::Alias(_, alias) => walk_args(&alias.args, out, seen),
            _ => {}
        }
    }

    let locals = body.locals();
    let mut out = Vec::new();
    let mut seen = sparagmos_mir::FastSet::default();
    for decl in locals {
        walk_ty(&decl.ty, &mut out, &mut seen);
    }
    let mut operand_ty = |op: &Operand,
                          out: &mut Vec<(rustc_public::ty::CoroutineDef, GenericArgs)>,
                          seen: &mut sparagmos_mir::FastSet<Ty>| {
        if let Ok(ty) = op.ty(&locals) {
            walk_ty(&ty, out, seen);
        }
    };
    for bb in &body.blocks {
        for stmt in &bb.statements {
            let StatementKind::Assign(_, rvalue) = &stmt.kind else {
                continue;
            };
            match rvalue {
                Rvalue::Aggregate(AggregateKind::Coroutine(def, args), ops) => {
                    out.push((*def, args.clone()));
                    walk_args(args, &mut out, &mut seen);
                    for op in ops {
                        operand_ty(op, &mut out, &mut seen);
                    }
                }
                Rvalue::Aggregate(_, ops) => {
                    for op in ops {
                        operand_ty(op, &mut out, &mut seen);
                    }
                }
                Rvalue::Use(op, _) | Rvalue::Repeat(op, _) | Rvalue::UnaryOp(_, op) => {
                    operand_ty(op, &mut out, &mut seen)
                }
                Rvalue::Cast(_, op, ty) => {
                    operand_ty(op, &mut out, &mut seen);
                    walk_ty(ty, &mut out, &mut seen);
                }
                Rvalue::BinaryOp(_, a, b) | Rvalue::CheckedBinaryOp(_, a, b) => {
                    operand_ty(a, &mut out, &mut seen);
                    operand_ty(b, &mut out, &mut seen);
                }
                _ => {}
            }
        }
        match &bb.terminator.kind {
            TerminatorKind::Call { func, args, .. } => {
                operand_ty(func, &mut out, &mut seen);
                for op in args {
                    operand_ty(op, &mut out, &mut seen);
                }
            }
            TerminatorKind::Assert { cond, .. } => operand_ty(cond, &mut out, &mut seen),
            TerminatorKind::SwitchInt { discr, .. } => {
                operand_ty(discr, &mut out, &mut seen)
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pop_all<B>(frontier: &mut Frontier<B>) -> Vec<B> {
        let mut out = Vec::new();
        while let Some((_, body)) = frontier.pop() {
            out.push(body);
        }
        out
    }

    #[test]
    fn fifo_frontier_pops_in_push_order() {
        let mut frontier = Frontier::new(CollectionOrder::Fifo);
        frontier.push(0, Demand::Call, "entry");
        frontier.push(1, Demand::Value, "other");
        frontier.push(0, Demand::Value, "third");
        assert_eq!(pop_all(&mut frontier), vec!["entry", "other", "third"]);
    }

    #[test]
    fn execution_first_frontier_orders_by_distance_then_demand() {
        let mut frontier = Frontier::new(CollectionOrder::ExecutionFirst);
        frontier.push(1, Demand::Call, "seed");
        frontier.push(0, Demand::Call, "entry");
        frontier.push(1, Demand::Value, "value-of-seed");
        frontier.push(2, Demand::Call, "deep-call");
        frontier.push(1, Demand::Call, "call-of-entry");
        assert_eq!(
            pop_all(&mut frontier),
            vec![
                "entry",
                "seed",
                "call-of-entry",
                "value-of-seed",
                "deep-call"
            ]
        );
    }

    #[test]
    fn execution_first_frontier_is_stable_for_equal_keys() {
        let mut frontier = Frontier::new(CollectionOrder::ExecutionFirst);
        frontier.push(1, Demand::Call, "first");
        frontier.push(1, Demand::Call, "second");
        frontier.push(1, Demand::Call, "third");
        assert_eq!(pop_all(&mut frontier), vec!["first", "second", "third"]);
    }
}
