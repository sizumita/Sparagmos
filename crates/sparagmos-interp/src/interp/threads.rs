//! Guest threads and the cooperative scheduler.

use super::*;
use crate::error::{InterpError, InterpResult};

use crate::value::{PanicPayload, RefTarget, Value};

impl<'a> Interpreter<'a> {
    pub(crate) fn jump(frames: &mut Vec<Frame>, body: &Body, target: BasicBlock) -> InterpResult<()> {
        if target.0 >= body.blocks.len() {
            return Err(InterpError::UnknownBlock {
                func: body.name.clone(),
                block: target.0,
            });
        }
        let frame = frames.last_mut().expect("frame");
        frame.block = target.0;
        frame.stmt = 0;
        Ok(())
    }

    /// The error for touching a static that has no storage: its
    /// initializer constant was never evaluated, so there is no
    /// seeded value to read or write. (Every reference to a static
    /// carries its initializer and seeds the store when evaluated,
    /// so this is unreachable for driver-produced programs.)
    /// The id of the thread whose code is currently executing.
    pub(crate) fn current_thread_id(&self) -> u64 {
        self.current_thread.get()
    }

    /// Set the park token of the thread `id` (the model of
    /// `Thread::unpark`): a later `park` / `park_timeout` of
    /// that thread consumes it instead of waiting; repeated
    /// unparks coalesce into the one token, as in std.
    pub(crate) fn set_park_token(&self, id: u64) {
        self.park_notified.borrow_mut().insert(id);
    }

    /// Take the executing thread's park token, reporting
    /// whether it was set (the consumption at the heart of
    /// `std::thread::park` / `park_timeout`).
    pub(crate) fn take_park_token(&self) -> bool {
        self.park_notified
            .borrow_mut()
            .remove(&self.current_thread_id())
    }

    /// Whether the currently executing thread may end its
    /// activation as a suspension (see
    /// [`InterpError::Suspended`]): only a spawned thread
    /// driven by `run_thread` from its own frames — not the
    /// entry thread, and not code running inside a detached
    /// synchronous drive (`sync_nesting > 0`), whose host-side
    /// continuation a suspension would lose.
    pub(crate) fn suspend_permitted(&self) -> bool {
        self.current_thread.get() != 1 && self.sync_nesting.get() == 0
    }

    /// Register a spawned thread: the callable is captured, not
    /// run. Returns the new thread's id.
    pub(crate) fn spawn_thread(&self, callable: Value) -> u64 {
        let id = {
            let mut next = self.next_thread.borrow_mut();
            let id = *next;
            *next += 1;
            id
        };
        self.threads.borrow_mut().insert(
            id,
            ThreadSlot {
                name: None,
                stack_limit: None,
                callable: Some(callable),
                hook_results: Vec::new(),
                inherited_hooks: Vec::new(),
                parked: None,
                outcome: None,
            },
        );
        // A fresh thread is pending: its callable can still
        // be activated (see the `pending_threads` field).
        self.pending_threads.borrow_mut().insert(id);
        id
    }

    /// Register a spawn hook for the currently executing thread
    /// (see the `SpawnHookAdd` builtin): hooks run in reverse
    /// registration order at spawn time.
    pub(crate) fn register_spawn_hook(&self, hook: Value) {
        self.spawn_hooks
            .borrow_mut()
            .entry(self.current_thread_id())
            .or_default()
            .push(hook);
    }

    /// The spawn hooks registered for the currently executing
    /// thread, in registration order.
    pub(crate) fn spawn_hooks_snapshot(&self) -> Vec<Value> {
        self.spawn_hooks
            .borrow()
            .get(&self.current_thread_id())
            .cloned()
            .unwrap_or_default()
    }

    /// Attach the child-side spawn-hook results and the inherited
    /// hook list to a freshly spawned thread's slot.
    pub(crate) fn set_thread_hook_results(
        &self,
        id: u64,
        hook_results: Vec<Value>,
        inherited_hooks: Vec<Value>,
    ) {
        if let Some(slot) = self.threads.borrow_mut().get_mut(&id) {
            slot.hook_results = hook_results;
            slot.inherited_hooks = inherited_hooks;
        }
    }

