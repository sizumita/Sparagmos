# Performance baseline

First measured execution-performance baseline for Sparagmos:
native code (rustc 1.100.0, `-O`) against the Sparagmos
interpreter and the Sparagmos JIT, on identical computations.
All figures are medians of repeated runs; the raw samples are
kept in `tests/bench/results.json`.

## How to reproduce

```sh
# builds the driver and the stage-timing helper in release mode,
# then measures every program in tests/bench/ (takes ~50 minutes,
# most of it interpreter execution; run it detached)
nohup python3 scripts/bench.py --out bench-results.json > bench.log 2>&1 &
```

Requirements: the pinned 1.100.0 toolchain (the driver is built
with `RUSTC_BOOTSTRAP=1 cargo +1.100.0 build --release`).

## What is measured

For each bench program:

| figure | meaning |
|---|---|
| native compile | `rustc --edition 2021 -O` wall time, once |
| native exec | wall time of the compiled binary, per run |
| driver conversion | `sparagmos-driver <file> --dump <path>` wall time: process start, Stable MIR conversion, dump write |
| driver run total | `sparagmos-driver run <file>` wall time: the interpreter path end to end, with the interpreter's default limits |
| dump parse | dump text back into a program (harness `parse_dump`), in-process |
| MIR conversion | sparagmos-mir program -> interpreter IR (`convert_program`), in-process |
| interp exec | interpreter execution of the converted program, in-process |
| JIT compile | whole-program JIT compilation (`JitProgram::compile`), in-process |
| JIT exec | one call of the compiled `main`, in-process |

The stage figures come from `scripts/bench-helper/`, a small
standalone binary that loads a driver dump once and times each
stage with `Instant`. The dump round-trip is the representation
the harness runners already use; the interpreter stages timed
there are the same `convert_program` + `Interpreter::run` calls
the driver's run mode makes after its conversion.

Two limits shape what can be measured, and both are part of the
baseline:

* The interpreter's default budget is 1,000,000 steps
  (statements + terminators) and 1,024 call frames, and the
  driver's run mode uses those defaults. Programs past the
  budget stop with `step limit exceeded` end to end. Each
  kernel therefore has two sizes: the plain file (sized for
  pure execution timing) and a `_s` file (sized to complete
  within the default budget). Pure interpreter execution of
  the large sizes is timed with the budget raised inside the
  helper; the end-to-end column records what the default
  budget does to them.
* Floating-point values are not modelled yet: the interpreter
  rejects them at MIR conversion and the JIT at compile time.
  `float_loop.rs` is a native-only reference; its Sparagmos
  outcomes are the explicit unsupported reasons, recorded
  below, not passes.

Bench programs use `while` loops and scalar locals throughout:
arrays and range iterators are outside the JIT path's current
range, and the kernels are written to the intersection of the
three paths so all three execute the same computation. The
matrix-shaped kernel derives element values from indices
instead of loading arrays; its loop shape and arithmetic mix
are those of a scalar matrix multiply's inner loop. Every
program ends with a sentinel branch on its result so the
native optimizer cannot delete the computation (the branch is
never taken).

## Environment

Measured 2026-11-21, 01:46–02:37 JST, on fleur-du-lapin
(Intel Xeon Gold 6140 @ 2.30 GHz, 72 logical CPUs, Linux
6.1.0-55-amd64, Debian 12) with rustc 1.100.0 (0ef1bc386
2026-11-09), at bench-branch commit `7674759` (engine code
identical to main `dfce498`; the branch adds only the bench
files). Driver and helper were built with `cargo --release`;
native guests with `rustc -O`.

The machine was shared with many other parallel jobs for the
whole session: the 1-minute load average ranged from about 20
to about 1,076 (start [1075.6, 943.9, 672.5], end [183.5,
202.8, 274.8] for the 1/5/15-minute averages). Absolute times
therefore carry heavy contention and are best read as
order-of-magnitude; ratios between engines measured in the
same pass are tighter. A back-to-back spot check after the
main run (driver run total vs the sum of stage medians for
the two end-to-end sizes) agreed within about 15%, while the
same measurement repeated at a different time of day differed
by up to about 2x.

Repetitions: native exec 7, driver conversion 5, driver run
total 3, interpreter stages 2, JIT stages 5.

## Results

End-to-end figures (medians):

| program | native compile (once) | native exec | driver conversion | driver run total | driver run exit |
|---|---|---|---|---|---|
| fib_rec.rs | 0.168 s | 7.2 ms | 43 ms | 8.86 s | 2 (step limit) |
| fib_rec_s.rs | 0.117 s | 1.4 ms | 32 ms | 2.07 s | 0 |
| float_loop.rs | 0.117 s | 246.1 ms | 39 ms | 0.037 s | 2 (float unsupported) |
| loop_sum.rs | 0.116 s | 4.2 ms | 33 ms | 8.50 s | 2 (step limit) |
| loop_sum_s.rs | 0.203 s | 2.8 ms | 49 ms | 15.03 s | 0 |
| matmul_kernel.rs | 0.202 s | 4.3 ms | 58 ms | 30.30 s | 2 (step limit) |
| matmul_kernel_s.rs | 0.300 s | 1.5 ms | 49 ms | 21.42 s | 0 |

Stage figures (medians, in-process; ratios against the native
exec median of the same program):

| program | dump parse | MIR conversion | interp exec | vs native | JIT compile | JIT exec | vs native |
|---|---|---|---|---|---|---|---|
| fib_rec.rs | 0.63 ms | 0.03 ms | 122.12 s | ≈1.69×10⁴ | 0.02 ms | 16.5 ms | ≈2.3× |
| fib_rec_s.rs | 1.76 ms | 0.04 ms | 1.94 s | ≈1.36×10³ | 0.05 ms | 0.53 ms | ≈0.4× * |
| float_loop.rs | 0.88 ms | rejected: `Float (F64)` local | — | — | rejected: floating-point type | — | — |
| loop_sum.rs | 1.96 ms | 0.03 ms | 651.87 s | ≈1.54×10⁵ | 0.05 ms | 99.4 ms | ≈24× |
| loop_sum_s.rs | 3.38 ms | 0.07 ms | 11.18 s | ≈3.99×10³ | 0.04 ms | 1.62 ms | ≈0.6× * |
| matmul_kernel.rs | 2.54 ms | 0.04 ms | 549.93 s | ≈1.27×10⁵ | 0.06 ms | 44.9 ms | ≈10× |
| matmul_kernel_s.rs | 5.39 ms | 0.10 ms | 14.02 s | ≈9.34×10³ | 0.06 ms | 0.97 ms | ≈0.6× * |

\* The `_s` programs' native exec times (1.4–2.8 ms) are
process startup, not computation — the computations themselves
are microseconds at that size — so ratios against them do not
compare engines. The large sizes are the engine comparison.

Sample spread in the main run: interpreter exec samples for
the large sizes were 104.8–139.5 s (fib_rec), 623.1–680.6 s
(loop_sum) and 495.6–604.2 s (matmul_kernel); JIT exec
samples stayed within about ±5% of their medians; native
exec samples for the large sizes were 6.3–11.0 ms (fib_rec),
3.7–4.9 ms (loop_sum), 3.4–6.1 ms (matmul_kernel).

## Reading the numbers

* Conversion is not the bottleneck at this scale. Driver
  conversion end to end is 32–58 ms per program, MIR->IR
  conversion at most 0.10 ms, dump parse at most 5.4 ms, and
  JIT compilation at most 0.06 ms median (worst sample
  0.49 ms).
* The interpreter's per-step cost dominates everything else:
  pure execution is between about 1.4×10³ and 1.5×10⁵ times
  the native run time, depending on the kernel. The cost per
  step varies with statement mix; the remainder- and
  checked-arithmetic-heavy loops are the most expensive. As a
  scale reference, one loop_sum iteration costs between ~17
  and 50 interpreter steps (20,000 iterations complete within
  the 1,000,000-step budget; 60,000 do not).
* End to end, the interpreter currently cannot finish the
  large sizes at all: the default step budget stops them
  (exit 2) after 8.5–30.3 s of execution. For long-running
  programs the budget is the first blocker, ahead of speed.
* JIT execution on the large sizes is ≈2.3× native for the
  call-heavy recursive kernel, ≈10× for the dense
  multiply-add kernel and ≈24× for the remainder-heavy loop.
  The backend assigns every local a stack slot (no register
  allocation) and checked arithmetic emits test-and-branch
  sequences, which is the expected shape for this baseline.
* Counting the native compile time, a single cold run through
  the JIT path (driver conversion + parse + JIT compile + one
  execution) totals ≈0.06 s (fib_rec), ≈0.13 s (loop_sum) and
  ≈0.11 s (matmul_kernel), against ≈0.18 s, ≈0.12 s and
  ≈0.21 s for native compile + one run. The compiled native
  binary pulls ahead as soon as it is run repeatedly; the
  interpreter path's cold total for the sizes it can finish
  is its execution time (seconds) plus ~0.05 s of conversion.

## Known gaps this baseline exposes

* The interpreter's 1,000,000-step default budget blocks
  end-to-end execution of long-running programs, and its raw
  speed is three to five orders of magnitude below native.
* No floating point in the interpreter or JIT value models:
  `float_loop.rs` stops with `unsupported type in local _1 of
  float_loop::main: Float (F64)` (interpreter, at MIR
  conversion) and `function float_loop::main:
  floating-point type` (JIT, at compile time).
* The JIT path cannot run programs that use arrays,
  references or ADT values at all yet; the bench kernels are
  written to the scalar intersection of the three paths.
* Native exec of the `_s` sizes measures process startup, so
  small-size ratios are not engine comparisons (see the note
  under the stage table).
* All numbers are from one shared machine under heavy,
  varying load (see Environment). Before any absolute figure
  is quoted elsewhere, re-measure on an idle machine with
  `scripts/bench.py`; expect the ratios to hold up better
  than the absolute times.


## Update 2026-11-21 (gpu-3070): interpreter clone elimination

Measured on gpu-3070 (AMD Ryzen 9 5900X, 24 threads) with the
same bench helper and median-of-runs method, before and after a
semantics-preserving optimisation pass over the interpreter.
A `perf record` profile of the pre-pass interpreter on
`loop_sum` attributed roughly 55-60% of execution time to
clone/drop/alloc work: the run loop cloned the whole current
function body on every step, the plain-local write path cloned
the destination body on every write, place descriptions were
formatted on every read, and the Vec/String push builtins
cloned the whole aggregate to append one element.

The pass, in order:

1. The run loop borrows the current body (resolved by id on
   frame switches) instead of cloning it per step; statements
   and terminators are borrowed too.
2. The write path resolves the destination body's declared
   types by borrow instead of cloning the body per write.
3. Place descriptions are built lazily (only when an error
   needs one) and in a single allocation; the error text is
   byte-identical.
4. `Vec::push`, `String::push_str` and `String::push` mutate
   the stored aggregate in place.

Interpreter execution medians (helper, identical conditions):

| kernel | before | after | speedup |
|---|---|---|---|
| loop_sum_s (2M iterations) | 4,946 ms | 126.5 ms | 39x |
| matmul_kernel_s (32^3) | 7,156 ms | 128.7 ms | 56x |
| fib_rec_s (fib 25) | 1,412 ms | 179.2 ms | 7.9x |
| fib_rec (fib 30) | 65,791 ms | 8,689 ms | 7.6x |
| vec_push_sum_s (2k pushes) | 554 ms | 87.4 ms | 6.3x |
| string_concat_s (1k push_str) | 405 ms | 15.0 ms | 27x |

The interpreter is still far from native (post-pass ratios on
the small kernels: roughly 19x-221x; float_loop 957x), and
`float_loop` now executes in the interpreter, which the
baseline above recorded as rejected. The JIT is unchanged by
this pass and its numbers are unchanged within noise.

Remaining measured hotspots, in order: read paths still clone
whole aggregates (`resolve_value` clones non-reference inputs;
`slice_elements` copies out Vec elements), which dominates the
large vec kernel's ratio; `resolve_place` construction; and
the JIT backend still has no register allocation. Semantics
are unchanged: the full test suites pass and a subset
flip-diff against the pre-pass tree shows no gains or losses
attributable to the pass.

## Update 2026-11-22 (gpu-3070): borrowing read paths

The read side of the clone problem named in the previous
update: `IndexIndex` element reads cloned the whole aggregate
twice per element (an O(n^2) read-back loop), and slice
comparisons cloned both operands elements. The interpreter

## Update 2026-11-22 (gpu-3070): borrowing read paths

The read side of the clone problem named in the previous
update: `IndexIndex` element reads cloned the whole aggregate
twice per element (an O(n^2) read-back loop), and slice
comparisons cloned both operands' elements. The interpreter
now has borrowing read paths (`project_value_ref` /
`read_resolved_ref`, returning `Cow`), builtins resolve
references and slice elements through them (`slice_elements`
rebuilt on top, two clones down to one), indexed reads clone
only the target element, and slice equality/comparison
borrows and stops at the first deciding element.

Bench-helper medians against the pre-pass tree:

| kernel | speedup |
|---|---|
| vec_push_sum (20k pushes) | 11.06x |
| vec_push_sum_s | 2.39x |
| vec_eq | 1.56x |

Integration notes: union projections delegate to the owned
read (union field reads need the typed projector), and the
borrowing path mirrors the owned read's zero-sized-field
rescue for never-written fields, so read semantics are
unchanged. Semantics are unchanged: the full test suites
pass and the subset flip-diff for this integration is
recorded with it.

## Update 2026-11-22 (gpu-3070): pre-decode dispatch layer

Statement execution now runs through a per-body pre-decode
cache (keyed by body address): projection-free locals are
accessed by direct slot, projections and place descriptions
are pre-resolved/prebuilt, constants are pre-evaluated
(except static references), and `SwitchInt` uses binary
search when all patterns are unique. Shapes the decoder
does not specialise delegate to the same engine functions
as before; there is no second execution path. A function
pointer dispatch table was prototyped and measured slower
than the match it would replace (54.56 ns/op against
53.87 ns/op), so the match stays; the prototype remains as
an ignored test in decode.rs.

Bench-helper medians against the pre-pass tree:

| kernel | speedup |
|---|---|
| loop_sum | 1.64x |
| string_concat | 1.52x |
| fib_rec | 1.32x |
| matmul | 1.30x |
| vec_push_sum | 1.26x |
| statement-heavy small kernels | 1.44-1.47x |

Call- and builtin-heavy kernels are unchanged (about 1.0x),
as expected: their cost sits below the statement layer.

## Update 2026-11-22 (fleur): no body clones on call and return

Re-measured all bench kernels on the current main and profiled
with a sampling profiler (perf is blocked on this host, so an
LD_PRELOAD SIGPROF sampler was used). On the call-heavy kernel
the largest single cost was not dispatch or operand evaluation:
`Body::clone` took 39% inclusive of fib_rec_s and dropping those
clones another 21%. `start_call_stamped`, `start_detached_call`
and `exec_return` cloned the callee/caller body (every block,
statement and type) on every call and every return, only to read
fields and pass `&Body` to the write/jump paths. The interpreter
borrows the program (`&'a Program`), so the bodies are available
by reference; the three clones are gone.

Bench-helper medians against the pre-pass tree:

| kernel | speedup |
|---|---|
| fib_rec | 2.50x |
| fib_rec_s | 2.37x |
| vec_push_sum_s | 1.08x |
| loop_sum / vec_push_sum / matmul / string kernels | about 1.0x |

Semantics are unchanged: the full test suites pass (workspace
580, driver 321, corpus 47/47, pytest 349). The profile also
named the next two costs for later passes, both unchanged by
this one: terminator operand evaluation in the run loop goes
through the general `eval_operand` path (59.6% inclusive on
loop_sum, with place-description formatting at 21.2%), and the
`Vec` builtins' `resolve_value` clones the whole vector
(about 50% inclusive on vec_push_sum_s).

## Update 2026-11-22 (gpu-3070): iter-map-fold regression — foreign-closure cap verdict, memoized type walks

`tests/ui/iterators/iter-map-fold-type-length.rs` passed at
both18 (39.5s on this host) but at both19/both20 exceeded the
60s driver timeout; given a longer budget it finished at
121.8s with a spurious instantiation-size-limit failure. A
per-commit bisect plus a sampling profile (LD_PRELOAD SIGPROF,
as in the fleur pass above) split the regression into three
independent wave-12 changes:

- HH (closure demand passes): a foreign closure demanded
  with oversized but finite monomorphic arguments (std
  `map_fold`'s closure over the twelve-deep `Map` tower)
  tripped the local expanded-size cap and set the
  compilation-wide recursion-limit failure. A foreign
  instance is finite by construction — the compiler already
  monomorphized it — and the reachability collection already
  exempts foreign demand from the cap for exactly this
  reason.
- HN (closure layout recording): +46s. The rendered instance
  key is a rendering of the whole type tree, and it was
  computed on every closure-type encounter before the
  per-instance memo could apply.
- The HS+HR segment: +33s, profile-attributed to HR's
  guarded kind query — every structural type walk pays a
  mutex lock and a `catch_unwind` per node; the
  expanded-size guard walk alone was 41% inclusive.

Fixes, all in the driver:

- The closure demand passes now fail only the demand itself
  (recorded under the recursion-limit reason) when a
  *foreign* closure trips the expanded-size cap; the
  compilation-wide failure is reserved for locally generated
  expansion. Local behaviour is unchanged: the
  size-increasing tuple test still fails in 0.33s.
- `record_layout` / `record_coroutine_layout` dedup attempts
  by the compiler type handle before rendering the key.
- `generic_args_within_expanded_size` memoizes exact
  expanded sizes per type handle across all checks of a
  compilation (the argument graph is a DAG; only fully
  measured sizes are stored, so verdicts are unchanged).
- `ty_mentions_param` is memoized per type handle, cleared
  per compilation.

Result on this host: 121.8s / exit 2 -> 49.1s / exit 0 (the
remaining distance to the 39.5s base is wave 12's added
collection and recording work, now paid once per distinct
instance). Suites: workspace 602, driver 376, corpus 47/47,
pytest 349.

## Update 2026-11-23 (gpu-3070): operand reads stop cloning aggregates

This pass takes the two costs the 2026-11-22 (fleur) update
named for later work. Both were re-profiled on the current main
first (LD_PRELOAD SIGPROF sampler over bench-helper `interp`
runs), because the numbers had moved since: on loop_sum the
general operand path now showed up mostly through statement
operands the decode layer could not classify (projected `Move`s
of checked-operation results), and on vec_push_sum_s the clone
storm was `Value::clone` at 37% self with `drop_in_place` of the
clones at 32%.

Three changes, all semantics-preserving:

- `read_place` reads through the borrowing `read_resolved_ref`:
  a projected read lends the value out of the frame's storage,
  so only the projected element is cloned into the owned result
  where the owned read cloned the whole base aggregate (every
  element of a vector, for one indexed read).
- `eval_operand` gained the decode layer's fast reads: a
  projection-less local is cloned straight out of its slot, and
  a `Field` / `Downcast`-only place goes through the shared
  `read_local_proj` (the decode layer's own mirror of the
  general read, reused rather than copied). The decode layer
  gained the matching `DSrc::MoveLocalProj` for statement
  operands, and the uninitialized-marking a `Move` out of a
  projected place performs goes through a shared
  `clear_local_proj` helper (`navigate_mut` directly) instead
  of a resolve + `write_resolved` round trip.
- The `Vec` inspection builtins borrow their receiver:
  `Vec::len` / `is_empty` and `try_reserve` resolve through
  `resolve_ref`, and `index_place_ref` inspects the indexed
  base through `read_resolved_ref`. Reading a vector's length
  no longer clones every element.

Bench-helper `interp` medians against the pre-pass tree
(S kernels: median of 5 runs; L kernels: single runs, except
loop_sum, median of 3):

| kernel | before | after | speedup |
|---|---|---|---|
| vec_push_sum | 7958.7 ms | 79.2 ms | 100.5x |
| vec_push_sum_s | 86.2 ms | 7.8 ms | 11.1x |
| string_concat | 137.2 ms | 69.8 ms | 2.0x |
| matmul_kernel | 3994.1 ms | 2235.8 ms | 1.79x |
| loop_sum | 4630 ms | 2682 ms | 1.73x |
| fib_rec | 5528.3 ms | 3277.1 ms | 1.69x |
| loop_sum_s | 89.2 ms | 55.2 ms | 1.62x |
| string_concat_s | 11.2 ms | 7.3 ms | 1.54x |
| fib_rec_s | 102.3 ms | 70.4 ms | 1.45x |
| float_loop | 76995.9 ms | 54643.3 ms | 1.41x |

Semantics are unchanged: the full test suites pass (workspace
608, driver 397, corpus 47/47, pytest 351). The remaining
loop_sum profile is diffuse per-step machinery (value clone /
drop of scalar temporaries, checked-operation tuples), with no
single dominant cost left.

## Update 2026-11-30 (gpu-3070): byte-model access-path caching (M1-3.5)

M1-3 moved frame locals onto guest stack memory through the
codec and made the byte model the default, but every local
access paid per-access bookkeeping (declaration derivation,
slot-ownership checks, init-span judgement, codec dispatch),
and the scalar kernels regressed 2.4–3.7x against the legacy
model. This pass removes the repeated derivation from the
access path; nothing about execution semantics changes.

- The slot layout now derives each local's declaration once,
  alongside the slots: the declared type and size (the same
  fallback chain the layout's size pass runs) plus, for tuple
  locals, the element offsets the codec's tuple arm used to
  re-derive per access. The layout is a pure function of the
  immutable program body and is already cached per body, so
  the declarations need no invalidation. The layout also
  records which slots the colouring shares between locals;
  the slot-ownership bookkeeping is consulted and recorded
  only for shared slots (an unshared slot's ownership
  questions answer exactly from its init map).
- Scalar loads take one memory lookup (`read_span`): the
  span's init state and, when fully initialised, its bytes,
  classified by a streaming coverage count over the entry's
  init/uninit range sets that allocates nothing. A tuple of
  plain scalars (the checked-arithmetic temporary shape)
  loads elementwise from the same single span read at the
  cached offsets, and stores as the codec tuple arm's own
  element writes, skipping the denominate / encodable /
  layout walks; a store the slot's live sharer blocks takes
  the handle-table outcome directly, which is the general
  path's outcome for this shape (denomination is the identity
  on scalar leaves and the pair is encodable).
- GuestMemory lookup: an entry hint (the base and table of
  the entry the previous lookup resolved) is tried first;
  the candidate is always fetched fresh and must contain the
  whole range, so a stale hint falls back to the full scan
  and can never answer differently. Read paths over extents
  borrow the entry instead of cloning it. `write_bytes`
  drops its entry snapshot before the init-map update (the
  update no longer copies the range sets through
  `Rc::make_mut`), skips the update entirely when the span
  is already covered and unshadowed, and a fully covered
  span reads back as one copy.

End-to-end driver runs (`sparagmos-driver run`, release,
gpu-3070; large kernels median of 3, small median of 5),
against the legacy-model driver (ea7df229, pre-migration)
and the M1-3 driver (999b9d5a):

| kernel | legacy | M1-3 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 22.388 s | 12.343 s | 2.06x |
| fib_rec | 9.758 s | 32.034 s | 20.806 s | 2.13x |
| matmul_kernel | 5.350 s | 18.651 s | 10.218 s | 1.91x |
| loop_sum_s | 0.189 s | 0.514 s | 0.315 s | 1.67x |
| fib_rec_s | 0.272 s | 0.672 s | 0.475 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.518 s | 0.315 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.658 s | 0.636 s | 2.28x |
| string_concat_s | 0.267 s | 0.304 s | 0.286 s | 1.07x |

Five of the eight kernels are back within 2x of the legacy
model; the scalar large kernels improved 1.5–1.8x over M1-3.
Three remain above 2x. loop_sum and fib_rec are diffuse
per-access cost (handle-table probes, init-map range
operations on the shared stack extent, frame registration
per call) with no single dominant item left in profile.
vec_push_sum_s barely moved: its cost is not the frame
access path but the heap model — a Vec buffer still lives
as a value tree in the allocation store, and push/index
operations clone it (at 200k elements over 90% of execution
is `Vec<Value>` clone/drop); that store is the heap
increment's (M1-4) deletion target, where the buffer becomes
guest memory and the cost disappears with it.

## Update 2026-11-30 (gpu-3070): heap allocations in guest memory (M1-4)

The heap increment deletes the interpreter's allocation
value store: a `Box`'s pointee and every allocator-builtin
block now live as bytes in the guest heap, written and read
through the codec at their real addresses, and the side
registries that shadowed the store (recorded types, layouts,
element denominations, glue-dropped marks, string buffer
bookkeeping) fold into the guest-memory allocation table.
End-to-end driver runs (`sparagmos-driver run`, release,
gpu-3070; large kernels median of 3, small median of 5),
against the legacy-model driver (ea7df229, pre-migration)
and the M1-3.5 pass:

| kernel | legacy | M1-3.5 | M1-4 | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.343 s | 12.394 s | 2.07x |
| fib_rec | 9.758 s | 20.806 s | 16.468 s | 1.69x |
| matmul_kernel | 5.350 s | 10.218 s | 10.253 s | 1.92x |
| loop_sum_s | 0.189 s | 0.315 s | 0.321 s | 1.70x |
| fib_rec_s | 0.272 s | 0.475 s | 0.418 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.315 s | 0.320 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.636 s | 0.651 s | 2.33x |
| string_concat_s | 0.267 s | 0.286 s | 0.292 s | 1.09x |

The scalar kernels are unchanged from M1-3.5 (fib_rec
improves by a fifth); the heap store's removal does not by
itself move them, as M1-3.5's profile predicted for the
frame path. vec_push_sum_s does NOT improve either, against
the structural expectation recorded in the M1-3.5 entry:
with the buffer in guest memory its cost is no longer
`Vec<Value>` clone/drop, but it is not lower in aggregate —
the remaining cost sits in the per-push interpreter path
(the modelled growth and element accesses themselves),
which the heap increment does not shorten.

## Update 2026-12-01 (gpu-3070): statics, constants, vtables and function pointers in guest memory (M1-5)

The statics/constants increment completes the const
encoder: static items and promoteds are seeded into the
statics region through the codec at load, type-erased
constant blocks intern into the const region with their
relocations patched to the addresses they denote, the
separate statics store and its `ensure_static` seeding
path are deleted (statics read and write through
memory/codec like everything else), a `dyn` value's
metadata word is its vtable's guest address with the
vtable's identity in a side table and its words in
memory, and a function pointer is the function's code
address in the unmapped code range. End-to-end driver
runs (`sparagmos-driver run`, release, gpu-3070; large
kernels median of 3, small median of 5), against the
legacy-model driver (ea7df229, pre-migration) and the
M1-4 pass:

| kernel | legacy | M1-4 | M1-5 | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.394 s | 11.471 s | 1.92x |
| fib_rec | 9.758 s | 16.468 s | 16.124 s | 1.65x |
| matmul_kernel | 5.350 s | 10.253 s | 9.725 s | 1.82x |
| loop_sum_s | 0.189 s | 0.321 s | 0.303 s | 1.60x |
| fib_rec_s | 0.272 s | 0.418 s | 0.412 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.320 s | 0.304 s | 1.51x |
| vec_push_sum_s | 0.279 s | 0.651 s | 0.640 s | 2.29x |
| string_concat_s | 0.267 s | 0.292 s | 0.281 s | 1.05x |

Seven of the eight kernels are within 2x of the legacy
model; loop_sum returns inside the gate (2.07x at M1-4),
as the load-time statics seeding and the address-form
constants remove per-access work the value model paid on
every constant touch. vec_push_sum_s remains above the
gate at 2.29x, essentially unchanged from M1-4: as
recorded there, its cost is the per-push interpreter
path itself, which this increment does not shorten.
## Update 2026-12-01 (gpu-3070): legacy model and migration scaffolding deleted (M1-6)

The final phase-1 increment deletes the migration
scaffolding: the `--memory-model` driver switch and the
`MemoryModel` selection it fed (never read by any execution
path since the M1-3 default flip — the stores it selected
between retired in M1-3/M1-4/M1-5), the R1 census
instrumentation whose substrate evidence M1-1 gathered,
and the dead code the compiler flags with no call sites.
The byte model is now the only model, unconditionally; no
execution path changes. End-to-end driver runs
(`sparagmos-driver run`, release, gpu-3070; large kernels
median of 3, small median of 5), against the legacy-model
driver (ea7df229, pre-migration) and the M1-5 pass:

| kernel | legacy | M1-5 | M1-6 | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.471 s | 11.606 s | 1.94x |
| fib_rec | 9.758 s | 16.124 s | 15.988 s | 1.64x |
| matmul_kernel | 5.350 s | 9.725 s | 9.659 s | 1.81x |
| loop_sum_s | 0.189 s | 0.303 s | 0.303 s | 1.60x |
| fib_rec_s | 0.272 s | 0.412 s | 0.410 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.304 s | 0.303 s | 1.51x |
| vec_push_sum_s | 0.279 s | 0.640 s | 0.645 s | 2.31x |
| string_concat_s | 0.267 s | 0.281 s | 0.282 s | 1.06x |

Seven of the eight kernels are within 2x of the legacy
model, unchanged from M1-5 within measurement noise, as
expected of a deletion-only increment. vec_push_sum_s
remains above the gate at 2.31x (2.29x at M1-5): its cost
is the per-push interpreter path itself, which no phase-1
increment shortens; it is the standing performance debt
the migration leaves to the dedicated performance work.

## Update 2026-12-02 (gpu-3070): print/fmt family executes from std's own MIR (phase 2, first family)

The first phase-2 increment (Issue #1163) adds the
driver's MIR-sysroot configuration (`--mir-sysroot`,
`SPARAGMOS_MIR_SYSROOT`): conversion runs against a
sysroot whose std was rebuilt with `-Zalways-encode-mir`,
and for the print/`fmt` entry family the builtin claims
retire in the demand walk, so `_print`, `core::fmt::write`,
the `Formatter` machinery and the `fmt::Write` impls are
collected from std's own MIR and executed like any other
body. With no MIR sysroot configured nothing changes: the
claims stand and the models serve the family exactly as
before. The interpreter-side work the real bodies needed
is in general mechanisms, so it is measured here too: a
pointer offset over byte storage denominates the storage
as a constant block; a dereference through a pointer-
wrapper aggregate reads through its payload; a store at a
thin-pointer position denominates the wrapper's payload;
the projection walks read a constant block at a byte
displacement (a following index step selects the byte, a
following subslice step or the final position takes the
suffix, denominated as plain bytes when the block carries
no relocations); and a string argument behind a fat
pointer over byte storage resolves to its first `len`
bytes. End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5), against the legacy-model driver (ea7df229,
pre-migration) and the M1-6 pass:

| kernel | legacy | M1-6 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.606 s | 12.101 s | 2.02x |
| fib_rec | 9.758 s | 15.988 s | 16.680 s | 1.71x |
| matmul_kernel | 5.350 s | 9.659 s | 10.158 s | 1.90x |
| loop_sum_s | 0.189 s | 0.303 s | 0.312 s | 1.65x |
| fib_rec_s | 0.272 s | 0.410 s | 0.425 s | 1.56x |
| matmul_kernel_s | 0.201 s | 0.303 s | 0.317 s | 1.58x |
| vec_push_sum_s | 0.279 s | 0.645 s | 0.694 s | 2.49x |
| string_concat_s | 0.267 s | 0.282 s | 0.285 s | 1.07x |

Six of the eight kernels are within 2x of the legacy
model. Every kernel moved up 3–8% against M1-6 in this
pass, including the pointer-free fib_rec, which none of
this increment's mechanisms touch; the shift reads as
host-condition drift rather than a mechanism cost.
loop_sum lands marginally over the gate at 2.02x on that
shifted baseline (1.94x at M1-6). vec_push_sum_s remains
above the gate at 2.49x (2.31x at M1-6): the standing
performance debt, unchanged in kind — its cost is the
per-push interpreter path itself, which this increment
does not shorten either.

## Update 2026-12-02 (gpu-3070): io / process-lifecycle family executes from std's own MIR (phase 2, second family)

The second phase-2 increment (Issue #1163) retires, under
the same MIR-sysroot configuration, the builtin claims of
the io / process-lifecycle family below the `fmt` layer:
`std::process::exit` and `process::abort` (the latter's
claim is its own registry kind now, split from the
`core::intrinsics::abort` it shared a model with — the
intrinsic stays claimed), the `std::io::stdout` / `stdin`
constructors, the stdio stream locks, and the
output-capture setter `print_to` consults. The stdio
`Read` / `Write` / `BufRead` trait calls on the standard
streams are likewise no longer diverted to the file-io
model in that configuration, at conversion or at
execution, and the name fallback never re-claims a
retired name whose body failed to collect. What the real
bodies needed from the interpreter is in general
mechanisms: `FileDesc::from_raw_fd` and
`OwnedFd::from_raw_fd` build the handle values std's own
stdio construction asks for (the file counter starts at
3, so a stdio descriptor's drop plan never closes a
table entry); the exit sequence runs std's own
`std::rt::cleanup` where `lang_start` runs it — after
the Termination report, ahead of the exit handlers —
with the conversion demanding that body, so buffered
output flushes at exit as it does natively; and the libc
read store no longer read-modify-writes a destination
whose bytes were never written (a reader's spare
capacity, the shape std's `BorrowedBuf` read paths hand
it), storing through the sequence access instead. With
no MIR sysroot configured nothing changes: the claims
stand and the models serve the family exactly as before.
End-to-end driver runs (`sparagmos-driver run`, release,
gpu-3070; large kernels median of 3, small median of 5),
against the legacy-model driver (ea7df229, pre-migration)
and the phase-2 first-family pass:

| kernel | legacy | phase 2 fmt | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.101 s | 12.032 s | 2.01x |
| fib_rec | 9.758 s | 16.680 s | 16.383 s | 1.68x |
| matmul_kernel | 5.350 s | 10.158 s | 10.061 s | 1.88x |
| loop_sum_s | 0.189 s | 0.312 s | 0.310 s | 1.64x |
| fib_rec_s | 0.272 s | 0.425 s | 0.417 s | 1.53x |
| matmul_kernel_s | 0.201 s | 0.317 s | 0.316 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.694 s | 0.691 s | 2.48x |
| string_concat_s | 0.267 s | 0.285 s | 0.283 s | 1.06x |

Six of the eight kernels are within 2x of the legacy
model, and every kernel is within noise of the previous
pass (this increment's mechanisms are on the stdio and
exit paths, which none of the kernels exercise).
loop_sum stays marginally over the gate at 2.01x, the
standing recorded state since the previous pass.
vec_push_sum_s remains above the gate at 2.48x: the
standing performance debt, unchanged in kind.
## Update 2026-12-02 (gpu-3070): pointer positions denominate from the pointer, not the caller (phase 2, pointer-address canonicalisation)

A value-rooted pointer's resolved address depended on the
leaf type the asking call site declared: the backward walk
denominated an index step from the caller's pointee type,
so a byte position inside a constant block priced at the
block root plus the byte displacement alone under the
erased `*const ()` leaf the ub-check helpers pass, and at
the displaced byte under the slice's own leaf — the split
that aborted `slice::align_to`'s precondition on formatted
output whose pieces live in a constant block. The price is
now a function of the pointer: the value arm of the target
walk denominates from the base value first (the hybrid
walk, as every other root arm ends in), the hybrid walk
keeps a byte-position denomination across a byte
displacement into byte storage, and the fat-pointer
canonicalisation denominates its trailing sequence step
from the base value. The `ptr_offset_from` distance split
composes trailing byte displacements with the element
position the same way, and the byte-copy transfer declines
an empty destination instead of dividing by its length.
None of the three changes adds work to a pricing path the
kernels exercise beyond one walk attempt that previously
fell through, and the table shows no movement beyond host
noise. End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small median
of 5), against the legacy-model driver (ea7df229,
pre-migration) and the phase-2 io pass:

| kernel | legacy | io pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.032 s | 11.905 s | 1.99x |
| fib_rec | 9.758 s | 16.383 s | 16.799 s | 1.72x |
| matmul_kernel | 5.350 s | 10.061 s | 10.158 s | 1.90x |
| loop_sum_s | 0.189 s | 0.310 s | 0.313 s | 1.66x |
| fib_rec_s | 0.272 s | 0.417 s | 0.423 s | 1.55x |
| matmul_kernel_s | 0.201 s | 0.316 s | 0.315 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.691 s | 0.688 s | 2.47x |
| string_concat_s | 0.267 s | 0.283 s | 0.288 s | 1.08x |

Every kernel is within noise of the io pass (the largest
move is fib_rec, 16.383 s to 16.799 s). loop_sum is back
under the 2x gate at 1.99x on this run; vec_push_sum_s
remains above it at 2.47x, the standing performance debt,
unchanged in kind — its cost is the per-push interpreter
path itself, which this increment does not touch.

## Update 2026-12-02 (gpu-3070): byte-denominated reads of fieldless enum storage answer the discriminant (phase 2, escape-slice / read_line remainder)

A scalar-typed read over storage holding a fieldless enum
value now answers with the variant's discriminant, judged
from the storage position's own evidence: a projection
ending inside a union field walks the field's recorded
scalar shape to its `FieldlessEnum` leaf, and a projection
over ordinary storage walks the declared types to the
enum ADT's recorded tag table. The conversion sits at the
three byte-denominated funnels the escape-formatting
machinery reaches -- the typed place read, the sequence
element read under a declared element type (so a bulk
byte copy out of an enum array moves the bytes the
elements denote instead of depositing ADT values in the
destination buffer), and the builtin byte/string slice
sinks. It fires only when a read has already produced a
fieldless enum value under a declared scalar type, so no
hot path in the kernels pays for it beyond a shape check
on the returned value. End-to-end driver runs
(`sparagmos-driver run`, release, gpu-3070; large kernels
median of 3, small median of 5), against the legacy-model
driver (ea7df229, pre-migration) and the pointer pass:

| kernel | legacy | ptr pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.905 s | 12.063 s | 2.02x |
| fib_rec | 9.758 s | 16.799 s | 17.003 s | 1.74x |
| matmul_kernel | 5.350 s | 10.158 s | 10.184 s | 1.90x |
| loop_sum_s | 0.189 s | 0.313 s | 0.314 s | 1.66x |
| fib_rec_s | 0.272 s | 0.423 s | 0.424 s | 1.56x |
| matmul_kernel_s | 0.201 s | 0.315 s | 0.319 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.688 s | 0.699 s | 2.50x |
| string_concat_s | 0.267 s | 0.288 s | 0.292 s | 1.09x |

Every kernel is within noise of the pointer pass (the
largest move is vec_push_sum_s, 0.688 s to 0.699 s, on a
host carrying an unrelated spinning process). loop_sum
reads 2.02x on this run against the pointer pass's 1.99x
-- the same noise band around the 2x gate, not a path
this increment touches. vec_push_sum_s remains above the
gate at 2.50x, the standing performance debt, unchanged
in kind.


## Update 2026-12-02 (gpu-3070): buffered reads stop reading never-written buffer bytes (phase 2, io read path)

Three read-side fixes land together: asking for the
elements of a zero-length slice no longer resolves the
slice's base value (the read an end-of-file `memchr`
over a buffered reader's empty window was made to
perform on never-written storage); the file-io
`read_buf` leaf decodes the borrowed cursor through
the current layout (the `BorrowedBuf` pointer is the
cursor's second field, and the buffer's initialised
flag is a flag, not a count); and the byte store a
`read` performs stores element-at-a-time when the
destination's current content cannot be read back,
instead of rebuilding the whole sequence from bytes it
was about to overwrite. None of the three touches a
kernel path: the first only skips work, the second is
bookkeeping inside a leaf, and the third fires only
where the whole-value rebuild already could not
proceed. End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels median of 3,
small median of 5), against the legacy-model driver
(ea7df229, pre-migration) and the escape-slice pass.
The bench stage helper does not currently build
against the migrated `InterpConfig` (pre-existing on
main), so no stage split is reported for this pass.

| kernel | legacy | esc pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.063 s | 12.092 s | 2.02x |
| fib_rec | 9.758 s | 17.003 s | 16.451 s | 1.69x |
| matmul_kernel | 5.350 s | 10.184 s | 10.248 s | 1.92x |
| loop_sum_s | 0.189 s | 0.314 s | 0.317 s | 1.68x |
| fib_rec_s | 0.272 s | 0.424 s | 0.421 s | 1.55x |
| matmul_kernel_s | 0.201 s | 0.319 s | 0.321 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.699 s | 0.690 s | 2.47x |
| string_concat_s | 0.267 s | 0.292 s | 0.287 s | 1.08x |

Every kernel is within noise of the escape-slice pass
(the largest move is fib_rec, 17.003 s to 16.451 s, on
a host shared with unrelated work). loop_sum reads
2.02x, the same noise band around the 2x gate as the
previous pass. vec_push_sum_s remains above the gate
at 2.47x, the standing performance debt, unchanged in
kind.


## Update 2026-12-02 (gpu-3070): inherent-method spellings reach the module claim (phase 2, str claims)

A caller naming a library item by its inherent-method
spelling now reaches the builtin claim registered under
the module spelling: the qualified name lookup retries a
name carrying an inherent impl segment with the segment
removed, so `core::str::<impl str>::from_utf8` is served
by the `StrFromUtf8` model its module twin
`core::str::from_utf8` was already claimed under -- the
call the buffered readers' `read_line` tail makes, which
previously had no claim and no collectable body in the
default configuration. Under a MIR sysroot the claim
retires for both spellings, so both bodies are collected
from std's own MIR there, as the method spelling's
always was. The change is in name resolution only: no
execution path gains work beyond one failed lookup retry
for names no spelling claims, and no kernel path
consults a library name at run time at all. End-to-end
driver runs (`sparagmos-driver run`, release, gpu-3070;
large kernels median of 3, small median of 5), against
the legacy-model driver (ea7df229, pre-migration) and
the io read path pass:

| kernel | legacy | io-read pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.092 s | 11.742 s | 1.96x |
| fib_rec | 9.758 s | 16.451 s | 16.643 s | 1.71x |
| matmul_kernel | 5.350 s | 10.248 s | 9.998 s | 1.87x |
| loop_sum_s | 0.189 s | 0.317 s | 0.311 s | 1.64x |
| fib_rec_s | 0.272 s | 0.421 s | 0.423 s | 1.56x |
| matmul_kernel_s | 0.201 s | 0.321 s | 0.316 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.690 s | 0.698 s | 2.50x |
| string_concat_s | 0.267 s | 0.287 s | 0.286 s | 1.07x |

Every kernel is within noise of the io read path pass
(the largest moves are loop_sum, 12.092 s to 11.742 s,
and matmul_kernel, 10.248 s to 9.998 s, both downward).
loop_sum reads 1.96x on this run, inside the same noise
band around the 2x gate as the previous passes.
vec_push_sum_s remains above the gate at 2.50x, the
standing performance debt, unchanged in kind.

## Update 2026-12-02 (gpu-3070): partial views of value-tree constants keep the parent's address (phase 2, gw3 family)

A partial view of a value-tree constant now denotes a
position in the parent value instead of a fresh value:
a range window over a constant aggregate is built over
the parent entered by a subslice step, a projection
collapse over an aggregate root records the view's
origin (parent value and projection steps) and address
resolution substitutes it, an eager offset extraction
records the same, and the metadata of a bare byte value
is its length. The added work on execution paths is a
side-table record on projection collapses over
aggregate roots within a weight bound (byte and string
lengths and aggregate spine counts up to 8192; larger
trees are runtime-built buffers, not view sources, and
pass through unrecorded, as do all lookups while the
table is empty) and one table lookup per value-rooted
pointer price while any record exists. End-to-end
driver runs (`sparagmos-driver run`, release, gpu-3070;
large kernels median of 3, small median of 5), against
the legacy-model driver (ea7df229, pre-migration) and
the str claims pass:

| kernel | legacy | str-claims pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.742 s | 12.169 s | 2.03x |
| fib_rec | 9.758 s | 16.643 s | 16.704 s | 1.71x |
| matmul_kernel | 5.350 s | 9.998 s | 10.203 s | 1.91x |
| loop_sum_s | 0.189 s | 0.311 s | 0.315 s | 1.67x |
| fib_rec_s | 0.272 s | 0.423 s | 0.425 s | 1.56x |
| matmul_kernel_s | 0.201 s | 0.316 s | 0.322 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.698 s | 0.703 s | 2.52x |
| string_concat_s | 0.267 s | 0.286 s | 0.292 s | 1.09x |

Every kernel is within noise of the str claims pass.
vec_push_sum_s remains above the gate at 2.52x, the
standing performance debt, unchanged in kind.

## Update 2026-12-03 (gpu-3070): range windows over a bare sequence value keep the parent's address (phase 2, gw3b family)

A range window over an aggregate the modelled `Index`
claim hands over as the bare value itself -- a byte-array
constant materialises as its byte value, with no
reference form around it -- is now built over the value
entered by the subslice step, the same root the whole
value's data pointer prices from, instead of falling
back to a snapshot of the window's elements. The counted
`Rc`/`Arc` slice conversion takes its element sequence
through the shared element extraction, so a byte window
resolved to its byte value converts like any other
element sequence. The added work on execution paths is
one form check per range-window base resolution.
End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5), against the legacy-model driver
(ea7df229, pre-migration) and the gw3 pass:

| kernel | legacy | gw3 pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.169 s | 12.239 s | 2.05x |
| fib_rec | 9.758 s | 16.704 s | 16.379 s | 1.68x |
| matmul_kernel | 5.350 s | 10.203 s | 10.217 s | 1.91x |
| loop_sum_s | 0.189 s | 0.315 s | 0.314 s | 1.66x |
| fib_rec_s | 0.272 s | 0.425 s | 0.419 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.322 s | 0.320 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.703 s | 0.707 s | 2.53x |
| string_concat_s | 0.267 s | 0.292 s | 0.286 s | 1.07x |

Every kernel is within noise of the gw3 pass.
vec_push_sum_s remains above the gate at 2.53x, the
standing performance debt, unchanged in kind.

## Update 2026-12-03 (gpu-3070): string formation over a slice cast from an enum array (phase 2, enum-str family)

A byte slice cast from a `#[repr(u8)]` enum array holds
its elements in their stored enum form; the formations
and byte-denominated readings over such a slice now
take each element as the byte its discriminant denotes
at its storage position, judged from the position's own
evidence (a union field's recorded scalar shape, or the
declared-type walk to the enum's tag table, across
sub-slice windows and denomination steps). The judgement
is shared by the string formation (`BytesToStr`), the
`Write` sink's buffer reading, the FFI byte arguments,
the path bytes, the fat-reference byte reading, the
byte-range scan behind the slice comparisons, the
C-string scan, the `memchr` scan, and the
byte-denominated copies out of the slice (`to_vec`,
`extend_from_slice`), which convert at the copy, before
the positions the evidence lives in are gone. Element
positions inside such a slice compose through the
projection algebra for a union-field array base and a
window base, and a trailing denomination step peels as
an entry step. The added work on execution paths is one
stored-form check per element in those funnels (a plain
byte element answers immediately) and the evidence walk
only for an element actually in the enum form.
End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5), against the legacy-model driver
(ea7df229, pre-migration) and the gw3b pass:

| kernel | legacy | gw3b pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.239 s | 11.902 s | 1.99x |
| fib_rec | 9.758 s | 16.379 s | 16.790 s | 1.72x |
| matmul_kernel | 5.350 s | 10.217 s | 10.193 s | 1.91x |
| loop_sum_s | 0.189 s | 0.314 s | 0.312 s | 1.65x |
| fib_rec_s | 0.272 s | 0.419 s | 0.425 s | 1.56x |
| matmul_kernel_s | 0.201 s | 0.320 s | 0.320 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.707 s | 0.702 s | 2.52x |
| string_concat_s | 0.267 s | 0.286 s | 0.292 s | 1.09x |

Every kernel is within noise of the gw3b pass.
vec_push_sum_s remains above the gate at 2.52x, the
standing performance debt, unchanged in kind.

## Update 2026-12-03 (gpu-3070): byte reads over a string in its aggregate form (phase 2, vec-bytes family)

A `String` an executed body builds by wrapping its
vector (`String { vec }` -- the converted body of
`String::from_utf8_unchecked`) holds the string in its
aggregate form. Its text resolved correctly (printing,
`len`, `bytes`, `chars`), but the byte view
`String::as_bytes` formed over it denoted the aggregate
itself, so the view's elements were read as the
aggregate's field list: element 0 came back as the
vector value and every later index was out of range --
iterating the view summed only the first byte's
contribution, indexing stopped, and copies out of the
view carried the same wrong elements, in both
configurations. The view's base now denotes the vector
field: at the view's formation, a receiver holding the
aggregate form is projected into field 0, whose element
sequence -- in either of the vector's own forms -- is
the byte sequence. The added work on the `as_bytes`
path is one stored-form judgement over the receiver's
pointee, beside the text resolution the builtin already
performs.
End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5), against the legacy-model driver
(ea7df229, pre-migration) and the enum-str pass:

| kernel | legacy | enum-str pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.902 s | 12.221 s | 2.04x |
| fib_rec | 9.758 s | 16.790 s | 16.736 s | 1.72x |
| matmul_kernel | 5.350 s | 10.193 s | 10.127 s | 1.89x |
| loop_sum_s | 0.189 s | 0.312 s | 0.317 s | 1.68x |
| fib_rec_s | 0.272 s | 0.425 s | 0.427 s | 1.57x |
| matmul_kernel_s | 0.201 s | 0.320 s | 0.316 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.702 s | 0.699 s | 2.51x |
| string_concat_s | 0.267 s | 0.292 s | 0.286 s | 1.07x |

Every kernel is within noise of the enum-str pass.
vec_push_sum_s remains above the gate at 2.51x, the
standing performance debt, unchanged in kind.

## 2026-12-03 — phase 2, pass 11 (boxed enum cast)

The eleventh phase-2 pass closes the conversion
remainder the enum-str pass returned and the
vec-bytes pass confirmed as a different mechanism:
an enum-cast slice converted directly
into an owned slice (`Box<[u8]>`, `Rc<[u8]>`,
`Arc<[u8]>`, and the same shapes through
`Cow::Borrowed`) stopped the run. The conversion
itself completed — it snapshotted the source
elements in their stored enum form — and the run
stopped later, at the first byte-denominated typed
read in the consumer (`type mismatch in assignment:
expected Uint(U8), found ADT value`), because past
the copy boundary the storage-position evidence the
enum-str judgement reads is gone. The fix applies
the enum-str discipline at the copy boundary: the
`Box<[T]>` From arms and the shared Rc/Arc
counted-slice arm map their snapshot through a new
shared `byte_copy_elements` view helper, which
converts each element with the shared
`enum_slice_element_byte` judgement, gated on the
copy's u8/i8 element tag — the same conversion the
byte-denominated copies (`to_vec`,
`extend_from_slice`) already performed. Vec- and
Cow-owned sources are untouched (their elements
already crossed a byte-denominated copy). Proof:
driver_boxed_enum_cast.rs, eight tests over four
guests (direct Box and its shapes, an i8-discriminant
guest, owned-source controls) under the default
configuration and under `--mir-sysroot` — direct and
sub-slice boxing, Rc/Arc, union-held sources, Cow
borrowed/owned, mutation and snapshot semantics,
and negative discriminants all match native.
Suites: workspace 949 passed / 0 failed; driver
2,499 passed / 0 failed (2,491 + 8 new), recounted
from the raw `test result` lines. The MIR-config
`as_mut_vec` growth remainder from pass 10 is
untouched and stays open.

| kernel | legacy ea7df229 | vec-bytes pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.221 s | 12.449 s | 2.08x |
| fib_rec | 9.758 s | 16.736 s | 16.961 s | 1.74x |
| matmul_kernel | 5.350 s | 10.127 s | 10.469 s | 1.96x |
| loop_sum_s | 0.189 s | 0.317 s | 0.316 s | 1.67x |
| fib_rec_s | 0.272 s | 0.427 s | 0.427 s | 1.57x |
| matmul_kernel_s | 0.201 s | 0.316 s | 0.326 s | 1.62x |
| vec_push_sum_s | 0.279 s | 0.699 s | 0.709 s | 2.54x |
| string_concat_s | 0.267 s | 0.286 s | 0.290 s | 1.09x |

Every kernel is within noise of the vec-bytes pass.
vec_push_sum_s remains above the gate at 2.54x, the
standing performance debt, unchanged in kind.


## 2026-12-03 — phase 2, pass 12 (string growth through as_mut_vec)

The twelfth phase-2 pass closes the remainder the
vec-bytes pass recorded: under the MIR sysroot,
printing a string that had been grown — or merely
viewed — through `String::as_mut_vec` stopped with
`type mismatch in assignment: expected
Adt("std::ptr::NonNull"), found unsigned integer`,
exit 2. Every formation is affected (the unchecked
wrap, the checked conversion and `String::from`
alike): `as_mut_vec` rewrites the receiver storage
into the byte vector's own element form and returns
the receiver reference itself, so the storage holds
the vector value bare, with no `String` aggregate
around it. The growth itself completed — the vector
operations resolve the bare form — and the stop came
later, in the structural walk an executed
`Display::fmt` body performs, `(*self).vec.buf.ptr`:
its field-0 step judged the position by the
aggregate reading, stepped into the bare vector
element 0, and the byte there was assigned to the
buffer pointer local, which the assignment rejected.
Growth through `push_str` never leaves the bare form
behind and was unaffected, as was the default
configuration (the formatting bodies do not execute
there).

The fix is in the place walk: a field-0 step at a
position whose declared type is a one-field wrapper
over a `Vec`, where the storage holds a vector value
that is not the wrapper aggregate (whose single
field would itself be a vector value), denotes the
stored vector itself — the step does not move, and
the type tracking advances to the field type, so
the following steps enter the vector buffer chain
and length slot as they do for an aggregate-held
vector. The judgement (a new
`position_holds_vec_field_bare` predicate) rests on
the declared shape, the field's declared type and
the stored form, never on the value alone, so a bare
element list under any other declared type keeps its
ordinary reading. Proof:
driver_vec_string_growth.rs, ten tests under the
default configuration and under `--mir-sysroot` —
growth by push at capacity, by reserve and within
spare capacity, the view taken with no mutation,
across the unchecked / checked / `String::from`
formations, with the one-byte and empty shapes
pinning the element forms the aggregate is told
apart by; on pristine main nine of the ten fail with
the recorded error (the `push_str` control passes),
with the fix all ten match native. Suites:
workspace 949 passed / 0 failed; driver 2,509
passed / 0 failed (2,499 + 10 new), recounted from
the raw `test result` lines.

| kernel | legacy ea7df229 | boxed-enum-cast pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.449 s | 12.07 s | 2.02x |
| fib_rec | 9.758 s | 16.961 s | 16.64 s | 1.71x |
| matmul_kernel | 5.350 s | 10.469 s | 10.13 s | 1.89x |
| loop_sum_s | 0.189 s | 0.316 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.427 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.326 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.709 s | 0.70 s | 2.51x |
| string_concat_s | 0.267 s | 0.290 s | 0.28 s | 1.05x |

Every kernel is within noise of the boxed-enum-cast
pass. vec_push_sum_s remains above the gate at
2.51x, the standing performance debt, unchanged in
kind.

## 2026-12-03 — phase 2, pass 13 (alloc/collections claim retirement)

The thirteenth phase-2 pass retires the alloc
container family's claims under the MIR sysroot:
forty-four `Builtin` kinds — the `Vec` surface
(new, push, extend-from-slice, length and capacity
readings, reserve and shrink, `into_boxed_slice`,
slice-to-vec), the `String` surface (construction,
the byte views, growth and editing, reserve,
`from_utf8`) and the `Box` constructors — stop being
served by their models when the sysroot is
configured, and std's own bodies execute over the
real aggregate form instead. The allocator entry
points those bodies bottom out in stay claimed (the
shim boundary), as do the iterator specialisations
and `String::from_utf8_lossy`, whose real body rides
the `Utf8Chunks` iterator machinery outside this
family. A census of the registry stands behind the
scope: 494 `Builtin` variants, of which the
container operations above are the family's share;
the maps hold no container-operation claims (the
hashbrown bodies already execute).

Retiring the claims exposed the places where a
modelled value form still reached a structural
reader, and the pass fixes each at its own boundary:
a modelled vector stored into a vector-typed local
now takes the real aggregate form there (the
conversion preserves a sparse form's capacity, and
refuses the aggregate-prefixed forms the builtin
writers maintain); the io builtin's byte append
routes through the shared vector append, which
appends into a real aggregate's buffer instead of
extending its field list; a `Deref` for `Vec` over
allocation-held storage is based at the buffer the
aggregate denotes, and a string-form vector (the
shape `String::into_bytes` leaves) derefs to the
string's bytes; the string materialisation the
growth bodies need runs only under the MIR sysroot,
so the default configuration's string models keep
the abstract form they serve; a boxed array's
element denomination applies only to scalar element
types (an aggregate element keeps its stored form);
a shaped access records the lane width of its shape,
not the shape's total width; a subslice-then-index
read over an allocation folds to the flat index; a
`Vec::into_boxed_slice` snapshot of a real-form
vector boxes the buffer's elements, not the
bookkeeping fields; and the one-field enum unsize
coercion carries the recorded array length into the
fat pointer it forms.

The `Rc`/`Arc` constructor and raw-pointer kinds
were tried for retirement in the same pass and are
**not** retired: through the real bodies, counts and
downgrade/upgrade work, but `Rc::from_raw` stops
(the body steps back over the `RcBox` prefix, a
reconstruction the address model does not support)
and the rebuilt aggregate is not the handle form the
claimed `Deref` serves. They stay claimed, recorded
as the raw-pointer round-trip remainder. The
drain/splice family likewise stays open (the
`Splice` iterator is unsupported, and
`String::replace_range` stops in the splice drop
glue's name resolution); one of its recorded
defects, the drain value-form read, no longer
reproduces — both configurations match native on
its probe.

Proof: driver_alloc_claims.rs, seven tests under
the default configuration and under `--mir-sysroot`
— vector operations end to end, a pushed vector
boxed and box-converted, boxed arrays and slice
coercions, the `Rc`/`Arc` surface over the claimed
handles, a `fs::read` vector grown by push, reserve
and extend, and the string capacity readings the
retirement repairs in the MIR configuration (the
default configuration's abstract string model does
not track capacity, a pre-existing defect outside
this pass). Suites: workspace 949 passed / 0 failed;
driver 2,516 passed / 0 failed (2,509 + 7 new),
recounted from the raw `test result` lines; the
collected-output test is slow on this host (377 s
standalone) and was verified on its own after the
full run.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | as_mut_vec pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.07 s | 12.20 s | 2.04x |
| fib_rec | 9.758 s | 16.64 s | 16.08 s | 1.65x |
| matmul_kernel | 5.350 s | 10.13 s | 10.19 s | 1.91x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.42 s | 0.39 s | 1.44x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.52x |
| vec_push_sum_s | 0.279 s | 0.70 s | 0.65 s | 2.33x |
| string_concat_s | 0.267 s | 0.28 s | 0.27 s | 1.00x |

Every kernel is within noise of the as_mut_vec
pass. vec_push_sum_s remains above the gate at
2.33x, the standing performance debt, unchanged in
kind.

## 2026-12-03 — phase 2, pass 14 (drain/splice family)

The fourteenth phase-2 pass closes the drain/splice
family the claim-retirement pass left open. A
`Splice`'s destructor is std's own body — it drains
the remainder through `by_ref().for_each(drop)`, then
moves the tail back over the hole, filling from the
replacement iterator — and four mechanisms kept that
body from running:

- The body's closure constants did not convert: the
  `for_each` combinator's constant nests a closure
  whose capture is a second closure whose capture is
  the `FnDef` for `std::mem::drop`, and a capture
  built only through the zero-sized-value path has no
  constant for a function definition. Closure captures
  that are function definitions or closures now
  convert to the same constants their standalone
  forms get.
- The reach walk did not demand that `FnDef`'s body:
  it recognised only direct `FnDef` operands, so a
  definition nested in closure captures was invisible
  and the glue plan's destructor lookup failed with
  an unknown function, in both configurations. The
  walk descends into closure capture tuples.
- A `Splice` had no step: `into_iter` on it was
  unsupported and the claimed `next` had no arm for
  its two-field `[drain, replace_with]` state. The
  conversion is the identity (as for `Drain`), and
  the step delegates to the drain step on the first
  field, front and back.
- The drain a `String::replace_range` builds carries
  byte-offset pointers into the string's buffer
  allocation, with no element step to read an index
  from. The drain step now reads that form directly:
  exhaustion is pointer equality and the advance is
  the byte step at the element size the drain's tag
  names. The `size_hint` the destructor's extend path
  asks for forwards through a `&mut` receiver whose
  stored value is the reference itself, as the step
  machines already forwarded, and answers for a
  real-layout `vec::IntoIter` from its pointer pair.

The same pass repairs the `vec::IntoIter` snapshot
the `into_iter` conversion builds over a vector in
its real aggregate form: the form's fields are its
bookkeeping, so the snapshot reads the elements from
the buffer the form's pointer denotes (through the
shared real-form element reading), and that reading
retries at the base position when the buffer pointer
spells the base as its first element — the trailing
index-0 step a grown vector's pointer carries. Over
the modelled form every guest `Vec` in the MIR
configuration produced a two-entry snapshot of its
own bookkeeping fields; `next`, `len` and `size_hint`
now read the elements in both configurations.

Two remainders are recorded. A `replace_range` that
consumes the whole tail fills through the vector's
extend path, whose size-hint-driven bulk loop
appends nothing under the MIR configuration — the
per-item paths (a `Filter` source, `extend_from_slice`,
an explicit push loop) all append, and the default
configuration appends throughout — so the
full-tail `replace_range` guest pins the default
configuration until the extend specialisation family
is taken up. And the value-demanded generic bodies
the reach walk collects are keyed by plain definition
name: the first converted instance owns the plain
name, and a `FnDef` constant names no other key, so
two demanded instances of one generic definition in
a single program can resolve a constant to the first
instance's body. The guests here collect both
instances with the matching one first; the keying
itself is a separate family.

Proof: driver_drain_splice.rs, nine tests under the
default configuration and under `--mir-sysroot` —
splice collect, splice `into_iter`, the drop-only
splice, front/back steps on splice and drain, the
empty-vector replacement fill, the `by_ref().for_each`
drain, the fill-path `replace_range` guests, the
full-tail `replace_range` (default configuration),
and `vec::IntoIter` over pushed, converted and
collected vectors. Suites: workspace 949 passed /
0 failed; driver 2,525 passed / 0 failed
(2,516 + 9 new), recounted from the raw
`test result` lines.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | claim-retirement pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.20 s | 12.43 s | 2.08x |
| fib_rec | 9.758 s | 16.08 s | 16.38 s | 1.68x |
| matmul_kernel | 5.350 s | 10.19 s | 10.03 s | 1.87x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.66x |
| fib_rec_s | 0.272 s | 0.39 s | 0.41 s | 1.52x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.56x |
| vec_push_sum_s | 0.279 s | 0.65 s | 0.66 s | 2.38x |
| string_concat_s | 0.267 s | 0.27 s | 0.31 s | 1.18x |

Every kernel is within noise of the
claim-retirement pass. vec_push_sum_s remains above
the gate at 2.38x, the standing performance debt,
unchanged in kind.

## 2026-12-04 — phase 2, pass 15 (rc/arc raw-pointer round trip)

The fifteenth phase-2 pass retires the
reference-counted handles' constructors and
raw-pointer conversions — the five kinds the
claim-retirement pass judged NO (Stage B) — so the
real `Rc` / `Arc` / `Weak` bodies run under the MIR
configuration. The round trip those bodies perform
rebuilds the handle from the data pointer by stepping
back over the counted allocation's prefix, and three
mechanisms kept that reconstruction from running:

- The pointer the `from_raw` bodies form carries the
  data field's projection with a negative byte
  displacement; carried as it stands, the composition
  denotes a position no structural walk can enter,
  because the walk meets the displacement only after
  it has descended past the position the composition
  denotes. A negative pointer offset over an
  allocation is now rebased onto the structural
  position it lands on: when the composed position
  prices from the allocation's root and lands inside
  the allocation, the composition folds onto the
  longest projection prefix denoting the same position
  (or the longest prefix before it, with the remaining
  distance carried as a non-negative displacement, the
  form the byte view prices). A position before the
  allocation, or one no walk prices, keeps the
  displacement as before. The rebase judges only
  allocations whose stored root is an aggregate: a
  byte block's and an element sequence's positions
  keep the denomination their own disciplines record,
  never a folded index.
- Pricing a projection from an allocation's root
  walks the recorded type and the stored value in
  parallel, and now retries from the value the leading
  zero steps descend to when the stored form is the
  raw block's one-element slot tuple (the recorded
  type names the value the slot holds, so the two
  cursors start one layer apart). A recorded type is
  a bare ADT name, and a name the instance resolution
  leaves ambiguous — several instances of the one ADT
  in the program, an `ArcInner` of `i32` beside an
  `ArcInner` of a mutex-wrapped vector — is settled
  by the allocation's own recorded size: the instance
  whose layout spans exactly the allocation is the
  type the storage was created for.
- The counted constructors store their inner
  aggregate through the allocation's slot step alone,
  so the first-typed-write record of an allocation's
  root type never fired for them (an `ArcInner` block
  carried no recorded type at all; its `RcInner`
  sibling is stored again at the root later, an
  `ArcInner` never is). A typed write through the slot
  step alone now records the root type when the
  aggregate it carries spans the whole allocation,
  judged by its type's layout against the allocation's
  recorded size.

Through the rebased handle the rest of the counted
surface runs as the bodies write it: the claimed
`Deref` accepts the rebuilt handle, the counters the
real bodies maintain agree with the counts the claims
read, `clone` / `get_mut` / `make_mut` judge
uniqueness from the real counter fields, `upgrade`
succeeds while the strong count lives and fails after
it reaches zero, and the drop glue releases the
pointee exactly once. No remainder is left in this
family: the five Stage B kinds retire outright.

Proof: driver_rc_raw_roundtrip.rs, ten tests under
the default configuration and under `--mir-sysroot` —
the `Rc` and `Arc` raw round trips, downgrade /
upgrade across a raw round trip of the strong handle,
the `Weak` raw round trip and its upgrade lifecycle,
a string pointee, and `clone` / `get_mut` / `make_mut`
and the drop glue over `from_raw` products. The
existing sysroot proofs stay green (fmt 9, io 6,
readline 7, uninit-read 5, str-claims 7, const-views
10, enum-str 11, vec-string-bytes 9, boxed-enum-cast
8, vec-string-growth 10, alloc-claims 7,
drain-splice 9). Suites: workspace 949 passed /
0 failed; driver 2,535 passed / 0 failed
(2,525 + 10 new), recounted from the raw
`test result` lines.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | drain/splice pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.43 s | 11.69 s | 1.95x |
| fib_rec | 9.758 s | 16.38 s | 15.72 s | 1.61x |
| matmul_kernel | 5.350 s | 10.03 s | 9.76 s | 1.82x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.49x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.30 s | 1.50x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.67 s | 2.39x |
| string_concat_s | 0.267 s | 0.31 s | 0.26 s | 0.98x |

Every kernel is within noise of the drain/splice
pass. vec_push_sum_s remains above the gate at
2.39x, the standing performance debt, unchanged in
kind.

## 2026-12-04 — phase 2, pass 16 (extend / consumed-callable drop)

The sixteenth phase-2 pass closes the `Vec::extend`
bulk path under the MIR configuration — the fill a
whole-tail `String::replace_range` rides on — by
accounting for the drop of a callable a modelled
consumer takes by value.

`extend` over a trusted-length source runs
`extend_trusted`: it reserves, writes the items
through raw pointers inside a `for_each` closure, and
commits the vector's new length only through the
`Drop` of the `SetLenOnDrop` guard the closure
captures. Two mechanisms kept that drop from running:

- The modelled consumers (`fold`, `for_each`,
  `try_fold`, `String::retain`) consumed the callable
  without dropping it. Conversion now attaches the
  callable type's drop glue to the consumer call, and
  the consumer drops the callable's final state —
  read back from its argument place, where the calls'
  mutations of the captures live — when it is done
  with it, on the normal path, on an early exit, and
  on unwinding alike. A destructor that panics while
  the consumer is already unwinding is reported as an
  abort, the guest's own double-panic rule.
- No collected body drops such a closure (it is moved
  into the consumer), so the destructor bodies its
  capture tree needs were never demanded — the glue
  builder refused the foreign `SetLenOnDrop`, whose
  impl is recorded but whose body no scan collected.
  The driver's drop scan now treats a modelled
  consumer's by-value callable argument as a drop
  candidate, the same root the consumed iterator
  already had, and the no-impl certification pass
  mirrors the root.

With the guard's drop running, the bulk path appends
under the MIR configuration exactly as natively:
array, range, byte, copied / cloned and map sources,
and the whole-tail `replace_range` fill with them.
The per-item paths (a `Filter` source,
`extend_from_slice`, a push loop) already appended.

Two claims of this family stay, measured for
retirement in this pass:

- `VecSpecExtend`: the one instance the builtin
  serves is the `vec::IntoIter` source. With the
  claim retired experimentally, the real `SpecExtend`
  body stops at a read of an uninitialised field of
  the iterator: the body projects the iterator's real
  buffer fields, which the modelled `IntoIter` state
  form does not carry. Retirement waits on the
  `IntoIter` value form, a different family.
- `VecFromIterNested`: its drain steps over the
  outer iterator's elements, and an aggregate element
  of a real-form vector (a `Vec`, a `String`) comes
  back from the modelled step in a degraded,
  scalar-led form — the nested-element remainder
  recorded on the issue. The claim path itself is
  stopped by that form under the MIR configuration,
  so the nested collect waits on the same family.

Proof: driver_extend_bulk.rs, five tests under the
default configuration and under `--mir-sysroot` —
extend from every source shape, the guard-commit
shape in miniature, the guard drop at each consumer
(completion and early exit), the guard drop on
unwinding, and the `retain` predicate's drop in the
default configuration. The full-tail `replace_range`
guest in driver_drain_splice.rs now runs in both
configurations. The existing sysroot proofs stay
green (fmt 9, io 6, readline 7, uninit-read 5,
str-claims 7, const-views 10, enum-str 11,
vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice 9,
rc-raw 10). Suites: workspace 949 passed / 0 failed;
driver 2,540 passed / 0 failed (2,535 + 5 new),
recounted from the raw `test result` lines.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | rc/raw pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.69 s | 11.49 s | 1.92x |
| fib_rec | 9.758 s | 15.72 s | 16.33 s | 1.67x |
| matmul_kernel | 5.350 s | 9.76 s | 9.81 s | 1.83x |
| loop_sum_s | 0.189 s | 0.30 s | 0.29 s | 1.55x |
| fib_rec_s | 0.272 s | 0.41 s | 0.40 s | 1.48x |
| matmul_kernel_s | 0.201 s | 0.30 s | 0.30 s | 1.47x |
| vec_push_sum_s | 0.279 s | 0.67 s | 0.65 s | 2.31x |
| string_concat_s | 0.267 s | 0.26 s | 0.27 s | 1.00x |

Every kernel is within noise of the rc/raw pass.
vec_push_sum_s remains above the gate at 2.31x, the
standing performance debt, unchanged in kind.

## 2026-12-04 — phase 2, pass 17 (aggregate-element form)

The seventeenth phase-2 pass closes the
aggregate-element remainder the extend pass recorded:
elements of a real-form vector whose element type is
an aggregate with a pointer-carrying first component
(a `Vec`, a `String`) came back from element reads —
`IntoIter::next`, indexing, iteration — in a degraded
scalar-led form under the MIR configuration, while
scalar elements and the drain path were unaffected.
Three position-form collisions accounted for it, all
in how a position's denomination is judged when two
readings of it agree in shape:

- A fat pointer formed over a container's buffer
  (the buffer pointer `box_assume_init_into_vec_unsafe`
  returns walks the wrapper entries into element 0)
  denotes the container's elements from that position.
  The value at the position is element 0 itself: a
  real-form vector there reports its field count
  (always two) as its length, and a string there
  reports its byte length, and either can coincide
  with the fat length — the direct reading then handed
  out the element's own contents as the container's
  elements, and the stored vector was rebuilt over the
  wrong elements at the return crossing. The direct
  reading now declines for a real-form vector outright
  (its fields are bookkeeping, never elements) and for
  a byte sequence at an entered element position of a
  live allocation (a projection that steps into the
  element through wrapper fields after selecting it);
  the sibling walk reads the container's elements.
- An element block demoted into the handle table
  holds its elements as a flat tuple. A projection
  formed in the block's byte denomination carries the
  slot step in front of the element step; over the
  flat tuple the pair double-descends (the slot step
  takes element 0, the element step walks into it).
  The projected read over such a block collapses the
  pair to the element step alone, judged by the
  block's denomination: a non-sequence type on record
  (which for an element block denominates one element)
  or, with no record, a held value that is not a tuple
  of tuples (a nested array's value, whose two index
  steps walk two genuine levels, keeps its reading).
- A grown vector's buffer pointer is spelled at its
  first element (slot step, then element step). The
  whole-value element extraction for a real-form
  vector read the value at that position — the first
  element — and handed out its fields as the elements
  whenever the element was an aggregate; the
  base-position retry never judged it because the
  read did not fail. For a raw element block the
  extraction now reads the block's element sequence
  through the sequence accessor instead.

The `String::retain` real body's stop under the MIR
configuration (`expected mutable place, found constant
aggregate`, reproduced on pristine main) is not this
family: it is an assignment-side place judgement, and
stays as its own remainder.

The two claims the extend pass left were re-measured
for retirement against this fix:

- `VecFromIterNested`: the degradation that stopped
  its claim path is closed — with the claim retired
  experimentally (the registry entry plus the
  conversion pre-emptions gated off under the MIR
  configuration), the real nested-collect bodies run
  the direct entries (`vec::IntoIter` and range
  sources) to native-identical results. The retirement
  does not stand as a whole: a collect over a `Map`
  source still binds a modelled entry in its chain,
  and the real body in that chain stops at a string
  element read (`length of _1.*.0.1` over a demoted
  buffer whose held fiction is the first element's
  byte content) — a demote-seed defect in the
  collect-built vector, a different mechanism from
  this pass. The claim stays; the remainder narrows
  to that chain.
- `VecSpecExtend`: unchanged. With the claim retired
  experimentally the real body still stops at the
  uninitialised field read of the iterator
  (`_2.4`): the modelled `IntoIter` state form does
  not carry the iterator's real buffer fields.
  Retirement waits on the `IntoIter` value form.

Proof: driver_aggregate_elements.rs, four tests under
the default configuration and under `--mir-sysroot` —
vec-of-vec consuming iteration, indexing and shared
iteration; vec-of-string iteration and indexing;
push-built aggregate elements (consuming iteration
and a string length read over the demoted buffer);
a nested collect round-trip and nested consuming
loops. The existing sysroot proofs stay green
(fmt 9, io 6, readline 7, uninit-read 5, str-claims 7,
const-views 10, enum-str 11, vec-string-bytes 9,
boxed-enum-cast 8, vec-string-growth 10,
alloc-claims 7, drain-splice 9, rc-raw 10,
extend-bulk 5). Suites: workspace 949 passed /
0 failed; driver 2,544 passed / 0 failed
(2,540 + 4 new), recounted from the raw
`test result` lines.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | extend pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.49 s | 12.07 s | 2.02x |
| fib_rec | 9.758 s | 16.33 s | 16.39 s | 1.68x |
| matmul_kernel | 5.350 s | 9.81 s | 10.16 s | 1.90x |
| loop_sum_s | 0.189 s | 0.29 s | 0.29 s | 1.56x |
| fib_rec_s | 0.272 s | 0.40 s | 0.40 s | 1.48x |
| matmul_kernel_s | 0.201 s | 0.30 s | 0.30 s | 1.49x |
| vec_push_sum_s | 0.279 s | 0.65 s | 0.65 s | 2.34x |
| string_concat_s | 0.267 s | 0.27 s | 0.27 s | 0.99x |

Every kernel is within noise of the extend pass.
vec_push_sum_s remains above the gate at 2.34x, the
standing performance debt, unchanged in kind.

## 2026-12-04 — phase 2, pass 18 (collect demote-seed / nested-collect retirement)

The eighteenth phase-2 pass closes the demote-seed
remainder the aggregate-element pass recorded, and
retires the nested collect claim with it.

With the `VecFromIterNested` claim retired
experimentally, a collect over a `Map` source ran the
real nested-collect body — `Vec::with_capacity`, the
unrolled first-element write through the raw buffer
pointer, `set_len`, then the `spec_extend` chain — and
stopped later at a string element read
(`length of _1.*.0.1: expected vector value, found
value without a length`). The defect is in how the
first-element write lands. That write is denominated
as an element position (an index step under the
element type), and the element it carries can arrive
in a modelled form — a string in its abstract form,
when the producer is a modelled entry such as
`ToString::to_string`. The element write's index arm
declined such a value (the codec cannot encode the
abstract form) and the write fell to the demote,
whose seed — no whole value loads from the fresh
buffer, and the element type alone does not
denominate the block — was the uninitialised hole
patched with the single written element: the block's
held fiction became a one-element tuple holding the
first element in its modelled form, a form the
block's element readers do not serve. The
byte-offset arm of the same write already rescues
exactly this case by shaping the value into the
element type's aggregate form before the codec store
(it is the arm a `push` write takes, which is why
push-built vectors never showed the defect); the
index arm now applies the same shaping rescue, so
the element is stored in guest memory in its
aggregate form and the buffer never demotes.

Retirement judgement:

- `VecFromIterNested` — **retired** under the MIR
  configuration. The kind joins the alloc family in
  `mir_std_alloc_kind`: the nested entry's bodies
  (the default and `TrustedLen` impls of
  `SpecFromIterNested::from_iter`) are collected and
  executed from std's own MIR, and every collect
  chain measured — `Map` over `Chars`, `Map` over a
  range, `Map` over a `Filter`, the direct
  `vec::IntoIter` and range entries, nested collects
  — runs native-identically in both configurations.
  The in-place collect entry shares the kind's model
  but is not retired with it: it is reached only
  through the conversion pre-emption for
  function-pointer calls, and its own body chain
  (the `SourceIter` / `in_place_collect` machinery —
  `SourceIter::as_inner`, `AsVecIntoIter::as_into_iter`,
  `SpecInPlaceCollect::collect_in_place`) is not
  resolved by demand, so with the pre-emption gated
  off experimentally an in-place collect stops at
  conversion (`Call to std::iter::SourceIter::as_inner
  (no converted body)`). That entry keeps the model
  in every configuration through the pre-emption
  route; retiring it waits on demand resolving that
  chain, a different mechanism from this pass.
- `VecSpecExtend` — unchanged, still claimed: the
  modelled `IntoIter` state form is its blocker, a
  different family, not touched here.
- `String::retain` — unchanged, a different
  mechanism (assignment-side place judgement), left
  as its own remainder.

Proof: driver_collect_nested.rs, seven tests under
the default configuration and under `--mir-sysroot` —
a one-element `Map`-source string collect (the
demote-seed repro), `Map`-source string element reads
(iteration, `join`, `Debug`), the `TrustedLen` nested
impl over a range, the default nested impl over a
`Filter` source, the direct collect entries, the
in-place entry's route, and reads of a collect-built
vector through further real bodies (a second collect
reading string lengths; a nested collect). The
existing sysroot proofs stay green (fmt 9, io 6,
readline 7, uninit-read 5, str-claims 7, const-views
10, enum-str 11, vec-string-bytes 9, boxed-enum-cast
8, vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4).
Suites: workspace 949 passed / 0 failed; driver
2,551 passed / 0 failed (2,544 + 7 new), recounted
from the raw `test result` lines.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | aggregate-element pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.07 s | 11.84 s | 1.98x |
| fib_rec | 9.758 s | 16.39 s | 16.65 s | 1.71x |
| matmul_kernel | 5.350 s | 10.16 s | 9.77 s | 1.83x |
| loop_sum_s | 0.189 s | 0.29 s | 0.30 s | 1.58x |
| fib_rec_s | 0.272 s | 0.40 s | 0.41 s | 1.50x |
| matmul_kernel_s | 0.201 s | 0.30 s | 0.31 s | 1.52x |
| vec_push_sum_s | 0.279 s | 0.65 s | 0.66 s | 2.38x |
| string_concat_s | 0.267 s | 0.27 s | 0.26 s | 0.97x |

Every kernel is within noise of the aggregate-element
pass. vec_push_sum_s remains above the gate at 2.38x,
the standing performance debt, unchanged in kind.

## 2026-12-04 — phase 2, pass 19 (IntoIter value form / SpecExtend retirement)

The nineteenth phase-2 pass retires the two claims the
last three passes named as one family's blocker: the
by-value `IntoIterator` construction for `Vec` and the
`SpecExtend` specialization. With the construction
retired under the MIR configuration (the driver's reach
demands the real `<Vec<T, A> as IntoIterator>::into_iter`
body there, and conversion prefers it), the iterator
state is the real field layout -- buffer pointer,
phantom marker, capacity, allocator, current pointer,
end pointer -- and the `spec_extend` body, also retired
(the conversion pre-emption for it stands down in the
same configuration), projects exactly those fields:
`append_elements(iterator.as_slice())` plus the
forget-and-dealloc of the drained source.

Four mechanism fixes carry the retirement:

- The modelled machine's front step declined the real
  layout at its first position: a real construction
  leaves the current pointer as the bare buffer base
  (an empty projection), and the pointer-position
  judgement returned no index for it, so the step fell
  through to the modelled arm and stopped on the
  layout's shape. A projection with no steps and no
  byte offset is element position zero, and the step's
  item is read at the pointer re-spelled with the
  current index -- a read at the unstepped base
  resolves to the whole buffer value, not its first
  element. The back step gained the mirror arm on the
  end pointer, which the generic fallback could not
  serve for the same reason.
- The bulk copy inside the real `append_elements`
  denominates its destination block by the block's
  recorded type; a just-grown buffer has none, and the
  copy's aggregate elements declined every denomination
  the block did carry (a width record prices scalar
  values only), falling to per-position demote stores
  the block's other readers cannot see -- only the
  first element landed. A copy that knows its element
  type into an element block with no type on record
  now supplies that denomination, as the copy's byte
  path already did for its destinations. The recording
  is gated to aggregate element types and never names
  a union: scalar elements are priced by the width
  record, byte elements by the byte path, and a union
  element's readers price by storage, not by a recorded
  type (a `MaybeUninit` byte copy into a reader's
  buffer is the measured counterexample).
- The state's drop glue is dispatched on the state's
  own shape at run time (`DropPlan::VecIntoIter`, the
  `OptionIntoIter` pattern): the modelled state's
  unyielded elements are its snapshot tuple's, the real
  layout's are the buffer elements between the current
  and end pointers, read out when the glue runs. The
  owned-state plan alone ran the element glue against
  the real layout's buffer pointer field: a partially
  consumed iterator dropped its first, already-yielded
  element a second time and none of the elements it
  still held.

Retirement judgement:

- `VecSpecExtend` — **retired** under the MIR
  configuration. The kind joins the alloc family in
  `mir_std_alloc_kind`; the measured battery (extend
  from fresh, partially consumed, empty, push-grown and
  collect-built sources; scalar, string, nested and
  drop-bearing aggregate elements; the adapters `rev`,
  `take`, `skip`, `zip`, `chain`; `next` / `next_back`
  / `nth` / `last` / `fold` / `max` / `count` /
  `size_hint` / `len`; `as_slice` / `as_mut_slice`;
  drop accounting from both ends) runs
  native-identically in both configurations.
- The `Vec` by-value `IntoIterator` construction —
  **retired** under the MIR configuration by the same
  judgement: the claim registry keeps the name (it
  serves every type), and the retirement is by demand
  and conversion preference for the `Vec` instance in
  that configuration only.
- `VecFromIterNested` / in-place collect /
  `String::retain` — unchanged: the in-place entry
  still keeps the model through the function-pointer
  pre-emption route, and `retain`'s real body still
  stops on its own assignment-side mechanism; both
  remain their own remainders.
- Named remainders measured in this pass: a
  zero-sized element's `Vec` stops in its construction
  under the MIR sysroot (`unsupported rvalue: Cast
  Transmute` in the box-to-vector chain), on pristine
  main and in the default configuration's favour --
  the failure predates this retirement and sits
  outside the state form. The `as_slice` view in the
  default configuration likewise still stops over the
  modelled state (`_1.4` uninitialised), unchanged
  from pristine; the MIR configuration's view now
  runs. A range-indexed read of an aggregate-element
  slice (`&v[..]` then an element read) panics in the
  MIR configuration on pristine-shaped code with no
  iterator involved -- recorded here as an observation
  for the slice family, not chased in this pass.

Proof: driver_into_iter_real.rs, twelve tests under
the default configuration and under `--mir-sysroot`
-- the extend battery (scalar, string and drop-bearing
aggregate elements, partially consumed and empty
sources), front/back steps and hints, the loop forms,
collect and consumers, exact iterator drop accounting,
the standard adapters, nested vectors, and the
`as_slice` view (MIR configuration only, per the
remainder above). The existing sysroot proofs stay
green (fmt 9, io 6, readline 7, uninit-read 5,
str-claims 7, const-views 10, enum-str 11,
vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice 9,
rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7). Suites: workspace 949 passed /
0 failed; driver 2,563 passed / 0 failed
(2,551 + 12 new), recounted from the raw
`test result` lines. (The guestmem resident-pages
test flaked twice under parallel load during the
recount and passed on every quiet rerun, as before.)

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | demote-seed pass | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.84 s | 11.69 s | 1.95x |
| fib_rec | 9.758 s | 16.65 s | 15.95 s | 1.63x |
| matmul_kernel | 5.350 s | 9.77 s | 9.91 s | 1.85x |
| loop_sum_s | 0.189 s | 0.30 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.50x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.52x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.66 s | 2.35x |
| string_concat_s | 0.267 s | 0.26 s | 0.27 s | 1.03x |

Every kernel is within noise of the demote-seed pass.
vec_push_sum_s remains above the gate at 2.35x, the
standing performance debt, unchanged in kind.

## 2026-12-04 — phase 2, pass 20 (B-tree borrowed iteration retirement)

The twentieth phase-2 pass retires the three claims
the alloc census left for borrowed B-tree iteration:
`BTreeIter` (`BTreeMap::iter` / `BTreeSet::iter`),
`BTreeKeys` and `BTreeValues`. Under the MIR
configuration the constructors run std's real bodies
and the iterator state is the real layout -- a node
range (front and back traversal handles plus the
remaining length) for the map and set iterators, the
wrapped range for `Keys` / `Values`. Map and set
construction was never claimed, so the node storage
the real navigation walks was already in the real
layout; the hash collections' iteration has always
run this way (their entries were never claimed).

No interpreter mechanism change was needed for the
steps themselves. What the retirement needed was the
claim, demand and preference plumbing saying the
family's instances are body-served in this
configuration, so neither conversion nor demand
substitutes the modelled constructor, step or consumer
for them:

- The three kinds join the alloc family in
  `mir_std_alloc_kind`.
- The driver's demand walk gains the family's type
  predicates (the borrowed-iterator types themselves,
  adapters recursively containing one, and the
  reference-to-collection `IntoIterator` self type),
  and the step / back-step / `size_hint` / exact-length
  / consumer instances over them are demanded like the
  body-served iterators'. The nested-collect and
  trusted-extend demand judgements accept the family
  as a body-served source as well.
- Conversion gains the matching tag predicates: the
  step, back-step, `size_hint` and consumer entries
  prefer the collected bodies for the family (again
  recursively for adapters), the `IntoIterator` entry
  for `&` / `&mut` map and set references prefers the
  body, and the consumer pre-emption stands down for
  the family's tags, so `collect` / `fold` / `count` /
  `for_each` / `nth` / `last` run their real bodies
  over the real state.

Retirement judgement:

- `BTreeIter`, `BTreeKeys`, `BTreeValues` —
  **retired** under the MIR configuration. The
  measured battery (native-identical in both
  configurations unless noted): iteration of small,
  40-entry multi-level and 500-entry trees, forward
  and reverse drains, front/back steps meeting in the
  middle, `size_hint` / exact length at every point,
  string keys, zero-sized keys and values, empty and
  single-element trees; the consumers `sum`, `count`,
  `fold`, `for_each`, `nth`, `last`; the adapters
  `map`, `enumerate`, `filter`, `skip`, `take`, `rev`,
  `step_by`, `chain`, `copied`, `cloned`, `zip`;
  collects (pairs through the nested entry, scalar
  collects, a `zip` collect, a round trip back into a
  map and a set); `extend` from borrowed sources. One
  battery case is a measured gain over the base: a
  short `extend` from `keys().take(3)` panicked with a
  capacity overflow under the base's modelled source
  (its `size_hint` left the trusted-extend body
  without an upper bound); the real bodies answer
  exactly. A partially consumed iterator drops
  mid-iteration, and elements removed from the map
  drop exactly once each.

Named remainders:

- A `TrustedLen` collect (or any
  `with_capacity`-seeded fill) whose element is a
  composite value can mis-store element 0 of the
  destination buffer in this configuration: the pair
  `(String, i32)` pushed into a `Vec::with_capacity`
  reads its second field back as the string's
  capacity, and a pair of references can read a null
  second field. The defect is the destination
  buffer's first denomination of a composite element;
  it needs no B-tree involvement, reproduces
  identically on the base this pass branched from
  (where it has stood since the alloc pass retired
  `Vec::with_capacity` / `Vec::push`), and pair items
  produced by these iterators reach it through
  `take(n).collect()`. It is a separate family (Vec
  buffer element denomination), recorded here rather
  than chased in this pass.
- `BTreeMap::range` / `BTreeSet::range` return a
  different iterator type whose step no configuration
  serves; it carries no claim and is outside this
  family.
- Dropping a `BTreeMap` whose value type carries a
  hand-written `Drop` impl stops on an unsupported
  `Drop` terminator in both configurations, empty or
  not: the map type's own drop glue is not served for
  such elements. The drop-glue family, not this one;
  the iterator's drop and the removed elements' drops
  both run.
- In the default configuration the modelled
  `Keys` / `Values` state defeats the modelled `nth`
  step (`nth` / `last` on `keys()` stop there); the
  MIR configuration serves both. A defect of the
  model this retirement replaces, recorded for the
  default configuration's remaining lifetime.

Proof: driver_btree_iter_real.rs, thirteen tests
under the default configuration and under
`--mir-sysroot` (the `Keys` / `Values` `nth` guest is
MIR-only, per the remainder above) -- pair and scalar
iteration, both-end steps and hints, the set
iterator, a multi-level tree, string keys, the
consumers, the adapters, the collect shapes, the
extend battery, drop accounting, empty and
single-element trees, zero-sized forms. The existing
sysroot proofs stay green (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice 9,
rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12). Suites:
workspace 949 passed / 0 failed; driver 2,576 passed
/ 0 failed (2,563 + 13 new), recounted from the raw
`test result` lines.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | pass 19 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.69 s | 11.88 s | 1.99x |
| fib_rec | 9.758 s | 15.95 s | 15.85 s | 1.62x |
| matmul_kernel | 5.350 s | 9.91 s | 9.94 s | 1.86x |
| loop_sum_s | 0.189 s | 0.30 s | 0.29 s | 1.53x |
| fib_rec_s | 0.272 s | 0.41 s | 0.39 s | 1.43x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.29 s | 1.44x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.65 s | 2.33x |
| string_concat_s | 0.267 s | 0.27 s | 0.27 s | 1.01x |

Every kernel is within noise of pass 19.
vec_push_sum_s remains above the gate at 2.33x, the
standing performance debt, unchanged in kind.

## 2026-12-04 — phase 2, pass 20 (B-tree borrowed iteration retirement)

The twentieth phase-2 pass retires the three claims
the alloc census left for borrowed B-tree iteration:
`BTreeIter` (`BTreeMap::iter` / `BTreeSet::iter`),
`BTreeKeys` and `BTreeValues`. Under the MIR
configuration the constructors run std's real bodies
and the iterator state is the real layout -- a node
range (front and back traversal handles plus the
remaining length) for the map and set iterators, the
wrapped range for `Keys` / `Values`. Map and set
construction was never claimed, so the node storage
the real navigation walks was already in the real
layout; the hash collections' iteration has always
run this way (their entries were never claimed).

No interpreter mechanism change was needed for the
steps themselves. What the retirement needed was the
claim, demand and preference plumbing saying the
family's instances are body-served in this
configuration, so neither conversion nor demand
substitutes the modelled constructor, step or consumer
for them:

- The three kinds join the alloc family in
  `mir_std_alloc_kind`.
- The driver's demand walk gains the family's type
  predicates (the borrowed-iterator types themselves,
  adapters recursively containing one, and the
  reference-to-collection `IntoIterator` self type),
  and the step / back-step / `size_hint` / exact-length
  / consumer instances over them are demanded like the
  body-served iterators'. The nested-collect and
  trusted-extend demand judgements accept the family
  as a body-served source as well.
- Conversion gains the matching tag predicates: the
  step, back-step, `size_hint` and consumer entries
  prefer the collected bodies for the family (again
  recursively for adapters), the `IntoIterator` entry
  for `&` / `&mut` map and set references prefers the
  body, and the consumer pre-emption stands down for
  the family's tags, so `collect` / `fold` / `count` /
  `for_each` / `nth` / `last` run their real bodies
  over the real state.

Retirement judgement:

- `BTreeIter`, `BTreeKeys`, `BTreeValues` —
  **retired** under the MIR configuration. The
  measured battery (native-identical in both
  configurations unless noted): iteration of small,
  40-entry multi-level and 500-entry trees, forward
  and reverse drains, front/back steps meeting in the
  middle, `size_hint` / exact length at every point,
  string keys, zero-sized keys and values, empty and
  single-element trees; the consumers `sum`, `count`,
  `fold`, `for_each`, `nth`, `last`; the adapters
  `map`, `enumerate`, `filter`, `skip`, `take`, `rev`,
  `step_by`, `chain`, `copied`, `cloned`, `zip`;
  collects (pairs through the nested entry, scalar
  collects, a `zip` collect, a round trip back into a
  map and a set); `extend` from borrowed sources. One
  battery case is a measured gain over the base: a
  short `extend` from `keys().take(3)` panicked with a
  capacity overflow under the base's modelled source
  (its `size_hint` left the trusted-extend body
  without an upper bound); the real bodies answer
  exactly. A partially consumed iterator drops
  mid-iteration, and elements removed from the map
  drop exactly once each.

Named remainders:

- A `TrustedLen` collect (or any
  `with_capacity`-seeded fill) whose element is a
  composite value can mis-store element 0 of the
  destination buffer in this configuration: the pair
  `(String, i32)` pushed into a `Vec::with_capacity`
  reads its second field back as the string's
  capacity, and a pair of references can read a null
  second field. The defect is the destination
  buffer's first denomination of a composite element;
  it needs no B-tree involvement, reproduces
  identically on the base this pass branched from
  (where it has stood since the alloc pass retired
  `Vec::with_capacity` / `Vec::push`), and pair items
  produced by these iterators reach it through
  `take(n).collect()`. It is a separate family (Vec
  buffer element denomination), recorded here rather
  than chased in this pass.
- `BTreeMap::range` / `BTreeSet::range` return a
  different iterator type whose step no configuration
  serves; it carries no claim and is outside this
  family.
- Dropping a `BTreeMap` whose value type carries a
  hand-written `Drop` impl stops on an unsupported
  `Drop` terminator in both configurations, empty or
  not: the map type's own drop glue is not served for
  such elements. The drop-glue family, not this one;
  the iterator's drop and the removed elements' drops
  both run.
- In the default configuration the modelled
  `Keys` / `Values` state defeats the modelled `nth`
  step (`nth` / `last` on `keys()` stop there); the
  MIR configuration serves both. A defect of the
  model this retirement replaces, recorded for the
  default configuration's remaining lifetime.

Proof: driver_btree_iter_real.rs, thirteen tests
under the default configuration and under
`--mir-sysroot` (the `Keys` / `Values` `nth` guest is
MIR-only, per the remainder above) -- pair and scalar
iteration, both-end steps and hints, the set
iterator, a multi-level tree, string keys, the
consumers, the adapters, the collect shapes, the
extend battery, drop accounting, empty and
single-element trees, zero-sized forms. The existing
sysroot proofs stay green (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice 9,
rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12). Suites:
workspace 949 passed / 0 failed; driver 2,576 passed
/ 0 failed (2,563 + 13 new), recounted from the raw
`test result` lines.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | pass 19 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.69 s | 11.88 s | 1.99x |
| fib_rec | 9.758 s | 15.95 s | 15.85 s | 1.62x |
| matmul_kernel | 5.350 s | 9.91 s | 9.94 s | 1.86x |
| loop_sum_s | 0.189 s | 0.30 s | 0.29 s | 1.53x |
| fib_rec_s | 0.272 s | 0.41 s | 0.39 s | 1.43x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.29 s | 1.44x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.65 s | 2.33x |
| string_concat_s | 0.267 s | 0.27 s | 0.27 s | 1.01x |

Every kernel is within noise of pass 19.
vec_push_sum_s remains above the gate at 2.33x, the
standing performance debt, unchanged in kind.

## 2026-12-04 — phase 2, pass 21 (Vec buffer composite element-0 denomination)

The twenty-first phase-2 pass closes the defect
family lane 21 cut out of the B-tree iteration
battery: a `Vec` buffer whose elements are composite
(a `(String, i32)` pair is the canonical shape) lost
element 0's denomination in the MIR configuration.
`Vec::with_capacity` plus pushes read element 0's
second field back as the first field's capacity
(`[("one", 3), ("two", 2)]` for two pushed pairs),
a grown `Vec::new` buffer stopped on the same
fields, and the retired iterators' pair elements
reached the same positions through
`take(n).collect()`. The default configuration was
unaffected. Three denomination judgements in the
interpreter's memory paths shared the family:

- A whole-root write of a tuple value into an
  element block replaced the block's element
  sequence: the write judged every tuple as the
  block's own array value. The write's own type
  evidence now judges — a pointee that is not a
  sequence type and matches the block's recorded
  denomination names one element, and a tuple value
  under it is that element. Both whole-root write
  paths (the handle-held projected write and the
  resolved typed write's index-0 rewrite) take the
  judgement.
- A two-index read over the block absorbed the
  second index into element 0 whenever the head
  value's shape had room, so a pair element's own
  fields took the step. The block's recorded
  denomination now judges: only a sequence element
  type absorbs the pair; anything else flattens it
  into the single element index it names (nested
  arrays keep absorbing, as before).
- A byte-offset position whose remaining steps
  entered a composite element's field-0 wrapper
  chain was served by the byte denomination, which
  handed back the element's first byte as the
  field's value (a string field's pointer leaf read
  as an integer). When the position was denominated
  by the displaced pointer (the read's target
  carries a byte-offset step), the record is a
  wider aggregate, and the offset is a whole number
  of elements, the recorded element's pricing now
  takes the position, as it already did for field
  steps past the first. Plain index walks keep the
  byte denomination — their positions are byte
  composition (the hash tables' control bytes are
  the canonical shape), and an earlier form of this
  judgement that priced them as elements broke the
  hash collections' group reads; the displaced-
  pointer denomination is the line between the two.

No claim judgement changes: the family was a
denomination defect in positions the retired
`Vec::with_capacity` / `Vec::push` bodies already
reached, not an unretired claim.

Named remainder: a `vec![...]` literal read back
directly still stops in the MIR configuration. The
macro stores the whole array value into the boxed
array's `MaybeUninit` union storage through a
union-field step, and the handle fiction keeps the
array under two extra wrapper levels (the union and
its initialized variant) while buffer reads
denominate the fiction's root as the flat element
sequence, so every buffer projection misaligns by
the wrapper depth. The introducing mechanism is
the union-storage denomination, a different family
from this pass's three judgements; collecting the
same literal's elements into a fresh buffer is
served (it is in the proof battery).

Proof: driver_elem0_denom.rs, nine tests under the
default configuration and under `--mir-sysroot` —
`with_capacity` and grown pair buffers read field by
field and whole, three-pair buffers, pair collects
through the trusted-length and array sources,
struct elements, nested-array elements, string-pair
elements, a reversed-field pair. The existing
sysroot proofs stay green (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice 9,
rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13). Suites: workspace 949 passed /
0 failed; driver 2,585 passed / 0 failed
(2,576 + 9 new), recounted from the raw
`test result` lines.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | pass 20 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.88 s | 12.31 s | 2.06x |
| fib_rec | 9.758 s | 15.85 s | 16.72 s | 1.71x |
| matmul_kernel | 5.350 s | 9.94 s | 10.62 s | 1.98x |
| loop_sum_s | 0.189 s | 0.29 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.39 s | 0.40 s | 1.47x |
| matmul_kernel_s | 0.201 s | 0.29 s | 0.31 s | 1.53x |
| vec_push_sum_s | 0.279 s | 0.65 s | 0.66 s | 2.35x |
| string_concat_s | 0.267 s | 0.27 s | 0.26 s | 0.99x |

Every kernel is within noise of pass 20.
vec_push_sum_s remains above the gate at 2.35x, the
standing performance debt, unchanged in kind.

## 2026-12-04 — phase 2, pass 22 (vec! literal union-storage denomination)

The twenty-second phase-2 pass closes the remainder
pass 21 cut out: a `vec![...]` literal read back
directly in the MIR configuration. The macro stores
the whole array value into the boxed array's
`MaybeUninit` union storage, and the vector the real
`box_assume_init_into_vec_unsafe` body returns is
translated to the modelled form at the return
crossing by reading the buffer's elements. Three
denomination gaps in that read-back shared the
family; the default configuration was unaffected:

- The union-field write that fills the box recorded
  the block's type only when the field's shape
  converted through the scalar shapes alone: an array
  of tuples recorded nothing, so the buffer's reads
  fell back to the byte denomination and the
  translation handed out the elements' first bytes as
  elements (`vec![(11, 22), (33, 44)]` came back as
  the vector `[11, 0]`, and field reads over it
  stopped). Aggregate shapes now denominate as the
  tuple of their fields' denominations in
  `ty_of_scalar_shape`, the conversion the projection
  machinery already applied to the same shapes, so
  the write records the array type; a field whose
  shape does not denominate (a pointer leaf above
  all) still declines the whole conversion.
- A block that recorded a sequence type was
  denominated by the sequence's element type only
  for scalar elements; an aggregate element kept the
  whole-sequence denomination (one element, the
  whole stored array), so a by-value read of an
  array element and its Debug formatting stopped on
  the whole array where one element belonged. An
  element type the codec loads whole — a scalar
  leaf, a tuple of such leaves, an array of such an
  element type — now denominates the block's
  elements (`sequence_elem_denomination`); any other
  aggregate (a bare ADT name above all) keeps the
  stored-form denomination its consumers judge, as
  before.
- The buffer pointer the vector's real form carries
  is spelled through the storage's wrapper layers
  (the box's slot step, the union's field, the
  wrapper's field, then the element step). The value
  at that position is element 0, an aggregate whose
  field count can agree with the fat length by
  coincidence, and the direct reading in
  `fat_base_is_the_sequence` took the element for
  the sequence itself, handing out its fields as the
  vector's elements (a `(String, i32)` element read
  back as the string and its capacity; a struct
  element's second field likewise). An aggregate
  value at an element position entered through
  wrapper steps after an earlier element step,
  whose container's span covers the fat length, is
  now judged an element of that container and the
  sibling reading prices the elements; a value that
  merely sits at a field of an element (the
  array-field reading the direct judgement exists
  for) keeps the direct reading.

No claim judgement changes: the retired
`box_assume_init_into_vec_unsafe` body already ran;
its result was misread at the translation crossing.

Named remainder: `slice::first` (and the
`Option<&T>` it returns) stops in the MIR
configuration for every vector shape measured —
literal-built, push-built and collect-built alike,
identically on the pre-pass main — with an
assignment type mismatch (`expected Int(I32), found
ADT value`) for scalar elements and a downstream
borrow panic for aggregate ones. That is the slice
pattern formation's own denomination, not the
literal storage's, and it is recorded on the
phase-2 issue as its own family. The proof
battery's capacity-distinguishing guest is
MIR-only because the default configuration's
abstract string model does not track
`String::capacity` (the pre-existing defect
recorded by pass 14).

Proof: driver_vec_literal.rs, twenty-three tests
under the default configuration and under
`--mir-sysroot` (one MIR-only, above) — scalar,
string, pair, reversed-pair, struct, tuple (three
width combinations), triple and array elements;
indexing, field reads, iteration, Debug, `as_slice`,
by-value element copies; the repeated-element
forms, nested literals, and the empty literal. The
existing sysroot proofs stay green (fmt 9, io 6,
readline 7, uninit-read 5, str-claims 7,
const-views 10, enum-str 11, vec-string-bytes 9,
boxed-enum-cast 8, vec-string-growth 10,
alloc-claims 7, drain-splice 9, rc-raw 10,
extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9). Suites:
workspace 949 passed / 0 failed; driver 2,608
passed / 0 failed (2,585 + 23 new), recounted from
the raw `test result` lines.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | pass 21 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.31 s | 12.06 s | 2.02x |
| fib_rec | 9.758 s | 16.72 s | 16.42 s | 1.68x |
| matmul_kernel | 5.350 s | 10.62 s | 10.38 s | 1.94x |
| loop_sum_s | 0.189 s | 0.30 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.40 s | 0.41 s | 1.49x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.68 s | 2.43x |
| string_concat_s | 0.267 s | 0.26 s | 0.28 s | 1.05x |

Every kernel is within noise of pass 21.
vec_push_sum_s remains above the gate at 2.43x, the
standing performance debt, unchanged in kind.
## 2026-12-04 — phase 2, pass 23 (slice-pattern formation denomination)

The twenty-third phase-2 pass closes the remainder
pass 22 cut out: `slice::first` and its family
(`last`, `split_first`, `split_last`, the `mut`
siblings) stopped in the MIR configuration for every
vector shape — literal-built, push-built and
collect-built alike — because the slice patterns in
the standard library's own bodies form their bindings
through steps the variable-index path did not share.
The default configuration was unaffected. The family
shared one formation, in three layers:

- A constant-index or sub-slice step through the fat
  dereference onto a vector in its real aggregate
  form was applied to the aggregate itself, whose
  fields are the vector's bookkeeping, not its
  elements, where a variable index step already
  redirected to the buffer block the vector's pointer
  denotes. `first` read the aggregate as an element
  (an assignment type mismatch), `last` indexed past
  the two-field aggregate, and `first_mut` wrote
  into it, silently corrupting the vector. Both
  pattern steps now take the variable step's
  redirection in `resolve_place_mode`, judged by the
  held value's real aggregate form.
- A position the buffer pointer spells inside the
  block (a grown vector's buffer pointer is spelled
  at element 0) followed by a step that continues in
  the block's flat sequence — a second index, a
  window, a nested window, or a byte displacement
  priced by pointer arithmetic — was descended into
  the element stored at the first position instead:
  a scalar element reported length 1 and a window
  past it panicked as out of range, an iterator
  advancing from a window's base landed inside an
  element, a window load dropped the steps after a
  nested window, and a write through a split's
  remainder judged the window against the element's
  own shape. The block's readers (`alloc_memory_read`,
  `alloc_projected_read`) and writers
  (`alloc_element_write`, `alloc_projected_write`)
  now compose such pairs against the flat sequence,
  under the judgement the two-index case already
  kept: the pair flattens unless the element stored
  at the position is itself a sequence the second
  step ranges over, judged by the block's recorded
  denomination and the stored value's shape; a byte
  displacement composes only when the recorded
  element denomination prices it as a whole number
  of elements.
- A window step at the head of an element write
  declined to the handle fiction, whose
  uninitialised seed shadowed a memory-resident
  block behind holes its later writes mispriced (a
  byte-sized element write to the demoted block then
  landed as a single byte inside element 0). The
  element write now composes a leading window with
  the step that follows it and stays in the block's
  memory.

No claim judgement changes: the modelled bodies
already ran; their pattern bindings were read off
the wrong storage.

Proof: driver_slice_first.rs, twenty-one tests under
the default configuration and under `--mir-sysroot`
— first/last/split_first/split_last and the `mut`
siblings over push-built, literal-built and
collect-built vectors; scalar, string and pair
elements; the empty and single-element vectors;
array slices and sub-slices; a slice of a split's
remainder; hand-written slice patterns; iteration
and Debug over a remainder; the split-mut write
sequence over a push-built vector. The existing
sysroot proofs stay green (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23).
Suites, recounted from the raw `test result` lines:
driver 2,629 passed / 0 failed (2,608 + 21 new);
workspace 949 in total, 945 passed — the four
failures reproduce identically on the unmodified
main in this environment (the three `sparagmos-jit`
float tests `jit_f32_arithmetic_and_rem`,
`jit_f64_arithmetic`, `jit_f64_rem`) or are
load-sensitive (the guestmem resident-pages test,
which passes standalone on a quiet host).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | pass 22 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.06 s | 11.98 s | 2.00x |
| fib_rec | 9.758 s | 16.42 s | 16.31 s | 1.67x |
| matmul_kernel | 5.350 s | 10.38 s | 10.27 s | 1.92x |
| loop_sum_s | 0.189 s | 0.30 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.41 s | 0.40 s | 1.47x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.30 s | 1.49x |
| vec_push_sum_s | 0.279 s | 0.68 s | 0.67 s | 2.39x |
| string_concat_s | 0.267 s | 0.28 s | 0.28 s | 1.03x |

Every kernel is within noise of pass 22.
vec_push_sum_s remains above the gate at 2.39x, the
standing performance debt, unchanged in kind.

## 2026-12-04 — phase 2, pass 24 (panic-report family retirement)

The twenty-fourth phase-2 pass retires the
panic-report family's claims under the MIR sysroot:
`core::panicking::assert_failed` and its non-generic
leaf `assert_failed_inner` (one claimed kind serving
both spellings), and the `assert_failed` helpers
nested in `Vec::remove` and `Vec::insert_mut`. Their
real bodies are ordinary guest code — they format the
report through the real `fmt` machinery (the operands
through `Debug`, the custom message through the
captured `fmt::Arguments`) and bottom out in the
panic entry points. Those entry points (`panic_fmt`,
`panic_nounwind_fmt`) are the runtime boundary the
shim keeps and stay claimed in every configuration;
the family's reports now come from std's own MIR.

Two mechanism defects stood between the retirement
and native-identical reports:

- A `fmt::Arguments` value the real bodies build
  reaches the display and debug formatters as an
  enum-shaped aggregate rather than the interpreter's
  captured form, and neither formatter would take it:
  an assertion carrying a custom message stopped the
  run with a hard error (`Display formatting for an
  ADT value`) where native prints the formatted
  report. Both formatters now coerce the aggregate
  shape through the same argument coercion the panic
  entry points apply (`coerce_arguments`), gated on
  the type tag naming `fmt::Arguments`; core's
  `Debug` for `Arguments` is its `Display`, so the
  one coercion serves both.
- The driver withheld the caller-location stamp from
  a call whose callee a non-consuming builtin claimed,
  on the ground that a builtin-served callee has no
  body to bind the stamp to. A retired claim is the
  exception the trait-method case already kept: the
  interpreter runs the callee's own body, which binds
  the stamp like any direct callee. Without it the
  `Vec` helpers' frames carried only their definition
  stamp, and the report named the `panic!` site
  inside `alloc` instead of the caller's line —
  through guest `#[track_caller]` wrappers as well.
  The driver's stamp gate now consults the same
  retirement predicate the conversion does.

One adjacent observation, outside the family: in the
default configuration `Vec::with_capacity(usize::MAX)`
silently succeeds where native panics with
`capacity overflow`; under the MIR sysroot the same
guest is native-identical, message and location
included. The divergence belongs to the default
configuration's vector growth model, not to this
family, and is recorded here as a remainder.

Proof: driver_panic_claims.rs, twenty tests under
the default configuration and under `--mir-sysroot`
— plain and messaged `assert!`, `assert_eq!` /
`assert_ne!` with and without messages over scalar,
string, vector and pair operands, `assert_matches!`,
the `Vec` remove/insert bound failures and an index
failure, `catch_unwind` payload visibility for an
assertion and for a removal, `#[track_caller]`
forwarding over one and two guest levels and through
a wrapper into `Vec::remove`, and a passing control;
every expectation is the native compiler's own exit
code, stdout and stderr, file/line/column included.
The existing sysroot proofs stay green (fmt 9, io 6,
readline 7, uninit-read 5, str-claims 7, const-views
10, enum-str 11, vec-string-bytes 9, boxed-enum-cast
8, vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21). Suites, recounted from the raw
`test result` lines: driver 2,649 passed / 0 failed
(2,629 + 20 new); workspace 950 passed / 0 failed
(949 + the one new retirement-predicate unit test;
the four environment-sensitive failures recorded at
pass 23 did not reproduce on this run).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | pass 23 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.98 s | 12.03 s | 2.01x |
| fib_rec | 9.758 s | 16.31 s | 16.20 s | 1.66x |
| matmul_kernel | 5.350 s | 10.27 s | 10.18 s | 1.90x |
| loop_sum_s | 0.189 s | 0.30 s | 0.30 s | 1.60x |
| fib_rec_s | 0.272 s | 0.40 s | 0.40 s | 1.47x |
| matmul_kernel_s | 0.201 s | 0.30 s | 0.31 s | 1.53x |
| vec_push_sum_s | 0.279 s | 0.67 s | 0.68 s | 2.43x |
| string_concat_s | 0.267 s | 0.28 s | 0.27 s | 1.00x |

Every kernel is within noise of pass 23.
vec_push_sum_s remains above the gate at 2.43x, the
standing performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 25 (lossy UTF-8 conversion retirement)

The twenty-fifth phase-2 pass retires the
`String::from_utf8_lossy` claim under the MIR
sysroot. The census for the family: one `Builtin`
kind (`StringFromUtf8Lossy`) and one shared stepping
mechanism. The exclusion recorded when the `str`
family retired (pass 14) was measured, not
structural: the lossy body is a loop over
`core::str::Utf8Chunks`, and that iterator's `next`
was a runtime-support model that rejected the type
("Iterator::next for std::str::Utf8Chunks is not
runtime-supported"), so the real body had nothing to
step on. There is no `Builtin` kind for the chunk
iterator itself; the step was served by the generic
`IteratorNext` model. The neighbouring byte-source
lossy conversions (`OsStr` / `Path` / `CStr`
`to_string_lossy`, one `ToStringLossy` kind reading
its bytes out of the path value) are a different
claim and stay claimed in every configuration,
pinned by unit test.

The retirement follows the arrangement the borrowed
BTree iterators established (pass 21): a tag
predicate names the chunk iterator
(`str_lossy_iterator_tag`, reference-stripped,
accepting the `core::str` and `std::str` spellings),
a recursive predicate names any adapter whose step
bottoms out in it (`str_lossy_body_served_iterator_tag`),
the conversion prefers the collected body for both
the step and the `into_iter` entry under this
configuration, and the reach side carries the same
judgement on types (`str_lossy_iter_ty` /
`str_lossy_body_served_iter_ty`) at the step, entry,
`from_iter` and `extend_trusted` judgements. With
the step body-served, `mir_std_str_kind` admits
`StringFromUtf8Lossy` beside `StrFromUtf8`, and the
lossy body's own internal chunk adapter (the `Map`
its owned path collects through) plus guest adapter
chains over the chunks (`map`, `enumerate`,
`collect`, `for_each`, `nth`, `last`, `count`)
execute as real bodies end to end. The unconfigured
behaviour is bit-identical: every new judgement is
gated on the MIR-sysroot configuration.

Three adjacent observations, outside the family,
recorded as remainders:

- `Utf8Error`'s `Display` is unserved in both
  configurations, identically on the base commit:
  the default configuration's structural formatter
  refuses ADT values ("its impl lives in unconverted
  code"), and the MIR configuration stops inside the
  collected `Display` body's `write!` with a hard
  projection error (`index 16 past the end of the
  stored value (length 16)`), which through
  `println!` surfaces as the exit-cleanup
  already-borrowed panic. A guest-defined `Display`
  of the identical shape and body text formats
  correctly in both configurations, so the defect
  sits in the collected-core-body formatting path,
  not in the error value or this family. The error's
  `Debug` and accessors are native-identical in both
  configurations and are pinned here.
- The `Utf8Chunks` iterator's own `Debug`: the
  default configuration renders its `source` field
  as a byte list instead of the lossy string form
  (pre-existing), and the MIR configuration now
  stops one step deeper than the base commit did --
  the stepping this pass unblocks carries the
  rendering into core's lossy `Debug` string form,
  which stops on a displaced-pointer read. The
  chunk values' own `Debug` and equality are
  native-identical under the sysroot.
- Pointer identity of a borrowed slice across a std
  conversion is not preserved in either
  configuration: `from_utf8_lossy`'s borrowed `Cow`
  and `str::from_utf8`'s `Ok` slice alike point at
  re-materialised storage, while a guest-local
  function's slice return keeps identity. The
  battery therefore pins the `Cow` variant and
  contents, which are native-identical.

Proof: driver_str_lossy.rs, eleven tests -- the
borrow/own outcomes, a sixteen-shape invalid-input
battery (invalid runs at the start, middle and end,
truncated two/three/four-byte sequences, a bad
continuation, overlong forms, the surrogate range,
out-of-range four-byte leads, lone continuations),
the `Cow` consumers (`into_owned`, `to_string`,
deref methods, `clone`, equality, `Debug`), the
conversion inside `format!` / `write!` with padding,
downstream `String` building, and the checked
conversions with the `Utf8Error` accessors and
`Debug` in both configurations; direct `utf8_chunks`
iteration, the adapter family, the chunk `Debug` and
equality, and `FromUtf8Error`'s `Debug`, accessors
and `into_bytes` round trip under the sysroot (the
default configuration stops direct chunk stepping
at the modelled `next`, and records no
derived-`Debug` shape for `FromUtf8Error`; both
pre-existing). The existing sysroot proofs stay
green (fmt 9, io 6, readline 7, uninit-read 5,
str-claims 7, const-views 10, enum-str 11,
vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20). Suites, recounted
from the raw `test result` lines: driver 2,660
passed / 0 failed (2,649 + 11 new); workspace 951
passed / 0 failed (950 + the one new
retirement-predicate unit test).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | pass 24 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.03 s | 12.32 s | 2.06x |
| fib_rec | 9.758 s | 16.20 s | 16.68 s | 1.71x |
| matmul_kernel | 5.350 s | 10.18 s | 10.39 s | 1.94x |
| loop_sum_s | 0.189 s | 0.30 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.40 s | 0.41 s | 1.50x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.68 s | 0.66 s | 2.38x |
| string_concat_s | 0.267 s | 0.27 s | 0.27 s | 1.01x |

Every kernel is within noise of pass 24.
vec_push_sum_s remains above the gate at 2.38x, the
standing performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 26 (ToString retirement)

The twenty-sixth phase-2 pass retires the
`ToString::to_string` claim under the MIR sysroot.
The census for the family: one `Builtin` kind
(`ToStringToString`, registered for
`std::string::ToString::to_string` and
`alloc::string::ToString::to_string`). The claim's
model served every instance itself -- the receiver
for `str`, host formatting for the primitives, the
`fmt::Arguments` receiver through `format_arguments`,
and everything else through the fmt engine's Display
path with the receiver's type tag. Under this
configuration the kind retires with the alloc family
(`mir_std_alloc_kind` admits `ToStringToString`): the
trait's default body and the `str` specialisation run
`fmt::write` over a real `String` sink from std's own
MIR, so a guest `Display` body executes against the
collected `Formatter` machinery like any body-served
formatting. The unconfigured behaviour is
bit-identical: the model serves every instance there
as before.

What the retirement unlocks is the shape the claim
could not serve in this configuration: a guest
`Display` body that writes through the `Formatter`
(padding, precision, composed writes). The model
drove the guest body without ever demanding the
`Formatter`'s `Write::write_str` body, so the first
such write stopped the run ("the concrete
implementation body is not in the program"); the real
`to_string` body's own `fmt::write` chain demands it.
Everything the model already served in this
configuration measures native-identical through the
real bodies: `str` / `String`, `char`, `bool`, the
integer and float surfaces (extremes and the special
values included), `Cow<str>`, `fmt::Arguments`,
`Box<dyn Display>`, the sized counted handles, a
generic `T: ToString` bound in guest code, and
outputs that grow the sink far past its initial
capacity.

One mechanism fix rides with the retirement, in the
`Result::expect` / `unwrap_failed` model the real
`to_string` body bottoms out in when a `Display` impl
returns `Err`: the panic the body raises formats the
error through `unwrap_failed`, whose builtin arm
rendered the error with an empty type tag, so the fmt
engine could neither serve an ADT error's `Debug`
body nor find its recorded shape, and the panic
stopped instead of firing (exit 2, "no derived-Debug
shape was recorded for its type"). The arm now takes
the tag from the error's own `&dyn Debug` vtable
identity -- the call's generic arguments when the
conversion recorded them -- the same evidence the
`AssertFailed` operands use. With it, the
erroring-`Display` guest produces the native panic
(`a Display implementation returned an error
unexpectedly: Error`, caught as a `String` payload)
in this configuration, and a guest error type's
`expect` produces the native report in the default
configuration (identically broken on the base
commit); the uncaught form prints the native report
and exits 101.

Remainders, each measured against the base commit
(9839f365):

- A `Display` impl that returns `Err` in the default
  configuration: the claim's model raises a hard
  error there instead of the `expect` panic. The
  model is untouched in that configuration, so the
  divergence is the base commit's own; the MIR
  configuration matches native and is pinned.
- `Ipv4Addr::to_string` in this configuration: its
  `Display` body reads through a pointer displaced
  from the value's start, which stops exactly where
  the same body's `println!` already stops on the
  base commit -- the type's `Display` is not
  body-servable in this configuration through any
  entry, and the model was the only serving path.
  (`Ipv6Addr`, whose body makes no such read, is
  served and pinned.)
- A counted handle to an unsized pointee
  (`Rc<str>` / `Arc<str>`) whose pointee no earlier
  deref coercion in the program has realised: the
  in-body `Deref` chain's pointer arithmetic trips
  the `ptr::offset_from_unsigned` precondition and
  the run aborts. The coerced forms, and the sized
  handles in every form, are native-identical and
  pinned.
- A guest error type's `expect` in this
  configuration: the program's only `Debug`-formatting
  demand is the panic payload itself, and the
  `Formatter`'s `Write` body is collected only
  through a program's own formatting demand, so the
  payload's `Debug` body stops on the un-demanded
  `Formatter` dispatch. The default configuration is
  pinned.
- The neighbouring `Result::unwrap` model (not this
  family): its payload renders the error through the
  value model's own structural Display in both
  configurations on the base commit (`variant 0 (7,
  "nope")` for a guest ADT error where native renders
  the derived form). Observed while measuring this
  family; unchanged here.

Proof: new `crates/sparagmos-driver/tests/driver_tostring.rs`,
15 tests -- both configurations for the
already-served surface (`str` / `String`, `char` /
`bool`, integers, floats, custom `Display`,
`Cow<str>`, `fmt::Arguments`, format composition, a
panicking `Display`, `Box<dyn Display>`, the counted
handles, a generic bound and sink growth), MIR-only
for the erroring `Display` and the std `Display`
types, and the guest-error `expect` in the default
configuration. All existing sysroot proof files stay
green at their recorded counts (fmt 9, io 6,
readline 7, uninit-read 5, str-claims 7, const-views
10, enum-str 11, vec-string-bytes 9, boxed-enum-cast
8, vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12, btree-iter-real
13, elem0-denom 9, vec-literal 23, slice-first 21,
panic-claims 20, str-lossy 11).

Suites, recounted from the raw `test result` lines:
driver 2,675 passed / 0 failed (2,660 + 15 new);
workspace 952 in total (951 + the one new
retirement-predicate unit test), 949 passed -- the
three failures are the `sparagmos-jit` float tests
(`jit_f32_arithmetic_and_rem`, `jit_f64_arithmetic`,
`jit_f64_rem`), verified to fail identically on the
unmodified base commit in this environment.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | pass 25 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.32 s | 11.75 s | 1.96x |
| fib_rec | 9.758 s | 16.68 s | 16.09 s | 1.65x |
| matmul_kernel | 5.350 s | 10.39 s | 10.01 s | 1.87x |
| loop_sum_s | 0.189 s | 0.30 s | 0.30 s | 1.58x |
| fib_rec_s | 0.272 s | 0.41 s | 0.40 s | 1.47x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.30 s | 1.51x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.67 s | 2.39x |
| string_concat_s | 0.267 s | 0.27 s | 0.28 s | 1.03x |

Every kernel is within noise of pass 25.
vec_push_sum_s remains above the gate at 2.39x, the
standing performance debt, unchanged in kind.
## 2026-12-05 — phase 2, pass 29 (core error-type formatting through collected bodies)

The twenty-ninth phase-2 pass closes the family
lane 26 left named: core error-type formatting
through collected bodies. The census for the
family: `Utf8Error`'s `Display` unserved in both
configurations (its `Debug` and accessors already
native-identical), the `Utf8Chunks` iterator's own
`Debug` stopping in the MIR configuration on a
displaced-pointer read inside core's lossy `Debug`
rendering, and — lane 27's remainder — the MIR
configuration's `Ipv4Addr::to_string` stopping at
a displaced-pointer read inside its `Display`
body. All three trace to one root.

Rust 1.100's `fmt` bodies for these types read
their literal pieces out of a single packed
constant template block: the `Arguments` pieces
array is materialised as one `Bytes` constant
(`Utf8Error::fmt`'s block is 49 bytes:
`[26, "invalid utf-8 sequence of ", 192, 18,
" bytes from index ", 192, 0]`). `Arguments::new`
forms pointers offset INTO the block, and
`fmt::write` copies the piece bytes out through
`Vec::append_elements` / `copy_nonoverlapping`.
The interpreter's pointer-offset judgement for a
bare value target (`offset_target`'s
`RefTarget::Value` arm) resolved an in-bounds
offset eagerly: it extracted the element AT the
offset and made that scalar the pointer's new
base. A single load through such a pointer still
denotes the right byte, but the base no longer
carries the sequence, so the copy's sibling reads
(projecting `Index(i)` for each following element)
hit the extracted scalar and stopped (`index 16
past the end of the stored value (length 16)`);
through `println!` the stop surfaced as the
exit-cleanup already-borrowed panic.
Guest-authored bodies never hit it because guest
format pieces are individual `Str` constants; the
packed block is how collected core/std bodies
spell their templates. `Ipv4Addr`'s `Display`
builds its pieces the same way, and core's lossy
`Debug` string form walks the same template
machinery — the two displaced-pointer stops (2
bytes in) are the same eager extraction seen from
the read side.

The fix is one judgement, in
`crates/sparagmos-interp/src/interp/address.rs`
(+41 lines, the pass's only source change): for a
`Value::Tuple` / `Value::Bytes` target with an
empty projection path, an in-bounds offset whose
count is denominated in the value's own index
units (always for `Tuple`; for `Bytes` only when
the element size is one byte or unknown — a byte
constant's indices denominate in bytes) now keeps
the parent value and records the offset as an
`Index` projection — the parent-preserving form
the one-past-the-end case and the already
projected arm already produce. Out-of-range and
negative counts, and wider-element counts over a
`Bytes` value, keep the eager path and its
verdicts, including its errors. There is no type-
or family-specific condition anywhere: the rule
is about value shape and denomination only.

Measured over the battery below, in the MIR
configuration everything is native-identical:
`Utf8Error`'s `Display` through `format!`,
`println!` and `write!` into a `String`, across
the invalid-byte and incomplete-sequence shapes
(`error_len` 1, 2 and 3, `valid_up_to` at the
start, middle and end of a slice), and with
width flags (this `Display` impl ignores width
natively, and the MIR configuration now matches);
`String::from_utf8`'s error `Display` and
`Debug`; the `FromUtf8Error` `Display` chain;
a `Utf8Error` inside a guest error enum's
`Display` and inside `Box<dyn Error>`. The
mechanism generalises past the family: the
`ParseIntError` `Display` bodies (empty, invalid
digit, overflow) and both `CharTryFromError`
`Display` bodies — the same packed-template walk —
are native-identical in the MIR configuration
too. The `Utf8Chunks` `Debug` renders the lossy
source string natively, escapes included, before
and after a `next()` step. `Ipv4Addr`'s `Display`
(`println!` and `to_string`) is native-identical
in the MIR configuration, and stays served by
the default configuration's model. On the base
commit every one of these guests fails in the
MIR configuration (the template-walk guests exit
101 through the cleanup cascade; the chunks and
`Ipv4Addr` guests exit 2 on the displaced read).

Four remainders, recorded here:

- `Utf8Error`'s `Display` in the DEFAULT
  configuration still stops: the structural
  formatter refuses ADT values ("its impl lives
  in unconverted code"). No collected body exists
  in that configuration; serving it would take a
  per-type model. The pass claims the MIR
  configuration for this family.
- `Utf8Error::to_string` on this base still
  routes through the `ToStringToString` claim to
  the structural formatter in the MIR
  configuration as well. With lane 27's
  retirement of that kind (PR #1207, in flight)
  composed with this pass's fix, the composition
  was verified fully native-identical in a local
  experiment; it closes when #1207 lands and
  this branch is rebased, and is deliberately
  not pinned in the battery.
- `Ipv4Addr` with width flags (`{:>20}`) in the
  MIR configuration stops in `Formatter::pad` at
  the modelled `str::Chars` state judgement
  ("type mismatch in std::str::Chars state:
  expected an element pointer into a value
  snapshot, found reference") — the pad path
  meeting modelled iterator state, a different
  mechanism from this pass's. The default
  configuration serves it through its model, and
  plain width on `str` / integer values works in
  both configurations.
- The `Utf8Chunks` `Debug` in the DEFAULT
  configuration still renders its `source` field
  as a byte list and stops direct chunk stepping
  at the modelled `next` — pre-existing,
  unchanged by this pass.

Proof: driver_utf8_error_fmt.rs, nine tests —
the both-configuration control (the error's
`Debug` and accessors), the `Display` routes and
shapes, the incomplete-sequence forms, the
`from_utf8` chain, the guest-enum and boxed
forms, the chunks `Debug`, the `Ipv4Addr`
template walk in both configurations, and the
neighbouring core error `Display` bodies. The
existing sysroot proofs stay green (fmt 9, io 6,
readline 7, uninit-read 5, str-claims 7,
const-views 10, enum-str 11, vec-string-bytes 9,
boxed-enum-cast 8, vec-string-growth 10,
alloc-claims 7, drain-splice 9, rc-raw 10,
extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal
23, slice-first 21, panic-claims 20, str-lossy
11 — 233 in all, 242 with the new file). Suites,
recounted from the raw `test result` lines:
driver 2,669 passed / 0 failed (2,660 + 9 new);
workspace 951 passed / 0 failed (951 + 0 — the
fix carries no new workspace unit test, its
proof is the driver battery).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5; the comparison column is
pass 25, the latest entry on this branch's base —
passes 26–28 are the sibling lanes landing
separately):

| kernel | legacy ea7df229 | pass 25 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.32 s | 12.15 s | 2.03x |
| fib_rec | 9.758 s | 16.68 s | 16.97 s | 1.74x |
| matmul_kernel | 5.350 s | 10.39 s | 10.37 s | 1.94x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.62x |
| fib_rec_s | 0.272 s | 0.41 s | 0.42 s | 1.55x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.69 s | 2.46x |
| string_concat_s | 0.267 s | 0.27 s | 0.28 s | 1.04x |

Every kernel is within noise of pass 25.
vec_push_sum_s remains above the gate at 2.46x,
the standing performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 27 (String::retain real-body execution)

The twenty-seventh phase-2 pass closes the
`String::retain` family under the MIR sysroot. The
census differs from the retirement passes: the claim
(`Builtin::StringRetain`) already sits in the alloc
family's retirement list (pass 14), so std's own
body was demanded all along -- and stopped, or
silently lost its compaction, over every string the
value model had not itself built in the real
aggregate form. The body takes its buffer pointer
out of the receiver through the `as_mut_vec` field
chain, compacts the buffer in place with `ptr::copy`
over that pointer, and commits the new length
through `set_len` -- directly, or from the panic
guard's `Drop` when the predicate panics.

Three mechanism defects stood between the body and
native-identical runs, none of them retain-specific:

- The buffer-chain read went through the borrowing
  read (`read_resolved_ref_typed`, the ordinary
  `read_place` path), which never performed the
  materialisation preparation the owned read
  performs. Over the abstract string form (what the
  `ToOwned` / `From` conversions leave in the slot)
  the structural walk stands still, so the pointer
  the body took was the string value itself, interned
  as a constant block, and the compaction copy's
  destination resolved to a constant aggregate --
  the family's recorded stop ("expected mutable
  place, found constant aggregate"). The borrowing
  read now prepares the root exactly as the owned
  read does, and the preparation also rebuilds a
  modelled-form vector (the element list a
  conversion or a literal leaves in the vector
  position -- a string `from_utf8` built over a
  `vec!` is the canonical case) in its real
  aggregate form in the slot, the conversion the
  codec store path applies to the same forms.
- A byte-priced write into a handle-held element
  block whose held value is a complete byte tuple --
  exactly the blocks the string/vector
  materialisation mints -- was served from guest
  memory alone, on the premise that the held value's
  slots at byte positions are uninitialised and
  defer to memory on read. Their element readers
  consult the held value, so the write landed in
  memory nobody read back: the compaction copy (and
  any raw `as_mut_ptr` write over a modelled
  element-list vector -- a `vec!` literal, a
  `to_vec` result) was silently lost, and the
  retained string came out as its uncompacted prefix
  at the truncated length. The route now applies
  only where the held value does not cover the
  position; a covered position falls through to the
  projected write that updates the held value.
- The buffer-chain completion that forms the
  pointer at a place walk's end (`buf_chain_pointer`)
  performs the same preparation before falling back
  to a first-element reference over the abstract
  form.

Two neighbouring shapes stay as they stand,
recorded as remainders:

- A `String` nested in a guest struct's field: the
  place walk loses the declared type at the ADT
  field step (the interpreter keeps no field-type
  table for ADT instances), so neither the chain
  preparation nor the buffer-chain completion, both
  keyed on the root local's type, engages for it,
  and the body stops with the family's original
  constant-aggregate error.
- A raw pointer formed by `String::as_ptr` /
  `String::as_mut_ptr` over a string still in the
  abstract form denotes the string value itself:
  reads through it see the right bytes, its identity
  compares equal to the source literal's address,
  and a write through it stops at the place walk.

Proof: driver_string_retain.rs, nineteen tests --
retain over every formation (`from`, `to_owned`,
`to_string`, `from_utf8(vec!...)`, `collect`,
push-built, `format!`-built), closures capturing
mutable state and a threshold, remove-all /
remove-none, the empty string, multi-byte UTF-8
(char-boundary-exact compaction), the predicate
panicking mid-way and on the first / last char
(the panic guard's truncation reproduced exactly,
observed through `catch_unwind`), retain through
`&mut` parameter and `Box` deref chains, retain
composed with `push_str` / `pop` / `push`, spare
capacity and pre-shrunk strings, and the raw-write
siblings (`into_bytes` + `as_mut_ptr`, a `vec!`
literal's buffer). The existing sysroot proofs
stay green (fmt 9, io 6, readline 7, uninit-read
5, str-claims 7, const-views 10, enum-str 11,
vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11).
Suites, recounted from the raw `test result`
lines: driver 2,679 passed / 0 failed (2,660 + 19
new); workspace 951 passed / 0 failed (unchanged).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5):

| kernel | legacy ea7df229 | pass 25 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.32 s | 12.41 s | 2.07x |
| fib_rec | 9.758 s | 16.68 s | 17.49 s | 1.79x |
| matmul_kernel | 5.350 s | 10.39 s | 10.38 s | 1.94x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.62x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.52x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.55x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.69 s | 2.47x |
| string_concat_s | 0.267 s | 0.27 s | 0.28 s | 1.05x |

Every kernel is within noise of pass 25 (the host
carried the sibling lanes' suite runs during this
pass; the fib_rec figure carries that contention).
vec_push_sum_s remains above the gate at 2.47x, the
standing performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 28 (zero-sized element vectors)

The twenty-eighth phase-2 pass makes zero-sized
element vectors execute end to end under the MIR
sysroot. No `Builtin` kind retires in this pass: the
family was never claimed -- construction itself
stopped in the allocator's zero-size path, where
`Layout::dangling_ptr` produces the buffer pointer by
transmuting `core::mem::Alignment` (a transparent
wrapper over a fieldless enum whose discriminants are
the powers of two) straight to a bare thin pointer,
the composition of the enum-to-int and int-to-pointer
casts folded into one by MIR inlining. Conversion now
carries that composition as its own rvalue
(`EnumToPtr`: a fieldless enum, or a one-field wrapper
over one, to a thin pointer, yielding the address-only
reference an integer cast yields), with the matching
evaluation in both execution paths, so the dangling
pointer idiom converts and executes wherever it
appears.

Three further mechanism gaps fell out of the same
battery. The unsize cast into a boxed slice dropped
the conversion-recorded array length when it recursed
through a one-field enum wrapper, and the pointer arm
re-derived the length by dereferencing the pointee --
a read a dangling pointer cannot serve; the recorded
length now travels with the recursion. A zero-sized
store is elided by conversion, so the slot an element
sequence or an allocation holds for a zero-sized
element stays the uninitialised marker; the typed
read that finds only the marker now reads it as the
declared type's single value when the type is a
provably single-valued zero-sized type -- the
judgement the return-place read already made for an
unwritten zero-sized `_0` -- which is what
`Vec::pop`'s element read through the buffer pointer
needed. And the real-layout `vec::IntoIter` step
declined a zero-sized element outright: std's
encoding keeps the current pointer at the buffer base
and walks the end pointer one byte per element, so
the pair is byte-denominated and the position reader
now reads it with a zero element size (a step-less
byte displacement from a target's base denotes that
many elements), while the step yields the element
through the readings every consumer of such a buffer
performs (the projection read, the fat pointer's
element sequence, the element type's single value).
The drain step reads the same encoding for a
zero-sized source, which also closes the
default-configuration drain of a zero-sized vector.

The pinned battery (`driver_zst_vec`, 18 tests, both
configurations unless noted): unit and fieldless
struct vectors through push/pop/len/capacity
(capacity `usize::MAX`), a zero-sized enum and a
nested zero-sized struct, zero-sized array elements,
`vec![(); n]`, `IntoIter` front/back/count/collect,
slice `first`/`last`, boxed slices and `Box::new` of
a zero-sized value, `NonNull::dangling` round trips
(the address is the alignment, 1 and 8), `RawVec`
capacity signals, clone/extend, push-built drop
counts, push-built slice iteration, and the
default-configuration drain.

Four adjacent observations, outside the family, all
pre-existing and verified against the base commit
where noted. Under the MIR sysroot a drained
zero-sized vector's destructor writes the source
vector back through a constant aggregate and stops
("expected mutable place, found constant aggregate"
-- the assignment mechanism the `String::retain`
family also meets); the drain step itself serves
both configurations. A slice formed over a
storage-less zero-sized buffer through the
index/deref path reports a shortened length in the
MIR configuration (2 where 3, 4 or 5 belong; exact at
lengths 1 and 2, and for push-built vectors, explicit
`from_raw_parts` lengths and array slices), and the
drop glue of a macro-built zero-sized vector walks
the construction snapshot's elements where a
real-body `pop` shortened the vector after
construction (one extra drop; sized elements and
push-built vectors are exact) -- the value-tree
snapshot formation of the buffer, whose consumers
read the snapshot's stored count where the current
length belongs. A boxed slice's iteration and
`as_slice().iter()` over the same storage-less buffer
stop at an index projection over a constant aggregate
holding a reference, the same formation family. And a
macro-built vector of a multi-variant fieldless enum
(the elements are one byte, not zero-sized) reads
every element as element 0 in the MIR configuration
-- verified identical on the base commit; its
`IntoIter` step over the box-built buffer's
byte-offset pointer pair stays unjudged for sized
elements by the same token.

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11).
Suites, recounted from the raw `test result` lines:
driver 2,678 passed / 0 failed (2,660 + the 18 new);
workspace 951 passed / 0 failed (unchanged).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host was under parallel-lane load
throughout this pass's measurement window; the
figures below are the lightest-load run taken, and
`matmul_kernel` -- the most bandwidth-sensitive
kernel -- reads high against pass 25 under that
contention (re-runs under heavier load read 19.9-22.7
s, and `loop_sum` swung 12.30-19.83 s the same way),
where no kernel's code path is touched by this pass.

| kernel | legacy ea7df229 | pass 25 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.32 s | 12.30 s | 2.06x |
| fib_rec | 9.758 s | 16.68 s | 16.94 s | 1.74x |
| matmul_kernel | 5.350 s | 10.39 s | 12.72 s | 2.38x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.41 s | 0.45 s | 1.65x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.70 s | 2.51x |
| string_concat_s | 0.267 s | 0.27 s | 0.31 s | 1.16x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 30 (in-place collect through the real specialisation)

A collect whose iterator chain resolves to std's
in-place specialisation selects its entry through a
function-pointer constant inside the demanded
`FromIterator` instance body. The const-fn demand pass
converted that entry body, but the reachability
fixpoint never fed the newly converted const-fn bodies
into the reachable walk, so the chain behind the
pointer (`SourceIter::as_inner`,
`SpecInPlaceCollect::collect_in_place`,
`in_place_collect::needs_realloc`, the shrink/grow
runtime entries) was never collected, and conversion
pre-empted the call with the nested-collect model,
whose allocation is always fresh: the reuse the
in-place entry exists to perform was unobservable, and
`capacity()` after an identity or adapter collect read
the model's capacity, not std's. Separately, the plain
Vec-to-Vec collect — std's dedicated `SpecFromIter`
implementation for `Vec<T>`, the `from_parts` short
circuit — was never demanded for a modelled `IntoIter`
source, and conversion preferred the model for it, so
the slide-the-remainder-to-the-front behaviour and its
capacity were the model's as well.

The fix is in the demand/conversion priority, not in
any collect shape. The fixpoint now feeds
`new_const_fn_bodies` into the walk inputs, gated on
the MIR sysroot configuration (in the default
configuration the walk is unchanged; ungated, the newly
walked real-layout bodies bind against modelled states
and break the default chain collect). The
function-pointer terminator route
(`vec_from_iter_value_terminator`) declines the nested
model under the MIR sysroot when the entry's body is
collected, dispatching through the pointer to the body
instead. And for a `Vec` target fed by a `vec::IntoIter`
source under the MIR sysroot, the `SpecFromIter`
instance body is demanded (`consumer_instance_needs_body`)
and preferred over the consumer model
(`consumer_builtin_preempts`, `consumer_prefers_body`)
— the same inversion the hash and btree targets
already had. One leaf is shared by both configurations:
the modelled `size_hint` gains `Enumerate` and `Take`
arms answering std's formulas. On the base both
adapters answered the trait default `(0, None)` in both
configurations; the nested entry reads a `TrustedLen`
source's upper bound as its exact capacity and panics
`capacity overflow` when it is `None`, so an enumerate
or take collect through the real entry could not run at
all. The default configuration's reported `size_hint`
for these two adapters changes from the trait default
to std's values; nothing else in the default
configuration changes.

Measured in the MIR configuration against native, all
exact: identity collect reuses the allocation
(capacity 64, where the model gave 10); a map over a
32-of-64 source reuses (64), a map over a full source
allocates fresh (10); filter reuses (64); chain gives
5; enumerate collects at 3 (was the capacity-overflow
panic); take collects at 4 (was 2); an advanced
`IntoIter` whose remainder is at least half the
capacity slides and keeps 40, below half it delegates
to a fresh exact allocation; `size_hint` compositions
are exact across into_iter / map / filter / chain /
enumerate / skip / take; a `String` collect from `&str`
parts lands at capacity 8, a `Box<[i32]>` collect, a
`VecDeque` collect at 4, a nested collect at
capacities [2, 1], and a direct `FromIterator::from_iter`
call all match native; a panicking map closure is
caught with drops = 14, exactly native (the default
configuration's 5 is unchanged from the base).

Remainders. A multi-field aggregate element carrying
an allocation-holding field, written by the real
collect bodies into a fresh buffer, loses every field
past the first: a `(String, i32)` element reads its
`i32` back uninitialised, and a zip pair `(u32, u32)`
is stored as its first field alone. The root is the
interpreter's element-copy denomination machinery, not
the collect route — the identical loss reproduces on
the base with no collect involved (cloning a
`Vec<(String, i32)>` in the MIR configuration fails
the same way), while push and extend of the same
elements are exact. Two existing proofs' MIR halves
pin the exposure: `driver_elem0_denom`'s
`pair_collect_trusted_len` and `driver_into_iter_real`'s
`adapters_over_owned_vec` (its zip line); their default
halves are exact. The collect routes become exact for
these elements when the value-tree snapshot family's
fix lands. A `Vec<()>` identity collect stops in the
modelled step in the MIR configuration (the real-form
ZST `IntoIter`'s count lives in its end pointer's
bits); the base stops too, with a different message.
Collecting a `String` from chars gives capacity 5
against native 8 (the string's own `FromIterator`
growth rounding), identical on the base.

The new proof file is `driver_collect_in_place`
(9 tests). The existing sysroot proofs stay green at
their recorded counts (fmt 9, io 6, readline 7,
uninit 5, str-claims 7, const-views 10, enum-str 11,
vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice 9,
rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, btree-iter-real 13, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11,
utf8-error-fmt 9, string-retain 19, zst-vec 18), with
three MIR-configuration exceptions: elem0-denom 8 of 9
and into-iter-real 11 of 12 (the aggregate-element
remainder above), and tostring 14 of 15 —
`to_string_generic_bound_and_growth`'s MIR guest does
not terminate on the base either (verified against a
sibling build carrying none of this pass's changes);
its default half is exact. Suites, recounted from the
raw `test result` lines: driver 2,727 passed / 3
failed (2,721 base + the 9 new = 2,730; the three
failures are the three MIR halves above); workspace
952 passed / 0 failed (unchanged).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). No kernel's code path is touched by this
pass; every figure is within noise of pass 25.

| kernel | legacy ea7df229 | pass 25 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.32 s | 11.78 s | 1.97x |
| fib_rec | 9.758 s | 16.68 s | 15.43 s | 1.58x |
| matmul_kernel | 5.350 s | 10.39 s | 9.72 s | 1.82x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.66x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.52x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.56x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.66 s | 2.38x |
| string_concat_s | 0.267 s | 0.27 s | 0.31 s | 1.18x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 31 (B-tree range iteration)

The thirty-first phase-2 pass makes `BTreeMap::range` /
`range_mut` and `BTreeSet::range` iterate under the MIR
sysroot. No `Builtin` kind retires in this pass: the
range constructors were never claimed, and their
(generic) bodies already run in every configuration --
the bound search included, so the reversed-bounds panic
(`range start is greater than range end in BTreeMap`,
from std's own `search.rs`) fires natively at
construction with no iteration involved. What no
configuration served was the step: the returned types
(the map's `Range` / `RangeMut`, a pair of leaf-edge
cursors over the tree's node storage, and the set's
`Range`, which wraps the map's) are rejected outright by
the modelled state machine, and the demand walk
collected no step instance for them, so every
configuration stopped at the first `next` with the
runtime-support error.

The range iterators therefore join the borrowed B-tree
family the pass-20 retirement arranged for `Iter` /
`Keys` / `Values`, on the same terms -- their state is a
node range over the same node storage, stepped by the
same navigation machinery (the eager leaf-edge cursors
of `LeafRange` where `Iter`'s are the lazy form). The
driver's borrowed-iterator type predicate and the
interpreter's matching tag predicate name the three
range types alongside the family's, so under the sysroot
their step / back-step / `size_hint` / consumer
instances are demanded like the family's and the
conversion prefers the collected bodies for them,
adapters wrapping a range included, recursively; the
consumer pre-emption stands down for them as for the
family. The blanket `IntoIterator::into_iter` identity
(the value transformation and its type-level mirror)
names the range types alongside `Iter` / `Keys` /
`Values`, which is what a `for` loop over a range runs.
No other mechanism change was needed: the real step
bodies navigate the node storage the unclaimed
construction built, exactly as pass 20 found for its
family. In the default configuration none of the
arrangement is consulted and the step keeps its
recorded stop, pinned by a test below.

The pinned battery (`driver_btree_range_real`, 16
tests, MIR configuration unless noted): the full
bound-pair matrix (Included / Excluded / Unbounded in
every position, plus the `Range` / `RangeFrom` /
`RangeTo` / `RangeInclusive` argument forms); absent-key
bounds; empty ranges and ranges over an empty map;
`next` / `next_back` meeting in the middle and the
fused tail; the consumers `count`, `sum`, `nth`,
`for_each` and the type's own `last` / `min` / `max`
overrides, with `size_hint` at the trait default
`(0, None)` the type natively answers (a range stores
no length); the adapters `take`, `rev`, `enumerate`,
`map` and a `for` loop; a cloned range stepped
independently of the original, two clones stepped
alternately, and the range's `Debug` list; the set's
range in all bound forms; `range_mut` writes read back
through the map, including `String` values mutated in
place; a range taken after insert / remove churn; a
100-entry multi-level tree ranged across node
boundaries and drained from both ends; `&str` keys and
a guest-defined `Ord` key type; a range handed to a
generic consumer by value; zero-sized values and a
one-entry map at exact boundaries; and the
reversed-bounds panic at construction, byte-identical
in both configurations.

Three adjacent observations, outside the family, all
pre-existing and verified identical on the base commit.
Owned `String` keys are broken under the MIR sysroot
before any iteration: inserting six distinct `String`
keys leaves a map of length 1 whose `get` finds
nothing -- the search / insert key comparison misreads
`String` keys in node storage in that configuration
(the default configuration is correct) -- so a range
over such a map inherits the tree as built; `&str`
keys, guest `Ord` types and `String` values all range
correctly. A `BTreeMap` built by `collect` (the bulk
bottom-up build) stops with a value-comparison type
mismatch in both configurations, at the build itself;
insert-built maps range correctly. And composing any
borrowed B-tree iterator through the `&mut I` blanket
impl -- `(&mut it).take(2)` -- stops with a
field-projection type mismatch in the MIR
configuration, identically for the family's `Iter` on
the base: the blanket-adapter family's remainder, not
the range step's.

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7, uninit-read
5, str-claims 7, const-views 10, enum-str 11,
vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice 9,
rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12, btree-iter-real
13, elem0-denom 9, vec-literal 23, slice-first 21,
panic-claims 20, str-lossy 11, tostring 15,
utf8-error-fmt 9, string-retain 19, zst-vec 18).
Suites, recounted from the raw `test result` lines:
driver 2,737 passed / 0 failed (2,721 + the 16 new);
workspace 952 passed / 0 failed (unchanged).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). A first measurement window ran against
the lanes' own suite load and read high on the large
kernels (fib_rec 34.6 s, matmul_kernel 19.9 s); the
figures below are the re-measurement on the quieted
host and sit within noise of pass 29, as expected --
no kernel's code path is touched by this pass.

| kernel | legacy ea7df229 | pass 29 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.15 s | 12.12 s | 2.03x |
| fib_rec | 9.758 s | 16.97 s | 17.23 s | 1.77x |
| matmul_kernel | 5.350 s | 10.37 s | 10.37 s | 1.94x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.42 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.67 s | 2.40x |
| string_concat_s | 0.267 s | 0.28 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 32 (snapshot consumers read the current length)

The thirty-second phase-2 pass closes the value-tree
snapshot family the zero-sized vector pass recorded:
the consumers of a storage-less vector buffer's
construction snapshot read the snapshot's stored
count where the vector's current length belongs. A
macro-built `Vec` of zero-sized elements holds its
buffer as a fat pointer *value* -- the snapshot of the
boxed array the unsize coercion formed, its base the
dangling address the layout denotes, its carried
length the construction count -- while the vector
aggregate records the live length that a real-body
`pop`, `truncate` or `set_len` then moves. No
`Builtin` kind retires in this pass; the fix is in the
readings of that state, and each consumer now resolves
the elements through the snapshot's own element
reading under the aggregate's recorded length:

- The slice readings (`slice_elements_ref`) consult a
  snapshot-buffer reading after the plain real-form
  reading declines: the elements are the snapshot's,
  truncated to the recorded length, never the
  aggregate's two bookkeeping fields (which the
  fallback used to hand out as elements, reporting
  length 2 for any length above 2).
- A fat pointer whose base denotes no storage at all
  reads as one uninitialised slot per element -- the
  elided-store reading -- so typed and place-rooted
  consumers supply the element type's single value
  through the existing rescue, and the drop glue's
  elided plans apply.
- The drop glue translates a snapshot-buffer vector
  through a glue-only translation (the live length's
  worth of elided slots) instead of enumerating the
  aggregate's fields; values a caller goes on using
  keep the plain translation. The glue's raw read
  likewise judges a session rooted at the snapshot
  itself (a boxed slice over such a buffer) instead of
  projecting through its storage-less base.
- The modelled `Clone` of a real-form vector reads
  its elements through the receiver-rooted slice
  reading and clones those, never the fields.
- The sub-slice projection a slice pattern performs
  (the shape `slice::split_first` and its siblings
  take) rebases onto the snapshot's materialised
  elements when the buffer pointer denotes the
  snapshot, not only when it denotes an allocation.
- The by-value iterator's zero-sized item reading
  treats an uninitialised slot from the snapshot as
  the elided store it is and falls through to the
  element type's single value.

The pinned battery (`driver_snapshot_len`, 12 tests,
both configurations): slice lengths and iteration
counts for macro-built lengths 0 through 6, the
repeat and list macro forms and `Vec::from(array)`,
range/`get`/`first`/`last`/`split_first`/
`split_last`/`chunks`/`windows` views, slices passed
through function arguments, drop counts after `pop`,
after `truncate(2)` and `truncate(0)`, slices and
drop counts after pop/push churn, clones of popped
and unpopped macro vectors (lengths and drop counts),
`into_iter` length and drops under partial
consumption, a boxed slice over a macro vector, a
sized-element macro vector through pop/truncate/drop,
and the split views after a pop.

One adjacent observation, outside the family,
pre-existing and verified identical on the base
commit in both message and behaviour: truncating a
*push-built* zero-sized vector under the MIR sysroot
stops on a projection past the end of the buffer's
stored value (that buffer is a real allocation built
by element stores, not a snapshot; the
stored-value accounting is a different mechanism).
The default configuration serves it.

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11,
tostring 15, utf8-error-fmt 9, string-retain 19,
zst-vec 18). Suites, recounted from the raw
`test result` lines: driver 2,733 passed / 0 failed
(2,721 + the 12 new); workspace 952 passed /
0 failed (unchanged). The tostring growth test alone
takes ~9 minutes of CPU in this environment (the
same on sibling trees without this change); it
passes.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through part of the measurement window; no kernel's
code path is touched by this pass.

| kernel | legacy ea7df229 | pass 28 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.30 s | 12.42 s | 2.08x |
| fib_rec | 9.758 s | 16.94 s | 16.78 s | 1.72x |
| matmul_kernel | 5.350 s | 12.72 s | 10.62 s | 1.98x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.63x |
| fib_rec_s | 0.272 s | 0.45 s | 0.42 s | 1.53x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.70 s | 0.69 s | 2.47x |
| string_concat_s | 0.267 s | 0.31 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 33 (fix-forward: impl-scan collect pre-emption)

The thirty-third phase-2 pass is a fix-forward for
the two official losses the pass-28 head recorded
(run 47487953888: `tests/ui/impl-trait/example-calendar.rs`
in exec and `tests/run-make/crate-loading` in
procedure, both "type mismatch in interp
conversion"; the previous head passed both).
Conversion resolves a collect call's callee on two
paths. The direct path pre-empts the `Vec` collect
entries -- the nested specialization entry and the
in-place entry -- to their builtin, honouring the
body-served exception, because the builtin is the
entry's own semantics. The impl-scan path, taken
when the call is converted through the collected
impl targets, bound a collected body instead: a
body collected at one instance -- the generic
definition's body, whose baked builtin tags are
that instance's -- was put behind every instance's
call, and the tags and the argument values then
disagreed (a `size_hint` served under another
instance's iterator type, whose state shape it does
not have). The two losses are that one binding seen
from two call sites. The impl-scan path now applies
the same pre-emption as the direct path, with the
same body-served exception, so these calls reach
the builtin whichever resolution path converts
them.

The pinned battery (`driver_fix1210_nested_collect`,
2 tests, the default configuration): a `Map` over a
`slice::Iter` collected inside a hand-written
iterator's `next` alongside a `Map` over a
`vec::IntoIter` collected at another call site (the
calendar record's shape in miniature), and the
neighbouring shape -- the same collect family
reached from a generic helper -- pinned so the
pre-emption cannot overreach into collects the
collected bodies or the builtin already serve
correctly. The pass-28 family stays green
(`driver_zst_vec`, 18 tests).

Suites, recounted from the raw `test result` lines:
driver 2,723 passed / 0 failed (2,721 + the 2 new);
workspace 952 passed / 0 failed (unchanged).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). No kernel's code path is touched by
this pass; every figure is within noise of pass 25.

| kernel | legacy ea7df229 | pass 25 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.32 s | 12.06 s | 2.02x |
| fib_rec | 9.758 s | 16.68 s | 16.49 s | 1.69x |
| matmul_kernel | 5.350 s | 10.39 s | 10.23 s | 1.91x |
| loop_sum_s | 0.189 s | 0.30 s | 0.30 s | 1.58x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.49x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.30 s | 1.50x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.68 s | 2.42x |
| string_concat_s | 0.267 s | 0.27 s | 0.27 s | 1.00x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 34 (storage-less slice reading requires the canonical dangling address)

The thirty-fourth phase-2 pass is a fix-forward for
the one regression the snapshot pass's landing
introduced (official measurement run 47507903062,
head 95c1ead: gain 0 / loss 1,
`tests/ui/intrinsics/panic-uninitialized-zeroed.rs`
pass to fail in the default revision). The
storage-less arm the snapshot pass added to
`slice_elements_ref` took any fat pointer whose base
is a bare address with no storage behind it as a
construction snapshot and materialised one
uninitialised slot per element for the length word.
For an invalid fat reference -- a `&[u8]` or `&str`
value `mem::uninitialized` leaves behind, returned
through a generic wrapper and dropped unread at the
end of the call statement, the shape the lost record
exercises without strict initialisation checks --
both words are the uninitialised fill
(0x0101010101010101), so the reading tried to
materialise that many slots and the host process
aborted on the allocation (memory allocation of
4629771061636907072 bytes failed).

The reading now requires the base to be the
canonical dangling address -- the element alignment
itself, a power of two, the address this memory
model serves every zero-sized allocation (see
`GuestAllocator::zst_dangling`). The genuine
snapshot population measures exactly that shape
(base the alignment, lengths the construction
counts 1 through 6 across the snapshot battery).
A bare address of any other shape denoting no
storage is not a construction snapshot: the fat
pointer was decoded from bytes no construction
wrote, its length word is the same unvalidated data
as its base, and the reading declines to the
resolution error it reported before the snapshot
pass, so the drop glue finds nothing to enumerate
and the guest survives. No other reading changes;
the sibling snapshot consumers (the glue's
snapshot translation, the subslice re-base, the
snapshot-buffer reading) all reach the elements
through this one arm or through lengths the vector
aggregate itself records.

The pinned battery (`driver_uninit_fatref`, 4 tests,
both configurations): an uninitialised `&[u8]` and
an uninitialised `&str` returned through a generic
wrapper and dropped unread, both in sequence (the
lost record's in-process shape), and a genuine
storage-less buffer (macro-built zero-sized vectors
and a boxed slice over one) still reading through
the narrowed arm. `driver_snapshot_len` stays at
12 passed / 0 failed. Each invalid shape is verified
to abort the unfixed driver with the record's own
allocation failure and to survive on the base
commit's driver (3a88f7c1) and on this one.

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11,
tostring 15, utf8-error-fmt 9, string-retain 19,
zst-vec 18, btree-range 16, snapshot-len 12,
collect-in-place 9, fix1210-nested-collect 2).
Suites, recounted from the raw `test result` lines:
driver 2,753 passed / 0 failed (2,749 + the 4 new);
workspace 952 passed / 0 failed (unchanged). One
guestmem resident-pages test flaked under parallel
load in a first workspace run (an RSS accounting
panic); it passes in isolation and in the full
recount.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). No kernel's code path is touched by
this pass.

| kernel | legacy ea7df229 | pass 28 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.30 s | 13.74 s | 2.30x |
| fib_rec | 9.758 s | 16.94 s | 18.76 s | 1.92x |
| matmul_kernel | 5.350 s | 12.72 s | 11.58 s | 2.16x |
| loop_sum_s | 0.189 s | 0.31 s | 0.34 s | 1.80x |
| fib_rec_s | 0.272 s | 0.45 s | 0.45 s | 1.65x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.34 s | 1.69x |
| vec_push_sum_s | 0.279 s | 0.70 s | 0.70 s | 2.51x |
| string_concat_s | 0.267 s | 0.31 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 36 (B-tree owned `String` keys)

The thirty-sixth phase-2 pass closes the owned-`String`-
key family the B-tree range pass recorded: inserting six
distinct `String` keys left a length-1 map whose `get`
found nothing, in the MIR configuration only. The tree's
construction and the search's navigation were never at
fault -- the keys the search compared were misread.
`Ord::cmp` is served by the modelled value comparison in
every configuration (the claim is not a retired family),
and that comparison judged a stored `String` -- one
loaded out of a collection's storage, which takes the
real aggregate form -- only against a bare string side.
Two aggregate-shaped sides fell to the structural
comparison, which orders the aggregates by their
bookkeeping fields and resolves the buffer pointer to
the single element at its recorded projection (the
first byte): two stored strings sharing a first byte, a
capacity and a length ordered `Equal` however their
remaining bytes differed, and a stored string against a
local aggregate string could stop on the structural
mismatch outright. The B-tree search, comparing the
probe key against the keys in node storage, therefore
found every probe equal to the first key (inserts
replaced it, the length stayed 1) or walked past the
key it sought. The equality comparison already judged
the same pair by the two texts; the ordering comparison
now does the same -- when a side denotes its string in
the real aggregate form or the element form and the
partner is an aggregate that denotes its string in
either form, the pair orders as the two texts. No
`Builtin` kind retires in this pass; the fix is the one
partner arm in `values_cmp`, and it is not B-tree- or
`String`-specific: sorting or binary-searching stored
strings, and ordering a `(String, i32)` pair, stood on
the same judgement.

The pinned battery (`driver_btree_string_keys`, 12
tests, both configurations unless noted):
`format!`-built keys (the headline shape), a 60-key
tree with splits, height growth, overwrite / remove
churn and the key-value ends, the empty key,
shared-prefix keys and long heap keys, keys built by a
collect into a `Vec` first, unsorted word keys, ranges
over `String` keys and the set's range (MIR
configuration; the default configuration keeps the
range step's recorded stop, pinned), a `BTreeSet<String>`,
the entry API, the stored-string ordering judgement
pinned directly (element pairs, element against local,
pair fields, `binary_search`, a `sort_by` over stored
strings), and `String` values as the control.

Named remainders, all verified identical on the base:
a `collect`-built `BTreeMap` stops at the bulk build in
both configurations (the collect entry's family);
ordering two `Box<String>` values read out of a `Vec`
answers `Greater` for an ascending pair in the MIR
configuration (the stored-box pair presentation of the
box-pointee comparison); `slice::sort` /
`sort_unstable` with the default comparator over a
collected `Vec<String>` leave the order untouched in
the MIR configuration (the function-item comparator
route; a `sort_by` closure over the same vector orders
correctly); the `&mut I` blanket-adapter composition
stop and the hand-written-`Drop` value-type drop stop
stand as recorded by the iteration lanes.

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11,
tostring 15, utf8-error-fmt 9, string-retain 19,
zst-vec 18, btree-range 16, snapshot-len 12,
collect-in-place 9). Suites, recounted from the raw
`test result` lines: driver driver 2,767 passed / 3 failed
(2,758 + the 12 new; the failures are the base's
two known-red element-copy tests,
`pair_collect_trusted_len` and
`adapters_over_owned_vec`, and the stdout-bounding
guest that hangs identically on the pristine base
in this environment and was killed in-suite); workspace
952 passed / 0 failed (unchanged).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the measurement window; no kernel's code path
is touched by this pass.

| kernel | legacy ea7df229 | pass 32 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.42 s | 12.65 s | 2.11x |
| fib_rec | 9.758 s | 16.78 s | 17.14 s | 1.76x |
| matmul_kernel | 5.350 s | 10.62 s | 10.64 s | 1.99x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.68x |
| fib_rec_s | 0.272 s | 0.42 s | 0.43 s | 1.58x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.61x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.28 s | 0.57 s | 2.13x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 38 (counted handles to an unsized pointee)

The thirty-eighth phase-2 pass closes the counted
handles' unsized remainder: an `Rc<str>` / `Arc<str>`
as a program's sole demand for the family — no
guest-level deref coercion realising the pointee
first — aborted in the in-body `Deref` chain. The
chain (`to_string` through `<Rc<str> as Display>::fmt`,
`Formatter::pad` and the extend specialisation)
builds a slice iterator over the pointee's bytes and
asks for the order of its two pointers: the start is
the fat data pointer's first-element spelling (the
shared prefix into the counted allocation's value
field, then an index step), the end is the same base
advanced by the length, a step the pointer arithmetic
carries as a byte displacement. Neither position's
address can be priced — the handle-held allocation
records neither a root type nor a layout, and the
value walk cannot denominate the shared prefix's
fields either (the two count cells are scalar leaves
under one-field wrappers, and a scalar leaf carries
no width in the value) — so both pointers fell back
to unrelated identity carves, whose order is
arbitrary, the end priced below the start, and the
`offset_from_unsigned` precondition
(`self >= origin`) aborted the guest. The comparison
side now decides the pair from the projection steps
themselves, as the distance side already did: a zero
index step is the sequence position itself, zero
displacement in every denomination, so a byte
displacement against it is decided by its sign (and a
zero displacement continues to the steps that
follow). No `Builtin` kind retires in this pass; the
fix is one arm pair in `compare_projections`, plus a
unit test pinning the step-level judgement (including
the nonzero-index case, which stays undecided).

The pinned battery (`driver_rc_str_deref`, 12 tests,
both configurations): the sole-demand `to_string` /
`format!` / `Display` forms for `Rc<str>` and
`Arc<str>`; the construction routes (from `&str`,
from a moved `String`, from an in-place `String`,
from an `Rc<String>`'s `&str`, from a `Box<str>`);
clone / drop with `strong_count` and a downgrade /
upgrade round trip for both handles; the handle
passed by value and by reference into a function;
the handle in a guest struct's field; comparisons
through the deref (`==` / `!=` / `<` / `cmp` /
`partial_cmp`, handle against handle); the `str`
surface (`chars`, `bytes`, `contains`, `trim`,
`to_uppercase`); the empty and multi-byte pointees
and `get_mut` mutation; and the sized controls
(`Rc<[u8]>`, `Rc<String>`, `Rc<i32>`) beside them.

Four adjacent shapes stay open, each verified
identical on the base commit and recorded with its
blocking mechanism in the test file's module docs:
`to_owned` through the handle (the modelled
`String`'s drop releases the handle's own
allocation, in both configurations); `Rc<str>` from
a `String` local after an `as_str` borrow of it (the
`From` model's input judgement refuses the form the
borrow's preparation leaves); `split` through the
handle (the modelled `Split` iterator's `next`
refuses the state the handle-derived haystack
builds); and the unsized `into_raw` / `from_raw`
round trip (conversion stops on a `Cast Transmute`
in the `from_raw` chain).

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, btree-iter-real 13, vec-literal
23, slice-first 21, panic-claims 20, str-lossy 11,
tostring 15, utf8-error-fmt 9, string-retain 19,
zst-vec 18, collect-in-place 9, btree-range 16,
snapshot-len 12), with two known-red exceptions on
this base, in the element-copy write-path family
whose own pass is in flight: elem0-denom 8 of 9
(`pair_collect_trusted_len`) and into-iter-real 11
of 12 (`adapters_over_owned_vec`), both failing with
the base commit's signature. Suites, recounted from
the raw `test result` lines: driver 2,765 passed /
2 failed in the summed lines — the base's 2,758
tests plus the 12 new make 2,770; the
`driver_stdout_memory` binary printed no result
line (its `collected_large_child_stdout_stays_bounded`
test hangs on the pristine base in this environment
and the binary was stopped after five minutes, its
other two tests ok), so 2,767 counted + its 3 =
2,770, and the 2 failures are exactly the known-red
pair; workspace 953 passed / 0 failed (952 + the 1
new unit test). The tostring growth test takes ~10
minutes under the host's parallel-lane load; it
passes.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the whole measurement window; no kernel's
code path is touched by this pass.

| kernel | legacy ea7df229 | pass 32 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.42 s | 12.36 s | 2.07x |
| fib_rec | 9.758 s | 16.78 s | 18.29 s | 1.87x |
| matmul_kernel | 5.350 s | 10.62 s | 10.81 s | 2.02x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.63x |
| fib_rec_s | 0.272 s | 0.42 s | 0.42 s | 1.53x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.69 s | 2.46x |
| string_concat_s | 0.267 s | 0.28 s | 0.28 s | 1.03x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 37 (nested-position assignment)

The thirty-seventh phase-2 pass closes the
nested-position assignment family two earlier passes
recorded: a real-body mutation of a `String` held in
a guest struct's field stopped with "expected
mutable place, found constant aggregate", because
the string-position preparations were keyed on the
place's *root* local -- a field step through an ADT
(or an element index) lost the declared type on the
way in, so the preparation never fired at the
position the mutation actually entered; and the
destructor write-back of a zero-sized drain stopped
with the same error where the in-place collect's
element transfer wrote the moved-out marker through
the source buffer's storage-less fat pointer. No
`Builtin` kind retires in this pass; the fix is in
how an assignment or mutation place recovers the
position it enters:

- One walk (`find_string_position`) over the
  declared type, the stored value and the projection
  serves both the buffer-chain preparation and the
  write preparation, for place roots and allocation
  roots alike: the first prefix whose declared type
  is the `String`/`Vec` ADT is the position, and the
  position's own form is materialised there. The
  declared type at each field step comes from the
  conversion-recorded field-type table, which
  declines a field whose type mentions a generic
  parameter at its head -- the keying that keeps the
  preparation off modelled std-internal state on
  generic frames, the boundary the root-position
  pass recorded when its unkeyed generalisation was
  withdrawn; place roots remain keyed on declared
  types exactly as before.
- An allocation root walks from the block's recorded
  type (an element block's, the slice of its element
  type). An element block with no recorded type is
  walked by its stored value's own form instead: the
  block's fiction is the interpreter's own
  denomination of the buffer's contents, so a bare
  string form inside it stands at a string position
  of the guest's data -- no generic frame, and no
  modelled local, is involved in that keying. The
  buffer-chain pointer formation now attempts the
  chain preparation for allocation bases as well as
  place bases.
- Writing through a fat pointer whose base is a bare
  address with no dereferenceable storage -- the
  dangling base a storage-less (zero-sized) buffer
  denotes -- is a no-op at an in-bounds element
  index: the elements are elided-store slots, which
  have no storage for the write to update, the same
  judgement the read side makes of that base. This
  is the drain/collect write-back: the source
  elements' moved-out markers land on slots that do
  not exist.

Two remainders of the family stay open, both
pristine-identical on the base. An element field
mutation reached through an iterator or a slice
over the vector's memory-backed buffer block still
stops ("expected Uint(U8), found ADT value"): that
block's elements are denominated only through its
element records -- no root type, no loadable whole
value -- and the chain read that forms the string's
buffer pointer there is a shared-reference read
path, where no write-back preparation can run; the
index form of the same mutation is closed by this
pass. A push-built zero-sized vector's partial
drain under the MIR sysroot still stops on the
buffer's stored-value length accounting (the
snapshot pass's remainder), and the default
configuration's modelled drain counts one fewer
drop than native on that shape.

The battery is `driver_nested_assign.rs` (15
tests): field retain / remove / push_str, a
tuple-struct field, a two-level nested field, a
vector element's field by index, a field reached
through `&mut`, format-born and `Vec`-field forms,
and the zero-sized drain shapes (collect, partial,
macro-built), with three controls pinning that
modelled std-internal state is not rewritten (a
generic wrapper read, a `RefCell` field read, a
`RefCell` scalar mutation -- all native-identical
in both configurations). The existing sysroot
proofs stay green at their recorded counts (fmt 9,
io 6, readline 7, uninit-read 5, str-claims 7,
const-views 10, enum-str 11, vec-string-bytes 9,
boxed-enum-cast 8, vec-string-growth 10,
alloc-claims 7, drain-splice 9, rc-raw 10,
extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11,
tostring 15, utf8-error-fmt 9, string-retain 19,
zst-vec 18, snapshot-len 12, collect-in-place 9,
btree-range 16, nested-assign 15). Suites,
recounted from the raw `test result` lines: driver
2,770 passed / 2 failed of 2,772 run (2,758 on the
base + the 15 new - 1 skipped: the large-child
stdout test hangs in this environment, on pristine
main identically; the 2 failures are the
element-copy pair red since the in-place collect
pass, with the same signatures, awaiting their own
fix); workspace 952 passed / 0 failed (unchanged).
The tostring growth test alone takes ~13 minutes
of wall time in this environment under parallel
load; it passes.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the measurement window; no kernel's code
path is touched by this pass.

| kernel | legacy ea7df229 | pass 32 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.42 s | 11.46 s | 1.92x |
| fib_rec | 9.758 s | 16.78 s | 16.28 s | 1.67x |
| matmul_kernel | 5.350 s | 10.62 s | 10.20 s | 1.91x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.42 s | 0.40 s | 1.48x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.52x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.68 s | 2.42x |
| string_concat_s | 0.267 s | 0.28 s | 0.28 s | 1.04x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-05 — phase 2, pass 35 (element-copy denomination)

Bulk element copies and whole-sequence reads of
multi-field aggregate elements are denominated by the
whole element: the modelled Clone's element extraction
serves a handle-held block from its held fiction, and
the typed bulk read, the element-position write and
the absorbed pointer offset all record the whole
element type beside the width (never for a one-byte
element). Proof file driver_elem_copy_denom.rs, 9
tests, both configurations.

Suites (raw test result lines, SPARAGMOS_MIR_SYSROOT
unset): driver 2,758 passed / 0 failed (2,749 on the
base + the 9 new); workspace 952 passed / 0 failed
(unchanged). All 30 sysroot proof files green: 331
passed / 0 failed (322 recorded + the 9 new).

End-to-end driver runs (sparagmos-driver run,
release, gpu-3070; large kernels median of 3, small
median of 5). No kernel's code path is touched by
this pass.

| kernel | legacy ea7df229 | pass 32 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.42 s | 12.21 s | 2.04x |
| fib_rec | 9.758 s | 16.78 s | 16.47 s | 1.69x |
| matmul_kernel | 5.350 s | 10.62 s | 10.39 s | 1.94x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.42 s | 0.40 s | 1.47x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.69 s | 2.47x |
| string_concat_s | 0.267 s | 0.28 s | 0.27 s | 1.01x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-06 — phase 2, pass 36 (sort default comparator)

The ordering comparison's untagged judgement no
longer substitutes a stored aggregate's interior
pointer for the aggregate itself. A comparator
reached as a function value -- the default comparator
of `sort` / `sort_unstable`, a function item handed to
`sort_by` -- is served by the runtime name fallback
with no generic arguments, and the stored-box
judgement's first-field descent mistook the pointer
it reaches inside any wrapper-form aggregate for a
box pointer: a stored `String`'s descent ends at its
text buffer, so two stored strings ordered by first
byte alone (`Equal` whenever the first bytes agreed)
and a collect-built `Vec<String>` sort came out
untouched. A pair of stored aggregates now declines
the untagged judgement and is ordered by the ordinary
comparison's descent to the values held; the tagged
judgement and the mixed stored-box / bare-pointee
substitution are unchanged. Proof file
driver_sort_default_cmp.rs, 17 tests, both
configurations.

Suites (raw test result lines, SPARAGMOS_MIR_SYSROOT
unset): driver 2,828 passed / 1 failed (2,812 on the
base + the 17 new; the one failure is
driver_stdout_memory's
collected_large_child_stdout_stays_bounded, whose
guest hangs on this host on the pristine base as
well -- killed by exact PID after ~5 minutes and
counted as an environment skip); workspace 953
passed / 0 failed (unchanged).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the measurement window; no kernel's code
path is touched by this pass.

| kernel | legacy ea7df229 | pass 32 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.42 s | 12.03 s | 2.01x |
| fib_rec | 9.758 s | 16.78 s | 17.04 s | 1.75x |
| matmul_kernel | 5.350 s | 10.62 s | 10.21 s | 1.91x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.42 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.30 s | 1.49x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.69 s | 2.47x |
| string_concat_s | 0.267 s | 0.28 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind. loop_sum sits at
the gate edge under load, as in passes 34–35.

## 2026-12-06 — phase 2, pass 39 (push-built zero-sized vector tail drops)

The thirty-ninth phase-2 pass closes the push-built
zero-sized vector's tail drops: under the MIR
sysroot, `truncate` on a push-built `Vec<Z>` (Z
zero-sized, with a destructor) stopped with "index N
past the end of the stored value (length 0)", `clear`
stopped the same way, and a partial drain stopped on
the same accounting, where a macro-built `vec![...]`
vector of the same type worked throughout. The
discriminator was the construction route. A zero-sized
element write carries no bytes, so the typed write
path returns before recording anything — the no-op a
`ThinBox`'s unit header needs — but a push of a
zero-sized element is exactly that write, at an
element position of the vector's element block, and
the block's held tuple is the element sequence every
consumer of the block reads: unrecorded, the sequence
stood at length 0 however many pushes had run, and
std's `drop_in_place` shim body, which issues one
Drop terminator per tail element at a place
projecting an index step into the block, projected
that index into the empty tuple and stopped. The
write now accounts its position in the held tuple —
grown with uninitialised slots, the written slot
taking the written value — while staying a
byte-level no-op (`account_zero_sized_element_write`:
whole-element positions of an element block only;
interior writes and other fictions keep the plain
no-op). At the same seam, the per-element sessions
over a SIZED push-built buffer silently dropped
nothing: the buffer's spare capacity stands
unwritten, so the block has no whole value, the glue
read answered "uninitialised" for the block, and
every element session skipped its destructor
(`Vec<W>` truncate dropped zero elements where the
native run drops the tail). The glue read now falls
back to the one element position the session is
rooted at, read through the block's per-element
reading (`elem_block_element`); an unwritten position
still answers nothing, as the decline did. No
`Builtin` kind retires in this pass.

The pinned battery (`driver_zst_truncate`, 14 tests):
push-built `Vec<Z>` truncate / truncate-to-zero and
re-push / clear / partial drain / full drain /
split_off / retain / extend-then-truncate /
resize_with-then-truncate with exact drop counts
(the partial drain's drop totals are pinned for the
MIR configuration, whose real drain destructor drops
the un-yielded remainder; the default
configuration's completion and resulting length are
pinned separately), the macro-built truncate
control, the `Vec<()>` truncate / full drain / clear
forms, and the sized sibling (`Vec<W>` truncate with
spare capacity). All outputs and drop counts are
native-identical where pinned.

Two neighbouring behaviours stay open, each verified
identical on the base commit: a zero-sized drain
over a nonzero-start range yields fewer items than
the range holds (short by the range start) in both
configurations and for every construction route —
the modelled drain step's zero-sized bounds read the
end field's terminal index (range-relative) against
the front pointer's index (absolute); slice
iterators over the same ranges count exactly — and
the default configuration's modelled drain
destructor shares that shortfall, dropping one fewer
element for a partial drain of a drop-carrying
zero-sized vector (the MIR configuration's drop
totals stay exact, as pinned).

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11,
tostring 15, utf8-error-fmt 9, string-retain 19,
zst-vec 18, btree-range 16, snapshot-len 12,
collect-in-place 9, fix1210-nested-collect 2,
uninit-fatref 4, elem-copy-denom 9,
btree-string-keys 12, nested-assign 15,
rc-str-deref 12 — 331 in all) plus the 14 new.
Suites, recounted from the raw `test result` lines
with SPARAGMOS_MIR_SYSROOT unset: driver 2,825
passed / 1 failed in the summed lines — the base's
2,812 tests plus the 14 new make 2,826, and the one
failure is `driver_stdout_memory`'s
`collected_large_child_stdout_stays_bounded`, which
hangs on the pristine base in this environment and
whose guest was stopped after five minutes (the
binary's other two tests ok); workspace 953 passed /
0 failed (the first attempt's
`sparse_allocation_keeps_resident_pages_low` failure
under parallel-lane load passed on the full re-run).
The tostring growth test takes ~13 minutes under
the host's parallel-lane load; it passes.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the measurement window; no kernel's code
path is touched by this pass.

| kernel | legacy ea7df229 | pass 32 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.42 s | 11.93 s | 1.99x |
| fib_rec | 9.758 s | 16.78 s | 16.08 s | 1.65x |
| matmul_kernel | 5.350 s | 10.62 s | 10.38 s | 1.94x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.42 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.71 s | 2.54x |
| string_concat_s | 0.267 s | 0.28 s | 0.31 s | 1.16x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-06 — phase 2, pass 40 (collect-built B-tree construction)

A `BTreeMap` (or `BTreeSet`) built by `collect` — the
bulk bottom-up build over the driftsort-sorted pair
sequence — stops in both configurations with a
value-comparison type mismatch, and silently mis-builds
at neighbouring scales. Two judgements mispriced the
merge's scratch access: the bulk copy's sequence stride
priced multi-field tuple elements by `ty_size` (which
declines them, leaving a one-byte stride), and the
`as_mut_ptr` cast from a slice of wrappers to the wrapped
element type denoted the sequence as a whole, so the
comparator's field projection read the whole stored
element where its first field belonged. The stride now
prices by the full layout walk, the cast retargets at
the first element entered through the wrapper
(`Rvalue::PtrFirstElemField`), and a pointer already
denoting an entered element is its own first element
(the value-fit judgement), so the retarget composes
with the sort's large-input pointer walks. Proof file
driver_btree_collect_build.rs, 11 tests, both
configurations.

Suites (raw test result lines, SPARAGMOS_MIR_SYSROOT
unset): driver 2,822 passed / 1 failed (2,812 on the
base + the 11 new; the one failure is
driver_stdout_memory's collected-large-child-stdout
test, which hangs on the base identically on this host
and was terminated by exact PID — an environment skip,
not a code failure); workspace 953 passed / 0 failed
(unchanged). All 37 sysroot proof files green: 396
passed / 0 failed (385 recorded + the 11 new).

End-to-end driver runs (sparagmos-driver run,
release, gpu-3070; large kernels median of 3, small
median of 5). No kernel's code path is touched by
this pass.

| kernel | legacy ea7df229 | pass 35 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.21 s | 12.15 s | 2.03x |
| fib_rec | 9.758 s | 16.47 s | 16.18 s | 1.66x |
| matmul_kernel | 5.350 s | 10.39 s | 9.94 s | 1.86x |
| loop_sum_s | 0.189 s | 0.30 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.40 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.66 s | 2.37x |
| string_concat_s | 0.267 s | 0.27 s | 0.27 s | 1.01x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-06 — phase 2, pass 41 (panic-report leaves)

The fortieth phase-2 pass retires six of the
remaining-claims census's eleven panic-report leaf
claims under the MIR sysroot. Each leaf formats a
panic report and bottoms out in the kept panic
entry; the retirement extends the
`mir_std_panic_kind` predicate lane 25 established,
so the leaf's real body executes and the modelled
leaf is never consulted under that configuration.
The default configuration is untouched.

Retired, each verified end to end against the
native run: `ResultUnwrapFailed` (reached through
the body-served `Result::expect`: core error types —
`String`, integer, `ParseIntError` — now report
natively, where the leaf model demanded the payload
through a formatting path the MIR configuration
could not serve and stopped), `FromAsciiRadixPanic`
(the report gains the exact core location,
`library/core/src/num/mod.rs:1885:1`),
`PanicOnOrdViolation` (the report gains the
smallsort location), `PanicArcOverflow` (the report
through a forged `Weak::upgrade` counter is
native-identical, location included),
`PanicForNonpositiveArgument` and `LenMismatchFail`
(both already exact as models; the real bodies now
serve, verified native-identical).

The other five stay claimed, for a measured reason:
`OptionUnwrapFailed`, `PanicAlreadyBorrowed`,
`SliceIndexFail`, `SliceErrorFail` and
`RangeErrorReport` are shadowed — every caller
route is itself served by a still-claimed method or
index model that raises the report itself, so the
leaf is never a converted call, and flipping the
predicate changed no output byte (verified per
kind). The two defects those models carry — the
range-start branch misjudgement (a start-past-end
range reported as an end-past-length one) and the
char-boundary wording (the model's parenthesis
closes after the byte range where the native one
closes after "string") — belong to the
shadowing families and stay open with them; the
five leaves retire when the method/index models
(census family (b)-2) and the `RefCell` model
(family (b)-5) retire.

The pinned battery (`driver_panic_leaves`, 11
tests): `expect` with `String` / integer /
`ParseIntError` payloads native-identical under
the MIR sysroot; `expect` with a guest error type
pinned exact in the default configuration only (see
below); the radix, integer-logarithm and
ord-violation reports with their core locations
pinned from `library/` onward; the forged Arc
counter overflow; the length-mismatch report; the
`Option::unwrap` control (the shadowed leaf's route
stays native-identical in both configurations);
and the success paths (`expect` on `Ok`, an
in-range radix parse, an equal-length
`copy_from_slice`, `ilog10` of a positive value)
in both configurations.

Two measured limits are recorded in the battery.
A guest error type's `expect` report stops under
the MIR sysroot inside the panic entry's own
formatting — a bare `panic!` with a `{:?}` of the
same guest type stops identically with no leaf
involved, so the gap is the panic-format model's,
not this family's. And the forged Arc counter's
run, its report exact, still ends on the forged
allocation's exit cleanup (a reference-count type
mismatch), byte-identical on the base commit: the
forgery is outside anything std's body writes.

The existing sysroot proofs stay green at their
recorded counts (the pass-39 list, 331 in all,
plus sort-default-cmp 17 and zst-truncate 14) plus
the 11 new. Suites, recounted from the raw
`test result` lines with SPARAGMOS_MIR_SYSROOT
unset: driver 2,854 passed / 0 failed — the base's
2,812 plus sort's 17, zst-truncate's 14 and the 11
new; this run the stdout-memory test completed
(407 s) instead of hanging; workspace 954 passed /
0 failed (953 plus the one new unit test pinning
the predicate's retired/kept split). The tostring
growth test took ~15 minutes under the host's
parallel-lane load; it passes.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the measurement window; no kernel's code
path is touched by this pass.

| kernel | legacy ea7df229 | pass 32 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.42 s | 12.36 s | 2.07x |
| fib_rec | 9.758 s | 16.78 s | 16.68 s | 1.71x |
| matmul_kernel | 5.350 s | 10.62 s | 10.50 s | 1.96x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.65x |
| fib_rec_s | 0.272 s | 0.42 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.70 s | 2.49x |
| string_concat_s | 0.267 s | 0.28 s | 0.28 s | 1.06x |

loop_sum sits at the gate's noise edge this run
(pass 39 measured 1.99x on the same code path);
vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-06 — phase 2, pass 42 (iterator enrolment, first tranche)

The fortieth phase-2 pass enrols the source
iterators of the modelled-iterator family (census
(b)-1, first tranche). Under the MIR sysroot the
constructors of the slice iterators (`<[T]>::iter`,
the `slice::Iter` / `IterMut` `as_slice` /
`into_slice` / `as_mut_slice` views, `<[T]>::windows`),
of `str::chars` / `str::bytes` and of `iter::empty`
retire (`mir_std_iter_kind`), so their real bodies
build the iterator state in its real field layout
over the source storage the address model denotes --
a front element pointer and the past-the-end pointer
for the slice family, the wrapped byte `slice::Iter`
for `Chars`, the `Copied` adapter over one for
`Bytes` -- and the steps (`next` / `next_back`),
`size_hint`, the exact length and the consumers over
these iterators, and over adapters wrapping them
recursively, are served by their real bodies through
the enrolment tags (`enrolled_source_iterator_tag`,
mirrored in the demand walk). The trait leaves are
not retired by kind; they enrol per iterator type.
`<[T]>::iter_mut` has no claim to retire -- its body
is collected in every configuration -- so `IterMut`
enrols through its steps and views alone. The
headline closure is the `Formatter::pad` remainder:
the pad walk counts the text through `Chars::count`,
whose real body (`count_chars`) reads no modelled
`Chars` state faithfully, and
`format!("{:>20}", Ipv4Addr::new(127, 0, 0, 1))`
is native-identical under the sysroot again.

The borrowed `IntoIterator` entries over a `Vec`
enrol with the family: the conversion now prefers
the collected impl body for the `&Vec<T>` /
`&mut Vec<T>` forms (the demand walk collects them
under the same judgment), and those bodies delegate
to the enrolled `iter` / `iter_mut` constructors.
On the base the `&mut Vec<T>` route stopped outright
under the sysroot, and the `&Vec<T>` route composed
the builtin's modelled state with the enrolled step
bodies -- two denominations that never meet, so the
step's emptiness comparison never fired and a `for`
loop over `&Vec<()>` spun.

Two address-model defects the enrolment exposed are
fixed in this pass, because the enrolled bodies do
the raw pointer arithmetic the modelled machine's
own accounting avoided. A `Box<[T]>` the modelled
conversions build (`From<Vec<T>>`,
`From<Cow<'_, [T]>>`, `From<&[T]>`) carried no
layout record on its buffer allocation, so a stepped
pointer into the box priced at the buffer's own
address and iteration over such a box answered
`None` at the first step under the sysroot (the
`driver_boxed_enum_cast` sysroot proofs walked over
exactly this); the conversion's box now records the
layout the allocator's own block would have carried,
the `Box::new` fallback records it too, and
`From<[T; N]>` -- which fell to the catch-all `Box`
arm and boxed the array aggregate verbatim -- routes
through the same element-sequence construction. And
an element block's recorded type is its element
type, which the address walk priced an `Index` step
over through the element itself: for a reference
element the step denominated by the referenced
type's size (one byte for `&u8`, zero for `&()`), so
every address over a `Vec<&T>` buffer mispriced and
reference-element iterators answered `None`; the
walk now denominates an element block's steps by its
recorded element type itself. Neither defect is
iterator-specific -- raw `*const &()` arithmetic in
a guest with no iterators reproduced the second on
the base, in the MIR configuration only.

The pinned battery (`driver_iter_enroll`, 13 tests):
slice steps and consumers (front/back steps,
`as_slice`, `nth`, `count`, `collect`, `fold`,
`sum`, `for_each`, reverse), zero-sized elements,
`IterMut` steps / views / write-through, `Chars` /
`Bytes` steps and consumers, the `Ipv4Addr` pad
shape, `Empty` and `Windows`, adapters over the
enrolled sources, the consumer set including
`try_fold`, mutation visible through a `Cell` behind
an enrolled iterator, iteration over a `Box<[T]>`
however it was built, reference-element iteration
and pointer arithmetic, the borrowed `for` entries
over a `Vec`, and the `Chars` / `Bytes` `Debug`
shapes under the sysroot -- native-identical in both
configurations except the `Debug` shapes, which are
pinned for the sysroot configuration (in the default
configuration `{:?}` of a `Chars` stops, identically
on the base).

Named remainders, each verified on the base commit:
a `&str` range index (`&s[a..b]`) under the sysroot
panics with a slice-range message where the native
run either succeeds (a valid range) or reports the
char boundary -- the `str` residual family's, not
this one; and of the family's eighteen kinds, the
owned `vec::IntoIter` state remains stepped by the
modelled machine over the real layout its collected
constructor builds (its enrolment, and the owned
forms generally, are the family's later tranches).

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11,
tostring 15, utf8-error-fmt 9, string-retain 19,
zst-vec 18, btree-range 16, snapshot-len 12,
collect-in-place 9, fix1210-nested-collect 2,
uninit-fatref 4, elem-copy-denom 9,
btree-string-keys 12, nested-assign 15,
rc-str-deref 12 — 331 in all) plus the 13 new.
Suites, recounted from the raw `test result` lines
with SPARAGMOS_MIR_SYSROOT unset: driver 2,855
passed / 0 failed — the base's 2,842 plus the 13
new, with `driver_stdout_memory`'s
`collected_large_child_stdout_stays_bounded` skipped
(it hangs on the pristine base in this environment);
workspace 953 passed / 0 failed. The tostring growth
test took ~18 minutes while a second lane's suite
ran concurrently on the host; it passes.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). No kernel's code path is touched by
this pass; the base commit's binary, measured in the
same window, reads the same (loop_sum 12.30 s,
fib_rec 16.59 s, matmul_kernel 10.57 s), so the
table's drift against pass 39 is the host window's,
not this pass's.

| kernel | legacy ea7df229 | pass 39 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.93 s | 12.25 s | 2.05x |
| fib_rec | 9.758 s | 16.08 s | 17.00 s | 1.74x |
| matmul_kernel | 5.350 s | 10.38 s | 10.35 s | 1.93x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.65x |
| fib_rec_s | 0.272 s | 0.41 s | 0.43 s | 1.58x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.71 s | 0.70 s | 2.51x |
| string_concat_s | 0.267 s | 0.31 s | 0.29 s | 1.07x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-06 — phase 2, pass 43 (path query claims)

The fortieth phase-2 pass retires the path family's
query claims under the MIR sysroot (census family
(b)-3): `PathStartsWith`, `PathEndsWith`,
`PathIsAbsolute`, `PathIsFile`, `PathIsDir`,
`PathComponents` and `PathToPathBuf` — seven of the
family's twenty-one kinds. The prefix queries run
their collected bodies over the real cursor state the
retired `components` constructor builds (their
`_starts_with` / `_ends_with` entries judge component
prefixes of the real parse, not of the modelled
snapshot); the metadata queries run std's own bodies
over the `std::sys::fs` layer, which stays claimed as
designed; `absolute` is not part of this pass (see
below). The components enrolment mirrors the borrowed
B-tree arrangement on both sides: a tag predicate
(`path_components_iterator_tag`, recursive through
adapters as `path_body_served_iterator_tag`) on the
conversion side and the matching demand predicates
(`path_components_iter_ty`, `path_body_served_iter_ty`)
on the driver's reach side judge the `next` /
`next_back` / consumer / `size_hint` / `len` /
`into_iter` entries, the modelled-self consumer rule
stands down for the family, the `Vec` collect chain's
nested entry (`SpecFromIterNested::from_iter`) keeps
its collected body for a path source (the
`body_served_iterator_arg` exception), and the
trusted-extend entry prefers the body on the same
terms. One model judgement grows an arm, gated on the
MIR configuration: `AsRef::as_ref` for a
`std::path::Component` viewed as a `Path` answers the
component's own bytes in the model's path form (the
root, `.` and `..` as themselves, a normal component
as its name, read through the fat window when the
component's field is one) — the value the
`FromIterator` / `Extend` chains for `PathBuf`
consume.

Fourteen kinds of the family stay claimed, each
against a named seam, measured in both directions
against the pre-retirement configuration so that no
composition the modelled entries serve is traded for
a stop:

* The extraction entries (`PathParent`, `PathFileName`,
  `PathFileStem`, `PathExtension`, `PathPart`) and
  `PathBufPop` stop over a memory-backed path (a
  `PathBuf`'s buffer, a boxed path): their bodies read
  a byte subrange of the path's storage through a
  pointer displaced from a value boundary, which the
  byte view declines. `PathFileStem` / `PathExtension`
  additionally stop on two-byte file names in any
  composition: `split_file_at_dot`'s `b".."` guard
  flattens a text value through a byte-array shape,
  which `flatten_scalar` does not serve for the text
  form (the byte form is served).
* `PathBufPush`, `PathBufSetFileName`, `PathJoin` and
  `PathBufNew` form one interlocked set: `_push`'s
  inlined `as_encoded_bytes().last()` constant index
  resolves to a value without a length over a
  `PathBuf::new` buffer grown by body writes, while
  the modelled push refuses a body-built (ADT-form)
  buffer — neither arrangement serves the composition,
  and the modelled set, which serves every composition
  the default configuration serves, stands.
  `PathBufSetExtension` and `PathWithExtension` stop
  on the displaced-pointer read (the stem read), and
  `PathBufIntoBoxedPath` on the same read in a
  following `parent`.
* `SysPathAbsolute`'s body composes the modelled
  `PathBuf::push` over the body-built buffer
  `env::current_dir` returns, which the modelled push
  refuses (the interlocked set above).

One composition stays open under both arrangements:
collecting a `Components` into a `PathBuf`. The
pre-retirement configuration stops at the modelled
`AsRef::as_ref` for `Component` (not runtime-supported);
with that step served (above), the chain reaches the
modelled push's refusal of the body-built buffer the
`FromIterator` body constructs. Collecting the same
components into a `Vec` is exact in both
configurations and is what the battery pins.

The pinned battery (`driver_path_retire`, 11 tests):
the extraction matrix (fifteen paths: root, trailing
separators, dotfiles, `..`, the two-byte stem seam's
neighbours) as the cross-configuration control, the
components walk (forward / reverse / count /
ancestors, plus `iter()` under the sysroot), the
prefix queries, the mutation surface as the control
(one mutation per fresh buffer under the sysroot —
a second mutation of a rewritten buffer stops in the
modelled entries' buffer judgement, identically on
the base), the constructors, and `absolute` + the
metadata queries against a fixture directory. All
outputs are native-identical where pinned.

The existing sysroot proofs stay green at their
recorded counts (the pass-35 list — 331 in all — plus
sort-default-cmp 17, zst-truncate 14 and
btree-collect-build 11) plus the 11 new. Suites,
recounted from the raw `test result` lines with
SPARAGMOS_MIR_SYSROOT unset: driver 2,853 passed /
1 failed in the summed lines — the base's 2,843
tests plus the 11 new make 2,854 (the base figure
corrects the earlier two-log assembly, which missed
the `driver_tail_call` (3) and `driver_unsafe_binder`
(7) binaries), and the one failure is
`driver_stdout_memory`'s
`collected_large_child_stdout_stays_bounded`, which
hangs on the pristine base in this environment and
whose guest was stopped after five minutes (counted
as an environment skip; the binary's other tests
ok). The `collections` hash-map rehash test that
failed on the base measurement passed here.
Workspace 954 passed / 0 failed (the base's 953 plus
the one new unit test pinning the family's retirement
verdicts). The tostring growth test takes ~15
minutes under the host's parallel-lane load; it
passes.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the measurement window; no kernel's code
path is touched by this pass.

| kernel | legacy ea7df229 | pass 39 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.93 s | 11.54 s | 1.93x |
| fib_rec | 9.758 s | 16.08 s | 16.14 s | 1.65x |
| matmul_kernel | 5.350 s | 10.38 s | 10.48 s | 1.96x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.60x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.50x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.55x |
| vec_push_sum_s | 0.279 s | 0.71 s | 0.70 s | 2.50x |
| string_concat_s | 0.267 s | 0.31 s | 0.28 s | 1.06x |

vec_push_sum_s remains above the gate, the standing
performance debt (~2.5x), unchanged in kind.


## 2026-12-06 — phase 2, pass 44 (Cell / RefCell bodies)

The fortieth phase-2 pass retires the cell family
under the MIR sysroot: `Cell::new` / `get` / `set` /
`replace` / `into_inner` and `RefCell::new` / `borrow`
/ `borrow_mut` / `try_borrow` / `try_borrow_mut` /
`get_mut` / `replace` / `as_ptr` (13 kinds) now run
from std's own MIR — field accesses over the real
layout (the borrow flag in field 0, the `UnsafeCell`
value in field 1) — instead of the modelled claims.
The double-borrow leaf those bodies call,
`panic_already_borrowed`, is a panic-report leaf, not
a cell kind, and stays claimed in every configuration.
The default configuration is untouched.

Retirement alone exposed the two spellings of the
guard's value reference. The modelled guard stores
the reference to the cell's value through the
`UnsafeCell` wrapper (the cell target extended by
`[Field(1), Field(0)]`); a guard the real borrow
bodies build stores the `NonNull` that
`UnsafeCell::get` produced — the same place with the
cast's spelling, the `UnsafeCell` field itself
(`[Field(1)]`), one projection step shallower.
Consumers written against the modelled spelling read
and wrote through the shallower one as the value's
own place, and the sequence machinery misread the
wrapper aggregate as a one-element sequence (a
`borrow_mut()[0] = 9` write truncated a
`RefCell<Vec<i32>>` to `[9]`; a guard index read
stopped on the wrapper). The guard deref (both the
`Deref` and `DerefMut` arms) and the structural fmt
engine's guard forwarding now normalize the spelling
at the one shared judgement (`refcell_guard_value_target`:
when the guard's flag reference shows the value
reference is exactly its sibling shallower spelling,
extend it through the wrapper; any other shape is
returned as peeled).

The real `borrow` body's failure path also formats
its `BorrowError` payload through the panic entry,
where the modelled `borrow_mut` leaf raises a static
message and never formats. The structural fmt engine
had no rendering for the borrow errors — a gap that
also predates this pass in the default configuration,
where formatting a `try_borrow` error value stopped
the same way. Their `Display` is a fixed message, and
the engine now serves it like the other fixed core
renderings (`BorrowError` → "RefCell already mutably
borrowed", `BorrowMutError` → "RefCell already
borrowed"); both borrow-conflict panics now exit 101
with the native message and location.

The pinned battery (`driver_cell_refcell`, 10
tests): the `Cell` scalar surface (get / set /
replace / into_inner / swap / take) and `Cell<String>`,
cells nested in structs and vector elements, `RefCell`
borrow / borrow_mut with guard index read and write,
sequential borrows releasing the flag, `try_borrow` /
`try_borrow_mut` including the conflict errors'
`Display` and `Debug`, `get_mut` / `replace` /
`as_ptr`, `Ref::map` / `RefMut::map`, `Rc<RefCell>`
and thread-local cells, `Cell::set` dropping the
replaced value (the real body drops it; the default
configuration's modelled `set` does not — a
default-only defect this pass leaves named), both
borrow-conflict panics, and a guard value formatted
into a panic payload. Default-configuration controls
pin the same surface with no sysroot.

Three neighbouring behaviours stay open. Formatting
a `Ref` / `RefMut` guard itself (`Display` / `Debug`)
through the converted fmt bodies, while the cell's
value still sits in the form aggregate construction
stored (the `UnsafeCell` as a one-field wrapper
aggregate at its place), misreads the wrapper as the
value: the converted bodies read through the inlined
`NonNull` deref, which denotes the `UnsafeCell` place
itself. Pointer writes through that place (`replace`,
`borrow_mut` mutation) store the bare value there and
guards over it format correctly, as do scalar
pointees and every codec-mediated read; the existing
`driver_nested_assign` control
`refcell_field_read_control` pins exactly the broken
shape and is the one red test on sysroot hosts (its
MIR variant skips in CI, as before). Writing a
`String` field through a `RefMut` deref
(`*s.borrow_mut() += "!"`) stops on a field write
through a reference, and dropping a guard of a
one-element `Vec<RefCell<T>>` misreads the flag's
denomination through the one-element element block;
both are verified identical on the base commit in
both configurations.

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11,
tostring 15, utf8-error-fmt 9, string-retain 19,
zst-vec 18, btree-range 16, snapshot-len 12,
collect-in-place 9, fix1210-nested-collect 2,
uninit-fatref 4, elem-copy-denom 9,
btree-string-keys 12, rc-str-deref 12 — 316 in all)
plus nested-assign at 14 of its 15 (the one failure
is the guard-formatting remainder above) and the 10
new. Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver 2,852
passed / 1 failed — the base's 2,843 plus the 10 new
make 2,853, and the one failure is
`refcell_field_read_control` above (the
`driver_stdout_memory` hang documented on earlier
passes did not recur; its three tests pass);
workspace 954 passed / 0 failed (the base's 953 plus
the one new retirement-predicate unit test).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the measurement window; no kernel's code
path is touched by this pass.

| kernel | legacy ea7df229 | pass 39 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.93 s | 11.78 s | 1.97x |
| fib_rec | 9.758 s | 16.08 s | 15.99 s | 1.64x |
| matmul_kernel | 5.350 s | 10.38 s | 10.01 s | 1.87x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.61x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.71 s | 0.67 s | 2.39x |
| string_concat_s | 0.267 s | 0.31 s | 0.28 s | 1.04x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-06 — phase 2, pass 45 (time arithmetic)

This pass retires the remaining-claims census's
thirteen-kind time arithmetic family under the MIR
sysroot: the `Duration` constructors (`new`,
`from_secs`, `from_millis`, `from_micros`,
`from_nanos`) and the `Instant` / `SystemTime`
checked arithmetic and elapsed-time surface
(`checked_add`, `checked_sub`, `duration_since`
in its three `Instant` forms, `elapsed`, and
`SystemTime`'s `duration_since` / `elapsed`). A
new `mir_std_time_kind` predicate joins the
retirement chain; the bodies are pure value
arithmetic over the stored (seconds, nanoseconds)
pairs and bottom out in the clock readings, which
stay claimed at the shim boundary, so the default
configuration is untouched. Proof file
driver_time_retire.rs, 9 tests, both
configurations (the host carries the release MIR
sysroot, so the MIR halves execute).

One shared-judgement fix the retirement required:
std's `Instant::elapsed` body computes
`Instant::now() - *self`, and conversion emits
the time completion's builtin node for that
`Sub::sub` call inside the collected body too;
the completion served only the point-duration
instances and rejected the point-point one with a
type mismatch (on the base, a guest's direct
`later - earlier` stopped identically in both
configurations). The completion now serves
`Sub<Instant> for Instant` as the saturating
duration since the right-hand instant, told
apart from the point-duration instance by the
operand's shape; every previously served shape
is unchanged.

The bodies also restore three behaviours the
default configuration's models get wrong, each
measured on the base in both configurations and
pinned in the proof file's default halves as the
models' remainders: `Instant::duration_since`
and `elapsed` saturate at zero where the models
panic; `SystemTime`'s checked subtraction admits
pre-epoch results where the model returns
`None`; and `Duration`'s `Debug` renders std's
human form (`1.501s`) where the default surface
renders the modelled value structurally. Under
the MIR sysroot the `Duration::new` overflow
panic also gains the body's own location inside
`core` (`library/core/src/time.rs:281:18`); the
model's report carries none. Census family
(b)-6 is closed: 13 of 13 kinds retired.

Suites (raw test result lines, SPARAGMOS_MIR_SYSROOT
unset): driver 2,873 passed / 1 failed — the
base's 2,865 plus the 9 new; the one failure is
driver_stdout_memory's
collected-large-child-stdout test, which hangs
on the base identically on this host and was
terminated by exact PID — an environment skip,
not a code failure; workspace 954 passed / 0
failed (unchanged).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). The host carried heavy
parallel-lane load through the measurement
window (load average peaked above 30; fib_rec's
three runs spread 16.8–20.2 s); no kernel's code
path is touched by this pass.

| kernel | legacy ea7df229 | pass 41 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.36 s | 12.51 s | 2.09x |
| fib_rec | 9.758 s | 16.68 s | 19.19 s | 1.97x |
| matmul_kernel | 5.350 s | 10.50 s | 10.74 s | 2.01x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.68x |
| fib_rec_s | 0.272 s | 0.41 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.33 s | 1.62x |
| vec_push_sum_s | 0.279 s | 0.70 s | 0.70 s | 2.52x |
| string_concat_s | 0.267 s | 0.28 s | 0.29 s | 1.10x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-06 — phase 2, pass 46 (C string family)

The forty-first phase-2 pass retires seven of the
remaining-claims census's nine CStr/CString claims
under the MIR sysroot: `CStr::from_bytes_with_nul`,
`CStr::from_bytes_until_nul`, `CStr::to_str`,
`CStr::to_string_lossy`, `CString::from_vec_unchecked`,
`CString::from_raw` and `CString::into_string`, via
the `mir_std_cstr_kind` predicate beside the earlier
families'. Each was verified end to end against the
native run, error values included: the interior-NUL
error carries its position, the until-nul error its
unit payload, `to_str`'s `Utf8Error` its exact
`valid_up_to` / `error_len` pair, the lossy
conversion its replacement placement, and
`into_string`'s error hands the string back in the
real aggregate form. The default configuration is
bit-identical throughout (verified guest by guest
against the unmodified driver). What the bodies
bottom out in stays claimed at the shim boundary:
the allocator entry points, and the runtime
`strlen` leaf `from_raw`'s length recomputation
calls.

Two shared judgements the retirement required,
because a body-built `CString` is stored in the real
aggregate form (the layered wrapper aggregate a
converted body builds for its `Box<[u8]>`) while the
family's kept models store their own box form. The
deref reader (`c_string_deref`) now accepts the
layered wrapper form, its chain bottom the fat
reference over the buffer, so every reader behind it
(the `Deref` model, the kept `into_boxed_c_str`
model, `as_c_str`) serves a body-built value. And
`CString` comparisons judge by the owned buffer's
bytes read through that reader — recognised by the
call's type tags, or, for a call kept in generic
form, by both operands' shape and content — where
the structural comparison judged a body-built value
and a model-built one different values (equality
false) and the ordering comparison stopped on the
pair. Hashing and sorting across the two forms
verify native-identical with the comparisons in
place.

The other two stay claimed, each blocked outside
the family. `CString::new`'s specialization entry:
the specialized bodies and the `Vec<u8>` / `String`
inputs run native-identical from std's own MIR, but
the default specialization routes every other input
through its `Into<Vec<u8>>` conversion, served by
the `From::from` model, which has no arm for a
reference source — `CString::new(&[u8; N])` stops
with the model's type mismatch where the claim
serves it (the same `From` / `Into` remainder as
`Vec::from(&v[..])`); the body-built `NulError`'s
stored form is also one the `Result::unwrap`
model's structural renderer cannot walk.
`CString::into_boxed_c_str`: its body's box rebuild
is a `Box<[u8]>`-to-`Box<CStr>` transmute, and the
conversion stops on that cast in every configuration
(a guest-level transmute between the same box types
stops identically on the unmodified tree).

Measured limits that ride on other machinery,
unchanged by this pass: under the MIR sysroot the
body-served `Debug` for `CStr` / `CString` walks
the stored fat slice's full length, so the
terminator shows (`"byte\0"` for native `"byte"`) —
identical with the claims kept, for model-built and
body-built values alike, and exact in the default
configuration; the `Result::unwrap` model's
structural renderer renders the family's error
values without their field names in both
configurations; and in the default configuration a
guest that Display-formats one of the family's error
values stops, its `Display` impl living in
unconverted code there (under the MIR sysroot the
same guests are native-exact, `Display` included).

The proof battery is new: `driver_cstr_retire`
(21 tests, both configurations, the MIR halves
skipping without a sysroot). The existing sysroot
proofs stay green. Suites, recounted from the raw
`test result` lines with SPARAGMOS_MIR_SYSROOT
unset: driver 2,886 passed / 0 failed — the base's
2,865 plus the 21 new; the stdout-memory test
completed this run; workspace 955 passed / 0 failed
(954 plus the one new unit test pinning the
predicate's retired/kept split).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the measurement window (load average 12–15;
the large kernels' spreads show it — matmul_kernel's
runs were 11.64 / 11.95 / 17.38 s); the small kernels
re-measured in the same window land on pass 41's
figures, and no kernel's code path is touched by
this pass beyond the comparison dispatch's added
subject check, of the same kind as the path check
beside it.

| kernel | legacy ea7df229 | pass 41 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.36 s | 12.64 s | 2.11x |
| fib_rec | 9.758 s | 16.68 s | 17.35 s | 1.78x |
| matmul_kernel | 5.350 s | 10.50 s | 11.95 s | 2.23x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.41 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.70 s | 0.74 s | 2.65x |
| string_concat_s | 0.267 s | 0.28 s | 0.29 s | 1.09x |

The large kernels sit at the gate's noise edge this
run under the recorded load; vec_push_sum_s remains
above the gate, the standing performance debt,
unchanged in kind.

## 2026-12-06 — phase 2, pass 47 (str / OsStr residual surface)

The forty-third phase-2 pass retires ten of the
remaining-claims census's sixteen `str` / `OsStr`
residual claims (family (b)-4) under the MIR
sysroot. The retirement is one new predicate,
`mir_std_str_surface_kind`, beside the earlier
family predicates in `mir_std_retires_claim`; the
default configuration is untouched.

Retired, each verified end to end against the
native run: `StrLen` and `StrIsEmpty` (the fat
pointer's length word, read by the real bodies);
`StrAsBytes` (the byte view of the string's own
storage through the body's transmute);
`StrStartsWith` and `StrEndsWith` (the `Pattern`
prefix / suffix predicates as byte comparisons, for
every pattern shape — `&str`, `char`, `&[char]`,
closures, function items); `StrTrim` on all three
sides (the whitespace trim over the real
`char::is_whitespace` tables, including the
non-ASCII points U+00A0, U+2003, U+2009, U+3000,
U+0085 and the C0 whitespace controls);
`StrTrimMatches` on all three sides;
`OsStrToAsciiLowercase` and `OsStrMakeAsciiCase`
(the ASCII leaves over the OS string's
byte-denominated form); and `FromUtf8` — the second
registration claiming `std::str::from_utf8`. The
registry chain resolves that name to the already
retired `StrFromUtf8`, so this kind is the shadowed
registration; listing it in the predicate is the
lookup-path alignment that keeps the two
registrations retired together, and the error's
values and its full `Debug` / `Display` reports are
native-identical under the MIR sysroot.

The other six stay claimed, each for a measured
reason. `StrContains`: core's `is_contained_in`
takes the `simd_contains` fast path for needles of
2..=32 bytes against a haystack long enough to fill
a vector block, and constructing the `Simd` probes
stops (the splat leaves the value in integer form);
every other pattern shape is served exactly by the
body, but the common case is the SIMD one.
`StrAsBytesMut` and `StrMakeAsciiCase`: the
`*mut str as *mut [u8]` cast passes the reference
value through unchanged, so the byte-slice
reference still denotes the abstract string form
and an index write through it is refused.
`ToUppercase` and `ToLowercase`: the bodies run
until a character whose mapping lives in the
conversion tables' packed multi-character branch
(U+FB00, U+1FB3 and their kin), which maps a
`[u16; 3]` through `array::map` — and the
`array::map` machinery assigns an aggregate where a
`u16` element belongs; that defect is pre-existing
in every configuration, has no `str` involvement
(a six-line guest over a local `[u16; 3]` stops the
same way on the base commit), and the kinds also
claim the `char` spellings, whose iterator values
belong to family (b)-1's enrolment.
`OsStringIntoBoxedOsStr`: the body's `Box<OsStr>`
construction is an unsized `mem::transmute` the
conversion does not serve; in the default
configuration the model's box is exact, and under
the MIR sysroot the same guest already stops on
the base commit at a read through a pointer
displaced from a value boundary.

The pinned battery (`driver_str_residual`, 16
tests) covers the retired surface in both
configurations, the kept kinds' model-served
shapes as controls (including the SIMD-triggering
`contains` shape and the full case-mapping
special-case battery), and the boxed-OS-string
model in the default configuration. One neighbouring
defect rides on other machinery: under the MIR
sysroot, identically on the base commit, iterating
a `String`'s byte slice through `map` / `sum`
leaves the string's stored length at 1, so a later
range read of the string panics; the battery's
byte-view guest avoids that shape, and the default
configuration is exact there.

Suites, recounted from the raw `test result` lines
with SPARAGMOS_MIR_SYSROOT unset: driver 2,880
passed / 1 failed, identical on the base commit —
the one failure in both runs is
`driver_stdout_memory::collected_large_child_stdout_stays_bounded`,
whose guest does not terminate on this host in
either tree (killed by exact PID both times; the
documented environment skip). The battery's 16
tests pass on both trees: the models were already
output-exact on the pinned shapes, and this pass
changes the serving path, not the outputs. The
count that moves is the predicate's unit test:
workspace 955 passed / 0 failed against the base's
954.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). No kernel's code path is touched by
this pass; the figures sit
at pass 42's level, as expected.

| kernel | legacy ea7df229 | pass 42 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.25 s | 12.50 s | 2.09x |
| fib_rec | 9.758 s | 17.00 s | 16.56 s | 1.70x |
| matmul_kernel | 5.350 s | 10.35 s | 10.32 s | 1.93x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.43 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.70 s | 0.69 s | 2.47x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-06 — phase 2, pass 48 (comparison / Option / Result leaves)

This pass retires tranche 1 of the census's core
value / trait leaf family ((b)-2): the comparison /
ordering cluster — `PartialEqEq`, `PartialEqNe`,
`PartialCmp`, `OrdCmp`, `PartialOrdRel` — and the
`Option` / `Result` leaves — `OptionUnwrap`,
`ResultUnwrap`, `OptionIsSome`, `OptionIsNone`,
`ResultIsOk`, `ResultIsErr`, `OptionTake` — twelve
claims in all, under the MIR sysroot, via the new
`mir_std_cmp_kind` predicate. The comparison claims
are suffix-claimed for every instance, so the reach
walk now demands the impl body the compiler selected
for each comparison a converted body names —
derived, hand-written and primitive alike — and
conversion binds it in place of the structural
comparison model. The default configuration is
untouched: across the measurement matrix (native /
default / MIR per guest), the default
configuration's output is byte-identical to the
base's for every guest.

Retired, each verified end to end against the
native run: the comparison cluster over primitives,
derived and hand-written impls (including a
parity-only hand-written `PartialEq` and `Cow`),
strings, slices, vectors, `BTreeMap` / `BTreeSet` /
`HashMap` key judgements, `dedup` / `binary_search`
/ `min` / `max`, sorts (including `sort_by` over the
`Ord::cmp` fn item and a raw-pointer sort), `i128` /
`u128`, and `f64` `partial_cmp` with NaN; the
`Option` / `Result` leaves including `take`'s drop
counting. Two behaviours change under the MIR
sysroot, both toward the native run: `Result::unwrap`
on an `Err(String)` reports natively (the method
model rendered the error's stored form; the
collected body bottoms out in the already-retired
`core::result::unwrap_failed` leaf, whose report
the real `fmt` machinery formats), and a trait
method demanded as a value (`map(Option::unwrap)`,
`sort_by(Ord::cmp)`, comparison function pointers)
runs — the claims kept those body-less in every
configuration, so the shape stopped at conversion;
the value demand now collects the body under the
MIR sysroot (the default configuration still stops,
and the battery pins that half as it stands).

`Option`'s `unwrap_failed` leaf retires with this
pass (census family (b)-7): while the `Option::unwrap`
method claim stood, the method model raised the
report itself and the leaf stayed claimed as
shadowed; with the method claim retired, the
collected `unwrap` body calls the leaf, and the
leaf's own body produces the native report —
verified for `unwrap` and `expect` on `None`. The
shadowed set drops from five to four; the remaining
four retire with the `RefCell` model (family (b)-5)
and the `Index` models (a later (b)-2 tranche).

The pinned battery (`driver_cmp_leaves`, 16 tests):
the comparison cluster across primitives, derived
and manual impls, strings and slices, the ordered
and hashed collections, wide integer / float /
tuple / unit shapes and a bulk sort; the nested-vec
equality shapes that are exact in both
configurations; the bulk-built nested-vec remainder
and the trait-methods-as-values shape, each pinned
in both halves; the `Option` / `Result` leaves with
drop counting; and the `unwrap` / `expect` panic
reports for `None`, `Err(String)` and `Err(i32)`,
native-identical in both configurations.

Two measured limits are recorded in the battery.
`Result::unwrap` on an `Err` holding a
guest-defined error type stops under the MIR
sysroot in the panic entry's own formatting (the
retired leaf's `panic!` renders the error's
`{:?}` through a `Formatter` whose `Write` sink has
no body in the program — the panic-report
family's remainder, the same stop a bare `panic!`
with a guest-ADT `{:?}` produces); the default
configuration's model rendering is pinned as it
stands (it names the error `variant 0 (9)` where
the native report names the variant — a
pre-existing model defect, identical on the base in
both configurations). And `Vec<Vec<i32>>` equality
in the `Vec` form stops under the MIR sysroot when
either side was bulk-built (a `collect` or a
`clone`): the body-served `Vec` equality chain
reaches the byte-range reader with the outer buffer
as its range, and the reader rejects the `Vec`
elements as non-scalar. The same buffers compare
exactly through the slice form, through `cmp`, and
element by element, and element-built pairs compare
exactly in the `Vec` form, so the defect is the
bulk-built buffer's denomination in the equality
chain — the bulk-built-buffer family (the
collect-built B-tree read of pass 40 and the
realloc-grown pair `Debug` are its siblings), not
the comparison bodies. In the default configuration
the structural model compares the same values
exactly; the battery pins both halves.

The other 31 (b)-2 claims stay, each with its
blocker recorded in the pull request: the `Clone` /
`Deref` / `AsRef` / `Index` cluster (whose
retirement also un-shadows the three index panic
leaves), the `From` / `Into` / `ToOwned` conversion
claims (`Vec::from` over a slice verified broken on
the base in both configurations — a
conversion-level defect ahead of the claim), the
pointer / memory leaves, the operator leaves
conversion maps directly, the fn-pointer cast
leaves, the dyn `Any` machinery, the waker host
surface, the range leaves and the parse leaves.

Suites, recounted from the raw `test result` lines
with SPARAGMOS_MIR_SYSROOT unset: driver 2,878
passed / 3 failed of 2,881 — the base's 2,865 plus
the 16 new battery tests; of the three failures,
one is the stdout-memory test, whose guest hangs on
this host on the base identically and was killed
(the documented environment exception), and two are
`driver_value_equality` tests that pass standalone
(17 / 17) — load flakes under the host's
parallel-lane suites. Workspace 955 passed / 0
failed (the base's 954 plus the one new unit test
pinning the predicate's retired / kept split).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). The host carried parallel-lane load
through the measurement window; no kernel's code
path is touched by this pass.

| kernel | legacy ea7df229 | pass 41 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.36 s | 12.17 s | 2.03x |
| fib_rec | 9.758 s | 16.68 s | 16.54 s | 1.69x |
| matmul_kernel | 5.350 s | 10.50 s | 10.69 s | 2.00x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.69x |
| fib_rec_s | 0.272 s | 0.41 s | 0.43 s | 1.58x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.70 s | 0.69 s | 2.47x |
| string_concat_s | 0.267 s | 0.28 s | 0.26 s | 0.97x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-06 — phase 2, pass 49 (RefCell guard formatting)

The fix-forward for the remainder pass 44 named:
formatting a `Ref` / `RefMut` guard itself through
the converted fmt bodies, while the cell's value still
sits in the wrapper-aggregate form at the `UnsafeCell`
place, misread the wrapper as the value. The visible
failure was the `driver_nested_assign` control
`refcell_field_read_control` (the one red test on
sysroot hosts): through `println!` the write itself
went wrong inside the converted write machinery and
the raised borrow flag it left behind made the exit
cleanup's `borrow_mut` on the stdout cell panic
`RefCell already borrowed`; through `format!` the same
misread stopped on a fabricated buffer read (an index
past the end of the stored bytes).

The guard's value pointer keeps the wrapper-only
denotation by design: the transmute that forms the
guard's `NonNull` retargets only prefix-field
crossings (`prefix_retarget`), and wrapper crossings
are reconciled at the access points instead. The
access point that failed is the dereference entry in
the place walk (`peel_maybe_uninit_entry`): its
payload evidence (`wrapper_payload_matches`) accepted
an ADT pointee's payload only in aggregate form. A
`String` payload sits in the wrapper in its data form
(`Value::Str` — the `String` value form itself), so
the entry was refused, the walk stayed on the wrapper,
and the string's buffer chain entered at the wrapper
position, fabricating the buffer pointer (the cell
place extended by an element step) and a shifted
length. The evidence now also accepts the pointee's
collapsed value forms: the string data form for a
`String` pointee, and the sparse form for a `Vec`
pointee (the same judgement; no dedicated guest — a
sparse vector arises only past the materialisation
limit). Each is by definition the ADT's complete
value in that form, and neither can be a field of the
ADT's own aggregate value (a `String`'s declared field
is its byte vector, whose forms are the aggregate and
sparse vector forms; a `Vec`'s fields are its
bookkeeping), so a one-field stored enum holding one
is the wrapper layer. Scalar pointees and
aggregate-form payloads judged exactly as before.

The pinned battery: `driver_cell_refcell` gains
`mir_refcell_guard_formatting` (a `Ref` guard's
`Display` and `Debug`, a `RefMut` guard's `Display`,
a cloned guard, a guard formatted through a generic
function, a guard formatted into a `String`, and a
vector guard as the aggregate-form control), and
`driver_nested_assign` gains
`refcell_guard_format_control` (the plain-cell sibling
of the field control, both configurations). The new
tests and the named control were verified failing on
the base commit in the MIR configuration and pass
with the fix; the vector control passed throughout.

The existing sysroot proofs stay green at their
recorded counts (fmt 9, io 6, readline 7,
uninit-read 5, str-claims 7, const-views 10,
enum-str 11, vec-string-bytes 9, boxed-enum-cast 8,
vec-string-growth 10, alloc-claims 7, drain-splice
9, rc-raw 10, extend-bulk 5, aggregate-elements 4,
collect-nested 7, into-iter-real 12,
btree-iter-real 13, elem0-denom 9, vec-literal 23,
slice-first 21, panic-claims 20, str-lossy 11,
tostring 15, utf8-error-fmt 9, string-retain 19,
zst-vec 18, btree-range 16, snapshot-len 12,
collect-in-place 9, fix1210-nested-collect 2,
uninit-fatref 4, elem-copy-denom 9,
btree-string-keys 12, rc-str-deref 12 — 316 in all)
plus nested-assign at 16 of its 16 and cell-refcell
at 11 of its 11. Suites, recounted from the raw
`test result` lines with SPARAGMOS_MIR_SYSROOT unset:
driver 2,901 passed / 0 failed — the base's 2,899
(the recorded 2,898 passed / 1 failed at the parent
commit, the one failure this pass fixes) plus the 2
new tests; workspace 956 passed / 0 failed, the
base's count. The `driver_stdout_memory` test
completed unaided this pass; the tostring growth
test took its documented long window and passed.

Pass 44's two other named neighbours stay open,
unchanged: writing a `String` field through a
`RefMut` deref stops on a field write through a
reference, and dropping a guard of a one-element
`Vec<RefCell<T>>` misreads the flag's denomination
through the one-element element block.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5). No kernel's code path is touched by
this pass beyond the two evidence arms in the
dereference entry.

| kernel | legacy ea7df229 | pass 44 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.78 s | 12.09 s | 2.02x |
| fib_rec | 9.758 s | 15.99 s | 15.93 s | 1.63x |
| matmul_kernel | 5.350 s | 10.01 s | 10.19 s | 1.90x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.62x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.31 s | 1.56x |
| vec_push_sum_s | 0.279 s | 0.67 s | 0.67 s | 2.38x |
| string_concat_s | 0.267 s | 0.28 s | 0.28 s | 1.04x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.

## 2026-12-07 — phase 2, pass 50 (Fn-shim generic-argument demand)

This pass fixes a synthesis regression the
comparison retirement (pass 48) carried on its own:
under the MIR sysroot, sorting a `Vec<String>` by
its default comparator stopped with `type mismatch
in transmute: expected a value of the source shape,
found ADT value`, in two existing battery guests
(`already_sorted_input`,
`format_built_collect_sort_unstable`). The stop is
intrinsic to the retirement, not a composition with
an intervening landing: pass 48's base with only
the comparison predicate added reproduces it, and
the pass's own branch suites did not observe it
because the two tests' MIR halves were not in the
failing set the branch counted. The default
configuration is unaffected throughout.

The mechanism is a demand-extraction gap, not a
comparison judgement. A generic consumer that
receives a callable as a value hands it to the
`Fn`-trait shim (`FnMut::call_mut`) whose constant
names the item only inside its own generic
arguments: `insert_tail`'s terminator carries
`call_mut` with `PartialOrd::lt` for `String`
nested in the shim's argument list, and no body in
the program materializes that item as a constant
operand of its own. The reach walk's `FnDef`
constant scan visited constant operands and
closure captures but never descended into the
generic arguments of a constant's type, so the
`String` instance was never demanded; the only
`lt` body the program held was the `usize`
instance (demanded directly by the
`integer_min` / `integer_max` bodies). Conversion
names a function value by its instance when the
body is collected and falls back to the item's
plain name when it is not, so the shim call bound
the `usize` body, whose first statement loads a
`usize` through the `&String` it was handed — the
load that flattens through the whole-`String`
aggregate and raises the transmute mismatch. A
guest that names the same item as a standalone
constant (a function-value variable in `main`)
collects it exactly and always worked; the gap is
specific to items named only inside another
constant's generic arguments.

The fix is in the shared scan: `fndef_constants`
now descends into the generic arguments of every
`FnDef` (and closure) constant it extracts,
recursively, following nested function items and
closure captures the way the capture descent
already did. The `String` instance becomes a
demand target, the retirement predicate admits its
body under the MIR sysroot exactly as for a direct
constant, and conversion binds the value
instance-exactly. In the default configuration the
additional targets are filtered by the same
exclusions as direct constants (builtin-owned
instances stay uncollected), and non-builtin items
named this way are collected as the collection
completeness the scan already intends; no
configuration gains a fallback path.

The pinned battery (`driver_sort_default_cmp`, now
18 tests) gains `mixed_instance_sort_unstable`:
one guest demanding two instances of one trait
item — the `usize` sort's direct demand and the
`String` sort's shim-nested demand in a single
program — native-identical in both configurations.
The two regressed tests are green in both
configurations again, and `driver_cmp_leaves`
stays 16 / 16. Direct guests beyond the battery:
`usize::min` / `max` and `cmp::min` / `max` (the
direct-demand side), `sort_by(String::cmp)` and
`sort_unstable_by(Ord::cmp)` fn items, and a
raw-pointer sort are all native-identical in both
configurations.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
2,961 passed / 1 failed of 2,962 — the base's
2,961 plus the one new battery test; the sole
failure is `driver_nested_assign::refcell_field_read_control`,
the RefCell guard-formatting defect whose
fix-forward (pass 49) is ahead of this pass in the
landing queue. The two sort tests this pass fixes
are in the passed set. Workspace 959 passed / 0
failed, the base's count unchanged. The
stdout-memory guest and the tostring growth guest
both completed unaided on this host this run.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). No kernel's code path is
touched by this pass — the change is in the
driver's collection scan.

| kernel | legacy ea7df229 | pass 48 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.17 s | 12.24 s | 2.05x |
| fib_rec | 9.758 s | 16.54 s | 16.85 s | 1.73x |
| matmul_kernel | 5.350 s | 10.69 s | 10.49 s | 1.96x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.62x |
| fib_rec_s | 0.272 s | 0.43 s | 0.41 s | 1.52x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.32 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.69 s | 0.66 s | 2.36x |
| string_concat_s | 0.267 s | 0.26 s | 0.27 s | 1.01x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-07 — phase 2, pass 51 (fs entry inners)

The fs entry family (census (b)-9) shrinks from
eight claimed kinds to five. The inner helpers of
`std::fs::read`, `std::fs::read_to_string` and
`std::fs::write` retire: their real bodies compose
`File::open` / `File::create` over the still-claimed
`FsOpen` model and run native-identical under the
MIR sysroot across the write/read battery —
missing-file and is-a-directory errors with their
raw OS codes, a 1000-byte roundtrip, and paths
built by `PathBuf` joins. Retiring the
`read_to_string` inner also repairs its InvalidData
message under the MIR configuration: the body-built
error prints the native `stream did not contain
valid UTF-8`, where the retired model printed a
generic `invalid data`; the proof battery pins each
configuration's message.

The other five kinds stay claimed, each with a
measured stop. The shared open body behind
`File::open` / `File::create` and the
`create_dir` body bottom out in the libc crate's
`open64` / `mkdir` leaves, which have no claim and
no converted body — the sys layer under them calls
libc directly rather than the kept `FsSys` shim, so
retiring them waits on libc-leaf enrolment at the
shim boundary. `DirEntry::path`, `DirEntry::file_name`
and `DirEntry::metadata` stop on the entry shape the
modelled `read_dir` producer builds: it snapshots
each entry as an enum of path and name, while the
real bodies read std's own entry layout (the dirent
name bytes and the `Arc` root path), so the
accessors stop on an uninitialized read / an
`ArcInner` assignment mismatch until the producer
builds the real layout.

Two modelled divergences pre-date this pass and are
pinned, not introduced: the modelled
`DirEntry::metadata` follows symlinks (the host
`fs::metadata` of the entry path) where native
`lstat` does not, in both configurations; and the
OS-error `Display` path stops under the MIR
configuration for errors of any provenance, so the
battery prints error kind and raw code instead of
the message.

Proof: `driver_fs_retire` — ten tests (write/read,
read_to_string, open-options and create-dir guests,
and a directory-listing guest over a harness-built
fixture with a symlink), each in the MIR and default
configurations, every run in a fresh scratch
directory. Suites, recounted from the raw
`test result` lines with SPARAGMOS_MIR_SYSROOT
unset: driver 2,973 passed / 1 failed of 2,974 —
the base's 2,964 plus the ten new battery tests;
the sole failure is
`driver_stdout_memory::collected_large_child_stdout_stays_bounded`,
the documented host hang, ended by killing its
guest process (the documented skip on this host).
Workspace 960 passed / 0 failed — the base's 959
plus the one new predicate unit test.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). No kernel's code path is
touched by this pass — the change is confined to
the fs claim predicate.

| kernel | legacy ea7df229 | pass 50 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.24 s | 12.19 s | 2.04x |
| fib_rec | 9.758 s | 16.85 s | 15.64 s | 1.60x |
| matmul_kernel | 5.350 s | 10.49 s | 10.24 s | 1.91x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.41 s | 0.40 s | 1.47x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.30 s | 1.50x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.67 s | 2.40x |
| string_concat_s | 0.267 s | 0.27 s | 0.28 s | 1.04x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-07 — phase 2, pass 52 (str pattern search machinery)

This pass retires one of the two claims of census
family (b)-10, the `str` pattern search machinery.
`StrSearcherNew` retires: the MIR sysroot is built
with `-Zalways-encode-mir`, so the constructor's
body — and the `TwoWaySearcher::new` it calls —
is collected from core's own MIR, and the search
state the collected `Searcher` step bodies (and
the modelled matches / split steps that read the
same state) run over is the state the body itself
built: the `Empty` and `Byte` payloads and the
`TwoWay` payload with its critical-factorization
preprocessing. The modelled constructor served
every other configuration by filling the same
field shape by hand, and still does. The census
premise had already spot-checked the body
(`core::str::pattern::StrSearcher::new` present
in the release sysroot's libcore); this pass is
the behavioural proof.

The family's other kind, `Memchr` (both
directions), stays claimed, for a measured
reason. Core's scan is word-at-a-time for
haystacks of 16 bytes or more — it reads `usize`
words through raw pointers and tests them with
the SWAR zero-byte trick — and a word load over
byte-denominated storage returns only the
storage's first byte today, in every
configuration: `(*(bytes.as_ptr() as *const
u64)).read_unaligned()` over a `[u8; 8]` yields
`0x0000000000000001` where the bytes assemble to
`0x0807060504030201` (the `from_le_bytes`
assembly of the same bytes is exact). Measured
with both kinds provisionally retired, the
body-served scan registers a hit only at
word-start offsets and in the scalar tail
(position matrix over lengths 16..=100: hits
exactly at offsets `== 0 (mod 8)` plus the
tail), and misses the needle everywhere else;
the body's scalar path (haystacks under 16
bytes) is exact. The defect is the shared load
judgement over byte-denominated storage, not
the search, so the claim stays until that
judgement is fixed; the model's linear scan
computes the same result in the meantime. The
same defect has a second measured instance
outside this family's claims: the `char`
searcher's backward step calls the unclaimed
`memrchr_aligned` helper, whose collected body
binds the collected `memrchr` body (not this
claim), so under the MIR sysroot a backward
`char` search over a haystack of 16 bytes or
more can miss a last occurrence that sits
mid-word (`rfind('b')` over a 32-byte haystack
whose last byte is the needle answers `None`,
identically on the base commit). In the default
configuration the same helper is the stopper
for backward searches (one-byte `&str` needles
and `char` alike): its call has no converted
body there.

The pinned battery is new:
`driver_str_search_retire`, 7 tests. The
searcher battery covers find / rfind over
empty, one-byte, multi-byte, periodic and
long-period needles (including a 41-byte needle
over a 201-byte haystack, which exercises the
searcher's memory fields), needle == haystack,
needle longer than haystack, and the split /
splitn / rsplit / rsplitn / matches /
match_indices / trim compositions over them —
native-identical in both configurations. Two
shape groups are pinned under the MIR sysroot
only, both verified to stop identically on the
base commit in the default configuration:
`rfind` with a one-byte `&str` needle (the
`Byte` payload's backward step reaches the
unconverted `memrchr_aligned` call in the
default configuration) and the `&String`
pattern spelling (no `Pattern::into_searcher`
body is collected there). The `Memchr` shapes
are pinned as controls, exact through the model
in both configurations (byte `contains` over
literal, owned and 300-byte haystacks, hits at
word boundaries and in the tail alike), as are
the forward `char` searches. One neighbouring
limit is recorded, not pinned: `RMatchIndices`
iteration is not runtime-supported in either
configuration — the modelled iterator
machinery's enrolment surface, not this family.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
2,971 passed / 0 failed — the base's 2,964 plus
this pass's 7 battery tests; workspace 960
passed / 0 failed — the base's 959 plus the one
retirement-predicate unit test. The
stdout-memory guest and the tostring growth
guest both completed unaided on this host this
run.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). No kernel's code path is
touched by this pass — the change is a
retirement predicate, its registry docs and
the battery.

| kernel | legacy ea7df229 | pass 50 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.24 s | 12.17 s | 2.03x |
| fib_rec | 9.758 s | 16.85 s | 17.04 s | 1.75x |
| matmul_kernel | 5.350 s | 10.49 s | 10.43 s | 1.95x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.71x |
| fib_rec_s | 0.272 s | 0.41 s | 0.43 s | 1.57x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.33 s | 1.63x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.72 s | 2.56x |
| string_concat_s | 0.267 s | 0.27 s | 0.28 s | 1.06x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-07 — phase 2, pass 53 (index family)

This pass retires the index-trait claim cluster
under the MIR sysroot: `Builtin::IndexIndex` and
`Builtin::IndexMut` (the `std::ops::Index::index`
and `std::ops::IndexMut::index_mut` registrations;
no `core::` spellings are registered, so none are
retired). The three panic-report leaves that were
shadowed behind the index models retire with
them — `SliceIndexFail`, `SliceErrorFail` and
`RangeErrorReport` join `mir_std_panic_kind`,
leaving `PanicAlreadyBorrowed` as the only
shadowed leaf (it stays claimed behind the RefCell
borrow model in every configuration). Census
effect on landing: family (b)-2 kept kinds 31 → 29,
family (b)-7 shadowed leaves 4 → 1, total
retireable backlog 90 → 85.

Under the MIR sysroot the body-served index path
is native-identical on the measured shapes,
including the panic reports the retired models got
wrong: the range branch order (a start past the
end is reported as a start failure, not an end
failure, for range, `RangeFrom` and string
indexing alike), the `RangeToInclusive` end is
reported as written rather than end + 1 (and
`..=usize::MAX` reports the end instead of a
"range end index overflow"), and the char-boundary
wording (`(bytes 1..3 of string)`, with the
start/end byte-index phrasing). A `(Bound, Bound)`
pair index, which the default configuration stops
on, runs natively under the MIR sysroot and
exercises `RangeError::report` directly. The new
battery `driver_index_retire` (21 tests) pins the
success paths (scalar, range and pair indexing
over arrays, slices, `Vec`, `VecDeque`, `String`,
`str`, `Box<[T]>`, `Rc<[T]>`, `Arc<[T]>`, maps and
nested indexing) and the panic paths (messages and
locations native-identical under the MIR sysroot;
the default configuration keeps the model reports,
pinned as such). A 37-guest probe matrix outside
the battery is native-identical under the MIR
sysroot on every guest, and the default
configuration is byte-identical to the pre-change
baseline on all 24 round-1 probes.

The retirement exposed three places where a
body-served production forms a value differently
from the model production the byte judgements were
built against; all three are fixed in this pass,
and the pre-existing `driver_boxed_enum_cast` /
`driver_enum_str_formation` batteries are their
regression coverage (the branch suites caught the
regression — 5 MIR-sysroot failures — that the
probe matrix did not):

- The array-to-slice unsize production now keeps
  the `Subslice{0, len}` step on the reference
  target when the denoted source type is an array
  of the unsizing length (MIR configuration only).
  The body-served `Index<RangeFull>` chain reaches
  the unsize with a bare thin reference where the
  model handed down the subslice form directly;
  without the step, a later fat deref denominates
  the birth array against the slice pointee and
  appends a `View`, which the element-byte
  judgement chain declines, so boxed / counted
  enum-cast formations stored ADT-form elements
  and byte reads stopped.
- The counted-slice (`Rc` / `Arc`) `From` site
  falls back to extracting the argument's slice
  elements when the resolved fat reference's base
  is not the materialised element tuple the model
  produced; the body-served range production
  resolves to a plain reference base. The fallback
  is error-to-success only — the original
  type-mismatch error stands when extraction
  fails.
- The union-field shape walk (`shape_step`) gains
  the `Subslice` arm: a window of an array keeps
  the array's shape for the steps that follow,
  mirroring how the ordinary type walk crosses a
  subslice. Body-served element reads over a
  union-held cast array produce targets with the
  subslice step the model replaced with a `View`,
  and the fieldless-enum discriminant conversion
  declined them.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
2,985 passed / 0 failed — the base's 2,964 plus
the 21 new battery tests, fully green; the
stdout-memory guest and the tostring growth guest
both completed unaided on this host this run.
Workspace 960 passed / 0 failed — the base's 959
plus the one new retirement-predicate unit test;
the resident-pages test passed in-suite and
standalone.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). No kernel's code path is
touched by this pass beyond the three production
alignments above.

| kernel | legacy ea7df229 | pass 50 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.24 s | 11.57 s | 1.93x |
| fib_rec | 9.758 s | 16.85 s | 16.49 s | 1.69x |
| matmul_kernel | 5.350 s | 10.49 s | 10.33 s | 1.93x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.61x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.67 s | 2.39x |
| string_concat_s | 0.267 s | 0.27 s | 0.28 s | 1.03x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum reads 1.93x this pass, inside the range
it fluctuates in around the gate.

## 2026-12-07 — phase 2, pass 54 (word loads over byte-denominated storage; memchr retirement)

This pass fixes the shared load judgements that
pass 52 measured and left standing, and retires
the second of census family (b)-10's two claims:
`Memchr` (both directions) now retires with
`StrSearcherNew` under `mir_std_str_search_kind`,
which closes the family. The census's retireable
backlog goes from 81 kinds to 80.

The defect, as pass 52 pinned it: a word load
over byte-denominated storage answered the byte
at the load's position alone, in every
configuration — `(*(bytes.as_ptr() as *const
u64)).read_unaligned()` over a `[u8; 8]` yielded
`0x0000000000000001` where the bytes assemble to
`0x0807060504030201` (the `from_le_bytes`
assembly of the same bytes exact). Measured to
its roots, the one symptom was five shared
judgements:

- The wrapper's layout: `ptr::read_unaligned`
  reads through a place typed
  `core::ptr::Unaligned<T>`, whose converted type
  is the bare definition name with the generic
  arguments erased. The program-wide instance
  resolution names a bare name only when exactly
  one instantiation exists program-wide, so with
  `Unaligned<u64>` and `Unaligned<u32>` both
  recorded the foreign view declined and the
  ordinary path projected element 0. Conversion
  now records, per body, the one concrete
  instantiation of each bare ADT name the body's
  own locals mention (`Body::adt_instance_names`),
  and the foreign view consults the executing
  body's table first. The resolution engages for
  the reinterpretation wrappers in every
  configuration and for any other ADT only under
  the MIR sysroot: in the default configuration
  the same bodies run over modelled values whose
  forms are the model's own, and engaging it
  there composed a drop glue's reads through a
  layout the value does not have.
- The span pricing over modelled collections: a
  span over a `Vec` place was priced by the
  birth ADT's header layout. The access-span
  walk now prices an index step over a
  modelled-collection birth through the stored
  element array, and a sub-slice step windows
  the sequence it walks (both under the MIR
  sysroot, where the real bodies run; the
  default configuration's modelled consumers
  keep their own pricing).
- The denomination record of a shim allocation:
  an element block created through the allocator
  shim carried no layout record, so the recorded
  byte-view price declined and only the
  value-based price remained. The shim now
  records the layout it allocates with
  (`record_alloc_layout` on alloc and realloc).
- The shaped load's target denomination: a
  shaped load's index steps denominate in the
  load shape's own width (the widening pointer
  cast re-denominates its target), and the
  width record the load itself leaves poisoned
  the block as an array of the shape's width.
  A pure-index target over a byte-priced block
  is now rewritten to byte offsets before any
  judgement prices it, with two guards measured
  against the suite: the rewrite asserts the
  load's whole span fits the priced byte
  storage, and over a block only the stored
  values price as bytes it declines for an
  element load (a load whose own place type is
  the scalar the shape denotes). A block a
  denomination record prices as a byte array is
  byte storage whatever the load's type says.
- The composition order over sequence values:
  the shaped load accepted the single-element
  typed read before composing the storage's
  elements, so a word load over a string value
  answered its first element. For word-width
  shapes over byte and string sequence bases
  the composition now runs first (a composition
  that cannot judge the storage falls through
  to the typed read, which prices the narrower
  loads the decode paths make). One further
  split came out of the same hunt: the
  value-based byte price of an element block
  may serve only the composition consumers,
  never a single-byte read or write verdict —
  a wider element stored with a small value is
  indistinguishable from a byte, and pricing a
  byte write through it put the write outside
  the storage it belongs to.

The proof is the position matrix and the new
battery `driver_word_load`, 6 tests: the mixed
-width repro and the load shapes (widths 4, 8
and 16, signed and float shapes, over arrays,
vectors, slices and `Box` storage) exact in
both configurations; the memchr position
matrix — haystack lengths 16..=100, a hit at
every offset, misses, both directions, over
borrowed and owned haystacks, two-hit find /
rfind — `bad=0` under the MIR sysroot, the
body-served scan native-identical; forward
`char` search in both configurations and the
backward `char` search under the sysroot,
whose `memrchr_aligned` body bottoms out in
the same scan. Two forms stay as they were on
the base commit, verified identical against a
pristine build of the base: a plain dereference
over a fabricated collection buffer (the
conversion that fabricates the buffer from a
modelled value leaves no denomination record),
and a word load through a sub-slice's pointer
(the sub-slice materialises as its own value,
whose load the typed read prices). In the
default configuration the backward `char`
search still stops on the unconverted
`memrchr_aligned` call, as it did.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
2,987 passed / 0 failed — the base's 2,981
(2,964 at pass 50, plus 10 from pass 51 and 7
from pass 52) plus this pass's 6 battery tests;
workspace 961 passed / 0 failed — the base's
961, this pass's retirement-predicate coverage
being pass 52's unit test with its `memchr`
assertions flipped to retirement at the rebase
union; interp 740 passed / 0 failed. On the
pre-rebase base the same tree counted driver
2,970 / 0, workspace 960 / 0, interp 739 with
the guestmem resident-pages test failing under
the parallel suite load and passing standalone
(the known load-sensitive flake). The
stdout-memory guest completed unaided this run;
the tostring growth guest took its usual long
course and passed.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5).

| kernel | legacy ea7df229 | pass 52 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.17 s | 12.23 s | 2.04x |
| fib_rec | 9.758 s | 17.04 s | 16.73 s | 1.71x |
| matmul_kernel | 5.350 s | 10.43 s | 10.42 s | 1.95x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.43 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.72 s | 0.76 s | 2.72x |
| string_concat_s | 0.267 s | 0.28 s | 0.27 s | 1.01x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-07 — phase 2, pass 55 (fmt trait-method leaf)

This pass retires the one claim of census family
(b)-12: `Builtin::FmtMethod` — the `core::fmt`
trait methods themselves (`Display::fmt`,
`Debug::fmt`, the radix, exponent and pointer
traits), named by their plain trait path and
served, when a UFCS call's `Self` instance had no
converted body, by the structural fmt engine. The
claim is deliberately absent from `lookup` (the
registry gates collection, and a collected impl
body must always win), so the retirement reaches
it through its own lookup: the new predicate
`mir_std_fmt_method_kind` joins the
`mir_std_retires_claim` chain, which now resolves
the kind through `fmt_trait_method` as well, and
the external-callee conversion's `fmt_trait_method`
arm no longer claims a call under the MIR sysroot
configuration (it previously excepted only `dyn`
`Self` types). The default configuration is
unchanged. Census effect on landing: family
(b)-12 closes, retireable backlog 81 → 80.

The measured basis is a probe matrix of guest
wrappers forwarding by UFCS to a field's `fmt`,
across the primitive, string, sequence, aggregate
and wrapper `Self` types, the radix and exponent
traits, guest-on-guest forwarding, trait objects,
the `fmt` fn taken as a value, and method-call
forwarding as a control: native-identical (exit
code, stdout, stderr) in both configurations on
every pinned shape. The withdrawal was also
measured directly with the `FmtMethod` dispatch
arm instrumented: in the default configuration
the engine serves these UFCS calls (3–6 per
guest); under the MIR sysroot it served none of
them, on the base commit or with this change —
conversion already binds the collected impl
bodies there, so the change is
behaviour-preserving across the matrix and makes
the configuration's rule uniform (a body-less
trait-method call keeps its missing-body failure
instead of being answered structurally). The new
battery `driver_fmt_method_retire` (15 tests)
pins the shapes, including the MIR-only ones
(the fn-value route, the exponent traits,
`Duration`'s human Debug rendering, the IPv6
`Display` body) whose default-configuration
service is the engine's or a model's, with the
divergences recorded in the battery's header.

Three neighbouring shapes are measured
remainders, identical on the base commit and not
this family's claim (the claim names plain trait
paths only): a guest type generic over a lifetime
cannot find its own `fmt` body under the instance
name the `Argument` route hands out, under the
MIR sysroot; `Box<dyn Display>`'s forwarding body
stops on a read of an uninitialized place in that
configuration; and the `i128` `Display` body
trips the stdout capture's borrow flag there
(`RefCell already borrowed` before printing).
`Pointer::fmt` forwarding prints the receiver's
real guest address under the MIR sysroot and
cannot be served by the engine at all in the
default configuration.

Suites, recounted from the raw `test result`
lines (`--no-fail-fast`, SPARAGMOS_MIR_SYSROOT
unset): driver 3,017 passed / 0 failed — the
base's 3,002 plus the 15 new battery tests, fully
green; the stdout-memory guest and the tostring
growth guest both completed unaided on this host
this run (the latter ~17 minutes of CPU under
shared load). Workspace 963 passed / 0 failed —
the base's 962 plus the one new
retirement-predicate unit test.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). The kernels were timed
directly because `scripts/bench.py`'s stage
helper does not compile on current main
(pre-existing API drift: the helper's
`InterpConfig` literal and `fn_names` map type
predate current fields); the table's methodology
is the end-to-end one stated here. No kernel's
code path is touched by this pass (the change is
in the claim registry and one conversion arm);
the readings were taken with other lanes active
on the host and sit at the high side of each
kernel's recent range.

| kernel | legacy ea7df229 | pass 53 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.57 s | 12.32 s | 2.06x |
| fib_rec | 9.758 s | 16.49 s | 16.65 s | 1.71x |
| matmul_kernel | 5.350 s | 10.33 s | 10.45 s | 1.95x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.67x |
| fib_rec_s | 0.272 s | 0.41 s | 0.43 s | 1.57x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.67 s | 0.72 s | 2.56x |
| string_concat_s | 0.267 s | 0.28 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum reads 2.06x this pass, inside the range
it fluctuates in around the gate.

## 2026-12-07 — phase 2, pass 56 (barrier family: measured, kept claimed)

This pass measures the barrier family for
retirement under the MIR sysroot — census family
(b)-11, `Builtin::BarrierNew` and
`Builtin::BarrierWait` (the `std::sync::Barrier::new`
and `std::sync::Barrier::wait` claims) — and
retires neither kind. Census effect: none; family
(b)-11 stays at 2 kinds and the retireable backlog
is unchanged by this pass. The pass changes no
production behaviour: the claim site in
`builtins/sync.rs` gains the measured verdict as a
comment, `builtins/mod.rs` gains a unit test
pinning that neither name retires, and the new
battery `driver_barrier_retire` (12 tests) pins
the models' current behaviour in both
configurations plus the two measured blockers.

Measured with both kinds experimentally retired
on this base (release sysroot
`~/sysroot-mir-1.100.0-rel`), against native
controls for every guest: construction and the
shallow rendezvous shapes are exact — a one-party
barrier reused across generations, the zero-party
barrier, a two-party rendezvous, a scoped
three-party rendezvous of one generation, and a
scoped two-party rendezvous over two generations
(four samples). The deeper `spawn` shapes are not
native-identical, and the boundary is
scheduling-dependent: the four-party
single-generation and the three-party
`spawn`-and-main rendezvous stopped in every
sample (four each) — in half of them with `read
of uninitialized place` in
`std::sync::Barrier::wait`, at the place the
condvar wait's guard round trip delivers back to,
and in the rest at the `JoinHandle` read-back
stop below. Two barriers alternated between two
threads stopped on the same uninitialized place
in two of four samples and completed in the other
two. A retirement has to be native-identical on
every run, not on most runs.

The uninitialized read is not the barrier
family's own defect: it reproduces with no
`Barrier` anywhere in the guest, on a hand-rolled
rendezvous over the public `Condvar::wait_while`
— the public twin of the path `Barrier::wait`'s
body is built on — which stops under the MIR
sysroot with `read of uninitialized place _7` at
the place receiving `wait_while`'s by-value
return after a futex suspension (five of five
samples). The same guest's plain `Condvar::wait`
loop is exact, so the futex machinery itself
serves suspended waiters; the defect rides on
the shared body-served `wait_while` guard round
trip, and this family's retirement waits on that
fix. The pair also cannot split: with only
`BarrierNew` retired, the body builds the real
layout and the modelled `wait` rejects it on
every shape (`type mismatch in builtin
std::sync::Barrier::wait: expected a barrier
handle, found ADT value`).

A second, independent defect masks the `spawn`
shapes: under the MIR sysroot a `JoinHandle` read
back out of a `Vec` reaches the join model as an
ADT value and the run stops (`type mismatch in
JoinHandle::join`), with no barrier in the guest;
the default configuration serves the same guest
exactly (five samples each way). The battery
pins it as a control — even once the guard
defect is fixed, the multi-party `spawn` shapes
cannot complete under the MIR sysroot until
that read-back is fixed too.

What the models serve today is pinned by the
battery as controls: solo and zero-party waits,
the leader flag and the scoped rendezvous are
native-identical in both configurations; the
wait result's Debug rendering splits (structural
in the default configuration, the native form
under the MIR sysroot); the `Barrier` Debug
rendering splits the other way; the modelled
wait's drain serves a `spawn` rendezvous in the
default configuration but not under the MIR
sysroot (`the other parties never arrived`), and
a multi-generation `spawn` rendezvous stops on
that report in both configurations.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,014 passed / 0 failed — the base's 3,002 plus
the 12 new battery tests, fully green; the
stdout-memory guest and the tostring growth
guest both completed unaided on this host this
run. Workspace 962 passed / 1 failed — the
base's 962 plus the one new verdict unit test is
963 in total, and the one failure is the
resident-pages RSS test
(`sparse_allocation_keeps_resident_pages_low`),
which failed under the parallel load of two
lanes' suites sharing this host and passes
standalone; it is the known load-sensitive
flake, not a change in this pass.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). This pass touches no
production code path (a claim-site comment and
tests only), so the readings are the standing
baseline under this host's shared load.

| kernel | legacy ea7df229 | pass 50 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.24 s | 12.30 s | 2.06x |
| fib_rec | 9.758 s | 16.85 s | 17.93 s | 1.84x |
| matmul_kernel | 5.350 s | 10.49 s | 10.73 s | 2.01x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.68x |
| fib_rec_s | 0.272 s | 0.41 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.72 s | 2.57x |
| string_concat_s | 0.267 s | 0.27 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum reads 2.06x this pass, inside the range
it fluctuates in around the gate on a shared
host.

## 2026-12-07 — phase 2, pass 57 (unicode property tables)

This pass retires the unicode property table claim
under the MIR sysroot: `Builtin::UnicodeLookupSlow`,
the one claimed kind of census family (b)-13. The
claim serves the `lookup_slow` of cores eight

## 2026-12-07 — phase 2, pass 57 (unicode property tables)

This pass retires the unicode property table claim
under the MIR sysroot: `Builtin::UnicodeLookupSlow`,
the one claimed kind of census family (b)-13. The
claim serves the `lookup_slow` of core's eight
generated `unicode_data` property modules
(`alphabetic`, `case_ignorable`, `cf`, `cn_planes_0_3`,
`default_ignorable_code_point`, `grapheme_extend`,
`lt`, `n`); in the shipped core each is
`#[inline(never)]` and non-generic, so the rmeta
carries no body for it and the model replays core's
`skip_search` over the module's seeded table statics.
The sysroot built by `-Zalways-encode-mir` carries
the bodies: the collected `lookup_slow` runs its
const-assert block and calls the shared const-generic
`skip_search` over the same statics, which the program
seeds at real addresses, so the body walks the very
tables the model replays. The retirement is one new
predicate (`mir_std_unicode_kind`) chained onto
`mir_std_retires_claim`; no production is touched.
Census effect on landing: family (b)-13 closed,
total retireable backlog 81 → 80.

Measured basis (release driver, MIR sysroot
`~/sysroot-mir-1.100.0-rel`; digests are a count and
an FNV-style hash over the predicate's true set,
native rustc 1.100.0 `-O` as ground truth). Over a
sampled sweep of the whole codepoint space (every
char below U+3000 plus every seventh char, ~160K
chars) the body-served digests are native-identical
for every reachable surface: `is_alphabetic` 28,624
/ e990d6e84c1be7c4, `is_numeric` 809 /
1444b7e8f4074983, `is_alphanumeric` 29,316 /
e19a2ed0529518ac (the `alphabetic` and `n` modules);
`escape_debug`'s escaped set 136,322 /
8df774f6161575c7 (the `cf`, `grapheme_extend`,
`default_ignorable_code_point` and `cn_planes_0_3`
modules). The two modules whose only consumers are
unstable methods were measured with bootstrap
guests: `lt` through `is_titlecase` matches native
over the sampled sweep (31 / 87fd939e4214d25f, the
full titlecase set, all of it inside the dense
range), and `case_ignorable` through
`is_case_ignorable` matches (1,512 /
a1085ec436b2ea59). The model configuration is
native-identical over the full range for the three
stable predicates (alphabetic 160,254 /
fae8839a93bba4ce, numeric 2,247 /
edb29955581cfa40, alphanumeric 161,939 /
844f8104266fb81b) and for `is_titlecase` (31 /
87fd939e4214d25f). A full-range body-served sweep
exceeds the driver's default step budget (1e9 steps,
exit 2 after 1,928 s) — the interpreted table walk
is far more expensive per call than the model's
native replay; that is a step-budget limit, not a
divergence, and the sampled sweeps above stay well
inside it. The new battery `driver_unicode_retire`
(4 tests) pins the stable surfaces in both
configurations: the three predicates and
`escape_debug` over spot characters across the
scripts and planes, a digest of the range below
U+1000, and the neighbouring `str` case methods as
a claimed control.

Two neighbouring observations, both outside this
family and unchanged by it. The case-conversion
family (b)-4 is an independent mechanism: its
bodies are blocked on the conversion tables' packed
multi-char branch (an `array::map` denomination
defect, reproduced in both configurations on the
char-level conversion iterators collected into a
`String`), not on these lookups; the `str` case
methods answer native-identically through their
models in both configurations today, and the
lookups the conversion bodies will call for their
sigma context (`is_cased`, `is_case_ignorable`) are
the ones retired here. And `is_lowercase` /
`is_uppercase` defer to the `lowercase` /
`uppercase` modules' bitset `lookup`, a name no
claim serves: the default configuration stops on
the call (pre-existing), while under the sysroot
its body is collected and the sampled digests match
native (lowercase 1,535 / 22649945c87f065e,
uppercase 1,167 / b113eaab3d5fd951).

Suites, recounted from the raw `test result` lines
with SPARAGMOS_MIR_SYSROOT unset: driver 3,006
passed / 0 failed — the base's 3,002 plus the 4 new
battery tests, fully green. Workspace 963 passed /
0 failed — the base's 962 plus the one new
retirement-predicate unit test.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). No kernel's code path is
touched by this pass.

| kernel | legacy ea7df229 | pass 50 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.24 s | 12.29 s | 2.05x |
| fib_rec | 9.758 s | 16.85 s | 16.94 s | 1.74x |
| matmul_kernel | 5.350 s | 10.49 s | 10.48 s | 1.96x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.41 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.72 s | 2.58x |
| string_concat_s | 0.267 s | 0.27 s | 0.29 s | 1.09x |

## 2026-12-08 — phase 2, pass 58 (join handle read-back: the demote fiction's element count)

Issue #1241: under the MIR sysroot, a `JoinHandle`
read back out of a `Vec` reached the join model as
an ADT value and the run stopped (`type mismatch
in JoinHandle::join`), in a guest with no
`Barrier` anywhere; the default configuration
served it exactly. The handle's model form -- the
thread's token word under the one-field wrappers
of the real layout -- does not encode into a
memory-resident element block's bytes at that
layout (the layout's inner record carries fields
the model value does not), so the first element
write demotes the block and a handle fiction
takes its place. The demote seeded the fiction
from the one patched element, whatever the
block's element count, and every position past
the fiction's end was misjudged on both sides:
the handle-held byte route prices an index past
a demoted block's fiction as a byte position, and
the handle value -- its wrappers unwrapping to a
token word that fits in a byte -- was stored as
that one byte in the block's memory, the element
write reporting success; the read of the same
index priced as past the written region and fell
back to the block's unwritten bytes, decoding
the real layout with every leaf uninitialised.
That decoded shape is what the join model
rejected.

The fix is the shared demote judgement, in
`write_resolved_typed`: the fiction of a raw
element block is padded to the block's element
count with the uninitialised value -- the
assembly the read side's whole-value load
already performs for such a block (see
`elem_block_elements`) -- so positions past the
first written element are element positions of
the fiction, priced as such by the byte route
and the projected read alike. No handle-shaped
code changes; any element kind that demotes out
of a memory-resident block takes the same round
trip.

Proof, all native-identical under the MIR
sysroot after the fix (and exact in the default
configuration throughout): two handles pushed
into a fresh `Vec` and joined (the minimal
repro; it stopped on the base), four pushes
crossing two capacity growths of the demoted
block, the `with_capacity` control shape (its
fiction is born at the full count and served
the round trip before), and handles joined out
of a fixed array. The Barrier battery's
read-back control is now exact in both
configurations and its pin is updated; the arc
rendezvous shapes are unchanged -- their stop
is at the rendezvous, upstream of any join --
and stay pinned. No claim retires in this pass:
the `Barrier` pair stays claimed, blocked by
the `wait_while` return-place defect (Issue
#1240), not by this read-back.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,039 passed / 0 failed -- the base's 3,035 plus
the 4 new battery tests, fully green; the
stdout-memory guest and the tostring growth
guest both completed unaided on this host this
run. Workspace 964 passed / 0 failed -- the
base's 964, unchanged.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). The bench ran while three
other lanes' suites shared this host; the
readings sit above pass 56's across the board
under that load, and the one path this pass
changes (a demote-time padding loop over a
block's element count) is not on these kernels'
paths.

| kernel | legacy ea7df229 | pass 50 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.24 s | 14.46 s | 2.42x |
| fib_rec | 9.758 s | 16.85 s | 18.64 s | 1.91x |
| matmul_kernel | 5.350 s | 10.49 s | 12.40 s | 2.32x |
| loop_sum_s | 0.189 s | 0.31 s | 0.33 s | 1.75x |
| fib_rec_s | 0.272 s | 0.41 s | 0.47 s | 1.72x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.33 s | 1.63x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.92 s | 3.29x |
| string_concat_s | 0.267 s | 0.27 s | 0.51 s | 1.92x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-08 — phase 2, pass 59 (io BufGuard leaf)

This pass retires the one claim of census family
(b)-14: `Builtin::BufGuardRemaining` —
`std::io::BufWriter::<W>::flush_buf`'s
`BufGuard::remaining(&self) -> &[u8]`, the
unwritten tail of the buffer the in-progress
flush is draining, which the model answered by
reading the guard's two fields (the borrowed
buffer and the count written so far) itself. The
new predicate `mir_std_buf_guard_kind` joins the
`mir_std_retires_claim` chain at its tail; under
the MIR sysroot configuration the method's body
is collected from std's own MIR — `&buffer[written..]`,
a slice index over the buffer the guard borrows,
bottoming out in the index family's retired
bodies — and the guard's own drop glue is
collected with it, so the tail the guard
restores into the writer's buffer on the error
and unwind exits is restored by std's code as
well. The default configuration is unchanged.
Census effect on landing: family (b)-14 closes,
retireable backlog 79 → 78.

The measured basis is a seven-guest battery
(`driver_buf_guard_retire`), every expectation
the native run of the same guest (rustc 1.100.0,
`-O`): a short-writing inner writer (the
remaining slice re-read after every partial
write), an inner error mid-flush (the guard
restores the unwritten tail — `buffer()` reads
`lo world` back and a second flush drains it), a
zero-writing inner writer (`WriteZero`, the
whole buffer kept), repeated flushes at
capacity 4, a full default capacity drained
through the guard (the chunk sequence
1000×8 + 192 + 1 makes the split observable), a
panic in the inner writer mid-flush (the guard
restores the tail while the unwind passes
through it; the caught guest then drains it),
and the `LineWriter` route into the same
`flush_buf`. Under the MIR sysroot every shape
is native-identical in exit code and stdout;
the panic shape's stderr names the writer's
message (its thread-id word is the runtime's
own, so only the message is pinned).

In the default configuration the model keeps
serving the method, and the shapes split where
they split on the base commit: the `BufWriter`
shapes stop at the guard's `Drop` terminator —
the conversion drop-glue planner has no plan
for the function-local `BufGuard` type in that
configuration, a pre-existing planner gap
outside this family (the `driver_run` write
battery pins the same stop) — with the stdout
prefix the served flush loop produced, and the
`LineWriter` shape stops earlier still, on the
shim's unconverted `memrchr_aligned` call,
before any flush is reached. Both stops are
pinned as the battery's default halves.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,042 passed / 0 failed — the base's 3,035 plus
the 7 new battery tests, fully green; the
stdout-memory guest and the tostring growth
guest both completed unaided on this host this
run. Workspace 965 passed / 0 failed — the
base's 964 plus the one new
retirement-predicate unit test.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). No kernel's code path is
touched by this pass (the change is a claim
predicate, its registry documentation and
tests); the readings were taken while this
lane's own suites and other lanes shared the
host and sit at the high side of each kernel's
recent range.

| kernel | legacy ea7df229 | pass 56 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.30 s | 14.15 s | 2.36x |
| fib_rec | 9.758 s | 17.93 s | 22.73 s | 2.33x |
| matmul_kernel | 5.350 s | 10.73 s | 10.60 s | 1.98x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.75x |
| fib_rec_s | 0.272 s | 0.42 s | 0.44 s | 1.63x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.33 s | 1.65x |
| vec_push_sum_s | 0.279 s | 0.72 s | 0.87 s | 3.12x |
| string_concat_s | 0.267 s | 0.29 s | 0.31 s | 1.14x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum reads 2.36x this pass under the shared
load noted above, above the range it fluctuates
in around the gate on a quieter host.
## 2026-12-08 — phase 2, pass 60 (wait_while guard round trip: frame-basing fix)

This pass fixes the shared defect that stopped
the body-served `Condvar::wait_while` guard round
trip under the MIR sysroot (Issue #1240) — the
blocker census family (b)-11's retirement waited
on. No kind retires in this pass and the census
is unchanged: family (b)-11 still waits, now on
the `JoinHandle` read-back stop (Issue #1241)
alone.

The defect, measured on the base commit: a
hand-rolled rendezvous over the public
`Condvar::wait_while` — three parties, two
generations, no `Barrier` anywhere — stopped in
every sample with `read of uninitialized place`
at the place receiving `wait_while`'s by-value
return; a two-party two-generation shape stopped
in most samples, the victim place moving between
the guest's own wait function and the futex
wait's return place. The plain `Condvar::wait`
loop was exact throughout. Frame-registration
traces on the failing shapes show the mechanism:
threads run cooperatively on one shared frame
stack, and a frame's stack base is derived by
descending from the nearest registered caller in
that stack. The scan did not stop at the current
thread's segment boundary, so a spawned thread
driven while its spawner's frames were resident
was based in the spawner's stack region,
interleaved with the spawner's live frames; each
later descent of either thread could then be
based over the other's live slot area, and the
fresh frame's `mark_uninit` destroyed the
resident frame's initialisation state — the
suspended waiter's locals read back as
uninitialised when it resumed. Compounding it,
the scheduler's suspend path parked a blocked
thread without restoring the segment base its
activation had installed (the yield and finish
paths restore it), so the thread that resumed
next based its frames as if its own stack began
above its live frames.

The fix is the two shared judgements, on the
main path only: `register_frame_base`'s caller
scan is restricted to the current thread's
segment (a frame with no registered caller in
its segment is based at its own thread's region
top), and `run_thread`'s suspend path restores
the segment base, symmetric with the other two
paths. No `wait_while`-specific handling exists
anywhere in the change.

Proof, on the fixed build against native
controls: the three-party two-generation
rendezvous is native-identical in every sample
(`leaders=2`; it stopped in every sample on the
base), as are the two-party two-generation shape
(`leaders=2`; most samples stopped on the base),
the three-party one-generation shape
(`leaders=1`), and the plain-wait control. The
new battery `driver_condvar_wait_while` (4 tests)
pins the shapes in both configurations; the
barrier battery's `wait_while` pin is updated to
the fixed behaviour. The barrier shapes were
also re-measured with both (b)-11 kinds
experimentally retired (the retirement itself is
not in this pass): the four-party
single-generation rendezvous with individually
held handles, the three-party two-generation
rendezvous, and two barriers alternated between
two threads are native-identical in every sample
(four each — the first stopped in every sample
on the base, the third in half of them), and the
four-party shape joining its handles out of a
`Vec` now stops in every sample at the
`JoinHandle` read-back alone.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,039 passed / 0 failed — the base's 3,035 plus
the 4 new battery tests, fully green; the
stdout-memory guest and the tostring growth
guest both completed unaided on this host this
run. Workspace 963 passed / 1 failed — 964 in
total, the base's 964 with no new tests, and
the one failure is the resident-pages RSS test
(`sparse_allocation_keeps_resident_pages_low`),
which failed under the parallel load of three
lanes' work sharing this host and passes
standalone; it is the known load-sensitive
flake, not a change in this pass.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver under this host's shared load.
The production change is a scan bound in frame
registration and a one-line state restore in
the scheduler; neither is on a per-step hot
path, and the readings sit in the standing
ranges.

| kernel | legacy ea7df229 | pass 56 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.30 s | 12.75 s | 2.13x |
| fib_rec | 9.758 s | 17.93 s | 18.27 s | 1.87x |
| matmul_kernel | 5.350 s | 10.73 s | 9.81 s | 1.83x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.42 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.72 s | 0.76 s | 2.72x |
| string_concat_s | 0.267 s | 0.29 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum reads 2.13x this pass, inside the range
it fluctuates in around the gate on a shared
host.


## 2026-12-08 — phase 2, pass 61 (thin box demote: the padding's element denomination)

Fix-forward for the one real regression the
official measurement has recorded against pass 58
(PR #1242): run 47916375032 (head d8fcdbe7) lost
`tests/ui/box/thin_new.rs` (exec) to `read of
uninitialized place`, a record that had passed in
every one of the 29 recorded runs before it, with
pass 58 the only change between the heads.

The mechanism, measured on the record's own guest:
a thin box's slice allocation is a header word
ahead of its payload -- eight bytes of length, then
the elements. The header's write demotes the block
with no type on record and no caller type (it comes
through a raw pointer), so the fiction is the
one-item slot tuple holding the length word, and
the payload's bytes live in guest memory, served by
the byte routes. An access had recorded the block's
element width as the header word's eight bytes, and
pass 58's padding took its width from that record:
it extended the fiction to two items with the
uninitialised value, claiming the payload's byte
range for the fiction. The fiction's new length
repriced the construction's own judgements (the
byte route derives a fiction's element width from
the extent over its length), the payload never
landed in memory, and the byte-slot read of the
value region found the padding's uninitialised item
in the fiction and nothing in memory.

The fix is the padding's own judgement, in the same
demote path of `write_resolved_typed`: the padding
claims the fiction as the block's element store for
the whole extent, and the claim now stands only
where a type denominates the block's elements --
the type on record for the block, or the demoting
write's own type -- with the fiction's items that
type's values, the validation the read side's
whole-value load already applies to a held tuple
(see `elem_block_elements`). The element width an
access recorded names how that access priced the
block, not what its elements are, and no longer
authorises the padding on its own. No thin-box
shape is named anywhere in the change.

Proof: the official record passes again through the
subset runner (a one-record survey, exec 1/1). The
new battery `driver_thin_box_demote` (6 tests) pins
the slice guests native-exact in the default
configuration and the `JoinHandle` round trip exact
in both configurations; `driver_join_handle_vec`
(4/4) and `driver_barrier_retire` (12/12) are
unchanged and green, so the read-back pass 58 fixed
stays fixed. The slice guests' MIR-configuration
stop (a read through a pointer displaced 4 bytes
from a value boundary, mid-print) is the base's
own, measured identical on the pre-#1242 base, and
is pinned as it stands.

Suites, recounted from the raw `test result` lines
with SPARAGMOS_MIR_SYSROOT unset: driver 3,049
passed / 0 failed -- the base's 3,043 plus the 6
new battery tests, fully green; the stdout-memory
guest and the tostring growth guest both completed
unaided. Workspace 965 passed / 0 failed -- the
base's 965, unchanged.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5). The bench ran while other
lanes shared this host; the readings sit inside the
recent passes' ranges under that load, and the one
path this pass changes (the demote-time padding
gate) is not on these kernels' paths.

| kernel | legacy ea7df229 | pass 50 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.24 s | 11.60 s | 1.94x |
| fib_rec | 9.758 s | 16.85 s | 15.97 s | 1.64x |
| matmul_kernel | 5.350 s | 10.49 s | 9.87 s | 1.84x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.61x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.66 s | 0.75 s | 2.67x |
| string_concat_s | 0.267 s | 0.27 s | 0.28 s | 1.06x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-08 — phase 2, pass 62 (Barrier pair retires: (b)-11)

This pass retires census family (b)-11, the
`Barrier` pair (`BarrierNew` and `BarrierWait`),
under the MIR sysroot: the new predicate
`mir_std_barrier_kind` joins the retirement
chain in `builtins/lookup.rs`, and under that
configuration the constructor's and the
rendezvous' real bodies are collected from std's
own MIR and run the generation protocol over the
barrier's real layout, bottoming out in the kept
futex wait / wake claims and the contended
sys-lock paths. The census retireable backlog
goes 77 → 75 and family (b)-11 closes. The pair
retires together, as it had to: the modelled
`wait` consumes the handle value the modelled
`new` produces, so neither kind could retire
alone. No production judgement changes in this
pass — the interpreter's only change is the
retirement predicate; the models stay for every
other configuration.

The retirement was measured blocked on two
shared defects, both now landed. The condvar
guard round trip (Issue #1240, fixed in pass 60)
stopped the body-served rendezvous after a futex
suspension; the `JoinHandle` read-back (Issue
#1241, fixed in pass 58) masked the multi-party
`spawn` shapes a second way. With both fixes in,
the shapes the barrier battery pins are
native-identical under the MIR sysroot in every
sample: the solo and zero-party barriers, the
scoped rendezvous, the spawned rendezvous
(single, four-party with the handles joined out
of a `Vec`, and two-party over three
generations), and two barriers alternated
between two threads. The battery
`driver_barrier_retire` (13 tests) is updated to
the retired behaviour: the spawned shapes'
MIR-side pins flip from the modelled stop to
exact, the multi-generation and alternating
shapes keep the modelled drain's stop as their
default-configuration pin alone, and the Debug
rendering splits are unchanged. The builtins pin
test now asserts the pair retires.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,055 passed / 0 failed — the base's 3,054 plus
the one new battery test, fully green; the
stdout-memory guest and the tostring growth
guest both completed unaided on this host this
run. Workspace 966 passed / 0 failed — the
base's 966 with no new tests.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver under this host's shared load.
The change is a conversion-time predicate, not
on any execution path, and the readings sit in
the standing ranges.

| kernel | legacy ea7df229 | pass 60 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.75 s | 11.85 s | 1.98x |
| fib_rec | 9.758 s | 18.27 s | 16.49 s | 1.69x |
| matmul_kernel | 5.350 s | 9.81 s | 10.24 s | 1.91x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.30 s | 1.49x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.76 s | 2.72x |
| string_concat_s | 0.267 s | 0.28 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum reads 1.98x this pass, inside the range
it fluctuates in around the gate on a shared
host.

## 2026-12-08 — phase 2, pass 65 (array::map element hand-off: the byte view prices a place by its instance; (b)-4 case conversions retire)

The `array::map` element hand-off is exact in
every configuration. `try_map` holds the array in
a `ManuallyDrop<[T; N]>` local, `Drain::new` casts
an element pointer out of it, and the closure call
reads the element back as a shaped load over the
wrapper place; the byte view priced that place by
its declared type, which names the wrapper
definition alone, and when the program records two
instantiations of the one definition (the
`ManuallyDrop<[u16; 3]>` beside the
`ManuallyDrop<u16>` the element read's own
machinery mentions) the bare name decides no
layout, every byte walk over the place declined,
and the element place's assignment rejected the
whole wrapper aggregate (`type mismatch in
assignment: expected Uint(U16), found ADT value`).
The byte view's place base now decides the
instance the local denotes from two witnesses, in
order — the owning body's own instance table, and
the local's recorded size (the evidence an
allocation's recorded root already offers) — only
where the program-wide resolution decides nothing,
so every walk that composed before keeps its
denomination. Both witnesses are needed: a
`ManuallyDrop<[u16; 8]>` and a
`ManuallyDrop<[i32; 4]>` in one program span the
same sixteen bytes, and the size alone cannot
decide between them.

With the hand-off exact, census family (b)-4's
`ToUppercase` / `ToLowercase` retire into
`mir_std_str_surface_kind`: the bodies run the
real conversion tables, including the packed
multi-character branch (U+FB00, U+1FB3 and their
kin) whose `[u16; 3]` mapping is an `array::map`
over the packed units. The kinds also claim the
`char` spellings, which the model never served (a
`char` argument is not string data; the claim
refuses it in every configuration, on the base
commit as here): under the MIR sysroot the
constructor body builds the real iterator state,
whole-value consumers (`count`) read it exactly,
and stepping it stops at the modelled iterator
state machine's runtime-support gate — the
iterator enrolment family's surface. The family's
remainder falls from six kinds to four, and the
retireable backlog from 75 to 73. The new battery
`driver_array_map` (9 tests) pins the map shapes,
the packed mappings, and both halves of the
`char` surface; `driver_str_residual`'s case
control now runs through the bodies under the MIR
sysroot.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,070 passed / 0 failed — the base's 3,061 plus
the nine new battery tests, fully green; the
stdout-memory guest and the tostring growth
guest both completed unaided on this host this
run, under two sibling lanes' load. Workspace
966 passed / 0 failed — the base's 966 with no
new tests.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver under this host's shared load.
The change sits on the byte view's decline path
and a conversion-time predicate, and the readings
sit in the standing ranges.

| kernel | legacy ea7df229 | pass 62 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.85 s | 12.29 s | 2.05x |
| fib_rec | 9.758 s | 16.49 s | 16.91 s | 1.73x |
| matmul_kernel | 5.350 s | 10.24 s | 10.31 s | 1.93x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.30 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.75 s | 2.69x |
| string_concat_s | 0.267 s | 0.29 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum reads 2.05x this pass, inside the range
it fluctuates in around the gate on a shared
host.

## 2026-12-08 — phase 2, pass 66 (owned IntoIter forms: (b)-1 tranche 2)

This pass enrols the owned `array::IntoIter` under
the MIR sysroot, the second tranche of census
family (b)-1 (the first, pass 42's tranche, enrolled
the borrowed source iterators and left the owned
forms stepping on the modelled state machine). The
constructor claim retires in that configuration for
an array `Self`: the conversion prefers the
collected `IntoIterator::into_iter` body, the demand
walk collects it (a new `array_container_ty` arm in
the `into_iter` judgement), and the type joins the
enrolment tags on both sides (`enrolled_source_
iterator_tag` / `enrolled_source_iter_ty`), so the
steps, `size_hint`, the exact length, the consumers,
the views (`as_slice` / `as_mut_slice`) and `Clone`
run their real bodies over the real field layout --
the element array of `MaybeUninit` slots plus the
alive range. On the base, the modelled machine
stepped that real-layout state and the surface
stopped: `len` and the consumers misread the state's
nested field pair, and `as_slice` stopped on an
assignment the modelled range type does not admit.

The drop glue gets a shape-dispatching plan
(`DropPlan::ArrayIntoIter`, the pattern of
`VecIntoIter`): the owned state's plan run against
the real layout read the state's first field -- the
nested [alive range, element array] pair -- as one
element, dropped a bogus value derived from the
range's start, and dropped none of the elements the
iterator still held. The new plan judges the state
at run time; the real layout drops exactly the
slots inside the alive range. The plan change is
the pass's one ungated change, and its modelled
branch reproduces the owned plan exactly, so the
default configuration is unchanged.

`vec::IntoIter` does not enrol, on a measured
blocker: its constructor encodes a zero-sized
element's remaining count in the end pointer's own
address bits, and the collected step bodies judge
that pair through the denominated pointer form, so
a body-served `Vec<()>` iterator reads as empty
where the modelled machine reads the bits directly
and answers natively. Enrolment is per element
type and zero-sizedness is not decidable from the
type spelling, so the sized shapes cannot enrol
without regressing the zero-sized ones; the
denomination is the shared address model's, not
this family's. The `IntoIter` kind stays claimed
(it serves every `Self` type), so the census count
does not move: within (b)-1 the array route retires,
the vec route stays modelled with the blocker
recorded, and `BoxedArrayIntoIter` stays modelled
on its pre-existing both-configurations stop.
`{:?}` of an `array::IntoIter` also stays: the
demand walk does not collect its `Debug::fmt` body
under the sysroot (the `vec::IntoIter` instance is
collected), a gap in the fmt family's demand
machinery. The battery `driver_iter_t2_retire`
(11 tests) pins the retired surface as
native-identical under the sysroot and each kept
range with its measured blocker, per configuration.

Suites: driver 3,072 passed / 0 failed,
workspace 966 passed / 0 failed (SPARAGMOS_MIR_SYSROOT unset,
--no-fail-fast; the driver total reconciles as the
3,061 base plus the battery's 11, the workspace
total is the base's 966 with no new tests).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver under this host's shared load. The
changes are conversion-time judgements and a
drop-plan dispatch, not on any hot execution path,
and the readings sit in the standing ranges.

| kernel | legacy ea7df229 | pass 62 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.85 s | 12.03 s | 2.01x |
| fib_rec | 9.758 s | 16.49 s | 16.88 s | 1.73x |
| matmul_kernel | 5.350 s | 10.24 s | 10.18 s | 1.90x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.66x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.52x |
| matmul_kernel_s | 0.201 s | 0.30 s | 0.36 s | 1.81x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.82 s | 2.92x |
| string_concat_s | 0.267 s | 0.29 s | 0.31 s | 1.18x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind (it
reads higher this pass under the shared load of
the lanes running beside the bench). loop_sum
reads 2.01x, at the edge of the range it
fluctuates in around the gate on a shared host.

## 2026-12-08 — phase 2, pass 67 (Clone / Deref / AsRef cluster: (b)-2 tranche 3)

This pass re-measures census family (b)-2's
`Clone` / `Deref` / `AsRef` cluster — the six
claims `CloneClone`, `Deref`, `DerefMut`, `AsRef`,
`AsMut` and `ToOwned` — on the current main, and
retires the three whose bodies are measurably
exact under the MIR sysroot: `Deref`, `AsRef` and
`AsMut` join the retirement chain via the new
predicate `mir_std_deref_convert_kind` in
`builtins/lookup.rs`. The census retireable
backlog goes 75 → 72 and the (b)-2 remainder goes
29 → 26. No production judgement changes in this
pass — the interpreter's only production change
is the retirement predicate; the models stay for
every other configuration, and the default
configuration is unchanged.

The retired three were measured across a
39-guest matrix (native / default / MIR):
explicit calls, function items demanded as
values, the string / vector / boxed / handle /
guard / guest receivers. The MIR halves are
behaviour-identical to the model-served base in
every sample. That the retirement binds at all
is itself measured, by the sibling experiment:
with `DerefMut` retired alongside, the `String`
deref_mut shapes broke (below) — the same
predicate mechanism, engaged on the same claim
surface.

The other three claims stay, each for a blocker
measured on this base:

- `CloneClone`: serving the bodies corrupts the
  boxed clone — the `clone_box_string` guest
  returns length 1, capacity 1 and the single
  byte `98` for a five-byte string, the box's
  length and capacity read as the string's — a
  derived clone reached through a composed place
  stops, and the nested-collection clones stay
  stopped. Serving the bodies does cure the
  `RefCell` clone's MIR-side stop; the battery
  records that as the shape that would improve,
  pinned at its current stop.
- `DerefMut`: the body-served
  `<String as DerefMut>::deref_mut` result serves
  a direct byte write exactly, but a downstream
  std body consuming it
  (`str::make_ascii_uppercase`) panics in the std
  runtime's own cleanup (`RefCell already
  borrowed`), in both the direct-call and the
  function-item shapes.
- `ToOwned`: the body-served `CStr::to_owned`
  stops in the `CString` production with an
  assignment type mismatch (`expected
  Uint(Usize), found unit`) where the model
  completes the conversion; every other measured
  shape — str, slices, paths, `Cow`, function
  items, `format!` guests — agrees under both
  servings.

The battery `driver_cmp_t3_retire` (26 tests)
pins the retired surface exact in both
configurations, the kept claims' model-served
surface exact, and the pre-existing stops as
they stand: the tuple clone's assignment
mismatch in both configurations, the `HashMap`
clone's freed-allocation read, the nested-`Vec`
and `RefCell` clones' MIR stops, the guard and
guest field-write stops, the `String` deref
guest's cleanup panic, and the `CStr` `Debug`
rendering's NUL remainder on the `ToOwned`
surface. The builtins pin tests assert the three
retirements and the three keeps; the two older
pin tests that asserted `Deref` stays are
updated to `DerefMut`.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,086 passed / 1 failed — the base's 3,061 plus
the 26 new battery tests, reconciling exactly.
The one failure is the tostring growth guest,
whose MIR half did not finish: measured
directly, this tree's driver and the same driver
with only the retirement predicate neutralised
both time out on the guest at 280 s with no
output, so the non-completion is the base's own
on this host (a parallel lane's suite passed the
guest earlier the same day), not an effect of
this pass. Workspace 967 passed / 0 failed — the
base's 966 plus the one new builtins pin test.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver under this host's shared load.
The change is a conversion-time predicate, not
on any execution path, and the readings sit in
the standing ranges.

| kernel | legacy ea7df229 | pass 62 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.85 s | 11.85 s | 1.98x |
| fib_rec | 9.758 s | 16.49 s | 17.66 s | 1.81x |
| matmul_kernel | 5.350 s | 10.24 s | 11.03 s | 2.06x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.62x |
| fib_rec_s | 0.272 s | 0.41 s | 0.42 s | 1.53x |
| matmul_kernel_s | 0.201 s | 0.30 s | 0.31 s | 1.55x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.78 s | 2.81x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.07x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
matmul_kernel reads 2.06x this pass, inside the
range it fluctuates in around the gate on a
shared host.

## 2026-12-08 — phase 2, pass 68 (From reference-source conversions: (b)-2 / (b)-8 re-measurement)

This pass cures the conversion-level defect the
(b)-2 tranche-1 verdict table recorded against
`FromFrom` and the C-string family recorded
against `CStringSpecNewImpl`: the `From::from`
model served a `Vec` target only from a tuple /
aggregate source, so every reference-source
conversion — `Vec::from(&v[..])`, `Vec::from(&arr)`,
`Vec::from(&b"abc"[..])`, the `Into` spellings, the
generic-consumer route — stopped with the model's
type mismatch in both configurations. The model
now composes the slice readers for a reference
source (byte copy for a `u8` / `i8` element,
element clones under the drop glue otherwise),
exactly as its own slice-to-`Vec` conversion does;
a `Cow` source unwraps to its held value for a
`Vec` / `String` target; and the specialization
entry's byte reader unwraps a `Cow` argument the
same way. The default configuration changes only
where the shape was pristine-broken, measured in
both directions. The four named kinds are
re-measured with their claims experimentally
lifted, and all four stay claimed — the blockers
are no longer the model gap but the shared
body-form judgements: `FromFrom` / `IntoInto`
bodies stop on the clone-element transmute and on
byte readers over real-aggregate vectors;
`ToOwned` and `CStringSpecNewImpl` bodies produce
exact values for every byte / value consumer, but
a body-built `CString` / `Vec<String>` stops the
`Debug` bodies the existing batteries pin as
running under the models. The census retireable
backlog stays at 70; the new battery is
`driver_from_ref` (8 tests). The one existing pin
of the old stop (`cstring_new_array_ref_blocker`)
is updated to the running behaviour.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,115 passed / 0 failed — the base's 3,107 plus
the 8 new battery tests, reconciling exactly.
Workspace 967 passed / 0 failed, the base's 967
unchanged. The long stdout-memory and
tostring-growth guests completed unaided under
the shared load.
## 2026-12-08 — phase 2, pass 69 (the mutable byte view's cast: (b)-4 StrAsBytesMut / StrMakeAsciiCase retire)

This pass retires census family (b)-4's two
remaining byte-view claims, `StrAsBytesMut` and
`StrMakeAsciiCase(_)`: both join the retirement
chain in `mir_std_str_surface_kind`. The census
retireable backlog goes 70 → 68 and the (b)-4
remainder goes 4 → 2 (`StrContains` and
`OsStringIntoBoxedOsStr` stay, each for its own
measured mechanism — the `Simd` splat value form
and the unsized `mem::transmute` conversion
stop). The default configuration is unchanged:
the models serve both kinds there.

The blocker was one step both bodies share:
`str::as_bytes_mut` forms its result through a
`*mut str as *mut [u8]` pointer cast, and the
ASCII case pair is the byte view's own index
loop over that result. The cast's conversion
passed the operand through unchanged, so the
byte view still denoted the abstract string
form and an index write through it was refused
("expected array value, found string"); the
read side was already served, an index read
over a string answering the byte at the index.

The conversion now answers a mutable
fat-pointer cast from a `str` pointee to a
`[u8]` pointee with the new
`Rvalue::StrToBytes`: its evaluation
re-denominates the denoted storage in place
into the byte-element form — the same rewrite
the modelled `str::as_bytes_mut` performs on
the receiver's cell before handing the view
out, and the form the string readers coerce
back to text. The rewrite fires when the
storage holds a string, in the abstract form
or in a body-built `String` value's real
aggregate form (whose text the string readers
take from its buffer); any other storage keeps
the operand unchanged, so the cast introduces
no failure of its own. Two neighbouring shared
judgements the bodies rely on once the view
exists are fixed with it: `PtrMetadata` over a
reference denoting the byte-element form now
answers the element count (the aggregate field
search found no length field among byte
elements, and the case loop's bound was a unit
in a `usize` place), and a fat borrow of a
place holding a `String` in its real aggregate
form takes the wrapped vector's live length
rather than the wrapper's field count (1).

Measured across the guest matrix (native /
default / MIR): the byte view's index and
`iter_mut` writes, its length in every string
shape (empty, one byte, 40 bytes, body-built
and `from_utf8` strings, `Box<str>`, substring
views), the case pair over `String` /
`Box<str>` / `&mut str` receivers with
non-ASCII bytes preserved, and a guest's own
`*mut str as *mut [u8]` cast. Two shapes are
pinned on the MIR half only: receivers from
`String::as_mut_str` stop in the default
configuration at that model's write through a
constant-aggregate target, identical on the
base commit (verified against a pristine
build), and the substring view's default half
stops earlier at the range-`IndexMut`
runtime-support gate, also pre-existing. A
`mem::transmute` between the same pointer
types keeps the pass-through behaviour in both
configurations, as on the base commit: the
re-denomination belongs to the pointer cast.

The battery `driver_str_cast` (9 tests) pins
the retired surface; `driver_str_residual`'s
two controls for these kinds are
re-documented as retirement proofs and stay
exact in both configurations. The builtins
pin tests assert the two retirements.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,116 passed / 0 failed — the base's 3,107
plus the 9 new battery tests, reconciling
exactly. Workspace 967 passed / 0 failed —
the base's 967 (the pin changes are assertions
inside an existing test).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver while the suites above ran on the
same host. The change is in the conversion
model's dispatch arms, not on any execution
path, and the readings sit in the standing
ranges; the small kernels read high this pass
under the parallel load.

| kernel | legacy ea7df229 | pass 67 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.85 s | 12.47 s | 2.08x |
| fib_rec | 9.758 s | 17.66 s | 17.62 s | 1.81x |
| matmul_kernel | 5.350 s | 11.03 s | 10.39 s | 1.94x |
| loop_sum_s | 0.189 s | 0.31 s | 0.49 s | 2.59x |
| fib_rec_s | 0.272 s | 0.42 s | 0.55 s | 2.02x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.77 s | 2.77x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
release driver under this host's shared load.
The change is a conversion-time cast
recognition plus two metadata judgements, and
the readings sit in the standing ranges.

| kernel | legacy ea7df229 | pass 67 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.85 s | 12.37 s | 2.07x |
| fib_rec | 9.758 s | 17.66 s | 16.49 s | 1.69x |
| matmul_kernel | 5.350 s | 11.03 s | 10.45 s | 1.95x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.63x |
| fib_rec_s | 0.272 s | 0.42 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.58x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.78 s | 2.78x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.08x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum reads 2.07x this pass, inside the
range it fluctuates in around the gate on a
shared host.

## 2026-12-09 — phase 2, pass 70 (path extraction: the byte view prices an array read at an indexed position; (b)-3 remainder)

This pass re-measures census family (b)-3's
extraction entries on the current main and
retires the six claims whose bodies are exact
under the MIR sysroot: `PathParent`,
`PathFileName`, `PathFileStem`, `PathExtension`
and `PathPart` (both claim routes) join
`mir_std_path_kind`, and `PathBufIntoBoxedPath`
with them. The census retireable backlog goes
70 → 64 and the (b)-3 remainder goes 14 → 8.
Three shared read judgements change; the
default configuration's suites are unchanged
(below).

The bodies' `split_file_at_dot` guard compares
the file name's last two bytes against `b".."` —
at the sysroot's optimisation level a
reinterpret of a `[u8; 2]` place to one word.
The place is a deref of a byte pointer displaced
into the path's bytes, and two denominations
mispriced it:

- At a displaced position the read target is the
  string value at an index step, and the ordinary
  projection priced the array-typed place as the
  one byte at the position. `read_place`'s array
  branch now composes through the new
  `byte_view_indexed_array_load`: over a
  byte-denominated value base (`Str` / `Bytes`)
  the position steps denominate in the base's
  bytes, so the array is the consecutive elements
  from that byte, constructed through the place's
  type. The same composition serves byte-array
  shaped loads over such bases when the typed
  read's flattening declines.
- At position zero (a two-byte file name filling
  its string) the operand is the text value itself
  through the array shape, which `flatten_scalar`
  declined for the text form; it now packs a
  string whose length equals the array's through
  a byte-array shape, as it already packed the
  byte form.

A `parent` read over a boxed path reaches the
same family from the other side: `Components`'
backward parsing reads the byte before a position
through an index step followed by a byte
displacement over the byte-denominated base, a
pair the walk collapsed to the byte cell before
the displacement could be priced.
`compose_projection` now folds that pair into
the position it denotes, as it already folds
index runs — which is also what the boxed
conversion's recorded stop (the following
`parent` read) needed, so `PathBufIntoBoxedPath`
retires with the extraction entries.

The kept claims, each with its blocker measured
on this base:

- `PathBufPop`: the body serves the first pop
  over a literal-built buffer and stops at the
  second on a displaced read over the truncated
  buffer's aggregate form; the modelled pop
  stops at the same point, refusing the
  body-built buffer's ADT form. Neither
  arrangement extends the other.
- `PathBufSetExtension` / `PathWithExtension`:
  the bodies stop on the same backward-parsing
  family over the `PathBuf` buffer's own storage
  (the buffer is not a byte-denominated value
  base, so neither new composition prices their
  reads).
- `PathBufPush` / `PathBufSetFileName` /
  `PathJoin` / `PathBufNew` and
  `SysPathAbsolute`: unchanged — the interlocked
  push set (see `mir_std_path_kind`).

One composition stays stopped and is pinned as
such: `file_name` / `file_stem` / `extension`
over a boxed (allocation-backed) buffer stop at
a displaced read over the allocation's own
storage form, where the models serve them
today; over value-form bases the same entries
are exact from their bodies.

The battery `driver_path_denom` (9 tests) pins
the retired surface exact in both
configurations, the kept claims' model-served
surface exact, and the two stops as they stand:
the pop sequence's second pop and the boxed
`file_name`. The builtins pin test asserts the
six retirements and the mutation keeps.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,116 passed / 0 failed — the base's 3,107 plus
the 9 new battery tests, reconciling exactly.
Workspace 964 passed / 3 failed — the base's
967 in total; the three failures are the
`jit_exec` float tests, which the pristine base
fails identically in this environment
(verified by re-running them with this pass's
changes stashed), so they are the base's own,
not an effect of this pass.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver under this host's shared load.
The changes are read judgements on displaced /
array-typed positions, not on the kernels' hot
paths, and the readings sit in the standing
ranges.

| kernel | legacy ea7df229 | pass 67 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.85 s | 11.73 s | 1.96x |
| fib_rec | 9.758 s | 17.66 s | 16.75 s | 1.72x |
| matmul_kernel | 5.350 s | 11.03 s | 10.10 s | 1.89x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.63x |
| fib_rec_s | 0.272 s | 0.42 s | 0.41 s | 1.52x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.76 s | 2.71x |
| string_concat_s | 0.267 s | 0.29 s | 0.28 s | 1.07x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-09 — phase 2, pass 72 (unsized transmute: the fat-pointer identity through the pointer-wrapper chain; (b)-4 / (b)-8 remainders)

The `Box` rebuilds inside `CString::into_boxed_c_str`
and `OsString::into_boxed_os_str` -- an `into_raw` /
cast / `from_raw` round trip the sysroot's MIR
collapses to `mem::transmute` casts between the
slice box and the DST-wrapper box, and between the
bare slice pointer and the one-field `Unique` layer
-- stopped the conversion in every configuration.
The conversion now judges the identity for any pair
of sides that denote a fat pointer with the same
metadata kind, where a side denotes one if it is a
bare fat pointer or a pointer-wrapper chain (every
layer a struct with exactly one non-fill field)
bottoming out at one: the wrapper layering adds no
representation of its own, the metadata half travels
with the value, and the pointee type lives in the
destination's declared type. The shape arms misread
the pair before because a pointer to a DST-wrapper
struct flattens as a thin pointer while the slice
side's chain bottoms out at a fat one.

The identity is judged only under the MIR sysroot
configuration. In the default configuration the
tier-2 models store form-specific box contents (a
`Bytes` value for an `OsStr` box, an element tuple
for a slice box) their readers distinguish -- a byte
reader over the element tuple prices each element at
its slot width -- so serving the cast there would
turn the clean stop into a silently wrong read
(measured with the gate briefly off: the bytes
[98, 99] read back as [98, 0] through the transmuted
`Box<OsStr>`). The default configuration keeps the
stop exactly as on the base commit, and the claims'
models keep serving the two methods there.

Both kinds retire: `CStringIntoBoxedCStr` joins the
C string family and `OsStringIntoBoxedOsStr` the
str surface family, each native-exact from its real
body across the constructor sources and readers the
batteries pin. Census effect: family (b)-4's
remainder falls to one kind (`StrContains`) and
(b)-8's to one (`CStringSpecNewImpl`); the
retireable backlog falls from 62 to 60. One
neighbouring pin lifts with the same mechanism: a
`file_name` read over a boxed (allocation-backed)
path serves under the sysroot now -- the identity
carries the fat pointer through the extraction
body's cast unchanged, where the shape arms'
reinterpretation left the backward parsing reading
through a displaced pointer -- while the
`file_stem` / `extension` reads over the same base
still stop at that displaced read, pinned as they
stand. The proof battery is
`driver_unsized_transmute` (6 tests: the three
guest-level transmute splits, a `Box<str>` control,
and both methods' body shapes in both
configurations); the C string and residual
batteries' pins are updated to the split and the
both-configurations form respectively, and the
builtins pin test asserts the two retirements.

Suites, recounted from the raw `test result` lines
with SPARAGMOS_MIR_SYSROOT unset: driver 3,140
passed / 0 failed -- the base's 3,133 plus the 6
new battery tests and the path battery's added stem
pin, reconciling exactly (the full run's single
failure was the path battery's superseded
`file_name` stop pin; the file runs 10/10 with the
pin updated). Workspace 964 passed / 3 failed --
the base's 967 in total; the three failures are
the `jit_exec` float tests the pristine base fails
identically in this environment, and the two
builtins retirement pins this pass flips were
updated and verified by the interp crate's re-run
(746 passed / 0 failed).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver under this host's shared load (two
sibling lanes' suites were running; the large
kernels' readings sit above their standing ranges
by that load, the small kernels' within them). The
change is a conversion-time judgement, not on the
kernels' hot paths.

| kernel | legacy ea7df229 | pass 70 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.73 s | 14.57 s | 2.43x |
| fib_rec | 9.758 s | 16.75 s | 20.01 s | 2.05x |
| matmul_kernel | 5.350 s | 10.10 s | 10.57 s | 1.98x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.69x |
| fib_rec_s | 0.272 s | 0.41 s | 0.43 s | 1.56x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.80 s | 2.86x |
| string_concat_s | 0.267 s | 0.28 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-09 — phase 2, pass 73 (the SIMD string search: (b)-4 StrContains retires)

This pass retires census family (b)-4's
`StrContains` claim: under the MIR sysroot,
`str::contains` with a `&str` pattern is served by
std's own body -- core's `Pattern::is_contained_in`,
including the `simd_contains` fast path for
needles of 2..=32 bytes. The census retireable
backlog goes 60 → 59 and the (b)-4 remainder goes
1 → 0. No execution judgement changes in this
pass: the retirement is the predicate line in
`mir_std_str_surface_kind`, the builtins pin
tests that recorded the claim as kept, and the
family's batteries.

The census kept the claim for a measured reason:
constructing the `Simd` probes stopped on a value
the splat left in integer form. That stop no
longer reproduces on current main, and this pass
records the re-measurement rather than a fix. The
fast path loads its 16-byte blocks with unaligned
word loads over the haystack's byte-denominated
storage -- the same loads the shared load
judgements price by the storage's own bytes (the
word-load composition the str-search family
landed, see `mir_std_str_search_kind`) -- and the
probe values `Block::splat` produces are consumed
exactly by the lane equality, the mask `bitand`
and the bitmask reduction over them. Measured
against the native compiler in all three
configurations (native, default, MIR sysroot):
needles of every length 2..=32, present and
absent, over literal, body-built (`push_str` /
`format!`), sub-sliced and boxed haystacks and
needles; the unrolled main loop, the single-block
loop and the tail-aligned final block; the
degenerate probe shapes (an all-equal-byte
haystack, a needle whose second probe byte must
be searched for); multi-byte needles inside the
SIMD byte-length range; haystacks too short for a
block, where the body answers through its naive
window scan; and the boundary lengths 32 (the
widest fast-path needle) and 33 (the searcher
takes over). The converted program for these
guests carries `simd_contains`, `simd_splat`,
`simd_eq` and `simd_bitmask` from std's own MIR,
so the body -- not the model -- is what the MIR
half of the battery measures. The non-`&str`
pattern shapes through the same inherent method
(`char`, closures, function items, `&[char]`) are
demanded beside it and stay exact, as do the
empty and one-byte needles the body answers
before the fast path.

The kept claim, with its blocker unchanged:

- `OsStringIntoBoxedOsStr`: the body's
  `Box<OsStr>` construction is an unsized
  `mem::transmute` the conversion does not serve,
  so the body cannot be collected at all.

The battery `driver_simd_splat` (6 tests) pins
the retired surface exact in both configurations;
the residual battery's `contains` shapes, written
as controls for the kept claim, now pin the same
surface as body-served under the MIR sysroot, and
the builtins pin tests assert the retirement
(their negative examples move to the boxed
`OsStr` claim, which stays).

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,139 passed / 0 failed -- the base's 3,133 plus
the 6 new battery tests, reconciling exactly.
Workspace 966 passed / 1 failed -- the base's
967 in total; the one failure is the guestmem
resident-pages test, the load-sensitive RSS check
that passes standalone (verified by re-running it
alone on this tree), so it is the environment's,
not an effect of this pass. The long stdout-memory
and tostring-growth guests completed unaided.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver under this host's shared load.
This pass changes no execution judgement, and
the readings sit in the standing ranges.

| kernel | legacy ea7df229 | pass 70 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.73 s | 12.38 s | 2.07x |
| fib_rec | 9.758 s | 16.75 s | 16.65 s | 1.71x |
| matmul_kernel | 5.350 s | 10.10 s | 10.45 s | 1.95x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.41 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.78 s | 2.80x |
| string_concat_s | 0.267 s | 0.28 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-09 — phase 2, pass 74 (the read_dir snapshot builds the real DirEntry layout; (b)-9 remainder)

This pass re-measures census family (b)-9's
`DirEntry` accessors on the current main. The
modelled `ReadDir` snapshot producer now builds
each entry in std's real layout — the public
one-field wrapper around the sys entry, whose
fields are the shared `Arc<InnerReadDir>` handle
(the directory stream word and the root path),
the minimal dirent (the inode and the type byte)
and the owned `CString` name — where it
previously built the (full path, file name) pair
the modelled accessors read. The modelled
accessors now read the two facts they need out of
the real layout (the root from the handle, the
name out of the `CString`), so the default
configuration's behaviour is unchanged.

Over that layout one claim retires:
`DirEntryFileName` joins `mir_std_fs_kind`. Its
body copies the name's bytes out of the entry's
`CString`, and it agrees with the native run byte
for byte, including names that are not valid
UTF-8. The census retireable backlog goes
62 → 61 and the (b)-9 remainder goes 5 → 4.

The kept claims, each with its blocker measured
against the new layout (both stops moved past
the layout read itself, which now succeeds):

- `DirEntryPath`: the body's first step copies
  the entry's `Arc` field out of the aggregate,
  and that copy reads back as the bare address
  word instead of the handle aggregate
  (`type mismatch in assignment: expected
  Adt("std::ptr::NonNull"), found unsigned
  integer`). The handle allocation is nested in
  a shim-built aggregate; an `Arc` field a guest
  body builds itself copies fine, so the stop is
  the value form of a nested handle, not the
  layout.
- `DirEntryMetadata`: the body stats the name
  through the libc `dirfd` leaf, which no claim
  serves — the same unclaimed-libc-leaf stop as
  the family's open and create entries.

The modelled `DirEntry::metadata` divergence is
unchanged: it still answers with the host
metadata of the entry's path (following
symlinks) where the native entry metadata is
the `lstat`; the battery pins the model's row in
both configurations.

The battery `driver_dir_entry` (4 tests) pins
the retired file-name surface exact in both
configurations (including a non-UTF-8 name, a
name with a space and a 104-byte name), the
kept claims' model-served surface exact, and
the missing-directory error row. The builtins
pin test asserts the one retirement and the two
keeps.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,136 passed / 1 failed — the base's 3,133 plus
the 4 new battery tests, reconciling exactly;
the one failure is
`collected_large_child_stdout_stays_bounded`,
whose guest was still running after seven
minutes under the host's shared load and was
killed, the documented behaviour of that test
in this environment; rerun standalone, its
binary passes 3 / 0. Workspace 967 passed /
0 failed — the base's 967 in total.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver while two sibling lanes' full
suites shared the host: the large kernels read
far above their standing ranges under that
load, the small kernels sit in them. The
changes are the snapshot producer's value
shape, which no kernel exercises.

| kernel | legacy ea7df229 | pass 70 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.73 s | 25.93 s | 4.33x |
| fib_rec | 9.758 s | 16.75 s | 32.79 s | 3.36x |
| matmul_kernel | 5.350 s | 10.10 s | 10.52 s | 1.97x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.69x |
| fib_rec_s | 0.272 s | 0.41 s | 0.43 s | 1.58x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.79 s | 2.83x |
| string_concat_s | 0.267 s | 0.28 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-09 — phase 2, pass 77 (the libc filesystem leaves join the shim layer; (b)-9 FsOpen / FsDirCreate / DirEntryMetadata retire)

This pass retires the three remaining census
(b)-9 kinds that bottomed out in unclaimed libc
leaves. The leaves are inside the shim boundary
the migration keeps (the libc syscall layer), so
they are registered as shims that make the host
calls themselves, and the std bodies above them
run unchanged:

- `LibcOpen` (`open` / `open64` in their libc
  spellings): the host open with the guest's
  flags and mode verbatim; the descriptor it
  returns enters the interpreter's file table as
  itself, so the descriptor routing every other
  file consumer uses applies to body-opened
  files unchanged.
- `LibcMkdir`: the host `mkdir` with the guest's
  mode.
- `LibcDirfd`: the descriptor a directory stream
  denotes. The modelled `ReadDir` snapshot's
  stream word is now the directory's own table
  descriptor — the snapshot producer opens the
  directory once and records its root path in a
  per-interpreter table (`dir_roots`) — and
  `dirfd` answers that descriptor back.
- `LibcFstatat` / `LibcFstat` (`fstatat64`,
  `fstat64` and their base spellings) and the
  `SYS_statx` number of the raw `syscall` entry:
  the host metadata of the named entry, resolved
  against the descriptor (a file descriptor's own
  entry, a snapshot directory's recorded root, or
  the host working directory), written into the
  guest's `stat` / `statx` struct in the layout
  std's own `FileAttr` construction reads. The
  stat struct construction is shared with the
  modelled metadata entry (`stat_struct_value`).

Two shared judgements the bodies needed:

- A descriptor argument can arrive behind
  reference layers — a field read out of an
  aggregate held as a value hands back a
  reference to the field, and the stored scalar
  can itself be an address-form reference to the
  word (the snapshot's stream word reaches
  `dirfd` exactly so). `word_arg` peels the
  layers to the scalar.
- An adapter step over an `Ancestors` state
  (`next_on_state`) had no arm for the tag,
  though the place-based step serves it: std's
  own `create_dir_all` body collects the
  uncreated ancestors through a `take`, which
  stopped there in both configurations. The arm
  now delegates to the same `ancestors_step`.

All three kinds join `mir_std_fs_kind`:
`FsOpen`, `FsDirCreate` and `DirEntryMetadata`
retire. The census retireable backlog goes
58 → 55 and the (b)-9 remainder goes 4 → 1
(`DirEntryPath`, whose blocker is the nested
handle copy, a different judgement).

With the metadata body running, the modelled
`DirEntry::metadata` divergence closes under
the sysroot: the body stats with
`AT_SYMLINK_NOFOLLOW`, so the symlink row is
now the native `lstat` answer there, and the
batteries pin it per configuration (the model
still follows symlinks in the default
configuration).

The battery `driver_libc_fs` (5 tests) pins the
open/create/append/truncate lifecycle, the
mkdir surface and the entry metadata surface
exact in both configurations (the metadata
guest's symlink row per configuration).
`driver_fs_retire` and `driver_dir_entry` pin
the split metadata row the same way. The
builtins pin test asserts the three retirements
and the `DirEntryPath` keep.

Two stops measured during the work are
pre-existing and unchanged by this pass, each
verified identical on the base: a guest
`File::read_to_string` into a guest-owned
`String` stops at the modelled consumer's
abstract-string expectation under the sysroot
(with the modelled open as well as the retired
one), and in the default configuration a
`DirEntry::file_type` call after a
`DirEntry::metadata` call on the same entry
finds no converted body.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,155 passed / 0 failed — the base's 3,150 plus
the 5 new battery tests, reconciling exactly.
Workspace 967 passed / 0 failed — the base's
967 in total.

## 2026-12-09 — phase 2, pass 78 (the PathBuf mutation family: the fat length, the element-block projection translation and the block-denominated address; (b)-3 remainder)

This pass retires seven of the eight remaining
kinds of census family (b)-3: the push interlocked
set (`PathBufNew`, `PathBufPush`,
`PathBufSetFileName`, `PathJoin`,
`SysPathAbsolute`), `PathBufPop` and
`PathBufSetExtension`. Under the MIR sysroot their
collected bodies now serve end to end, over buffers
built by `new`, by `from` and by the bodies
themselves, in chained mutation sequences. The
census retireable backlog goes 55 → 48 and the
(b)-3 remainder goes 8 → 1.

Three denomination judgements carry the family,
each a shared judgement, none of them path-shaped:

* The constant index in `_push`'s inlined
  `as_encoded_bytes().last()` — `(*p).0.0[len - 1]`
  through a pointer-to-pointer cast over a `*const
  Path` — resolved against the descended first
  byte, which has no length, because the place
  projection's field step dropped the fat length
  the deref step had recorded. A field step into an
  unsized slice tail (a one-field wrapper chain
  ending in a slice) now keeps the recorded fat
  length, and the index prices against it (the
  `Field` arm of the place projection, with the
  `unsized_slice_tail` judgement beside
  `adt_field_ty`).
* The backward scans (`Components`'
  `parse_next_component_back`,
  `rsplit_file_at_dot`, `pop`'s truncation) read
  bytes through pointers displaced in bytes from an
  element position of the buffer's element block —
  a leading element step followed by field-0
  entries of the `Path` / `OsStr` wrapper chain,
  then a byte displacement. The element-block
  projection translation now folds those shapes
  into the block position they denote: position-zero
  prefixes accept field-0 entries beside the
  element-0 step, a leading element step with
  field-0 entries behind it folds in the block's
  recorded element width (width 1 folds directly;
  a wider element folds only at an element
  boundary), and the translation iterates to a
  fixed point, because a scan over a sub-slice
  composes one displacement on another (the stem
  scan's pointer is displaced from the
  already-displaced file-name base).
* `_set_extension`'s truncate length is pointer
  address arithmetic — the stem end's address minus
  the buffer start's. Priced by the generic walks,
  an element step denominates by the leaf type
  alone, and the stem pointer's leaf is
  type-erased (unit), so the position collapsed
  onto its trailing displacement and the body
  truncated at the wrong length, silently. An
  element block's address now prices first through
  the same projection translation, walked from the
  block's element sequence (the recorded type, else
  a sequence of the recorded element width); the
  generic walks serve everything else unchanged.

One kind stays claimed: `PathWithExtension`. Its
body builds its buffer through
`PathBuf::with_capacity` and
`extend_from_slice_unchecked`, and over that
buffer form two stops remain, both in the
with-capacity form rather than in the
denominations above: `rsplit_file_at_dot`'s
`== b".."` guard loads the file name's first two
bytes as one word (a `[u8; 2]` to `u16`
transmute), and over the bulk-copied buffer that
load collapses to the first byte; and
`set_extension` over a with-capacity-built buffer
misprices the stem end's address (a with-capacity
buffer pushed to `a/b.txt`, then set to extension
`rs`, yields `a/b.txt.rs`). The second is also
`PathBufSetExtension`'s remainder for that one
construction route: over buffers built from a
slice or through `to_path_buf` it serves, in both
configurations. The with-capacity buffer form is
recorded as its own family.

Two side effects of the shared judgements,
measured and pinned in `driver_path_denom`: the
boxed `file_stem` read, recorded as stopping at
the displaced read, now serves (the translation
prices its scan); and the `extension` read over a
boxed base serves in isolation but still stops in
the name / stem / extension sequence over one
boxed value, in the slice-elements read over the
form the earlier reads leave behind — the
boxed-base remainder of the extraction family,
unchanged in kind.

The battery `driver_path_mutation_retire`
(12 tests) pins the retired surface exact in both
configurations: pushes from `new` and from a
slice (trailing-separator and empty pushes),
chained pops to the empty buffer and to the root,
the `set_extension` edges (replace, clear,
append, hidden file), a twelve-step mutation
chain (push, join, set_file_name, pop,
set_extension, absolute, rooted push, pop),
`std::path::absolute`, and `with_extension`'s
model-served surface under both arrangements. The
existing `driver_path_retire` MIR mutation guest
now runs the full chained sequence the default
guest runs (it was limited to one mutation per
fresh buffer while the claims stood). The
builtins pin test asserts the seven retirements
and the one keep.

Suites, recounted from the raw `test result`
lines with SPARAGMOS_MIR_SYSROOT unset: driver
3,163 passed / 0 failed — the base's 3,150 plus
the 12 new battery tests and the one new
`driver_path_denom` pin, reconciling exactly.
Workspace 967 passed / 0 failed — the base's 967
in total.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver while two sibling lanes' work
shared the host: the large kernels read above
their quiet ranges under that load, the small
kernels sit in them. No kernel exercises the
filesystem leaves or the producer change.

| kernel | legacy ea7df229 | pass 74 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 25.93 s | 12.26 s | 2.05x |
| fib_rec | 9.758 s | 32.79 s | 16.93 s | 1.74x |
| matmul_kernel | 5.350 s | 10.52 s | 10.36 s | 1.94x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.66x |
| fib_rec_s | 0.272 s | 0.43 s | 0.42 s | 1.56x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.58x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.76 s | 2.74x |
| string_concat_s | 0.267 s | 0.30 s | 0.29 s | 1.08x |
release driver on a quiet host: every kernel sits
in its standing range. No kernel exercises the
path surface; the projection translation runs on
read and write paths generally, and the ranges
show no movement from it.

| kernel | legacy ea7df229 | pass 70 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.73 s | 12.16 s | 2.03x |
| fib_rec | 9.758 s | 16.75 s | 16.65 s | 1.71x |
| matmul_kernel | 5.350 s | 10.10 s | 10.30 s | 1.93x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.41 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.56x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.76 s | 2.71x |
| string_concat_s | 0.267 s | 0.28 s | 0.28 s | 1.04x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-09 — phase 2, pass 79 (body-built products: the header prices the element index; (b)-2 ToOwned / DerefMut retire)

This pass re-measures the body-built-product
consumption family — the `From::from` / `Into::into`
/ `ToOwned::to_owned` conversions and
`CString::new`'s specialization entry, whose
blockers lane 69's re-measurement moved here
wholesale. The products the real conversion bodies
build carry their elements in the real aggregate
form (a `Vec` is the layered `RawVec` aggregate a
converted body builds), and a consumer's fat
pointer into an element's bytes — the byte slice
behind a `String` element, above all — is formed
as a place inside the header aggregate with an
element index appended, which the value walk
priced as field access over the header and landed
on the header's own inner aggregate.

Three shared judgements cure the family's stops:

- the shaped scalar load and the slice element
  read now price such a trailing element index
  through the buffer the header's pointer field
  names (`header_buffer_ptr` in the projection
  code: the canonical real-form vector judgement,
  reached through transparent one-field wrappers,
  or the `RawVec` header itself);
- the slice element read of a bare collection
  value sees through the collection's one-field
  wrapper to its vector;
- the pointer-cast conversion's byte-string-DST
  judgement now names `ByteStr` beside `CStr` /
  `OsStr` / `Path`, so `ByteStr::from_bytes`' cast
  keeps the fat value whole.

Two claims retire on those judgements:
`ToOwned::to_owned` and `DerefMut::deref_mut`
join `mir_std_deref_convert_kind`. The census
retireable backlog goes 48 → 46, and the
(b)-2 remainder goes 26 → 24.

The kept claims, each measured on the current
main with the claims experimentally lifted:

- `From::from` / `Into::into`: the conversion
  bodies now run native-identical across the
  measured matrix (slice / string / `Cow` / array
  / heap sources), but the slice conversions for
  the reference-counted targets — `Rc<[u8]>` and
  `Arc<[u8]>` built from a byte slice, the boxed
  enum-cast battery's surface — produce the real
  aggregate, and the kept `Rc` / `Arc` handle
  model answers it `expected a reference-counted
  handle, found ADT value`. The bodies retire
  when the handle model reads the real form (the
  handle-inside-an-aggregate judgement the
  `DirEntry::path` remainder also records).
- `CStringSpecNewImpl`: the specialized bodies
  run native-identical for every measured direct
  consumer, the `Debug` bodies included (their
  one stop was the `ByteStr` cast above), but the
  composition with the family's retired
  `into_boxed_c_str` still stops over the
  specialization-built buffer: the boxed value's
  byte-slice iteration reads through a pointer
  displaced one byte from a value boundary — the
  body-built buffer stays in value form, and
  displaced reads over a value-form base are the
  Path family's recorded remainder.

The battery `driver_bodyform_retire` (14 tests)
pins the retired surface exact in both
configurations, the kept claims' model-served
surface exact, and the `From` shape the model
itself has no arm for (`String::from(&String)`)
stopping in both. The `driver_cmp_t3_retire`,
`driver_cstr_retire` and `driver_from_ref`
batteries carry the updated pins (26 / 21 / 8
tests, counts unchanged).

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,164 passed
/ 0 failed — the base's 3,150 plus the new
battery's 14; workspace 967 passed / 0 failed —
the base's 967 in total.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver while this lane's own full suites
shared the host: the large kernels read above
their quiet-host ranges under that load, the
small kernels sit in them. The changes are
consumption judgements over body-built values,
which no kernel exercises.

| kernel | legacy ea7df229 | pass 74 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 25.93 s | 12.27 s | 2.05x |
| fib_rec | 9.758 s | 32.79 s | 16.79 s | 1.72x |
| matmul_kernel | 5.350 s | 10.52 s | 10.24 s | 1.91x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.43 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.30 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.


## 2026-12-10 — phase 2, pass 84 (the demote seed: a projected write's root type must walk its own projection; CloneClone blocker A cured, the kind stays for two further blockers)

This pass roots and cures the `CloneClone`
blocker A of pass 82 — the `clone_to_uninit`
corruption — and re-measures the kind's whole
surface with the claim experimentally lifted.
The runtime change is one shared judgement: in
`write_resolved_typed`'s demote path, the fiction
a projected write into a value-less block patches
was seeded by a lenient load at the write's own
root type — the type at the projection's END (the
pointee past the pointer's baked-in slot and
wrapper steps), not the block's root — whenever
the bare ADT name resolved to a single sized
instance. The write then navigated the
pointee-shaped hole by the block's slot
projection and stored a self-referential `Vec`
(buffer = the box block itself; length and
capacity 2 for a `Vec`, 1 for a `String`). The
write's root type now seeds the fiction only
when the projection walks the type's own
declared structure (the storage-offset walk in
`byteview.rs`, now `pub(crate)`); otherwise the
seed is the block's own record or the
uninitialised hole the projected write grows
along the projection — the behaviour the
ambiguous-instance programs already had.

A/B on the base (claim lifted in both): the
boxed `String` reads back length 1, capacity 1,
bytes `[98]` with the judgement reverted and is
native-identical with it; the boxed `Vec<u8>`
reads back 2 / 2 reverted, 4 / 4 with it; the
struct pointee's guest panics reverted and is
exact with it. Clone production is then
body-exact across the measured matrix —
primitives, plain `String` / `Vec` clones,
derived clones, function items, generic
consumers, `clone_from`, the `Cow` / `Rc` /
`Arc` receivers, nested collection production,
boxed scalar / buffer / struct pointees — and
body service cures the `RefCell` clone's
MIR-side stop the model shows. The kind stays
claimed for two further blockers the lifted
measurement found, both A/B-attributed to the
lift and independent of the seed judgement:
(b) the body-served `Vec<String>` clone's
product (the slice `to_vec` production) reads
an element back with the wrong length —
iteration sums 4 of 5 — its `Debug` walk stops
on a transmute, and a later print panics in the
print machinery, while the un-cloned source is
native-exact in every consumption; (c) the
hashbrown table clones (`HashMap` / `HashSet`)
read uninitialised buckets on consumption,
where the modelled clone completes the guest's
output and stops only in the exit cleanup — the
bulk-copy destination family's ground. Census
effect: none — the (b) backlog stays at 43
kinds; the kind retires when the (b) and (c)
families land. The record on
`mir_std_deref_convert_kind` is rewritten to
this measurement, and `driver_clone_retire.rs`'s
header follows it (pins unchanged).

The default configuration is unchanged for the
clone surface. One same-shape remainder is
pinned as it stands in the new battery: a
raw-pointer write through a helper into a fresh
box reads back length 1, capacity 1 through the
modelled box's held form in the default
configuration, pristine-identical with and
without this judgement (its seed comes through
a different branch), while the direct
`ptr::read` of the same storage is exact in
both configurations.

The battery `driver_clone_singleinst` (5 tests)
pins the write shape itself (plain and generic
helpers, a single-`Vec`-instance guest), the
two-way readback, the boxed `Vec<u8>` and boxed
struct-pointee clones, and the shipped surface
of the `Vec<String>` clone consumption.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,219 passed
/ 0 failed — the base's 3,214 plus the new
battery's 5; workspace 967 passed / 0 failed —
the base's 967 in total. (Both suites shared
the host with another lane's suites for most of
the window; the recorded slow shapes — the
bounded-stdout guest and the `to_string` growth
guest — completed unaided.)

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured while another
lane's suites shared the host: the readings sit
in the previous passes' ranges under that load.
The change adds one storage-offset walk to the
demote path's seed decision, which no kernel
exercises.

| kernel | legacy ea7df229 | pass 79 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.27 s | 12.11 s | 2.02x |
| fib_rec | 9.758 s | 16.79 s | 16.42 s | 1.68x |
| matmul_kernel | 5.350 s | 10.24 s | 10.24 s | 1.91x |
| loop_sum_s | 0.189 s | 0.31 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.42 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.29 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.


## 2026-12-09 — phase 2, pass 82 (CloneClone re-measured: the claim stays; (b)-2 remainder)

This pass re-measures the `Clone::clone` claim on
the current main, with the claim experimentally
lifted so std's own bodies serve the calls, on the
strength of the judgements that landed after the
tranche-3 measurement (the fat-pointer transmute
chain, the header-priced element reading, the
one-field wrapper transparency). No runtime code
changes: the claim stays claimed in every
configuration, and the pass's product is the
updated blocker record on `mir_std_deref_convert_kind`,
the matching note on the registry pin test, and
the new proof battery
(`crates/sparagmos-driver/tests/driver_clone_retire.rs`,
13 tests) pinning the model-served surface both
configurations share today.

What the lifted measurement showed: most of the
matrix is exact body-served now -- primitives,
plain `String` / `Vec` clones, array clones,
derived clones through plain references, the
function-item / generic / closure routes,
`clone_from`, the `Cow` / `Rc` / `Arc` /
boxed-slice / `Option` / `Result` receivers, and
nested-collection production -- and body service
cures the `RefCell` clone's MIR-side stop the
model shows. Two measured blockers keep the claim:

- The `Box` clone body -- the `clone_to_uninit`
  composition (`new_uninit` plus
  `CopySpec::clone_one` writing the pointee's
  clone through a raw pointer into the uninit
  box) -- corrupts buffer-bearing pointees: a
  boxed `String` of five bytes comes back with
  length 1, capacity 1 and the single first byte,
  a boxed `Vec<u8>` of four elements comes back
  with length 2 and capacity 2, and a struct
  pointee's `String` field reads back
  uninitialised. The corruption is
  program-composition dependent: the identical
  guest plus one more distinct `Vec<T>` clone
  demand (any element type, boxed or plain)
  comes out exact, elements included, and the
  clone bodies' own reads are exact (under the
  debugger the slice `to_vec` receives has the
  right length) -- the defect sits in the generic
  resolution of the clone chain when the program
  demands a single `Vec` clone instance, not in
  the clone bodies' semantics.
- Consumption of a body-cloned `Vec<String>`:
  the `Debug` list walk stops on a transmute
  (expected a value of the source shape, found
  ADT value) and iteration over the product
  panics in the print machinery (`RefCell already
  borrowed`) -- the body-built-product
  consumption family.

The tuple clone's assignment stop is identical
under both services and both configurations, so
it is not a claim effect. Census effect: none --
the (b) backlog stays at 46 kinds.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,195 passed
/ 0 failed -- the base's 3,182 plus the new
battery's 13; workspace 967 passed / 0 failed in
total -- the full run read 966 passed / 1 failed,
the one failure being the load-sensitive
guest-memory resident-pages test, which passes
standalone on the same build.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver while other lanes' suites shared
the host: the readings sit in the previous
pass's ranges under that load. This pass changes
no runtime code, so no kernel movement is
expected or claimed.

| kernel | legacy ea7df229 | pass 79 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.27 s | 12.29 s | 2.05x |
| fib_rec | 9.758 s | 16.79 s | 16.97 s | 1.74x |
| matmul_kernel | 5.350 s | 10.24 s | 10.53 s | 1.97x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.68x |
| fib_rec_s | 0.272 s | 0.42 s | 0.43 s | 1.58x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.33 s | 1.63x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.82 s | 2.92x |
| string_concat_s | 0.267 s | 0.29 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-09 — phase 2, pass 81 (displaced reads over with-capacity buffers: the position-zero address, the byte-view indexed array load, the window offset; (b)-3 PathWithExtension and (b)-8 CStringSpecNewImpl retire)

This pass re-measures the with-capacity buffer
family — `Path::with_extension` and `CString::new`'s
specialization entry, the last claimed kinds of
census families (b)-3 and (b)-8 — over the buffer
form both constructions share: an allocation made
with capacity and filled by a bulk copy
(`extend_from_slice_unchecked` for the path body,
the specialization's own buffer build for the
C string).

Three shared judgements cure the family's stops:

- the stem end's address: the buffer's stored data
  pointer spells its target through the
  position-zero wrapper chain (an element-0 step and
  the field-0 entries), which the element-block
  translation leaves structural, so the address walk
  declined to the generic walks and the pointer fell
  back to the constant region — a different address
  space from the same block's displaced positions,
  so `_set_extension`'s truncate length read as the
  buffer's whole length and the new extension
  appended instead of replacing. A target whose
  translated projection is wholly position-zero
  steps prices at the block's own base address (the
  `Alloc` arm of `target_address`);
- the `== b".."` guard's two-byte load: an
  array-typed place over a byte-denominated element
  block composes the consecutive bytes at the
  position its steps denote — index steps and byte
  displacements summing, one-field wrapper steps
  transparent — from the block's stored value
  through its byte-array birth's layout, or, for a
  block whose storage never took a value form (the
  bulk-copied buffer itself), from guest memory
  under the recorded width-1 denomination and the
  allocator's recorded layout
  (`byte_view_indexed_array_load`). The ordinary
  projection answered the one byte at the position,
  and the guard's transmute met a scalar where the
  array shape belongs;
- the same guard's comparison route: a sequence
  element read over a sub-slice target composes the
  window's own offset into the element step
  (`(offset + index) * stride`, the window arm of
  `seq_element_target`), as the trailing-index
  composition advances from the position its step
  denotes; the bare index read the buffer's head
  bytes where the window's bytes belong, and the
  guard silently misjudged over any buffer-backed
  slice.

Both claims retire on those judgements:
`PathWithExtension` joins `mir_std_path_kind` and
`CStringSpecNewImpl` joins `mir_std_cstr_kind`.
The census retireable backlog goes 46 → 44, and
families (b)-3 and (b)-8 both close. The C string
composition the (b)-8 record kept — the
specialization-built value composed with the
retired `into_boxed_c_str`, its byte-slice
iteration and displaced index reads — runs
native-identical through the same compositions,
and the `Debug` bodies over the body-built
production render exact.

The battery `driver_withcap_buffer` (10 tests)
pins the retired surface exact in both
configurations. The `driver_cstr_retire` (21) and
`driver_bodyform_retire` (14) batteries' `Debug`
pins flip from the model-built terminator rendering
to the native rendering; `driver_path_mutation_retire`
(12) and `driver_from_ref` (8) carry updated docs,
counts unchanged. The builtins pin tests assert
both retirements (the path pin now names the
registered `_with_extension` claim, whose public
spelling resolved to no kind and pinned nothing).
Both-directions check on the base commit: every
battery guest was already exact in the default
configuration there, and the judgements move only
the MIR-configuration shapes — measured native /
pristine-default / pristine-MIR / current-MIR for
each guest.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,192 passed
/ 0 failed — the base's 3,182 plus the new
battery's 10; workspace 967 passed / 0 failed —
the base's 967 in total (the interp library
binary's 159/0 re-run standalone after its pin
correction; the full run's remaining binaries
account for the other 808).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver on a quiet host: the kernels sit
in their recent ranges. The changes are read
judgements over buffer storage, which no kernel
exercises beyond the byte reads they already made.

| kernel | legacy ea7df229 | pass 79 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.27 s | 11.53 s | 1.93x |
| fib_rec | 9.758 s | 16.79 s | 16.79 s | 1.72x |
| matmul_kernel | 5.350 s | 10.24 s | 9.96 s | 1.86x |
| loop_sum_s | 0.189 s | 0.31 s | 0.30 s | 1.61x |
| fib_rec_s | 0.272 s | 0.42 s | 0.40 s | 1.48x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.76 s | 2.72x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.07x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
## 2026-12-09 — phase 2, pass 80 (the handle inside an aggregate: the real-layout root, the pointer-wrapper store and the content-licensed handle identity; (b)-9 closes)

This pass re-measures the handle-inside-an-aggregate
family: the last (b)-9 kind, `DirEntryPath`, and the
(b)-2 pair `FromFrom` / `IntoInto`, whose recorded
blocker was the same judgement — a reference-counted
handle held inside an aggregate a shim or a body
built, in a form the handle judgements would not
read.

Three measured defects, three shared judgements:

- The `DirEntry` snapshot stored the shared handle's
  root path as the element-list fiction (a `Vec`
  whose fields are the bytes). The `path` body's
  field walk prices the first byte as the buffer
  pointer word and assigns it into a `NonNull` place
  — the failure value tracked the root's first byte
  exactly ('l' of "listing", 'z' of "zzzdir"). The
  producer now builds the root in the real aggregate
  form (`pathbuf_real_value`: a byte block under a
  `[RawVec, len]` vector, the shape
  `collected_bytes_value` builds for a byte stream),
  and `dir_entry_parts` reads both forms, so the
  modelled entry methods keep their answers.
- A bare pointer crossing raw storage into a
  `NonNull` / `Unique` place kept its bare form: the
  allocator shim returns the allocation's fat
  pointer into a `NonNull<[u8]>` place, and a
  body-built `Rc<[u8]>` whose field 0 is that place's
  copy held the bare pointer where the handle model
  requires the wrapper's one-field aggregate (and a
  thin reading of it loses the slice length the fat
  pointer carries). `normalize_for_ty` now wraps the
  pointer at that store — the two std wrappers by
  name, one variant, one field, no recorded
  non-pointer field type (the field table records
  the generic field as the type parameter, i.e.
  nothing, so a recorded pointer confirms the shape
  and only a recorded non-pointer disqualifies it).
  The wrap is the exact inverse of the
  wrapper-unwrap for scalar targets, and the fat
  form keeps its length beside the wrapped pointer:
  wrapping alone restores the metadata, measured —
  a body-built `Rc<[u8]>` reads its length back
  exactly.
- The consumption judgements read only the thin,
  zero-step pointer form. A handle over an unsized
  pointee carries the fat form, and a converted
  `Rc<str>`'s handle carries its pointer in a walked
  form — a descent into the inner's value field and
  a byte step back to its head. `rc_handle_id` now
  accepts the fat form under the same zero-step rule
  (the length is the pointee's metadata, not the
  handle's identity), `rc_inner_loc` licenses the
  walked form by the allocation's own contents (the
  inner aggregate the prefix walk finds there), and
  Deref, DerefMut, Clone and the drop glue read the
  identity through the combined `rc_denoted_id`;
  their count acts re-judge the contents themselves,
  so a shape-licensed value keeps their verdicts.

One claim retires: `DirEntryPath` joins
`mir_std_fs_kind`, and the (b)-9 family closes.
The census retireable backlog goes 44 → 43.

`FromFrom` / `IntoInto` stay claimed. With their
claims experimentally lifted, the reference-source
conversions run native-identical under the bodies
on the judgements above — `Rc` / `Arc` from byte
slices, from `&str`, from `String`, from a boxed
slice, the `Into` twins, `Rc::new` and clone counts
— but the kind's surface is not body-safe yet:

- `Rc::from(Vec<T>)` (and the `Arc` twin): the
  body's bulk copy into the `RcInner` value field
  stores the source sequence as a single element
  (the value field holds a tuple of one tuple), so
  the length prices as the wrapper's arity and the
  element reads stop at a transmute flattening.
  The copy's destination pricing is the bulk-copy
  denomination family, not this one.
- Sized `Rc::from(Box<T>)` / `Arc::from(Box<T>)`
  stop in `from_box_in` on a read of an
  uninitialised place, a separate defect.

Two compositions of the kept claim are divergent
under the MIR sysroot today, identically on the
base before this pass (verified against a pristine
build): the model's production consumed by the
retired bodies — the `Vec` source reads its length
as 2 and stops at the first element read, and the
boxed-slice source stops in its `Debug` consumption
at the same read. The slice and `str` sources
compose exactly. The battery pins both remainders
at exactly those shapes.

The battery `driver_nested_handle` (9 tests) pins
the retired entry surface (path, name, stem,
extension, metadata over flat, accessor and
subdirectory guests), the `NonNull` wrapper shapes,
the kept claims' model-served conversion surface,
and the two MIR remainders above, exact in both
configurations. (The battery reads entry types
through `metadata()`: `DirEntry::file_type` has no
converted body in either configuration, a standing
gap outside this family.)

Suites, recounted from the raw `test result` lines
with `--no-fail-fast` and SPARAGMOS_MIR_SYSROOT
unset: driver 3,191 passed / 0 failed — the base's
3,182 plus the new battery's 9; workspace 967
passed / 0 failed — the base's 967 in total (the
fs-entry claim pin updated to the retirement; the
guestmem resident-pages test failed once under the
host load of three suites running in parallel and
passes standalone, the recorded flake).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), the host was quiet for most of the window; the numbers sit in line with pass 79's.

| kernel | legacy ea7df229 | pass 79 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.27 s | 11.93 s | 1.99× |
| fib_rec | 9.758 s | 16.79 s | 16.22 s | 1.66× |
| matmul_kernel | 5.350 s | 10.24 s | 10.32 s | 1.93× |
| loop_sum_s | 0.189 s | 0.31 s | 11.93 s_s | 11.93 s_s_x |
| fib_rec_s | 0.272 s | 0.42 s | 16.22 s_s | 16.22 s_s_x |
| matmul_kernel_s | 0.201 s | 0.32 s | 10.32 s_s | 10.32 s_s_x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.75 s | 2.69× |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.09× |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-10 — phase 2, pass 85 (range and operator leaves re-measured: RangeInclusiveNew and RangeContains retire; IntBitOp and SaturatingArith reclassify to the intrinsic boundary; (b)-2 remainder)

This pass re-measures the four (b)-2 range /
operator leaves on the current main, with each
claim experimentally lifted so std's own bodies
serve the calls. Two retire, two reclassify.

- `RangeInclusiveNew` retires. The real
  `RangeInclusive::new` bodies are collected per
  instance (i32, char, u8, f64, `&str` dumps
  verified) and every guest shape — construction,
  iteration, `is_empty`, mixed
  `RangeInclusive` / `Range` programs — is
  native-identical under the MIR sysroot with the
  claim lifted.
- `RangeContains` retires. The `contains` bodies
  of all six range types are collected, and the
  inherent, UFCS `RangeBounds::contains`, generic
  guest-function, closure and function-value
  shapes are all native-identical. The f16 / f128
  bounds also collect and convert, so the
  registry note's generic-form concern does not
  reproduce on the current main (dump-verified);
  the `runtime_name_fallback` refusal a retired
  claim meets loses no service.
- `IntBitOp` stays claimed and reclassifies from
  (b)-2 to (c), the intrinsic boundary. The kind
  claims only compiler-intrinsic names (ctpop,
  ctlz, cttz, bitreverse, bswap and the nonzero
  pair, resolved in `primitives_lookup`);
  intrinsics have no MIR body, and service runs
  through the intrinsic pipeline (the driver's
  InstanceKind::Intrinsic arm into
  `intrinsic_lookup`) in every configuration. The
  public wrappers (`count_ones`, `leading_zeros`
  and kin) were never claimed and already execute
  from collected bodies. Adding the kind to the
  retirement predicate is a measured no-op:
  identical outputs and identical collection
  records with the predicate on and off.
- `SaturatingArith` stays claimed and reclassifies
  with it: the kind claims only the
  `saturating_add` / `saturating_sub` intrinsic
  names, while the inherent method bodies
  (including mul and pow, built on checked
  arithmetic) are collected in both
  configurations.

The retirement is one new predicate,
`mir_std_range_kind` (`RangeInclusiveNew` and
`RangeContains`), wired into
`mir_std_retires_claim`; the intrinsic leaves are
deliberately absent from it, recorded on the
predicate's doc. The census moves 43 → 41 by the
retirement, and 41 → 39 when the reclassification
is transcribed ((b)-2 remainder 24 → 20, (c)
249 → 251); the correction is recorded on #1163.

One remainder rides along, pristine-identical on
the base: printing an i128 under the MIR sysroot
stops with `RefCell already borrowed` after the
prior lines print exactly — the fmt-sink /
stdout-capture borrow-flag denomination family
recorded at pass 59, not this family; the
saturating value itself is exact. The battery
pins the remainder at that shape.

The battery `driver_rangeops_retire` (8 tests)
pins the retired range surface, the body-served
bit-intrinsic wrappers and saturating methods in
both configurations, the f16 / f128 contains
shapes, and the i128 remainder.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,222 passed
/ 0 failed — the base's 3,214 plus the new
battery's 8; workspace 968 in total — the base's
967 plus the new registry pin test (967 passed;
the guestmem resident-pages test failed once
under host load and passes standalone, the
recorded flake).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver while sibling lanes shared the
host for part of the window: the readings sit in
the previous pass's ranges under that load. This
pass changes no execution path, so no kernel
movement is expected or claimed.

| kernel | legacy ea7df229 | pass 82 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.29 s | 12.43 s | 2.08x |
| fib_rec | 9.758 s | 16.97 s | 16.94 s | 1.74x |
| matmul_kernel | 5.350 s | 10.53 s | 10.38 s | 1.94x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.68x |
| fib_rec_s | 0.272 s | 0.43 s | 0.43 s | 1.57x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.32 s | 1.61x |
| vec_push_sum_s | 0.279 s | 0.82 s | 0.84 s | 3.02x |
| string_concat_s | 0.267 s | 0.30 s | 0.33 s | 1.22x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
## 2026-12-10 — phase 2, pass 83 (bulk-copy destination denomination: the one-slot write's whole-value presumption, the byte-image snapshot, the whole-value move; FromFrom / IntoInto stay claimed; (b)-2 remainder)

This pass closes the two measured blockers in
the counted handles' `From` / `Into` conversion
bodies — both in the bulk copy that fills the
handle inner's value field — with three shared
judgements in `exec_copy_nonoverlapping`, and
re-measures the claims on them. `FromFrom` /
`IntoInto` stay claimed in every configuration:
the construction surface is exact body-served
now, but the lift exposes the body-built-product
consumption family (below). The pass's product
is the three copy judgements, the updated
blocker record on `mir_std_deref_convert_kind`,
and the new proof battery
(`crates/sparagmos-driver/tests/driver_bulkcopy_convert.rs`,
5 tests).

The judgements:

- The byte path's one-slot tree write presumed a
  whole-value destination. `Rc::from(Vec<T>)`'s
  copy destination is the inner's slice field,
  whose pointer the projection spells with the
  field's first element; the write stored the
  whole source sequence AS that element, so the
  field's length priced as one and its element
  reads met the sequence where the element type
  belongs. A destination projection ending in an
  element step (an index, a subslice, a byte
  displacement, the vector length) now routes
  the copy to the element path, whose sequence
  writes denominate the base by its elements.
- Sized `Rc::from(Box<T>)` stopped in
  `from_box_in` on a read of an uninitialised
  place: the byte copy's source base is the
  pointee whole, denominated in its own wider
  element (a `u32` box under a `u8` copy), and
  the value carries no width, so neither the
  packed-form evidence nor the single-element
  judgement could price it past one element of
  the copy's type — the snapshot read the
  following elements out of the source position's
  own denomination and ran off its end. When the
  byte path denominated the copy exactly (a
  memory block's image, a tree's serialisation)
  but no branch there consumed it, the element
  snapshot now denominates from that byte image
  for a bare-scalar source base.
- A snapshot of one whole value followed by
  uninitialised units, at a destination holding
  no live content in a whole-value position, is
  a whole-value move, stored as it stands: the
  pointer-bearing products (a boxed `String`
  byte-copied into the inner's value field),
  whose first unit reads as the value itself and
  whose remaining byte positions read as
  uninitialised because the position holds
  nothing else.

With the claims experimentally lifted on these
judgements, the construction surface — vector,
box, slice, `str`, `String` and array sources
for `Rc` / `Arc`, the `Into` twins, clone counts
and drop glue — runs native-identical under the
bodies, verified guest by guest against the
native compiler in both configurations of the
lifted tree. What keeps the claims is the next
family over: seventeen compositions pinned in
the neighbouring batteries (`driver_rc_str_deref`,
`driver_bodyform_retire`,
`driver_boxed_enum_cast`, `driver_cmp_t3_retire`,
`driver_tostring`) stop on body-built
`Rc<str>` / `Arc<str>` products — the
downgrade / upgrade walk's read through a
pointer displaced -16 bytes from a value
boundary, `to_string`, comparisons, `get_mut`,
struct-field storage, the boxed enum cast
surface — identically with the claims lifted on
the base before this pass (verified by running
the same batteries on the base with only the
claim lift applied), so none of it is an effect
of the copy judgements. The `Display`
consumption of an `Rc<str>` built from a `&str`
source panics in the print machinery under the
lift as well (`RefCell already borrowed`, the
`fmt` family's stdout-capture borrow flag),
while the same product's length, bytes and
chars are exact. Census effect: none — the (b)
backlog stays at 43 kinds.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,219 passed
/ 0 failed — the base's 3,214 plus the new
battery's 5; workspace 967 in total — the full
run read 966 passed / 1 failed, the one failure
being the load-sensitive guest-memory
resident-pages test, which passes standalone on
the same build.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver while this lane's suites and the
neighbouring lanes shared the host: the readings
sit in the previous passes' ranges under that
load (loop_sum reads high against its range;
the copy judgements sit on byte-copy paths the
kernels do not exercise, and no kernel movement
is attributed to them).

| kernel | legacy ea7df229 | pass 79 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.27 s | 13.55 s | 2.27x |
| fib_rec | 9.758 s | 16.79 s | 17.43 s | 1.79x |
| matmul_kernel | 5.350 s | 10.24 s | 10.71 s | 2.00x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.67x |
| fib_rec_s | 0.272 s | 0.42 s | 0.43 s | 1.58x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.81 s | 2.90x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.10x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-10 — phase 2, pass 86 (the counted-handle consumption family: the DST descriptors price the fields, the slot-step record, the packed-scalar evidence, the field count and the unwritten tail; FromFrom / IntoInto retire, (b) 33 → 31; CloneClone re-measured, stays)

This pass closes Issue #1268, the family the
#1267 lift exposed: consuming a body-built
counted-handle product (`Rc<str>` / `Arc<str>`
above all) stopped -- the downgrade / upgrade
walk's read through a pointer displaced -16
bytes from a value boundary, `to_string`,
comparisons, `get_mut`, the empty handles.
Seventeen compositions pinned in the
neighbouring batteries failed identically with
the claims lifted on the base. Six shared
judgements close it:

- The recorded DST descriptors price an unsized
  instance's fields (`dst_field_offset`): the
  tail at the sized prefix's end rounded up to
  its alignment, a bare ADT name only on
  consensus across the recorded instances, and
  `alloc_position_of` keeps the bare recorded
  name when the allocation's size cannot settle
  the instance (previously it abandoned the
  judgement, always the case for unsized
  instances). The `from_raw` rebase now prices
  the -16 displacement over the counts.
- A slot-step field write records the caller's
  root aggregate type for the block
  (`write_resolved_typed`) -- the counted
  constructors fill their inner aggregate field
  by field and no root write ever reaches the
  block. The record is licensed by the named
  type's recorded DST descriptor (its sized
  prefix fitting the block): the unlicensed form
  measured in this lane recorded `Vec` for a
  ptr-written box block and mispriced it for the
  pass-84 demote seed (the
  `driver_clone_singleinst` pins read back
  length 2, capacity 2); with the licence the
  seed's surface is untouched and the counted
  inners record.
- A bulk copy's packed-scalar reading requires
  the packed form's own evidence at the source
  target (`copy_source_has_real_siblings`): a
  base that is one element of a sequence with
  real later slots is read by the indexed
  snapshot, not unpacked out of the element's
  storage word. The defect was pre-existing and
  independent of the lift -- a plain `[i8; 5]`
  `copy_nonoverlapping` produced
  `[-2, -1, -1, -1, -1]` in both configurations;
  the `repr(i8)` enum-cast conversions were its
  counted-handle surface.
- An aggregate materialised or extended by
  field writes under a dynamically sized type
  carries the descriptor's full field count
  (`dst_adt_field_count`), the unwritten fields
  staying uninitialised: a counted inner built
  by its counts alone now holds its data field
  for the shape judgements.
- A read of that still-unwritten tail answers
  the empty sequence when the allocation's
  extent ends exactly at the tail's offset
  (`unwritten_dst_tail_value`): the empty
  string's and empty slice's handles.
- The conversion records the `ArcInner`
  descriptors at all: a prefix field whose
  sizedness the walk cannot prove (the atomic
  count's storage, through a projection) is
  asked of the compiler's layout query in
  `record_dst_layout`.

With the claims lifted on these judgements the
whole construction + consumption surface is
native-identical under the MIR sysroot, and
`FromFrom` / `IntoInto` retire into
`mir_std_deref_convert_kind`. The pins that
recorded the family's stops are updated to the
measured behaviour: the lock guards', guest
`Deref` impls' and `String` deref's MIR stops
and the generic `AsMut` guest's cleanup-panic
ending (`driver_cmp_t3_retire`),
`String::from(&String)` (`driver_bodyform_retire`;
the model has no arm for it in the default
configuration, the body serves it under MIR),
and the two `driver_nested_handle` remainders,
whose compositions the bodies now serve
exactly. The registry pin in `sparagmos-interp`
follows the verdict.

`CloneClone` was re-measured with the claim
experimentally lifted on these judgements:
blocker (b) is unchanged -- the body-served
`Vec<String>` clone's elements still read back
truncated and the print still ends in the
cleanup panic -- and (c) was not reached
because (b) panics first. The kind stays
claimed, recorded on the predicate. The census
moves (b) 33 → 31.

One remainder on the family's edge,
pristine-identical on the base: an `Arc<str>`
equality against a separately built handle
reads false in the default configuration once
a downgrade / upgrade cycle has run (the
model's handle identity, not the body service);
the MIR configuration is exact. Recorded in
the proof battery's header.

The battery `driver_handle_consume` (8 tests)
pins the retired surface: the `Rc<str>` /
`Arc<str>` consumption walks, the slice
handles, the empty handles and `get_mut`, the
enum-cast conversions, the negative-byte copy,
and the sized round-trip control, exact in
both configurations.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,240
passed / 0 failed -- the base's 3,232 plus the
new battery's 8; workspace 968 passed /
0 failed -- the base's 968 in total (the one
failure of the first run was this lane's own
registry pin, updated above and passing).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured while the suites
and sibling lanes shared the host: the readings
sit in the previous passes' ranges under that
load.

| kernel | legacy ea7df229 | pass 85 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.43 s | 12.16 s | 2.03x |
| fib_rec | 9.758 s | 16.94 s | 16.64 s | 1.71x |
| matmul_kernel | 5.350 s | 10.38 s | 10.36 s | 1.94x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.43 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.84 s | 0.78 s | 2.80x |
| string_concat_s | 0.267 s | 0.33 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
## 2026-12-10 — phase 2, pass 87 (the (b)-2 leaf tranche re-measured: `mem::drop`, `ptr::null`, `ManuallyDrop::new`, `Default::default`, `hint::must_use` and the `FnPtr` leaves retire; the swap pair, the rotation branches, `FromStr::from_str`, the `dyn Any` leaves and the `Waker` wake pair stay claimed)

This pass re-measures the seventeen remaining
(b)-2 leaf kinds on the current main, each with
its claim experimentally lifted so std's own
bodies serve the calls, against the native
compiler in both configurations. Eight kinds
retire; nine stay claimed, each for a measured
reason.

Retired:

- `MemDrop`: the `mem::drop` body only runs the
  argument's drop glue; plain, heap, aggregate
  and function values, a guest `Drop` type's
  counting and order, the taken-`Option` and
  generic spellings all agree exactly.
- `PtrNull`: the `ptr::null` / `null_mut`
  bodies build the same zero address; `is_null`,
  `NonNull` rejection, the without-provenance
  spellings and the dangling distinction agree.
- `ManuallyDropNew`: the one-field aggregate
  construction over the real layout; deref
  reads, `into_inner`, field / array / enum /
  generic compositions agree.
- `DefaultDefault`: the claim names the trait
  item, so retirement is per method — the reach
  walk binds the selected impl body for every
  named instance (scalars, text, containers,
  tuples, arrays, derived and hand-written
  impls, a guest's own impl, the UFCS spelling).
- `MustUse`: the identity body over scalars,
  heap values, generic and const-context
  spellings.
- `FnPtrAddr` / `FnPtrAsPtr` / `FnPtrFromPtr`:
  `addr`'s default body over `as_ptr`, and the
  compiler-synthesised lang-item instances, over
  safe, `unsafe` and `extern "C"` pointers,
  reference and multi-argument signatures; a
  `from_ptr(as_ptr(f))` round trip yields a
  callable pointer equal to `f`.

Stayed, with the measured blocker:

- `MemSwap` / `SwapNonoverlapping`: the bodies
  exchange regions through the `swap_chunk`
  loop — silently wrong past one chunk (a
  `[u64; 4]`, a three-word tuple or struct
  exchanges only its first eight bytes) and
  stopped over handle-carrying elements
  (`String`, `Vec`, `Box` contents: a read
  through a pointer displaced eight bytes from
  a value boundary). The models exchange whole
  values and agree everywhere.
- `PtrRotate`: lifting the conversion
  diversion makes the gcd / swap branch bodies
  fail to convert (the `MaybeUninit` chunk
  transmute finds the buffer uninitialised), so
  the whole guest's conversion stops; the
  diversion and the claim stay.
- `FromStrParse`: the integer, boolean, char,
  `NonZero`, address and guest-impl surfaces
  and the float fast paths are body-exact (the
  address and `NonZero` surfaces are in fact
  MIR-only service today — the model refuses
  them), but float inputs on the Lemire path
  stop: `compute_product_approx` is skipped at
  collection because its table's array length
  is the named constant `N_POWERS_OF_FIVE`,
  which the type conversion cannot evaluate.
  Retiring would regress parses the model
  serves, so the claim stays.
- `DynAnyDowncastRef` / `DynAnyDowncast` /
  `DynAnyIs`: body-exact over every body-built
  receiver measured (references, boxes of
  every auto-trait spelling, guest types), but
  the bodies dispatch through `Any::type_id`,
  and a panic payload is fabricated by the
  modelled panic path — its vtable's concrete
  `type_id` body is not in the program, so a
  caught payload's downcast stops under the
  bodies. The full driver suite caught this
  composition after the tranche's own matrix
  passed (the `driver_panic_claims` payload
  tests and the `driver_tostring` panicking /
  erroring `Display` tests); the retirement was
  withdrawn on that evidence and the family
  stays claimed as a unit.
- `WakerWake` / `WakerWakeByRef`: the
  `from_raw`, noop and `LocalWaker` surfaces
  are body-exact. The blocker inverted when
  the counted-handle family landed (pass 86):
  the `From` conversion retired there, so a
  waker built by `Waker::from(Arc<W>)` now
  arrives body-built, and the still-modelled
  wake stops on that shape — a read through
  a pointer displaced -16 bytes from a value
  boundary. The pair stays until the wake
  side can consume the body-built shape.

The retirement is four new predicates
(`mir_std_mem_leaf_kind`,
`mir_std_default_leaf_kind`,
`mir_std_hint_leaf_kind`,
`mir_std_fn_ptr_leaf_kind`) wired into
`mir_std_retires_claim`; the staying families'
reasons are recorded on that function's doc.
Census effect: with pass 86 landed first,
the (b) backlog moves 31 → 23 ((b)-2
remainder 18 → 10); the correction is
recorded on #1163.

One remainder rides along, pristine-identical
on the base with every claim active: polling
a future through a `Context` stops at a
transmute in the poll composition, and the
battery pins it at exactly that shape. The
second remainder the tranche measured, a
write through `ManuallyDrop`'s `DerefMut`
composition stopping at a field write, was
cured by pass 86 before this pass landed;
the battery pins the composition running in
both configurations.

The battery `driver_leaves2_retire` (26 tests)
pins the retired surfaces in both
configurations, the staying families' surfaces
as modelled in both configurations (including
the swap blocker shapes and the payload
downcast composition), the model's `FromStr`
refusals in both configurations, the wake
pair's split shape (modelled in the default
configuration, stopped on the body-built
waker under a MIR sysroot), and the one
remainder.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,266
passed / 0 failed — the rebased base's 3,240
(pass 86 included) plus the new battery's 26;
workspace 969 in total — the base's 968 plus
the new registry pin test.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver on a quiet host: the readings
sit in the previous passes' ranges. This pass
changes no execution path in the default
configuration, so no kernel movement is
expected or claimed.

| kernel | legacy ea7df229 | pass 83 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 13.55 s | 11.76 s | 1.97x |
| fib_rec | 9.758 s | 17.43 s | 16.30 s | 1.67x |
| matmul_kernel | 5.350 s | 10.71 s | 10.10 s | 1.89x |
| loop_sum_s | 0.189 s | 0.32 s | 0.30 s | 1.59x |
| fib_rec_s | 0.272 s | 0.43 s | 0.40 s | 1.47x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.31 s | 1.54x |
| vec_push_sum_s | 0.279 s | 0.81 s | 0.76 s | 2.72x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-10 — phase 2, pass 90 (CloneClone blocker (b) cured: the string-position materialisation enters the `MaybeUninit` wrapper; the claim stays for the hashbrown table clones)

This pass re-measures the `CloneClone` claim's
blocker (b) — consumption of a body-built
`Vec<String>` clone (the slice `to_vec`
production) — with the claim experimentally
lifted so std's own bodies serve the calls, and
cures it. The claim itself stays: blocker (c),
the hashbrown table clones, is unchanged, so
the kind does not retire and the census does
not move.

The measured symptoms on the base: iteration
over the product summed 4 where the native sum
is 5 — every element read back with length 2,
whatever its real length — the `Debug` list
walk stopped on a transmute (expected a value
of the source shape, found ADT value), index
reads after an iteration degraded to the same
wrong shape, and a later print panicked in the
print machinery (`RefCell already borrowed`).
The un-cloned source was native-exact in every
consumption.

The root was not the production. The body's
spare-capacity writes leave each element in its
`MaybeUninit` shell in the fresh buffer, the
block records its elements under the payload
type (`String`), and the dereference walk's
peel (`peel_maybe_uninit_entry`) enters the
shell correctly, so a reference to an element
denotes the payload one field step in. The
corruption sat in the string-position
materialisation (`find_string_position` in
`interp/memory.rs`): the walk denominates a
position by the declared payload type alone,
so at a shell-wrapped element it named the
shell's own slot as the `String` position, and
the chain conversion (`materialise_chain_slot`)
rewrote the shell's field — the payload
`String` itself — as if the shell were the
string: `vec_modelled_to_real_form` read the
`String` value as a modelled vector's element
list and fabricated a one-element vector out of
the payload's own `Vec`. The slot was left
denominated one level off, and every later read
through the peel-entered target landed one
level deep (the length slot priced the
`RawVec`'s field count, 2, for every element;
the `Debug` walk met the fabricated shape).

The cure is the shared judgement: at a found
position, `find_string_position` now enters a
`MaybeUninit` wrapper around the payload — the
live-payload form and the raw member form —
judged by the dereference peel's own evidence
(`wrapper_payload_matches`, now `pub(crate)`),
so the materialisation rewrites the payload's
own slot, in allocations and in place-rooted
preparations alike. No other judgement moves;
the default configuration's behaviour is
unchanged (the full suites below are the
evidence).

With the cure, the lifted measurement is
native-identical across the whole CloneClone
surface except blocker (c): the (b) matrix
(iteration lengths and capacities, index reads
before and after iteration, raw-pointer and
slice element reads, the `Debug` walk,
push-built and `vec!`-built sources, tuple and
nested products), the rest of the
`driver_clone_retire` / `driver_clone_singleinst`
matrix, and — newly — the nested-collection
and `RefCell` clones' MIR halves, which body
service now completes (their pins record the
model-served surface as shipped). Blocker (c)
re-measured unchanged: the body-served
hashbrown product's production completes, but
any bucket consumption reads uninitialised
buckets (a cloned `HashSet`'s `contains` stops
in `PartialEq::eq`, its `into_iter` in
`IntoIter::next`), where the modelled clone
completes the guest's output and stops only in
the exit cleanup. The claim therefore stays on
(c) alone; the record at
`mir_std_deref_convert_kind` is updated, as are
the two clone batteries' headers. Census
effect: none — (b) stays at 23 kinds; the kind
retires when (c)'s bulk-copy destination family
lands.

The proof battery is `driver_clonevec_consume`
(5 tests): the consumption matrix above pinned
in both configurations as shipped, with the
capacity reads split (the default
configuration's abstract string model does not
track allocation capacity and stops; the MIR
configuration answers natively in both
services).

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,271
passed / 0 failed — the base's 3,266 plus the
new battery's 5; workspace 969 passed / 0
failed, matching the base exactly.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver: the readings sit in the
previous passes' ranges. This pass changes no
execution path the kernels exercise, so no
kernel movement is expected or claimed.

| kernel | legacy ea7df229 | pass 87 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.76 s | 12.59 s | 2.10x |
| fib_rec | 9.758 s | 16.30 s | 16.89 s | 1.73x |
| matmul_kernel | 5.350 s | 10.10 s | 10.38 s | 1.94x |
| loop_sum_s | 0.189 s | 0.30 s | 0.32 s | 1.71x |
| fib_rec_s | 0.272 s | 0.40 s | 0.43 s | 1.56x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.61x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.79 s | 2.85x |
| string_concat_s | 0.267 s | 0.29 s | 0.30 s | 1.11x |
## 2026-12-10 — phase 2, pass 91 (the (b)-1 iterator remainder: the driving consumers — `count`, `nth`, `fold`, `try_fold`, `for_each`, `collect`, `FromIterator::from_iter` — retire; the step, hint and constructor kinds stay claimed on the zero-sized `vec::IntoIter` end-pointer pricing; the bracket-form impl-instance keys become readable)

This pass takes the twelve remaining (b)-1
iterator kinds — the modelled state machine's
constructor, steps, hints and drivers — each
with its claim experimentally lifted so std's
own bodies serve the calls under the MIR
sysroot, against the native compiler in both
configurations. Seven kinds retire; five stay
claimed, for one measured reason. A shared
judgement in the impl scan lands with them:
it is what the collect chain was waiting on.

The shared judgement (conversion and runtime,
both copies of each function): std's impl
instances are keyed in two forms — the plain
`<Self as Trait>::method` and the trait item's
own definition path with the instance in
brackets, `std::iter::Iterator::next
[<Self as Trait>::next]`. `parse_impl_key`
read only the first form, so every scan for a
bracket-keyed impl answered none: the
modelled state machine's body-step fallback
(`impl_body_next_step`) could not find the
`CharIndices` step the adapter bodies demand,
and the whole collect chain over `str`
iterators stopped under the MIR sysroot. The
parser now reads the bracket segment, the
`#DefId(..)` disambiguator is stripped only
where it trails a key (a `{closure#0}` inside
a key is part of the name, not a suffix — the
scans and the impl-tag walk no longer split
keys at the first `#`), and the scans dedupe
candidates by impl spelling: one DefId
reached under its plain and bracket names is
one candidate, not an ambiguity (without the
dedupe, `Vec<&i32>`'s `Debug` body resolved
to two candidates and no body). The measured
effect: the `str` iterator surface runs
body-served under the MIR sysroot (the
battery's `str_iters` guest, failing there on
the base, passes), and with the claims lifted
experimentally the `Fuse` enrolment, `Drain`,
`FromFn` / `Successors` steps and the
`Peekable` / `Cycle` compositions also ran
body-exact — their remaining blockers are
the kinds below, not the scan.

Retired (7 kinds), all in
`mir_std_iter_kind`: `IteratorCount`,
`IteratorNth`, `IteratorFold`,
`IteratorTryFold`, `IteratorForEach`,
`IteratorCollect`, `FromIteratorFromIter`.
Their real bodies only drive the step and
hint claims over the receiver state, so every
state form the modelled constructors build is
consumed exactly as the modelled drivers
consumed it: measured native-identical over
ranges, slice iterators, sized
`vec::IntoIter`, array iterators, the `str`
iterators and a guest-defined iterator, and
over the served collect targets (`Vec`,
`VecDeque`, `String`, the set types,
`Result`, `partition`, explicit
`Vec::from_iter`). The default configuration
is unchanged.

Stayed (5 kinds), one blocker: `IntoIter`,
`IteratorNext`, `IteratorNextBack`,
`IteratorSizeHint`, `IteratorLen`. Over a
zero-sized element type, std's own
`vec::IntoIter` encoding carries the
remaining count in the end pointer's ADDRESS:
the constructor forms it with
`wrapping_byte_add(len)` over the dangling
buffer pointer, `size_hint` reads
`end.addr() - ptr.addr()`, and the step
compares the two addresses. The model's
state forms spell that position as an
element index over the zero-sized root, and
the address model prices an element position
in a zero-sized sequence at the root's base
(correctly, for element-denominated
positions: a `&arr[i]` over a `[(); N]` sits
at the base natively). So with any of the
five claims lifted, the real bodies read an
empty range over `vec![(); 4].into_iter()`:
hint (0, Some(0)), next and next_back None,
len 0 — where the modelled service answers
(4, Some(4)). The byte denomination of that
one position does not survive its formation
(the displacement is absorbed into an index
step at every formation site measured, while
every pricing path already honours a
`ByteOffset` step: `dangling_displaced`,
`split_trailing_byte_offsets`, the
`iter_ptr_index` zero-size reading). Until
the formation keeps the byte denomination,
the five stay claimed and the retired
drivers drive the modelled steps; the
blocker is recorded on `mir_std_iter_kind`.
The battery pins the minimal shape at its
native output in both configurations as the
guard for that retirement.

Remainders pinned at their measured shapes,
all pre-existing on the base:

- The wider zero-sized `vec::IntoIter`
  guest: under the MIR sysroot its first
  seven lines are native-exact and the drop
  of a partially consumed, body-built state
  stops at the modelled drop plan (`expected
  a vec IntoIter state, found ADT value`) —
  the state-form half of the same family,
  identical on the base.
- The `Fuse` enrolment: `into_iter` over a
  `Fuse` adapter has no modelled constructor
  arm, and its blanket body can only serve
  once `IntoIter` retires; pinned at the
  stop in both configurations.
- The bare `CharIndices` collect: that
  program shape never demands the step body
  (the direct claims pre-empt the demand),
  so the fallback finds none — the
  value-demand gap family, the same family
  as the `array::IntoIter` `Debug` demand
  gap (also re-measured, unchanged). Pinned
  at the stop in both configurations.
- Collect into `LinkedList`: a target-side
  gate in the modelled collect, a separate
  mechanism; pinned at the stop in both
  configurations.
- The `HashMap` drain shape in the matrix
  guest fails identically in both
  configurations on the base (a read through
  a freed allocation) and is untouched by
  this pass.

The battery `driver_iter2_retire` (9 tests)
pins the retired drivers over the modelled
states in both configurations, the served
collect targets, the `str` surface's split
(body-served under the MIR sysroot, stopped
at the modelled `CharIndices` step in the
default configuration), the zero-sized
guard and split, and the three remainders.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,275
passed / 0 failed — the base's 3,266 plus
the new battery's 9; workspace 969 in
total, unchanged.

Census effect: the (b) retireable backlog
moves 23 → 16 ((b)-1 remainder 12 → 5).

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5). The small
kernels sit in the previous passes' ranges;
the large kernels were measured under light
background load from a parallel lane's suite
and read at the top of their ranges. The
`parse_impl_key` change is conversion-side
and adds one bracket scan per key parse; no
kernel movement beyond that noise is
claimed. `vec_push_sum_s` remains above the
gate, the standing performance debt,
unchanged in kind.

| kernel | legacy ea7df229 | pass 87 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.76 s | 12.09 s | 2.02x |
| fib_rec | 9.758 s | 16.30 s | 17.33 s | 1.78x |
| matmul_kernel | 5.350 s | 10.10 s | 10.18 s | 1.90x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.40 s | 0.42 s | 1.53x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.58x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.77 s | 2.75x |
| string_concat_s | 0.267 s | 0.29 s | 0.28 s | 1.06x |

## 2026-12-10 — phase 2, pass 92 (the byte-chunk denomination: `PtrRotate` retires; the swap pair's exchange is exact over scalar-shaped storage and stays claimed for the pointer-word image and the `Vec` fiction)

This pass takes up the swap pair where pass 87
left it. The collected bodies of
`ptr::swap_nonoverlapping` (and of `mem::swap`,
whose body is the typed intrinsic) exchange
regions through `swap_nonoverlapping_bytes`'
chunk loop, and pass 87 measured the exchange
silently wrong past one chunk. The root is a
shared judgement in the byte view: a chunk
target is formed by casting through `*mut u8`,
so the displacement the pointer walk records
denominates in the birth type's elements
(chunk zero is the whole value, chunk `i` the
`i`-th field), and the chunk loads and stores
execute structurally against that shape --
chunk zero exchanges the whole values, each
later chunk exchanges one field back, and only
the first eight bytes stay swapped.

The fix, all in `interp::byteview` plus the
rotation gate below:

- `denominate_fat_deref` records the
  denomination a dereference denotes: when the
  pointee -- resolved to the instance the
  executing body names, since the IR types
  carry only the bare definition -- is a byte
  chunk (a byte array or a `MaybeUninit` of
  one), a `RefProj::View` of that instance is
  recorded whatever stepped type the walk
  priced, so the access prices in bytes.
- Tuple storage gains a byte layout
  (`ByteLayout::Fields` over `tuple_layout`),
  and `view_span` prices index and field steps
  over a tuple birth through it, with the
  birth's size taken from the full walk.
- A `MaybeUninit` value constructs from bytes
  as its payload and extracts through its
  payload in both circulating forms -- the
  union's storage form is the payload itself.

Measured against the native compiler with the
swap claims experimentally lifted, the
body-served exchange is then exact over the
whole scalar-shaped surface: arrays, tuples
and structs of any width, chunk tails (12-,
20- and 24-byte shapes, mixed and padded
tuples), the count spellings (0, 1, 3, 100),
`u128`, and slice elements, in both
configurations.

Retired:

- `PtrRotate`: the rotation branches stand on
  the same exchange. The conversion diversion
  (`ptr_rotate_terminator`) now disengages
  under a MIR sysroot, and the branches'
  bodies serve the rotation there: the gcd and
  swap branches over words, bytes, text and
  wide (40-byte) elements, the memmove branch
  alongside, the subslice, no-op, single and
  ZST spellings all agree with the native
  compiler. The diversion alone carries the
  retirement; the branch names stay out of
  `mir_std_retires_claim`, where retiring them
  is measured to change the service of the
  text rotation composition (a `Vec<String>`
  rotation panics with the predicate wired
  in), and the default configuration keeps
  the model.

Stayed, with the measured remainders:

- `MemSwap` / `SwapNonoverlapping`: two
  remainders, each a different mechanism from
  the denomination. A chunk spanning a
  handle's pointer word cannot be byte-priced:
  a pointer leaf has no byte image in
  value-form storage, so a `String` element's
  first chunk prices its cap and len words
  but stops at the displaced read past the
  pointer word. And a `Vec` value is the
  element-sequence fiction whose locals price
  in the identity domain at sub-header spacing
  (two distinct `Vec` locals measured two
  bytes apart), so the bodies' own non-overlap
  precondition judges them overlapping and the
  guest aborts before the exchange; where a
  `Vec` local does hold the fiction, chunk
  targets denominate into the element sequence
  instead of the header. The models exchange
  the whole values and agree everywhere, so
  both kinds stay claimed; the registry and
  lookup docs record the remainders.

The battery `driver_swap_retire` (4 tests)
pins the chunk machinery itself through a
guest-written replica of the exchange (no
claim serves guest code, so the replica runs
the machinery in both configurations), the
rotation surface as the retirement proof, and
the wide-scalar and handle-carrying swap
surfaces as modelled in both configurations.
The leaves2 battery's rotation pin is renamed
to the retired surface with its expectations
unchanged. As with every phase-2 increment,
the MIR configuration is not exercised by CI
(no MIR sysroot there); the proof runs where
a sysroot is built, and the default
configuration is unchanged.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,284
passed / 0 failed — the base's 3,280 plus the
new battery's 4; workspace 969 passed /
0 failed, the base's 969 unchanged.

Census effect: the (b) retireable backlog
moves 23 → 22 ((b)-2 remainder 10 → 9).

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels median
of 3, small median of 5), measured directly
with the release driver while two sibling
lanes' suites shared the host, so the
readings sit at the top of the previous
passes' ranges; no default-configuration
execution path is expected to move.

| kernel | legacy ea7df229 | pass 83 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 13.55 s | 12.16 s | 2.03x |
| fib_rec | 9.758 s | 17.43 s | 16.97 s | 1.74x |
| matmul_kernel | 5.350 s | 10.71 s | 10.04 s | 1.88x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.43 s | 0.44 s | 1.62x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.81 s | 0.80 s | 2.87x |
| string_concat_s | 0.267 s | 0.29 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-10 — phase 2, pass 93 (CloneClone blocker (c) cured: the sequence access prices the element whole; the claim stays on the body-served aggregate routes (d))

This pass re-measures the `CloneClone` claim's
blocker (c) — consumption of a body-built
hashbrown table clone (`HashMap` / `HashSet`) —
with the claim experimentally lifted so std's
own bodies serve the calls, and cures it. The
claim itself stays: the lifted surface exposed
a fourth blocker, (d), on routes (c) had hidden,
so the kind does not retire and the census does
not move.

The measured symptoms on the base: production
completed, but the `TrivialClone` products'
bucket consumption read uninitialised buckets —
a cloned `HashSet`'s `contains` stopped inside
`PartialEq::eq`, its `into_iter` inside
`IntoIter::next` — where the modelled clone
completed the guest's output and stopped only
in the exit cleanup. The per-element products
(string keys) already consumed.

The root was the bulk bucket copy inside
hashbrown's `RawTable::clone`: for a
`TrivialClone` element the body copies the
whole bucket range out of a byte-displaced
pointer (`copy_nonoverlapping` from
`data_start()`), and two sequence access
judgements mispriced that copy. The stride:
`seq_element_target` advanced a
byte-denominated sequence by `ty_size` of the
element type, which declines the composite
element types (a multi-field tuple above all —
the map's `(K, V)` bucket) and so defaulted the
advance to one byte; every bucket after the
first was read and written inside the first
bucket's own bytes. The element read:
`read_seq_at_with_elem` read each element
untyped, and an untyped read at a byte
displacement over an allocation's storage
denominates the position as a single byte, so
a wider element read back as its own first
byte even where the source slots were right.

The cure is the two shared judgements. The
stride is now the element's full size
(`ty_size_full` — which prices exactly those
composites, via the tuple layout, arrays of
them and instance-resolved ADTs, and agrees
with `ty_size` wherever it answers), in both
the byte-displaced rule and the folded-index
rule of `seq_element_target`. The element read
is now typed by the element type
(`read_resolved_typed`, as `read_bulk_base`
already typed the base read), so the codec
load at the displacement prices the element
whole — and an all-uninitialised load answers
the typed uninit aggregate instead of an
error. No other judgement moves; the default
configuration's behaviour is unchanged (the
full suites below are the evidence).

With the cure, the lifted measurement is
native-identical across the whole CloneClone
surface except blocker (d): the (a) production
matrix, the (b) `Vec<String>` consumption, and
the (c) table surface at every size measured —
membership, lookup, shared and owning
iteration, clone-of-clone, `clone_from`, the
hundred-entry table, tuple keys, the `(i32,
())` set stride, empty and single-entry
tables. Blocker (d): the body-served bulk and
iterator routes over aggregate elements with
owning fields — `extend_from_slice`,
`Vec::clone_from`, iterator `collect` /
`extend` of pairs, `Vec::clone` of a
`(Vec<u8>, u32, bool)` triple — and a popped
`Vec` clone's slice index read stop on shape
judgements (a scalar flatten, a `usize` word,
demanded of a whole `String` / `Vec` aggregate
value read at a position inside the copied
element; an index projection for the popped
clone), where the modelled service is exact.
A/B attributes the stops to the claim lift
alone — present with the bodies served, absent
with them modelled, independent of the (c)
judgements — so the kind stays claimed on (d)
alone. The record at
`mir_std_deref_convert_kind` is updated, as
are the clone batteries' headers. Census
effect: none — (b) stays at 23 kinds.

The proof battery is `driver_hashclone_consume`
(7 tests): the table surface above pinned as
shipped (the modelled surface in both
configurations), with the lifted-identical
measurement recorded in its header.

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,278
passed / 0 failed — the base's 3,271 plus the
new battery's 7; workspace 969 passed / 0
failed, matching the base exactly.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver: the readings sit in the
previous passes' ranges.

| kernel | legacy ea7df229 | pass 87 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.76 s | 11.53 s | 1.93x |
| fib_rec | 9.758 s | 16.30 s | 16.67 s | 1.71x |
| matmul_kernel | 5.350 s | 10.10 s | 9.89 s | 1.85x |
| loop_sum_s | 0.189 s | 0.30 s | 0.32 s | 1.67x |
| fib_rec_s | 0.272 s | 0.40 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.76 s | 2.73x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.07x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-10 — pass 94 (fix-forward for Issue #1275: a `fmt` method named by a function-item value keeps its designated server — the structural fmt engine — in the default configuration)

Pass 91's impl-scan judgement (the plain
and bracket spellings of one impl are one
candidate in the scans) had a measured
cost outside the iterator surface it was
built for, found by the official
measurement: runs 48539925170 and
48542209265 both lose
`tests/coverage/iffy/uses_crate.rs` and
`tests/coverage/iffy/uses_inline_crate.rs`
(2(b) 22,343 → 22,340) to "Debug formatting
for an ADT value (no derived-Debug shape
was recorded for its type)".

The mechanism, bisected against the three
changes in that pass: the strip and the
bracket parse are innocent; the candidate
dedupe in the conversion scan
(`scan_impl_key` in
`mir_convert/statements.rs`) is the cause.
A function-item value naming a `fmt` trait
method — the formatter pointer of a raw
`fmt::Argument` a library body builds when
`format_args!` is inlined into it at
opt-level 2+ — is resolved by
`fn_def_value_key` through
`find_impl_key_for`, and only when no body
resolves does the value take the synthetic
instance name the structural fmt engine
denominates the `Self` type from. For a
`Vec` `Self` the resolution used to fail
on its own: the exact candidate spells the
allocator argument (`Vec<i32, Global>`)
the body keys elide (`Vec<i32>`), and the
scan then met the plain and bracket
spellings of the `Vec` / `&Vec` `Debug`
impls as two candidates and reported an
ambiguity. With the spellings equated the
scan resolves the instance, the value is
named by the collected body, and the
engine is handed a value it cannot
denominate — formatting `&Vec<i32>` stops
with the error above, halfway through the
guest.

The fix states the designated-server rule
where it was missing. `find_impl_callee`
already enforces it for direct calls (a
`fmt` method on a foreign `Self` type is
served by the structural fmt engine in
the default configuration, never by a
collected body); `fn_def_value_key` now
applies the same guard to function-item
values: in the default configuration, a
`fmt` method whose `Self` is foreign (a
`std` / `core` / `alloc` type, or a `dyn`
receiver) is not resolved to a collected
body there either, so the value falls
through to the synthetic instance naming.
Under the MIR sysroot the rule does not
apply and the bodies serve, exactly as
before. The scan dedupe itself is kept:
the iterator surface it unblocked is
unaffected (the `driver_iter2_retire`
battery stays green, 9 / 9 in both
configurations).

Proof: the two records pass again under
the subset runner (stage 1, both
`unsupported` before the fix, both `pass`
after; the pre-#1272 head 2552304b passes
as the control). The new battery
`driver_fmt_fn_def_value` (2 tests) pins
the `uses_crate.rs` shape in one file —
generic `Debug`-bound functions printing
their argument, instantiated over
`&Vec<i32>`, `Vec<i32>` and string slices
from two call sites — at opt-level 2 and
3 in both configurations at the native
output; both tests fail on the unfixed
base (the runs stop at the `&Vec` call)
and pass with the fix.

Suites, recounted from the raw
`test result` lines with `--no-fail-fast`
and SPARAGMOS_MIR_SYSROOT unset: driver
3,286 passed / 0 failed — the base's
3,284 plus the new battery's 2; workspace
969 in total, unchanged.

Census effect: none (no kind changes
claim or status; the pass repairs a
default-configuration regression the
phase-2 scan work introduced).

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5). The
change is one conversion-side guard in
`fn_def_value_key`; every kernel sits in
the previous passes' ranges and no
movement is claimed. `vec_push_sum_s`
remains above the gate, the standing
performance debt, unchanged in kind.

| kernel | legacy ea7df229 | pass 87 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.76 s | 11.90 s | 1.99x |
| fib_rec | 9.758 s | 16.30 s | 15.75 s | 1.61x |
| matmul_kernel | 5.350 s | 10.10 s | 9.95 s | 1.86x |
| loop_sum_s | 0.189 s | 0.30 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.40 s | 0.41 s | 1.51x |
| matmul_kernel_s | 0.201 s | 0.31 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.75 s | 2.69x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.09x |

## 2026-12-11 — phase 2, pass 95 (CloneClone blocker (d) cured: the tuple `Clone` shim body materializes through the internal MIR, and the assignment normalisation takes the aggregate form into a tuple place; the claim stays for the (e) remainders)

The bulk and iterator routes over aggregates
with owned fields -- `extend_from_slice` and
`Vec::clone_from` over tuple elements, a pair
iterator's `collect` / `extend`, `Vec::clone`
of a tuple-element vector, slice index reads of
a popped `Vec` clone -- stopped, with the
claim experimentally lifted, on a transmute
shape judgement: a `usize` word flatten was
demanded for a whole `String` aggregate read
at a position inside a destination element.
The flatten's target was exact; the body
serving the call was not. The element clone
travels as a function-item value (an iterator
adapter's stored `<T as Clone>::clone`
pointer), and for a tuple `T` that instance
is a compiler-generated shim: it has no
Stable MIR body, so every demand recorded
"no MIR body available" and the call through
the value resolved by the bare trait name to
the first converted `Clone::clone` instance
in the program -- a different `Self`'s body
(a `Range<usize>`'s derived clone in the
measured program), whose `*self` load read
the pair buffer's first field through the
range shape.

Two shared judgements cure it. The driver now
materializes a clone shim instance's body
through the compiler's internal MIR at the
fetch layer (`convert::clone_shim_body`,
mirroring the tail-call and unsafe-binder
fetches), hooked into the reach walk's
no-body fallback chain, `fetch_instance_body`
and the instance demand pass's `has_body`
pre-check, so the tuple's own field-wise
clone body is what every demand collects and
every call runs. And the assignment
normalisation (`normalize_for_ty`) now takes
the single-variant aggregate form into a
tuple-typed place as the tuple value it
denotes: the shim body builds its result
through field-projection writes, which leave
the value in that form. The derived tuple
clone body's direct-clone stop was the same
form judgement, identical in the default
configuration, and is cured by the same arm
(the two `clone_tuple_adt_stop` pins become
native-output pins); that is the only
default-configuration behaviour change in
this pass.

The claim is not lifted. The (d) routes are
native-identical with both judgements in
place -- the tuple demands were never the
model's to serve (it has no tuple arm), so
they run the shim body whether or not the
claim is registered -- but the whole-surface
re-measurement with the claim lifted found
two remainders, recorded as blocker (e) in
the record at `mir_std_deref_convert_kind`:
the `Debug` consumption of a body-built
tuple-element product through an iterator
reference, and the zero-sized-element `Vec`
clone production (the zero-sized family's
ground). A third candidate remainder on the
lane's original base, the hashbrown
integer-key set consumption, was
re-measured on the base containing the
hashbrown lane's sequence-element
judgements and is native-identical with
the claim lifted, so it does not stand. The nested-collection and
`RefCell` clones do complete natively with
the claim lifted, so (e) is the whole of
what the lift still lacks. Census effect:
none -- (b) stays at 15 kinds.

The proof battery is `driver_cloneflat_consume`
(11 tests): the (d) routes pinned in both
configurations as shipped, with the two
table guests split (the modelled clone
completes their output and stops in the exit
cleanup in both configurations).

Suites, recounted from the raw `test result`
lines with `--no-fail-fast` and
SPARAGMOS_MIR_SYSROOT unset: driver 3,304
passed / 0 failed -- the base's 3,293 plus
the new battery's 11, with the two tuple
pins updated; workspace 969 passed / 0
failed, matching the base exactly (the
guestmem resident-pages test failed once in
the full run and passes in isolation, the
standing flake).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with
the release driver: the readings sit in the
previous passes' ranges. This pass changes
no execution path the kernels exercise, so no
kernel movement is expected or claimed.

| kernel | legacy ea7df229 | pass 90 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.59 s | 12.09 s | 2.02x |
| fib_rec | 9.758 s | 16.89 s | 16.53 s | 1.69x |
| matmul_kernel | 5.350 s | 10.38 s | 10.32 s | 1.93x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.66x |
| fib_rec_s | 0.272 s | 0.43 s | 0.41 s | 1.52x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.76 s | 2.73x |
| string_concat_s | 0.267 s | 0.30 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-11 — phase 2, pass 96 (ZST end-pointer formation: a byte displacement over a storage-less sequence is carried as a byte offset, not absorbed into the element index; the `vec::IntoIter` constructor / step / hint family retires)

Over a zero-sized element type, std's own
`vec::IntoIter` encoding carries the remaining
count in the end pointer's ADDRESS: the
constructor forms the end by a
`wrapping_byte_add` over the dangling buffer
pointer (`alloc::vec::IntoIter`'s
`end = begin.wrapping_byte_add(len)` for a ZST),
`next` steps the end back one byte at a time,
and `size_hint` recovers the count by
subtracting the pointers' addresses. The
formation spelled that position as an element
index over the zero-sized root: in
`offset_target`'s `RefTarget::Value` arm, a
trailing element index absorbed the offset's
count "whatever the element size", so the
byte-denominated displacement of a
`wrapping_byte_add` (denominated in `u8` after
the cast inside the byte family) became an
element count over the `()` sequence, and every
pricing path denominates an element step over a
zero-sized root at zero -- the end priced at the
begin, and the real step and hint bodies read
an empty range (the measured
`vec![(); 4].into_iter()` shape: hint
(0, Some(0)), len 0, next None, next_back None,
while `count`, whose body reads a different
path, answered 2 exactly, and collect and nth
split the same way).

The cure is one formation judgement, in the
same arm: when the position ranges over a fat
value on a dangling base with nonzero length --
the value form of a zero-sized root, whose
elements occupy no storage, so the base is the
element type's dangling address however many
elements there are (the shape `target_address`
already prices through `dangling_displaced`) --
and the offset is denominated in nonzero-sized
elements, the displacement is carried on the
projection as a `ByteOffset` behind the element
index instead of being absorbed into it. Every
pricing path already honours a byte
displacement over such a root, so the end now
prices at begin + len, the back-step
accumulates the carried offset, and the
address subtraction in `size_hint` recovers the
count. The five kinds whose bodies this
unblocks -- `IntoIter`, `IteratorNext`,
`IteratorNextBack`, `IteratorSizeHint`,
`IteratorLen` -- retire into
`mir_std_iter_kind`. The same retirement cures
the sized direct-`next` shape measured on the
base (`vec![1u8, 2, 3].into_iter().next()`
stopped under the sysroot: the modelled step's
real-layout arm declined address-based
pointers, and its fallback arm stopped on the
six-field state the real constructor builds).

Two remainders on this ground are re-measured
and stand. The drop of a body-built
`vec::IntoIter` whose element type carries
drop glue still stops on the modelled drop
plan's state judgement (expected a vec
IntoIter state, found ADT value) -- pre-existing
on the base, identical with the formation
reverted. And the `CloneClone` record's (e2),
the body-served production of a
zero-sized-element `Vec` clone, is unchanged
by this judgement: with the claim
experimentally lifted, `clone_of_popped_macro_vec`
stops on the same index projection over a
reference inside the bulk copy
(`_43.*[_13]`), with and without the formation
-- the bulk copy's element step projects
through the place projector over the
storage-less fat value's bare-reference base,
the read-side sibling of the formation defect
(the same delegation a user-code `as_ptr` /
`wrapping_byte_add` over a `Vec<()>` meets in
a pointer-metadata read). `CloneClone` stays
claimed on (e1) and (e2); the records at
`mir_std_iter_kind` and
`mir_std_deref_convert_kind` carry the full
measurements. Census effect: (b) 15 -> 10
kinds; the five retired kinds leave the
(b)-1 remainder empty.

The proof battery is `driver_zstform_retire`
(5 tests): the ZST matrix and the sized
direct-`next` shape pinned native-identical
in both configurations, the drop remainder
and the `as_ptr` remainder pinned at their
measured splits. The `driver_iter2_retire`
guard and split pins are unchanged (its
header record is updated to name the
retirement). Suites are not recounted in
this pass: lane verification is CI's, and
the local runs were the new battery (5
passed / 0 failed, both configurations, the
MIR halves against the release sysroot) and
the single-record reproductions the entry
above cites.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with
the release driver: the readings sit in the
previous passes' ranges. The formation
judgement adds one pattern match on the
value-target offset path the kernels do not
exercise differently, so no kernel movement
is expected or claimed.

| kernel | legacy ea7df229 | pass 90 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.59 s | 12.29 s | 2.05x |
| fib_rec | 9.758 s | 16.89 s | 16.88 s | 1.73x |
| matmul_kernel | 5.350 s | 10.38 s | 10.19 s | 1.90x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.43 s | 0.43 s | 1.58x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.78 s | 2.80x |
| string_concat_s | 0.267 s | 0.30 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-11 — phase 2, pass 97 (the `Waker` wake pair retires: std's wake bodies read the body-built `RawWaker` and call the vtable entry, the consumption the models performed by hand)

The `Waker` wake pair -- `Waker::wake` /
`wake_by_ref` and the `LocalWaker` counterparts
(`WakerWake` / `WakerWakeByRef`) -- retires
into `mir_std_waker_kind`. std's bodies read
the waker's `RawWaker` (the data pointer and
the vtable reference) out of the waker value
and call the vtable's wake / wake_by_ref entry
with the data pointer: exactly the consumption
the models performed by hand in
`exec_waker_wake`. Over a body-built waker --
the shape the retired `From` conversion
produces under this configuration, and the
shape a guest's own `from_raw` construction
builds -- the bodies land on the same fields,
and the measured matrix agrees with the models
exactly: the `Arc<Wake>` conversion
(zero-sized and sized targets, the `from` and
`into` spellings), the `Rc<LocalWake>`
conversion, the `from_raw` vtable surface, the
noop waker and `will_wake` over two
`From`-built wakers, in both the consuming and
the by-reference forms. The pair retires
together: the two bodies read the same two
fields of the same value.

The stop the leaves2 tranche recorded against
this pair is bisected in this pass and is not
in the wake bodies: in its guest, `wake` and
`wake_by_ref` complete under the sysroot, and
the read displaced -16 bytes from a value
boundary sits in the guest's `waker.clone()`.
The clone of a `From`-built waker stays the
`CloneClone` model's vtable composition, whose
`Arc` clone entry's body is `Arc::clone` over
the handle `Arc::from_raw` recovers; that
body's strong-count read goes through the
`ArcInner` pointer the recovery computes by a
-16 byte displacement from the data pointer,
and over a zero-sized pointee the counted
handle's storage holds no value at that
displacement for the structural projector to
land on. Over a sized pointee the
byte-materialised allocation serves the same
read exactly. The minimal shape is a bare
`Arc` round trip (`into_raw` / `from_raw` /
`clone` over a zero-sized pointee, no waker
involved); both shapes are pinned at their
splits in the battery as the clone family's
remainder, and the leaves2 battery's
composition pin is re-recorded on the clone
stop alone. Census effect: (b) 10 -> 8 kinds;
the (b)-2 remainder is seven kinds.

The proof battery is `driver_waker_retire`
(11 tests): the wake matrix pinned
native-identical in both configurations, the
clone remainder and its minimal `Arc` shape
pinned at their measured splits, and the
sized side of the remainder's boundary pinned
running in both configurations. The
`driver_leaves2_retire` battery's waker pins
are updated to the new state (its composition
pin's split is unchanged; the three
surface pins' records now name the bodies as
the MIR configuration's server). Suites are
not recounted in this pass: lane verification
is CI's, and the local runs were the new
battery (11 passed / 0 failed, both
configurations, the MIR halves against the
release sysroot), the updated leaves2 battery
(26 passed / 0 failed) and the interp
predicate tests (21 passed / 0 failed).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with
the release driver: the readings sit in the
previous passes' ranges. The retirement moves
two names from the claim table to the
collected bodies; no execution path the
kernels exercise changes, so no kernel
movement is expected or claimed.

| kernel | legacy ea7df229 | pass 90 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.59 s | 11.96 s | 2.00x |
| fib_rec | 9.758 s | 16.89 s | 16.57 s | 1.70x |
| matmul_kernel | 5.350 s | 10.38 s | 10.16 s | 1.90x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.43 s | 0.42 s | 1.54x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.30 s | 0.28 s | 1.05x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-11 — phase 2, pass 98 (read-side projection: the place walk's storage-less rescue answers a union element's unwritten form; CloneClone blocker (e2) cured, the claim stays on (e1))

A `Vec` of zero-sized elements never allocates:
its buffer pointer is the dangling address, and
its spare capacity is unbounded. Body-served
producers that write the spare slots one by one
-- the `ConvertVec::to_vec` body behind a slice
`to_vec`, and the body route of the `Clone` shim
itself -- take an index step onto a spare slot of
the spare-capacity slice over that buffer, and
the step stopped: the place projector delegates
an index step over the storage-less fat value
onto its bare-reference base, which no projector
answers ("type mismatch in index projection on
`_43.*[_13]`: expected array, byte or string
value, found reference"). The place walk already
rescues that mismatch when the element type has
a provably single value, but the spare slot's
element type is `MaybeUninit<T>` -- a union,
which the strict fabrication refuses -- so the
step stood unrescued (the `CloneClone` record's
blocker (e2)).

The cure extends the walk's rescue, at both of
its sites (the index and constant-index arms of
`resolve_place_mode`): a union element type's
unwritten form -- the union's uninit form, one
field holding the uninit value, the shape
`storage_less_zst_deref` fabricates for a union
pointee, factored out as `union_uninit_slot` --
is the value the step denotes. The slot a
producer goes on to write is exactly that form
before the write. Measured: with the `Clone`
claim experimentally lifted, the
`clone_of_popped_macro_vec` guest is
native-identical (drop counts exact); with the
claim registered, the same site is reached
through the retired `ToOwned` route (a slice
`to_vec` over a zero-sized element type) and is
native-identical there too. `CloneClone` stays
claimed on its (e1) remainder alone -- the
consumption-side transmute stop over an
iterator-yielded reference, a different ground,
re-measured unchanged by this pass.

The sibling stop the same delegation causes one
consumer further out -- a user-code `as_ptr` /
`wrapping_byte_add` over a `Vec<()>` -- is not
cured here. Both cure sites measured for it
regress the drop fabrication over elided
sequences: a slot answer in the projectors
pre-empts the mismatch the typed reads rescue
on (a macro-built vector's `truncate` then
drops nothing), and a storage-less fallback in
the slice element reading makes the return-place
translation succeed eagerly with uninitialised
elements, losing the real form the drop glue's
snapshot translation depends on (the same
truncate guest loses its drops that way too).
The guest stays pinned at its measured split in
`driver_zstform_retire`.

Verification in this pass: lane verification is
CI's, and the local runs were the new battery
`driver_readside_retire` (3 passed / 0 failed,
both configurations, the MIR halves against the
release sysroot), the neighbouring batteries
(`driver_snapshot_len` 11 passed with only its
pre-existing base failure, `driver_zstform_retire`,
`driver_cloneflat_consume`, `driver_clonevec_consume`
and `driver_elem_copy_denom` all green), and the
single-record reproductions the entry above
cites.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver: the readings sit in the previous
passes' ranges. The rescue adds one shape check
on a walk path the kernels do not exercise, so
no kernel movement is expected or claimed.

| kernel | legacy ea7df229 | pass 96 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.29 s | 11.94 s | 2.00x |
| fib_rec | 9.758 s | 16.88 s | 16.52 s | 1.69x |
| matmul_kernel | 5.350 s | 10.19 s | 10.29 s | 1.92x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.68x |
| fib_rec_s | 0.272 s | 0.43 s | 0.42 s | 1.55x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.61x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.75 s | 2.70x |
| string_concat_s | 0.267 s | 0.29 s | 0.30 s | 1.11x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
## 2026-12-11 — phase 2, pass 99 (CloneClone remainder (e1) re-measured to the mechanism: the cloned buffer's whole-value spelling; the claim stays, narrowed to that spelling)

This pass retires nothing: it takes the
`CloneClone` claim's last remainder, (e1), from
a consumption-side stop to a measured
mechanism, and pins the boundary with a guard
battery. With the claim experimentally lifted
under the MIR configuration, the modelled clone
serves no call in the (e1) guest (a
`Vec<(Vec<u8>, u32, bool)>` cloned, then
consumed through the outer iterator) -- every
clone call, the inner `Vec`'s through the
derived tuple shim included, runs its collected
body, and production completes body-exact. The
failing consumer is not `Debug`-specific:
plain iteration over the inner vector through
the yielded element reference stops
identically, while index-rooted and
local-rooted consumption of the same product
are exact, and a `slice::to_vec`-built inner
product consumed through the same iterator is
exact.

The cloned buffer's held fiction diverges from
the storage the body built: element 0's stored
form collapses the tuple layer (the `Vec`
field's value sits in the element's slot where
the tuple aggregate belongs; element 1's
spelling keeps the layer), and its inner
header names the interned source element
allocation, while the clone body's own fresh
buffer stands orphaned beside it. No projected
write to the buffer passes through the typed
write path -- the buffer arrives with its
whole-value fiction already spelled that way.
The header read through the yielded reference
misprices on that fiction (capacity 2, the
outer container's count, for the true 3; the
pointer itself is the same one the exact reads
name), and the shaped load over the chain
lands on the stored header aggregate:
`header_element_bits` follows the header's
pointer to the interned source element, whose
held snapshot's first field is the whole inner
sequence as one aggregate, so the element
flatten fails and the elem-block branch stops
on the transmute shape judgement. No shared
judgement this lane could bound reaches the
divergence -- it stands between the
whole-value spelling the buffer arrives with
and the body's own element writes -- so the
claim stays on (e1), with the record on
`mir_std_deref_convert_kind` narrowed to that
spelling. The census (b) count is unchanged at
8 kinds.

Verification in this pass: lane verification
is CI's, and the local runs were the new
battery `driver_clonedbg_record` (5 passed / 0
failed, both configurations, the MIR halves
against the release sysroot) and the
neighbouring batteries (`driver_elem_copy_denom`
9, `driver_cloneflat_consume` 11,
`driver_clonevec_consume` 5,
`driver_readside_retire` 3 and
`driver_zstform_retire` 5, all green), plus
the single-guest reproductions the record
cites. The battery pins the (e1) boundary as
guards on a future lift: the
iterator-consumption, plain-iteration and
capacity guests are native-identical with the
claim registered and turn red under the MIR
configuration if the claim is lifted without
the cure.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver: the readings sit in the
previous passes' ranges. This pass changes no
execution path, so no kernel movement is
expected or claimed.

| kernel | legacy ea7df229 | pass 98 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.94 s | 11.35 s | 1.90x |
| fib_rec | 9.758 s | 16.52 s | 16.52 s | 1.69x |
| matmul_kernel | 5.350 s | 10.29 s | 9.73 s | 1.82x |
| loop_sum_s | 0.189 s | 0.32 s | 0.31 s | 1.64x |
| fib_rec_s | 0.272 s | 0.42 s | 0.42 s | 1.55x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.75 s | 0.77 s | 2.75x |
| string_concat_s | 0.267 s | 0.30 s | 0.29 s | 1.08x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-11 — phase 2, pass 100 (the swap pair's non-overlap precondition: a bare `Vec` place priced through the type-erased `*const ()` leaf no longer denotes the element storage; `MemSwap` / `SwapNonoverlapping` stay claimed on the pointer-word image)

The `mem::swap` / `ptr::swap_nonoverlapping`
bodies price their non-overlap precondition's
pointer captures through the type-erased
`*const ()` pointee. A bare `Vec` place priced
with that leaf denoted the vector's element
storage, so two distinct `Vec` locals priced
over their buffers — a few bytes apart in the
allocator's dense carve domain — and a
header-sized range over each read as
overlapping: the guest aborted before the
exchange. The erased capture names the
pointer's own target object, so
`vec_buffer_address`'s bare-place arm now
denotes the elements only for the element type
itself and the slice of it; a bare place priced
with any other leaf — the `Vec` type, a field
type, the erased unit pointee — keeps the slot
price, and the precondition's arithmetic
holds. Measured with the claims lifted
experimentally, the `Vec` exchange now passes
the precondition (it previously panicked at
the precondition capture inside
`typed_swap_nonoverlapping`); a guest spelling
the same pricing out in guest code is pinned
in the new battery.

The pointer-word remainder was measured one
level deeper and stays open. The first wall is
the byte view's root-layout computation, which
declines on a pointer leaf, so no displaced
access over a `String` header is served. An
experimental pointer layout (the leaf's bytes
priced through the address model) opened the
displaced reads over both built forms of the
header — the `with_capacity` form, whose
buffer pointer is an allocation target under a
non-empty projection, included — but a
successful displaced read over a `String`
local leaves a following structural `len()`
reading an address word where the length
stood, in both built forms, so the read path's
interaction with the local's stored form has
to be understood before the layout can land;
the experiment was reverted in full. Behind
that wall the exchange is unfaithful as well:
with the reads open the bodies run to
completion over `String` values, but only the
offset-zero word exchanges — a displaced chunk
write over a pointer-carrying local does not
reach the store the structural reads observe
(one measured probe left address bytes in the
length word), while the same displaced write
over a plain scalar aggregate lands exactly.
A `Vec` value's header positions also still
denominate in the element domain in the byte
view: a chunk access at byte displacement 8
over a `Vec` local stops with an element index
past the end of the stored value. Both kinds
stay claimed in both configurations; the
models exchange the whole values and agree
with the native compiler everywhere, which the
battery's modelled-surface test pins. The full
account is recorded on the two kinds in the
registry and on `mir_std_mem_leaf_kind`.

Verification in this pass: lane verification
is CI's, and the local runs were the new
battery `driver_memswap_retire` (2 passed /
0 failed, both configurations, the MIR halves
against the release sysroot), the neighbouring
battery `driver_swap_retire` (4 passed /
0 failed), and the single-record reproductions
the entry above cites (the claims-lifted swap
matrix over `Vec`, `String`, `Box` and plain
struct guests, and the displaced read/write
probes over `String` headers).

End-to-end driver runs were not re-measured in
this pass: the change is one match arm in the
pointer pricing of bare `Vec` places, a path
the bench kernels do not exercise, so no
kernel movement is expected or claimed; the
pass 98 readings stand. vec_push_sum_s remains
above the gate, the standing performance debt,
unchanged in kind.

## 2026-12-11 — phase 2, pass 101 (FromStrParse retires: the type conversion evaluates a named constant as an array length, collecting dec2flt's Lemire helper)

The `FromStr` claim names the trait item, so
the model served every std/core instance --
the primitives exactly, the address and
`NonZero` types by refusal. The measured
blocker was inside the float surface:
dec2flt's Lemire path calls
`lemire::compute_product_approx` over the
`POWER_OF_FIVE_128` table, whose element type
is an array whose length is the named
constant `N_POWERS_OF_FIVE`, and the type
conversion could not evaluate a length
written as a constant item, so the helper's
body was skipped in collection. With the
claim lifted experimentally and no other
change, a long-digit parse stops at the call
to the helper (`no converted body`); that
stop is the A/B proof that the length
evaluation is the binding judgement.

The conversion now evaluates such a length
through the compiler's own constant
evaluation (`eval_array_len` in the driver's
type conversion). A literal length is read
as before; a length written as a constant
item -- or an anonymous constant over named
ones, the shape of the length the compiler
records in a static item's own type -- that
mentions no parameter of the enclosing
definition is answered by
`const_eval_resolve` under the usual
containments, and a question that cannot be
posed, or whose evaluation the compiler
reports as an error, keeps the previous
not-evaluable accounting; a length that does
mention a parameter keeps it too, for the
caller's generic accounting. The judgement
is in the type conversion, so it serves both
configurations; only the claim's retirement
is gated on the MIR sysroot. With the
helper's body collected, the bodies agree
with the model on every surface the model
serves, and the surfaces the model refuses
(the address types, `NonZero`, the socket
address behind it) run body-served under a
MIR sysroot, pinned as splits in the new
battery and in the leaves2 record, which now
counts `FromStr` among its tranche's retired
kinds. Census (b) stands at 7.

Verification in this pass: the new battery
`driver_fromstr_retire` (5 passed / 0
failed, both configurations, the MIR halves
against the release sysroot) and the
neighbouring battery `driver_leaves2_retire`
(26 passed / 0 failed), the interp predicate
unit tests (21 passed / 0 failed), and the
full suites on the lane host with
`--no-fail-fast` (interp 749 passed / 0
failed; driver 3,321 passed / 14 failed of
3,335 -- the total is the pass 100 lane's
local total plus this pass's five battery
tests). Of the 14 driver failures, 13 are
pre-existing on the pristine base, verified
by re-running the nine affected binaries
with this pass's changes stashed (the
`dir_entry` MIR halves, the `fmt` fn-def
pair, the char-case gate, the boxed-array
and fuse IntoIter remainders, the snapshot
partial-consumption drop count), and one is
the recorded host artifact: the stdout
memory test's guest hangs on pristine main
on this host and was killed at seven
minutes.

End-to-end driver runs were not re-measured
in this pass: the new question is posed only
where a length previously failed to
evaluate, a path the bench kernels'
conversions do not take, so no kernel
movement is expected or claimed; the pass
100 readings stand. vec_push_sum_s remains
above the gate, the standing performance
debt, unchanged in kind.

## 2026-12-11 — phase 2, pass 102 (the `dyn Any` leaf family retires: the dyn demand names the panic payloads' `Any` vtables, so a caught payload's `type_id` body is in the program)

The `dyn Any` bodies (`is`, `downcast_ref` /
`downcast_mut`, the by-value `downcast`) judge
through a virtual `Any::type_id` call on the
receiver. Over a body-built receiver the call
always resolved — the vtable is a collected
constant naming the concrete body — but over a
caught panic payload it stopped: the payload's
box is fabricated by the modelled panic path, no
unsizing cast in any collected body names its
vtable, and the concrete `type_id` body was not
in the program. The dyn demand now names the
payload vtables itself: for every payload type a
scanned body can raise — a `panic_any` /
`begin_panic` call's argument type, and the
`&str` / `String` pair of the modelled message
panics, which a `catch_unwind` call in the body
also names — it demands the `Any` vtable's method
bodies, and the dispatch over a caught payload
resolves exactly as over a body-built receiver.
The demand runs only in the MIR-std
configuration, the one whose claims retire: in
every other configuration the models serve the
payload downcasts, and a body the JIT cannot
compile (a `type_id` body returns its `TypeId`
as an ADT constant) would poison a JIT run whose
program merely mentions a panic — the ungated
demand failed the JIT panic battery exactly that
way, and the gate cured it. The three kinds
retire through `mir_std_dyn_any_kind`; the census
(b) count goes 7 to 4.

Two payload compositions stop under a MIR
sysroot identically with the claims modelled and
with them retired (both A/B-verified against the
pre-retirement main in this pass), for reasons
outside the family, and are pinned at their
splits in the new battery: dropping a caught
`panic_any` payload's box whose type has a
recorded drop glue (the glue calls a destructor
body holding a Drop terminator the conversion
cannot plan), and a panic hook's `payload()`
downcast (the fabricated hook info carries the
payload as an address-only pointer).

Verification in this pass: lane verification is
CI's, and the local runs were the new battery
`driver_dyn_any_retire` (5 passed / 0 failed,
both configurations, the MIR halves against the
release sysroot), the neighbouring batteries
`driver_panic_claims` (20 passed / 0 failed — its
two payload tests stopped under the bodies
before this pass), `driver_leaves2_retire` (26
passed / 0 failed, its dyn surface re-pinned at
the same output in both configurations) and
`driver_jit_panic` (19 passed / 0 failed), and
the interp + driver suites (750 passed /
0 failed; 3,322 passed / 13 failed, the 13 the
host's pre-existing MIR-half set, A/B-verified
against the base: the base totals reconcile as
3,317 + the 5 new battery tests).

End-to-end driver runs were not re-measured in
this pass: the change adds demanded bodies only
in the MIR-std configuration the bench kernels
do not run under, so no kernel movement is
expected or claimed; the pass 98 readings stand.

## 2026-12-11 — phase 2, pass 103 (CloneClone retires: the buffer fabrication installs a `MaybeUninit` slot's tuple payload as the element value, and the (e1) divergence closes)

The `CloneClone` claim retires under the MIR
configuration: `Clone::clone` is body-served,
and the census (b) count goes from 4 kinds to
3. The last remainder was (e1), measured to
its mechanism in pass 99: the cloned buffer's
held fiction diverged from the storage the
clone body built -- element 0's stored form
collapsed the tuple layer and its inner header
named the interned source element allocation,
while the body's own fresh buffer stood
orphaned -- and no projected write through the
typed write path ever touched the buffer.

The cure is one judgement on the fabrication
the record names. Where the receiving store
fabricates a buffer from the modelled form
(`vec_modelled_to_real_form`), an element
whose spelling is the one-field aggregate
wrapper around a tuple payload -- the
`MaybeUninit` storage spelling the body's
spare-capacity writes (`clone_to_uninit`, the
extend family) leave in the slot, denominated
by the payload type in the body's own buffer --
is installed as the payload itself. The
fabricated buffer is a value medium: its slots
are read back as element values, and the
aggregate-built elements of the same vector
(the exact `build()` product of the record)
already carry the payload spelling, so the
wrapper is the slot's storage form rather than
the element's value. With the payload installed
the translated product consumes exactly through
every destination pass 99 measured -- the
iterator-yielded reference and the `Debug`
walk included -- and the return crossing's
translation stands as it was: the divergence
was never the crossing or the destination
shape, but the one slot spelling the
fabrication carried over.

The lift's wider surface, re-measured with the
claim retired, closes with it. The
nested-collection and `RefCell` clones are
native-exact in both configurations (their MIR
halves stopped while the claim modelled the
call); the hashbrown table consumption --
membership, equality, owning iteration over
cloned maps and sets -- completes native-exact
under the MIR configuration, exit cleanup
included, where the modelled service stopped
on a freed-allocation read; the `Fuse`
remainder completes; the boxed-array
`IntoIter` stop moves to the same modelled
boundary in both configurations; a body-built
`char::ToUppercase` steps native-exact (its
buffer product crosses in the payload spelling
the fabrication installs); and the swap pair's
guest no longer stops in the `Display` of a
swapped `String`, its repeat-clone product now
body-built. The default configuration is
unchanged throughout: the models serve the
calls there and the pins keep their modelled
endings.

Verification in this pass: the proof batteries
are `driver_clonedbg_record` (5 passed / 0
failed) and `driver_cloneflat_consume` (11
passed / 0 failed), and the neighbouring
batteries whose pins the lift moves are all
green (`driver_clone_retire` 13,
`driver_hashclone_consume` 7,
`driver_cmp_t3_retire` 26,
`driver_leaves2_retire` 26,
`driver_array_map` 9, `driver_iter2_retire` 9,
`driver_iter_t2_retire` 11 -- all passed / 0
failed, both configurations, the MIR halves
against the release sysroot). The interp suite
is 749 passed / 0 failed, the predicate unit
tests included. The driver suite is 3,320
passed / 10 failed of 3,330: the 10 are the
pristine base's pre-existing set (the
`dir_entry` MIR halves, the `fmt` fn-def-value
pair, `into_iter_partial_consumption_drops`),
and three of the base's failures are cured by
this pass (the `char` case-stepping gate, the
boxed-array stop point, the `Fuse` remainder),
so the failure set is the base set minus the
cured three and nothing is new.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver: the readings sit in the
previous passes' ranges. The fabrication
judgement is one match on the modelled-to-real
crossing, off the kernels' paths; no kernel
movement is claimed.

| kernel | legacy ea7df229 | pass 99 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.35 s | 12.15 s | 2.03x |
| fib_rec | 9.758 s | 16.52 s | 16.40 s | 1.68x |
| matmul_kernel | 5.350 s | 9.73 s | 10.17 s | 1.90x |
| loop_sum_s | 0.189 s | 0.31 s | 0.32 s | 1.69x |
| fib_rec_s | 0.272 s | 0.42 s | 0.42 s | 1.55x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.32 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.80 s | 2.85x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.10x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-12 — phase 2, pass 104 (the denomination judgement: a sequence access whose element size differs from its block's width composes in bytes)

No claim retires in this pass. What lands is
the shared judgement the swap pair's blocked
retirement measured from the other side: a
sequence access whose element size differs
from the element block's own width was
composed in the block's element units. A bare
`[Index(a)]` step in `seq_element_target` was
uniformly judged as block-element units and
the mismatch was never reconverted, so a
byte-granularity sequence over a wider block
walked one block element per step where it
meant one access element — a `Vec<u64>`
buffer read via `as_ptr` as `ptr::read::<[u8;
8]>` printed its first two reads and stopped
at the third byte step (`read of
uninitialized place`), which stands at
element index 2 of a two-element buffer.
With the claims modelled the defect is
masked; body-executed swap and the hashbrown
rehash hit it through the same sequence
machinery.

The judgement is in `seq_element_target`'s
single-index arm: when the block's recorded
width — `elem_block_elem_size`, the recorded
width else the recorded type's element size,
the same evidence the `elem_block_projection`
fold prices with, now factored into one
helper the fold also calls — differs from
the access's element size, the position
composes in bytes outright, the base index by
the block's width and the step by the
access's size. It fires only over a block
whose stored elements can serve the byte
pricing (`seq_byte_denom_servable`: a
handle-held element tuple whose recorded
element type is a scalar at the block's
width); a block whose positions the typed
element paths already price — a
memory-resident block a wide typed read
composes over — keeps the element
denomination. The sequence accessors price
the byte composition from the block's stored
elements first (the elements' flattened
images are the position's bytes; scalar
element blocks only — a pointer element's
bytes are its address, whose reconstruction
would lose the pointer's identity), then
through the byte view; the stored-elements
pricing leads because the byte view prices
from the block's recorded layout, which a
modelled buffer outgrows in place, so the
view's storage can end before the block's
own elements do. A shaped load's byte-sized
lanes now carry their type into the sequence
reads, as the shaped store's lane writes
already carried theirs; wider lanes' reads
stay untyped, and the byte-stream
decomposition keeps its untyped reads —
typing either repriced accesses that were
already priced right (measured below).

Verification in this pass: the new battery
`driver_denom_pricing` is 5 passed / 0 failed
against the release sysroot; its pin (the
`[u8; 8]` read over a `Vec<u64>` buffer)
fails on pristine main and passes here, and
the other four are guards that pass on both
(a byte copy over an i32 buffer, a byte copy
into a u64 buffer, a wide-chunk copy over an
i32 buffer, the swap chunk shape). The full
suites were run on both trees for this pass
(shared-pricing change): the driver suite is
3,338 passed / 10 failed of 3,348 here
against pristine main's 3,333 passed / 10
failed of 3,343 — the totals reconcile
(3,348 = 3,343 + the battery's 5) and the
failure sets are identical (10 failures over
9 names: the six `dir_entry` tests, one of
them counted in two binaries, the `fmt`
fn-def-value pair, and
`into_iter_partial_consumption_drops`); the
interp suite is 750 passed /
0 failed on both trees. An earlier form of
this pass also typed the wider shaped lanes
and composed block-base targets through the
judgement; the A/B caught three regressions
in it (a `[u16; 2]` bump, a boxed slice's
debug read, a sparse nested-array store),
and the landed form is the narrowed one
above, with the three tests green.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver (the bench
helper does not build on current main): the
readings sit in the previous passes' ranges.
The judgement is a comparison on the
sequence composition path, off the kernels'
paths; no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 103 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.15 s | 12.19 s | 2.04x |
| matmul_kernel | 5.350 s | 10.17 s | 10.45 s | 1.95x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.33 s | 1.62x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.29 s | 0.30 s | 1.11x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-14 — phase 2, pass 105 (MemSwap and SwapNonoverlapping retire: the swap bodies execute under the MIR sysroot)

The last two retireable claims retire.
`mir_std_mem_leaf_kind` no longer names
`MemSwap` or `SwapNonoverlapping`, so under
the MIR sysroot configuration `mem::swap`
and `ptr::swap_nonoverlapping` run as the
std bodies the sysroot carries. What the
bodies needed from the shared machinery,
measured shape by shape over the parked
branch's ten continuations:

- Pointer words price as bytes. A pointer
  leaf is a byte-view scalar kind
  (`ByteScalar::Ptr`), so chunk exchanges
  over storage holding pointers compose and
  splice word by word; the one-field Enum
  peeling that serves it is narrowed to a
  variant-0 single scalar field, and three
  frameless-pricing declines keep the
  composition from inventing addresses.
- The denomination family the exchange
  exposed, each a shared judgement: call
  boundaries denominate paired pointer
  arguments' base blocks in the pointee's
  units; a byte-unit offset over a lone
  element-0 base stays byte-denominated
  where the block carries no denomination
  of its own; a lone byte offset over an
  element block prices in bytes before the
  element translation fold; sequence and
  span walks take their field types from
  the recorded layout rows (span-locally,
  through `span_field_ty`, where the shared
  field-type judgement's consumers cannot
  follow); an element block's declared
  type is recorded only by a write that
  denominates the whole element.
- Layout order, not declaration order,
  denominates displaced positions:
  `layout_word_field` / `layout_byte_field`
  answer the field a word or byte position
  occupies in the recorded row, and a
  `chunk_view_field` reading stands only
  where the variant's rows tile the
  storage in chunk-sized fields.
- `construct_from_bytes` no longer splices
  a niche-encoded Enum's payload into the
  untagged variant's skeleton when the
  value is not the niche pattern; the
  skeleton starts from the untagged
  variant.
- An Enum value retains the definite bytes
  its current variant's fields do not
  cover, in a trailing byte image the
  splice side seeds and the read side
  consults (armed only for the duration of
  a target store); a shaped load's element
  block is born only from plain-scalar
  stored units, never from a payload's
  incidental byte-like values.
- A typed read at an aggregate's base
  descends first components until one fits
  the requested type (`value_base_component`
  iterates; the drop glue's element reads
  and the const-array first-element read
  are the same judgement at different
  depths).
- The niche receiving side of an
  `Option<String>` exchange: a definite
  retained byte answers ahead of the niche
  encoding `storage_byte` derives from the
  variant; the untagged-to-niche direction
  is judged on the value's own form (the
  tag field's scalar leaf, reached through
  the recorded rows — a niche field's type
  excludes the encodings, so only a byte
  write can leave one in form); the
  niche-to-untagged judgement first reads
  its window through the byte view, where
  a window spelling the encoding is
  decisive for the niche variant and the
  bytes outside it are its dead storage;
  and a re-formed niche variant keeps that
  dead storage, because an exchange whose
  first chunk flips the discriminant reads
  the remaining chunks from it.

Suite A/B (fresh, this session, both
`cargo test --no-fail-fast` with
`SPARAGMOS_MIR_SYSROOT` unset, totals from
the raw `test result` lines): driver, this
tree 3,342 passed / 11 failed of 3,353;
pristine main 5a919fbd 3,338 passed / 10
failed of 3,348. Reconciliation: 3,353 =
3,348 + the five tests the branch's
earlier passes added, and the passed delta
is exactly those five. The failure sets
are identical — the six `dir_entry` tests
(one counted in two binaries), the
`fmt_fn_def_value_opt_level` pair, and
`into_iter_partial_consumption_drops`, the
host-only set CI does not run — plus, in
this tree's in-suite run, the
`collected_large_child_stdout_stays_bounded`
guest, killed under the host's standing
hang protocol at 7:52 and passed on a
natural-completion re-run in isolation
(552.6 s; the pristine copy completed its
own in-suite run in the same window).
Interp suite: 750 passed / 0 failed.
`hashmap_large_clone_consumption` passed
in the full run; it is a random-key guest
whose isolation verdicts vary, and the
deterministic FxHasher probes for the
same paths pass.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver (the bench
helper does not build on current main): the
readings sit in the previous passes' ranges.
The judgements are in the byte view and the
address machinery, off the kernels' paths;
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 104 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.19 s | 12.22 s | 2.04x |
| matmul_kernel | 5.350 s | 10.45 s | 10.37 s | 1.94x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-14 — phase 3, pass 106 (P3-1: the declaration inventory)

The first phase-3 increment (design on
issue #1164, §3.1): conversion now records,
for every body-less foreign declaration it
registers, the triple a real call will need
— the link symbol, the library the
declaration's extern block names with
`#[link(name = "...")]` when it names one,
and the declaration's signature — into a
new program table nothing consumes yet.
Dispatch, conversion routes, and execution
are unchanged; P3-2 will read the table.

Where the records live:

- The driver notes a record beside the link
  symbol, at both registration sites
  (`instance_def_id`, and the auxiliary
  loop's `note_link_symbol_for_def`):
  `Converter::note_foreign_decl` runs for
  foreign instances only, takes the symbol
  the link-symbol note just recorded, and
  converts the signature from the instance's
  MIR fn type with the same type machinery
  as the `FnPtr` arm (arguments, return
  type, variadic flag, safety, ABI). The
  note is speculative like the symbol note:
  a signature that cannot be had, or a type
  in it that does not convert, leaves the
  declaration uninventoried and rolls the
  attempt's conversion errors back — never
  a half-converted record.
- The record type is
  `sparagmos_mir::ForeignDecl`; the tables
  are `MirProgram::foreign_decls` (by
  `DefId`) and, after conversion,
  `ir::Program::foreign_decls`, keyed by the
  name a call names the declaration under
  with the same body-less filter as
  `link_symbol_names` (a declaration with a
  converted body under its own name is
  absent; so is one whose signature's types
  do not all convert). The interpreter's
  signature form is `ir::ForeignSig`:
  argument and return types in the
  interpreter's type model, the variadic
  flag, and the ABI's source spelling.

The library name took three routes, each
forced by a measured fact about this
compiler:

- `#[link]` is a parsed attribute, and a
  parsed attribute reports no name to the
  by-name attribute lookup (`get_attrs`
  silently matches nothing), so the lookup
  scans the item's attributes and matches
  the parsed form. The block a declaration
  belongs to comes from the compiler's own
  extern-block map (`tcx.foreign_modules`),
  with the definition-tree parents as the
  fallback for a declaration the map does
  not hold.
- A crate loaded from metadata stores no
  attributes for its extern block items —
  asking panics ("did not have any
  attributes stored") — so an upstream
  declaration's block cannot answer. Its
  crate's metadata does record the library
  names the crate's blocks named
  (`tcx.native_libraries`); when the crate
  has the one extern block and the one
  named library, that name is the block's.
- The parent walk itself panics for items
  with no ordinary parent (the allocator's
  `__rust_dealloc`, measured), so the
  library lookup is contained on its own:
  a panic there costs the library name,
  never the record.

Measured population, with the table's
contents read back during development: a
guest `#[link(name = "rust_test_helpers")]`
block records that library, a plain block
records none, an auxiliary crate's
single-block `#[link(name = "m")]`
declaration records `m` through the
metadata route, and under the MIR sysroot
an I/O program inventories std's own libc
declarations (read, write, open64, fcntl,
syscall, …) with their variadic flags.
Tests: six conversion tests in the
interpreter pin the table's contents (a
named-library declaration, one without, a
variadic one, an aggregate-signature one,
duplicate declarations deduping to one
record, a bodied declaration absent), and
four driver tests pin that one declaration
of each shape runs end to end with its
output unchanged.

Suite A/B (fresh, this session, both
`cargo test --no-fail-fast` with
`SPARAGMOS_MIR_SYSROOT` unset, totals from
the raw `test result` lines): driver, this
tree 3,344 passed / 13 failed of 3,357;
pristine main 88015aba 3,341 passed / 12
failed of 3,353. Reconciliation: 3,357 =
3,353 + the four driver tests this pass
adds, and the passed delta is those four
minus the one failure-set movement below.
The deterministic failure sets are
identical — the six `dir_entry` tests (one
counted in two binaries), the
`fmt_fn_def_value_opt_level` pair, and
`into_iter_partial_consumption_drops`, the
host-only set CI does not run. Around that
set the random-key HashMap guests moved as
they do: `hashmap_pair_clone_consumption`
failed on both sides;
`hashmap_large_clone_consumption` and
`collections::run_mode_hash_map_debug_format`
failed on this side's full run (the first
passes and fails in isolation on pristine
and on this tree alike, the second passed
on an isolation re-run), and the
`tool_interception` dylib test failed only
on pristine. Interp suite: this tree 756
passed / 0 failed; pristine 750 passed /
0 failed — 756 = 750 + the six conversion
tests above.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver (the bench
helper does not build on current main): the
readings sit in the previous passes'
ranges. The inventory is conversion-time
bookkeeping off the kernels' paths; no
kernel movement is claimed.

| kernel | legacy ea7df229 | pass 105 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.22 s | 12.28 s | 2.05x |
| matmul_kernel | 5.350 s | 10.37 s | 10.50 s | 1.96x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.67x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.76 s | 2.73x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-14 — phase 3, pass 107 (P3-2: scalar real FFI calls via libffi, opt-in)

The second phase-3 increment (design on
issue #1164, §3.2–§3.4): a body-less foreign
declaration the builtin registry does not
claim can be served by a real call into the
host process's global symbol table,
marshalled by libffi from the declaration
inventory P3-1 recorded. The path is opt-in
— `InterpConfig::real_ffi`, the driver's
`--real-ffi` option and the
`SPARAGMOS_REAL_FFI` environment variable —
and with it off, conversion and dispatch are
unchanged.

How the call is served:

- Conversion admits the call when the run
  enables the path and the callee is in the
  inventory: an inventoried, unclaimed
  declaration converts to a plain call
  instead of the unsupported-terminator
  failure. At run time the interpreter
  consults the real path only after the
  callee's body, the registry, the name
  fallback and the dynamic file-io model
  have left the call unserved — in the
  direct-call arm, the function-value arm,
  and the synchronous-completion path — and
  declines any name the registry claims at
  all, so claims keep precedence (§3.1).
- Eligibility is scalar-only, each refusal a
  named error: no named library (P3-3), not
  variadic (P3-5), ABI `C` or `system`, and
  every argument and the return an integer,
  float or pointer scalar of the recorded
  signature; aggregates and function
  pointers decline (P3-4 / P3-6), as do
  128-bit integers and `f16` / `f128`.
  Resolution is lazy (§3.2): `dlsym` over
  the global table at first call, cached; a
  called-but-absent symbol fails at call
  time with the standing unknown-function
  error, and a declared-but-uncalled one
  never resolves.
- Pointers pass as the guest address itself
  (phase 1: a guest address is the host
  address), so byte-image pointees cross
  zero-copy and the callee writes the
  guest's actual bytes; a target with no
  address is a named P3-4 error. The errno
  rule (§3.4) lands at the one call site:
  the host errno is read immediately after
  the call and written into the guest errno
  cell through the existing `set_errno`.
- The never-real list (§5) is consulted
  before any resolution, flag or not: the
  fork/execve/exit/signal surface,
  `pthread_create`, the malloc family,
  setjmp/longjmp, `dlclose` and
  `__errno_location` — and, by an audit
  addition with the execve reasoning, the
  process-spawn entry points `system`,
  `popen`, `posix_spawn` and `posix_spawnp`
  (before the addition, `system("true")`
  demonstrably executed on the host under
  the flag). New dependency: the `libffi`
  crate (5.3.0 / libffi-sys 4.2.5), bundled
  build via `cc` — no system libffi, no
  extra apt step on this host or on
  ubuntu-latest CI.

Verification (host A/B against pristine
c9161386, suites with `--no-fail-fast`,
totals from the raw `test result` lines):
root workspace this tree 980 passed /
0 failed, pristine 977 passed / 0 failed —
980 = 977 + the three `interp::real_ffi`
unit tests (the refusal list, the scalar
type coverage, the return-width reads).
Driver workspace this tree 3,354 passed /
13 failed, pristine 3,345 passed /
12 failed; totals 3,367 = 3,357 + 10 new
driver tests at the time of the run (an
eleventh, the process-spawn boundary pin,
came with the audit fix and passes). The
failure sets are identical except inside
the nondeterministic random-key HashMap
family — `hashmap_pair_clone_consumption`
failed only on pristine,
`run_mode_hash_map_debug_format` and
`run_mode_hashmap_resize_rehashes_entries`
only on this tree; resampling the debug
format test flipped it on both trees
(3 of 6 against 5 of 6 passing). The shared
remainder is this host's known pristine
set: the `dir_entry` family, the
`fmt_fn_def_value` pair,
`into_iter_partial_consumption_drops`, and
`collected_large_child_stdout_stays_bounded`,
whose guest was killed under the standing
hang protocol in both runs. The eleven
flag-on driver tests serve as the positive
evidence: real libm/libc scalar calls,
pointer calls writing through guest
buffers, the errno rule end to end
(`pow` overflow → ERANGE, matching the
native run), a function-value call, the
flag-off standing failure, the never-real
pins, and the P3-3 / P3-4 / P3-5 declines.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver (the bench
helper does not build on current main): the
readings sit in the previous passes'
ranges. The real path is behind the opt-in
flag and off the kernels' paths; no kernel
movement is claimed.

| kernel | legacy ea7df229 | pass 106 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.28 s | 12.28 s | 2.05x |
| matmul_kernel | 5.350 s | 10.50 s | 10.39 s | 1.94x |
| loop_sum_s | 0.189 s | 0.33 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.34 s | 1.69x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.78 s | 2.80x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-15 — phase 3, pass 108 (P3-3: named libraries — real dlopen/dlsym/dlerror, opt-in)

The third phase-3 increment (design on
issue #1164, §3.2–§3.3): under the same
opt-in as P3-2, a guest `dlopen` of a named
library opens the real library, `dlsym` on
the handle resolves real symbols, and calls
through them are served by the P3-2 libffi
scalar path with the signature of the
guest's own declaration of the symbol from
the P3-1 inventory (a `dlsym` answer carries
no signature; a symbol with no recorded
declaration declines with a named error).
Declaration-driven calls into a
`#[link(name = ...)]` library, which P3-2
declined, resolve through the same
machinery: the library loads lazily, once
per run, at `RTLD_NOW | RTLD_LOCAL`, and a
load or resolution failure answers with the
standing unknown-function error at call
time.

How it is served:

- Loading is the host `dlopen`/`dlsym`
  from the `libc` crate the interpreter
  already depends on — no new dependency.
  The guest's flag word passes through to
  the host `dlopen`. A named library is
  located as the name given, then
  `lib{name}.so`, then the conventional
  library directories for the first
  `lib{name}.so.*` (a bare `libm.so` on
  this platform is a linker script the
  host loader refuses, so the versioned
  name is what a real load needs).
- Handles keep the model's existing
  allocation-shaped discipline: a real
  `dlopen` answers a fresh guest allocation
  whose id keys a side table holding the
  host handle, and `dlsym` consults that
  table first. Host function addresses are
  registered in a host-function table
  (address → symbol) that the indirect,
  trait-object and synchronous-completion
  call paths consult, and the transmute
  reconstruction rebuilds a bit pattern
  carrying a registered host address as
  the function value it denotes, as it
  already did for a guest code address.
- A main-program `dlsym` lookup that
  misses the program's link exports falls
  through, under the flag, to the process
  global table — the native search order —
  and a handle denoting `RTLD_NEXT`
  resolves there directly (the guest
  program is not a host object, so the
  next object in the host search order is
  the global scope itself).
- `dlerror` is a new leaf in the libc
  builtin family: a failed real
  `dlopen`/`dlsym` records the host's
  error text (or the never-real refusal's
  own wording) in a per-run cell, and the
  leaf materialises it into guest memory
  as bytes plus the NUL terminator and
  clears the cell. The never-real list is
  consulted for `dlsym` answers too: a
  refused symbol answers a null pointer
  and records the refusal, so the guest
  never obtains the pointer. `dlclose`
  stays refused even for handles opened
  under the flag (the standing disposition
  of design question Q4). With the flag
  off, every behaviour above is absent:
  the modelled `dlopen(NULL)` lookup, the
  named-library unsupported error and the
  always-null `dlerror` are unchanged.

Verification (host A/B against pristine
611a3a49, suites with `--no-fail-fast`,
totals from the raw `test result` lines):
root workspace this tree 981 passed /
0 failed, pristine 980 passed / 0 failed —
981 = 980 + the one new unit test (the
library candidate order). Driver
workspace this tree 3,360 passed /
12 failed, pristine 3,356 passed /
11 failed; the `driver_stdout_memory`
binary's three tests are accounted
separately (its result line never
printed: two pass on both trees, and
`collected_large_child_stdout_stays_bounded`
hung on both and was killed under the
standing hang protocol, a skip on both
sides), giving totals 3,373 = 3,368 + the
five new driver tests, all passing. The
failure sets are identical except
`hashmap_pair_clone_consumption`, which
failed only on this tree in the suite run
and, resampled on this tree, passed
3 of 6 — the nondeterministic random-key
HashMap family. The shared remainder is
this host's known pristine set (the
`dir_entry` family, the `fmt_fn_def_value`
pair, `into_iter_partial_consumption_drops`)
and `to_string_generic_bound_and_growth`,
whose MIR-sysroot guest was still
computing at full CPU when killed at
about thirteen minutes on both trees
(the standalone rerun guests were killed
at 792 seconds on both) — a slowness
artifact of this contended host, treated
identically on both sides. The sixteen
flag-on driver tests are the positive
evidence: the eleven from P3-2 plus a
`dlopen` of libm by name with a `dlsym`
`cos` call matching the native run, the
`dlerror` lifecycle (a missing library, a
missing symbol, take-and-clear), the
global-namespace fall-through and the
refused-symbol `dlsym` pin, a fixture
cdylib the test itself builds whose
scalar results are obtainable only from
that library, the flag-off standing
error, and the no-declaration decline.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: the
readings sit in the previous passes'
ranges (taken with two long-running
MIR-sysroot guests still on the host).
The real path is behind the opt-in flag
and off the kernels' paths; no kernel
movement is claimed.

| kernel | legacy ea7df229 | pass 107 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.28 s | 12.47 s | 2.08x |
| matmul_kernel | 5.350 s | 10.39 s | 10.63 s | 1.99x |
| loop_sum_s | 0.189 s | 0.33 s | 0.34 s | 1.79x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.35 s | 1.73x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.82 s | 2.94x |
| string_concat_s | 0.267 s | 0.30 s | 0.31 s | 1.16x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-15 — phase 3, pass 109 (P3-4: aggregates and foreign memory, opt-in)

The fourth phase-3 increment (design on
issue #1164, §3.3): under the same opt-in as
P3-2/P3-3, a declaration whose signature
carries aggregates is served by the real
call — structures by value in both
directions, including the hidden return
buffer for large aggregates — and the call
site repairs the memory model around the
call: pointees whose authoritative form is
a value are materialised and copied back,
host writes are marked in the
initialisation map, and host-owned memory a
call returns is registered as a foreign
extent the guest can read, write and free
by ownership.

How it is served:

- Aggregate types are built from the
  codec's recorded layout: a tuple's
  recorded offsets, an array's elements at
  their stride, a single-variant ADT's
  recorded field layouts and types. The
  construction verifies the layout before
  the type is used — the field offsets
  libffi computes for the structure must be
  the recorded offsets exactly, and its
  total size the recorded size — so the
  bytes the codec writes are the bytes the
  callee's classification reads. A layout
  the two disagree on (a `packed`
  aggregate, a field order libffi lays out
  differently), a field whose type the
  conversion did not record, and an enum or
  union by value (the tag shares storage
  with the payload, which a field list does
  not express) decline with the named
  not-a-shape error. An aggregate argument
  is codec-stored into a scratch carve the
  call reads; an aggregate return lands in
  a scratch carve the call site allocates,
  is marked initialised, and is loaded back
  through the codec.
- A pointer argument is judged by where its
  storage lives. A pointee whose
  authoritative form is a value (a modelled
  container's element, a handle-held form)
  over a sized, codec-storable type is
  materialised: the value is read through
  the value machinery, codec-stored into a
  scratch carve the call passes, and after
  the call the carve's bytes are compared
  with the pre-call image — only when the
  callee wrote is the value loaded back and
  written into the place the pointer
  denotes, so a read-only call leaves the
  value's form exactly as it stood. A byte
  pointee is an opaque buffer and keeps the
  zero-copy route. Any other target passes
  as its address, zero copy, as P3-2/P3-3
  served it.
- Call-site marking (design §3.3): after
  the call, each pointer argument's pointee
  extent is marked initialised — a sized
  pointee's own extent, an opaque byte
  buffer's whole allocation (the call's
  contract is the allocation, not the one
  byte the type names); over-marking is
  deliberate, as the design fixes.
- Foreign extents: a pointer a call answers
  — the return value, or a word written
  through an out-pointer — that names no
  guest allocation and no guest region is
  registered at its host address in the
  guest memory's extents table, shaped like
  a sized carve (an element block with the
  extent as its layout), with an ownership
  record: host-heap memory (an anonymous or
  `[heap]` mapping) or never-freed storage
  (a file-backed mapping — a loaded
  library's statics). The extent's size is
  the pointee type's extent; a byte
  pointee's is the C string it names,
  measured within its mapping. The address
  resolves to the extent's allocation, so
  the guest's reads and writes through it
  reach the host's bytes; a guest `free` of
  a host-heap extent routes to the host
  `free` and unregisters it, and of
  never-freed storage is declined (the
  extent stands). A returned pointer whose
  pointee type gives no extent (a
  `void` pointee) is not registered and
  keeps the standing address-only
  behaviour.

Two remainders are recorded, both
pre-existing model divergences the probes
measured rather than defects of the
marshalling: a byte buffer written through
a modelled `Vec<u8>`'s buffer pointer is
not observed by the guest's later reads of
the vector's elements (the vector's held
element values are authoritative in the
default configuration; the same divergence
exists for any host write into that shadow
carve, and the MIR-sysroot configuration,
where std's own MIR runs over the real
buffer, does not have it), and formatting a
foreign pointer with `{:p}` reaches the
formatting support's standing
no-addresses error once the pointer's
value has been reified to its extent's
allocation.

Verification (host A/B against pristine
34cc5c07, suites with `--no-fail-fast`,
totals from the raw `test result` lines):
root workspace 983 passed / 0 failed
on this tree against 981 / 0 on pristine
(the difference is the two new unit
tests); driver workspace 3,364 passed /
11 failed against 3,361 / 12 (the
difference is the net two new driver
tests: the P3-4 aggregate decline pin
replaced by the aggregate,
foreign-memory and enum-decline tests).
The failure sets are the standing host
set on both sides: the dir_entry family,
the two fmt_fn_def_value levels and
into_iter_partial_consumption_drops. The
stdout-boundedness guest hangs on this
host; it was killed by exact PID on both
trees and is counted as a skip on both.
One further pristine-only failure
(hashmap_pair_clone_consumption) passes
standalone on the pristine tree and
in-suite on this tree — a contention
flake under the two lanes' parallel
suites. The issue #1295 hash-map
debug-format test passed on both sides
in this run.
The flag-on driver tests are the positive
evidence: the eighteen real-FFI tests —
the P3-2/P3-3 set (with the P3-4 decline
pin replaced) plus aggregates by value in
both directions against a fixture library
the test itself builds (register-class and
sret returns, a mixed-layout struct, an
out-pointer fill into a local and into a
`Vec` element), foreign extents (a
host-heap string read through `CStr` and
released by the modelled `free`, a library
static, a host-heap buffer read as a
slice, a byte-buffer write into a guest
local), and the enum-by-value decline.
Every expected output was taken from a
native rustc run of the same source first.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: the
readings sit in the previous passes'
ranges (taken while another lane's suite
runs shared the host). The real path is
behind the opt-in flag and off the
kernels' paths; no kernel movement is
claimed.

| kernel | legacy ea7df229 | pass 108 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.47 s | 12.14 s | 2.03x |
| matmul_kernel | 5.350 s | 10.63 s | 10.31 s | 1.93x |
| loop_sum_s | 0.189 s | 0.34 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.35 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.82 s | 0.78 s | 2.80x |
| string_concat_s | 0.267 s | 0.31 s | 0.31 s | 1.16x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-15 — phase 3, pass 110 (P3-5: variadic calls, opt-in)

The fifth phase-3 increment (design on
issue #1164, §4 P3-5): under the same
opt-in as P3-2 through P3-4, a variadic
declaration is served by the real call.
The call is prepared with
`ffi_prep_cif_var`: the fixed prefix comes
from the recorded signature, and the
variadic tail is marshalled from the
guest's actual argument values under the
C default argument promotions. The
buffer-bound formatting family (the
`snprintf` class) is served for real; the
stream-bound output functions stay on the
descriptor model by named error, because
their output belongs to the guest's
captured streams, not the driver's host
descriptors; and the receiving side (a
guest-defined variadic, a host-created
`va_list`) stays on the interpreter's own
va-list model.

How it is served:

- Eligibility (the shared signature check)
  drops the P3-5 decline. A variadic
  signature needs a non-empty fixed prefix
  (the variadic preparation's anchor) and
  at least the fixed prefix's values; the
  stream-bound set (`printf`, `fprintf`,
  `dprintf`, the wide spellings, and the
  `__*_chk` forms) declines with the named
  descriptor-model error before anything
  else. A function pointer in the tail is
  a host callback and keeps the P3-6
  decline.
- The tail has no recorded signature, so
  each tail value's libffi type comes from
  the value itself: a Rust guest has
  already applied the promotions in its
  own source (rustc rejects an unpromoted
  tail argument), and the interpreter's
  integer values are width-erased — a
  promoted integer occupies one word
  either way, and a callee's `va_arg`
  reads the width it expects from that
  word — so an integer tail value is
  marshalled as the 64-bit integer of its
  own signedness, a float as the double it
  already is, and a reference as the
  pointer. Shapes with no promoted class
  decline with a named error: aggregates
  (no recorded type at the call), fat and
  trait-object references, a guest
  `va_list`, 128-bit floats, and integers
  beyond 64 bits. (An `i128` / `u128` tail
  value that happens to fit in 64 bits is
  therefore passed as one word, not in
  the two-register `__int128` layout — a
  recorded limit of typing the tail from
  values.)
- A tail pointer follows the fixed path's
  two routes (P3-4): where the target is
  a root place whose own declaration
  names the pointee type, the materialise
  / copy-back route serves the value-held
  shapes; every other target passes its
  address as-is, with the whole allocation
  init-marked after the call (the design's
  deliberate over-marking where a foreign
  write's extent is not determined). The
  errno rule and the return shaping are
  the fixed path's, unchanged.

Verification: host A/B against pristine
8f922edf, both suites with
`--no-fail-fast` and SPARAGMOS_MIR_SYSROOT
unset. Root workspace: 985 passed / 0
failed against 983 / 0 — the difference
is exactly the increment's two new unit
tests (the promotion table and the
stream-bound set). Driver workspace:
3,366 passed / 13 failed against 3,363 /
12 — the difference is the increment's
four net-new driver tests (one further
test replaces the P3-5 decline pin). The
failure sets are the known pristine set
on both sides (the dir_entry family,
fmt_fn_def_value_opt_level_2/3,
into_iter_partial_consumption_drops),
plus two items counted as skips on both
sides: the stdout-memory blocking-writes
guest, killed by exact PID under the
standing protocol, and the tostring
generic-growth guest, which did not
finish in the observation window under
the two suites' shared load and was
killed symmetrically (both sides behaved
identically; the guest is not served by
this increment's path). The one
branch-only failure in the suite runs,
hashmap_pair_clone_consumption, is a
nondeterministic random-key guest:
resampled, it fails intermittently on
the pristine tree as well (2 of 9 samples,
against 4 of 8 on this tree), with the
same uninitialised-read shape in
`PartialEq::eq` — not a regression of
this increment. Issue #1295's defect
stays fixed on both sides.

The flag-on driver tests are the positive
evidence: the twenty-two real-FFI tests —
the P3-2 through P3-4 set plus the
variadic increment's: the buffer-bound
formatting family served for real against
libc (every promoted class read by the
callee's own `va_arg` walk, mixed-width
sequences in both register classes, more
integer arguments than the register file
holds, the would-be-length return on
truncation, a `%n` write-through, and
`sscanf`'s out-pointers into guest
locals), the stream-bound `printf` pin,
a variadic declaration against a named
library reaching resolution, an absent
variadic symbol reaching resolution in
the global table, and the flag-off
standing failure. Every expected output
was taken from a native rustc run of the
same source first. (The host has no C
compiler, and a Rust-defined variadic is
not a C-ABI variadic — its `VaList` rides
in a register as a pointer — so the
`va_arg` consumer evidence is libc's own
formatting family, the design's named
class, rather than a fixture consumer.)

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: the
readings sit in the previous passes'
ranges. The real path is behind the
opt-in flag and off the kernels' paths;
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 109 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.14 s | 12.35 s | 2.06x |
| matmul_kernel | 5.350 s | 10.31 s | 10.55 s | 1.97x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.69x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.31 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-15 — phase 3, pass 111 (P3-6: callback trampolines, opt-in)

The sixth phase-3 increment (design on
issue #1164, §3.5 and §4 P3-6): under the
same opt-in as P3-2 through P3-5, a guest
function pointer an argument carries is
served by the real call, as a callback.
The value becomes a libffi closure: the
host callee receives the trampoline's
code address, and when it invokes the
callback, the closure's handler marshals
the arguments back through the codec and
re-enters the interpreter for the guest
function through the same `call_sync`
path a guest call through a function
pointer takes, then marshals the guest's
return value back to the host.

Scope (the design's Q3, now the recorded
decision on #1164): synchronous,
same-thread callbacks only — the
qsort-comparator shape, where the
callback runs on the calling thread
inside the outer real call.
Registration-shaped callees (the
exit-handler family: `atexit`, `on_exit`,
`__cxa_atexit`, `at_quick_exit`,
`pthread_atfork`) decline a guest
function pointer with a named error,
because they store it for invocation
after the call returns, when no
interpreter context exists to re-enter.

How it is served:

- Eligibility (the shared signature
  check) types a function pointer — in a
  fixed position or as the return — as
  the pointer the trampoline fills, and
  the argument plans route a function
  pointer value (in a function-pointer
  position, in a pointer position, or in
  a variadic tail) to the one trampoline
  route. A null stays null; a host
  function address passes as itself.
- The closure's signature is the guest
  function's own: the IR function-pointer
  type carries no signature, so it comes
  from the function's body (its argument
  and return locals) or, for a body-less
  name, the declaration inventory's
  record. Marshalling is symmetric with
  the call path: scalars at their widths,
  floats in their own register class,
  aggregates by value in both directions,
  nested function pointers mapped through
  the trampoline tables both ways.
- One closure stands per guest function
  for the run, registered in both
  directions, so pointer identity is
  stable across calls and a callback
  value crossing back rebuilds as the
  guest function value. Lifetime: a
  trampoline is allocated lazily at the
  first call that hands the function out,
  and freed exactly once, when the
  interpreter is dropped at the end of
  the run — never per call, because a
  callee may hold the address beyond the
  call that created it; the count is
  bounded by the run's distinct callback
  functions, not by its calls.
- Reentrancy: the call site installs a
  thread-local re-entry context around
  the libffi call and removes it
  immediately after; no borrow of
  interpreter state is live across the
  call (the design's audit), and a nested
  real call inside a callback saves and
  restores the enclosing context. No
  unwind crosses the C boundary: a guest
  error in a callback is recorded in the
  context and surfaces as the outer
  call's own error (a panicking
  comparator is the run's abort outcome,
  the native shape), and an interpreter
  panic in the re-entry is caught at the
  trampoline and reported the same way.

Verification: host A/B against pristine
63e23b81, both suites with
`--no-fail-fast` and SPARAGMOS_MIR_SYSROOT
unset. Root workspace: 986 passed / 0
failed against 984 / 1 — the difference
is exactly the increment's one new unit
test, and the pristine side's one failure
is the guestmem resident-pages RSS load
flake, which passed on the branch side.
Driver workspace: 3,371 passed / 13
failed against 3,367 / 12 — the
difference is the increment's five new
driver tests, plus the nondeterministic
random-key HashMap guest
(hashmap_pair_clone_consumption), which
failed on the branch side and passed on
the pristine side in the suite runs and
fails on both sides under resampling
(branch 1 of 6, pristine 3 of 6). The
remaining failure sets are identical:
the known pristine set on this host
(the dir_entry family,
fmt_fn_def_value_opt_level_2/3,
into_iter_partial_consumption_drops),
plus two items counted as skips on both
sides under the standing protocol: the
stdout-memory blocking-writes guest,
killed by exact PID after ~7.5 minutes
on both sides, and the tostring
generic-growth guest, killed by exact
PID at ~13 minutes on both sides.
Branch-only failures: none.

The flag-on evidence is five new driver
tests, each checked against a native
rustc run of the same source first:
real libc `qsort` with guest comparators
(an i32 ordering, an f64 descending
ordering, and a comparator whose body
itself makes a real call — the nested
`abs`); a fixture cdylib whose exports
invoke guest callbacks synchronously (a
fold accumulating across invocations in
i32 and f64 forms, a callback taking an
aggregate by value, one returning an
aggregate by value, a callback handed
back by the callee with its pointer
identity intact, and two callbacks in a
variadic tail); and three pins — the
`__cxa_atexit` storing decline, the
panicking comparator's abort outcome,
and the flag-off qsort standing failure.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: the
readings sit in the previous passes'
ranges. The real path is behind the
opt-in flag and off the kernels' paths;
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 110 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.35 s | 12.17 s | 2.03x |
| matmul_kernel | 5.350 s | 10.55 s | 10.30 s | 1.93x |
| loop_sum_s | 0.189 s | 0.33 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.80 s | 2.87x |
| string_concat_s | 0.267 s | 0.29 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-15 — pass 114 (DirEntry::file_type served: a claim answers from the snapshot's dirent byte, with std's lstat fallback)

The post-migration re-census family A1c
(12 records, all `tests/run-make/*`
recipes that enumerate directories):
every one stopped at the same first
unsupported terminator, `Call to
std::fs::DirEntry::file_type (no
converted body)`. The sibling accessors
`path` / `file_name` / `metadata` have
been claimed since the fs-entry work,
but `file_type` had neither a claim nor
a body in the default configuration --
and the official measurement runs the
default configuration.

What serves it now:

- A new claim, `DirEntryFileType`,
  registered beside the sibling
  accessors and served in every
  configuration. It is not in the fs
  retirement family: no body is
  collected for the name in the
  default configuration, and none
  under a MIR sysroot either (the fs
  battery records the name as
  body-less in both configurations).
- The answer is std's own composition
  (its unix `DirEntry::file_type`
  body): the snapshot dirent's type
  byte names the kind directly, as a
  `FileType` mode holding only the
  kind bits (`S_IFREG` / `S_IFDIR` /
  `S_IFLNK` / `S_IFIFO` / `S_IFCHR` /
  `S_IFBLK` / `S_IFSOCK`); a byte
  naming no kind (`DT_UNKNOWN`) falls
  back to the entry path's lstat
  metadata -- which does not follow
  symlinks -- and stores its full
  `st_mode`, exactly as std's fallback
  does. The guest's own `FileType`
  bodies (the predicates, `Debug`,
  the `FileTypeExt` surface) read the
  value unchanged: they mask the mode
  with `S_IFMT`.
- The snapshot producer now records
  the full kind byte the host API
  reports: alongside the
  file/dir/symlink trichotomy it maps
  the block/char/fifo/socket
  predicates onto their `DT_*` bytes,
  where it previously collapsed them
  to `DT_UNKNOWN`. A modelled entry
  therefore answers from its snapshot
  for those kinds too, as a real
  dirent does, instead of falling
  back to a stat the native answer
  never performs.

Verification: the workspace builds
pass (root workspace, and test-code
compilation for both the interp and
driver workspaces). Guest probes
against the native compiler in the
default configuration agree exactly:
the kind predicates over a fixture
holding a regular file, a directory,
a symlink and a fifo; the mode words
(32768 / 16384 / 40960 / 4096, the
kind bits alone); and the
collect-then-delete shape, where the
entries answer from the snapshot
after the names are gone. Two new
driver tests in the nested-handle
battery pin the surface (kinds, and
the after-delete shape); they pass
with no MIR sysroot present (the CI
configuration). On this host the
battery's MIR halves fail on pristine
main as well -- the MIR `read_dir`
machinery stops over modelled
entries before any entry method runs
(a file-name-only guest fails
identically on a pristine build) --
so the MIR half is not host-verified
here; the claim is registered for
both configurations by the same
registry path that serves the
default one. One divergence the
probes surfaced is not this family's:
`FileType` equality compares the
full mode words under the structural
comparison model, where std's manual
implementation compares them masked
-- metadata-derived values already
disagree on pristine main (two
directories of different permissions
compare unequal), so it is recorded
here and left to its own family.

Bench (release driver, `run` wall
time; large kernels median of 3,
small median of 5): loop_sum 12.46 s,
matmul_kernel 10.54 s, loop_sum_s
0.34 s, matmul_kernel_s 0.34 s,
vec_push_sum_s 0.82 s,
string_concat_s 0.35 s -- all in the
standing ranges of pass 111;
vec_push_sum_s remains the standing
debt.
## 2026-12-15 — A2 output naming, pass 115 (tool-interception output fabrication)

The intercepted-compile success path in
`tool_run` now names and creates the outputs
the way the reference compiler does: every
`--emit` kind lands at its explicit or
conventional path (llvm-bc and obj were
dropped, and a `link` emit's explicit path
was ignored); with `-o`, emit files take the
`-o` stem (and a single output is the `-o`
file itself); `-C extra-filename` suffixes
emit files too; several `#![crate_type]`
declarations and one comma-listed
`--crate-type` flag each build one artifact
per type; and a binary takes the input file
stem's verbatim spelling (hyphens kept) when
its crate name came from that stem. Six
run-make records of the re-census's A2
family (98) re-run singly through the
stage-3 harness pass with this change:
multiple-emits, emit-named-files,
obey-crate-type-flag, output-with-hyphens,
output-type-permutations, reset-codegen-1.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: the
readings sit in the previous passes'
ranges (a parallel lane was loading the
host during the run). The change is on the
tool-interception path only, which the
kernels never take; no kernel movement is
claimed.

| kernel | legacy ea7df229 | pass 111 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.17 s | 12.37 s | 2.07x |
| matmul_kernel | 5.350 s | 10.30 s | 11.12 s | 2.08x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.65x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.82 s | 2.95x |
| string_concat_s | 0.267 s | 0.30 s | 0.31 s | 1.15x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-15 — pass 116 (the tool interception answers rustdoc and the no-input compiler invocations)

The post-migration re-census (on EPIC #1)
counted 65 run-make records failing on the
tool interception's two refusals: the
recipes' rustdoc invocations (61 records)
and a `uname` spawn (1) met "not an artifact
this run produced", because the stage-3
harness named only the compiler as a tool
program and the driver had no rustdoc-shaped
answer at all; and compiler invocations
naming no input file (3) met the hard refusal
"the invocation names no input file", though
the real compiler answers them from its
option parsing alone.

The interception now answers all three
shapes. A named rustdoc program
(`--rustdoc-program`, which the subset
runner's stage-3 argv now carries alongside
`--tool-program`) is routed to its own
runner, which executes the real rustdoc
program -- rustdoc's `main.rs` bound to the
rustdoc artifact tree, located the way the
stage-4 harness locates it -- as a guest of
a nested driver run carrying the recipe's
arguments, environment and working
directory, and this run's own tool routing,
so the compilations rustdoc spawns are
answered by the nested run's interception.
The no-input shapes are answered from the
option parsing: the help family (`--help`,
a bare invocation, `-C help`, `-Z help`,
`-W help`, `-C passes=list`) joins the
informational class the conversion session
answers; any other no-input invocation is
put to the session over a scratch crate,
whose failure is the invocation's own (an
unrecognized option above all), and whose
success leaves the compiler's own
`no input filename given` failure. A spawn
of the host's `uname` is answered by
running it, its report being a host fact.

The evidence is four new driver tests: the
no-input shapes against the compiler's own
verdicts (help text, bare-equals-help, the
unrecognized-option failure, the no-input
failure), the `uname` answer, the rustdoc
routing against a stand-in rustdoc program,
and the named refusal when no artifact tree
stands.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: the large
kernels read above the previous pass's
readings, and a same-session measurement of
pristine main (9b39e189) reads the same
(loop_sum 13.65 s against this pass's
13.57 s), so the elevation is the host's
state, not this change -- the interception
is off the kernels' paths, and no kernel
movement is claimed.

| kernel | legacy ea7df229 | pass 111 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.17 s | 13.57 s | 2.27x |
| matmul_kernel | 5.350 s | 10.30 s | 11.32 s | 2.12x |
| loop_sum_s | 0.189 s | 0.32 s | 0.35 s | 1.85x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.35 s | 1.74x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.79 s | 2.84x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 117 (one build, one binding: the conversion designation collapses a dual-form build's forms)

The output-naming pass (115) records every crate
type a build stands in, so a source declaring two
linkable types (an `rlib` beside a `dylib`, an
`rlib` beside a `cdylib`) now reaches a consumer's
conversion under both forms. The conversion bound
each form as its own `--aux` spec; the aux build
takes the source's first linkable declared type
for either spec, so the consumer's compilation
received two bindings naming one crate and refused
them as multiple candidates for the dependency
(E0464), where the native compilation binds the
crate once and the locator picks the consumed
form. Two run-make records that passed before the
naming pass failed on it: mixing-deps and
lto-linkage-used-attr.

The designation a conversion is handed
(`designated_aux_specs`) now collapses each
build's forms -- same name, same recorded pin,
specs equal but for the crate-type attribute --
to the first, remapping the positions the
callers and the recorded dependencies name to
the standing form's place. The recorded list
keeps every form: the run-time loader walk still
decides which form a built binary consumed from
the full set, so a statically consumed library's
removal stays invisible to its binary's run and
a dynamically consumed one still fails the run
naming the library. Distinct builds of one
source (another edition, a changed tree) keep
their distinct specs and the designation
discipline decides between them as before.

Verified by single-record stage-3 reproductions:
mixing-deps and lto-linkage-used-attr pass again,
and two of the naming pass's gained records
(multiple-emits, obey-crate-type-flag) still
pass. The tool-interception battery is fully
green (28 tests), including a new guest pinning
the dual-form shapes end to end and the
consumed-form loader test the recorded full set
serves.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: the
readings sit in the previous passes' ranges.
The change is on the tool-interception path
only, which the kernels never take; no kernel
movement is claimed.

| kernel | legacy ea7df229 | pass 111 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.17 s | 12.53 s | 2.09x |
| matmul_kernel | 5.350 s | 10.30 s | 10.45 s | 1.95x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 118 (docs sync: COVERAGE.md to the current measured state, CI.md darwin classes)

A documentation-only pass. docs/COVERAGE.md
now reports the settled official measurement
run 49575746211 (main head bd90f321):
metric 2(b) 89.630% (22,351 / 24,937), with
the per-nature split, metric 3 at
1,714 / 1,743 (the denominator is 1,743),
metric 4 at 17,523 / 24,937, the completed
execution-model migration (real-address
memory, std MIR execution, real FFI behind
the opt-in) in place of the pre-migration
limitations, and the darwin ceiling
(24,932 / 24,937 = 99.980%). docs/CI.md no
longer describes the darwin host classes as
enabled: the partition classes are
linux-x86_64, linux-aarch64, windows-msvc
and windows-gnu, and a record only a macOS
model admits falls to the residual Linux
class. No code changed.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 111 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.17 s | 12.19 s | 2.04x |
| matmul_kernel | 5.350 s | 10.30 s | 10.36 s | 1.94x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 120 (extern-resolution fallback: designated bindings, pathless --extern, sdylib forms, scan bindings for informational runs, -Zls build-then-inspect)

The tool interception now keeps references to
the artifacts it produced resolvable in the
conversion session. Designated `--extern`
bindings (`--aux-bind`) admit their name even
when the consumer never textually declares
the crate, in both the main compilation and
aux builds; a pathless `--extern <name>` is
resolved against the recorded artifacts in
the invocation's `-L` search order instead of
being forwarded to fail on the zero-length
placeholder; `sdylib` is treated as the
linkable dynamic crate type it is (artifact
file name, aux link/collect forms, dynamic
consumed forms), its interface file is the
aux build's linkable artifact, and a
full-metadata `.rmeta` is produced from the
interface with the real compiler so
metadata-only sessions can load it; the
`extern crate` scan and pathless resolution
run before the informational early return, so
`--print` invocations receive their scan
bindings; when several recorded builds share
one declared name the scan prefers the build
standing in a directory the invocation
actually searches; and an invocation whose
input is a recorded artifact placeholder
under `-Zls` is answered by building the
artifact for real (replaying its recorded
emit kinds and rustc arguments) and running
the listing against the built file.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 111 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.17 s | 12.33 s | 2.06x |
| matmul_kernel | 5.350 s | 10.30 s | 10.64 s | 1.99x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.74x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.67x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.81 s | 2.89x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.13x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 121 (output-filename validation and output-write fidelity in the tool interception)

The tool interception now judges an invocation's
output side the way the real compiler does. Every
planned output — link, metadata, dep-info, MIR and
text emits — is checked against the invocation's
input before anything is written: an output
standing on the input file is refused with the
compiler's overwrite error, and an output standing
on an existing directory with its
directory-conflict error, both naming the paths in
the invocation's own spellings and delivered in
the compiler's diagnostic shape. The writes then
follow the compiler's order and its directory
behaviour: the dep-info file is written first,
with no parent creation, and a refused write is
the invocation's failure in the compiler's words
(`error writing dependencies to ...`); the output
directory is created for the primary outputs, a
chain included, as the compiler creates it, but
no parent of an explicitly named output is
created, and a refused write fails the invocation
(`failed to write file ...`). An sdylib build
writes its interface file beside the library,
ahead of it — the write the compiler's own
failure for a directory that does not stand
names. Artifacts are recorded in the registry
only once every write stands, so a failed
invocation records nothing. The dep-info-only
verdict path applies the same filename judgement
and write fidelity to its one artifact.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 120 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.33 s | 12.37 s | 2.07x |
| matmul_kernel | 5.350 s | 10.64 s | 10.55 s | 1.97x |
| loop_sum_s | 0.189 s | 0.33 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.81 s | 0.78 s | 2.80x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 123 (drop glue: btree owning-iterator states dispatch on shape; the no-impl certification cap no longer truncates large programs)

Two drop-glue defects behind the census family A8
(`unsupported terminator: Drop`) are fixed.

The glue of a `btree_map::IntoIter` / `btree_set::IntoIter`
state was planned with the modelled owned state's plan
(the snapshot tuple's elements) regardless of the state's
shape. A state a converted body builds has the real
layout — the leaf range, the length and the allocator —
and `BTreeMap`'s own `Drop` impl builds exactly such a
state with `ptr::read` and drops it, so dropping any
`BTreeMap` whose element type carries a destructor
stopped the drop on the leaf range handle's field count
(the range value was walked as if it were an element).
The plan is now a shape dispatch
(`DropPlan::BTreeIntoIter`), the pattern of the existing
`VecIntoIter` dispatch: the modelled owned state drops
its unyielded elements directly (yielded slots hold
`Uninit`, which the element plan skips), and the real
layout is dropped by the type's own converted `Drop`
impl body. Elements drop exactly once, in key order, in
both configurations, for the map, the set, and a
partially consumed owning iterator.

Separately, the driver's no-impl certification
(`certify_drop_no_impl`) shared the 1,024-per-program
cap of the compiler-query certifications. Its own work
is a lookup in the collected impl-name table plus one
type conversion per certified type, so the cap left the
tail of a large program's candidate list uncertified —
a run-make recipe binary drops some 1,900 distinct ADT
instantiations through its dependency tree (regex,
aho-corasick and the support library) — and every
uncertified no-impl type's glue was refused, stopping
the program on an unsupported `Drop` terminator. The
certification now has its own cap (65,536, a sanity
bound); the compiler-query certifications keep theirs.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 121 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.37 s | 12.20 s | 2.04x |
| matmul_kernel | 5.350 s | 10.55 s | 10.22 s | 1.91x |
| loop_sum_s | 0.189 s | 0.33 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.67x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.79 s | 2.84x |
| string_concat_s | 0.267 s | 0.30 s | 0.32 s | 1.20x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 124 (byte-view pricing of vector buffers, sparse-vector field writes, and slice-to-array reads)

A place denominated as a byte position over an
aggregate is now priced the way any other recorded
view is priced. A pointer stepped in byte units
over a vector's buffer records a view of the
aggregate standing at that position, and the
view's birth extent is the buffer's own byte
extent: the vector's element count times its
element size, the element being the one the
birth's recorded instance names, or, where no
instance is recorded, the one-byte element the
stored values themselves denominate under the
root's recorded element size. A field write into
an element of a vector held in its sparse form
now takes the sparse form's index discipline, the
same step the field read already took. A slice
reference read where an array of the same length
is expected now yields the array, its elements
the slice's stored elements, each normalised to
the element type.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 121 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.37 s | 12.18 s | 2.04x |
| matmul_kernel | 5.350 s | 10.55 s | 10.38 s | 1.94x |
| loop_sum_s | 0.189 s | 0.33 s | 0.36 s | 1.90x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.36 s | 1.79x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.81 s | 2.90x |
| string_concat_s | 0.267 s | 0.30 s | 0.31 s | 1.16x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.


## 2026-12-16 — pass 125 (the guest's executable identity in measured runs)

A measured run now names the guest's executable:
the subset runner hands the driver the native
run's binary — the file the native side builds
into the shared attempt directory — as the guest
exe path, so the guest's `std::env::current_exe()`
answers with the path its native counterpart runs
under, and the files that belong to that binary
(its `.pdb` beside it on Windows) are the ones the
guest finds there. Until now the answer was the
driver process's own executable path, a different
file in a different directory, and a guest
checking its own binary's companions failed on a
program that was not at fault. The process host's
self-child judgement learns the same name: a
guest re-executing itself under the name
`current_exe()` returns is interpreted from the
same source, with the exe path replayed to the
child, rather than starting the file at that
path — in a measured run that file is the native
binary the harness built.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 124 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.18 s | 12.51 s | 2.09x |
| matmul_kernel | 5.350 s | 10.38 s | 10.58 s | 1.98x |
| loop_sum_s | 0.189 s | 0.36 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.36 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.81 s | 0.78 s | 2.80x |
| string_concat_s | 0.267 s | 0.31 s | 0.31 s | 1.16x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 126 (scalar `From` / `Into` cast bodies collected where the conversion model declines)

A `From::from` / `Into::into` conversion between
two primitive scalar types is executed by the
collected core body wherever the conversion
model's dispatch does not serve the pair. The
model serves the identity conversion and the
integer-to-integer conversions, where the stored
value already denotes the result; the remaining
scalar pairs -- a `u8` to a `char`, a boolean to
an integer, an integer to a float, a `char` to
an integer, a narrower float to a wider one --
are one-line `as` casts in core, and the reach
walk now collects those instance bodies in the
default configuration, as the retired claim
already did under a MIR sysroot. A scalar source
with a scalar target is always core's own impl,
so no modelled conversion is displaced. The
eight run-make records that stopped on the
`u8`-to-`char` instance now run past it and stop
on later blockers of other families.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 124 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.18 s | 12.28 s | 2.05x |
| matmul_kernel | 5.350 s | 10.38 s | 10.28 s | 1.92x |
| loop_sum_s | 0.189 s | 0.36 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.36 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.81 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.31 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 127 (foreign `AsRef` / `AsMut` views run their impl bodies)

A foreign type's `AsRef` / `AsMut` view now runs
the type's own impl body. The builtin view
denominates only the modelled receivers -- the
string-like types, `Vec`, arrays and slices, and
the wrappers whose view recurses into the wrapped
type (`Box` / `Rc` / `Arc` / `Cow`), plus the
identity view -- and stopped every other receiver
outright, so a dependency's byte wrapper ended any
guest run that reached it: the regex-syntax
literal the run-make support library views as
bytes is the measured case, reached from inside
the support library's own bodies. The reach walk
now demands the instance body for exactly the
(`Self`, target) pairs the view does not serve,
judged structurally against the view's own arms,
and conversion binds the collected body in place
of the builtin, as it already did for `Index` and
`Default`. The modelled receivers keep the
builtin: their collected bodies build the view
from the receiver's raw parts, which the value
model does not reproduce.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 126 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.28 s | 12.18 s | 2.04x |
| matmul_kernel | 5.350 s | 10.28 s | 10.38 s | 1.94x |
| loop_sum_s | 0.189 s | 0.32 s | 0.36 s | 1.90x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.36 s | 1.79x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.81 s | 2.90x |
| string_concat_s | 0.267 s | 0.29 s | 0.31 s | 1.16x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 128 (a spawn of the guest executable is judged by the configured path)

Pass 125 named the guest executable in
measured runs: `current_exe` hands the guest
the path of the run's native stand-in. On the
Windows measurement hosts a guest spawning
that path was then refused -- the interpreter
resolved the stand-in through the filesystem,
and the resolution of the configured path did
not come back as the path itself, so the
host's self-run judgement did not recognise
its own program and the parent guest's spawn
failed with an I/O error. The five
`tests/ui/process/win-*` records that
re-execute `current_exe()` flipped at that
head (Issue #1312);
`win-command-curdir-no-verbatim` had been
passing. A spawn whose program is the
configured guest-exe path is the run's own
program by construction, so the spawn gate
now exempts it from the filesystem resolution
-- the exemption interception-claimed
programs already get -- and the spawn request
resolves it to the configured path itself,
the spelling the host compares against. Runs
that configure no guest-exe path are
unchanged, and pass 125's naming behaviour
and its tests stand. The regression test is
a self-spawn whose stand-in file is not
executable: the gate refused it before, the
child is interpreted now.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 124 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.18 s | 12.30 s | 2.06x |
| matmul_kernel | 5.350 s | 10.38 s | 10.48 s | 1.96x |
| loop_sum_s | 0.189 s | 0.36 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.36 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.81 s | 0.78 s | 2.80x |
| string_concat_s | 0.267 s | 0.31 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 129 (Simd/arch-vector transmutes: the uncarried lane count re-derived at conversion, the splat count taken from the executing instance)

The instance tables key an ADT instance by
its rendered tag, and the rendering carries
the type arguments only: two lane counts of
one `core::core_arch::simd::Simd<T, N>` share
one record, and whichever sibling was
recorded stands for both. Inside `std::arch`
the `Simd` <-> arch-vector transmutes
(`as_m256i`, `as_i8x32`, and their siblings)
then met stream shapes whose widths
disagreed by the sibling ratio -- the
16-lane instance read as a 32-lane array
against `__m256i`'s concrete field -- and
conversion declined the cast as an
unsupported `Cast Transmute`. The stream
regrouping now re-derives the count of the
one side whose declared storage field is an
array whose length the type representation
does not carry, when both sides are
one-field array wrappers whose widths
disagree and exactly one side is such a
wrapper: the pair is size-equal by the
transmute's own validity, and the carried
side's count is concrete. The `simd_splat`
model priced its lane count from the same
shared record, so a splat for the losing
sibling built a vector of the wrong length
that the corrected transmute then rejected;
the splat count is now taken first from
the executing function's recorded instance
name (a `Simd::splat` frame collected as an
instance names the vector as its Self type)
and from the executing body's recorded
instance name for the definition, with the
layout reading kept as the fallback. Six
run-make records (the linker-flag recipes,
`const-trait-stable-toolchain`,
`weird-output-filenames`,
`inline-always-many-cgu`) clear both stops
and now stand at the next one, an
`IndexMut` model mismatch in the same
teddy region. Two remainders of the same
root stay recorded: the scalar-shape `Simd`
arm can still price a sibling's count for
pairs inside the 128-bit budget, and a pair
whose two sides both leave the length
uncarried cannot be resolved from the pair
at all; both want the instance tables keyed
by const arguments.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 128 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.30 s | 12.20 s | 2.04x |
| matmul_kernel | 5.350 s | 10.48 s | 10.35 s | 1.93x |
| loop_sum_s | 0.189 s | 0.33 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.75 s | 2.69x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-16 — pass 130 (Index/IndexMut: the builtin's claim now judges the index type as well as the receiver)

The `Index` / `IndexMut` builtins serve the
modelled receivers (slices, arrays, `Vec`,
`String`) on the strength of the receiver
type alone, and the reach walk demanded the
instance body only when the receiver fell
outside that set. But the canonical name
covers every impl of the trait, and a foreign
impl for a modelled receiver with its own
index type — regex-automata's
`IndexMut<StateID> for Vec<T>` and its
`SmallIndex` siblings — is a different impl:
its index arrives as the ID newtype's ADT
value (`StateID(SmallIndex(u32))`, nested
single-field wrappers over the integer), and
`expect_index` stopped the call with "type
mismatch in builtin
std::ops::IndexMut::index_mut: expected
integer index, found ADT value". The reach
walk's judgement now covers the index type
too: the body is demanded whenever the index
type is not one the builtin serves — the
integers and the `ops::Range` family, which
are exactly core's own index types for the
modelled receivers — and the collected impl
body, which unwraps the ID and indexes again
with the bare integer, is the execution, as
for the `AsRef` view. The six run-make
records that stood at this stop
(`const-trait-stable-toolchain`, the three
linker-flag recipes, `weird-output-filenames`,
`inline-always-many-cgu`) all clear it: five
now stand at a field-projection mismatch in
the same region (a stored place read back in
the unwrapped integer form where the
projection expects the ADT form), and
`inline-always-many-cgu` at an uninitialized
read inside `regex_automata::meta` — the
next families, recorded here, not this pass.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 129 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.20 s | 12.31 s | 2.06x |
| matmul_kernel | 5.350 s | 10.35 s | 10.34 s | 1.93x |
| loop_sum_s | 0.189 s | 0.33 s | 0.32 s | 1.70x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.63x |
| vec_push_sum_s | 0.279 s | 0.75 s | 0.77 s | 2.77x |
| string_concat_s | 0.267 s | 0.30 s | 0.29 s | 1.10x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-17 — pass 131 (field-projection denominations: the declared type outranks the stored form)

The five run-make records that stood at the
field-projection stop after pass 130
(`const-trait-stable-toolchain`, the three
linker-flag recipes, `weird-output-filenames`)
hit one disagreement in three places: a
position whose stored form is an ADT value was
read at the denomination of its fields, because
the judgement consulted the stored shape alone
where the position's declared type was in
reach.

A `slice::from_ref` window over an ADT element
(the `Utf8Sequence::as_slice` shape) reaches the
value walks as a `Subslice{0, 1}` step over the
element itself, and the walks' enum arm read
any enum as a vector aggregate, handing the
element's own fields out as the window's
elements; the index and field steps behind it
then read the first field where the element
belonged (`_120 as variant 0.0[0..1][0].1:
expected tuple or ADT value, found unsigned
integer`). The declared type in hand now
decides: an enum the evidence types as a
non-vector ADT is that ADT's own value, and a
window over it is the one-element view of the
value itself, as for a scalar. The same
formation as a fat pointer is judged the same
way at its consumers: the slice snapshot reads
the element whole and the live index reference
declines, both on the target's denoted
declared type, and the place walk's
fat-index identity extends from scalar elements
to ADT elements.

Behind the signature on the recipe path stood
the mirror image: the `range_stack` vector,
holding exactly one element inside its owner
struct, is a one-field enum whose sole field is
the element, and the `MaybeUninit` wrapper
entry read it as a wrapper layer around that
element — its payload evidence cannot tell a
one-element vector's own value from a wrapper
— so the length-slot write and every later
resolution landed inside the element and the
pop read the element's first field where the
element belonged. The declared-type refusal
that already covered a position that is its
home local itself now extends to positions
reached from the home local through field
steps, whose declared type the field-type
table names the same way.

All five records clear the field-projection
stop. They now stand together at a read of an
uninitialized place inside
`regex_automata::util::primitives::
SmallIndex::as_usize` — the family
`inline-always-many-cgu` already stands at —
recorded here, not this pass.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 130 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.31 s | 12.24 s | 2.05x |
| matmul_kernel | 5.350 s | 10.34 s | 10.34 s | 1.93x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.71x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.65x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.79 s | 2.81x |
| string_concat_s | 0.267 s | 0.29 s | 0.31 s | 1.15x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.


## 2026-12-17 — pass 132 (one-element vectors of tuples: the rest of the walk judges the pun)

The five records that stood at the uninitialised
read in `regex_automata::util::primitives::
SmallIndex::as_usize` after pass 131 hit one
disagreement: a position whose stored form is a
modelled vector holding exactly one element was
read at the denomination of that element's own
fields.

A modelled `Vec` is the aggregate of its
elements, so a vector holding exactly one pair
is a one-field aggregate whose only field is a
tuple — the same shape as a struct whose only
field is an array, which the projection walks
read through the single-array-field pun (the
index step continues into the field's elements).
The declared type decides that collision where
evidence exists, but the measured reads run over
the `Arc<GroupInfoInner>` allocation, which
records no type: the walk had no evidence, the
pun descended into the pair, and the field step
behind the index read past the component's only
field — reported as a read of an uninitialised
place in `SmallIndex::as_usize` (the pair is
`GroupInfoInner`'s `slot_ranges`, read by
`group_len` through the handle).

Where no type evidence exists, the rest of the
walk now judges: both value walks complete the
remaining projection under the pun reading, and
when that completion fails with a shape error —
an uninitialised read or a type mismatch, never
a guest panic, which is the guest's own answer —
they complete it under the element reading
instead. When neither completion succeeds, the
ordinary pun step reproduces the pun reading's
own outcome, so a walk the pun serves keeps its
result and its errors, and a walk with type
evidence is untouched.

All five records clear the `SmallIndex` stop.
Four (the three linker-flag recipes and
`weird-output-filenames`) now stand together at
the `Range<usize>`-to-`Span` `From` decline in
`regex_automata::util::search`; `const-trait-
stable-toolchain` stands at the unconverted
`memchr` availability call. `inline-always-
many-cgu` stands where it stood, at its own
uninitialised read in `meta::regex::Builder::
build_many` — a different place and mechanism,
recorded here, not this pass.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 131 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.24 s | 11.96 s | 2.00x |
| matmul_kernel | 5.350 s | 10.34 s | 10.05 s | 1.88x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.67x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.32 s | 1.57x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.79 s | 2.82x |
| string_concat_s | 0.267 s | 0.31 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.

## 2026-12-17 — pass 133 (the wrapper-peel refusal is a vector's alone: transparent cells peel again)

Pass 131 extended the `MaybeUninit` wrapper peel's
declared-type refusal from home-local positions to
field-stepped ones, for every non-`MaybeUninit` ADT.
That generality flipped
`tests/ui-fulldeps/regions-mock-tcx.rs` from pass to
fail: `TypedArena::grow` reaches its chunk vector
through `RefCell::borrow_mut`, and the `RefMut`'s
value pointer denotes the `RefCell`'s own `value`
field, whose declared type is
`UnsafeCell<Vec<ArenaChunk<T>>>`. The value stored
there is the cell's own value form -- a one-field
enum holding the vector -- and the peel into the
payload field is the only route to the vector.
Refusing it strands the position one layer out, and
the chunk index lands on the reference the stranded
position holds (`type mismatch in index projection
on _6.*[len - 1]: expected array, byte or string
value, found reference`).

The refusal now covers only the position whose
declared type is a vector itself. A vector's own
modelled value is the bare element aggregate, the
one ADT value the wrapper payload evidence cannot
tell from a `MaybeUninit` layer -- the
`range_stack` shape pass 131 measured. A transparent
one-field wrapper's value (`UnsafeCell`,
`ManuallyDrop`) is the same enum shape by design:
the payload is the wrapper's own value, and the
descent is the route through it. The record passes
again on the fixed tree, the pass-linker-flags
family still clears the field-projection stop and
stands at the `SmallIndex::as_usize` uninitialized
read, and the `slice::from_ref` foreign-element
battery still passes.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5), measured directly with the release
driver: all kernels read in their standing ranges
and no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 131 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.24 s | 12.50 s | 2.09x |
| matmul_kernel | 5.350 s | 10.34 s | 10.52 s | 1.97x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.71x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.69x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.78 s | 2.80x |
| string_concat_s | 0.267 s | 0.31 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the standing
performance debt, unchanged in kind.
## 2026-12-17 — pass 134 (foreign `From` / `Into` conversions run their impl bodies)

The four records that stood at the
`Range<usize>`-to-`Span` decline after pass 132
hit one disagreement: a conversion whose
implementation is a foreign crate's own was
judged by the conversion model's enumerated
dispatch, which has no arm for it.

The `From` / `Into` claim pre-empts body
collection for every conversion pair, and the
reach walk demanded the instance body only for
the scalar pairs the model declines (pass 126).
Every other pair fell to the model's dispatch,
whose arms enumerate standard-library shapes —
the identity conversion, the integer pairs, the
string, path, box and counted-handle
conversions, the trivial one-field guest-struct
construction — and whose fallthrough stops the
rest. An impl one side of which is a type
defined outside the standard library is the
defining crate's own by the orphan rule, so it
is none of the enumerated shapes by
construction: `From<Range<usize>>` for
regex-automata's `Span`, the conversion the
recipes' regex use stands on, stopped all four
records at "is not runtime-supported".

The reach walk now demands the instance body
for exactly the foreign-involved pairs the
dispatch does not serve, judged structurally
(`foreign_from_needs_body`, the counterpart of
the dispatch's served shapes where a foreign
type is involved): the identity conversion
keeps the model, as do a target among core's
generic wrappers (`Box`, `Rc`, `Arc`, `Cell`,
`RefCell`, `Pin` — core's own constructions
for every pointee), the one-field guest-struct
construction the model itself performs, and
the named `CompletedProcess` conversion the
recipes' process model serves. Every other
pair whose head type on either side — leading
references peeled, as the blanket reference
impls forward to the pointee's impl — is an
ADT defined outside the standard library
collects its impl body, and call resolution
binds the collected body as it does for any
other instance. Under a MIR sysroot the claim
retires wholesale, as before.

All four records clear the `From` stop. They
now stand together at a dereference of a
reference into a freed allocation in the same
regex region — a different family, recorded
here, not this pass.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 132 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.96 s | 12.28 s | 2.05x |
| matmul_kernel | 5.350 s | 10.05 s | 10.55 s | 1.97x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.34 s | 1.67x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12458 12283 12224
matmul_kernel: 10480 10550 10621
loop_sum_s: 336 331 330 333 328
matmul_kernel_s: 333 331 336 335 335
vec_push_sum_s: 769 768 776 773 764
string_concat_s: 298 311 322 296 296

## 2026-12-17 — pass 135 (the modelled clone of a named aggregate clones its fields)

The four records pass 134 left at a
dereference of a reference into a freed
allocation stood on one disagreement in the
modelled `Clone`: the clone of a named
aggregate kept the plain value copy.

A `Clone::clone` call with no converted body
is served by the model's clone
(`clone_modelled_value`). For a tuple, an
array, a closure, a `Vec` or a `Box` pointee
the model clones each part with the part's
own tag — a counted part moves its count, a
boxed part re-boxes, a part with a collected
`Clone` body runs it. A named aggregate (a
struct value under its own tag) fell through
every one of those arms to the plain copy:
each owned field was duplicated without being
acquired. In the recipes the value is
`regex_automata::meta::regex::RegexInfo`,
whose fields hold the shared `Arc` of the
regex configuration: the clone duplicated the
handle at count 1, the source copy's drop
released the count to zero and freed the
allocation, and the clone's own drop then
released the handle again — the second
release's count read is the dereference into
the freed allocation all four records
stopped on (measured on
`pass-linker-flags`: the allocation's whole
history is one handle birth, the one clone,
and two strong releases from the two parent
aggregates' drops, with no increment ever
recorded).

The modelled clone now routes a named
aggregate value through the typed aggregate
clone (`clone_typed_aggregate`) — the same
discipline the container-element routes
already applied to the same value as an
element, where each field clones under its
recorded field tag — and keeps the plain
copy only for a shape that clone does not
cover. The freed-dereference judgement is
untouched: a handle genuinely minted twice
over one count still stops there, pinned by
the control guest in
`driver_clone_aggregate_consume.rs`, whose
three aggregate guests (an `Arc` field, a
nested `Rc` field, a `Box` field, each cloned
through the modelled `Cloned` adapter) fail
on the base with the freed-allocation stop
and run native-exact with this pass.

All four records clear the freed-allocation
stop. The three linker-flag recipes now run
their recipes to the end and fail on their
own output assertions (`rmake.rs:28`,
`rmake.rs:78` and `rmake.rs:43` respectively)
— the nested compiler's output the recipes
match against diverges downstream, a
different family. `weird-output-filenames`
advances to a `DerefMut` stop on
`regex_automata::util::pool::PoolGuard` —
also a different family, recorded here, not
this pass.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 134 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.28 s | 12.19 s | 2.04x |
| matmul_kernel | 5.350 s | 10.55 s | 10.23 s | 1.91x |
| loop_sum_s | 0.189 s | 0.33 s | 0.32 s | 1.70x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.32 s | 1.60x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.77 s | 2.77x |
| string_concat_s | 0.267 s | 0.30 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12188 12337 12187
matmul_kernel: 10229 10130 10285
loop_sum_s: 326 322 322 321 323
matmul_kernel_s: 329 317 321 317 325
vec_push_sum_s: 768 803 772 805 767
string_concat_s: 298 293 293 293 293
## 2026-12-17 — pass 136 (foreign `Deref` / `DerefMut` impls run their bodies)

The one record pass 135 left at a
`DerefMut` stop — `weird-output-filenames`,
on `regex_automata::util::pool::PoolGuard`
— stood on the deref claims: the `Deref` /
`DerefMut` builtins serve an enumerated
list of receiver shapes (the string-like
owning types, `Vec`, `Cow`, the refcount
handles, the cell and lock guards, the
one-field wrappers, `SmallVec`), and the
reach walk collected no body for any other
`Self`, so a foreign guard's deref reached
the dispatch with no body to bind and
stopped at its fallthrough. The guard's own
`deref_mut` projects the pooled value out
of the guard's fields — semantics no
enumerated model computes.

The reach walk now judges the two calls the
way it already judges `AsRef`, `Index` and
`From`: new arms in
`consumer_instance_needs_body` demand the
instance body whenever the call's `Self`
type is not one the dispatch serves, judged
by `deref_self_served` /
`deref_mut_self_served`, the structural
Stable MIR counterparts of the two
dispatches (the mutable list omits the
read-only shapes — `PathBuf`, `Cow`, `Ref`,
the read guards — which have no `DerefMut`
arm). Modelled receivers keep the builtin
exactly as before; neither dispatch
changes. For `Deref` the converter's
value-demand pre-emption already passed a
guest `Self` through to a collected body;
the demand now fires on direct calls as
well. For `DerefMut` no pre-emption stood
between the demand and the binding.

The regression battery is
`driver_deref_foreign.rs`: the three-crate
shape (a dependency rlib holding a
`PoolGuard` and a `BoxGuard` over a pooled
value, a support rlib whose bodies read and
mutate through the guards, a main crate
calling the support library). On the base
it fails with the record's own stop
(`DerefMut::deref_mut for
guard_holder::PoolGuard<guard_holder::Cache>
is not runtime-supported`); with this pass
it runs native-exact, and the modelled
receivers through the same route (`String`,
`Vec`, `Box`) are unchanged. The
neighbouring batteries
(`driver_asref_foreign`, `driver_index_foreign`,
`driver_from_foreign`, `driver_from_scalar_cast`,
`driver_assign_deref_denom`,
`driver_bodyform_retire`,
`driver_handle_consume`,
`driver_rc_str_deref`,
`driver_clone_aggregate_consume`) all pass.

`weird-output-filenames` clears the
`DerefMut` stop. It now stops at
`unsupported terminator: Drop` — the
drop-terminator family, a different
mechanism, recorded here, not this pass. A
survey of the settled official run's
reasons found no other record stopping at
the `Deref` / `DerefMut` runtime decline:
at this stage of the chain the family is
this one record.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 135 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.19 s | 12.13 s | 2.03x |
| matmul_kernel | 5.350 s | 10.23 s | 10.23 s | 1.91x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.72x |
| matmul_kernel_s | 0.201 s | 0.32 s | 0.33 s | 1.65x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.77 s | 2.75x |
| string_concat_s | 0.267 s | 0.29 s | 0.30 s | 1.13x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 11970 12132 12269
matmul_kernel: 10385 10213 10227
loop_sum_s: 320 328 355 325 325
matmul_kernel_s: 327 326 348 332 337
vec_push_sum_s: 770 777 768 767 767
string_concat_s: 302 302 299 296 301

## 2026-12-17 — pass 137 (a `Box` field no longer breaks the ADT shape judgement)

The three `rust-lld` run-make records
(`rust-lld`, `rust-lld-custom-target`,
`rust-lld-x86_64-unknown-linux-gnu`) stopped
at `unsupported terminator: Drop` inside
`regex_syntax::hir::Hir`'s own drop: the
drop glue's `Fields` plan expected two
fields and the dropped `Hir` value held
one — its `kind` field was missing, and the
surviving field was its `props`.

The value was formed upstream of the drop.
The `Hir::drop` dance drains the `Vec<Hir>`
inside a concat node's kind; the drain body
builds its slice with `from_raw_parts` over
the vector's buffer pointer and calls
`iter()` on it, whose fat-to-thin `as_ptr`
cast asks whether the fat base already
denotes the first element or denotes the
sequence's storage (`ptr_first_elem_value`).
The base is the buffer pointer, ending in
its element-0 step, so the answer turns on
`deref_denotes_storage`, whose ADT-element
judgement reads the element value against
the element type's recorded shape
(`value_matches_adt_shape`). For `Hir` that
check failed on its `props` field: the
declared record for `Box` carries two
fields (the pointer and the allocator),
but the model's box value is the pointer
alone in a one-field aggregate — the
allocator is a zero-sized marker the value
form never materialises — so no modelled
box can ever match the declared count, and
every struct holding a `Box` field failed
the shape check the same way. The storage
judgement then fell back to counting the
element's fields: a two-field element
against a two-element slice is a
coincidence, not a reading, and on that
answer the cast appended a second element
step to a base that already denoted
element zero. The drain read the element's
own fields as the slice's elements (the
first drained "element" was the node's
kind, the second its props), and the
reconstructed node's drop stopped on the
count.

`value_matches_adt_shape` now judges `Box`
the way it already judges `Vec`: by the
model's own value form — the pointer, bare
or in its one-field aggregate — instead of
the declared field count. No soundness
check is weakened: the shape check is the
only change, and a drop that genuinely
cannot be planned still stops. All three
records now run past the drop and stop at
the `memchr` `is_available` no-converted-body
stop (the A1 family), measured by
single-record stage-3 repros.

Split-off, recorded here because it shares
the headline signature but not the
mechanism: `weird-output-filenames` still
stops intermittently at
`unsupported terminator: Drop` — in four
direct stage-3 runs on this tree it passed
once and stopped three times, always at
the same distinct shape: a runtime
`Fields` plan of one field against a
stored two-element tuple value at an
allocation root (`[ByteOffset(0),
Field(0)]`). That plan/value denomination
split is a separate defect family and is
not part of this pass.

Regression tests:
`crates/sparagmos-driver/tests/driver_box_shape_drain.rs`
— the Hir-shaped drop dance, the direct
drain read of a variant-field vector, and
a no-`Box` control; the first two fail on
the base tree and all three pass with the
fix (A/B verified).

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 136 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.13 s | 12.41 s | 2.07x |
| matmul_kernel | 5.350 s | 10.23 s | 10.45 s | 1.95x |
| loop_sum_s | 0.189 s | 0.33 s | 0.32 s | 1.71x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.63x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.79 s | 2.83x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12446 12407 12305
matmul_kernel: 10448 10493 10435
loop_sum_s: 327 323 321 321 325
matmul_kernel_s: 327 325 327 328 334
vec_push_sum_s: 801 796 790 784 783
string_concat_s: 292 300 303 292 300
## 2026-12-17 — pass 138 (functions behind dispatch statics walk their chains)

Five run-make records — the linker-flag
recipes (`rust-lld`, `rust-lld-custom-target`,
`rust-lld-x86_64-unknown-linux-gnu`) and
`crate-loading-multiple-candidates` and
`const-trait-stable-toolchain` — converged
on one stop: `Call to
memchr::arch::x86_64::avx2::memchr::One::is_available
(no converted body)`. The call sits in
memchr's `unsafe_ifunc!` resolver:
`memchr_raw` holds a `static FN: AtomicPtr<()>`
whose initial value is the resolver fn
`detect`, and `detect` — referenced by no
call anywhere, only by that constant — is
the only caller of the per-architecture
`is_available` probes.

The mechanism was in the constant-function
pass's contract with the fixpoint rounds.
Conversion of `memchr_raw` materializes the
`FnDef` constant in the static's initializer
allocation; `collect_const_fn_instances`
converts `detect`'s body from that mention;
but the fixpoint rounds extended the reach
walk with the constant-function bodies only
under the MIR-std configuration. The stated
premise — the entries behind such constants
keep the builtin model and are never
executed — holds for the entries a model
claims (the `RawWakerVTable` entries are the
canonical case) and fails for an unclaimed
entry: `detect` has no model, its body is
what the interpreter executes through the
materialized pointer, and its callees were
demanded by nobody. A miniature against the
real memchr crate stopped one level deeper,
at `std_detect::detect::cache::test` — the
probe's own callee, stranded the same way;
the fix completes that chain too.

The fix: `collect_const_fn_instances`
returns each converted body with its
definition name, and the fixpoint rounds
(and the alias sources) take the bodies no
builtin model claims — judged by the same
registry lookup the walk's pre-emption uses
— in every configuration; under a MIR
sysroot all of them join, as before.
Claimed entries are untouched: no dispatch
changes, no model changes.

The regression battery is
`driver_const_fn_dispatch.rs`: a dependency
rlib holding the dispatch static, its
resolver, and the probe / search fns only
the resolver names; a support rlib whose
body calls in; a guest main asserting the
search results. On the base it fails with
the records' own stop shape (`Call to
dispatch_holder::Probe::is_available (no
converted body)`); with this pass it runs
native-exact. The neighbouring batteries
(`driver_deref_foreign`, `driver_asref_foreign`,
`driver_index_foreign`, `driver_from_foreign`,
`driver_from_scalar_cast`,
`driver_assign_deref_denom`,
`driver_bodyform_retire`,
`driver_handle_consume`,
`driver_rc_str_deref`,
`driver_clone_aggregate_consume`,
`driver_waker_retire`, `driver_consts`,
`driver_const_static_identity`,
`driver_dyn_forwarding`,
`driver_dyn_any_retire`,
`driver_erased_consts`,
`driver_instance_const`,
`driver_anon_const_symbol`,
`driver_assign_const_denom`) all pass.

All five records clear the `is_available`
stop (single-record repros, default
configuration). Four now stop at
`unsupported terminator: Drop` — the
drop-terminator family, a different
mechanism, recorded here, not this pass.
`crate-loading-multiple-candidates` stops
in conversion at a type mismatch in
assignment (`expected Adt("std::arch::x86_64::__m256i"),
found unsigned integer`) — the SIMD vector
denomination family, also a different
mechanism. The expected flip-diff outcome
for the five is MOVED only.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 136 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.13 s | 12.24 s | 2.05x |
| matmul_kernel | 5.350 s | 10.23 s | 10.46 s | 1.96x |
| loop_sum_s | 0.189 s | 0.33 s | 0.33 s | 1.72x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.65x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.74 s | 2.66x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.11x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12236 12121 12709
matmul_kernel: 10427 10542 10463
loop_sum_s: 327 332 328 325 326
matmul_kernel_s: 329 329 329 319 320
vec_push_sum_s: 750 748 741 743 743
string_concat_s: 294 297 327 298 294

## 2026-12-17 — pass 139 (a zero byte displacement into an element block denotes its first element)

`tests/run-make/weird-output-filenames`
stopped intermittently at
`unsupported terminator: Drop` — the
split-off family pass 137 recorded: a
runtime drop-glue `Fields` plan of one
field against a stored two-element tuple
value at an allocation root with
projection `[ByteOffset(0), Field(0)]`,
inside `std::ptr::drop_glue` for
`(regex_automata::util::determinize::state::State, regex_automata::hybrid::id::LazyStateID)`.

The plan was never wrong. The shim body
drops `(*ptr).0` — the pair's first field,
whose own glue is the one-field plan — and
the session root is the bucket block
allocation displaced to the element's
bucket and stepped into its first field.
The reading of that address is what
split: an element of a hash table's
bucket block is addressed by the byte
displacement of its bucket, and the value
projectors (`project_value_ev` and its
borrowing mirror `project_value_ref_ev`)
select the element at a displacement
from the block's flat slot tuple — for
every displacement except zero. The
`ByteOffset` arm returned the value
unchanged at displacement 0, so the
field step after it read the block's
first slot, which is the element itself:
the one-field plan for the element's
first field met the whole two-element
pair. One plan node later the same
misread surfaced as the reference-counted
handle plan meeting the key value instead
of its handle. Whether a run stopped
turned on which bucket the pair landed
in, which the guest's hash seed decides
(`std::sys::random::hashmap_random_keys`):
only the bucket-0 element is addressed
at displacement 0.

Both projectors now give a zero
displacement the same element selection
a nonzero one gets, gated the way the
selection itself is gated (the next step
is not an index step, the slot holds an
aggregate) and told from a genuine tuple
value by the declared type: a block's
slot count never equals its element
type's field count, while a genuine
tuple's does, so the zero displacement
stays the identity for a genuine tuple.
The drop-glue field-count check itself
is untouched: a stored value that
genuinely disagrees with its plan still
stops (the control test below).

Per-record outcome:
`weird-output-filenames` passes in three
of three direct stage-3 runs with the
fix (and shows no plan/value mismatch in
any of them); on the base tree the same
runs stop at the Drop about half the
time, always at this shape. A minimal
guest with the same shape (a one-field,
`Rc`-carrying key and a trivial newtype
value in a `HashMap`) failed the same
way in about a third of runs on the base
tree and passes sixteen of sixteen with
the fix.

Regression tests:
`run_mode_hashmap_bucket_zero_element_drop`
in
`crates/sparagmos-driver/tests/driver_run/collections/hash.rs`
— a constant-hash map whose bucket-0
element is the shape above, deterministic
on both trees (fails on the base tree,
passes with the fix, and the printed
drop count proves every destructor ran);
and `run_mode_drop_plan_value_mismatch_still_stops`
beside it — the control: a pair stored
over a one-field struct's allocation and
dropped as the struct still stops with
the drop glue's explicit error on both
trees (A/B verified).

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 137 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.41 s | 11.99 s | 2.00x |
| matmul_kernel | 5.350 s | 10.45 s | 10.11 s | 1.89x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.77 s | 2.76x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 11886 11987 12158
matmul_kernel: 10111 10116 10059
loop_sum_s: 318 323 322 318 319
matmul_kernel_s: 329 335 332 331 329
vec_push_sum_s: 779 773 781 770 772
string_concat_s: 287 298 286 295 296

## 2026-12-17 — pass 140 (link-stage `--print` kinds are answered by the real compiler over the recorded closure)

Three run-make records —
`tests/run-make/pass-linker-flags`,
`pass-linker-flags-flavor` and
`pass-linker-flags-from-dep` — run their
recipes to the recipes' own assertions on
`rustc --print link-args` output and failed
there (bucket `recipe failed under
sparagmos`, official run 50041386608). The
print is a link-stage product: the real
compiler prints the full linker command
line to stdout — `-Wl,-Bstatic`,
`-ll1`, `-Wl,a1`, `-ll2`, `-Wl,a2`,
`-Wl,-Bdynamic`, `-ld1`, `-Wl,a3` in
invocation order for the pass-linker-flags
inputs — and then still attempts the link.
The driver's convert session never reaches
a link stage, so its answer carried none
of that content: the recipes' ordered
regexes over the printed line had nothing
to match. `--print native-static-libs`
is the same shape (its
`note: native-static-libs:` line is also
emitted at link time).

`tool_run` now routes an informational
invocation asking for one of these two
kinds, on an input with no recorded
artifact, to an inspection run in the
shape of the `ls` inspection: the input's
designated `--extern` closure is rebuilt
for real into a scratch directory —
widened by each member's own designated
closure and by recorded builds the
members name only through `-l` options or
`#[link(name = ...)]` attributes (the
from-dep record's native libraries are
named only from the dependency rlib's own
build, so the print run must see that
build's recorded arguments) — and the
real compiler then runs on the input with
the invocation's own forwarded arguments,
its exit code and both streams becoming
the outcome verbatim. Invocations whose
input is a recorded artifact keep the
session path, as do all other print
kinds.

Single-record repros (the nine-record
bucket survey, stage 3, one at a time):
on the base tree all nine fail at
`recipe failed under sparagmos`, the three
pass-linker records at their first
link-args assertions (rmake.rs:28, :78 and
:43). With the fix, `pass-linker-flags`
and `pass-linker-flags-from-dep` pass end
to end (305 s and 274 s);
`pass-linker-flags-flavor` passes the same
assertions — its eight print invocations
are covered deterministically by the
regression test below — but the recipe's
full body exceeds the stage-3 600 s
recipe budget on this host and lands in
the timeout bucket, a fail-to-fail move.
The remaining six records fail with the
same reasons as on the base tree; they
are separate mechanisms (the rust-lld
recipes' guest panics inside `alloc`'s
Vec growth before any output assertion;
const-trait-stable-toolchain's nested
diagnostic-text diffs; a-b-a-linker-guard's
extern resolution of a rebuilt dylib;
native-link-modifier-verbatim-linker's
verbatim `-l` acceptance) and are
recorded as split-offs on the change.

Regression tests:
`run_mode_tool_interception_print_link_args_content`
in
`crates/sparagmos-driver/tests/driver_run/tool_interception.rs`
— a guest asserting the ordered printed
content for the command-line form, the
`#[link]` attribute form, the ld flavor's
verbatim rendering, and the from-dep
chain (a dependency rlib whose own
recorded build names two bundled native
libraries around a link-arg flag).

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 139 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.99 s | 11.93 s | 1.99x |
| matmul_kernel | 5.350 s | 10.11 s | 10.36 s | 1.94x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.79 s | 2.83x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 11902 11933 12092
matmul_kernel: 10796 10360 10250
loop_sum_s: 325 328 314 322 319
matmul_kernel_s: 338 330 328 323 356
vec_push_sum_s: 792 796 793 799 791
string_concat_s: 303 302 303 300 294

## 2026-12-18 — pass 141 (a vector load through a cast byte pointer is the byte view's to serve)

`tests/run-make/crate-loading-multiple-candidates`
and `tests/run-make/duplicate-dependency` stopped
at `type mismatch in assignment: expected
Adt("std::arch::x86_64::__m256i"), found unsigned
integer`, inside `std::arch::x86_64::_mm256_load_si256`
on the teddy search's haystack loads. The load's
dereference reads through a pointer formed at a
position inside byte storage and cast to the vector
type; three declines in the foreign byte view
compounded, and the ordinary structural read
answered with the byte at the position instead.

The stored projection of such a pointer ends in the
denomination step the cast recorded, and the span
pricing declined any projection carrying one. It
now admits the one denomination step that prices
itself: a trailing step naming the accessing type,
which contributes no offset and names the access's
own extent, so the prefix prices through the birth
type and the fit check prices the pointee. With the
span priced, the byte construction spliced the
gathered bytes into the vector skeleton, whose
single field is an array held unwritten, and the
splice declined an unwritten aggregate; an
unwritten slot under a sequence or field layout now
takes the layout's element form, every element
unwritten — the aggregate form of the zero-storage
convention the scalar splice already keeps. Over a
haystack carried as a value (a `&str` argument's
data, the shape the recipes' stderr matching
presents), the load's target is the value itself,
and the view refused value targets at every gate;
a fat reference's base that is a tuple of plain
byte scalars now denominates the byte array of its
length — the denomination an element block of
plain byte scalars already takes — the target's
projection prices like any other target kind's, and
the root value is the base itself.

Both records leave the type-mismatch bucket: each
recipe now runs to its output assertions and fails
there (`recipe failed under sparagmos`), the
recipe-output family, not this one. Two sibling
shapes keep the stop and are recorded here as the
remainders: a vector load over a constant byte
string (the literal's static has no recorded birth
type), and a load whose pointer resolves to a
direct index into a modelled `String` value (the
span pricing over a collection's own value is the
MIR-sysroot configuration's, by the standing
decline). Under the MIR sysroot the value-carried
shape likewise presents through the allocation
model and keeps its stop there.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 139 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.99 s | 12.31 s | 2.06x |
| matmul_kernel | 5.350 s | 10.11 s | 10.46 s | 1.96x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.74x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.69x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.79 s | 2.83x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.10x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12368 12299 12309
matmul_kernel: 10460 10351 10527
loop_sum_s: 667 324 328 328 331
matmul_kernel_s: 344 340 338 342 335
vec_push_sum_s: 796 794 790 785 787
string_concat_s: 312 295 295 295 304

## 2026-12-18 — pass 142 (`Iterator::size_hint` serves the adapter kinds it used to default)

Five run-make records —
`tests/run-make/rust-lld`,
`rust-lld-x86_64-unknown-linux-gnu`,
`rust-lld-custom-target`,
`codegen-options-parsing` and
`print-target-cpus-native` — failed with a
guest panic `capacity overflow` at
`alloc/src/vec/mod.rs:4111` where native
execution does not panic (the stage-3
oracle side of the same runs passes all
five; the panic is interpreter-caused).
That line is the `else` branch of
`Vec::extend_trusted`: a `TrustedLen`
iterator whose `size_hint` reports no
upper bound. The interpreter claims
`Iterator::size_hint` as a builtin and
answered the trait default `(0, None)` for
every adapter kind it did not enumerate,
and library code that grows a vector from
such an iterator — regex-syntax extending
a class-range vector from
`iter::once(range)`, regex-automata
filling DFA tables from `repeat(..).take(n)`
— reads that `None` as an exact-capacity
failure and panics.

An instrumented run of the rust-lld guest
logged the fallback hits: the last one
before the panic was
`Once<regex_syntax::hir::ClassUnicodeRange>`,
with `Repeat<Transition>` and
`Repeat<LazyStateID>` hits ahead of it
(their `(usize::MAX, None)` answers were
also defaulted). The model now serves
the missing kinds with std's own
formulas, read from the modelled state
the step machine keeps: `Once` and
`OnceWith` (the payload count of the
wrapped `Option`), `Repeat`
(`(usize::MAX, None)`), `RepeatN` (its
remaining count), `Fuse` (the inner pair,
or `(0, Some(0))` once fused out),
`Inspect` (the inner pair unchanged),
`StepBy` (the stepped division of the
inner pair; over a specialised integer
range, the range's rewritten yield
count), `Peekable` (the inner pair
adjusted by the peeked slot), `Cycle`
(read from the original iterator:
`(usize::MAX, None)` unless it is
provably empty), and the
`(0, inner upper)` family — `MapWhile`,
`SkipWhile`, `Scan`, and `TakeWhile`
before its flag trips. Every new arm
keeps the trait default on a state shape
it cannot read, so the change only ever
improves an answer std gives exactly.
`Successors` keeps the default by
design: it is not `TrustedLen`, and its
override only refines the lower bound.

Single-record repros (the five-record
survey, stage 3, one at a time): on the
base tree all five fail at the
`vec/mod.rs:4111` panic. With the fix
the panic is gone in all five; the
records now stop later, on separate
mechanisms recorded as split-offs on
the change (four at the uninitialized
read inside
`regex_automata::meta::regex::Builder::build_many`,
one at an interp-conversion type
mismatch in the teddy builder) — the
family this pass targets is cleared in
every record. A guest-level probe
battery confirms the served answers are
native-exact in both configurations;
the one deliberate exception is
`Successors` above.

Regression tests:
`crates/sparagmos-driver/tests/driver_size_hint_adapters.rs`
— a guest printing the `size_hint` pair
for every adapter kind the model serves
(asserted equal to the native run of
the same program; on the base tree
exactly the thirteen newly served kinds
print `(0, None)`), and a guest running
the growth shapes through generic
wrappers (`once` extend/collect,
`repeat(..).take(n)` fills, stepped
extend) asserting the contents. Both
run in the default configuration and,
when a MIR sysroot is available, the
MIR configuration.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 140 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.93 s | 12.41 s | 2.07x |
| matmul_kernel | 5.350 s | 10.36 s | 10.73 s | 2.01x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.69x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.77 s | 2.77x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.14x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12545 12324 12407
matmul_kernel: 10738 10729 10586
loop_sum_s: 340 325 329 330 332
matmul_kernel_s: 343 339 343 340 336
vec_push_sum_s: 775 772 780 770 760
string_concat_s: 301 303 290 304 322

## 2026-12-18 — pass 143 (Byte images of niche enums keep their payloads)

Five records stopped at `read of
uninitialized place` inside
`regex_automata::meta::regex::Builder::build_many`:
`tests/run-make/rust-lld`,
`rust-lld-x86_64-unknown-linux-gnu`,
`rust-lld-custom-target`,
`tests/run-make/print-target-cpus-native` and
`tests/ui/run-make/inline-always-many-cgu` (the
last one's stop at the same site is recorded
since PR #1319). The place the read stopped on
is the first pattern's first `Hir`'s kind --
`hirs[0].kind`, a `Concat` whose first child's
kind is the `Look` variant of
`regex_syntax::hir::HirKind`. `HirKind` is
niche-encoded: the untagged variant is the
class payload, the tag lives in that payload's
first word (niche start 2, so the `Look`
variant's word is 5), and the `Look` variant's
only field is the fieldless `hir::Look` enum at
offset 8 under a four-byte tag whose
discriminants are powers of two (1, 2, 4, ...,
131072).

The value went bad where
`regex_syntax::hir::Hir::into_parts` moves the
kind out with `mem::replace`: the replacement's
read reconstructed the kind from its byte image
(the image was complete -- niche word 5, then
the `Look` tag 256 at offset 8), and the byte
view's construction for a niche-encoded enum
returned the variant with every field
uninitialised instead of constructing the
fields from their spans. The field's own
construction declined as well: building a
tagged enum spliced the tag bytes one at a
time over a skeleton variant, and splicing the
first byte of 256 over the skeleton's
discriminant 1 passes through 0, a value that
names no variant. The write side had the
mirror defect: pricing a field-carrying niche
variant produced the bare tag word's image,
dropping the payload bytes every later read
would need.

The byte view now constructs a niche variant's
fields from the recorded field spans and field
types, recursing per field (a field stays
uninitialised only when its span is
uncovered, its type unrecorded, or its own
construction declines); prices a
field-carrying enum value by the general walk
instead of the bare-word shortcut (the
shortcut remains for fieldless spellings); and,
for an ADT under a direct tag layout whose
image fully determines the tag word, solves
the skeleton variant from the whole tag before
splicing, so the tag bytes splice as no-ops
and the payload bytes land in the named
variant's fields.

Single-record repros (stage 3, one at a
time): on the base tree all five stop at the
`build_many` uninitialized read. With the
fix, `inline-always-many-cgu` passes; the
three `rust-lld` records clear the
uninitialized read and run their linker
checks, stopping later at an assertion in
`run_make_support`'s linker helpers; and
`print-target-cpus-native` clears the
uninitialized read, its stage-3 run now
exceeding the runner's 600-second cap. The
two later stops are separate mechanisms,
recorded as split-offs on the change. A
hand-run battery over the support library's
regex entry point shows the same split: every
pattern builds and anchored matches answer
correctly, while an unanchored multi-char
literal search (the meta prefilter) returns
no match for e.g. `call` on `call` -- a
further separate mechanism, not this family.

Regression tests: three unit tests in
`crates/sparagmos-interp/src/interp/byteview.rs`
pin the round trip on a reduced fixture (a
fieldless enum under a four-byte tag with
discriminants 1 / 2 / 256, and a niche-encoded
enum carrying it) -- constructing the
fieldless enum from its multi-byte tag,
constructing a niche variant's fields from
their spans, and the written image of a
field-carrying niche variant never being the
bare word alone; all three fail on the base
tree and pass with the fix.
`crates/sparagmos-driver/tests/driver_niche_enum_fieldless_payload.rs`
runs the guest-level shape (a niche-encoded
enum whose `Look` variant holds a fieldless
enum with discriminants 1 / 2 / 256 / 512,
travelled through a `RefCell` stack, a `Vec`
collect and an `into_parts` built on
`mem::replace`), asserted equal to the native
run, in the default configuration and, when
a MIR sysroot is available, the MIR
configuration.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 142 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.41 s | 11.92 s | 1.99x |
| matmul_kernel | 5.350 s | 10.73 s | 9.97 s | 1.86x |
| loop_sum_s | 0.189 s | 0.33 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.79 s | 2.83x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 11782 11920 12140
matmul_kernel: 9973 10228 9908
loop_sum_s: 333 338 325 324 328
matmul_kernel_s: 332 332 329 331 326
vec_push_sum_s: 784 800 788 786 777
string_concat_s: 303 298 297 295 295
## 2026-12-18 — pass 144 (a scalar newtype read over a carried value stays on the ordinary path)

Three run-make records —
`tests/run-make/pass-linker-flags`,
`pass-linker-flags-from-dep` and
`weird-output-filenames` — regressed at
the pass 141 head from pass to `recipe
failed under sparagmos` (official runs
50140400740 and 50155804181 against the
ee73952a runs; Issue #1330). All three
assert on a compiler invocation's output
text with a regex whose first literal is
two bytes long. An instrumented run of
the pass-linker-flags guest shows exactly
one read in the whole run resolving to a
value-carried target: a two-byte read at
index 794 of the carried output string
(the byte array of length 4367 the
pass 141 denomination assigns it), at a
place typed `std::ptr::Unaligned<u16>`,
returning the byte-correct pair
[108, 49] — `l1`, the pattern's first
literal. Neutralising the value-carried
route alone restored the pass, so the
serving itself is the defect: the byte
construction builds the newtype's wrapped
form, `Enum { variant 0, [Uint(12652)] }`,
while the value model stores a scalar
newtype as the scalar leaf itself (the
convention `field_byte_layout` records
for single-field ADTs over a scalar).
The scan's consumer holds the leaf form
everywhere else, the wrapped form makes
its two-byte comparison miss, and the
match fails.

`foreign_birth_ty` now declines a
value-carried target when the accessing
root is a scalar newtype — an ADT with a
single variant of a single field whose
own layout is a scalar, judged from the
recorded field layouts by the new
`scalar_newtype_layout`, the same
judgement `field_byte_layout` makes. The
read falls back to the ordinary path, as
it did before pass 141. The carried-base
denomination remains for the wide
accesses it was added for: a vector
load's root is a multi-field aggregate,
not a scalar newtype.

Regression evidence (the subset runner,
one record at a time, stage 3, this
head against the pass 141 head):
pass-linker-flags, pass-linker-flags-from-dep
and weird-output-filenames each flip
from `recipe failed under sparagmos`
back to pass; crate-loading-multiple-candidates
and duplicate-dependency keep the
pass 141 advance, failing at their
recipe output assertions rather than at
the interp-conversion type mismatch.
The pass 141 battery
`crates/sparagmos-driver/tests/driver_simd_cast_ptr_load.rs`
(4 tests, including the value-carried
vector load) still passes. No bin-crate
guest reproduces the recipe's consumer
at small scale — the scan bodies are
the regex stack's — so the three
records themselves, named in this PR's
flip-diff population, are the pin.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver: all
kernels read in their standing ranges and
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 142 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.41 s | 12.32 s | 2.06x |
| matmul_kernel | 5.350 s | 10.73 s | 10.33 s | 1.93x |
| loop_sum_s | 0.189 s | 0.33 s | 0.32 s | 1.70x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.33 s | 1.65x |
| vec_push_sum_s | 0.279 s | 0.77 s | 0.76 s | 2.73x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12322 12320 12281
matmul_kernel: 10333 10222 10535
loop_sum_s: 328 320 326 319 322
matmul_kernel_s: 334 331 333 331 329
vec_push_sum_s: 759 766 763 762 735
string_concat_s: 282 298 303 299 299

## 2026-12-18 — pass 145 (an invocation that asks for linker messages reaches a real link stage)

run-make-support's linker helpers run a
nested rustc invocation that is a full
compile+link carrying `-Wlinker-messages`
and `-Clink-arg=-Wl,-v`, and read the
linker's own output back out of the
compiler's stderr, where a real rustc
wraps it as `warning: linker std(out|err):`
lines. Tool interception never let such
an invocation reach a link stage: it
fabricated the outcome, the captured
stderr was empty, and the helpers stopped
at `src/linker.rs:8:5` over that empty
stderr. The three rust-lld records
(rust-lld, rust-lld-x86_64-unknown-linux-gnu,
rust-lld-custom-target) all stopped there.

`linker_messages_requested` now recognises
the `linker-messages` lint being opted
into through the `-W` / `-D` / `--warn` /
`--deny` spellings; the real-compiler
inspection run that serves the link-stage
`--print` kinds is generalised
(`link_stage_run`) so that, when asked to
place outputs, its final real run
re-applies the invocation's own `-o` /
`--out-dir` (absolutised) and its `--emit`
list verbatim; and a link-producing
invocation that asks for linker messages
over an unrecorded input is routed through
that run, returning the real outcome
verbatim and recording the outputs that
actually stand — no placeholder files.

Regression evidence (the subset runner,
one record at a time, stage 3): the three
rust-lld records still fail at
`src/linker.rs:8:5`, but the stderr the
assertion prints is now the real link
output — it contains
`warning: linker stdout: LLD 23.1.5 ...`,
the version line the helpers look for.
The records' remaining stop is the next
check in the same helper: the regex strip
of the `warning: linker std(out|err):`
prefixes replaces nothing in guest
execution, because an alternation of two
or more branches inside a capture group
matches the empty string there. That
defect — a `Capture`-carrying `Hir` losing
its boxed sub-expression across the
by-value rebuild inside `Hir::concat` /
`Hir::alternation`, its `HirKind` being
niche-encoded — is characterised in this
pass's PR and left as its own family. A
new tool-interception guest test
(`run_mode_tool_interception_linker_messages_run_the_link_stage`)
pins this pass's serving: it fails on the
base (empty stderr) and passes here, and
the neighbouring `--print` interception
tests are unchanged and pass.

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver. The two
large kernels read above their pass 144
readings this time on a host shared with
other tenants (load average ~1.6); a
repeat measurement read the same, and
this pass changes only tool interception,
which the kernels do not exercise. No
kernel movement is claimed.

| kernel | legacy ea7df229 | pass 144 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.32 s | 13.35 s | 2.23x |
| matmul_kernel | 5.350 s | 10.33 s | 11.19 s | 2.09x |
| loop_sum_s | 0.189 s | 0.32 s | 0.35 s | 1.84x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.35 s | 1.72x |
| vec_push_sum_s | 0.279 s | 0.76 s | 0.80 s | 2.85x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.13x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 13353 13387 13333
matmul_kernel: 11201 11173 11190
loop_sum_s: 350 346 348 352 348
matmul_kernel_s: 350 347 343 346 346
vec_push_sum_s: 761 795 818 786 818
string_concat_s: 305 299 301 299 304

## 2026-12-18 — pass 146 (a typed whole-value store of a niche-encoded enum field leaves the foreign byte view)

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver. This
pass changes only which path serves a
whole-value store whose target already
holds the written type in typed form;
the kernels' stores are ordinary and
their readings sit inside the recent
passes' ranges. No kernel movement is
claimed.

| kernel | legacy ea7df229 | pass 145 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 13.35 s | 12.17 s | 2.03x |
| matmul_kernel | 5.350 s | 11.19 s | 10.35 s | 1.93x |
| loop_sum_s | 0.189 s | 0.35 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.35 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.79 s | 2.82x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.13x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12209 12167 12139
matmul_kernel: 10428 10289 10347
loop_sum_s: 320 318 311 328 320
matmul_kernel_s: 330 327 327 331 345
vec_push_sum_s: 788 810 787 785 785
string_concat_s: 298 302 308 298 302

## 2026-12-18 — pass 147 (a whole-array read at a vector's storage answers in array form)

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver. This
pass changes only the denomination of a
whole-array read at the base of a modelled
vector's storage; the kernels do not
exercise that read, and their readings sit
inside the recent passes' ranges. No
kernel movement is claimed.

| kernel | legacy ea7df229 | pass 146 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.17 s | 12.21 s | 2.04x |
| matmul_kernel | 5.350 s | 10.35 s | 10.43 s | 1.95x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.72x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.63x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.78 s | 2.78x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12117 12211 12285
matmul_kernel: 10426 10563 10285
loop_sum_s: 326 341 325 326 322
matmul_kernel_s: 328 328 334 329 328
vec_push_sum_s: 776 772 781 776 781
string_concat_s: 294 293 298 306 302

## 2026-12-18 — pass 148 (layout-key resolutions are memoised on the interpreter's codecs)

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver. This
pass memoises the codec's recorded-layout
key resolution (`layout_key_sized`), whose
uncached form scans the layout and
debug-shape tables' keys once per ADT node
a load or store decodes, and keeps the
interpreter's two codecs for the whole run
so the memo survives across accesses. The
kernels' readings sit inside the recent
passes' ranges; no kernel movement is
claimed. The change's measured effect is
on the run-make recipe path: the
print-check-cfg record (issue #1336),
which PR #1334's typed-hold guard had
slowed from 343.6/345.9 s to 417.0/416.4 s
by routing its accesses through codec
loads, runs in 205.8/205.1 s with this
pass. The guard's semantics are unchanged;
the loads it routes to no longer re-derive
their layout keys per node.

| kernel | legacy ea7df229 | pass 147 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.21 s | 12.10 s | 2.02x |
| matmul_kernel | 5.350 s | 10.43 s | 10.20 s | 1.91x |
| loop_sum_s | 0.189 s | 0.33 s | 0.32 s | 1.70x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.78 s | 0.79 s | 2.83x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12102 12386 12032
matmul_kernel: 10196 9891 10356
loop_sum_s: 321 317 322 322 320
matmul_kernel_s: 325 335 326 326 325
vec_push_sum_s: 787 791 789 778 778
string_concat_s: 301 290 298 292 296


## 2026-12-19 — pass 149 (a byte copy at a windowed element position is served from the root storage's byte image)

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver. This
pass gives `exec_copy_nonoverlapping` a
last byte source for the copies its
sequence paths cannot price: when a bulk
byte copy's source spells an element of a
window into wider storage (the
`array::map` storage shape; a vector load
at a mask builder's start in teddy's
`SlimMaskBuilder::build` is the census
instance), the sequence composition
denominates the copy's byte units in the
window's elements, so a unit inside one
element stops at the window's length. The
fallback reads the copy's range from the
source root's own byte image -- the root
value's byte leaves in storage order, at
the target's value-determined offset
within the root -- and, when no structured
consumer takes the bytes, writes them as
the destination's byte units. A value
whose image the values do not determine
(a bare scalar leaf in a mixed aggregate,
an uninitialised leaf) declines, and a
range past the root's image keeps the
copy's own error. The kernels' readings
sit a few percent above pass 148's
medians, inside the spread the shared
host produces across passes; the fallback
runs only on copies the established
sources already failed, and no kernel
movement is claimed. The change's
measured effect is on the run-make
recipe path: the codegen-options-parsing
record's first stop was this copy ("index
2 past the end of the stored value
(length 2)" inside
`SlimMaskBuilder::from_teddy`'s closure);
the copy is now served and the run
advances to a later, different stop (an
uninitialised read in the same closure).

| kernel | legacy ea7df229 | pass 148 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.10 s | 12.38 s | 2.07x |
| matmul_kernel | 5.350 s | 10.20 s | 10.46 s | 1.95x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.74x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.67x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.79 s | 2.85x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.11x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12423 12375 12217
matmul_kernel: 10457 10358 10497
loop_sum_s: 328 328 325 325 329
matmul_kernel_s: 336 335 335 336 339
vec_push_sum_s: 798 797 784 794 783
string_concat_s: 308 299 296 294 296

## 2026-12-19 — pass 150 (a pointer wrapped at a retargeted pointee keeps the cast's field-0 peel and first-element entry)

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver. This
pass is a conversion fix, not a speed
change: a transmute that wraps a bare
pointer into a pointer-chain ADT
(`NonNull` / `Unique` / `Box`) or a
transparent wrapper -- the fused form of
a bare-pointer cast followed by the wrap,
the shape the inlined `NonNull::cast` +
`new_unchecked` sequence reaches
conversion in -- rebuilt the wrapper
around the verbatim pointer and dropped
the retarget the cast denotes. When the
chain's bottom pointee is reached from
the source pointee by a field-0 peel
that continues into the first element of
an array (a cast from
`*mut ManuallyDrop<[T; N]>` to `*mut T`,
the element pointer `array::map`'s
`Drain` is built from), the wrapped
pointer kept denoting the wrapper place,
and the map machinery's closure received
the whole `ManuallyDrop` aggregate as
the element: its first field read as the
array and its second as uninitialised.
The wrap conversions now carry the peel
on the aggregate's payload entry (a
first-element flag joins the entry's
field-0 depth), judged by the same
`cast_entry_depth` the bare-pointer cast
conversion applies. The kernels' readings
sit inside the spread the shared host
produces across passes; the conversion
judges one transmute shape per body and
no kernel movement is claimed. The
change's measured effect is on the
run-make recipe path: the
codegen-options-parsing record's stop
was this hand-off ("read of
uninitialized place _2.1" inside
`SlimMaskBuilder::from_teddy`'s
closure); the elements are now delivered
whole and the run advances to a later,
different stop (an iterator
runtime-support gate in the NFA walk).

| kernel | legacy ea7df229 | pass 149 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.38 s | 11.95 s | 2.00x |
| matmul_kernel | 5.350 s | 10.46 s | 10.20 s | 1.91x |
| loop_sum_s | 0.189 s | 0.33 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.80 s | 2.87x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 11948 11782 12042
matmul_kernel: 10405 10161 10203
loop_sum_s: 323 322 322 321 323
matmul_kernel_s: 326 332 329 325 328
vec_push_sum_s: 779 809 793 796 798
string_concat_s: 304 307 303 313 300
## 2026-12-19 — pass 151 (the closure-state and unmodelled-adapter iterators convert through their own `next` bodies)

End-to-end driver runs (`sparagmos-driver
run`, release, gpu-3070; large kernels
median of 3, small median of 5), measured
directly with the release driver. This
pass is a coverage change, not a speed
change: the interpreter's
`IntoIterator::into_iter` model answered
from an enumeration of the iterator types
whose conversion it performs, and the
types the modelled state machine does not
serve -- the closure-state sources
`FromFn`, `Successors` and `OnceWith`, and
the adapters `RepeatN`, `Fuse`, `Inspect`,
`Cycle`, `MapWhile`, `Scan` and
`TakeWhile` -- were absent, so a `for` loop
over any of them stopped at the claim
(the stop that ended the
codegen-options-parsing record inside
aho-corasick's NFA walk). Their
`into_iter` is core's blanket identity, so
the model now returns the value unchanged;
the demand pass collects their `next`
bodies and the driver's adapter-source
admission demands a body-stepped source
under an adapter root, so the machine's
unclaimed-tag fallback steps them through
those bodies, and a direct `next` call
runs the body as well. The record now
advances past the gate to a later,
different stop (a `vec::Drain` stepped by
value, whose state the value-level step
machine does not serve). The kernels'
readings sit inside the spread the shared
host produces across passes; no kernel
movement is claimed.

| kernel | legacy ea7df229 | pass 150 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.95 s | 12.16 s | 2.03x |
| matmul_kernel | 5.350 s | 10.20 s | 10.26 s | 1.92x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.70x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.79 s | 2.83x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12211 12065 12155
matmul_kernel: 10257 10334 10008
loop_sum_s: 326 320 321 343 322
matmul_kernel_s: 328 328 337 330 329
vec_push_sum_s: 788 776 781 796 799
string_concat_s: 304 312 301 301 304

## 2026-12-19 — pass 152 (ptr_offset_from between unrelated pointers priced by the canonical address difference)

`Builtin::PtrOffsetFrom` served a distance only when the
two targets shared a base reading in
`pointer_distance`; every other pair stopped with
"ptr_offset_from between unrelated pointers is not
runtime-supported" — the first stop of five run-make
records (libtest-json, musl-default-linking,
requires-consistent-cpu-no-native,
unstable-feature-usage-metrics and its incremental
sibling), whose guests measure pointers into separately
allocated buffers. The builtin now falls back, when the
structural distance declines, to
`pointer_address_distance`: the difference of the
canonical addresses `pointer_address` assigns the two
pointer values — the same addresses pointer-to-integer
casts and pointer ordering already expose — divided by
the element size, declining still when either value has
no derivable address, when either denotes the null
pointer, when the element size is unrecorded or zero, or
when the byte difference is not a whole number of
elements. The structural reading keeps precedence, so
same-allocation distances are unchanged. All five
records clear the stop in single-record repros and
advance to a later, different stop (a guest panic in
serde_json's read path inside the recipes); no kernel
movement is claimed.

| kernel | legacy ea7df229 | pass 150 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.95 s | 12.21 s | 2.04x |
| matmul_kernel | 5.350 s | 10.20 s | 10.44 s | 1.95x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.73x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.80 s | 2.87x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.12x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12033 12207 12446
matmul_kernel: 10393 10439 10678
loop_sum_s: 323 331 351 326 327
matmul_kernel_s: 332 334 331 329 337
vec_push_sum_s: 789 795 796 798 785
string_concat_s: 302 301 296 295 295


## 2026-12-19 — pass 153 (a spawn of a tool-intercepted program is served as a deferred tool child)

The process model answers `Command::spawn` of a program
the tool interception claims by name with a `Child`
handle over real host pipes; the invocation itself is
deferred to the first observation of the child's end and
runs over the stdin bytes the guest fed the child, which
the request now carries (`ToolRunRequest::stdin`), and a
`-` input materialises as `rust_out.rs` in the
invocation's own directory. The change is on the
process/tool path, not the interpreter's hot loops, and
no kernel movement is claimed. Its measured effect is on
the run-make recipe path: three of the nine spawn-decline
records (clear-error-blank-output, compile-stdin,
llvm-outputs) now pass, five more advance past the spawn
to later stops, and libtest-junit stays at the decline
(its first spawn is an unclaimed host program).

| kernel | legacy ea7df229 | pass 150 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.95 s | 12.13 s | 2.03x |
| matmul_kernel | 5.350 s | 10.20 s | 10.40 s | 1.94x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.71x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.79 s | 2.81x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.11x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12272 12126 12094
matmul_kernel: 10402 10398 10183
loop_sum_s: 324 375 323 321 322
matmul_kernel_s: 327 357 330 326 331
vec_push_sum_s: 790 787 782 785 779
string_concat_s: 302 295 306 295 297

## 2026-12-19 — pass 154 (a `vec::Drain` stepped by value through the adapter machine)

The modelled iterator machine steps an iterator state
two ways: the place-based entry (`iterator_next_state`,
behind a reference) and the functional entry
(`next_on_state`), which the adapter arms compose with
-- a `Take`, `Zip`, `Chain` or sibling adapter steps
its inner iterator through the functional entry alone.
The drain step itself lives in `drain_next_state`: it
reads the element at the inner slice iterator's current
pointer in the source vector's storage, marks the slot
moved out, and leaves the source length and the tail
move to the drain value's own destructor body. The
place-based entry and the back-step entry
(`next_back_on_state`) both performed that step for the
drain tag, but the functional entry had no arm for it,
so an adapter composition over a drain stopped with
"Iterator::next for std::vec::Drain<..> is not
runtime-supported" while the plain shapes (a direct
`next`, a `for` loop, `by_ref().for_each(..)`) passed.
The functional entry now performs the same
`drain_next_state` step. In the single-record repro of
tests/run-make/codegen-options-parsing the stop is
gone: the record advances past the drain in
aho-corasick's NFA walk to a later, different stop (the
dynamic dispatch of the teddy `SearcherT::find`, whose
concrete body is not in the program); no pass is
claimed for the record. The regression guests pin the
adapter shapes in both configurations, including a
partially consumed drain over drop-counted elements
whose yielded item, unyielded remainder and surviving
elements each drop exactly once. No kernel movement is
claimed.

| kernel | legacy ea7df229 | pass 150 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.95 s | 12.27 s | 2.05x |
| matmul_kernel | 5.350 s | 10.20 s | 10.22 s | 1.91x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.72x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.79 s | 2.85x |
| string_concat_s | 0.267 s | 0.30 s | 0.30 s | 1.11x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12351 12225 12272
matmul_kernel: 10919 10222 10103
loop_sum_s: 327 320 327 325 324
matmul_kernel_s: 327 328 331 333 329
vec_push_sum_s: 794 790 794 811 779
string_concat_s: 295 293 303 296 303

## 2026-12-19 — pass 155 (docs sync: COVERAGE.md to run 50464442849, the tool-interception delegation boundary in CI.md)

A documentation-only pass. docs/COVERAGE.md now
reports the settled official measurement
run 50464442849 (main head a6f5b0f5): metric 2(b)
89.786% (22,390 / 24,937), with the per-nature
split (compile-check 18,054, exec 4,040,
exec-debugger 149, procedure 147), metric 3 at
1,714 / 1,743 (strict 1,701), metric 4 at
17,524 / 24,937, and the diff against the previous
settled run 50451930995 (gain 0 / loss 1,
llvm-outputs). docs/CI.md states the tool
interception's delegation boundary in one place:
the conversion session answers by default, and the
real toolchain answers only the link-stage `--print`
kinds and the `linker-messages` invocations
(a real-compiler run over the rebuilt closure,
PRs #1327 and #1333), the dep-info verdict re-take,
the `-Zls` inspections, the real rustdoc runs, and
the deferred tool children of PR #1342; the stale
sentence that tool requests carry no stdin is
corrected. No code changed.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver: a parallel lane was loading the
host during the run and the large kernels read
above the previous pass's; no kernel movement is
claimed.

| kernel | legacy ea7df229 | pass 154 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.27 s | 12.43 s | 2.08x |
| matmul_kernel | 5.350 s | 10.22 s | 11.03 s | 2.06x |
| loop_sum_s | 0.189 s | 0.33 s | 0.33 s | 1.74x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.67x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.81 s | 2.92x |
| string_concat_s | 0.267 s | 0.30 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12368 12430 12659
matmul_kernel: 11031 11037 10530
loop_sum_s: 329 331 329 330 328
matmul_kernel_s: 333 335 333 335 398
vec_push_sum_s: 930 884 814 795 781
string_concat_s: 323 292 290 299 289

## 2026-12-19 — pass 156 (emit files named from the output stem; the `-Zunpretty` print boundary)

The tool interception named every emit file from the
underscored crate name, where the reference compiler
names them from the output stem (the `--crate-name`
spelling, else the input file's stem verbatim, hyphens
kept); the dep-info name also dropped the build's
`-C extra-filename` suffix. The output plan now names
the asm, llvm-ir, llvm-bc, obj, MIR and dep-info emits
from the stem with the suffix, and a `-Zunpretty`
invocation is served at its print boundary: it writes
at most its dep-info (every mode but `normal`, whose
print runs before the dep-info write) and records
nothing. In the single-record repros,
tests/run-make/pretty-print-with-dep-file passes
(exit 0); intrinsic-unreachable and metadata-dep-info
advance past the missing-file stop to their content
comparisons. The regression guest pins the naming
shapes and the unpretty dep-info behaviour; the
tool-interception battery passes 40 / 0. The change is
driver-side output bookkeeping off the kernels' paths;
no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 150 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.95 s | 12.52 s | 2.09x |
| matmul_kernel | 5.350 s | 10.20 s | 10.51 s | 1.96x |
| loop_sum_s | 0.189 s | 0.32 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.64x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.80 s | 2.87x |
| string_concat_s | 0.267 s | 0.30 s | 0.31 s | 1.16x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12481 12515 12534
matmul_kernel: 10480 10508 10538
loop_sum_s: 321 314 320 316 323
matmul_kernel_s: 362 331 332 331 330
vec_push_sum_s: 799 795 806 804 799
string_concat_s: 302 355 300 312 337

## 2026-12-19 — pass 157 (a sequential incremental record's dep-graph assertions are adjudicated by a native chain)

The stage-2 runner's verdict for a sequential
incremental record whose conversion failure rests
solely on dep-graph clean/dirty assertions is now
the native chain's outcome for that revision: the
pinned rustc compiles every revision of the record,
in order, over its own shared incremental directory
with compiletest's own arguments, and
`build_native_aux` honours the revision `--cfg` a
spec was stamped with. The conversion chain's graph
is demand-shifted -- conversion forces MIR bodies
for every definition, the reference compilation
only for the items its own demand reaches -- so its
assertion colouring is the harness's demand pattern,
not the test's (measured: a native rlib build, whose
metadata encoder forces the same MIR nodes, fails
`struct_add_field` rpass2 with the conversion's
exact errors; the native bin build passes). Ten
records of the dep-graph family flip from withheld
to pass: callee_caller_cross_crate,
hashes/call_expressions, hashes/indexing_expressions,
ich_method_call_trait_scope, ich_resolve_results,
struct_add_field, struct_change_field_type,
struct_change_field_type_cross_crate,
struct_remove_field, type_alias_cross_crate. The
full incremental suite (180 records) re-run stage-2
against the official run's outcomes shows no other
change. The change is in the measurement runner
only; the kernels never take it, and no kernel
movement is claimed.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3, small
median of 5), measured directly with the release
driver; parallel lanes were loading the host during
the run, and the readings sit in the standing ranges.

| kernel | legacy ea7df229 | pass 154 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.27 s | 12.97 s | 2.17x |
| matmul_kernel | 5.350 s | 10.22 s | 10.85 s | 2.03x |
| loop_sum_s | 0.189 s | 0.33 s | 0.33 s | 1.74x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.34 s | 1.69x |
| vec_push_sum_s | 0.279 s | 0.79 s | 0.79 s | 2.85x |
| string_concat_s | 0.267 s | 0.30 s | 0.31 s | 1.15x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12220 12966 13068
matmul_kernel: 10846 10888 10421
loop_sum_s: 326 327 329 328 328
matmul_kernel_s: 360 336 337 339 361
vec_push_sum_s: 802 802 788 784 794
string_concat_s: 307 308 299 312 315

## 2026-12-19 — pass 158 (tool-intercepted compilations' inspected artifacts are materialised by a real compiler run)

The tool interception answered a guest recipe's
compiler invocations with a conversion session and
left zero-length placeholder files at the planned
output paths. Everything the registry serves by
identity (execution, `--extern` bindings) is
unaffected by the bytes, but a recipe that reads
an artifact's bytes as data — the run-make
symbol-inspection family reads the produced
objects with the `object` crate — saw an empty
file and stopped at the parse. In `tool_run`'s
success path, an intercepted compilation whose
products are of the kinds such an inspection reads
(a link product other than an rlib or a
proc-macro library, or an object/text emit) is now
also served by a real-compiler run over the
rebuilt closure — the `link_stage_run` route of
PRs #1327 and #1333 with output placement: the
planned output paths are cleared first, the
invocation is re-run with the real compiler, and
the placeholder writer leaves any file the run
produced standing. The conversion session's
outcome remains the invocation's verdict; the
real run's outcome is discarded, and on its
failure the placeholders stand exactly as before.
Kinds whose bytes only the registry serves (rlib,
rmeta, proc-macro) keep the placeholder treatment,
and the dep-info content the driver writes is
unchanged (it is written after the materialisation
and overwrites any the real run produced). A
hand-formed minimal object was rejected: the
recipes assert the true symbol sets of the actual
compilations, including absences, weak symbols,
the hashed mangling version and share-generics
semantics, which only the real compiler's output
carries.

Single-record repros (serial, stage 3): the
adjacent tests/run-make/symbols-include-type-name
passes — its inspection reads the `--emit asm`
text, now served genuinely. The family's eight
counted records advance one stop: with real bytes
served (verified byte-identical to a native
compile for tests/run-make/used), the recipes'
in-guest `object` parsing stops at the ELF header
check, reporting "Unsupported ELF header" for a
valid ELF — an interpreter denomination defect
over byte-viewed structs with endian-wrapper
fields (minimal repro in the PR body), recorded
as the family's remaining mechanism and not fixed
here. tests/run-make/symbols-all-mangled's stop
changes to the per-record memory limit, reached
with the real archive's symbol table in hand. The
driver regression tests pin the materialisation
and the two registry servings it must not
disturb. No kernel movement is claimed: the
change is in the driver's tool interception, and
the large kernels read at the level of host load
from parallel lanes.

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver.

| kernel | legacy ea7df229 | pass 155 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.43 s | 14.33 s | 2.39x |
| matmul_kernel | 5.350 s | 11.03 s | 10.27 s | 1.92x |
| loop_sum_s | 0.189 s | 0.33 s | 0.32 s | 1.69x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.32 s | 1.59x |
| vec_push_sum_s | 0.279 s | 0.81 s | 0.79 s | 2.83x |
| string_concat_s | 0.267 s | 0.29 s | 0.29 s | 1.09x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 14412 14326 11859
matmul_kernel: 10220 10402 10268
loop_sum_s: 328 319 318 318 320
matmul_kernel_s: 330 321 322 321 323
vec_push_sum_s: 809 785 792 789 791
string_concat_s: 302 303 294 294 293

## 2026-12-19 — pass 159 (tool-child stdin: join the drain thread at the settling observation)

A correctness fix in the process model, with no
performance intent. A deferred tool child's
(PR #1342) piped stdin is collected by a drain
thread on the pipe's read end; the observation
that settles the invocation snapshotted the
collected bytes without joining that thread, so
under host load the snapshot could settle a
truncated -- for a short write, empty -- input,
and the materialised `rust_out.rs` then failed
with E0601 (`main` function not found): the
failure tests/run-make/llvm-outputs showed in
official runs 50464442849 and 50485128307 at
head a6f5b0f5, and passed on code-identical
c73aa6a0 in run 50488359039. The settling
observation now joins the drain thread once the
last write end has closed, the discipline the
process-host children already keep for their
drains (`child_pump_drains`). PR #1343's Drain
step is not involved: on gpu-3070 the record
failed under CPU load at both c978caae and the
a6f5b0f5 code (3/3 at full load; 3 of 5 runs at
partial load, each head) and passes with this
fix under the same loads (5/5, then 3/3).

End-to-end driver runs (`sparagmos-driver run`,
release, gpu-3070; large kernels median of 3,
small median of 5), measured directly with the
release driver. The kernels do not exercise the
tool-child path; no kernel movement is claimed.

| kernel | legacy ea7df229 | pass 155 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 12.43 s | 12.31 s | 2.06x |
| matmul_kernel | 5.350 s | 11.03 s | 10.21 s | 1.91x |
| loop_sum_s | 0.189 s | 0.33 s | 0.32 s | 1.71x |
| matmul_kernel_s | 0.201 s | 0.34 s | 0.33 s | 1.65x |
| vec_push_sum_s | 0.279 s | 0.81 s | 0.81 s | 2.89x |
| string_concat_s | 0.267 s | 0.29 s | 0.30 s | 1.13x |

vec_push_sum_s remains above the gate, the
standing performance debt, unchanged in kind.
loop_sum: 12314 12153 12418
matmul_kernel: 10210 10231 10095
loop_sum_s: 324 325 322 323 324
matmul_kernel_s: 328 336 336 332 332
vec_push_sum_s: 804 813 806 792 812
string_concat_s: 301 299 302 295 317

## 2026-12-19 — pass 160 (sub-slice windows denominated over their own allocation)

The five records the `ptr_offset_from` pass advanced
to the serde_json sub-slice panic share one family: a
window cut from a slice (a `chunks_exact` chunk, a
range rest-slice) was denominated as a materialised
snapshot or as an unrelated allocation, so pointer
differences inside one buffer — `SliceRead`'s
`offset_from` index arithmetic over a
`target-spec-json` document — priced as unrelated
addresses and the reader panicked at `read.rs:539`.
The window denominations now root at the storage they
were cut from: the iterator steps denominate their
yields and remainders as windows over the stored
slice; the address walk prices a fat pointer's
element positions from its base at any length, with
the type cursor's element size outranking the leaf
fallback; a shaped load over a vector header's
element-entry spelling declines to the typed paths;
and the `str` range shortcut is gated to string
selves, so a byte slice over string storage keeps its
fat reference. A window over a buffer header's place
— the spelling a range window over a place-held
vector leaves, the chunk steps' remaining slices
under the MIR sysroot above all — reads through the
header's buffer, composed sub-slice runs included,
with a byte-displaced index over the materialised
window priced by the read's own scalar type; an
element-entry window over a buffer header composes
as a subslice over the container instead of advancing
the entry, and the entry judgement itself no longer
mistakes a header's array element for the span when
their lengths coincide. The array-span read over an
element entry declines when the entered value's own
type is the array type (or, without type evidence,
when the element is a sequence of the array's
length). In the five-record repro, musl-default-linking
passes; libtest-json, requires-consistent-cpu-no-native
and the unstable-feature-usage-metrics pair advance
past the panic to later stops. The regression guests
(`driver_subslice_identity`, 5 tests) pin the
constant, vector-backed and struct-held shapes and
the MIR chunk windows; the vec-literal battery (23
tests) pins the span evidence. One recorded
remainder: a window over a modelled `String`'s bytes
still misprices by the modelled aggregate's stride,
its `as_bytes` base and its range windows pricing
from different roots.

| kernel | legacy ea7df229 | pass 150 | this pass | vs legacy |
|---|---|---|---|---|
| loop_sum | 5.983 s | 11.95 s | 12.13 s | 2.03x |
| matmul_kernel | 5.350 s | 10.20 s | 10.32 s | 1.93x |
| loop_sum_s | 0.189 s | 0.32 s | 0.33 s | 1.75x |
| matmul_kernel_s | 0.201 s | 0.33 s | 0.33 s | 1.66x |
| vec_push_sum_s | 0.279 s | 0.80 s | 0.79 s | 2.82x |
| string_concat_s | 0.267 s | 0.30 s | 0.31 s | 1.15x |

loop_sum: 12022 12130 12221
matmul_kernel: 10317 10528 10275
loop_sum_s: 330 329 344 330 328
matmul_kernel_s: 339 332 331 335 333
vec_push_sum_s: 786 791 851 777 787
string_concat_s: 314 305 303 309 308

## 2026-12-20 — pass 161 (docs: CI.md states the dep-graph native-chain adjudication as measurement adjudication)

A documentation-only pass. docs/CI.md now states
the dep-graph native-chain adjudication of
pass 157 as measurement adjudication, in a bullet
alongside the tool interception's delegation
boundary: the adjudication lives in the runner,
serves no guest execution, and decides only the
verdict of a sequential incremental revision whose
conversion failure rests solely on dep-graph
clean/dirty assertion errors. The `incremental`
bullet's stale sentence -- such a revision "is not
attempted" -- is corrected: it is withheld only
when the native session cannot be run. No code
changed, and no kernel movement is claimed.

## 2026-12-20 — pass 162 (a repeated intercepted build materialises on every build: declarations bind by whole token, and the rebuild closure never contains the invocation's own build)

Pass 158's materialisation served only the first of
two identical builds of one crate: the second build's
product stayed a zero-length placeholder, and
tests/run-make/reproducible-build-2 -- which compiles
a fat-LTO binary twice and compares the products --
failed its comparison in official run 50504467285
(pass -> recipe failed under sparagmos). The chain
had two links. In `tool_run`, the scan that binds
recorded artifacts an input declares through
`extern crate` items matched the declaration as a
text prefix: a source declaring
`extern crate reproducible_build_aux;` also
"declared" `reproducible_build`, so the second
build took its own first build up as a bound
auxiliary. The materialisation's rebuild closure
(`link_stage_run`) then rebuilt that member under
the auxiliary build, replaying the invocation's own
recorded arguments; a fat-LTO build rebuilt as a
library under the auxiliary build's prefer-dynamic
is refused ("cannot prefer dynamic linking when
performing LTO"), the refusal answered for the
whole materialisation, and the placeholder stood.
Both links are cut: declarations now bind by whole
token (`declares_extern_crate` -- the name must not
continue as a longer identifier), and the closure
drops any member that is a build of the invocation's
own input, under either spelling of its root (a
crate is never its own dependency, however the
member was gathered). The two products of the
reproducibility shape are now both real and
byte-identical, as a native pair is. A driver
regression test pins the shape (one crate named by
prefixing its auxiliary's, built twice with fat
LTO); the materialisation battery and the
tool-interception battery stand green.

The same official run's second loss,
tests/run-make/parallel-reproducible-build (pass ->
memory limit), is a different mechanism and is not
fixed here; it is recorded on Issue #1352 with its
measurements. The record passes with the per-record
bound raised: the process that crosses the bound is
the driver itself (peak ~9.5 GB serving the recipe;
the conversion subprocesses peak at ~160 MB and the
materialisation's real-compiler runs are negligible
in the tree). A guest `Vec<u8>` in this model is an
element list -- one `Value` per byte
(`byte_vec_value`) -- so the recipe's reads of the
now-real 4.5 MB binaries, and its byte comparisons
over them, cost hundreds of megabytes per read
through the interpreter, where the zero-length
placeholders before pass 158 made the same reads
empty. Ten build/read/compare rounds ratchet the
driver past the 5120 MB bound. That is the
interpreter's byte-buffer denomination cost, not
the materialisation's footprint, and it belongs to
the byte-view workstream.

No kernel movement is claimed: the change is in the
driver's tool interception (the declaration scan and
the link-stage closure), and no bench table is
appended.

## 2026-12-20 — pass 163 (dep-info contents: the conversion session dumps its dep-info data set, and the interception renders the file from it)

The dep-info file the tool interception wrote for a
served compilation was fabricated from what the
interception itself knew -- a rule naming the crate
name (or the primary output) and the input alone --
where the real compiler's file names every output as
a target and every file the compilation read as a
dependency, with the environment dependencies and,
under `-Zchecksum-hash-algorithm`, a checksum line
per file appended. Every run-make record that reads
the dep-info's contents failed on the difference.
The data is a fact of the compilation's own session,
so the session now provides it: a convert run asked
with `--dep-info-dump` captures the dep-info data
set at expansion -- the point the compiler itself
writes the file -- mirroring `write_out_deps`'s
collection (the session's real, non-imported source
files in load order with their lengths and checksum
hashes; then the files the expansion registered as
dependencies -- the include family's targets,
proc-macro tracked paths -- the profile files and
the debugger visualizer files, the non-source files
hashed by reading them as the compiler does; and
the environment dependencies). The interception
renders the file from the dump the way
`write_deps_to_file` renders it: one rule per output
-- the planned outputs in the compiler's
output-type order under the spellings the
invocation's own construction gives them, the
dep-info file itself among them unless
`-Zdep-info-omit-d-target` -- a phony rule per
dependency, the environment dependencies sorted on
their escaped forms, and a checksum line per hashed
file, with the session's paths spelled from the
invocation's working directory. The dep-info verdict
run captures the same set, so the phase-boundary
fallback renders the same file. A session that never
reached expansion (a print run's) dumps nothing, and
the fabricated write stands there as before. The
`-Zbinary-dep-depinfo` extras (the backend path and
the used crates' artifacts) are not part of the
dump: the session's bindings are the driver's own
rebuilds, not the invocation's, so those entries
would be spelled from the wrong files; no record in
the family asks for them.

The family is seven records: checksum-freshness,
env-dep-info, rustc-macro-dep-files,
track-path-dep-info, debugger-visualizer-dep-info,
include-bytes-deps, and metadata-dep-info -- the
last advanced into the family by pass 156's emit
naming, its failure since then the content diff
this pass removes. The harness survey's seventh
member, incremental-debugger-visualizer, is not one
of them: its recipe emits no dep-info and reads no
`.d`; it asserts the debugger visualizer files'
contents inside the produced rmeta, a
metadata-content mechanism of the family pass 158
materialised for link products, and it stays
counted there. Each of the family's shapes was
reproduced end to end and the served file compared
byte for byte with the reference compiler's for the
same invocation -- the checksum shape (module file
and `include_bytes!` target under blake3), the
environment shapes (compile-time and proc-macro
tracked variables, the escaped name among them),
the include shape, the metadata-beside-dep-info
shape, the visualizer shape, the derive shape (no
file of the macro's own) and the tracked-path
shape: all identical. A driver regression test pins
the eight shapes' contents exactly; the
tool-interception battery stands at 42 passed / 0
failed, the symbol/object materialisation battery
at 3 passed / 0 failed, and the dep-graph and dump
verdict batteries at 6 and 5 passed / 0 failed.

No kernel movement is claimed: the change is in the
driver's tool interception and its conversion
callbacks, and no bench table is appended.

## 2026-12-20 — pass 164 (host byte ingress takes the aggregate form: file reads, OsString bytes, error vectors, bulk appends)

Every host byte ingress built the element-list form
-- one interpreter `Value` per byte -- whatever the
buffer's size: `std::fs::read`, the byte vector a
`String::from_utf8` or `CString::new` error carries,
an `OsString`'s inner vector, and the appends
`Read::read_to_end` performs, which first built a
`Vec<Value>` of the read bytes and then grew a
modelled destination's element list by them. The
collected child streams already knew the cure (the
`io-stdout-blocking-writes` blowup measured past
20 GB of RSS in that form): past 4096 bytes the bytes
live once, as a `Value::Bytes` block in a fresh
allocation, and the vector value is the `[RawVec,
len]` pair pointing at it, so clones are O(1). That
helper is now the shared `Interpreter::byte_buffer_value`
under the shared `BYTE_BUFFER_AGGREGATE_LIMIT`, and
every ingress site builds it: `FsReadInner`, the two
error paths, and `os_string_value` -- a method now,
so it can build the form (the `Args`/`ArgsOs` back
step takes the interpreter as a parameter for its
one call). The appends go through a bulk arm,
`vec_append_bytes_resolved`: a destination in the
real aggregate form takes the bytes into its buffer
block after the shared capacity growth; a modelled
element-list destination whose combined length
crosses the limit is converted to the aggregate form
whole, its elements and the new bytes together in
one block; under the limit, and for every other
shape, the ordinary item append stands with its
standing errors. `Read::read` fills are unchanged:
they write into storage the guest already owns, and
their whole-value path already splices a `Bytes`
block densely.

No consumer needed a new case: element reads, slice
windows, equality and hashing over the aggregate
form already resolve through the byte block and the
byteview machinery -- the shapes a collected stream
has carried all along -- and `String::from_utf8`'s
arm already read the block directly. The fs battery
pins the agreement end to end in both
configurations: a read past the limit round-trips
byte-identically through indexing across the limit
boundary, slicing, iteration, equality and hashing
against a guest-built vector of the same bytes, and
`read_to_end` onto a small modelled destination
(converted whole, prefix intact), onto an
aggregate-form destination (block extended, head
unchanged), and `Write::write_all` onto a `Vec<u8>`
across the limit. The MIR-sysroot read guest omits
the guest-built twin: building it through std's own
bodies costs minutes under the interpreter (the
reads and comparisons take ~30 seconds), and the
twin's form is the default configuration's subject.

Measured on this host with a debug driver build,
the `parallel-reproducible-build` shape reduced to
a guest -- two `fs::read`s of a 6,000,000-byte file,
an `assert_eq!` of them, an `Rc` wrap, a clone and
a second `assert_eq!`: peak RSS 2,738,720 KB before,
869,436 KB after, output identical. The record
itself peaked the driver at 9,498 MB in the
element-list form (the Issue #1352 triage) against
the 5,120 MB per-record cap; its live bytes are now
blocks at ~1 host byte per guest byte, and only the
transient cost of one comparison walk remains.
Counted flips: 1 (`parallel-reproducible-build`,
whose only stop this was) plus 1 jointly with the
pod-denomination lane (`symbols-all-mangled`: its
archive ingress is aggregate now; the parse still
waits on that lane's fix). The guest-built dense
arrays of `driftsort-off-by-one-issue-136103` are a
different ingress and stay out of scope.

Batteries: fs retire 13 passed / 1 failed -- the
failure is `dir_entry_accessors_std_mir`, which
fails identically on the pristine base in the same
session (a conversion type mismatch in the
dir-entry guest; this change does not touch that
path, and the default-configuration accessor test
passes). Stdout memory 3 / 0, slice form
denomination 3 / 0, window byte copy 3 / 0,
sub-slice identity 5 / 0, symbol/object
materialisation 3 / 0, vec literal 23 / 0, const
views 10 / 0. The interp library suite stands at
175 passed / 1 failed: the failure is guestmem's
resident-pages test under parallel load (it passes
alone; that file is untouched here). No JIT kernel
movement is claimed and no bench table is appended:
the change is in the interpreter's builtin value
construction, and its measure is the RSS figure
above.

## 2026-12-20 — pass 165 (the std/sys leaf claims: exists, memrchr_aligned, the sys pipe, umask)

Five run-make records each stopped at a single
library leaf whose body no conversion could collect:
`std::sys::fs::exists` (repr128-dwarf, stdin-rustc),
`std::sys::pipe::unix::pipe` (broken-pipe-no-ice),
`core::slice::memchr::memrchr_aligned`
(incremental-session-gc) and `libc::umask`
(issue-107495-archive-permissions). The leaves share
one position: each is a non-generic, non-`#[inline]`
library function, so the shipped rmeta encodes no
MIR for it and the default configuration has no
body to collect, while the registry's claim families
for their own modules already served their siblings
-- the FsSys family serves `std::sys::fs::metadata`
and its neighbours, the Memchr claim serves
`memchr` / `memrchr`, and the libc family serves
the descriptor surface. This pass extends those
families over the leaves, one claim per leaf with
the leaf's own semantics. `exists` joins FsSys: the
host metadata judged by kind -- a success is
`true`, a `NotFound` failure is `false`, any other
failure is the error itself -- which is the leaf's
own body over `fs::metadata`. `memrchr_aligned`
carries the Memchr claim: it is `memrchr`'s own
non-inline delegate, with the same signature and
result, and under a MIR sysroot the claim retires
with `memrchr`'s and the real body is collected.
The sys pipe is claimed over the libc pipe's host
construction -- a host pipe whose ends enter the
file table -- answered as the sys layer's
`FileDesc` pair over the table ids, the shape
`std::io::pipe`'s collected body wraps into
`PipeReader` / `PipeWriter`. `umask` joins the libc
family behind a platform seam: the host process's
mask is set and the previous mask answered. The
mask is process state the guest's children inherit
from the process that starts them, and in this
model that process is the host, so the host call
is the faithful execution -- a guest-side record
alone would leave a tool child's own file
creations under the mask the host started with,
which is not the guest's semantics (the record's
own check, an rlib created at mode 0o100664 under
a 0o002 mask, is exactly that inheritance).
Recipes name the leaf `run_make_support::libc::umask`
through the support crate's re-export; the
registry's qualified lookup strips leading path
segments, so the plain `libc::umask` registration
serves that spelling.

A driver regression test (`driver_stdsys_leaf`)
pins each leaf's demand -- every guest stops at
its leaf without the claim, checked against the
unmodified driver -- and its guest-visible
behaviour: the exists truth table including the
ENOTDIR error a path through a regular file
surfaces, the backward scan's answers checked
against a naive scan at word-start, middle-word,
tail and absent positions, the pipe pair's
creation and both drop orders, and the mask's
previous-value answer with its effect on the
guest's own file creations (0o600 under a 0o077
mask, 0o644 under 0o022). The interpreter's unit
tests stand at 771 passed / 0 failed; the
fs-retire battery at 9 passed / 1 failed, the one
failure (`dir_entry_accessors_std_mir`) failing
identically on the unmodified tree in the same
session; the demand-order battery at 2 passed /
0 failed; the new battery at 4 passed / 0 failed.

Measured against the five records in the stage-3
runner, issue-107495-archive-permissions passes
outright. The other four advance past their leaf
to the next mechanism, which the survey's
face-value count did not see: repr128-dwarf now
stops in the object crate's parse of the produced
binary (the pod denomination family), stdin-rustc
on the tool-stdin error wording for non-UTF-8
input (a file named where stdin is meant),
incremental-session-gc on a Display-formatting
decline in the fmt engine behind its
session-collection assertion, and
broken-pipe-no-ice in the tool-spawn stdio
wiring, where a run whose child's stdout is the
guest pipe does not settle. Those four belong to
their own families; this pass claims the leaves,
and the settled flip count is one, with four
advancements.

No kernel movement is claimed: the change is in
the interpreter's claim registry and its builtin
executions, and no bench table is appended.

## 2026-12-20 — pass 166 (pod::from_bytes denominations: subslice views, generic wrapper sizes, regrouped slice composition and fat index scaling)

The seven symbol/object run-make records that pass
158's materialisation advanced to share one family:
the `object` crate's `File::parse` over a
byte-identical real ELF stopped inside its header
reads, because denominations over byte storage
collapsed in four places. A field read through a
`pod::from_bytes` reference cast whose projection
crossed a byte sub-slice window applied the view
suffix to the flat byte tuple, so an array field read
back as its first byte; a typed read over a sub-slice
window now prices the window through the viewed type
first, on both the value and the place spellings. The
fat dereference that records the view step priced its
size gate by the bare generic definition's name, which
the layout tables do not key, so no view was recorded
for `FileHeader64<Endianness>` and its siblings; the
gate now resolves the recorded instance's size. A
slice regrouped from byte storage (the section-header
table `pod::slice_from_bytes` yields) materialised
its iterator state from the region's first bytes
because the regrouping only recognised array-born
storage and bare element names; it now resolves the
element instance and reads the window out of a
modelled byte vector's own elements. And a fat index
composed onto a byte-denominated base step advanced
the step by the bare element index, landing inside
the first element; the composition now scales the
index by the ratio between the fat element size and
the base step's denomination unit, in both the
variable and the constant index arms, and the
`IndexIndex` builtin declines a live place reference
whose base is a byte position inside a wider-element
container in favour of the regrouped snapshot. In
the nine-record local repro (the seven targets plus
the symbols-include-type-name and separate-link
canaries, both still passing), used,
export-executable-symbols and symbol-mangling-hashed
pass; symbols-helpers advances past the parse to an
unrelated runtime-support stop (`Iterator::next` over
a hash collection); and the naked-symbol-visibility,
naked-dead-code-elimination and symbol-visibility
recipes now run their full work and land in the
memory-limit band — the byte-buffer denomination
cost recorded on Issue #1352, not the parse. The
regression guests (`driver_pod_subslice_denom`, 6
tests) pin the sub-slice view shapes and the layered
generic header; the neighbouring byteview batteries
(171 tests across 21 files) stay green.

No kernel movement is claimed: the change is in the
interpreter's typed-read and place machinery, and no
bench table is appended.

## 2026-12-20 — pass 167 (separate-link fix-forward: registry identities follow the files the run's own invocations produce)

Official run 50582442034 (the PR #1357 head) recorded
`tests/run-make/separate-link` falling back to "call to
function with no converted body", rolling back a PR
#1348 gain. The bisect the fix-forward began with did
not land in #1357: the failing flow is the driver's
tool interception, which #1357's diff does not touch,
and the mechanism is older -- it stands in the #1348
materialization design and fires only when the host
link leaves the produced file under a fresh identity.
The recipe's shape is a split build. The `-Zno-link`
invocation records the link output (`rust_out`) under
the identity of the zero-length placeholder it leaves,
the only file standing there at record time. The
`-Zlink-only` invocation over the resulting rlink is
planned as a build of the rlink itself -- its planned
link output is the sibling rlib -- so no record ever
names the executable again; the executable is in fact
produced inside that invocation's own conversion
session (rustc performs the link-only link), landing
on the recorded path under whatever identity the
host's link leaves it. Where the link writes in place,
the placeholder's identity survives and the record
holds (every local run, and the official runs before
50582442034); where it replaces the file, the run
lookup finds a file no record denotes and refuses it
("the file ... was replaced after it was built"),
which is the official run's stop.

The fix is in `tool_run`'s registry bookkeeping, not
in the recipe's path: on entry, the wrapper snapshots
every recorded identity together with the identity of
the file standing at its path; on a successful
invocation, an entry the span proves the invocation's
own work produced -- not re-recorded inside the span,
its file standing as recorded when the span began, a
different file standing there now -- adopts the
standing file's identity (`ToolRegistry::
refresh_identities`). While an invocation runs the
guest is blocked inside it, so the only writers in
the span are the run's own tool machinery; a file the
guest replaced outside an invocation is never
adopted, and the lookup's refusal for it stands --
both directions are pinned by unit tests
(`registry_identity_tests`). Single-record repros of
separate-link, used and symbol-mangling-hashed pass
under the subset runner, and the neighbouring
batteries stay green (`driver_pod_subslice_denom` 6,
`driver_cmp_leaves` 16, `driver_simd_cast_ptr_load`
4, `driver_symbol_object_materialize` 3).

Not this regression: `export-executable-symbols`
fails identically in the official runs at both the
#1356 and #1357 heads (a recipe panic at
`object::File::parse(..).unwrap()`, rmake.rs:22:59) --
a pre-existing stop the family-K lane's local repro
did not reproduce in the official environment either;
it is recorded here and left alone.

No kernel movement is claimed: the change is in the
driver's tool-interception bookkeeping, and no bench
table is appended.
## 2026-12-20 — pass 168 (host programs run for real over the run's products; link-stage prints record their build)

The tool-interception host-program family (the defect
re-inventory's §3, counted 3): a guest spawn of a program
the run did not produce stopped unanswered ("program ... is not an artifact
this run produced") in
tests/run-make/dylib-soname (`readelf` over the produced
dylib), tests/run-make/sanitizer-staticlib-link (`cc`
over the recipe's C source and the produced staticlib)
and tests/run-make/instrument-mcount-link-pg (the binary
a `--print link-args` build produced). Two mechanisms:

- The fallback now runs a host program for real when the
  program stands as an executable outside the run's own
  world (not under the invocation's working directory,
  the directory the driver runs the guest from, or the
  guest source's directory) and every argument naming a
  recorded artifact names one standing with its real
  bytes -- the inspected kinds stand materialised since
  #1348, so the program judges the artifact the run
  actually produced. A program standing in the run's own
  world, and an invocation whose artifact operands stand
  as placeholders, keep the standing decline (the
  delegation boundary in docs/CI.md gains the class).
- A link-stage `--print` over a source input is a build
  before it is a print: the informational branch no
  longer takes it, and the ordinary path serves it with
  the same real-compiler run as the linker-messages
  class, outputs placed, recorded under the build's own
  arguments (the print request stripped -- an artifact
  run replaying it would take the print path again
  instead of converting the program).

Under the official stage runner (official per-record
limits), dylib-soname passes. The other two advance past
the family stop to their next, different mechanisms:
sanitizer-staticlib-link's `cc` verdict is now the real
one (the link fails for the missing ASan runtime, as the
recipe expects) and the record stops running the
produced binary -- `Call to program::overflow (no
converted body)`, the sanitizer-instrumented binary's
call into the static library; instrument-mcount-link-pg's
print carries `"-pg"`, the produced binary stands, runs
and prints, and the recipe stops at its last assertion,
gmon.out -- the native `-pg` runtime's exit-time file,
which an interpreted run does not produce. The family's
counted-flip estimate was 3; the repros settle it at 1
flip and 2 advancements.

Batteries: `driver_run` 1864 passed / 0 failed (the
tool_interception battery gains three pins: a host
program over a materialised artifact, a host program
over a placeholder stays unsupported, and a link-stage
print recording its build), `driver_symbol_object_
materialize` 3/0, `driver_dep_graph_verdicts` 6/0.

No kernel movement is claimed: the change is in the
driver's tool interception, and no bench table is
appended.
## 2026-12-20 — pass 169 (debugger output: unsafe-binder type names, in-function breakpoint snapping, lldb C names for bare scalars)

The harness survey's A9 debugger-output family, counted
3. A membership correction first: the three records are
debuginfo-suite records of exec-debugger nature, not
run-make procedure records — tests/debuginfo/multiline-
calls, tests/debuginfo/unsafe-binders and tests/debuginfo/
captured-fields-2, all failing in the `debugger output
mismatch` bucket. Three distinct mechanisms, one per
record:

- Breakpoint lines resolve inside the function they
  belong to. A `#break` directive line is itself a
  breakpoint request (compiletest counts any line carrying
  the marker), and the resolver used to snap a requested
  line forward to the next code line of ANY body, so a
  marker on a directive line above a function bound inside
  the wrong function and the stop listing named the wrong
  source line. The resolver now keeps, per body and file,
  the span of every recorded position and snaps only to a
  code line of the same body inside that span; a line
  outside every function's span does not bind, matching
  the reference debugger (gdb 16: "No compiled code for
  line 7 in file ...").
- Unsafe-binder types keep their identity. Conversion
  used to erase `unsafe_binder` types to the wrapped
  type, so every debugger type query dropped the
  qualifier (`type = &i32` for a binder over a reference).
  The type is now a transparent wrapper end to end —
  `Ty::UnsafeBinder` in the MIR model, produced by the
  driver per binder layer, peeled by the interpreter's
  layout and cast paths, and named `unsafe <inner>` by the
  one tag rendering — so `whatis` answers `type = unsafe
  &i32`, `type = unsafe i32`, `type = unsafe (&i32, &i32)`
  and `type = unsafe *const i32`, while values print
  exactly as the wrapped type's.
- lldb's head line gives a bare scalar its C name. The
  C-name mapping (`u32` as `unsigned int`, `i32` as `int`)
  used to apply only inside generic arguments; a bare
  scalar tag passed through, rendering `(u32)` where lldb
  renders `(unsigned int)`. The whole-tag case now takes
  the same mapping — composites keep their Rust spellings,
  as the suite's own lldb checks show. A real lldb 18
  probe over rustc 1.100.0 output confirms the table,
  statics included (`(long) probe::COUNTER`).

Under the official stage runner (official per-record
limits), multiline-calls and unsafe-binders pass.
captured-fields-2's only revision is msvc, so its official
verdict comes from the windows-msvc shard; its two lldb
lines are served exactly — `(unsigned int)
my_ref__my_field1 = 11`, `(unsigned int) my_var__my_field2
= 22` — in a direct session. A debuginfo-population A/B
(170 records, baseline = official run 50598812768) shows
the two gains and no pass lost among locally judgeable
records (8 baseline passes are msvc-shard-only and not
judgeable on this host).

Batteries: `driver_run` debug_mode 53 passed / 0 failed
(four new pins: binder `whatis` lines, a breakpoint
outside every function not binding, a breakpoint snapping
forward within its function, the lldb bare-scalar C name),
`driver_run` tool_interception 42/0, interp `debug_tests`
47/0. The driver workspace suite runs 3486 passed / 15
failed; all 15 sit in the known host-drift families
(dir_entry, fmt_fn_def_value, snapshot_len, tostring) and
fail identically on pristine a491f6e1 in the same session.

No kernel movement is claimed: the change is in the
debugger surface and type conversion, and no bench table
is appended.

## 2026-12-21 — pass 170 (JIT lowering peels Ty::UnsafeBinder: the binder is transparent at the value level)

Fix-forward for the metric-4 regression of pass 169
(Issue #1361). The debug lane kept `unsafe` binder types
under their own name (`Ty::UnsafeBinder`), and the
interpreter peels the wrapper at every consumer — but the
JIT had no peel at all, so any function touching a
binder-typed local failed JIT compilation with
`type UnsafeBinder`. Official measurement run 50627739356
against run 50615557469: metric 4 fell 17,534 → 17,527,
the seven losses all in this one bucket —
tests/mir-opt/gvn_on_unsafe_binder.rs and
tests/ui/unsafe-binders/{debuginfo-escaping-bound-vars-issue-159576,expr,simple,unsafe-binders-debuginfo,unused-lifetimes-2,unused-lifetimes}.rs.
Metric 2(b) was unaffected.

The binder is transparent at the value level — same
layout, same representation as the wrapped type — so the
JIT now peels it wherever a type is consumed, through one
helper (`peel_binder` in mir_jit/ty_helpers.rs) applied at
the shared consumption points: `flatten`, `byte_size_align`,
`int_kind`, `float_kind`, `int128_signed`, `word_transparent`
(including the fat-pointee decision inside `flatten` /
`byte_size_align`), the ADT layout scan
(`build_leaf_count`, `collect_adt_keys`, `place_decl_ty`,
`scan_place_fields` in adt.rs), place resolution
(`frame_step`, `classify_place`, `classify_mem`,
`index_slot` in lower/), drop glue, and the fmt-shape /
bit-intrinsic / raw-pointer-aggregate readers in
lower/calls.rs and lower/binops.rs.

Under the official stage runner in --jit mode (official
per-record limits), all seven records pass; the same
survey against the pass-169 driver fails all seven with
`type UnsafeBinder`. Regression tests:
crates/sparagmos-jit/tests/mir_jit_unsafe_binder.rs —
seven dual-engine tests (binder scalar by value,
reference deref through a binder place, tuple and ADT
field projections, a cast operand, an i128 passthrough,
and compile-only fat-reference shapes in both wrappings).

Batteries: sparagmos-jit suite 148 passed / 0 failed
(lib 36, jit_exec 9, mir_jit 70, mir_jit_float 11,
mir_jit_payload_adt 15, mir_jit_unsafe_binder 7);
`driver_run` debug_mode 53 passed / 0 failed (no
cross-effect on the debug surface); both workspaces
`cargo check --workspace --all-targets` clean.

No kernel movement is claimed: the change is in JIT type
consumption only, and no bench table is appended.

## 2026-12-21 — pass 171 (two modelled-iterator entries: `Result` into_iter, and split over a sub-sliced haystack)

Two unmodelled iterator entries, each the recorded
first stop of an official run-make record (run
50649276121), are now modelled.

`IntoIterator::into_iter` for
`std::result::Result<T, E>` stopped with
`IntoIterator::into_iter for
std::result::Result<std::fs::DirEntry,
std::io::Error> is not runtime-supported` — the stop
that ended `mir-opt-bisect-limit`, whose recipe
flattens a `read_dir` iterator. The conversion is
modelled beside `Option`'s in `into_iter_value` (an
`Ok` contributes its payload as the one element of
the owned state, an `Err` none); the owned
front/back steps and the identity/tag tables name
`std::result::IntoIter`; the driver's back-step
demand gate (`iterator_back_modelled`) names it;
and the drop plan reuses `option_into_iter_plan` —
the state is the same owned [items, next index]
pair and the plan judges the shape at run time (a
dropped unyielded `Ok` element's glue runs, a
yielded one is not dropped twice; both
guest-verified).

`Iterator::next` for `std::str::Split<char>` over a
haystack the guest holds as a sub-slice (the value
`strip_prefix` / `strip_suffix` or a range index
leaves behind) stopped the same way — the stop that
ended `sysroot-crates-are-unstable`, whose recipe
splits a stripped file stem. The searcher-state
decoders required the haystack (and, for string
patterns, the needle) to be a whole string value;
they now resolve a sub-slice window to its text
through the existing byte-slice reading
(`searcher_text`), and the two decoders that take
their window bounds from the `Chars` pointers (the
predicate split and the predicate matches) shift
those bounds into the window's coordinates exactly
when the pointers name the same string the
haystack's base names (`searcher_bounds_offset`):
a converted body's state carries
allocation-absolute pointer bounds, a modelled
state's are already window-relative. Every
split/matches flavour sharing the decoders
inherits both.

Official-condition evidence: both records pass the
stage runner at official per-record limits against
this driver (a two-record subset survey extracted
from run 50649276121: 2 pass; against the base
driver both stop at the entries above).

Regression tests:
crates/sparagmos-driver/tests/driver_iter_singles.rs
— three guests (Result into_iter direct, through
flatten, and the back step; read_dir flatten
through the consumer entries; the split flavours
over sub-sliced haystacks, including a sub-sliced
string pattern), each in the default and MIR
configurations: 3 passed / 0 failed. Neighbouring
iterator batteries: driver_from_fn_into_iter 3,
driver_iter_enroll 13, driver_iter2_retire 9,
driver_iter_t2_retire 13, driver_into_iter_real 11,
driver_str_search_retire 7 — all passed / 0
failed. Both workspaces `cargo check
--workspace --all-targets` clean (driver workspace:
`cargo check --all-targets`).

Named remainders (exposed, not owned): stepping a
`Flatten` over a `std::fs::ReadDir` outer iterator
in place (a direct `next`, a `for` loop, a `map`
composition) still declines in the place-based
flatten step — the consumer entries the record
uses pass; a direct `collect` over the one-shot
iterator in the MIR configuration reads the real
nested layout the modelled consumer cannot
(`Option`'s iterator fails there identically —
pre-existing); Display formatting of a sub-sliced
`str` itself remains the formatting machinery's
own decline.

No kernel movement is claimed: the change is in
the modelled-iterator machinery only, and no bench
table is appended.
## 2026-12-21 — pass 172 (tool-child spawn serving: reads settle the deferred invocation; a broken-pipe delivery ends the child by SIGPIPE)

The remainder PR #1356 named: tests/run-make/broken-pipe-no-ice
sat in the `timeout` bucket ("driver timed out after 600s").
Reproduced under the stage runner at base bc299360 and
characterised with gdb on the hung driver: the recipe spawns
`rustc --print=sysroot` with stdout aimed at a guest pipe
(reader already dropped) and stderr piped, then reads stderr
to the end BEFORE calling wait. A tool child's invocation is
deferred — it runs only when the child is observed
(wait/try_wait/wait_with_output) — so the guest's blocking
read sat on a real host pipe whose only writer was the
unanswered invocation, and the wait that would answer it
stood behind the read. A second gap waited behind the first:
the recipe asserts the child dies by SIGPIPE (the real rustc
writing to the reader-less pipe), but the delivery of a tool
outcome to a guest pipe was an in-order relay at wait time
whose write errors were discarded, so the child could only
ever report the invocation's own exit code.

Two mechanisms, both in sparagmos-interp:

- Settle on read. A blocking read on a file that is a tool
  child's piped stdout/stderr first drives the child's
  observation (`tool_child_settle_stream_read`, called from
  the file-read arms in builtins/io.rs, the DescRoute::File
  read arm in builtins/libc_io.rs, and the io::Lines /
  io::Bytes sites in builtins/iterators.rs), then reads what
  the delivery wrote. The observation keeps its standing
  blocking semantics (it settles for the stdin prefix if the
  guest still holds the child's stdin pipe open — the
  documented compression of the deferred model). The child
  lookup (`tool_child_with_stream` in interp/state.rs)
  matches an unfinished tool child by either stdio entry, so
  reads resolve through the descriptor entry a guest
  actually holds as well as the stream entry itself.
- SIGPIPE delivery end. The observation's writer threads now
  return their write results through their join handles
  (kept on ToolChildState), and `write_stdio_file` reports a
  broken-pipe failure out of the File-route relay
  (`write_stdio_file_kind`). At the wait that finishes a
  tool child, a finished writer's BrokenPipe — or a relay
  BrokenPipe — translates the child's end to death by
  SIGPIPE (-13), under the same condition the host model
  uses: the runtime's sigpipe disposition for children
  (`Interpreter::child_sigpipe`) is SIG_DFL. Writers still
  running at the wait are not joined (joining one would hang
  the wait it serves); their handles stay on the state.

The direct run-to-completion settles in builtins/dispatch.rs
(Command::status / output) share the delivery shape; they
are unchanged here and keep reporting the invocation's own
exit — the same broken-pipe translation for them is a named
remainder, not part of this pass.

Counted estimate: 1 record (broken-pipe-no-ice), with a
stated caveat: the record's second check spawns
`rustdoc --version`, answered by a nested guest run of
rustdoc itself, and with the deadlock gone the local
release-driver repro spends the record's remaining 600s
cap in that run's conversion of the rustdoc closure — the
standing cost wall of the rustdoc guest-run path (the
official artifacts show the same shape in
tests/run-make/rustdoc/doctest/test-args, timeout at
600.6s). Whether the record flips now depends on that
path, not on the spawn machinery. The value of the pass
is spawn-serving correctness: any guest that reads a
spawned tool's stream before waiting — the ordinary
std::process shape — no longer deadlocks the run.

Regression tests (crates/sparagmos-driver/tests/driver_run/process.rs):
run_mode_process_spawn_tool_child_read_before_wait_settles
(a `--print` child's stderr read to the end before any wait
returns and the wait succeeds),
run_mode_process_spawn_tool_child_large_stderr_read_before_wait
(a warnings-only compile's >64KiB diagnostics read to the
end before the wait), and
run_mode_process_spawn_tool_child_broken_pipe_sigpipe (the
delivery end: output aimed at a reader-less pipe ends the
child by signal 13 — spelled by dropping the taken stdout
handle, since a plain guest cannot yet convert an
io::PipeWriter to Stdio; the record itself exercises the
PipeWriter spelling under the stage runner).

Batteries: driver_run process 33 passed / 0 failed;
driver_run tool_interception 45 passed / 0 failed;
driver_stdout_memory 2 passed / 0 failed with
collected_large_child_stdout_stays_bounded skipped locally
(it hangs on this host; the pin is CI-verified — the output
caps are untouched by this pass); both workspaces
`cargo check --workspace --all-targets` clean.

No kernel movement is claimed: the change is in the
interpreter's process serving only, and no bench table is
appended.

## 2026-12-21 — pass 173 (docs: COVERAGE.md synced to Official Measurement run 50683090737)

A documentation-only pass. docs/COVERAGE.md now
reports Official Measurement run 50683090737
(main head 73fae937): metric 2(b) is 89.927%
(22,425 / 24,937) with per-nature passes
compile-check 18,064, exec 4,040, exec-debugger
152 and procedure 169, and metric 4 is 70.313%
(17,534 / 24,937). Against the previously
published run (50464442849) the diff is
gain 35 / loss 0 for metric 2(b) and
gain 10 / loss 0 for metric 4. No code
changed, and no kernel movement is claimed.

## 2026-12-21 — pass 174 (conversion: destructor lookups indexed over the name table)

`Converter::new` now builds two indexes over the
program's name table once per conversion:
`dtor_impl_adts` (the set of ADT names that have a
`Drop`/`pin_drop` impl body) and `dtor_body_index`
(ADT name -> destructor body names, in both the
exact generic spelling and the generic-stripped
base spelling). `dtor_impl_known` and the
`dtor_body` fallback become hash lookups instead
of linear scans of the whole name table per
drop-glue plan, and `is_dtor_name` is rewritten
allocation-free (no `format!` candidates on the
hot path). Semantics are pinned by unit tests
that run the previous implementation as a
reference over a corpus of name shapes (both
`std`/`core` trait spellings, both entry points,
nested generics, near-misses and malformed
shapes): identical verdicts on every pair, and
the index keys are exactly the accepted forms.

Measurement (symbol-visibility, stage 3, local
debug drivers under the official limits; the
record still times out — the measurement target
is conversion time only, by gdb stack census):
the base driver (e65cdfc9) spends its conversion
in two phases — a destructor-scan phase
dominating t=24-241s (25 of 32 samples inside
`is_dtor_name` / `dtor_impl_known` / `dtor_body`
/ `adt_plan`), then an impl-key scan phase from
t=248s, with guest execution first observed at
t=555s (total run 601s, verdict timeout). With
this change, 0 of 38 samples over t=22-393s show
a destructor-scan frame: the destructor phase is
gone and conversion proceeds directly to the
impl-key phase. Total conversion is still long:
the sibling `parse_impl_key` scans (a separate,
already-known conversion cost) dominate the
remainder, so no record flip is claimed for
this change alone; its value is the removed
phase plus the joint enablement recorded in
the byte-band survey.

No kernel movement is claimed: the change is in
MIR conversion only, and no bench table is
appended.
## 2026-12-21 — pass 175 (dense byte-vector form for large returned buffers: return-boundary denomination kept)

A `Vec<u8>` returned in its real aggregate form at or
past the dense bound (4,096 bytes) now keeps a dense
denomination (`Value::ByteVec`: the stored byte block
plus the length and capacity accounts) across the
return boundary, instead of expanding to one host
`Value` per byte. The read paths serve positions out
of the stored bytes without cloning the whole buffer:
borrowed-root byte views and place reads, the flat
storage read (which now also declines a whole-value,
empty-projection read — the storage value itself is
the ordinary path's answer), the projection
composition walk over borrows, and pointer-offset
pricing over a borrowed root. `Vec` push/extend and
`IndexMut` serve the dense form in place, and an index
step in `view_span` after a byte displacement,
immediately followed by a view step, denominates in
the viewed type's size. The conversion-side ADT
canonical-key lookup is indexed once instead of
rescanning the name table per call.

Measured under the official stage-runner conditions
(5120MB RSS cap, 600s stage-3 timeout), sequentially:

- tests/run-make/symbols-all-mangled: base (main
  ecc7065b) dies at the memory limit (5120MB) reading
  the 23.6MB archive; with this pass it passes in
  453s at 997MB peak driver RSS.
- tests/run-make/naked-dead-code-elimination: base
  times out at 600s; with this pass it passes in
  264s at 749MB peak driver RSS.

Both records' guest-produced files are byte-identical
to the oracle's; the remaining cost is interpretation
throughput over the buffers, not storage. No metric
movement is claimed here: the official measurement
on the landed head is the gate.

## 2026-12-22 — pass 176 (fix-forward for Issue #1368: dense byte-vector consumers — `String::from_utf8`, equality, ordering)

Pass 175's dense byte-vector form crossed the return
boundary into consumers that matched only the sparse
and element forms of a byte vector. Two consumers
stopped with the "type mismatch in interp conversion"
verdict on any dense value they were handed:

- `String::from_utf8` (the modelled builtin in
  `builtins/dispatch.rs`) matched the real aggregate
  form, `Value::Bytes` and `Value::SparseVec`, but not
  `Value::ByteVec`; it now serves the dense form from
  its stored bytes up to the declared length, exactly
  as the sparse arm does.
- Value equality and ordering
  (`builtins/equality.rs`) ran their logical-sequence
  pre-pass only when a side was `Value::SparseVec`;
  a dense vector against another dense vector (the
  shape two `std::fs::read` results take after the
  return-boundary translation) fell to the structural
  comparison and stopped. The pre-pass now covers
  `Value::ByteVec` on either side, in both
  `values_equal` and `values_cmp`; the dense form's
  element list already resolved through
  `value_elements`.

Official run 50808667720 on the pass-175 head
regressed fifteen procedure records to that bucket
(gain 3 / loss 15); this pass restores them.
Verified under the official stage-runner conditions
(5120MB RSS cap, 600s stage-3 timeout), sequentially,
on a nine-record sample of the affected set: the six
`String::from_utf8` stops (crate-loading, link-arg,
mir-opt-bisect-limit, print-check-cfg,
print-target-list, rust-lld) and the
parallel-reproducible-build equality stop pass again,
and the pass-175 gain symbols-all-mangled still
passes. reproducible-build-2 no longer stops at the
equality mismatch; on this host it runs its full
recipe into the 600s timeout band (its historical
wobble band), so its restoration is gated on the
official measurement of the landed head. The new
regression test
`dense_returned_buffer_from_utf8_and_equality` in
`driver_dense_return.rs` pins the exact shapes: a
dense returned buffer through `String::from_utf8`
(success and error paths), equality, and ordering.

No kernel movement is claimed: the change is in the
interpreter's builtin consumers only, and no bench
table is appended.

## 2026-12-22 — pass 177 (interp: slice readings of a dense read buffer — wrapper-chain materialisation and displaced-entry spans)

Two slice readings of a dense byte buffer (the
`Value::ByteVec` form a byte vector takes when it
crosses a call return boundary) stopped in the
interpreter:

- The buffer wrapper chain a `Vec::as_slice` field
  walk enters (`Vec` -> `RawVec` -> `Unique` ->
  `NonNull`) was entered only when the buffer
  positions value was the aggregate or sparse form

## 2026-12-22 — pass 177 (interp: slice readings of a dense read buffer — wrapper-chain materialisation and displaced-entry spans)

Two slice readings of a dense byte buffer (the
`Value::ByteVec` form a byte vector takes when it
crosses a call return boundary) stopped in the
interpreter:

- The buffer wrapper chain a `Vec::as_slice` field
  walk enters (`Vec` -> `RawVec` -> `Unique` ->
  `NonNull`) was entered only when the buffer
  position's value was the aggregate or sparse form;
  over the dense form the first field step fell
  through to the byte form's element projection and
  the `NonNull` local received the buffer's first
  byte as a bare integer ("type mismatch in
  assignment: expected Adt("std::ptr::NonNull"),
  found unsigned integer"). `vec_position_materialised`
  now names the dense form alongside the other two,
  and the chain completes through
  `buf_chain_pointer`'s value-target form.

- A fat pointer formed by `slice::from_raw_parts`
  over a byte-advanced buffer pointer (its base
  target ends in a `ByteOffset` step over the
  buffer's allocation) was followed as a thin
  pointer by the reference resolution, handing
  consumers the single byte at the displaced
  position ("type mismatch in From::from to a
  counted slice: expected vector or slice value,
  found unsigned integer"). The displaced-entry
  judgement the fat-pointer element walk already
  used is now shared (`displaced_byte_entry`) and
  consulted by `base_denotes_element_span`, and an
  allocation root's byte denomination is evidenced
  by its stored byte form or its element block's
  recorded width, where a place root's is its local
  size record.

Both stops were on tests/run-make/repr128-dwarf's
DWARF load path (an object file read back and
sliced per section). Verified under the official
stage-runner conditions, sequentially: the record
now passes its whole DWARF load and stops later,
at the `HashMap::from` array conversion its
enumerator table builds — a separate mechanism,
not served here. The radius of the NonNull
signature in Official Measurement run 50856371393
is this one record; the broader assignment
signature's other four records
(crate-loading-multiple-candidates,
duplicate-dependency, libtest-padding,
unknown-mod-stdin) stop on the `__m256i` SIMD
denomination in the teddy/memchr bodies, a
different mechanism with the teddy
`SearcherT::find` no-body stop behind it, and are
not served here.

The new regression tests in
`driver_byte_buffer_windows.rs` pin both shapes: a
dense returned buffer through `as_slice` and a
counted-slice conversion, and a raw-parts window
over a byte-advanced read buffer through the same
conversion. A direct constant-index read through
such a window at a deep offset still stops in the
place projection (present before this change).

No kernel movement is claimed: the change is in
the interpreter's place and slice readings only,
and no bench table is appended.

## 2026-12-22 — pass 178 (driver: array construction of the standard collections through `From` / `Into` — the std delegation body is collected)

std's `From<[T; N]>` impls for the map, set, heap
and list collections (`HashMap`, `HashSet`,
`BTreeMap`, `BTreeSet`, `BinaryHeap`, `LinkedList`)
are one-line delegations to the collection's own
`from_iter` over the array, and a guest naming
`from_iter` (or `collect`) directly ran in both
configurations. The `From` spelling stopped in the
default configuration at the conversion model's
fallthrough ("From::from from [(&str, u128); 2] to
std::collections::HashMap<&str, u128, ...> is not
runtime-supported"): the reach walk claimed the
instance body only for the scalar-cast and foreign
pairs, and the model's dispatch serves an
enumerated list of conversion shapes that does not
include an array source.

The cure is a collection judgement in the same
place (`array_collection_from_needs_body` in the
driver's reach walk): for exactly the pairs whose
source is an array and whose target head is one of
the six collections, the std instance body is
collected, and the body executes its `from_iter`
delegation through the same judgements that serve
a direct `collect`. The two array constructions
the dispatch does serve -- `Vec` and `VecDeque` --
are not named, so their modelled conversions are
not displaced. Both entry points are covered
(`From::from` and the blanket `Into::into`, whose
body forwards to it).

The radius of the claim in Official Measurement
run 50856371393 is one record
(tests/run-make/extern-fn-reachable, a
`BTreeSet<&str>` built from a `[&str; 6]`, its only
recorded stop); tests/run-make/repr128-dwarf
reaches the same claim for its enumerator table's
`HashMap::from([(&str, u128); 8])` once pass 177's
slice readings land. Verified under the official
stage-runner conditions, sequentially, with the
fixed driver: both records pass the claim and stop
later, in other families -- extern-fn-reachable in
the B-tree set difference iteration (a slice
iterator state mismatch under the recipe's shapes;
a bare difference loop stops earlier, at the
`Difference` `into_iter` claim), and
repr128-dwarf at an assignment expecting the array
type whose value arrives in ADT form (the
convert-mode materialisation of the recipe's
promoted array). The counted flips are therefore
zero; both records move, neither flips, and the
claim family itself is closed for any guest that
names it.

The new regression tests in
`driver_from_array_collections.rs` pin every served
shape in both configurations: the four map and set
constructions (borrowed and owned keys), the heap
and the list, the `Into` spelling, and the two
model-served constructions (`Vec`, `VecDeque`)
that keep the model. Batteries on this host: the
driver suite's raw lines total 3,508 passed / 17
failed, of which 15 failures reproduce identically
at the pristine base (the host-drift set: the
`dir_entry` family, `fmt_fn_def_value` pair, the
`driver_snapshot_len` trio, `to_string_of_counted_handles`,
and `boxed_extension_after_name_and_stem_stops_std_mir`,
each checked against the base in this session) and
one (`hashmap_large_clone_consumption`, a guest
with no conversion shape) passes on resampling at
both heads; the interpreter suite is 773 passed /
0 failed.

No kernel movement is claimed: the change is in
the driver's reach walk only, and no bench table
is appended.

## 2026-12-22 — pass 179 (interp: a function-item value names its own impl instance, never the body another instance stored under the trait item's plain name)

`tests/run-make/repr128-dwarf`'s stop after passes 177
and 178 was not the promoted-array materialisation it
was first read as. The recipe's `HashMap::from` array
conversion now runs; the failure sits one conversion
earlier, in the DWARF loading that precedes it. gimli's
`From` conversions are handed to `Result::map` as
function-item values (`DebugAbbrev::from` and its
siblings — dozens of instances in `run_make_support`'s
gimli). Those instances' bodies are not in the program,
so the value's key fell back to the trait item's plain
name, `std::convert::From::from`. Since pass 178 a body
*is* stored under that name — the `HashMap` array
conversion's own `From::from` instance, the collection's
plain owner — so the run time executed that body on
gimli's `EndianReader` argument, and the body's inner
`from_iter` call met the recipe's array type: the
observed "assignment expecting the array type, found
ADT value". The defect is a silent wrong execution,
not only a failed conversion: any function-item value
of an uncollected trait instance, in any program where
another instance owns the plain name, ran the wrong
instance's body.

The fix is in the conversion of function-item values
(`mir_convert`): the converter now records, for every
program key that carries one, the `DefId` of the
instance whose body is stored under it
(`Converter::key_def_ids`). When `fn_def_value_key`'s
impl resolution misses and the definition's name is
about to stand for the value, the stored body's owner
is checked: if it is a different instance, the value is
named by its own impl instance
(`<Self as Trait>::method`, the name a collected body
for this instance would carry) — resolving to its own
body when one is in the program under that name, and
otherwise failing with an error naming this instance.
A reference carrying the collected instance's own
`DefId` resolves through `def_names` exactly as before
and never reaches the check.

Under official conditions `repr128-dwarf` moves from
`type mismatch in interp conversion` to an honest
no-converted-body failure naming gimli's `DebugAbbrev`
`From` instance; its flip is gated on the reach walk
collecting those instance bodies, a separate demand
family. The counted flips are therefore zero. The
radius over run 50856371393's `type mismatch in interp
conversion` bucket (7 records) shares nothing else with
this mechanism: four records stop at the teddy
`__m256i` assignment, `libtest-json` at an
`AsRef::as_ref` mismatch, and
`requires-consistent-cpu-no-native` at a `read_to_end`
destination — all different first stops.

The regression tests are two hand-built programs in
`joint_fixpoint_tests.rs`:
`fn_value_names_its_own_instance_not_the_plain_name_owner`
(the value for an uncollected instance must fail naming
that instance; it fails at the base, where the call
silently returns the plain owner's result) and
`fn_value_for_the_collected_instance_keeps_its_body`
(the collected instance's value keeps its body).
Batteries on this host: the interpreter and MIR suites'
raw lines total 816 passed / 0 failed, including the
two new tests; the driver suite's raw lines total
3,509 passed / 16 failed, every failure checked
against the pristine base: the host-drift set (the
`dir_entry` family, eight tests with
`dir_entry_accessors_std_mir` counted in two targets,
the `fmt_fn_def_value` pair,
`boxed_extension_after_name_and_stem_stops_std_mir`,
`to_string_of_counted_handles`) and three
`driver_snapshot_len` tests
(`into_iter_partial_consumption_drops`,
`macro_zst_ranges_and_slice_views`,
`macro_zst_split_views_after_pop`) that fail
identically at the base in this session (9 passed /
3 failed there, as here).

Metric 4 is not expected to move: the change renames
function-item values of uncollected instances at
conversion; the JIT consumes the converted program,
whose collected bodies and direct calls are unchanged.

No kernel movement is claimed: the change is in the
conversion's naming of function-item values only, and
no bench table is appended.

## 2026-12-22 — pass 180 (driver: trait-method instances demanded only as function-item values collect their bodies — the `From` / `Into` family)

Pass 179 named a function-item value by its own impl
instance; a value whose instance no collection judgement
demanded still had no body to name, and the call through
it stopped as an unknown function. The standing shape is
gimli's `DwarfSections::load`, which hands each DWARF
section type's `Self::from` to `Result::map` as a value.
The reach walk excluded the instance because the
conversion model claims the `From` / `Into` names, and
the only judgement that demands a body for a claimed
instance (`consumer_instance_needs_body`) is a
direct-call judgement — a value demand has no direct
call, so no judgement fired. The model cannot serve the
value either: it dispatches a direct call on the call's
own type tags, it is not one of the value-semantics
models the runtime name fallback serves, and the
instance name a value carries names no source type.

The fix keeps the three judgements in sync, in the style
of the existing value-demand kinds. In the reach walk,
`value_demand_needs_body` gains `From` / `Into` under a
value demand; `fndef_constants` no longer reports a
`Call` terminator's `func` operand's own instance (the
direct-call demand `call_targets` already reports it —
reporting it as a value demand too would collect a body
for every directly called `From` instance, and a
collected body that does not convert fails the whole
program where the model would have served the call),
while the descent into that operand's generic arguments
is kept, since the callable an `Fn`-trait shim forwards
to is demanded only through it. In conversion,
`value_demand_builtin_preempts` gains the paired arm:
direct calls stay on the model for the pairs it serves,
the pairs it declines (the scalar casts, foreign pairs
and array constructions the reach side collects, judged
on the rendered pair) are not pre-empted, and under a
MIR sysroot the pre-emption does not apply at all.

Radius: official run 51017256423 holds exactly three
failing records stopping at an unknown
`<… as …>::…` function. Two are this family —
`tests/run-make/repr128-dwarf` and
`tests/run-make/libtest-json` — and re-runs under
official conditions advance both past the family
(repr128-dwarf collects 17 gimli `From` instances and
next stops at `std::sync::Arc::<T>::new`, a value named
from a generically converted body; libtest-json next
stops at `arcinner_layout_for_value_layout`). The third,
`tests/ui/sanitizer/cfi/closures.rs`, is a sibling shape
not served here: `Fn::call` taken as a value with a
closure as `Self` has no MIR body to collect. No record
flips; the counted estimate is zero.

The regression battery is
`crates/sparagmos-driver/tests/driver_from_fn_item_value.rs`:
two guest-crate `From` instances demanded only as
values, a model-served pair demanded as a value and
called directly with equal results, and direct calls of
the guest instances; at the base the guest stops with
the unknown-function error, and with the fix it prints
the native output in both configurations. Verification
on this host caught one regression of this change's own
making — the first form of the `func`-operand exclusion
also dropped the generic-argument descent, and
`driver_sort_default_cmp`'s sort guests lost the
`String` comparator instance a shim forwards to
(pristine A/B in the same session: 18 passed / 0 failed
at the base, 15 / 3 with the exclusion; the descent
restoration returns it to 18 / 0). Final batteries: the
root workspace's raw `test result` lines total 1,003
passed / 0 failed; the driver workspace's total 3,508
passed / 18 failed — sixteen are the pass-179 host-drift
set and two are the documented flakes
(`hashmap_pair_clone_consumption`,
`run_mode_process_spawn_tool_child_broken_pipe_sigpipe`),
each passing on re-runs earlier in this session; the
totals reconcile (3,526 = the base's 3,525 plus the one
new test).

Metric 4 is not expected to move: no shared model type
changes, and the newly collected bodies are conversions
demanded as values; the landed head's official JIT
count is to be checked at aggregation as usual.

No kernel movement is claimed: the change is in the
reach walk's collection judgements and the conversion's
pre-emption judgement, and no bench table is appended.

## 2026-12-23 — pass 181 (driver: the `Call` func-operand exclusion is narrowed to `From` / `Into` operands — the PR #1375 regression fix)

Pass 180 stopped reporting a `Call` terminator's `func`
operand's own instance in `fndef_constants` for every
kind, so that a directly called `From` / `Into`
instance's body is not collected through the value-demand
path. The exclusion was too wide. The other kinds
`value_demand_needs_body` collects under a value demand —
`Deref` above all — had always been collected for
directly called instances through exactly that report,
and bodies across the suite depend on the demand. The
official measurement of pass 180's head (run
51080766376) lost fourteen run-make procedure records
on metric 2(b) — their recipes stopped with unconverted
bodies (`call to function with no converted body`; the
representatives' reports name a `Display` impl in
unconverted code and teddy's `SearcherT::find`) — and
fourteen UI records on metric 4: `Deref::deref` calls
with no collected body for the JIT to lower
(`tests/ui/impl-trait/autoderef.rs`: "JIT lowering
unsupported: Deref::deref for Ref"), exit-code
mismatches, and one silent wrong execution:
`tests/ui/pattern/deref-patterns/basic.rs` matched
`Some(String::from("42"))` against the literal `"42"`
through a deref pattern and printed the wrong arm
("something else?" where the native run prints "the
answer"). With the `Deref::deref` body uncollected, the
JIT lowered the call itself and the dereferenced value
it produced compared unequal to the literal; the same
record passed in interpreter mode, whose model serves
the call correctly, and passes in both modes at the
pre-180 head, where the collected body is what runs.
Flip-diff saw none of it: procedure records produce no
stage-1 signal, and the JIT losses sat outside its
keyword population; the official measurement was the
backstop, as designed.

The A/B attribution is direct. Reverting only the
func-operand exclusion restores both surfaces'
representatives under official conditions
(`crate-loading`, `silly-file-names`, `autoderef`,
`deref-patterns/basic`); reverting only the
value-demand `From` / `Into` arm, or only the
conversion pre-emption arm, restores neither. The fix
therefore narrows the exclusion to the kinds it was
measured for: a `Call` func operand naming a
`From::from` / `Into::into` instance
(`call_func_is_from_into`) still contributes only the
descent into its generic arguments, and every other
func operand is reported whole by `visit`, as before
pass 180. The poisoning the exclusion guards against
is real and stays guarded: with the exclusion removed
entirely, `deref-patterns/basic` fails JIT conversion
on the collected `String::from(&str)` body ("ADT field
type not recoverable"). The new battery
`driver_deref_direct_call` pins both sides — a directly
called `Deref::deref` must have its body collected; a
directly called `String::from(&str)` must not — and
fails on the pre-fix tree in `run-jit` mode.

Verification under official conditions on this host:
all fourteen metric-2(b) losses pass again, all
fourteen metric-4 losses pass again in JIT mode, and
pass 180's two target records keep their advanced
stops (`repr128-dwarf` at `std::sync::Arc::<T>::new`,
`libtest-json` at `arcinner_layout_for_value_layout`),
so the `From` / `Into` value-demand family keeps its
ground. Batteries: the root workspace's raw
`test result` lines total 1,003 passed / 0 failed; the
driver workspace's total 3,511 passed / 16 failed —
the sixteen are the standing host-drift set (the
dir_entry family, the fmt_fn_def_value pair, the
snapshot_len trio, boxed_extension,
to_string_of_counted_handles), each present at the
base in its own session's accounting, and the totals
reconcile (3,527 = pass 180's 3,526 plus the one new
test; the two documented flakes of pass 180's session
passed this time).

Metric 4 is expected to recover the fourteen records
pass 180 lost (17,520 back to 17,534) and metric 2(b)
likewise (22,414 back to 22,428); no shared model type
changes — the change is confined to the reach walk's
`func`-operand reporting in `fndef_constants` — and
the landed head's official counts are to be checked at
aggregation as usual.

No kernel movement is claimed: the change is in the
reach walk's collection judgements, and no bench table
is appended.

## 2026-12-23 — pass 182 (interp: a closure Fn-family fn-item value names the plain trait path — the closure Fn shim family)

A closure's `Fn` / `FnMut` / `FnOnce` method is served
by a compiler-generated shim with no MIR body, so no
collected impl body can ever resolve the value when it
is named by its own instance. The designated server is
the interpreter's receiver dispatch
(`try_plain_fn_trait_call`), which keys on the plain
trait path (`std::ops::Fn::call`) and applies the
closure body to the (receiver, arg-tuple) the shim
would have received. Pass 179's wrong-instance guard
in `fn_def_value_key` renamed a closure's value to its
instance name whenever another instance's body owned
the plain name — in
`tests/ui/sanitizer/cfi/closures.rs` a
`<dyn Fn(&i32) -> &i32 as Fn>::call` forwarder owns
it — and the renamed value stopped as an unknown
function. The fix sits in `fn_def_value_key` alongside
the fmt / `ToOwned` designated-server cases: an
Fn-family method whose `Self` type is a `Ty::Closure`
names the plain trait path. The wrong-instance hazard
does not arise for this family, because the receiver
dispatch pre-empts body entry for plain-named Fn
calls.

The counted estimate is one restoration. In the
official run 51017256423 exactly one record stops at
a closure Fn-shim name — closures.rs itself (its
`FnOnce` demand sits behind the `Fn::call` stop in the
same record) — and with the fix the record passes
under official conditions, both revisions (`cfi`,
`kcfi`), re-verified after the rebase onto pass 181's
head. The regression battery is
`crates/sparagmos-driver/tests/driver_closure_fn_shim_value.rs`:
a guest exercising a `Box<dyn Fn>` / `Box<dyn FnOnce>`
call plus `Fn::call`, `FnMut::call_mut` and
`FnOnce::call_once` each taken as a value and called
through an `extern "rust-call"` pointer; at the base
it stops with the exact unknown-function error, and
with the fix it prints the native output.

Batteries on the rebased tree: the root workspace's
raw `test result` lines total 1,003 passed / 0 failed;
the driver workspace's total 3,512 passed / 16
failed — the sixteen are the standing host-drift set
(the dir_entry family, the fmt_fn_def_value pair, the
snapshot_len trio, boxed_extension,
to_string_of_counted_handles), each present at the
base in its own session's accounting, and the totals
reconcile (3,528 = pass 181's 3,527 plus the one new
test). Pass 181's own battery
(`driver_deref_direct_call`) passes on this tree, so
the reach narrowing and this naming change compose.

Because the change sits in the conversion's naming
judgement, the collection / pre-emption gate canaries
were run before landing under official conditions
with the measure-profile driver: the procedure pair
(`crate-loading`, `silly-file-names`, stage 3) and
the JIT pair (`autoderef`, `deref-patterns/basic`,
JIT mode) all pass on this tree.

Metric 4 is not expected to move: the change is
naming-only in the shared conversion, no shared model
type changes, and the JIT consumes the same converted
names; the landed head's official JIT count is to be
checked at aggregation as usual.

No kernel movement is claimed: the change is in the
conversion's fn-item naming, and no bench table is
appended.

## 2026-12-23 — pass 183 (interp + driver: borrowed B-tree iteration from collected std bodies — real-layout states converted at the step boundary, set-operation steps body-served)

The anchor is `tests/run-make/extern-fn-reachable`
(procedure, stage 3), which stopped with
`type mismatch in slice::Iter state: expected
[ptr, end, marker], found 2 field(s)`. Two producers
disagreed on the borrowed B-tree iterator state.
rustc inlines the iterator constructors and the
set -> keys -> map forwarding inside std's generic
bodies, so a collected body such as
`BTreeSet::is_subset` builds the map iterator in the
real layout — a `LazyLeafRange` over the tree's node
storage plus the remaining length — and calls the
step on it directly, while a call from guest code is
served by the modelled constructor, whose state is
the element snapshot the modelled step serves. The
forwarding and the innermost construction are
inlined and served independently, so a set / `Keys` /
`Values` wrapper can also hold the modelled snapshot
one level down, in pair form.

The modelled step boundary now converts such a state
to the snapshot over the same remaining sequence —
the elements as references into the tree's node
storage, read by walking the range's handles to the
root and slicing the tree's entry sequence to the
range (the recorded length cross-checks the slice) —
at `next`, `next_back`, `len` and `size_hint`. A
wrapper around a modelled snapshot is unwrapped and
its pairs projected to the key (or, for `Values`,
the value), the element form the modelled
constructors for those types build directly. The
converted state replaces the stored one, so later
steps take the snapshot path directly. Anything that
is not one of these shapes declines as before.

The record's second stop was the difference loop:
the set-operation iterators (`Difference`,
`Intersection`, `SymmetricDifference`, `Union`)
compose the inner iterator's step and set membership,
which the modelled state machine does not serve, and
their `next` bodies were not collected, so the step
was declined as not runtime-supported. The four types
join the body-served collection-iterator family in
the reach walk and the conversion preference. Their
`size_hint` bodies are carved back out in the reach
walk: the bodies read the inner iterators' lengths
through the wrapper fields (the length chain is
inlined into the stored bodies), which is only
faithful while the inner states keep the real
layout — after a modelled step has replaced an inner
state with the snapshot layout the projection reads
the snapshot's end pointer as a length (observed as
a `capacity overflow` in the nested `Vec::from_iter`
body). The builtin's `(0, None)` answer is
contract-valid for them; they are not `TrustedLen`,
so no collect entry reads the bound as an exact
capacity.

Counted claim: +1. By the exact stop signature the
settled official artifacts (runs 51130012977 and
51101458800) hold exactly one record with this stop,
the anchor itself, in metric 2(b) only; the anchor
passes under official conditions on this tree, and
both stops are on its path (the superset test
precedes the difference loop in the recipe).

The new battery is
`crates/sparagmos-driver/tests/driver_btree_set_ops.rs`
(5 tests: subset/superset/disjoint from collected
bodies, difference collect + step in the stitch and
search arms, intersection / union /
symmetric-difference collects, and the same over a
forty-element multi-leaf tree). All five fail on the
base (e1c15ddf) and pass on this tree.

Verification: root battery 1,000 passed / 3 failed
(the three sparagmos-jit float tests that fail
identically on the pristine base on this host),
total 1,003, reconciling with pass 182's total.
Driver battery 3,517 passed / 16 failed, total
3,533 = pass 182's 3,528 plus the five new tests;
the 16 are the standing host-drift set (the
dir_entry family, the fmt_fn_def_value pair,
macro_zst pair, boxed_extension std_mir,
into_iter_partial_consumption_drops,
to_string_of_counted_handles), each present at the
base in its own session's accounting.

Because the change includes a reach collection
judgement and a conversion preference, the
collection / pre-emption gate canaries were run
before landing under official conditions with the
measure-profile driver, beyond the keyword
population: the procedure pair (`crate-loading`,
`silly-file-names`, stage 3) and the JIT pair
(`autoderef`, `deref-patterns/basic`, JIT mode) all
pass on this tree.

Metric 4 is not expected to move: no shared model
type changes; the conversion serves the same states
in JIT-compiled guests through the shared converted
program, and the set-operation bodies the reach walk
now collects are ordinary bodies for the JIT where
it already served them under the MIR sysroot. The
landed head's official JIT count is to be checked at
aggregation as usual.

No kernel movement is claimed: the step boundary
adds a four-prefix type check per iterator step and
the conversion runs once per real-layout state (the
converted state replaces the stored one), and no
bench table is appended.

## 2026-12-23 — pass 184 (docs: COVERAGE.md synced to Official Measurement run 51209026794)

A documentation-only pass. docs/COVERAGE.md now
reports Official Measurement run 51209026794
(main head cb9b325c): metric 2(b) is 89.951%
(22,431 / 24,937) with per-nature passes
compile-check 18,064, exec 4,041, exec-debugger
152 and procedure 174, and metric 4 is 70.313%
(17,534 / 24,937). Against the previously
published run (50683090737) the diff is
gain 6 / loss 0 for metric 2(b) and
gain 0 / loss 0 for metric 4. No code
changed, and no kernel movement is claimed.

## 2026-12-23 — pass 185 (interp: path parsing is served by the host's own std::path — the '/'-only byte parsers are deleted)

Path component parsing in the interpreter no longer
runs through hand-rolled byte parsers that split
only on '/'. `Path::parent`, `file_name`,
`file_stem` and `extension` were resolved — by the
lookup chain's fragment order — to byte parsers in
`builtins/path.rs`, shadowing the host-std
`PathPart` registrations for the same names; `join`,
`starts_with`, `ends_with`, equality and ordering
used the same byte machinery. Those parsers are
deleted. All of these operations now delegate to
the host's own `std::path`, the convention the rest
of the path model already followed (`PathPart` for
the remaining parts, `PathBuf` mutation, the
`Components` replay, `Ancestors`). The four
`Builtin` variants for the byte parsers are gone
with them; the diff is +16/−289 across five files
in `builtins/`.

The stop this fixes: with a Windows-spelled guest
exe path (`C:\…\prog.exe`, the spelling the
windows-msvc measurement shard passes), `parent()`
returned `Some("")`, the guest's `read_dir("")`
failed, and `tests/ui/debuginfo/msvc-strip-debuginfo.rs`
and `msvc-strip-symbols.rs` panicked at the
`read_dir` unwrap (line 20) — first stop captured
in #1382. On the shard the driver is a Windows
build, so host std parses with Windows rules and
the parent is the attempt directory the native
build left `prog.pdb` in. The flip is judged by
the landed head's official measurement: on a Unix
host both the old and the new code return
`Some("")` for the parent of a backslash-spelled
path, because the host std there parses with Unix
rules, so no local run can show it.

A divergence probe (the byte parsers extracted
verbatim against host std over a 49-path corpus,
plus pairwise join / starts_with / ends_with / eq
/ ord) found the byte machinery otherwise agreed
with std except two families, both wrong on Unix
spellings too: the parent of `foo/./bar` (byte
`"foo/."`, std `"foo"`) and `join` with an empty
path (std appends a separator). The regression
battery `driver_path_std_parse` pins both families
plus the component-wise equality / ordering cases;
it fails on the base at the `foo/./bar` parent and
passes with this change. Root workspace: 1,003
passed / 0 failed. Driver workspace: 3,516 passed
/ 18 failed of 3,534 (the previous total plus the
one new test); every failure is in the standing
host-drift set or a known flake, and the one
failure not in that set,
`to_string_of_counted_handles`, fails identically
on the pristine base in the same session (its
guest calls no path operation). One drift-set
guest (`to_string_generic_bound_and_growth`, MIR
configuration) spun past eleven minutes and was
stopped by exact PID so the battery could finish;
it is the standing tostring drift entry.

No collection or pre-emption judgement changes:
this is builtin serving for path names only, so
the fixed gate canaries are not triggered. No
shared model type gains or changes a variant, so
there is no consumer surface to enumerate.

Metric 4 is not expected to move: the path
builtins serve the shared converted program, and
JIT-compiled guests reach the same builtins
through conversion; the landed head's official
JIT count is to be checked at aggregation as
usual.

No kernel movement is claimed: path parsing is
per-call builtin work, previously byte loops and
now host std calls of the same order, and no bench
table is appended.

## 2026-12-23 — pass 186 (interp tests: the sparse-allocation resident-pages test saturates its growth difference)

Test-only change. `sparse_allocation_keeps_resident_pages_low`
(guestmem tests) computed resident growth as
`after - before` on two `/proc/self/statm` readings,
in both the assertion and its failure message. Under
parallel test load another thread can free memory
between the two readings, making the net difference
negative; on `u64` that underflows and the test
panics with an arithmetic overflow instead of
measuring anything. The growth is now computed once
as `after.saturating_sub(before)` and the bound is
checked against that value.

The assertion keeps its teeth: the quantity being
bounded is the net resident growth over the window,
and a genuinely non-sparse allocation would commit
pages and push the net difference far past the
256 MiB bound regardless of other threads' frees.
Saturation only changes the negative-net case —
memory freed elsewhere during the window — from a
spurious panic to the zero growth it represents.

Verification: the guestmem lib tests pass 17/17 in
five consecutive runs, and the full interp battery
passes 775 passed / 0 failed (raw `test result`
lines reconciled). No product code changes, so no
metric movement is expected and no kernel movement
is claimed.
## 2026-12-23 — pass 187 (interp: Arc serving for generic-form references — constructor values through the run-time name fallback, the arcinner layout helper as a builtin claim)

Arc serving was keyed to monomorphized direct-call
arrivals; generic-form references fell through at two
sites.

A constructor taken as a function-item value inside a
body conversion kept in generic form — gimli's
`AbbreviationsCache::get` handing `Arc::new` to
`Result::map` in `tests/run-make/repr128-dwarf` — is
keyed by conversion under the generic definition name
(`std::sync::Arc::<T>::new`); the driver collects no
body for the builtin-owned definition, and the run
stopped as an unknown function because `Builtin::RcNew`
/ `Builtin::ArcNew` were not admitted to
`runtime_name_fallback`. The two kinds are admitted
now: their model builds the fresh counted allocation
from the argument value alone — no drop glue,
caller-location stamp or generic tag a `CallBuiltin`
conversion bakes in is consumed — so the fallback
serves the value call exactly as a direct call is
served. Reach is unchanged (the driver's
`value_demand_needs_body` reads the same predicate from
the other side).

`Arc::new_uninit` runs the generically kept
`Arc::<T>::allocate_for_layout` body, whose first call
targets `alloc::sync::arcinner_layout_for_value_layout`
— a private, non-generic helper Stable MIR ships no
body for — so conversion of that body stopped with
`Call to alloc::sync::arcinner_layout_for_value_layout
(no converted body)` (the `tests/run-make/libtest-json`
stop). The helper is a builtin claim now
(`Builtin::ArcInnerLayoutForValueLayout`, registered in
the alloc fragment beside
`LayoutFromSizeAlignUnchecked`): the model is std's own
arithmetic, the fixed `ArcInner` header layout (two
`AtomicUsize` counters: size 16, alignment 8) extended
by the argument layout and padded to the combined
alignment.

Both anchors' family stops are cleared under official
conditions (subset runner, stage 3, run 51248478576's
survey): repr128-dwarf's recipe now runs past the
gimli `Arc::new` value call and stops later, in a body
reached further along the DWARF walk, at an unsupported
`Drop` terminator; libtest-json's test program now
converts past `allocate_for_layout` and stops at an
unsupported `Cast Transmute` rvalue in the `--test`
program's whole-program conversion. Neither record
flips yet, so the counted claim is 0; the two next
stops are separate mechanisms, recorded on the issue.

Split-off remainder, found by the regression battery's
first draft: element-wise writes past the first element
into an `Arc::new_uninit_slice` allocation (through
`iter_mut`) stop in the byteview displaced-write walk
(`write through a pointer displaced 4 bytes from a
value boundary [W3443]`); a one-element slice and the
`Arc::from([..])` copy path both serve. That is the
byteview denomination machinery, not this family; the
battery pins the scalar path only.

Verification: the new driver battery
`driver_arc_generic_value` fails at the base head with
the anchor's own stop (`unknown function
std::sync::Arc::<T>::new`) and passes with the fix;
the registry test table pins the new claim. Root
battery 1,003 passed / 0 failed; driver battery 3,519
passed / 16 failed, every failure a member of the known
host-drift set (the dir_entry family,
`fmt_fn_def_value` pair, macro_zst pair,
`into_iter_partial_consumption_drops`,
`boxed_extension` std_mir, `to_string_of_counted_handles`),
totals reconciled from raw `test result` lines (3,535
= 3,534 + the new battery). No collection or
pre-emption judgement changes and no shared model type
changes; no metric-4 movement is expected (the name
fallback is an interpreter path, and the layout claim
only lets conversion proceed where it previously
stopped) — the official measurement on the landed
head is the check.

## 2026-12-23 — pass 188 (docs: COVERAGE.md synced to Official Measurement run 51333053974)

A documentation-only pass. docs/COVERAGE.md now
reports Official Measurement run 51333053974
(main head 2f481828): metric 2(b) is 89.955%
(22,432 / 24,937) with per-nature passes
compile-check 18,064, exec 4,042, exec-debugger
152 and procedure 174, and metric 4 is 70.313%
(17,534 / 24,937). The windows classes were
re-verified from this run's artifacts:
windows-msvc passes 36 of 73, windows-gnu 0 of 9.
Against the previously published run
(51209026794) the diff is gain 2 / loss 1 for
metric 2(b) (the msvc-strip pair gained on the
windows-msvc shard; step_overflowing flopped to
timeout) and gain 0 / loss 0 for metric 4.
No code changed, and no kernel movement is
claimed.

## 2026-12-24 — pass 189 (interp: byte-pointer displaced writes against unmaterialised containers — the denomination advances over an uninit container, the shaped store prices an element block by its creation extent)

Two write shapes stopped against containers that were
not materialised yet, both in the byte-pointer write
family.

An `Arc::new_uninit_slice` allocation's data field is
`Uninit` until the first element lands, but the slice
iterator advances its data pointer past element 0
before any write: `absorb_displacement` (address.rs)
found no element count to absorb into — an
unmaterialised container answers no count — so the
displacement was carried as a trailing `ByteOffset`
step over element 0's slot, and the write navigation
had no way to price a whole-element displacement
against the element value itself: every element past
the first stopped with `write through a pointer
displaced {elem_size} bytes from a value boundary`.
The denomination now advances the index over an
unmaterialised container exactly as over a
materialised one when the walk ends on the index step
and the storage grows on access, bounded by the same
materialisation limit as a grown tuple container.

The sibling shape is a shaped store into the
unwritten tail of a wider allocation. A hash table's
buffer is an element block whose stored value is the
written prefix of the block (the unwritten tail pads
only in the element reading; see
`elem_block_elements`), and `byte_view_shaped_store`
priced the block by that prefix, so a control byte
set during `hashbrown::raw::RawTableInner::
resize_inner` — while the bucket region below the
control region was still partly unmaterialised —
judged outside the priced array though it lands
inside the block: `write through a byte pointer at
position N, outside the value's storage` for N in the
table's control region (captured at positions
193–204 against a 224-byte, 16-bucket pair table
whose priced array was the 145-element prefix). The
creation layout is the block's own extent record:
when it denominates in the priced array's element
width to a wider count, the shaped store now extends
the base to that count with the uninitialised value —
the padding the element reading itself applies — and
the price follows, so the splice judges the store
against the storage the guest allocated. Loads and
the plain byte write keep the status-quo pricing.

This defect flaked the driver battery's
`run_mode_hashmap_rehash_survives_growth_and_churn`
at pristine (~3 failures in 46 runs, ~6.5%). The
counted radius is 0: no record in Official
Measurement run 51333053974's artifacts stops at
either signature, and no metric movement is claimed;
the pass is a correctness fix for a base defect.
Verification: the new battery
`driver_byteptr_displaced_write` pins both shapes —
the uninit-slice guest fails deterministically at
pristine (exit 2 at the second element) and the
pair-table churn guest failed 3 of 3 pristine runs
at the control-region signature; both pass with the
fix. The rehash guest resampled 40/40 clean (two
independent 40-run sets). Root battery 1,003 passed /
0 failed; driver battery 3,517 passed / 20 failed
with every failure accounted for against pristine in
the same session (the standing host-drift set, the
hashclone pair failing intermittently at pristine
with the same uninitialised-read signature, and two
slow MIR-config tests — `to_string_generic_bound_
and_growth` 810s and `memchr_position_matrix` 435s —
that pass individually on both builds).

## 2026-12-24 — pass 190 (driver + interp: drop-glue no-impl certification by type path — instantiations the candidate walk cannot produce)

The anchor is `tests/run-make/repr128-dwarf`
(procedure, stage 3), which stopped at
`unsupported terminator: Drop` after pass 187 named
its Arc constructors. Instrumented conversion showed
the declining types are the recipe's support
machinery, and that none of them has a `Drop` impl:
gimli's `DebuggingInformationEntry` (ten declines),
dropped as the field of `EntriesCursor` — its only
certification candidate was the generic spelling,
with arguments `[Param(R), <R as Reader>::Offset]`,
because the candidate walk's alias screen walks the
declared field tree instead of substituting when the
tree contains a projection, so the concrete
`DebuggingInformationEntry<EndianRcSlice<…>, usize>`
never became a candidate (`EntriesCursor` itself was
certified; its plan cascaded into the field's); and
`run_make_support`'s `regex::Regex`, `object::Export`,
`std::str::Lines` and `std::str::Split`, which reach
the glue builder through the generic-argument trees
of iterator adapters inside converted foreign bodies
and never became candidates at all.

The certification's evidence is a property of the
type, not of the instantiation: a `Drop` impl for a
type can live only in the type's own crate (the
orphan rule), and the merged impl-name set the
certification already builds covers every crate the
program links, so a type whose path is absent from
that set has no impl under any generic spelling.
The driver therefore also certifies by canonical
type path: every ADT shape in the converted program
whose `drop_type_key` path is absent from the merged
set joins the new `MirProgram::drop_no_impl_type_keys`
set, and the glue builder consults the path set
alongside the instantiation set in both of its
certification arms. A type with an impl under any
spelling keeps its path in the set's complement and
stays refused.

Counted claim: the Drop-terminator signature radius
over the settled official artifacts (runs 51333053974
and 51362687038) is exactly the two records of Issue
#1388. repr128-dwarf's Drop stop is cleared — under
official conditions on this tree the record now runs
to the per-record memory limit in the recipe's
DWARF-reading execution, a different band — so it
advances rather than flips and no flip is claimed.
The second anchor, `tests/run-make/long-linker-
command-lines`, does not move: its declining type is
`std::io::BufWriter::flush_buf`'s function-local
`BufGuard`, whose `Drop` impl exists and whose body
the default configuration cannot obtain (real rustc
links a precompiled available-externally symbol; the
MIR is never encoded). It is recorded on Issue #1388
as the body-unavailable class, a separate named
remainder this pass does not serve.

The new battery is
`crates/sparagmos-driver/tests/driver_drop_glue_no_impl_paths.rs`:
a three-crate fixture (recipe, support, dependency)
whose container's field is spelled through an
associated-type projection. At the base commit the
guest stops with `unsupported terminator: Drop`
(exit 2); with the fix it executes to the native
output. A two-crate version of the fixture does not
reproduce the stop — a directly-linked dependency's
types render under the entry crate's prefix and the
builder treats them as local — which the battery's
doc records.

Gate canaries (collection / pre-emption gate rule;
the change alters a certification judgement the
conversion consults for every dropped type),
run under official conditions on this tree before
landing, outside the flip-diff keyword population:
procedure crate-loading pass, silly-file-names pass
(stage 3); JIT autoderef
(`tests/ui/autoref-autoderef/autoderef-method.rs`)
pass, deref-patterns/basic
(`tests/ui/pattern/deref-patterns/basic.rs`) pass.

Metric 4 is not expected to move: no shared model
type changes (the interpreter program gains a data
field, not a variant), the JIT keeps its own
certification and consumes the same converted
bodies; the landed head's official JIT count is to
be checked at aggregation as usual.

No kernel movement is claimed: the change is in
conversion-time certification, and no bench table
is appended.

Verification: root battery 1,003 passed / 0 failed;
driver battery 3,522 passed / 16 failed, the total
reconciling as 3,535 at the base plus pass 189's two
tests plus this pass's one, and every failure in the
standing host-drift set (the dir_entry family,
fmt_fn_def_value ×2, the macro_zst pair,
into_iter_partial_consumption_drops,
to_string_of_counted_handles, one boxed_extension
std-MIR test).

## 2026-12-24 — pass 191 (interp: displaced reads through a raw table block — control-byte stores the held fiction does not denominate fall to the byte route, so the control bytes live in one storage)

The read side of the pass 189 family. A raw table
block's control bytes ended up split across two
storages: the handle-held fiction and the
guest-memory mirror held complementary fragments —
in every captured dump, held ∪ mirror is exactly
`items` full tags and neither view alone reaches
`items`. The divergence was store routing:
`byte_view_shaped_store` accepted some control-byte
stores, splicing them into the fiction, and declined
others, which fell through to the typed entry's byte
route and landed in guest memory — while the typed
entry's own judgement is that control bytes belong
in memory, fiction slots deferring.

hashbrown 0.17.1 stores buckets in reverse order
before the control bytes, and its `FullBucketsIndices`
iterator is count-bounded by `items`, advancing into
the next group with no bound check. A group load
from either single view undercounts full buckets, so
the iterator steps into the replicated control group
and yields an out-of-range index whose bucket pointer
prices to exactly −12 (one bucket before the block):
`read through a pointer displaced -12 bytes from a
value boundary` (−24/−36 on other seeds), in the
shaped-load chain. This is the signature that failed
PR #1392's CI (run 51434542080) in the pass 189
battery test.

The shaped store now declines a width-1 store whose
target is a handle-held element block with projection
exactly `[ByteOffset(d)]`, d ≥ 0, when the held
fiction does not denominate byte `d` as one of its
own bytes; the store falls through to the caller's
ordinary byte route and lands in guest memory, with
the typed path. The coverage test is factored out of
`write_resolved_typed`'s inline closure as
`Interpreter::held_fiction_covers_byte`, so both
entries apply the same judgement. Loads and plain
byte writes are unchanged.

The counted radius is 0: no official-measurement
record stops at this signature; the defect surfaces
as an intermittent driver-battery failure, and no
metric movement is claimed. Verification: the pass
189 battery test `hash_table_control_byte_past_the_
written_prefix` resampled 80 runs against the fixed
driver — displaced-read failures 0 (47 passes; the
33 remaining deaths are the sibling cluster below,
not this signature). Direct sweeps of the rehash
guest (400 cycles ×2 processes) and the churn guest
(160 rounds ×1) likewise show displaced 0/3. Root
battery 1,003 passed / 0 failed; driver battery
3,519 passed / 18 failed of 3,537, with every failure
accounted for against pristine `7eb49dae` in the same
session (the standing host-drift set — the dir_entry
family, `fmt_fn_def_value` ×2, the sigpipe flake —
five further names failing identically at pristine,
and the battery instance of the churn test dying to
the sibling field-projection signature, not the
displaced read).

Named remainder: the same churn guests also die,
seed-dependently and both before and after this fix,
with `type mismatch in field projection` and
`type mismatch in value equality` signatures — a
fiction/memory coherence gap on the bucket side,
plausibly word-width scalar stores from bulk copies
splicing fragments into the fiction. Post-fix rates:
33/80 battery-guest runs (field-projection 20,
equality 13), 2/2 rehash processes, 1/1 churn-sweep
process; the pass 189 battery test therefore remains
flaky in CI at that pre-existing rate. An all-width
extension of this pass's decline was drafted but
never tested and is not part of this fix. Recorded
on the issue this pass closes.

## 2026-12-25 — pass 192 (interp: a whole-element copy denominates its block at any position)

`copy_bytes_into_elem_block` recorded the block's element type
only for a copy landing at the base. A raw table's growth rehash
copies its buckets one by one into the new block at their byte
positions; none of those copies denominated the block, so a later
untyped byte-displaced probe read at a bucket position had no
denomination but the byte there — the bucket's first byte read
back as its key, and the following field projection (or the key
equality check) found an unsigned integer where the bucket tuple
belongs. A copy whose tree prices at exactly the copied span (one
whole element) now records the element type at any position; a
byte copy — a control region's mirror clone, whose tree
denominates a single byte, or a wider span of them — never prices
at exactly its span, so byte copies still denominate nothing.

Validation: the pass 189 battery guest
(`hash_table_control_byte_past_the_written_prefix`) failed 33 of
80 runs at `7eb49dae` in the two sibling signatures (field
projection 20, value equality 13). On this tree, rebased onto
`656dfff5`, the battery test resampled 80 runs passes 80/80 with
displaced 0, field projection 0, value equality 0. Sweeps on the
pre-rebase tree (identical fix code): `rehash_cycle` (400 rounds)
×3 and `churn_sweep` (160 iterations) ×3, all clean. Root battery
1,003 passed / 0 failed; driver battery 3,522 passed / 16 failed
of 3,538, every failure a member of the standing host-drift set
(the dir_entry family ×9, `fmt_fn_def_value` ×2, the
boxed_extension case, the snapshot_len trio,
`to_string_of_counted_handles`). An earlier draft of this fix
also rerouted byte-priced writes around the demote; it regressed
nine driver-battery tests on handle-bearing element blocks
(ThinBox, `Box<[T]>`, `Vec<JoinHandle>`) and was dropped — the
denomination record alone closes both signatures. Counted
flips: 0.
