# CI and the pull-request workflow

All verification for this repository runs in GitHub Actions on
`ubuntu-latest`. Nothing is measured by hand on a dev host: the
official measurement is a workflow too.

## How work lands

1. A lane works on a branch, pushes it, and opens a pull request.
   Opening the PR is the lane's last step.
2. On the PR, two things report back:
   - the **CI** workflow's status checks (build, tests, corpus,
     script tests), and
   - the **Flip Diff** workflow's comment with the gain/loss result,
     when the lane asks for one (see below).
   A Codex review may also appear on the PR; it is enabled on the
   GitHub side, not by any workflow in this repository.
3. The integrator reviews the code, the CI results, and the Codex
   review, then merges PRs one at a time, in dependency order.
   Merged branches are deleted automatically.

## Workflows

### CI (`.github/workflows/ci.yml`) — per-PR verification

Runs on every pull request and on pushes to `main`.

- `build / test / fmt / clippy`: builds and tests the workspace
  (stable toolchain, plus Rust 1.100.0 for the harness's native
  oracle), runs the `scripts/` unit tests with pytest, and reports
  formatting and clippy as advisory (non-blocking) checks.
- `driver / corpus (Rust 1.100.0)`: builds and tests
  `sparagmos-driver` with Rust 1.100.0 + rustc-dev under
  `RUSTC_BOOTSTRAP=1`, builds the CLI, and runs the corpus
  measurement. The job fails unless every corpus case passes
  (metric 2(a), currently 47/47).

Both jobs appear as status checks on the PR.

### Flip Diff (`.github/workflows/flip-diff.yml`) — per-PR subset check

Compares the PR against its base over a topical population of the
metric-2(b) subset: the subset runner runs once with the base driver
and once with the head driver, and each record that flips is reported
as a gain or a loss (a record passes when its bucket is empty).

To request it, add a label named `flip-diff:<kw1+kw2+...>` to the PR
(the separator is `+` because label names cannot contain commas).
The keywords are matched as substrings of the test paths, so
`flip-diff:path+os-str+ffi` selects every record whose path mentions
one of them (a few hundred to a couple of thousand records is the
intended scale).

It can also be started manually from the Actions tab
(workflow_dispatch) with explicit keywords and a target: a PR number
(head and base are resolved from the PR), or a head ref plus a base
ref. The manual form measures branches that do not carry this
workflow file yet — the measurement scripts come from the ref the
workflow was dispatched on, and only the code under test comes from
the target ref. When a PR number is given, the result comment is
posted to that PR.

Keywords can also be requested with a `flip-diff keywords: kw1, kw2`
line in the PR body, for keyword sets too long for a label. A PR that
never mentions flip-diff and carries no flip-diff label skips the
measurement and passes. If the body mentions flip-diff anywhere, or
a label begins with `flip-diff`, but no keywords resolve — a
malformed line, an empty label tail — the job fails instead of
skipping, so a measurement that was asked for can never pass
unmeasured; keywords that resolve but match no record fail the same
way at the population step.

Results land in the job summary and as a comment on the PR. The job
does not fail on losses: some flips are known flakes, and whether a
loss blocks the merge is the integrator's call. Flip-diff runs are
serialised repository-wide (one at a time).

### Official Measurement (`.github/workflows/official-measure.yml`)

The full official measurement over the whole 24,937-record
denominator. Runs on every push to `main`, on a two-hourly
schedule, and on manual dispatch. The JIT pass (metric 4) runs
on push and schedule runs, and on dispatch runs when the
`run_jit` input is set.

- The survey (`scripts/rustc-subset-survey.py`) classifies the
  Rust 1.100.0 test suite; the source tree and the survey JSON are
  cached between runs.
- The driver is built once per host class per run (the `build`
  job for Linux x86_64, the `build-host` jobs for the other
  classes), with the driver crate's `measure` profile
  (`crates/sparagmos-driver/Cargo.toml`: the dev profile with the
  optimizer on; debug assertions and overflow checks stay enabled,
  so a check that panics under a plain `cargo build` panics here
  too). Every judging job downloads its class's binary as an
  artifact, so no shard compiles the driver and all shards of a
  class run the same build.
- The survey is split into shards
  (`scripts/ci-subset-tools.py shard`, round-robin over path order so
  shards are balanced), and each shard runs as one matrix job with
  `scripts/rustc-subset-run.py`. The metric-2(b) pass is cut into 12
  shards and the JIT pass into 4 by default (the dispatch inputs
  `shards` and `jit_shards`): the metric-2(b) pass carries the
  stage-3 and stage-4 records and is several times heavier. The metric-2(b) pass runs the
  runner with `--stages all`: stages 1 and 2, the stage-3
  procedure harness, which attempts the `procedure` records
  (run-make recipes — each recipe runs natively as the oracle, then
  under the driver with tool interception; the cargo suites
  `run-make-cargo` and `build-std` are out of stage-3 scope and
  recorded as not attempted, because their recipes drive cargo
  itself and cargo orchestration — workspace resolution,
  build-script and proc-macro processes, and the real compiler
  artifacts cargo consumes — is not modelled by the harness),
  except the records named in the runner's
  `STAGE3_CARGO_SHIM_RECORDS`, which are attempted under the
  convert-and-delegate shim described below, and the stage-4
  rustdoc harness, which attempts the
  `rustdoc-check` records (see "Stage 4" below). A second
  matrix repeats the pass with `--jit` for metric 4; the JIT
  pass attempts neither procedure nor rustdoc records (the
  runner never combines stages 3 or 4 with `--jit`), so they
  remain in metric 4's denominator as not
  attempted.