    /// Discard a freshly spawned thread that never started (a
    /// spawn hook panicked on the spawner, so std never creates
    /// the thread).
    pub(crate) fn discard_thread(&self, id: u64) {
        self.threads.borrow_mut().remove(&id);
        self.pending_threads.borrow_mut().remove(&id);
    }

    /// Record the name a `std::thread::Builder` gave the thread
    /// `id` (see `Builtin::ThreadBuilderSpawn`).
    pub(crate) fn set_thread_name(&self, id: u64, name: Option<String>) {
        if let Some(slot) = self.threads.borrow_mut().get_mut(&id) {
            slot.name = name;
        }
    }

    /// Record the stack budget a `std::thread::Builder` set for
    /// the thread `id` with `stack_size` (see
    /// `Builtin::ThreadBuilderSpawn`).
    pub(crate) fn set_thread_stack_limit(&self, id: u64, limit: Option<u64>) {
        if let Some(slot) = self.threads.borrow_mut().get_mut(&id) {
            slot.stack_limit = limit;
        }
    }

    /// The guest stack-overflow crash for thread `id`: the
    /// call-depth budget is this model's stack size, so a guest
    /// that exhausts it has overflowed its stack the way a
    /// native run does -- std's runtime prints the overflow
    /// report to stderr and the process dies on SIGABRT. The
    /// report goes to the guest's stderr here and the outcome
    /// is the run's abort, which the driver maps to the crash
    /// exit a parent run reads back as the signal death (see
    /// `InterpError::Abort`).
    pub(crate) fn stack_overflow_abort(&mut self, id: u64) -> InterpError {
        let name = self
            .thread_name(id)
            .unwrap_or_else(|| "<unnamed>".to_string());
        self.push_error_output(&format!(
            "thread '{name}' has overflowed its stack\n\
             fatal runtime error: stack overflow\n"
        ));
        InterpError::Abort {
            message: "stack overflow".to_string(),
        }
    }

    /// The name of the thread `id`: the main thread (id 1) is
    /// `main`; a spawned thread carries the name registered for
    /// it at spawn time, or none.
    pub(crate) fn thread_name(&self, id: u64) -> Option<String> {
        if id == 1 {
            return Some("main".to_string());
        }
        self.threads
            .borrow()
            .get(&id)
            .and_then(|slot| slot.name.clone())
    }

    /// The recorded outcome of a thread that has run.
    pub(crate) fn thread_outcome(&self, id: u64) -> Option<Result<Value, PanicPayload>> {
        self.threads
            .borrow()
            .get(&id)
            .and_then(|slot| slot.outcome.clone())
    }

    /// The ids of the frames in `below` that a suspended
    /// segment's frames reference: a `RefTarget::Place` anywhere
    /// in their locals, transitively through aggregates,
    /// reference targets, closure environments and formatting
    /// arguments. Computed once per suspension; the scan walks
    /// the segment's own values only, which a quantum of guest
    /// work already dwarfs.
    fn referenced_below_frames(&self, segment: &[Frame], below: &[Frame]) -> Vec<u64> {
        fn collect(value: &Value, out: &mut sparagmos_mir::FastSet<u64>) {
            match value {
                Value::Ref(RefTarget::Place { frame, .. }) => {
                    out.insert(*frame);
                }
                Value::Ref(RefTarget::Value(inner, _)) => collect(inner, out),
                Value::Tuple(items) | Value::SparseVec { elems: items, .. } => {
                    for item in items {
                        collect(item, out);
                    }
                }
                Value::Enum { fields, .. } => {
                    for field in fields {
                        collect(field, out);
                    }
                }
                Value::FatRef { base, .. } | Value::DynRef { base, .. } => {
                    collect(base, out)
                }
                Value::FmtArg { target, .. } => collect(target, out),
                Value::Closure { env, .. } => {
                    for item in env {
                        collect(item, out);
                    }
                }
                Value::ErasedBlock { relocs, .. } => {
                    for (_, v) in relocs {
                        collect(v, out);
                    }
                }
                Value::FmtArguments(crate::value::FmtArguments::Template {
                    args,
                    ..
                }) => {
                    for arg in args {
                        collect(arg, out);
                    }
                }
                _ => {}
            }
        }
        let mut referenced = sparagmos_mir::FastSet::default();
        for frame in segment {
            let count = self
                .program()
                .get(&frame.func)
                .map(|body| body.local_tys.len())
                .unwrap_or(0);
            for local in 0..count {
                if let Ok(value) = self.load_local(frame, local) {
                    collect(&value, &mut referenced);
                    self.collect_address_refs(&value, &mut referenced);
                }
            }
        }
        below
            .iter()
            .map(|f| f.id)
            .filter(|id| referenced.contains(id))
            .collect()
    }

    /// Run one thread for at most one quantum: start it if it
    /// has never run, resume it if it is parked, and drive until
    /// it finishes, its quantum expires, or it blocks on a
    /// channel operation no other thread can currently satisfy.
    /// A finished thread's outcome is recorded (a guest panic
    /// in the thread is its outcome — the `Err` a joiner
    /// observes — not a failure of the run; any other error, an
    /// unsupported feature inside the thread, aborts the run, as
    /// it would on the entry thread). A thread whose quantum
    /// expires, or that blocks, is parked: its frames move into
    /// its slot together with the ids of the frames below that
    /// they reference, and a later call resumes it on a stack
    /// that still holds those frames — the call it blocked in
    /// re-executes and re-checks its condition, so no
    /// continuation is ever fabricated.
    pub(crate) fn run_thread(
        &mut self,
        frames: &mut Vec<Frame>,
        id: u64,
    ) -> InterpResult<ThreadRun> {
        enum Start {
            Fresh(Value, Vec<Value>, Vec<Value>),
            Resume(Vec<Frame>),
        }
        let base = frames.len();
        let start = {
            let mut threads = self.threads.borrow_mut();
            let Some(slot) = threads.get_mut(&id) else {
                self.pending_threads.borrow_mut().remove(&id);
                return Ok(ThreadRun::Finished);
            };
            if let Some(parked) = slot.parked.take() {
                if parked
                    .below
                    .iter()
                    .all(|fid| frames.iter().any(|f| f.id == *fid))
                {
                    Start::Resume(parked.frames)
                } else {
                    // The segment stays parked, hence pending.
                    slot.parked = Some(parked);
                    self.pending_threads.borrow_mut().insert(id);
                    return Ok(ThreadRun::NotRunnable);
                }
            } else if let Some(callable) = slot.callable.take() {
                let hook_results = std::mem::take(&mut slot.hook_results);
                let inherited_hooks = std::mem::take(&mut slot.inherited_hooks);
                Start::Fresh(callable, hook_results, inherited_hooks)
            } else {
                self.pending_threads.borrow_mut().remove(&id);
                return Ok(ThreadRun::Finished);
            }
        };
        // The activation takes the thread out of the pending
        // set; a park below puts it back (see the
        // `pending_threads` field).
        self.pending_threads.borrow_mut().remove(&id);
        let previous = self.current_thread.get();
        self.current_thread.set(id);
        // The thread's own stack starts here: the frames below
        // belong to the thread that spawned this one (threads
        // run cooperatively on one stack), and a rendered
        // backtrace for this thread's panics stops at the base.
        let saved_stack_base = self.thread_stack_base.get();
        self.thread_stack_base.set(frames.len());
        let previous_segment = self.segment.replace(SegmentMark {
            depth: self.drive_depth + 1,
            thread: id,
            steps0: self.steps,
        });
        // The thread's own execution starts with a clean
        // synchronous-drive nesting count (see `sync_nesting`):
        // its root drive is not a detached drive, so its own
        // blocking calls may suspend it. The caller's count is
        // restored when the activation ends, however it ends.
        let previous_nesting = self.sync_nesting.get();
        self.sync_nesting.set(0);
        let result = match start {
            Start::Fresh(callable, hook_results, inherited_hooks) => {
                // The thread inherits its spawner's spawn hooks
                // (the snapshot taken at spawn time), and the
                // child-side hook results run in this thread,
                // before its callable, as std's
                // `ChildSpawnHooks::inherit_and_run` does at the
                // start of a native thread. A panic in a hook
                // result is this thread's outcome, exactly as a
                // panic inside the native catch_unwind there.
                self.spawn_hooks
                    .borrow_mut()
                    .insert(id, inherited_hooks);
                let mut prologue = Ok(Value::Unit);
                for hook_result in &hook_results {
                    prologue =
                        self.call_callable_impl(frames, hook_result, Vec::new());
                    if prologue.is_err() {
                        break;
                    }
                }
                match prologue {
                    Ok(_) => {
                        self.call_callable_impl(frames, &callable, Vec::new())
                    }
                    Err(e) => Err(e),
                }
            }
            Start::Resume(parked_frames) => {
                frames.extend(parked_frames);
                self.drive_frames(frames, base)
            }
        };
        self.segment = previous_segment;
        self.sync_nesting.set(previous_nesting);
        if matches!(result, Err(InterpError::Yield)) {
            // The quantum expired mid-flight: park the segment's
            // frames (the drive left them above `base`) and the
            // ids of the frames below them. The thread has no
            // outcome yet, and its TLS destructors have not run:
            // they belong to its completion, below.
            let parked_frames = frames.split_off(base);
            let below = self.referenced_below_frames(&parked_frames, frames);
            self.current_thread.set(previous);
            self.thread_stack_base.set(saved_stack_base);
            if let Some(slot) = self.threads.borrow_mut().get_mut(&id) {
                slot.parked = Some(ParkedThread {
                    frames: parked_frames,
                    below,
                });
            }
            self.pending_threads.borrow_mut().insert(id);
            return Ok(ThreadRun::Yielded);
        }
        if matches!(result, Err(InterpError::Suspended)) {
            // The thread blocked on a channel operation no
            // other thread could satisfy: park its frames the
            // same way (the drive left them above `base`). A
            // later activation restores them verbatim and the
            // blocked call re-executes. The thread has no
            // outcome yet, and its TLS destructors have not run:
            // they belong to its completion, below.
            let parked_frames = frames.split_off(base);
            let below = self.referenced_below_frames(&parked_frames, frames);
            self.current_thread.set(previous);
            self.thread_stack_base.set(saved_stack_base);
            if let Some(slot) = self.threads.borrow_mut().get_mut(&id) {
                slot.parked = Some(ParkedThread {
                    frames: parked_frames,
                    below,
                });
            }
            self.pending_threads.borrow_mut().insert(id);
            return Ok(ThreadRun::Blocked);
        }
        // The thread's code has finished: run the thread-local
        // destructors it registered, as the platform does at
        // thread exit (a panicking thread's storages are still
        // destroyed; a hard interpreter error aborts the run
        // before this point's semantics matter). The current
        // thread stays `id` while they run — a destructor reads
        // its own thread's storages. A destructor that itself
        // panics aborts the run, as a panic in a native TLS
        // destructor aborts the process.
        let result = match &result {
            Ok(_) | Err(InterpError::Panic { .. }) => match self.run_tls_dtors(frames, id) {
                Ok(()) => result,
                Err(InterpError::Panic { .. }) => {
                    // A panic in a thread-local destructor: the
                    // destructor's own report has been printed;
                    // std follows it with the fatal line and
                    // aborts the process — the panic does not
                    // become the thread's join outcome.
                    self.push_error_output(
                        "fatal runtime error: thread local panicked on drop, aborting\n",
                    );
                    Err(InterpError::Abort {
                        message: "thread local panicked on drop".to_string(),
                    })
                }
                Err(e) => Err(e),
            },
            Err(_) => result,
        };
        self.current_thread.set(previous);
        self.thread_stack_base.set(saved_stack_base);
        let outcome = match result {
            Ok(value) => Ok(value),
            Err(InterpError::Panic { message, payload }) => {
                self.hook_fired_depth = None;
                self.note_panic_finished(id);
                Err(payload.unwrap_or_else(|| PanicPayload {
                    ty: "&str".to_string(),
                    value: Box::new(Value::Str(message)),
                    type_id: None,
                }))
            }
            Err(InterpError::CallDepthExceeded { .. }) => {
                // The thread exhausted the call-depth budget:
                // its stack overflowed, which is a process
                // crash, not the thread's join outcome (see
                // `stack_overflow_abort`).
                return Err(self.stack_overflow_abort(id));
            }
            Err(e) => return Err(e),
        };
        if let Some(slot) = self.threads.borrow_mut().get_mut(&id) {
            slot.outcome = Some(outcome);
        }
        Ok(ThreadRun::Finished)
    }