- Stage-1 and stage-2 program runs pass `--guest-process-host`
  to the driver: a guest's `std::process` children really start
  on the host (the interpreter's `Child` model is performed
  against live host children), and a child naming the guest's
  own executable -- or a byte-identical copy of it -- re-runs
  the guest program under the driver with the child's
  arguments, environment and working directory. Stage-3 runs
  configure tool interception instead and install no process
  host, and the JIT pass (`run-jit`) installs none either.
  The one stage-3 exception is the cargo-shim records (issue
  #359): their guest runs configure tool interception and the
  process host together — the interception is consulted
  first (the named compiler through the tool runner, the
  artifacts the run produced through the fallback), and a
  program neither claims, the recipe's cargo, is the host's
  to serve as a real process. That cargo runs with the
  driver as its `RUSTC_WRAPPER` (the driver's `rustc-shim`
  mode): for every compilation unit cargo performs, the
  wrapper converts the unit with the driver and appends its
  verdict to a side-channel file, then delegates to the real
  rustc, which produces the real artifacts the recipe's own
  assertions inspect. A cargo-shim record passes only when
  the native run passed, the guest run exits 0 (so the real
  cargo build the recipe drove succeeded on its own terms),
  and every unit in the side channel converted with nothing
  skipped; a unit that fails conversion fails the record
  even though the delegated build succeeded. The build-std
  members of this class additionally need the toolchain's
  rust-src component on the judging host, which the measure
  jobs install with the toolchain.
- Guest runs are bounded by the interpreter's step budget
  (`InterpConfig`'s default `max_steps`, 1e9 statements +
  terminators), which has no counterpart in compiletest --
  compiletest bounds a test only by wall clock. The budget is
  a safety bound against guests that never terminate, sized
  from measured demand (issue #399): the hungriest finite
  suite programs need ~2.8e8 steps
  (`tests/ui/range/step_overflowing.rs`), and the budget
  leaves ~3.6x headroom over that. In practice the runner's
  per-record wall-clock timeout is the operative bound: a
  guest whose per-step cost is high (hash-table-heavy code),
  or one that spins without reaching an interpreter
  scheduling point (a busy-wait on an atomic, a `try_recv`
  loop -- the cooperative thread model runs pending threads
  only where the running thread blocks), exhausts the
  timeout rather than the step budget, and is recorded as a
  timeout.
- The `rustdoc-check` records (1,735) are attempted by the
  stage-4 rustdoc harness for the rustdoc-html (802),
  rustdoc-ui (440), and rustdoc-json (194) suites (see
  "Stage 4" below). The remaining 299 -- rustdoc-js
  (79), rustdoc-js-std (68), and rustdoc-gui (152) -- are
  judged by host-side tooling even in compiletest itself: the
  js suites run the test's paired .js assertions under
  Node.js (`src/tools/rustdoc-js/tester.js`) against the
  search index the tested rustdoc generated, and the gui
  suite drives a headless browser through .goml scripts
  (the browser-ui-test npm package, installed with yarn and
  run under Node.js). The measurement workflow provisions
  none of that tooling (no Node.js setup, no browser, no npm
  install), and the judged artifacts must be generated by
  rustdoc running under Sparagmos in any case, so the runner
  records these suites as not attempted under their own
  buckets -- `not attempted (host JavaScript engine)` and
  `not attempted (host browser)` (issue #365). This records
  the current harness, not an unreachability claim: the
  suites become attemptable once the rustdoc execution chain
  produces the artifacts and the host tooling is wired in.
  The denominator is unaffected; all 1,735 stay in it as
  non-passes.
- The `exec` records of the `coverage` suite (108) are
  judged by stage 1 through a dedicated path. compiletest
  judges them by coverage output rather than by program
  output: the coverage-map mode compares the coverage-dump
  tool's output over the test's saved LLVM IR against its
  `.cov-map` snapshot, and the coverage-run mode compares
  the `llvm-cov` text report rendered from an instrumented
  run's merged counters against its `.coverage` snapshot.
  Every revision of every one of these tests keeps at least
  one of the two comparisons active, so no verdict reduces
  to the plain execution stage 1 judges elsewhere. The
  driver's coverage capture takes the compilation's coverage
  mapping from the compiler's own mono collection and
  coverage queries (encoded as LLVM's mapping writer encodes
  it); its `coverage-map` mode prints the mapping dump and
  its `coverage-run` mode executes the converted program in
  the interpreter -- which counts the physical counters as
  the guest's coverage statements execute, each statement
  attributed to the instance it was inlined from -- and
  prints the `llvm-cov` style report rendered from those
  counts. The runner compares both outputs against the
  snapshots under compiletest's own normalisation (issue
  #514). The JIT path produces no coverage verdict. The
  `coverage-run-rustdoc` suite's single record is judged the
  same way over a merged report: its verdict also runs the
  file's doctests under `rustdoc --test` with instrument
  coverage and merges their counters, so stage 1 runs the
  test compilation and each doctest compilation the pinned
  rustdoc's extraction describes as `coverage-run` counts
  dumps — a doctest compilation is presented to the compiler
  as a doctest source of the original file at rustdoc's line
  offset, so its regions land on the original file's lines as
  the native doctest binaries' do — and the driver's
  `coverage-merge` mode renders the one report from the
  merged dumps (a record an earlier compilation already
  carries under a different mapping contributes nothing to
  the merge, as in the native reader). The denominator is
  unaffected.
- A compile-check view whose compile-flags request printed
  output -- a `-Zunpretty` dump or a `--print` answer -- in
  the `ui`, `ui-fulldeps` or `crashes` suites is judged as a
  print invocation (issue #548). The driver captures the
  embedded compiler's stdout for the run
  (`--compiler-stdout`), the exit outcome is judged as for
  any compile-check view, and a passing verdict is refined
  by comparing the captured stdout against the view's
  `.stdout` snapshot under compiletest's normalization (the
  stage-4 machinery; an absent snapshot compares as empty).
  `//@ dont-check-compiler-stdout` views are exempt from the
  comparison by declaration, and the crashes suite is exempt
  because its verdict is the crash itself; a capture that
  was not produced fails the view rather than passing it
  silently. The driver's compiler callbacks set the
  session's trimmed-paths option for printing invocations,
  as the real rustc entry point does, so printed type names
  match rustc's own. One record's asserted output is a
  link-stage note the driver cannot produce
  (tests/ui/codegen/empty-static-libs-issue-108825.rs,
  `--print=native-static-libs` emits it while linking, and
  the driver never links): the record is judged by
  conversion completeness, the stage-2 contract that checks
  no stderr annotations for any record.
- A pretty-suite view is judged by its printed output the
  same way (issue #548): the conversion runs with the
  `-Zunpretty=<mode>` argument compiletest supplies and its
  compiler stdout captured, and a passing exit outcome is
  refined by compiletest's Pretty verdict -- for a
  `//@ pp-exact` view the captured output must equal the
  expected text (the named file, or the test source for a
  bare `pp-exact`), otherwise the printing must converge
  (a second printing round over the first round's output
  reproduces it), and unless the view declares
  `//@ pretty-compare-only` the printed source must then
  typecheck under conversion. A capture that was not
  produced fails the view rather than passing it silently.
- An executed run's verdict follows compiletest's own for the
  run (runtest/ui.rs): the run's exit must classify as the
  mode requires (run-pass: pass class, exit 0; run-fail:
  failure class, any exit in 1..=127 -- the class, not one
  fixed code: a test's `failure-status` directive constrains
  the compile phase's status only, and a sanitizer runtime's
  exit or a plain `process::exit(1)` is the same class as a
  panic's 101), the run's output must contain the test's
  `error-pattern` / `regex-error-pattern` directives (checked
  against the run's stderr, or its stdout followed by stderr
  under `check-stdout`), and the run's streams are compared
  only when the test declares `check-run-results` -- the one
  directive under which compiletest compares run output at
  all -- after compiletest's output normalization (path
  rules, the thread-id rule, the test's own
  `normalize-stdout` / `normalize-stderr` rules). A native run
  failing the class or pattern checks is a broken oracle for
  the record and is recorded as a native mismatch, not judged.
  Without `check-run-results` the streams are not compared:
  libtest's parallel completion order, thread interleaving
  and address-valued prints make a run's output
  non-reproducible in ways compiletest never judges. The
  guest's stderr reaches the judge on its own channel
  (`--guest-stderr-file`), apart from the driver process's
  diagnostics; the JIT run shares the driver's channel, so
  its check-run-results verdict compares stdout only. Both
  runs also receive `RUST_TEST_TMPDIR` (the attempt's temp
  directory), which bootstrap exports to the whole test
  process tree and tests read at run time.
- The run-fail exec records compiled with a
  `-Z sanitizer=...` flag (the `tests/ui/sanitizer` family)
  are attempted by no stage. compiletest judges them by
  the sanitizer runtime's own report on the instrumented
  binary -- its exit class and the diagnostic its
  `error-pattern` names -- and the instrumentation is
  LLVM-level: no MIR the interpreter executes carries it
  and the guest program is never instrumented, so no
  verdict reduces to plain execution. The runner records
  them as not attempted under the bucket
  `not attempted (sanitizer instrumentation)` (issue #532),
  the same shape as the coverage records above. The
  denominator is unaffected. The compile-check records of
  the same family whose views declare `run-fail-or-crash`
  rather than a run mode (the address, thread and CFI trap
  tests) are recorded under the same bucket by stages 1
  and 2: the verdict is the same sanitizer report awaited
  from the run, which neither a conversion outcome nor an
  uninstrumented execution can judge. A run-fail-or-crash
  view without a sanitizer flag keeps the generic
  verdict-needs-execution classification. A run-pass
  sanitizer test
  (the cfi family, memory-passing, dataflow) is judged on
  the instrumented program running clean, which plain
  execution reproduces, so those stay attempted.
- The `exec` records of the ui suite's `codegen/` subtree
  whose directive view carries `//@ known-bug:` (12 at the
  1.100.0 tag, all of the `equal-pointers-unequal` family,
  rustc #107975) are attempted by no stage. The test pins
  the codegen backend's current behaviour, which the
  directive itself marks as a bug; issue #529 proved
  natively that the behaviour is LLVM's unsound `icmp eq`
  fold over pointer addresses and that the converted MIR
  contains a genuine runtime equality the native binary's
  behaviour contradicts, so no execution of the converted
  MIR can reproduce it. The runner records them as not
  attempted under the bucket `not attempted (known-bug)`
  (issue #546), the same shape as the coverage and
  sanitizer records above; the denominator is unaffected.
  Exec known-bug records outside the subtree pin front-end
  behaviour the driver's embedded rustc reproduces by
  construction, so they stay attempted (two pass at this
  tag). Everywhere else the directive has no judging
  effect the subset performs: compiletest's only effect
  for it is waiving the expected-error annotation check
  in UI mode (and forbidding annotations there), a check
  stage 2 does not perform for any test and stage 4
  already mirrors where it does.
- An `//@ aux-bin:` file is built as compiletest builds it:
  after the test's auxiliary crates, into
  `auxiliary/bin/` of the attempt directory, with its own
  header's flags and environment -- including the auxiliary
  crates its own `//@ aux-crate:` / `//@ aux-build:`
  directives name, which are resolved and built for the bin
  (the on-broken-pipe bins name sigpipe_utils this way, a
  crate the test itself never declares). Both runs work in
  the attempt directory, so both spawn the same binaries.
  The runs' library path is compiletest's as well -- the
  sysroot lib dir, the target lib dir holding the shared
  std, and the attempt's auxiliary directory -- on the
  native run and on the driver process alike, whose host
  children load the same shared libraries. An auxiliary
  build's environment is the auxiliary file's own
  (`--aux-env-scrub`): the test's `//@ rustc-env:` variables
  ride the driver process's environment into the main
  conversion, where `env!` / `option_env!` read them, and
  are scrubbed from the driver's auxiliary builds, whose
  own `//@ rustc-env:` directives are applied after the
  scrub.
- The exec records whose mode is run-crash are attempted by
  stages 1 and 2 and judged by crash class, following
  compiletest's own classification of a finished run
  (runtest/ui.rs's RunResult): exit 0 is a pass-class run, an
  exit code in 1..=127 is a failure-class run, and death by
  signal or a code above 127 is a crash. The record passes
  when the native run classifies as a crash, the Sparagmos
  run classifies as a crash too, and the guest's stdout
  agrees with the native run's; when the native run does not
  crash, the record is not judged and keeps the
  native-expectation bucket, as a native mismatch does for
  the other modes. To make the classes distinguishable,
  the driver reports a guest crash with the exit code of
  the native death and a kind-specific `guest crashed`
  marker line: a guest panic that may not unwind
  (panic=abort, a nounwind assertion failure, a second
  panic while a panic is in flight) aborts with exit code
  134 and the marker `guest crashed: abort`, and a guest
  dereference of an unmapped address (a null or otherwise
  invalid pointer, the `mir/null`, `mir/alignment` and
  null/misaligned precondition-check families) segfaults
  with exit code 139 and the marker
  `guest crashed: segfault`, while an unwinding guest
  panic keeps exit 101 and a completed run keeps 0.
  The verdict requires that evidence, paired (the matching
  code with its own kind's marker on the driver's own
  stderr, which the runner preserves next to the guest's
  captured stderr): a crash-class exit code alone never
  passes, since a guest can produce one without crashing
  (a plain `std::process::exit(134)`), and the driver
  produces 134 only on the abort path and 139 only on the
  segfault path, so a mismatched pair and any other
  crash-class code are likewise judged as a crash that
  was not evidenced.
  A guest failure the interpreter cannot exhibit as a crash
  (a hook panic the interpreter unwinds where native code
  aborts, a conversion gap) fails under its own bucket; the
  verdict is never widened to cover it.
- The compile-check records of the `crashes` suite carry
  compiletest's crash expectation (runtest/crashes.rs): the
  compile passes the test exactly when the compiler process
  ends with an exit code other than 0 or 1, and no output is
  compared. The runner's crash judging implements exactly
  that condition, so these records are judged, not waived:
  the driver drives rustc only as far as Stable MIR, the
  internal compiler errors these tests reproduce live in
  later compiler phases, and a driver that converts the
  input or rejects it cleanly is recorded as failing the
  crash expectation (`no crash (converted successfully)` /
  `no crash (clean rejection)`) until the crash itself is
  reproduced. One evidence requirement refines the exit-code
  condition: exit 101 passes only when the output carries
  an internal compiler error, because the driver also exits
  101 when one of its own panics escapes the compiler run,
  and that driver-side abnormal exit is not a reproduction
  of the reference compiler's crash; such a record fails as
  `compiler crash not evidenced`, the same evidence rule a
  declared failure status of 101 and the run-crash verdict
  apply. Death by signal needs no further evidence: the
  compiler process crashing is compiletest's condition
  itself. Exit 2 never passes either: it is the driver's own
  named unsupported outcome (a compilation declined with a
  named reason), not a crash, so such a record fails as
  `no crash (driver unsupported)`.
- A failure-expecting compile-check test that declares the
  failure status it expects (`//@ failure-status: N`, scoped
  to the revision being judged) passes stage 2 on either of
  two grounds: the clean rejection (exit 1 with the driver's
  compilation-failure report), as for every failure-expecting
  test, or an exit status exactly equal to the declared one —
  the comparison compiletest itself makes, which the stage-4
  verdict applies to rustdoc tests as well. A declared crash
  status (101) additionally requires the crash evidence in
  the output (an internal compiler error), so the exit code
  alone never earns the pass; `//@ dont-check-failure-status`
  opts a test out of the declared-status ground. The tests
  this serves are the ones whose expected failure *is* a
  compiler crash the reference rustc also produces (the
  MIR-validator and known-bug ICE tests): the driver
  reproduces the reference compiler's crash, and the record
  judges that reproduction against the status the test
  declares for it.
- A compile-check view compiletest compiles in check mode
  (`--emit=metadata`: a UI view carrying `check-pass` or
  `check-fail`, a UI view with no pass/fail/run directive —
  compiletest's UI default is check-fail — or an incremental
  `cpass` revision) is judged on the metadata-visible
  verdicts only, unless the view's own compile-flags add an
  `--emit` kind beyond the analysis-level ones (metadata,
  dep-info): the added emit accumulates with compiletest's
  `--emit=metadata` and makes the reference compilation
  evaluate what a metadata-only compilation never reaches,
  so such a view keeps the full verdict chain. The reference check compilation never runs
  the monomorphization collector or code generation, so the
  driver's codegen-level verdicts — the collector walk's
  required-constant and `check_mono_item` findings, the
  duplicate-symbol, common-linkage, panic-runtime and
  LTO/prefer-dynamic verdicts, the unshimmed-intrinsic
  verdict, and the SIMD / atomic / layout body checks — are
  computed and printed as notes but do not fail the
  compilation; each was verified against the pinned compiler
  to stay silent under `--emit=metadata` while firing in a
  full build (issue #509). The runner passes
  `--compiletest-check-mode` for such views; build-mode
  views (build-pass / build-fail / run modes) and every
  other suite keep the full verdict chain.
- A failure-expecting compile-check test whose expected
  failure is the collector's missing-MIR error (an item its
  home crate did not encode optimized MIR for) is judged
  against the auxiliary crates the driver built for the
  record: those builds carry `-Zalways-encode-mir`, so
  their metadata encodes MIR a native build would have
  left out, and the walk replays the native encoding rule
  for them -- a metadata-only auxiliary build encodes
  nothing, and otherwise an item is reported only on
  conclusive evidence (demanded from a local body, not a
  trait impl item, under a non-public module). Prebuilt
  libraries and sysroot crates keep the truthful metadata
  answer, which the collector hook itself raises.
- Inside a stage-3 recipe run, the driver's tool interception
  answers the recipe's compiler invocations with its own
  conversion machinery and records each produced artifact
  (path, source tree, edition, crate type, the
  library bindings -- each pinned to the dependency tree
  the build bound -- and compilation options the producing
  invocation carried, the environment it ran under, and
  the directory it ran in),
  leaving a placeholder file
  at the artifact's path -- executable, for a binary -- so the
  recipe's file and spawn checks find it. When the recipe then
  executes a binary it produced earlier in the same run, the
  interception answers that too: the recorded program is run
  through the driver in run mode with the recorded bindings
  and options and the recipe's arguments, and the fabricated process
  outcome is the interpreter's exit code and output. The run
  is reconstructed from the producing invocation, not from
  the file system as it later stands: the conversion reads
  the recorded source tree (or its recorded snapshot, once
  the recipe has rewritten or deleted any of its files),
  the artifact a bare program name denotes is the one the
  invocation's own `PATH` search finds, the artifact a path
  denotes is the one whose recorded file identity (device
  and inode) the file now at that path carries -- so
  renaming one built binary over another makes the path run
  the replacement, and a path whose file no recorded
  identity matches is refused rather than answered with a
  stale program -- the program's
  argv[0] is the name the recipe invoked it under, the
  re-conversion runs under the producing invocation's
  compilation environment (so `option_env!` and its kin see
  the build's values), and the program itself runs under
  the environment its invocation carried, applied as a
  complete assignment once the conversion is done. That
  assignment travels to the run subprocess in a file
  created owner-only under an unpredictable name in the
  shared temporary directory, since it is the driver's
  whole environment, inherited credentials included. The
  program's stderr likewise travels through a channel
  file created owner-only under an unpredictable name,
  since a recipe's diagnostics can carry the same kind
  of contents. The re-conversion likewise runs in the
  producing
  invocation's working directory, so its relative
  compilation paths (a forwarded `--extern` path, a `-L`
  directory) denote the files they denoted at build time,
  and the program enters its invocation's directory once
  the conversion is done; a conversion that reads a
  snapshot remaps the snapshot's directory back to the
  recorded source's directory, so the program's `file!()`
  spellings stay the build's. The snapshot itself is
  materialised owner-only in the shared temporary
  directory -- it copies every recorded neighbouring file
  verbatim, private contents included, so neither its
  directories nor its files are readable by other
  accounts. A run through
  `Command::status()` inherits the recipe's streams, so
  the program's output stands in them in invocation
  order; a run through `Command::output()` collects it
  into the fabricated `Output` instead. This is a
  deliberate reading of "execute the built binary": what is
  judged is the program's input/output behaviour under
  interpretation, not native code generation -- the category
  these recipes belong to tests code generation, so a stage-3
  pass for such a recipe is weaker evidence than a native
  run-make pass. Recipes whose checks need the real artifact
  (native linking, object or DWARF inspection), recipes that
  run a program the run did not produce and no configured
  tool answer covers, and recipes that spawn a program no
  tool claim covers stay unsupported; a spawn of a program
  the interception claims is served as a deferred tool
  child (see the delegation boundary below).
- Two further answers complete the stage-3 interception.
  The recipe's rustdoc invocations -- the harness names the
  toolchain's rustdoc with `--rustdoc-program`, as it names
  the compiler with `--tool-program` -- are answered by
  running the real rustdoc program: rustdoc's own `main.rs`
  from the source tree, bound to the rustdoc artifact tree
  the stage-4 harness uses and located the way it locates
  it, executed by the driver in run mode with the recipe's
  arguments, environment and working directory; the nested
  run carries the run's own tool routing, so the
  compilations rustdoc itself spawns are answered by the
  nested run's interception. And a compiler invocation
  naming no input file is answered from the compiler's
  option parsing alone: the help family (`--help`, a bare
  invocation, `-C help`, `-Z help`, `-W help`,
  `-C passes=list`) is informational, answered by the
  conversion session as `--print` is; any other no-input
  invocation is put to the session over a scratch crate,
  whose failure is the invocation's own failure (an
  unrecognized option above all), and whose success leaves
  only the missing input to report, in the compiler's own
  words. A spawn of the host's `uname` is answered by
  running it: what it reports is a host fact of the kind
  the run already answers from the host.
- One class of intercepted invocation is not judged by
  conversion: when a recipe's compiler invocation carries
  an emit set that is dep-info alone, the real compiler
  answers it at its dep-info phase boundary -- it stops
  after parsing, macro expansion and name resolution, so
  the invocation succeeds exactly when the crate parses,
  expands and resolves, and diagnostics from type checking
  or any later phase (a type error, a borrow error) do not
  bear on it. The interception honours that verdict: when
  the conversion of such an invocation fails, the verdict
  is re-taken by a session run only to that same phase
  boundary (the driver's `--dep-info-verdict` mode), and a
  crate that resolves cleanly succeeds, producing the
  dep-info file and no primary artifact, as the real
  compiler does. An invocation carrying any further emit
  kind (dep-info with link or metadata included) keeps the
  conversion verdict, as the real compiler judges it in
  full. The cargo shim's side-channel verdicts are
  unaffected: they record the conversion verdict by design
  (see the cargo-shim paragraph above).
- The delegation boundary of the tool interception, stated
  once. The default answer is the driver's own: an
  intercepted compiler invocation is judged by conversion,
  its output files are the ones the interception plans,
  names and writes the way the reference compiler does
  (PR #1301; `tool_outputs`), its artifacts stand as
  placeholder files, and a binary the run produced is
  executed by running the recorded program through the
  driver in run mode (above). Against that default, the
  interception delegates to the real toolchain exactly
  where the answer is a function of a stage the conversion
  never reaches, or of the host itself:
  - a `--print` kind the real compiler computes only at
    its link stage (`--print link-args`,
    `--print native-static-libs`) is answered by a
    real-compiler run over the invocation's rebuilt
    dependency closure (`link_stage_run` in the driver's
    tool interception): the closure's members are rebuilt
    with the real compiler into a scratch directory, the
    real compiler then answers the invocation itself, and
    its exit code and both streams are the outcome
    verbatim (PR #1327). For an invocation over a source
    input the run is the build as well as the answer: the
    link it performs produces the invocation's outputs
    where the invocation spells them, and they are
    recorded under the build's own arguments (the print
    request is a report on the build, not part of its
    identity), so the recipe can bind and run them like
    any other build's. Every other `--print` kind keeps
    the conversion session's answer.
  - an invocation that asks for the linker's own messages
    (the `linker-messages` lint, in any of its spellings)
    is served by the same real-compiler run, and the
    link's own artifacts are the real run's outputs,
    placed as the guest spelled them (PR #1333).
  - a dep-info-only invocation whose conversion fails has
    its verdict re-taken at the real compiler's dep-info
    phase boundary (the bullet above), and a `-Zls`
    inspection is served by rebuilding the named crate
    with the real compiler and reporting its answer
    (`ls_inspection_run`).
  - the recipe's rustdoc invocations run the real rustdoc
    program under the driver, and a spawn of the host's
    `uname` runs it (both above).
  - a guest spawn of a host program -- an executable
    standing outside the run's own world (not under the
    invocation's working directory, the directory the
    driver runs the guest from, or the guest source's
    directory) -- is run for real when every argument
    naming a recorded artifact names one standing with
    its real bytes: what such a program reports about an
    artifact (an inspector over a produced library) and
    what it builds from one (a host compiler over a
    produced static library) are functions of the
    artifact's real bytes and the host's own tools, which
    no stage of the conversion reproduces. A program
    standing in the run's own world, and an invocation
    whose artifact operands stand as placeholders, are
    not delegated: they stay unsupported.
  - a guest spawn of a program the interception claims is
    served as a deferred tool child: the process model
    hands the guest a `Child` over real host pipes, the
    claimed invocation is deferred to the first
    observation of the child's end and runs over the
    stdin bytes the guest fed the child (the request
    carries them as `ToolRunRequest::stdin`), and a `-`
    input materialises as `rust_out.rs` in the
    invocation's own directory (PR #1342). A spawn of a
    program no claim covers is delegated only in the
    host-program case above: it otherwise stays
    unsupported.
  Nothing else is delegated. In particular, the cargo
  shim delegates artifact production to the real rustc
  but records the conversion verdict (above), and the
  process outcomes of produced binaries stay the
  interpreter's own exit code and output, as the stage-3
  bullet above describes.
- One stage-2 verdict is not the conversion's own either,
  but it is measurement adjudication, not delegation: it
  lives in the runner (`scripts/rustc-subset-run.py`), not
  in the driver's tool interception, and it serves no
  guest execution. For a sequential incremental record
  (the `incremental` bullet below), the pinned rustc also
  compiles every revision natively, in declaration order,
  over its own shared incremental directory, with
  compiletest's arguments -- the view's compile-flags, the
  revision `--cfg`, the sequence-wide lint levels, the
  auxiliary crates built natively, compiletest's
  `-C prefer-dynamic` and its emit for the revision kind
  -- so the native chain's dep graph advances in lockstep
  with the conversion chain's. The chain is consulted for
  exactly one failure shape: a revision whose conversion
  failed and whose every error is a dep-graph clean/dirty
  assertion error (`dep_graph_assertion_failure`). Such a
  failure is not a judgement of the test: the conversion
  chain's graph is demand-shifted (conversion forces MIR
  bodies for every definition in the crate; the reference
  compilation forces them only for the items its own
  demand reaches), so the assertions' coloring under
  conversion reports the harness's demand pattern, in
  either direction. The native chain's outcome for the
  revision is the verdict: the revision passes when the
  native outcome matches its expectation, and fails with
  the native compilation's first error when it does not.
  When the native session cannot be run at all (an
  auxiliary build failed, or the compile timed out), the
  revision is withheld -- not attempted, under the bucket
  `out of stage-2 scope (incremental dep-graph assertions)`.
  Nothing else is adjudicated: a failure carrying any
  non-assertion error keeps the conversion verdict, the
  conversion itself is unchanged (the native chain's
  products are never used), and no other stage's verdict
  is re-taken this way.
- Metric 3 runs in its own job (`metric3`), alongside the shards:
  `scripts/std-coverage.py --survey-json` takes the stage-1
  candidates (exec, single-file, ui / ui-fulldeps) from the survey
  instead of from the merged results, since the predicate reads only
  properties the survey classifies. The aggregate job publishes the
  value only after `scripts/ci-subset-tools.py check-candidates` has
  asserted that the measured candidate set is exactly the one the
  merged metric-2(b) results define.
- The aggregate job merges the shard results
  (`scripts/ci-subset-tools.py merge`; aggregates are recomputed from
  the merged records), checks and adds the metric-3 result, and
  publishes metrics 2(b), 3, and 4 to the job summary. It runs no
  toolchain or build. The merged result JSONs are kept as run
  artifacts.
- The denominator is asserted at merge time, not taken from the
  merged records: both merges (metrics 2(b) and 4) run with
  `--expect-total 24937`, the per-nature expectations
  (`exec` 4,149; `procedure` 551; `exec-debugger` 170;
  `compile-check` 18,332; `rustdoc-check` 1,735), and `--survey`
  pointing at the survey the shards were cut from. The merge fails
  without writing output when the survey's total or per-nature
  counts, or the merged records' total or per-nature counts, differ
  from the expectations (survey counts exclude its `env_excluded`
  tests, as the denominator definition does), so a survey
  regenerated through the cache with a different population cannot
  silently become the official denominator. Attempting the
  procedure records through stage 3 changes no count here: the
  denominator stays 24,937 and `procedure` stays 551. The same
  holds for stage 4: the denominator stays 24,937 and
  `rustdoc-check` stays 1,735.
- Environment applicability is judged per host class (issue
  #517). The metric-2(b) pass partitions the survey by host class
  (`scripts/ci-subset-tools.py partition`, run by the prepare
  job): each record is assigned to the first class whose host
  model admits it, evaluating the record's headers with the
  runner's own applicability code under that class's host
  profile -- the target's cfg condition set and compiletest's
  target rules for it, with the target-spec facts taken from the
  pinned toolchain's own spec document and the live-probe facts
  taken as satisfied (a satisfied probe can only keep a record
  attemptable, never exclude it, so no record the Linux host
  attempts is moved away, and the judging host's runner
  re-evaluates the probes for real). The classes are disjoint
  and cover the survey exactly once -- the partition command
  refuses to write output otherwise -- so the aggregate's
  denominator assertion (24,937 with the per-nature split) is
  unchanged and no record is double-counted or dropped. Records
  no enabled class admits stay in the first class (Linux
  x86_64) as the residual class and keep the verdict its runner
  gives them today (bucket `out of environment`, with the unmet
  condition as the reason; a condition that cannot be decided
  is `not attempted (unevaluatable condition)`).
- The enabled classes are `linux-x86_64` (the `measure` shards
  on `ubuntu-latest`) and, as the `measure-host` jobs,
  `linux-aarch64` (`ubuntu-24.04-arm`), `windows-msvc`
  (`windows-latest`) and `windows-gnu` (`windows-latest`);
  each class is a separate
  `build-host-<class>` / `measure-host-<class>` job pair, and
  runs with a driver its own build job builds natively on the
  class's runner and the runner's host model selected through
  `SPARAGMOS_HOST_TARGET`. A class's measure jobs need only
  that class's build job, so one class's build failure leaves
  the other classes' judging untouched; the aggregate still
  requires every class's measure jobs to have succeeded, so a
  class that went unjudged fails the run's publication instead
  of dropping out of the denominator. The darwin classes are
  not enabled: no macOS runners judge records, so a record
  only a macOS host model admits falls to the residual
  `linux-x86_64` class and is recorded out of environment
  there (the partition still covers the survey exactly once,
  so the denominator is unchanged). On the current survey
  the partition assigns 56 records to `linux-aarch64`, 73 to
  `windows-msvc` and 9 to `windows-gnu`. Every other record
  stays in the Linux class.
  The host jobs do not restore the rustdoc artifact tree (it is
  a Linux-built tree), so a class record whose stage 4 needs it
  records the same not-attempted verdict the Linux jobs record
  on a cache miss. Metric 4 and metric 3 are not partitioned:
  they run on the Linux host over the full survey (the JIT
  lowers x86_64 machine code, and metric 3's candidate
  predicate reads only survey-classified properties).
- What no host class changes: conditions that are not host
  properties. The pinned official Rust 1.100.0 release toolchain
  (stable channel, by its own version string; the release build
  configuration) is the same build on every runner, so the
  nightly channel, a rustc built with debug assertions, Enzyme,
  and offload support fail identically on all of them, as do the
  runner-configuration conditions (wasmtime, clang-based
  tests). Conditions that name a compilation target rather
  than an execution host (the wasm32 and nvptx64 families,
  32-bit and other non-hosted targets) are likewise not host
  cases: compiletest matches them against the target, and they
  belong with cross-target support. `ignore-auxiliary` is not a
  host case either: compiletest registers the `auxiliary`
  condition as unconditionally true, so a file carrying it is
  never run as a test on any host -- it is a module input to
  another test, which carries its own record -- and its record
  is classified out of environment. Every class defined in
  the runner's host profiles and in the partition rule has
  jobs. The `windows-gnu` class's host model is the pinned
  toolchain hosted on the gnu target (a MinGW-hosted rustc;
  the gnu toolchain is self-contained, linker included), so
  its `windows-latest` jobs install that toolchain through
  the toolchain action's non-host install -- their install
  steps name the gnu-hosted descriptor -- instead of
  the runner's native MSVC-hosted toolchain, and a step
  asserts the gnu-hosted toolchain is the default before any
  judging, so the class cannot be silently judged by the
  MSVC host (issue #517).
- Auxiliary crates are built the way compiletest builds them:
  with the test's own compile arguments, which carry the
  revision's `--cfg` for a revised test (an incremental test's
  auxiliary crate selects its revision's definitions through
  `#[cfg(rpass1)]` / `#[cfg(rpass2)]`; the runner stamps the
  revision onto each auxiliary spec and the driver forwards it
  to the auxiliary build as `--cfg`), and a proc-macro
  auxiliary chain links the same native test-helpers library
  the native auxiliary builds link. A test whose header
  combines `add-minicore` with `run-pass` is not attempted:
  compiletest itself panics on the combination when parsing
  the directives (`add-minicore` cannot be used to run the
  test binary), so the file is never compiled — the one suite
  file with both is a should-fail self-test of that rejection.
- The `incremental` suite's records (180) are judged per
  revision like other compile-check records, except where a
  verdict is defined over state carried between compilation
  sessions. Those revisions run as sequential conversion
  sessions over one shared incremental directory -- the
  directory compiletest chains its own sessions through --
  with one check-mode lint level set for the whole sequence,
  when the state takes a form the sessions reproduce:
  `#[rustc_clean]` / `#[rustc_dirty]` assertions on items of
  the test file itself, which the driver's embedded rustc
  checks at session finalization (`check_clean_annotations`,
  run from `save_dep_graph`) against the dep graph loaded
  from the previous session, and a compile-flags assertion
  that the previous session's cache is loaded at startup
  (`-Zassert-incr-state=loaded`), which the shared directory
  satisfies by construction. A revision whose compilation
  fails and whose every error is a dep-graph clean/dirty
  assertion error is adjudicated by the native chain the
  measurement-adjudication bullet above describes -- the
  conversion chain's graph is demand-shifted, so its
  coloring reports the harness's demand pattern rather
  than the test -- and only when the native session
  cannot be run is the revision withheld, not attempted,
  under the same bucket as the partition records below.
  Records carrying a codegen-partition
  assertion (`#![rustc_partition_reused]` /
  `#![rustc_partition_codegened]`, in the test file or in an
  auxiliary crate) are not attempted under the bucket
  `out of stage-2 scope (incremental dep-graph assertions)`:
  rustc checks the assertion when a session codegens,
  against the work products the previous session's code
  generation persisted (which codegen units were reused,
  which were re-codegened), and a conversion session never
  codegens -- measured on
  tests/incremental/change_private_fn, its sessions persist
  the dep graph and the query cache but no reusable work
  products (the work-products file records none and no
  object files are written), and a copy of the test whose
  partition assertion is falsified still converts cleanly,
  so a conversion verdict would report nothing about the
  assertion. The prerequisite is a session mode that
  codegens incrementally and persists real work products
  across the sequence. A dep-graph assertion inside an
  auxiliary crate is likewise not attempted: the runner
  hands auxiliary crates to the driver per conversion and
  does not chain the auxiliary crate's own sessions. The
  denominator is unaffected; these records stay in it as
  non-passes (issue #383).
- The cached source tree's sparse checkout additionally includes
  `src/tools/run-make-support`, `src/build_helper`, and
  `src/rustdoc-json-types` (the prepare job widens it before the
  cache is saved): the stage-3 harness extracts those sources from
  the tree to build run-make-support. It also includes `src/etc`
  (run-make-support's `htmldocck()` helper executes
  `src/etc/htmldocck.py` from the source root) and
  `src/librustdoc/html/static/css` (read directly by the rustdoc
  themes recipe); without them those recipes fail on the native
  side of stage 3. It also includes `src/tools/jsondocck`,
  `src/tools/jsondoclint`, and `src/tools/rustdoc`: the stage-4
  harness extracts `htmldocck.py` and the jsondocck /
  jsondoclint sources from the tree and runs the guest rustdoc
  from the tree's `src/tools/rustdoc/main.rs`. The survey itself
  is unaffected — it reads only `tests/` and the
  compiletest / bootstrap sources.
- The stage-3 recipe environment carries
  `DOC_RUST_LANG_ORG_CHANNEL` (`https://doc.rust-lang.org/` plus
  the pinned version, matching what bootstrap exports for
  compiletest on the stable channel): `htmldocck.py` refuses to
  start without it.

- Tier-3 target std completion (Issue #516): the toolchain
  install carries every target rustup distributes for 1.100.0
  (119 triples), but a record whose compile-flags name a
  tier-3 triple with no prebuilt std in the channel would
  still be refused by the runner's installed-target screening
  (`installed_targets()` in rustc-subset-run.py scans the
  sysroot). For the triples in `scripts/build-tier3-std.py`'s
  table, the judging jobs (here and in flip-diff) build the
  std from source with the pinned compiler itself
  (`-Z build-std` over the toolchain's own rust-src, under
  RUSTC_BOOTSTRAP=1, in the release profile) and install the
  rlibs into the sysroot before the run; the installed
  directory is cached between runs. The std must come from
  the pinned compiler: rustc refuses rlibs whose metadata
  another compiler version produced. Judging is unchanged --
  a record that becomes attempted is judged by the existing
  stage-2 rules, and a core-only triple's ceiling is honest:
  a test file that uses std fails at the guest compile on
  its merits. The table's OS triples (the linux
  gnu/musl/uclibc family across aarch64, csky,
  mips/mipsel/mips64/mips64el and the mipsisa r6 variants,
  sparc linux, hexagon musl, powerpc gnuspe and powerpc64
  AIX, riscv32gc linux, fuchsia, hermit, the Apple
  ios/watchos/darwin/tvos triples (including the arm64e,
  arm64_32 and x86_64h variants), the windows family
  (uwp windows-gnu and windows-msvc, win7 gnu/msvc, the
  thumbv7a windows-msvc pair and pc-cygwin),
  wasm64) are built with the full `core,std,panic_unwind`
  set; its remaining triples with `core,alloc` -- the
  bare-metal family (aarch64 trusty and both v8r float
  variants, amdgcn, avr, bpf, msp430, the arm/mips/mipsel/
  riscv -none targets, s390x none-softfloat, sparc-none,
  the kmc-solid_asp3 triples, nintendo-switch-freestanding,
  teeos, rtems, the hexagon none/qurt pair, sony-ps3,
  risc0-zkvm, the riscv nuttx-elf/xous-elf bare-metal
  forms, thumbv6-none, vex-v5, x86_64 linux-none and
  trusty, and the xtensa esp32s2/esp32s3 none-elf pair)
  and the OS triples whose full std does not build with
  this compiler (m68k linux, which fails inside its LLVM
  backend, the helenos and managarm-mlibc families,
  lynxos178 and i686-pc-nto-qnx700). xtensa-esp32-none-elf stays outside the
  table: its backend cannot build even core. Two entries
  (amdgcn-amd-amdhsa, avr-none) are built for a pinned
  `-C target-cpu` -- gfx900 and atmega328p, the cpus the
  records naming those triples themselves specify --
  because those targets refuse to compile at all without
  one; a record naming a different cpu for them fails the
  guest compile with a target-cpu ABI mismatch. The
  table also covers every triple named by the all-targets
  census records targets-macho.rs and targets-pe.rs, so
  those two records are attempted. Of the 136 further
  triples targets-elf.rs names, the table covers the 40
  whose largest buildable set is `core,alloc` and the
  first 40 of its 95 full-set triples in alphabetical
  order (the aarch64, aarch64_be, armeb/armv4t/armv5te/
  armv6/armv7, csky and i586/i686 families, through
  i686-unknown-netbsd, built with the full
  `core,std,panic_unwind` set); its remaining 55 full-set
  triples are deferred because together with the entries
  already cached they would exceed the repository cache
  budget, so the remaining blocked compile-check records
  are the three naming xtensa-esp32-none-elf and
  targets-elf.rs itself. The measure-host jobs do not run this
  step; the table's triples are judged in the Linux class.

### Stage 4 (the rustdoc harness)

Stage 4 attempts the `rustdoc-check` records (1,735) for the
suites that need no JavaScript or browser environment:

- `rustdoc-html` (802): the pinned rustdoc documents the test
  file (compiletest's `document()`), and the tree's own
  `src/etc/htmldocck.py` checks the generated HTML.
- `rustdoc-json` (194): `document()` with `--output-format
  json`, then the tree's own `jsondocck` and `jsondoclint`
  check the produced JSON. Both tools are built once per job
  from the tree's sources, against a `Cargo.lock` cut from the
  tree's own lock (their crates.io dependencies are pinned by
  the tree; a fresh resolution would drift to incompatible
  versions).
- `rustdoc-ui` (440): the pinned rustdoc compiles the test file
  with compiletest's UI argument set; the verdict is
  compiletest's UI verdict (pass/fail mode and failure status,
  snapshot compare of the rendered diagnostics, `//~`
  annotations, error patterns). A `rustdoc-ui` record
  declaring `build-fail` is recorded as out of stage-4 scope:
  compiletest's build-fail prerequisite is a check build
  (`--emit=metadata`) that must pass while the judged build
  fails, a distinction that exists only for rustc --
  compiletest passes no `--emit` to rustdoc, and rustdoc
  rejects the flag -- so the mode has no prerequisite run to
  judge against for rustdoc.

The `rustdoc-gui`, `rustdoc-js`, and `rustdoc-js-std` suites
(299 records) run in a browser / JavaScript environment; stage 4
records them as out of scope with that reason, in the
denominator (Issue #365 tracks the environment).

The native rustdoc run is the oracle: a record whose native run
does not satisfy compiletest's rules for its suite is a plain
failure. Only when the native side passes does the guest side
run — rustdoc itself, converted and executed by the driver from
the rustdoc artifact tree (`scripts/build-rustdoc-artifacts.sh`;
`docs/RUSTDOC-ARTIFACTS.md`). The guest program is the same for
every record and its conversion does not depend on the record's
input, so the harness measures the guest's startup once per job
with a `--version` probe and attributes the outcome to each
record whose oracle passed: while the rustdoc execution chain
stops during startup, those records are `unsupported` with that
measured reason; once the probe passes, each record's guest run
is made for real and judged by the same rules.

Failure buckets follow the rule of the other stages: a judged
failure never carries the empty bucket (the pass arithmetic
counts an empty bucket as a pass). A native-side failure is
bucketed `native rustdoc failure`; a guest failure is bucketed
by what mismatched -- `exit-code mismatch` for the run's exit
status, `stdout mismatch` for a rustdoc-ui snapshot,
annotation, or pattern mismatch, and `output mismatch` for a
rustdoc-html / rustdoc-json checker failure over the guest's
output directory.

The artifact tree is not built inside the measurement jobs:
building it compiles the whole compiler-crate closure from
source (the tree is ~1.9 GB), which does not fit the prepare
job's budget. The measure jobs restore it from a dedicated
cache (`rustdoc-artifacts-1.100.0-v1`) into
`.ci/rustdoc-artifacts-1.100.0` and point the runner at it with
`SPARAGMOS_RUSTDOC_ARTIFACTS`. Until that cache is populated,
official runs record each oracle-passing record as not
attempted with the reason "rustdoc artifact tree unavailable" —
the measured state of that environment, in the denominator.
Local runs use the tree at `~/rustdoc-artifacts-1.100.0` (or
`--rustdoc-artifacts`) and record the guest's measured startup
outcome the same way.

## Hosted-runner calibration

Hosted runners are smaller and slower than the dev host (4 vCPU,
16 GB class), so the measurement workflows:

- run the subset runner with `--jobs 2`;
- raise the runner's per-record timeouts through environment
  variables: `SPARAGMOS_NATIVE_COMPILE_TIMEOUT=240`,
  `SPARAGMOS_DRIVER_TIMEOUT=240`, and
  `SPARAGMOS_CONVERT_TIMEOUT=240` (and
  `SPARAGMOS_NATIVE_RUN_TIMEOUT=60`), where the runner's built-in
  defaults -- the conditions of the manual `both`-series
  measurements on the dev host -- are 60-second class
  (compile 60, driver 60, convert 60, run 30). The raised values
  are a calibration for the slower hosted CPUs, nothing more: a
  record near the timeout boundary can pass in CI and time out
  under the `both`-series conditions, or the reverse. The official
  values published by CI are therefore not a same-conditions time
  series with the `both` series, and the two are not mixed when
  comparing measurements over time;
- stage-3 records use the runner's built-in timeouts under both
  the dev-host and CI conditions (300 s for the native recipe
  compile and for the native recipe run, 600 s for the driver run,
  1800 s for the one-time run-make-support build per job); they are
  not raised through the `SPARAGMOS_*_TIMEOUT` variables;
- stage-4 records likewise use built-in timeouts (240 s for a
  native rustdoc run and for the one-time per-job startup probe,
  1800 s for a guest run, 1200 s for a checker-tool build);
  `SPARAGMOS_RUSTDOC_TIMEOUT` and its siblings can raise them,
  but the workflows do not;
- bound every driver subprocess's resident memory: the runner
  polls each driver process tree's RSS while it runs and kills
  the tree when it crosses `SPARAGMOS_DRIVER_MEM_LIMIT_MB`
  (built-in default 5120 MB; the workflows do not raise it),
  recording the record as that record's own failure with bucket
  `memory limit` and a reason naming the bound. The per-record
  timeouts cannot express this bound: a driver that balloons
  faster than its timeout (Issue #480's debugger session grew
  at ~190 MB/s against a 240 s timeout) exhausts the hosted
  runner's 16 GB and kills the whole shard job (Issue #483).
  The runner's incremental results snapshots bound how much
  judged work such a kill loses, but the shard still has to be
  re-run to complete. The bound sits at
  roughly twice the largest legitimate driver RSS measured
  (~2.6 GB for a stage-4 guest run), and two `--jobs` slots at
  the bound plus the native side and the runner stay inside
  the 16 GB runner. Only driver subprocesses are bounded; the
  native oracle's compiles and runs are the reference
  toolchain's own and are not the runner's to cut off. The
  bound is on RSS, not address space: the driver's virtual
  size is ~10 GB at startup, so an address-space cap tight
  enough to matter would stop it spawning its own threads;
- in the official measurement, run the driver built with the
  `measure` profile (optimized, with the dev profile's debug
  assertions and overflow checks; flip-diff still compares two dev
  builds, so its base and head stay like for like). Like the
  raised timeouts, this only changes how fast a record runs, and so
  which records near a timeout boundary finish in time; official
  values from runs before and after the switch are not a
  same-conditions series either;
- cache the Rust source tree, the survey, and cargo build outputs
  (the hosted image's disk has ample room for the toolchain and the
  tree, so no preinstalled software is removed first);
- give every job an explicit `timeout-minutes` below the 6-hour
  hosted limit.