    /// One scheduling pass: every pending thread that can run
    /// against the current frame stack gets up to one quantum,
    /// in spawn order. This is the cooperative scheduling point:
    /// the running thread has reached a place where it would
    /// block, so the threads it might be waiting for get their
    /// turn. Callers that wait on a condition (the channel
    /// operations) loop over their condition and drain again, so
    /// one pass per drain is enough — a thread that yields is
    /// resumed by the next pass if the condition still does not
    /// hold. Returns whether any thread ran (a thread that ran
    /// out its quantum counts: it made progress).
    pub(crate) fn drain_threads(&mut self, frames: &mut Vec<Frame>) -> InterpResult<bool> {
        self.drain_depth += 1;
        let result = self.drain_threads_pass(frames);
        self.drain_depth -= 1;
        result
    }

    /// One scheduling pass (see [`Self::drain_threads`]).
    fn drain_threads_pass(&mut self, frames: &mut Vec<Frame>) -> InterpResult<bool> {
        let mut ran = false;
        let mut visited: sparagmos_mir::FastSet<u64> = sparagmos_mir::FastSet::default();
        loop {
            // The smallest unvisited pending id (the set's
            // size is the number of live threads — see the
            // `pending_threads` field).
            let next = self
                .pending_threads
                .borrow()
                .iter()
                .copied()
                .filter(|id| !visited.contains(id))
                .min();
            let Some(id) = next else {
                return Ok(ran);
            };
            visited.insert(id);
            match self.run_thread(frames, id)? {
                ThreadRun::Finished | ThreadRun::Yielded | ThreadRun::Blocked => {
                    ran = true
                }
                ThreadRun::NotRunnable => {}
            }
        }
    }

    /// Run scheduling passes until no pending thread remains or
    /// a pass makes no progress: the scope-exit drain, where
    /// every thread spawned inside the scope must finish before
    /// the scope returns. A pass with no progress means every
    /// remaining thread is parked above frames this stack no
    /// longer holds; those stay parked (their join, in a context
    /// that still holds the frames, can still resume them).
    /// Termination is bounded by the global step budget: every
    /// pass either finishes a thread or spends at least one
    /// quantum of steps on it.
    pub(crate) fn drain_threads_to_completion(
        &mut self,
        frames: &mut Vec<Frame>,
    ) -> InterpResult<()> {
        loop {
            let ran = self.drain_threads(frames)?;
            let any_pending = !self.pending_threads.borrow().is_empty();
            if !any_pending || !ran {
                return Ok(());
            }
        }
    }

    /// One cooperative scheduling round: every runnable thread
    /// (pending or parked, in spawn order; a thread currently
    /// in flight — an ancestor of the running one — is neither,
    /// so it is never re-entered) gets one activation. Returns
    /// `(ran_any, progressed)`. A round progresses when a
    /// thread finishes, when a thread's quantum expires while
    /// it is still runnable, or when any channel's observable
    /// state changes (the epoch moves): each is a sign that a
    /// blocked waiter may be able to proceed after another
    /// round. A round in which every activated thread simply
    /// blocks again makes no progress — the waiters it could
    /// not satisfy are in a genuine wait cycle. The round runs
    /// with a drain on the stack (see `drain_depth`): the
    /// caller of the round is itself waiting, so a driven
    /// segment may yield back to it exactly as in a drain.
    pub(crate) fn schedule_round(
        &mut self,
        frames: &mut Vec<Frame>,
    ) -> InterpResult<(bool, bool)> {
        self.drain_depth += 1;
        let result = self.schedule_round_inner(frames);
        self.drain_depth -= 1;
        result
    }

    /// One scheduling round (see [`Self::schedule_round`]).
    fn schedule_round_inner(
        &mut self,
        frames: &mut Vec<Frame>,
    ) -> InterpResult<(bool, bool)> {
        let epoch_before = self.channel_epoch.get();
        // The pending set iterates in ascending id order —
        // the spawn order the round has always used (see the
        // `pending_threads` field).
        let ids: Vec<u64> = self.pending_threads.borrow().iter().copied().collect();
        let mut ran_any = false;
        let mut progressed = false;
        for id in ids {
            match self.run_thread(frames, id)? {
                ThreadRun::Finished | ThreadRun::Yielded => {
                    ran_any = true;
                    progressed = true;
                }
                ThreadRun::Blocked => {
                    ran_any = true;
                }
                ThreadRun::NotRunnable => {}
            }
        }
        if self.channel_epoch.get() != epoch_before {
            progressed = true;
        }
        Ok((ran_any, progressed))
    }

    /// Record a thread-local destructor registration for the
    /// currently executing thread (see the `TlsRegisterDtor`
    /// builtin): the storage reference and the destructor
    /// callable, in registration order.
    pub(crate) fn register_tls_dtor(&self, data: Value, dtor: Value) {
        self.tls_dtors
            .borrow_mut()
            .entry(self.current_thread_id())
            .or_default()
            .push((data, dtor));
    }

    /// Run thread `id`'s registered thread-local destructors in
    /// reverse registration order (the platform's order).
    /// Registrations a destructor itself makes (initialising
    /// another thread-local on the way out) are run as well, as
    /// the platform runs them; the round bound keeps a
    /// pathological registration loop from spinning forever. A
    /// registration whose destructor body the program does not
    /// hold is skipped: the registration call sites materialise
    /// the destructor as a function constant, which the driver's
    /// demand pass collects, so a missing body means the
    /// destructor belongs to a part of std the model never
    /// collected and its storage is one the model never wrote.
    pub(crate) fn run_tls_dtors(&mut self, frames: &mut Vec<Frame>, id: u64) -> InterpResult<()> {
        for _ in 0..1024 {
            let batch: Vec<(Value, Value)> = self
                .tls_dtors
                .borrow_mut()
                .remove(&id)
                .unwrap_or_default();
            if batch.is_empty() {
                return Ok(());
            }
            for (data, dtor) in batch.into_iter().rev() {
                if let Value::FnPtr(addr) = &dtor {
                    let has_body = self
                        .fn_name_at(*addr)
                        .is_some_and(|n| self.program.get(&n).is_some());
                    if !has_body {
                        continue;
                    }
                }
                self.call_callable_to_completion(frames, &dtor, vec![data])?;
            }
        }
        Ok(())
    }

    /// Join a thread: activate it (and, while it stays blocked,
    /// the threads it may be waiting for) until its outcome is
    /// recorded, then return the outcome. The joiner blocks
    /// natively, so the joined thread is resumed quantum after
    /// quantum; between quanta every other runnable thread gets
    /// a scheduling pass, as an OS scheduler would run them
    /// while the joiner waits — a joined thread that busy-waits
    /// on a third thread's work therefore still observes it.
    /// Each resumption spends at least one quantum of the
    /// global step budget, so the loop is bounded by it.
    /// Returns `None` when the joined thread is blocked and no
    /// scheduling round can make progress toward unblocking
    /// it: the join itself cannot complete, and the caller
    /// decides what that means for the joining thread (see the
    /// join builtin).
    pub(crate) fn join_thread(
        &mut self,
        frames: &mut Vec<Frame>,
        id: u64,
    ) -> InterpResult<Option<Result<Value, PanicPayload>>> {
        loop {
            if let Some(outcome) = self.thread_outcome(id) {
                return Ok(Some(outcome));
            }
            if !self.threads.borrow().contains_key(&id) {
                return Err(InterpError::UnsupportedTerminator {
                    kind: format!("join of unknown thread {id}"),
                });
            }
            match self.run_thread(frames, id)? {
                ThreadRun::Finished => {}
                ThreadRun::Yielded => {
                    self.drain_threads(frames)?;
                }
                ThreadRun::Blocked => {
                    let (_, progressed) = self.schedule_round(frames)?;
                    if !progressed {
                        return Ok(None);
                    }
                }
                ThreadRun::NotRunnable => {
                    return Err(InterpError::UnsupportedTerminator {
                        kind: format!(
                            "join of thread {id} suspended above frames that are \
                             no longer on the stack (a suspended scoped thread \
                             whose borrowed frames have returned)"
                        ),
                    });
                }
            }
        }
    }

    /// Call a callable value (a closure or a function pointer)
    /// with `args`, driving the frame stack until the call
    /// returns, and return its return value. Used by builtins
    /// that must execute guest code synchronously (thread join,
    /// `Once::call_once`, scoped threads): the drive is a
    /// detached synchronous drive (see `detached_drive`).
    pub(crate) fn call_callable_to_completion(
        &mut self,
        frames: &mut Vec<Frame>,
        callable: &Value,
        args: Vec<Value>,
    ) -> InterpResult<Value> {
        self.detached_drive(|s| s.call_callable_impl(frames, callable, args))
    }

    /// The drive behind [`Self::call_callable_to_completion`],
    /// without the detached-drive marking: `run_thread` calls
    /// this directly for a spawned thread's root drive, which
    /// is not a detached drive (the thread's own blocking calls
    /// may suspend it).
    fn call_callable_impl(
        &mut self,
        frames: &mut Vec<Frame>,
        callable: &Value,
        args: Vec<Value>,
    ) -> InterpResult<Value> {
        let base = self.begin_callable(frames, callable, args)?;
        self.drive_frames(frames, base)
    }

    /// Like [`Self::call_callable_to_completion`], but the call
    /// runs as a scheduled region (see
    /// [`Self::drive_scheduled`]): for callables whose bodies
    /// are arbitrary guest programs that may themselves spawn
    /// threads and spin — test bodies, thread-scope closures.
    pub(crate) fn call_callable_scheduled(
        &mut self,
        frames: &mut Vec<Frame>,
        callable: &Value,
        args: Vec<Value>,
    ) -> InterpResult<Value> {
        let base = self.begin_callable(frames, callable, args)?;
        self.drive_scheduled(frames, base)
    }

    /// Push the frame for a callable value (a closure with its
    /// captured environment as its first argument, or a function
    /// pointer), yielding the stack depth the call's drive stops
    /// at.
    fn begin_callable(
        &mut self,
        frames: &mut Vec<Frame>,
        callable: &Value,
        args: Vec<Value>,
    ) -> InterpResult<usize> {
        let base = frames.len();
        match callable {
            Value::Closure { def, .. } => {
                let env = if self.closure_body_takes_env_by_value(def) {
                    callable.clone()
                } else {
                    Value::Ref(RefTarget::value(callable.clone()))
                };
                let mut full = vec![env];
                full.extend(args);
                self.start_call(frames, def, full, &Place::local(Local::RETURN), None)?;
            }
            Value::FnPtr(addr) => {
                let name = self.fn_name_or_display(*addr);
                self.start_call(frames, &name, args, &Place::local(Local::RETURN), None)?;
            }
            other => {
                return Err(InterpError::type_mismatch(
                    "callable value",
                    "a closure or function pointer",
                    other.kind_name(),
                ));
            }
        }
        Ok(base)
    }

    /// Drive the segment above `base` as a *scheduled region*:
    /// the region belongs to the current thread, so a scheduler
    /// yield raised inside it is served here — the runnable
    /// threads get a scheduling pass and the region resumes from
    /// exactly the stack the yield left — instead of escaping
    /// to the region's caller, whose Rust-side continuation (a
    /// builtin mid-computation, the harness mid-test) could not
    /// be parked. Regions that drive arbitrary guest code for an
    /// unbounded computation (the libtest harness's test
    /// bodies, a thread scope's closure, a `catch_unwind` try
    /// function) drive through a scheduled region; bounded
    /// synchronous machinery (comparators, `Once` closures,
    /// formatter bodies, waker wakes) keeps the raw drive, so a
    /// yield can only ever be raised — and served — at a
    /// boundary whose driver loops on it.
    fn drive_scheduled(
        &mut self,
        frames: &mut Vec<Frame>,
        base: usize,
    ) -> InterpResult<Value> {
        loop {
            let prev_segment = self.segment.replace(SegmentMark {
                depth: self.drive_depth + 1,
                thread: self.current_thread_id(),
                steps0: self.steps,
            });
            let result = self.drive_frames(frames, base);
            self.segment = prev_segment;
            match result {
                Err(InterpError::Yield) => {
                    self.drain_threads(frames)?;
                    continue;
                }
                other => return other,
            }
        }
    }
}
