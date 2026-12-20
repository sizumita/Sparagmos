//! Process spawning, child processes and stdio configuration.



use crate::error::{InterpError, InterpResult};
use crate::interp::{
    Frame, Interpreter, Resolved,
};
use crate::value::{RefTarget, Value};

use super::*;

impl<'a> Interpreter<'a> {
    /// The command id a process-command receiver denotes: the
    /// receiver is a reference to the handle value the
    /// `Command::new` builtin returned (possibly reached through
    /// the public `Command`'s `inner` field projection).
    pub(super) fn command_id_of(
        &self,
        frames: &[Frame],
        value: &Value,
        name: &str,
    ) -> InterpResult<u64> {
        let resolved = self.resolve_value(frames, value)?;
        command_handle_id(&resolved).ok_or_else(|| {
            InterpError::type_mismatch(
                format!("builtin {name}"),
                "a process command handle",
                resolved.kind_name(),
            )
        })
    }

    /// The child-table id of the `Child` handle a builtin
    /// call received (as receiver, by reference or by value).
    pub(super) fn child_id_of(
        &self,
        frames: &[Frame],
        value: &Value,
        name: &str,
    ) -> InterpResult<u64> {
        let resolved = self.resolve_value(frames, value)?;
        child_handle_id(&resolved).ok_or_else(|| {
            InterpError::type_mismatch(
                format!("builtin {name}"),
                "a process child handle",
                resolved.kind_name(),
            )
        })
    }

    /// The barrier-table id a `Barrier` handle value
    /// denotes: resolve the reference and read the id out of
    /// the handle (see `barrier_value`).
    pub(super) fn barrier_id_of(
        &self,
        frames: &[Frame],
        value: &Value,
        name: &str,
    ) -> InterpResult<u64> {
        let target = self.deref_value(frames, value)?;
        let resolved = self.read_resolved(frames, &target)?;
        barrier_handle_id(&resolved).ok_or_else(|| {
            InterpError::type_mismatch(
                format!("builtin {name}"),
                "a barrier handle",
                resolved.kind_name(),
            )
        })
    }

    /// Run this command to completion through the process
    /// host, in the shape of a tool outcome (see
    /// `tool_outcome`). `None` when no host is configured (the
    /// caller keeps the standing answer); `Some(Err(value))`
    /// when starting the child failed the way std reports it
    /// (the value is the guest's `io::Error`).
    pub(super) fn host_outcome(
        &self,
        state: &crate::interp::CommandState,
        output_captured: bool,
    ) -> InterpResult<Option<Result<crate::interp::ToolRunOutcome, Value>>> {
        let Some(host) = self.process_host() else {
            return Ok(None);
        };
        check_host_stdio(state)?;
        let files = self.stdio_files(state)?;
        let request =
            process_spawn_request(
                state,
                output_captured,
                files,
                self.child_sigpipe(),
                self.guest_exe_path(),
            );
        match host.0.run(request) {
            Ok(outcome) => {
                // The stderr entry is not closed here: a
                // self-child's stderr reaches the guest by
                // collection, and the caller still writes the
                // collected bytes into the file the entry
                // names (see `close_wired_stdio`).
                self.close_wired_stdio(state, false);
                Ok(Some(Ok(crate::interp::ToolRunOutcome {
                    exit_code: outcome.exit_code,
                    stdout: outcome.stdout,
                    stderr: outcome.stderr,
                })))
            }
            Err(crate::interp::ProcessHostError::Io(e)) => {
                Ok(Some(Err(host_io_error(&e))))
            }
            Err(crate::interp::ProcessHostError::Failed(reason)) => {
                Err(unsupported(reason))
            }
        }
    }

    /// `libc::fork() -> pid_t`: duplicate the guest
    /// process. The guest runs in-process, so the host
    /// `fork` duplicates this process -- interpreter
    /// state, guest memory and the call stack included --
    /// exactly as it duplicates a native program's: the
    /// parent copy answers the child's process id and
    /// goes on, the child copy answers 0, is marked as a
    /// forked child (see `Interpreter::forked_child`) and
    /// goes on as its own run, whose end the driver
    /// applies as the child's own death. `process::id` /
    /// `getpid` in the child answer with the child copy's
    /// own process id, as they answer from
    /// `std::process::id` on every host.
    ///
    /// The duplication is the host process's, so state
    /// the host holds outside the interpreter follows
    /// fork semantics, not the guest's models: a host
    /// thread does not survive into the child (the pipe
    /// relays a spawn started are host threads), and a
    /// descriptor the file model holds open stays open in
    /// both copies. A guest with live modelled threads is
    /// unaffected -- those are interpreter state and copy
    /// with everything else.
    ///
    /// With no process host configured the run has no
    /// licence to duplicate its process (the same licence
    /// a spawn needs), and the call is the standing
    /// unsupported error; on a host without `fork` the
    /// platform seam names it unsupported the same way. A
    /// failed host call is the call's normal return: -1
    /// with the OS error in the errno cell.
    pub(super) fn exec_libc_fork(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
    ) -> InterpResult<Value> {
        if self.process_host().is_none() {
            return Err(unsupported(format!(
                "call to {name}: fork is not runtime-supported \
                 without a process host"
            )));
        }
        match crate::platform::host_fork() {
            Some(pid) if pid > 0 => {
                self.note_fork_child(pid);
                Ok(Value::Int(i128::from(pid)))
            }
            Some(0) => {
                self.set_forked_child(true);
                Ok(Value::Int(0))
            }
            Some(_) => {
                let code = std::io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(ERRNO_NOT_FOUND);
                self.set_errno(frames, code)?;
                Ok(Value::Int(-1))
            }
            None => Err(unsupported(format!(
                "call to {name}: fork is not modelled on this \
                 host platform"
            ))),
        }
    }

    /// `libc::waitpid(pid, status, options) -> pid_t`:
    /// wait on a child of `libc::fork` through the host
    /// call and write the raw status word it reports
    /// through the status pointer (a null pointer takes
    /// no write), unchanged -- the encoding the guest's
    /// `ExitStatus::from_raw` reads, signal deaths
    /// included: a forked child's crash is a real signal
    /// death of its driver copy, so the word the host
    /// reports is already the native one.
    ///
    /// Only the children the guest itself forked are
    /// served: a `Command` child's status belongs to the
    /// process host that started it, and a host wait on
    /// its id would reap it out from under the host. An
    /// id that names no recorded fork child -- or `-1`
    /// with no single outstanding fork child -- is the
    /// call's normal failure: -1 with `ECHILD` in the
    /// errno cell, as a native wait on a non-child
    /// answers. A host failure (an interrupted wait, a
    /// child already reaped) is likewise -1 with the OS
    /// error recorded.
    pub(super) fn exec_libc_waitpid(
        &mut self,
        frames: &mut Vec<Frame>,
        name: &str,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let requested = as_i128(&vals[0], name)? as i32;
        let options = as_i128(&vals[2], name)? as i32;
        let pid = if requested > 0 {
            if self.fork_child_recorded(requested, false) {
                Some(requested)
            } else {
                None
            }
        } else if requested == -1 {
            self.sole_fork_child()
        } else {
            None
        };
        let Some(pid) = pid else {
            self.set_errno(frames, ERRNO_NO_CHILD)?;
            return Ok(Value::Int(-1));
        };
        let mut status: std::ffi::c_int = 0;
        match crate::platform::host_waitpid(pid, &mut status, options) {
            Some(result) if result > 0 => {
                self.fork_child_recorded(result, true);
                if !matches!(
                    vals[1],
                    Value::Ref(RefTarget::Null) | Value::Int(0) | Value::Uint(0)
                ) {
                    let target = self.deref_value(frames, &vals[1])?;
                    self.write_resolved(
                        frames,
                        &target,
                        Value::Int(i128::from(status)),
                    )?;
                }
                Ok(Value::Int(i128::from(result)))
            }
            Some(0) => Ok(Value::Int(0)),
            Some(_) => {
                let code = std::io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(ERRNO_NOT_FOUND);
                self.set_errno(frames, code)?;
                Ok(Value::Int(-1))
            }
            None => Err(unsupported(format!(
                "call to {name}: waitpid is not modelled on \
                 this host platform"
            ))),
        }
    }

    /// `libc::execve(path, argv, envp) -> c_int`: replace
    /// the guest process with the program the invocation
    /// denotes, the raw-pointer twin of `Command::exec`
    /// (see `Builtin::ProcessCommandExec`): the path, the
    /// NULL-terminated argument vector and the
    /// NULL-terminated environment vector are read out of
    /// the guest's memory, the invocation runs to
    /// completion through the same outcome path a command
    /// exec takes (tool interception first, the process
    /// host for the rest), the program's streams join the
    /// guest's own, and the run ends with the program's
    /// exit code -- a successful execve never returns, so
    /// the call does not either. The environment replaces
    /// the guest's whole environment, as execve's envp
    /// does: an entry with no `=` carries no key/value
    /// pair a Rust program can observe (std's environment
    /// iteration skips such entries), so it is recorded
    /// as a removal, which under the cleared environment
    /// is its absence. A failure to start the program is
    /// the call's normal return: -1, with the OS error
    /// recorded in the errno cell, as the host call's
    /// failure leaves it. With no outcome path configured
    /// the replacement is the standing unsupported error,
    /// exactly as a command exec's is.
    pub(super) fn exec_libc_execve(
        &mut self,
        frames: &mut Vec<Frame>,
        vals: &[Value],
    ) -> InterpResult<Value> {
        let path = self.read_c_str(frames, &vals[0])?;
        let argv = self.read_c_str_array(frames, &vals[1])?;
        let envp = self.read_c_str_array(frames, &vals[2])?;
        let mut state = command_state_new(path);
        if let Some((argv0, args)) = argv.split_first() {
            state.argv0 = Some(argv0.clone());
            state.args = args.to_vec();
        }
        state.env_clear = true;
        state.envs = envp
            .iter()
            .map(|entry| match entry.iter().position(|b| *b == b'=') {
                Some(eq) => (entry[..eq].to_vec(), Some(entry[eq + 1..].to_vec())),
                None => (entry.clone(), None),
            })
            .collect();
        if let Some(error) = spawn_gate_error(self.tool_interception(), &state, self.guest_exe_path()) {
            return self.execve_failed(frames, &error);
        }
        check_stdio_modelled(&state)?;
        let stdin = self.command_stdin(&state)?;
        let outcome = match tool_outcome(self.tool_interception(), &state, false, stdin)? {
            Some(outcome) => Some(Ok(outcome)),
            None => self.host_outcome(&state, false)?,
        };
        match outcome {
            Some(Ok(outcome)) => {
                match stdio_route(state.stdout_stdio, false) {
                    StdioRoute::Relay => {
                        let _ = self.write_stdout(&outcome.stdout);
                    }
                    StdioRoute::File => {
                        self.write_stdio_file(state.stdout_stdio, &outcome.stdout);
                    }
                    _ => {}
                }
                match stdio_route(state.stderr_stdio, false) {
                    StdioRoute::Relay => {
                        self.push_error_output(&String::from_utf8_lossy(&outcome.stderr));
                    }
                    StdioRoute::File => {
                        self.write_stdio_file(state.stderr_stdio, &outcome.stderr);
                    }
                    _ => {}
                }
                Err(InterpError::ProcessExit {
                    code: outcome.exit_code,
                })
            }
            Some(Err(error)) => self.execve_failed(frames, &error),
            None => Err(unsupported(format!(
                "replacing the process with program `{}` is not runtime-supported (the process model does not start child processes)",
                String::from_utf8_lossy(&state.program)
            ))),
        }
    }

    /// The return a failed `execve` makes: -1, with the
    /// OS error the failure value carries recorded in
    /// the errno cell. A failure value holding a bare
    /// `ErrorKind` instead of an OS error (the model's
    /// own preparation failures) records `EINVAL`, the
    /// errno those failures carry at the host call.
    fn execve_failed(
        &mut self,
        frames: &mut Vec<Frame>,
        error: &Value,
    ) -> InterpResult<Value> {
        let code = match io_error_tagged_word(error) {
            Some(word) if word & 0b11 == 0b10 => (word >> 32) as u32 as i32,
            _ => 22,
        };
        self.set_errno(frames, code)?;
        Ok(Value::Int(-1))
    }

    /// The strings of a NULL-terminated vector of C
    /// string pointers (an `execve` argument or
    /// environment vector): each element is read as the
    /// C string it points at (see `read_c_str`), and the
    /// first null pointer ends the vector. A vector with
    /// no terminator in its storage errors through the
    /// element reads, never a silently truncated list;
    /// the scan is capped so a cyclic vector cannot run
    /// the host out of memory.
    fn read_c_str_array(
        &self,
        frames: &[Frame],
        ptr: &Value,
    ) -> InterpResult<Vec<Vec<u8>>> {
        let target = self.deref_value(frames, ptr)?;
        let mut out: Vec<Vec<u8>> = Vec::new();
        loop {
            // A vector of constant elements can be folded
            // to the single element the pointer denotes (a
            // `Resolved::Value` holding the element itself,
            // not an aggregate): element 0 is that value,
            // and no later element survives the fold, so a
            // scan reaching one is an explicit error.
            let elem = match &target {
                Resolved::Value(base, projection)
                    if projection.is_empty()
                        && matches!(
                            base,
                            Value::Ref(_)
                                | Value::Uint(_)
                                | Value::Int(_)
                        ) =>
                {
                    if out.is_empty() {
                        base.clone()
                    } else {
                        return Err(unsupported(
                            "execve argument/environment vector past a folded constant element",
                        ));
                    }
                }
                _ => self.read_seq_at(frames, &target, out.len())?,
            };
            match &elem {
                Value::Ref(RefTarget::Null) => break,
                Value::Uint(0) | Value::Int(0) => break,
                _ => {}
            }
            out.push(self.read_c_str(frames, &elem)?);
            if out.len() >= 8192 {
                return Err(unsupported(
                    "execve argument/environment vector with no terminator in 8192 entries",
                ));
            }
        }
        Ok(out)
    }

    /// The outcome of running this command to completion,
    /// for the entry points that collect one (`status` /
    /// `output`): the tool interception answers first -- a
    /// named tool program through its runner, any other
    /// program through the fallback (the artifacts this run
    /// produced) -- and a program the fallback cannot carry
    /// is the process host's to serve when the run
    /// configured one, the same consult-interception-first,
    /// host-for-the-rest order `spawn` uses (which never
    /// consults the interception at all). A named program's
    /// runner error is authoritative (the tool ran and
    /// reported it cannot be carried out); the fallback's
    /// rejection of a program it does not know is not --
    /// with no host configured it stands as the run's
    /// unsupported error, exactly as before.
    /// The stdin content the process model settles for a
    /// run-to-completion invocation of this command (see
    /// `ToolRunRequest::stdin`): the content of the file the
    /// command wired as its stdin, read from the position
    /// the wiring stands at, as the child would read the
    /// shared descriptor; `None` for every other wiring (a
    /// piped stdin gives the guest no handle at these entry
    /// points, so it is empty by construction, and an
    /// inherited or nulled stream keeps the runner's
    /// standing treatment).
    pub(super) fn command_stdin(
        &self,
        state: &crate::interp::CommandState,
    ) -> InterpResult<Option<Vec<u8>>> {
        match state.stdin_stdio {
            Some(crate::interp::StdioConfig::File(id)) => {
                let read = self.with_file(id, |file| {
                    use std::io::{Read as _, Seek as _, SeekFrom};
                    // The content is a snapshot for the tool
                    // request, not a read the guest made: the
                    // descriptor's position is put back
                    // afterwards, because the process host may
                    // still serve this invocation over the same
                    // descriptor, and the guest's own later
                    // reads share its position. A descriptor
                    // whose position cannot be taken cannot be
                    // restored either, so it settles no stdin
                    // and keeps the standing treatment.
                    let position = file.stream_position().ok()?;
                    let mut buf = Vec::new();
                    let read = file.read_to_end(&mut buf).map(|_| buf).ok();
                    let _ = file.seek(SeekFrom::Start(position));
                    read
                });
                Ok(read.flatten())
            }
            _ => Ok(None),
        }
    }

    pub(super) fn tool_or_host_outcome(
        &self,
        state: &crate::interp::CommandState,
        output_captured: bool,
    ) -> InterpResult<Option<Result<crate::interp::ToolRunOutcome, Value>>> {
        let stdin = self.command_stdin(state)?;
        match tool_outcome(self.tool_interception(), state, output_captured, stdin) {
            Ok(Some(outcome)) => Ok(Some(Ok(outcome))),
            Ok(None) => self.host_outcome(state, output_captured),
            Err(e) => {
                let named = self.tool_interception().is_some_and(
                    |interception| interception.claims(&state.program),
                );
                if !named && self.process_host().is_some() {
                    match self.host_outcome(state, output_captured)? {
                        Some(outcome) => Ok(Some(outcome)),
                        None => Err(e),
                    }
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Run the command's registered `pre_exec` closures,
    /// as the child std forked would run them between the
    /// fork and the exec, and report what the run settled
    /// for the spawn (see [`PreExecOutcome`]).
    ///
    /// The model has no forked child to run them in, so
    /// the closures run here, in the guest's own
    /// interpreter, under a fork copy's isolation:
    ///
    /// - the allocation table is snapshotted beforehand
    ///   and restored afterwards, so a closure's writes
    ///   to the guest's memory (a shared `Arc` counter is
    ///   the canonical case) never reach the parent --
    ///   exactly the copy-on-write separation a fork
    ///   gives, and an exec would discard the child's
    ///   copy anyway;
    /// - the host working directory and environment are
    ///   snapshotted and restored the same way (the guest
    ///   models both on the host process); a working
    ///   directory the closures settle on is reported in
    ///   the outcome and becomes the child's, overriding
    ///   the command's own `cwd`;
    /// - what the closures write to the guest's stdout
    ///   and stderr is taken out of the guest's captured
    ///   streams and reported in the outcome: those bytes
    ///   are the child's, written before its program
    ///   starts, and the spawn paths prepend them to the
    ///   child's own streams;
    /// - `process::id` / `getpid` answer with a child id
    ///   distinct from the guest's own for the duration
    ///   of the run;
    /// - resource limits the closures set (the
    ///   `setrlimit` model records them in the guest's
    ///   limit table, never on the host process) are
    ///   diffed against the snapshot and reported in the
    ///   outcome, for the spawn request to carry to the
    ///   process host.
    ///
    /// State the closures could touch beyond this list
    /// (the descriptor routing, the file table) is not
    /// snapshotted: a closure that rewires descriptors
    /// for its child is outside what this run models,
    /// and no target record's closure does so.
    ///
    /// The first closure that returns an `Err` ends the
    /// run: std reports that error as the spawn's own
    /// failure and the child never execs, which the
    /// outcome's `error` carries back.
    ///
    /// A closure that ends in a guest outcome ends the
    /// child the same way, before its program starts: a
    /// panic aborts the child (std's child setup does not
    /// unwind out of a `pre_exec` closure), an abort dies
    /// on its signal, and a `process::exit` ends the
    /// child with its code. The spawn itself does not
    /// fail -- natively the fork succeeded and the error
    /// pipe reports no failure -- so the outcome's
    /// `child_end` carries the end, in the exit-code
    /// convention of a finished child (negative for a
    /// signal death), and each spawn path reports it as
    /// the child's own end. An interpreter failure is not
    /// a guest outcome and still propagates.
    pub(super) fn run_pre_exec(
        &mut self,
        frames: &mut Vec<Frame>,
        state: &crate::interp::CommandState,
    ) -> InterpResult<PreExecOutcome> {
        if state.pre_exec.is_empty() {
            return Ok(PreExecOutcome::default());
        }
        let allocs = self.allocs_snapshot();
        let rlimits_before = self.guest_rlimits_snapshot();
        let host_cwd = std::env::current_dir().ok();
        let host_env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
            std::env::vars_os().collect();
        let output_lengths = self.output_lengths();
        self.set_pre_exec_pid(Some(std::process::id().wrapping_add(1)));
        let mut outcome = PreExecOutcome::default();
        let mut run_result: InterpResult<()> = Ok(());
        for closure in &state.pre_exec {
            let callable = match closure {
                Value::DynRef { .. } => {
                    match self.dyn_callable(frames, closure) {
                        Ok((callable, _)) => callable,
                        Err(e) => {
                            run_result = Err(e);
                            break;
                        }
                    }
                }
                other => other.clone(),
            };
            match self.call_callable_to_completion(
                frames,
                &callable,
                Vec::new(),
            ) {
                Ok(Value::Enum { variant: 1, fields })
                    if fields.len() == 1 =>
                {
                    outcome.error = Some(fields.into_iter().next()
                        .expect("one field"));
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    match pre_exec_child_end(&e) {
                        Some(end) => outcome.child_end = Some(end),
                        None => run_result = Err(e),
                    }
                    break;
                }
            }
        }
        // The child's streams: what the closures wrote
        // leaves the guest's captured streams here,
        // however the run ended.
        let (stdout, stderr) = self.take_output_since(output_lengths);
        outcome.stdout = stdout.into_bytes();
        outcome.stderr = stderr.into_bytes();
        // The child's working directory, when the
        // closures moved it.
        if let (Some(before), Ok(now)) = (&host_cwd, std::env::current_dir()) {
            if now != *before {
                outcome.cwd = crate::platform::os_str_bytes(now.as_os_str())
                    .map(|b| b.into_owned());
            }
        }
        // The limits the closures set, diffed against
        // the snapshot so an unrelated earlier setting
        // does not ride along.
        {
            let after = self.guest_rlimits_snapshot();
            for (resource, limits) in after.iter() {
                if rlimits_before.get(resource) != Some(limits) {
                    outcome.rlimits.push((*resource, limits.0, limits.1));
                }
            }
        }
        // Restore the parent's world: the fork copy's
        // memory, limits, working directory and
        // environment end with the run.
        self.restore_allocs(allocs);
        self.restore_guest_rlimits(rlimits_before);
        self.set_pre_exec_pid(None);
        if let Some(cwd) = &host_cwd {
            let _ = std::env::set_current_dir(cwd);
        }
        {
            let now: Vec<(std::ffi::OsString, std::ffi::OsString)> =
                std::env::vars_os().collect();
            for (key, _) in &now {
                if !host_env.iter().any(|(k, _)| k == key) {
                    std::env::remove_var(key);
                }
            }
            for (key, value) in &host_env {
                std::env::set_var(key, value);
            }
        }
        run_result?;
        Ok(outcome)
    }

    /// Start this command's program through the process host
    /// and register the child, returning the guest's
    /// `io::Result<Child>` value. `None` when no host is
    /// configured (the caller keeps the standing answer).
    /// Register the child a `pre_exec` run ended before
    /// its program started (see `run_pre_exec`): the
    /// spawn hands the guest a handle whose waits answer
    /// with the settled end and whose collected streams
    /// are the closures' own bytes, as a host child's
    /// would be. `None` when the run settled no end.
    pub(super) fn pre_exec_dead_child(
        &self,
        state: &crate::interp::CommandState,
        pre: &PreExecOutcome,
    ) -> Option<Value> {
        let end = pre.child_end?;
        let id = self.new_child(crate::interp::ChildState {
            host_id: 0,
            pid: std::process::id().wrapping_add(1),
            stdout_stdio: state.stdout_stdio,
            stderr_stdio: state.stderr_stdio,
            stdin_file: None,
            stdout_file: None,
            stderr_file: None,
            finished: Some(end),
            relayed: false,
            stdout: pre.stdout.clone(),
            stderr: pre.stderr.clone(),
            drains: Vec::new(),
            tool: None,
        });
        Some(ok_result(child_value(id, None, None, None)))
    }

    pub(super) fn host_spawn(
        &self,
        state: &crate::interp::CommandState,
    ) -> InterpResult<Option<Value>> {
        let Some(host) = self.process_host() else {
            return Ok(None);
        };
        check_host_stdio(state)?;
        let files = self.stdio_files(state)?;
        let request =
            process_spawn_request(
                state,
                false,
                files,
                self.child_sigpipe(),
                self.guest_exe_path(),
            );
        match host.0.spawn(request) {
            Ok(spawned) => {
                // A spawned stderr the host handed back is a
                // collected stream (a self-child's channel):
                // the entry its configuration names must
                // survive until the child's collected bytes
                // are written into it at wait time. A wired
                // stderr the host kept no stream for was
                // dup'd straight into the child, so its
                // entry closes with the rest.
                let stderr_direct = spawned.stderr.is_none();
                self.close_wired_stdio(state, stderr_direct);
                // The child's pipe ends join the file table;
                // the guest's `Child` value carries a handle
                // value for each stream it configured piped
                // (the only slots std fills), while the entry
                // keeps every end for collection and relay.
                let stdin_file =
                    spawned.stdin.map(|file| self.register_file(file));
                let stdout_file =
                    spawned.stdout.map(|file| self.register_file(file));
                let stderr_file =
                    spawned.stderr.map(|file| self.register_file(file));
                let stdin_slot = (state.stdin_stdio
                    == Some(crate::interp::StdioConfig::Piped))
                .then_some(stdin_file)
                .flatten();
                let stdout_slot = (state.stdout_stdio
                    == Some(crate::interp::StdioConfig::Piped))
                .then_some(stdout_file)
                .flatten();
                let stderr_slot = (state.stderr_stdio
                    == Some(crate::interp::StdioConfig::Piped))
                .then_some(stderr_file)
                .flatten();
                let id = self.new_child(crate::interp::ChildState {
                    host_id: spawned.host_id,
                    pid: spawned.pid,
                    stdout_stdio: state.stdout_stdio,
                    stderr_stdio: state.stderr_stdio,
                    stdin_file,
                    stdout_file,
                    stderr_file,
                    finished: None,
                    relayed: false,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    drains: Vec::new(),
                    tool: None,
                });
                Ok(Some(ok_result(child_value(
                    id,
                    stdin_slot,
                    stdout_slot,
                    stderr_slot,
                ))))
            }
            Err(crate::interp::ProcessHostError::Io(e)) => {
                Ok(Some(err_result(host_io_error(&e))))
            }
            Err(crate::interp::ProcessHostError::Failed(reason)) => {
                Err(unsupported(reason))
            }
        }
    }

    /// Start a child for a program the run's tool
    /// interception claims by name -- a named tool program
    /// or a documentation program -- in the shape
    /// `Command::spawn` needs: a
    /// `Child` handle whose piped streams are real host
    /// pipe ends in the file table, as a process-host
    /// child's are. The runner's answer is a run to
    /// completion, so the invocation does not run here: it
    /// runs when the child's end is first observed with its
    /// input complete (see `tool_child_observe`), over the
    /// bytes the guest writes to the child's stdin in the
    /// meantime, collected by a drain thread on the pipe's
    /// read end. The thread's handle is kept in the child
    /// state: the settling observation joins it once the
    /// last write end has closed, so the collected input
    /// is complete there. `None` when no interception is
    /// configured
    /// or none answers for this program (the caller keeps
    /// the standing answer).
    pub(super) fn tool_spawn(
        &self,
        state: &crate::interp::CommandState,
        pre: &PreExecOutcome,
    ) -> InterpResult<Option<Value>> {
        let Some(interception) = self.tool_interception() else {
            return Ok(None);
        };
        // Only a program claimed by name spawns: the
        // fallback registry answers invocations of artifacts
        // this run produced, whose programs are not known
        // until they are built -- a Child handle for one
        // cannot be promised at spawn time, so those keep
        // the standing decline here (their output / status
        // entry points are unchanged).
        if !interception.claims(&state.program) {
            return Ok(None);
        }
        check_host_stdio(state)?;
        // Every file-form wiring must name an entry this
        // run holds, as on the host path; the duplicates
        // settle the file-wired stdin's source below.
        let mut files = self.stdio_files(state)?;
        let input =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut stdin_source = None;
        let mut stdin_file = None;
        let mut stdin_drain = None;
        match state.stdin_stdio {
            Some(crate::interp::StdioConfig::Piped) => {
                let (reader, writer) = tool_pipe_pair()?;
                let collected = input.clone();
                let mut reader = reader;
                stdin_drain = Some(std::thread::spawn(move || {
                    use std::io::Read as _;
                    let mut chunk = [0u8; 8192];
                    loop {
                        match reader.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => collected
                                .lock()
                                .unwrap()
                                .extend_from_slice(&chunk[..n]),
                        }
                    }
                }));
                stdin_file = Some(self.register_file(writer));
            }
            Some(crate::interp::StdioConfig::File(_)) => {
                stdin_source = files[0].take();
            }
            _ => {}
        }
        // The streams the invocation writes: a pipe the
        // guest reads for a piped stream (its write end
        // held in the child until the answer), the child's
        // collected buffers for every other wiring, which
        // the end's relay routes as it routes a host
        // child's.
        let mut stdout_file = None;
        let mut stderr_file = None;
        let mut stdout_write = None;
        let mut stderr_write = None;
        if state.stdout_stdio
            == Some(crate::interp::StdioConfig::Piped)
        {
            let (reader, writer) = tool_pipe_pair()?;
            stdout_file = Some(self.register_file(reader));
            stdout_write = Some(writer);
        }
        if state.stderr_stdio
            == Some(crate::interp::StdioConfig::Piped)
        {
            let (reader, writer) = tool_pipe_pair()?;
            stderr_file = Some(self.register_file(reader));
            stderr_write = Some(writer);
        }
        let stdin_slot = (state.stdin_stdio
            == Some(crate::interp::StdioConfig::Piped))
        .then_some(stdin_file)
        .flatten();
        let stdout_slot = (state.stdout_stdio
            == Some(crate::interp::StdioConfig::Piped))
        .then_some(stdout_file)
        .flatten();
        let stderr_slot = (state.stderr_stdio
            == Some(crate::interp::StdioConfig::Piped))
        .then_some(stderr_file)
        .flatten();
        let id = self.new_child(crate::interp::ChildState {
            host_id: 0,
            pid: std::process::id().wrapping_add(1),
            stdout_stdio: state.stdout_stdio,
            stderr_stdio: state.stderr_stdio,
            stdin_file,
            stdout_file,
            stderr_file,
            finished: None,
            relayed: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            drains: Vec::new(),
            tool: Some(crate::interp::ToolChildState {
                command: state.clone(),
                stdin_piped: state.stdin_stdio
                    == Some(crate::interp::StdioConfig::Piped),
                input,
                stdin_drain,
                stdin_source,
                stdout_write,
                stderr_write,
                stdout_writer: None,
                stderr_writer: None,
                prefix_stdout: pre.stdout.clone(),
                prefix_stderr: pre.stderr.clone(),
            }),
        });
        Ok(Some(ok_result(child_value(
            id,
            stdin_slot,
            stdout_slot,
            stderr_slot,
        ))))
    }

    /// Drive a tool child's deferred invocation (see
    /// `tool_spawn`): the invocation runs at the first
    /// observation of the child's end with its input
    /// complete -- every write end of its stdin pipe
    /// closed -- or at a blocking observation, which
    /// settles for the bytes written so far (a guest that
    /// waits while still holding the child's stdin open
    /// has, natively, written an interaction that
    /// deadlocks or races the child's own reading of its
    /// input; the model answers it as the completed prefix
    /// rather than hang the run). The outcome's bytes go
    /// where a host child's go: into the pipes for piped
    /// streams (written on writer threads, then the ends
    /// close), into the collected buffers for the rest,
    /// which the end's relay routes. A runner refusal is
    /// the observation's own error, as at the
    /// run-to-completion entry points. Returns whether the
    /// child stands finished.
    fn tool_child_observe(
        &mut self,
        id: u64,
        block: bool,
    ) -> InterpResult<bool> {
        let Some((command, stdin_piped, complete)) = self
            .with_child(id, |state| {
                let tool = state.tool.as_ref()?;
                let complete = match state.stdin_file {
                    None => true,
                    Some(file) => !self.has_file(file),
                };
                Some((tool.command.clone(), tool.stdin_piped, complete))
            })
            .flatten()
        else {
            return Ok(true);
        };
        if !block && !complete {
            return Ok(false);
        }
        // The input settles at this observation. Once the
        // last write end has closed, the drain thread sees
        // the pipe's end and finishes: join it before
        // reading the collected bytes, so the snapshot
        // cannot race bytes the thread has not yet read
        // out of the pipe (a snapshot that loses that race
        // settles a truncated input -- an empty one, for a
        // short write). A blocking observation with a
        // write end still open settles for the bytes
        // collected so far instead, as documented above;
        // the thread is left to finish on its own there.
        if complete {
            let drain = self
                .with_child(id, |state| {
                    state.tool.as_mut()?.stdin_drain.take()
                })
                .flatten();
            if let Some(drain) = drain {
                let _ = drain.join();
            }
        }
        // A piped stdin is the collected pipe bytes; a
        // file-wired stdin is read at the observation,
        // from the duplicate taken at spawn.
        let stdin = if stdin_piped {
            Some(
                self.with_child(id, |state| -> Option<Vec<u8>> {
                    Some(state.tool.as_ref()?.input.lock().unwrap().clone())
                })
                .flatten()
                .unwrap_or_default(),
            )
        } else {
            let source = self
                .with_child(id, |state| {
                    state.tool.as_mut()?.stdin_source.take()
                })
                .flatten();
            source.map(|mut file| {
                use std::io::Read as _;
                let mut buf = Vec::new();
                let _ = file.read_to_end(&mut buf);
                buf
            })
        };
        let outcome = match tool_outcome(
            self.tool_interception(),
            &command,
            false,
            stdin,
        )? {
            Some(outcome) => outcome,
            None => {
                return Err(unsupported(format!(
                    "spawning program `{}` is not runtime-supported (the process model does not start child processes)",
                    String::from_utf8_lossy(&command.program)
                )));
            }
        };
        // Distribute the outcome's bytes and settle the
        // end: a piped stream's bytes go into its pipe, a
        // stream wired any other way collects in the
        // child's buffers behind its `pre_exec` prefix,
        // exactly what the end's relay routes.
        let (out_write, err_write) = self
            .with_child(id, |state| {
                state.finished = Some(outcome.exit_code);
                let tool = state.tool.as_mut()?;
                if tool.stdout_write.is_none() {
                    let mut bytes =
                        std::mem::take(&mut tool.prefix_stdout);
                    bytes.extend_from_slice(&outcome.stdout);
                    state.stdout = bytes;
                }
                if tool.stderr_write.is_none() {
                    let mut bytes =
                        std::mem::take(&mut tool.prefix_stderr);
                    bytes.extend_from_slice(&outcome.stderr);
                    state.stderr = bytes;
                }
                Some((tool.stdout_write.take(), tool.stderr_write.take()))
            })
            .flatten()
            .unwrap_or((None, None));
        // The writers' handles are kept in the child
        // state: the observation that settles the child's
        // end joins a finished writer to learn whether
        // its delivery met a broken pipe, which is the
        // child's own end (see
        // `tool_child_delivery_end`).
        let stdout_writer = out_write.map(|mut file| {
            let bytes = outcome.stdout.clone();
            std::thread::spawn(move || {
                use std::io::Write as _;
                file.write_all(&bytes)
            })
        });
        let stderr_writer = err_write.map(|mut file| {
            let bytes = outcome.stderr.clone();
            std::thread::spawn(move || {
                use std::io::Write as _;
                file.write_all(&bytes)
            })
        });
        self.with_child(id, |state| {
            if let Some(tool) = state.tool.as_mut() {
                if tool.stdout_writer.is_none() {
                    tool.stdout_writer = stdout_writer;
                }
                if tool.stderr_writer.is_none() {
                    tool.stderr_writer = stderr_writer;
                }
            }
        });
        Ok(true)
    }

    /// Drive the deferred invocation of a tool child
    /// whose piped stream the guest is about to read
    /// (see `tool_child_observe`): a read on the stream
    /// is a blocking observation of the child's end.
    /// Natively the child is already running and the
    /// read waits only for the bytes it produces; here
    /// the invocation is what produces them, and it
    /// runs at an observation of the end -- so a guest
    /// that reads a tool child's stream before it waits
    /// would otherwise block forever on a pipe whose
    /// only writer is the unanswered invocation, while
    /// the wait that answers it stands behind the read
    /// (the shape of tests/run-make/broken-pipe-no-ice,
    /// whose recipe reads the child's stderr to its end
    /// before it waits). The read settles the invocation
    /// with the blocking observation's input semantics,
    /// and then reads the bytes the answer delivered,
    /// as it would a host child's.
    pub(super) fn tool_child_settle_stream_read(
        &mut self,
        file: u64,
    ) -> InterpResult<()> {
        // The read may name the stream's entry directly
        // (a child stream handle carries its entry) or
        // through the descriptor routing (a
        // `from_raw_fd` handle over the number the
        // entry carries): settle for either spelling.
        let mut candidates = vec![file];
        if let Some(entry) = self.desc_entry_id(file) {
            candidates.push(entry);
        }
        for candidate in candidates {
            if let Some(id) = self.tool_child_with_stream(candidate) {
                self.tool_child_observe(id, true)?;
                return Ok(());
            }
        }
        Ok(())
    }

    /// Settle a tool child's end against its delivery
    /// (see `tool_child_observe`): the invocation's
    /// answer stands as the child's end unless
    /// delivering the answer's bytes met a broken pipe
    /// -- a finished writer thread whose write the pipe
    /// refused, or the end's relay into a file-wired
    /// stream (the `child_relay` report). A real child
    /// whose write meets a broken pipe dies on SIGPIPE
    /// when the disposition it starts with is the
    /// default, as a tool child's is (see
    /// `child_sigpipe`): the runner is a run to
    /// completion whose report cannot carry that death
    /// -- it happened on the guest's side of the stream
    /// -- so the child's end becomes the signal's, in
    /// the negative convention of a finished child.
    /// With SIGPIPE ignored the write merely fails and
    /// the answer's end stands.
    ///
    /// Only a finished writer is joined: one still
    /// writing has a reader that is still there (a
    /// stream the guest took out of the `Child` and has
    /// not drained is that reader's affair, as it is
    /// natively), and joining it here would hang the
    /// very wait it serves; its delivery settles no
    /// broken pipe this observation can see.
    fn tool_child_delivery_end(
        &mut self,
        id: u64,
        code: i32,
        relay_broken_pipe: bool,
    ) -> i32 {
        let writers = self
            .with_child(id, |state| {
                let tool = state.tool.as_mut()?;
                Some((
                    tool.stdout_writer.take(),
                    tool.stderr_writer.take(),
                ))
            })
            .flatten()
            .unwrap_or((None, None));
        let mut broken_pipe = relay_broken_pipe;
        let mut keep = (None, None);
        for (slot, writer) in [
            (&mut keep.0, writers.0),
            (&mut keep.1, writers.1),
        ] {
            match writer {
                Some(handle) if handle.is_finished() => {
                    if let Ok(Err(error)) = handle.join() {
                        if error.kind()
                            == std::io::ErrorKind::BrokenPipe
                        {
                            broken_pipe = true;
                        }
                    }
                }
                other => *slot = other,
            }
        }
        if keep.0.is_some() || keep.1.is_some() {
            self.with_child(id, |state| {
                if let Some(tool) = state.tool.as_mut() {
                    if tool.stdout_writer.is_none() {
                        tool.stdout_writer = keep.0;
                    }
                    if tool.stderr_writer.is_none() {
                        tool.stderr_writer = keep.1;
                    }
                }
            });
        }
        if broken_pipe && self.child_sigpipe() == 0 {
            self.with_child(id, |state| {
                state.finished = Some(-13)
            });
            -13
        } else {
            code
        }
    }

    /// End a tool child whose invocation has not been
    /// answered (see `tool_spawn`): the kill lands before
    /// its program completes, so the invocation never runs
    /// and the child stands ended by the signal, as a host
    /// child's kill settles it; the held write ends drop
    /// with the payload, giving the guest's reads their end
    /// of stream.
    pub(super) fn tool_child_kill(&mut self, id: u64) {
        self.with_child(id, |state| {
            if state.finished.is_none() {
                state.finished = Some(-9);
                if let Some(tool) = state.tool.as_mut() {
                    tool.stdout_write = None;
                    tool.stderr_write = None;
                }
            }
        });
    }

    /// Resolve the host files a command's file-form stdio
    /// configurations name: a duplicate of each named
    /// file-table entry, in stdin/stdout/stderr order, for
    /// the spawn request to wire into the child (see
    /// `ProcessStdio::Fd`). A configuration naming a file
    /// the run does not hold -- a handle closed already, or
    /// a fabricated descriptor number that names no entry --
    /// makes the invocation unsupported: running it with a
    /// guessed wiring would wire the wrong stream.
    fn stdio_files(
        &self,
        state: &crate::interp::CommandState,
    ) -> InterpResult<[Option<std::fs::File>; 3]> {
        let mut files = [None, None, None];
        for (slot, config) in files.iter_mut().zip([
            state.stdin_stdio,
            state.stdout_stdio,
            state.stderr_stdio,
        ]) {
            if let Some(crate::interp::StdioConfig::File(id)) = config {
                // The configuration names a guest
                // descriptor: what it denotes is the
                // descriptor routing's current answer (a
                // `from_raw_fd` handle over a descriptor
                // the guest rerouted with `dup2` denotes
                // the reroute's file, not the number's
                // default).
                *slot = Some(self.desc_file_clone(id).ok_or_else(
                    || {
                        unsupported(
                            "a stdio configuration naming a file this run does not hold"
                                .to_string(),
                        )
                    },
                )?);
            }
        }
        Ok(files)
    }

    /// Close the file-table entries a command's stdio
    /// configurations named, once a spawn has taken the
    /// wiring: the child holds its own duplicate of each
    /// descriptor, and the builder's `Stdio` -- the
    /// parent-side owner, whose drop the model does not
    /// observe -- must not keep the parent's end open. For
    /// the stdin wiring this is what delivers EPIPE to a
    /// producer whose stdout handle the guest handed to a
    /// consumer's stdin: once the consumer is spawned and
    /// later exits, no reader remains and the producer's
    /// writes meet a broken pipe, as they do natively once
    /// the builder is gone. The stdout and stderr wirings
    /// carry the symmetric obligation in the other
    /// direction: a taken `ChildStdin` handed to a second
    /// child's stdout is the only writer end of the first
    /// child's stdin pipe once that child is spawned, so
    /// a parent copy left open keeps the first child from
    /// ever observing end-of-file on its stdin -- it reads
    /// forever and the guest's wait on it never returns
    /// (the pipe chain of `tests/ui/std/stdio-from.rs`
    /// deadlocked this way). The stderr wiring is the one
    /// exception, at the caller's direction
    /// (`close_stderr`): a self-child's stderr is not
    /// wired into the child but collected by the host and
    /// written into the named file by the model once the
    /// child's end is observed, so that entry must outlive
    /// the spawn (and a run-to-completion) that started
    /// the child.
    fn close_wired_stdio(
        &self,
        state: &crate::interp::CommandState,
        close_stderr: bool,
    ) {
        for (slot, config) in [
            state.stdin_stdio,
            state.stdout_stdio,
            state.stderr_stdio,
        ]
        .into_iter()
        .enumerate()
        {
            if slot == 2 && !close_stderr {
                continue;
            }
            if let Some(crate::interp::StdioConfig::File(id)) = config {
                if let Some(entry) = self.desc_entry_id(id) {
                    // The stdin wiring closes whatever it
                    // names, as it always has. The stdout
                    // and stderr wirings close only a child
                    // pipe end: a file or descriptor the
                    // guest itself opened or numbered stays
                    // the guest's to close (it may name the
                    // descriptor again -- a `close` of the
                    // number, a `dup2` restore -- where a
                    // taken child pipe handle has no guest
                    // lifetime left at all: its owner was
                    // the builder's `Stdio`, and this close
                    // is that owner's drop).
                    if slot == 0 || self.is_child_stream_file(entry) {
                        self.file_handle_closed(entry);
                    }
                }
            }
        }
    }

    /// Write bytes a child's stream produced into the file
    /// its stdio configuration names (see `StdioRoute::File`):
    /// the stream was redirected to that file, so its bytes
    /// land there and nowhere else. A file the run no longer
    /// holds, or a write the host refuses, is not the
    /// parent's error: a native child's redirected stream
    /// fails on the child's side, never in the parent's
    /// wait.
    pub(super) fn write_stdio_file(
        &self,
        config: Option<crate::interp::StdioConfig>,
        bytes: &[u8],
    ) {
        let _ = self.write_stdio_file_kind(config, bytes);
    }

    /// [`Self::write_stdio_file`], reporting the kind of
    /// the write's failure when a write was attempted
    /// and the host refused it: the child-end path reads
    /// a broken pipe as the child's own end (see
    /// `tool_child_delivery_end`); every other caller
    /// keeps the standing treatment above.
    fn write_stdio_file_kind(
        &self,
        config: Option<crate::interp::StdioConfig>,
        bytes: &[u8],
    ) -> Option<std::io::ErrorKind> {
        if let Some(crate::interp::StdioConfig::File(id)) = config {
            if let Some(entry) = self.desc_entry_id(id) {
                return self
                    .with_file(entry, |file| {
                        use std::io::Write as _;
                        file.write_all(bytes)
                            .err()
                            .map(|error| error.kind())
                    })
                    .flatten();
            }
        }
        None
    }

    /// Which of the guest `Child` value's stdio slots still
    /// hold their handle (a `Some` slot the guest has not
    /// taken out). The blocking child operations act on the
    /// handles the `Child` itself still holds -- std drops
    /// its stdin handle before waiting, and `wait_with_output`
    /// collects the streams it still holds -- so they consult
    /// the receiver value's slots.
    pub(super) fn child_slots_of(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<(bool, bool, bool)> {
        let resolved = self.resolve_value(frames, value)?;
        let present =
            |slot: &Value| matches!(slot, Value::Enum { variant: 1, .. });
        Ok(match &resolved {
            Value::Enum { fields, .. } if fields.len() == 4 => (
                present(&fields[1]),
                present(&fields[2]),
                present(&fields[3]),
            ),
            _ => (false, false, false),
        })
    }

    /// Start collecting the child's stream bytes on drain
    /// threads for the streams this observation needs: an
    /// inherited (relayed) stream, and a piped stream whose
    /// handle the `Child` still holds (a taken stream belongs
    /// to the guest, which reads it itself). Collection runs
    /// alongside the child, so a child that fills its pipes
    /// is never starved by a parent blocked in `wait`, as
    /// std's own collection runs alongside.
    ///
    /// A stream whose source is a regular file -- a
    /// re-executed child's channelled stderr -- is collected
    /// only once the child is finished (`child_finished`):
    /// a regular file does not hold a reader at its current
    /// end the way a pipe does, so a drain started while the
    /// writer still runs would gather only the prefix
    /// written so far and report the stream drained. Once
    /// the child is finished the file's content is complete.
    fn child_start_drains(
        &self,
        id: u64,
        slots: (bool, bool, bool),
        child_finished: bool,
    ) {
        let Some((out_file, err_file, out_cfg, err_cfg, started)) =
            self.with_child(id, |state| {
                (
                    state.stdout_file,
                    state.stderr_file,
                    state.stdout_stdio,
                    state.stderr_stdio,
                    (
                        state.drains.iter().any(|(is_err, _)| !*is_err),
                        state.drains.iter().any(|(is_err, _)| *is_err),
                    ),
                )
            })
        else {
            return;
        };
        let mut drains = Vec::new();
        for (is_err, file, cfg, slot, already) in [
            (false, out_file, out_cfg, slots.1, started.0),
            (true, err_file, err_cfg, slots.2, started.1),
        ] {
            let route = stdio_route(cfg, false);
            let wanted = route == StdioRoute::Relay
                || route == StdioRoute::File
                || (cfg == Some(crate::interp::StdioConfig::Piped) && slot);
            if already || !wanted {
                continue;
            }
            let Some(file_id) = file else { continue };
            let regular_file = self
                .with_file(file_id, |file| {
                    file.metadata()
                        .map(|meta| meta.file_type().is_file())
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if regular_file && !child_finished {
                continue;
            }
            let Some(Ok(mut clone)) =
                self.with_file(file_id, |file| file.try_clone())
            else {
                continue;
            };
            drains.push((
                is_err,
                std::thread::spawn(move || {
                    let mut bytes = Vec::new();
                    let _ =
                        std::io::Read::read_to_end(&mut clone, &mut bytes);
                    bytes
                }),
            ));
        }
        if !drains.is_empty() {
            self.with_child(id, |state| state.drains.extend(drains));
        }
    }

    /// Move finished drain threads' bytes into the child's
    /// collected buffers; with `join_all`, wait for every
    /// drain (a blocking call's collection completes there).
    /// Returns whether no drain remains in flight.
    fn child_pump_drains(&self, id: u64, join_all: bool) -> bool {
        let mut handles = Vec::new();
        let remaining = self
            .with_child(id, |state| {
                let mut kept = Vec::new();
                for drain in std::mem::take(&mut state.drains) {
                    if join_all || drain.1.is_finished() {
                        handles.push(drain);
                    } else {
                        kept.push(drain);
                    }
                }
                let remaining = !kept.is_empty();
                state.drains = kept;
                remaining
            })
            .unwrap_or(false);
        for (is_err, handle) in handles {
            let bytes = handle.join().unwrap_or_default();
            self.with_child(id, |state| {
                if is_err {
                    state.stderr.extend_from_slice(&bytes);
                } else {
                    state.stdout.extend_from_slice(&bytes);
                }
            });
        }
        !remaining
    }

    /// Relay the child's inherited streams into the guest's
    /// own streams, once their collected bytes are complete:
    /// the end observed and every drain collected. Reports
    /// whether a file-wired stream's delivery met a broken
    /// pipe (see `tool_child_delivery_end`); every other
    /// relay failure stays the child's own affair, as the
    /// standing treatment has it.
    fn child_relay(&mut self, id: u64) -> bool {
        let Some((finished, relayed, drained, out_cfg, err_cfg)) =
            self.with_child(id, |state| {
                (
                    state.finished.is_some(),
                    state.relayed,
                    state.drains.is_empty(),
                    state.stdout_stdio,
                    state.stderr_stdio,
                )
            })
        else {
            return false;
        };
        if !finished || relayed || !drained {
            return false;
        }
        let (stdout, stderr) = self
            .with_child(id, |state| {
                (state.stdout.clone(), state.stderr.clone())
            })
            .expect("child entry present");
        let mut broken_pipe = false;
        match stdio_route(out_cfg, false) {
            StdioRoute::Relay => {
                self.push_output(&String::from_utf8_lossy(&stdout));
            }
            StdioRoute::File => {
                broken_pipe |= self.write_stdio_file_kind(
                    out_cfg,
                    &stdout,
                ) == Some(std::io::ErrorKind::BrokenPipe);
            }
            _ => {}
        }
        match stdio_route(err_cfg, false) {
            StdioRoute::Relay => {
                self.push_error_output(&String::from_utf8_lossy(&stderr));
            }
            StdioRoute::File => {
                broken_pipe |= self.write_stdio_file_kind(
                    err_cfg,
                    &stderr,
                ) == Some(std::io::ErrorKind::BrokenPipe);
            }
            _ => {}
        }
        self.with_child(id, |state| state.relayed = true);
        broken_pipe
    }

    /// Observe the end of the child with the given id,
    /// waiting for it when `block` is set. A blocking call
    /// first closes the stdin end the `Child` still holds
    /// (std's `wait` / `wait_with_output` drop that handle
    /// before waiting, so a child reading its stdin to the
    /// end sees EOF) and starts collecting the streams the
    /// `Child` still holds; on the first observation of the
    /// end, the inherited streams are relayed into the
    /// guest's own streams once their bytes are collected,
    /// and the exit code is cached, so every later
    /// observation answers with the same status, as std's
    /// cached status does.
    pub(super) fn child_finish(
        &mut self,
        id: u64,
        block: bool,
        slots: (bool, bool, bool),
    ) -> InterpResult<ChildWait> {
        let Some((host_id, finished)) = self.with_child(id, |state| {
            (state.host_id, state.finished)
        }) else {
            return Err(unsupported(
                "call on a stale child handle".to_string(),
            ));
        };
        if block && slots.0 {
            if let Some(stdin_file) = self
                .with_child(id, |state| state.stdin_file.take())
                .flatten()
            {
                self.file_handle_closed(stdin_file);
            }
        }
        // A tool child (see `tool_spawn`) has no host
        // process to observe: its end is the deferred
        // invocation's answer, driven by the observation
        // itself. Once answered it stands finished, and
        // its streams collect exactly as a host child's do.
        let finished = if finished.is_none()
            && self
                .with_child(id, |state| state.tool.is_some())
                .unwrap_or(false)
        {
            if !self.tool_child_observe(id, block)? {
                return Ok(ChildWait::Running);
            }
            self.with_child(id, |state| state.finished)
                .unwrap_or(None)
        } else {
            finished
        };
        if let Some(code) = finished {
            self.child_start_drains(id, slots, true);
            self.child_pump_drains(id, block);
            let relay_broken_pipe = self.child_relay(id);
            // A tool child's end is its invocation's
            // answer, but delivering the answer's bytes
            // is the child's own last act: bytes that met
            // a broken pipe on their way to their
            // stream's target end the child on SIGPIPE,
            // as the real program's write would have
            // (see `tool_child_delivery_end`).
            let is_tool = self
                .with_child(id, |state| state.tool.is_some())
                .unwrap_or(false);
            let code = if is_tool {
                self.tool_child_delivery_end(
                    id,
                    code,
                    relay_broken_pipe,
                )
            } else {
                code
            };
            return Ok(ChildWait::Finished(code));
        }
        let host = self.process_host().cloned().ok_or_else(|| {
            unsupported("child process without a process host".to_string())
        })?;
        if block {
            self.child_start_drains(id, slots, false);
        }
        let outcome = if block {
            host.0.wait(host_id).map(Some)
        } else {
            host.0.try_wait(host_id)
        };
        let code = match outcome {
            Ok(Some(code)) => code,
            Ok(None) => return Ok(ChildWait::Running),
            Err(crate::interp::ProcessHostError::Io(e)) => {
                return Ok(ChildWait::IoError(host_io_error(&e)));
            }
            Err(crate::interp::ProcessHostError::Failed(reason)) => {
                return Err(unsupported(reason));
            }
        };
        self.with_child(id, |state| state.finished = Some(code));
        self.child_start_drains(id, slots, true);
        self.child_pump_drains(id, block);
        self.child_relay(id);
        Ok(ChildWait::Finished(code))
    }
}

/// `Ok(value)` in the value model.
/// The initial builder state for a command over `program`.
pub(super) fn command_state_new(program: Vec<u8>) -> crate::interp::CommandState {
    crate::interp::CommandState {
        saw_nul: program.contains(&0),
        program,
        args: Vec::new(),
        argv0: None,
        envs: Vec::new(),
        env_clear: false,
        cwd: None,
        stdout_stdio: None,
        stderr_stdio: None,
        stdin_stdio: None,
        uid: None,
        gid: None,
        groups: None,
        pre_exec: Vec::new(),
        pre_exec_rlimits: Vec::new(),
    }
}

/// The value a sys `Command` has in the interpreter: an
/// aggregate in the real layout's first three field positions.
/// Field 0 (the `program` slot) carries the command id -- the
/// program's bytes live in the command table ([`CommandState`]),
/// not in the value. Field 1 (the `args` slot) is an empty
/// placeholder; the arguments live in the table too. Field 2
/// (the `env` slot) carries the environment-editor handle for
/// the same command: std bodies inlined into the caller form
/// the `&mut command.env` place directly (`Command::envs`
/// reaches `CommandEnv::set` through `env_mut()`, whose body is
/// `&mut self.env`), and the `CommandEnv` builtins resolve that
/// place's value back to the command -- so the slot must hold
/// an initialised value denoting the command, exactly what
/// `ProcessCommandEnvMut` fabricates for the non-inlined path.
/// The remaining fields are never materialised: no modelled
/// path projects them, and the one-field handle this replaces
/// was already short of the real layout in the same way.
pub(super) fn command_value(id: u64) -> Value {
    Value::Enum {
        variant: 0,
        fields: vec![Value::Uint(u128::from(id)), Value::Unit, id_handle(id)],
    }
}

/// The command id a handle value carries, at whichever nesting
/// the value arrives with (the bare handle, the sys `Command`
/// aggregate, or the aggregate inside the public `Command`).
pub(super) fn command_handle_id(value: &Value) -> Option<u64> {
    let mut cur = value;
    loop {
        match cur {
            Value::Uint(id) => return Some(*id as u64),
            Value::Enum { fields, .. } if fields.len() == 1 => {
                cur = &fields[0];
            }
            // The sys `Command` aggregate (`command_value`): its
            // first field carries the id directly.
            Value::Enum { fields, .. }
                if matches!(fields.first(), Some(Value::Uint(_))) =>
            {
                cur = &fields[0];
            }
            _ => return None,
        }
    }
}

pub(super) const ERROR_KIND_INVALID_INPUT: u32 = 20;
/// The `errno` for a missing file or directory.
const ERRNO_NOT_FOUND: i32 = 2;
/// The `errno` for a wait on a process that is not a
/// child of the caller.
const ERRNO_NO_CHILD: i32 = 10;
/// The `errno` for a permission failure.
const ERRNO_PERMISSION_DENIED: i32 = 13;
/// The `errno` for a path component that is not a directory.
const ERRNO_NOT_A_DIRECTORY: i32 = 20;

/// Whether `candidate` could be executed as a program: it must
/// exist, not be a directory, and carry an execute bit. The
/// error is the `errno` the native spawn reports for it.
fn check_executable(candidate: &std::path::Path) -> Result<(), i32> {
    match std::fs::metadata(candidate) {
        Ok(m) if m.is_dir() => Err(ERRNO_PERMISSION_DENIED),
        Ok(m) if !host_executable(&m) => Err(ERRNO_PERMISSION_DENIED),
        Ok(_) => Ok(()),
        Err(_) => Err(ERRNO_NOT_FOUND),
    }
}

/// Whether the host metadata carries an execute
/// permission: the Unix mode's execute bits. Windows has
/// no execute bit — a non-directory file is executable as
/// far as this gate can honestly tell (the gate only
/// vetoes spawns that would fail natively; a program that
/// would start is reported as a named unsupported error
/// by the caller).
#[cfg(unix)]
fn host_executable(md: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    md.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn host_executable(_md: &std::fs::Metadata) -> bool {
    true
}

/// Resolve a command's program the way `execvp` does at spawn:
/// a program containing a path separator is used as-is
/// (relative to the child's working directory when one is set);
/// any other program is searched along the effective `PATH`
/// (the command's own `PATH` entry wins over the inherited one,
/// as in std's environment capture). `Ok` is the path the
/// search settled on -- the program the invocation denotes,
/// which a bare name under a command-specific `PATH` owes to
/// the search, not to the working directory; `Err` is the
/// `errno` the failed spawn reports.
fn resolve_program(state: &crate::interp::CommandState) -> Result<std::path::PathBuf, i32> {
    // A program name with no host string form on this
    // platform names no file the host could execute: the
    // resolution fails as not-found.
    let Some(program) = crate::platform::os_str_from_bytes(&state.program)
    else {
        return Err(ERRNO_NOT_FOUND);
    };
    if state.program.contains(&b'/') {
        let candidate = if state.program.starts_with(b"/") {
            std::path::PathBuf::from(program)
        } else {
            match &state.cwd {
                Some(cwd) => {
                    let Some(cwd_os) =
                        crate::platform::os_str_from_bytes(cwd)
                    else {
                        return Err(ERRNO_NOT_FOUND);
                    };
                    std::path::Path::new(cwd_os).join(program)
                }
                None => std::path::PathBuf::from(program),
            }
        };
        return check_executable(&candidate).map(|()| candidate);
    }
    // The effective PATH: the inherited environment with the
    // command's entries applied in order.
    let mut path_var: Option<Vec<u8>> = std::env::var_os("PATH")
        .and_then(|v| {
            crate::platform::os_str_bytes(&v).map(|b| b.into_owned())
        });
    if state.env_clear {
        path_var = None;
    }
    for (key, value) in &state.envs {
        if key == b"PATH" {
            path_var = value.clone();
        }
    }
    let search: Vec<u8> = path_var.unwrap_or_else(|| b"/bin:/usr/bin".to_vec());
    let mut denied = false;
    let Some(search_os) = crate::platform::os_str_from_bytes(&search)
    else {
        return Err(ERRNO_NOT_FOUND);
    };
    for dir in std::env::split_paths(search_os) {
        let candidate = dir.join(program);
        match check_executable(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(ERRNO_PERMISSION_DENIED) => denied = true,
            Err(_) => {}
        }
    }
    Err(if denied {
        ERRNO_PERMISSION_DENIED
    } else {
        ERRNO_NOT_FOUND
    })
}

/// The `io::Error` a spawn of this command fails with, if it
/// fails before any program starts: a NUL byte in the program
/// or an argument is std's `InvalidInput` const error, a bad
/// working directory fails the spawn's `chdir`, and an
/// unresolvable program fails the `exec`. `None` means the
/// program would start — which the process model does not do,
/// so the caller reports it as a named unsupported error.
/// The spawn gate for a command: the `io::Error` the spawn
/// fails with, if it fails at all. A program the run's tool
/// interception claims by name is exempt from the filesystem
/// resolution `process_spawn_error` performs: the host side
/// has taken responsibility for that program, so whether it
/// can start is the host's call. The claimed name in a plain
/// run is the guest's own program -- a source path, which the
/// filesystem check would refuse as not executable even
/// though the host runs it by re-interpreting the source.
/// The run's configured guest executable is exempt for the
/// same reason: the path `current_exe` hands the guest names
/// the run's native stand-in, a file the guest never runs as
/// itself -- the host carries a spawn of it as a self-run.
/// Resolving that stand-in through the filesystem judges the
/// wrong thing, and on the Windows measurement hosts the
/// spawn was refused once the configured path replaced the
/// driver path there (Issue #1312).
pub(super) fn spawn_gate_error(
    interception: Option<&crate::interp::ToolInterception>,
    state: &crate::interp::CommandState,
    guest_exe: Option<&[u8]>,
) -> Option<Value> {
    if let Some(error) = process_spawn_intrinsic_error(state) {
        return Some(error);
    }
    if let Some(interception) = interception {
        if interception.claims(&state.program) {
            return None;
        }
    }
    if guest_exe.is_some_and(|exe| exe == state.program.as_slice()) {
        return None;
    }
    process_spawn_error(state)
}

/// The spawn errors std's own preparation produces from
/// the command itself, before any program is looked up: a
/// NUL anywhere in the invocation, and a working directory
/// that does not name a directory. These hold whoever
/// carries the spawn out -- the host's runner for a claimed
/// program starts its subprocess under the same directory
/// and with the same strings, and can only fail the whole
/// run where the native spawn returns the error.
fn process_spawn_intrinsic_error(
    state: &crate::interp::CommandState,
) -> Option<Value> {
    if state.saw_nul {
        return Some(io_simple_error_value(ERROR_KIND_INVALID_INPUT));
    }
    if let Some(cwd) = &state.cwd {
        let Some(cwd_os) = crate::platform::os_str_from_bytes(cwd)
        else {
            return Some(io_os_error_value(ERRNO_NOT_FOUND));
        };
        let dir = std::path::Path::new(cwd_os);
        match std::fs::metadata(dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Some(io_os_error_value(ERRNO_NOT_A_DIRECTORY)),
            Err(_) => return Some(io_os_error_value(ERRNO_NOT_FOUND)),
        }
    }
    None
}

fn process_spawn_error(state: &crate::interp::CommandState) -> Option<Value> {
    if let Some(error) = process_spawn_intrinsic_error(state) {
        return Some(error);
    }
    match resolve_program(state) {
        Ok(_) => None,
        Err(code) => Some(io_os_error_value(code)),
    }
}

/// One host pipe for a tool child's stream, as the two
/// `File`s the file model carries (the platform seam makes
/// the same transfer as for `pipe(2)`; see
/// `exec_libc_pipe`): a host that cannot make the transfer
/// declines the spawn rather than inventing an end.
fn tool_pipe_pair() -> InterpResult<(std::fs::File, std::fs::File)> {
    let (reader, writer) = std::io::pipe().map_err(|e| {
        unsupported(format!(
            "spawning a tool child: cannot create a pipe: {e}"
        ))
    })?;
    match (
        crate::platform::file_from_pipe_reader(reader),
        crate::platform::file_from_pipe_writer(writer),
    ) {
        (Some(read_file), Some(write_file)) => Ok((read_file, write_file)),
        _ => Err(unsupported(
            "spawning a tool child: pipe is not modelled on this host platform"
                .to_string(),
        )),
    }
}

/// The OS error function table the model answers for
/// `get_os_functions`: std's unix entries, by name (all three
/// entries are the builtins above).
pub(super) fn os_functions_table(interp: &Interpreter) -> Value {
    Value::Enum {
        variant: 0,
        fields: vec![
            Value::FnPtr(interp.fn_address("std::sys::io::error::unix::format_error")),
            Value::FnPtr(interp.fn_address("std::sys::io::error::unix::decode_error_kind")),
            Value::FnPtr(interp.fn_address("std::sys::io::error::unix::is_interrupted")),
        ],
    }
}

/// std's unix `decode_error_kind`: the `ErrorKind` discriminant
/// for an `errno` (Linux values). Mirrors the table in
/// `std::sys::io::error::unix` entry for entry; anything not
/// listed is `Uncategorized` (43).
pub(super) fn decode_error_kind_unix(errno: i32) -> u32 {
    match errno {
        7 => 34,   // E2BIG -> ArgumentListTooLong
        98 => 8,   // EADDRINUSE -> AddrInUse
        99 => 9,   // EADDRNOTAVAIL -> AddrNotAvailable
        16 => 28,  // EBUSY -> ResourceBusy
        103 => 6,  // ECONNABORTED -> ConnectionAborted
        111 => 2,  // ECONNREFUSED -> ConnectionRefused
        104 => 3,  // ECONNRESET -> ConnectionReset
        35 => 30,  // EDEADLK -> Deadlock
        122 => 26, // EDQUOT -> QuotaExceeded
        17 => 12,  // EEXIST -> AlreadyExists
        27 => 27,  // EFBIG -> FileTooLarge
        113 => 4,  // EHOSTUNREACH -> HostUnreachable
        4 => 35,   // EINTR -> Interrupted
        22 => 20,  // EINVAL -> InvalidInput
        21 => 15,  // EISDIR -> IsADirectory
        40 => 18,  // ELOOP -> FilesystemLoop
        2 => 0,    // ENOENT -> NotFound
        12 => 38,  // ENOMEM -> OutOfMemory
        28 => 24,  // ENOSPC -> StorageFull
        31 => 32,  // EMLINK -> TooManyLinks
        36 => 33,  // ENAMETOOLONG -> InvalidFilename
        100 => 10, // ENETDOWN -> NetworkDown
        101 => 5,  // ENETUNREACH -> NetworkUnreachable
        107 => 7,  // ENOTCONN -> NotConnected
        20 => 14,  // ENOTDIR -> NotADirectory
        39 => 16,  // ENOTEMPTY -> DirectoryNotEmpty
        32 => 11,  // EPIPE -> BrokenPipe
        30 => 17,  // EROFS -> ReadOnlyFilesystem
        29 => 25,  // ESPIPE -> NotSeekable
        116 => 19, // ESTALE -> StaleNetworkFileHandle
        110 => 22, // ETIMEDOUT -> TimedOut
        26 => 29,  // ETXTBSY -> ExecutableFileBusy
        18 => 31,  // EXDEV -> CrossesDevices
        115 => 39, // EINPROGRESS -> InProgress
        24 | 23 => 40, // EMFILE | ENFILE -> TooManyOpenFiles
        5 => 41,   // EIO -> InputOutputError
        13 | 1 => 1, // EACCES | EPERM -> PermissionDenied
        38 => 36,  // ENOSYS -> Unsupported
        95 => 36,  // EOPNOTSUPP / ENOTSUP -> Unsupported
        11 => 13,  // EAGAIN / EWOULDBLOCK -> WouldBlock
        _ => 43,   // Uncategorized
    }
}

pub(super) fn ok_result(value: Value) -> Value {
    Value::Enum {
        variant: 0,
        fields: vec![value],
    }
}

/// `Err(value)` in the value model.
pub(super) fn err_result(value: Value) -> Value {
    Value::Enum {
        variant: 1,
        fields: vec![value],
    }
}

/// The `str::Utf8Error` value for a host validation failure:
/// the struct's `valid_up_to` and `error_len` fields, in the
/// model's aggregate shape.
pub(super) fn utf8_error_value(error: &std::str::Utf8Error) -> Value {
    Value::Enum {
        variant: 0,
        fields: vec![
            Value::Uint(u128::from(error.valid_up_to() as u64)),
            match error.error_len() {
                Some(n) => Value::Enum {
                    variant: 1,
                    fields: vec![Value::Uint(n as u128)],
                },
                None => Value::Enum {
                    variant: 0,
                    fields: Vec::new(),
                },
            },
        ],
    }
}

/// A one-field handle value carrying an id: the shape of the
/// thread model's `JoinHandle` / `Thread` / `ThreadId` values and
/// of the mpsc `Sender` / `Receiver` handle values.
pub(super) fn id_handle(id: u64) -> Value {
    Value::Enum {
        variant: 0,
        fields: vec![Value::Uint(u128::from(id))],
    }
}

/// A join handle value: `JoinHandle { inner: JoinInner }`, the
/// inner value being the one-field handle of the thread id.
/// Optimizing MIR moves field 0 (the `JoinInner`) out of the
/// handle and calls `JoinInner::join` on it directly, so the
/// nesting is observable: the inner value must have the
/// `JoinInner` type's shape, not the bare id.
pub(super) fn join_handle_value(id: u64) -> Value {
    Value::Enum {
        variant: 0,
        fields: vec![id_handle(id)],
    }
}

/// The thread id a join handle value carries, at whichever
/// nesting the value arrives with: the `JoinHandle` aggregate,
/// the `JoinInner` moved out of it, or the bare id.
pub(super) fn join_handle_id(value: &Value) -> Option<u64> {
    let mut cur = value;
    loop {
        match cur {
            Value::Uint(id) => return Some(*id as u64),
            Value::Enum { fields, .. } if fields.len() == 1 => {
                cur = &fields[0];
            }
            _ => return None,
        }
    }
}

/// The thread name a `std::thread::Builder` value carries (its
/// first field, an `Option<String>` in the real field shape), as
/// host text. `None` for an unnamed builder or a value of an
/// unexpected shape.
/// The stack size a `std::thread::Builder` value carries, in
/// bytes: the builder's second field (the `stack_size` setting
/// `Builtin::ThreadBuilderStackSize` recorded), when it is set.
/// Read at `Builder::spawn` time, where the setting becomes the
/// spawned thread's stack budget.
pub(super) fn builder_thread_stack_size(builder: &Value) -> Option<u64> {
    let Value::Enum { variant: 0, fields } = builder else {
        return None;
    };
    let size_field = fields.get(1)?;
    let Value::Enum {
        variant: 1,
        fields: size_fields,
    } = size_field
    else {
        return None;
    };
    match size_fields.first()? {
        Value::Int(v) if *v >= 0 => Some(*v as u64),
        Value::Uint(v) => Some(*v as u64),
        _ => None,
    }
}

pub(super) fn builder_thread_name(builder: &Value) -> Option<String> {
    let Value::Enum { variant: 0, fields } = builder else {
        return None;
    };
    let name_field = fields.first()?;
    let Value::Enum {
        variant: 1,
        fields: name_fields,
    } = name_field
    else {
        return None;
    };
    let bytes = string_aggregate_bytes(name_fields.first()?)?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Run the configured tool runner for this command, when the
/// command's program is one of the intercepted tool programs --
/// the documentation tool's programs route to their own runner
/// when one is configured -- or, for any other program, the
/// interception's fallback runner when one is configured (the
/// host side answers for artifacts the guest itself produced
/// earlier in the run).
/// `None` when no interception applies, in which case the
/// caller keeps the process model's standing answer. A runner
/// error becomes the run's unsupported error: the tool ran the
/// invocation and reported it cannot be carried out.
pub(super) fn tool_outcome(
    interception: Option<&crate::interp::ToolInterception>,
    state: &crate::interp::CommandState,
    output_captured: bool,
    stdin: Option<Vec<u8>>,
) -> InterpResult<Option<crate::interp::ToolRunOutcome>> {
    let Some(interception) = interception else {
        return Ok(None);
    };
    let runner = if interception.programs.iter().any(|p| p == &state.program) {
        &interception.runner
    } else if interception.doc_programs.iter().any(|p| p == &state.program) {
        match &interception.doc_runner {
            Some(runner) => runner,
            None => return Ok(None),
        }
    } else if let Some(fallback) = &interception.fallback {
        fallback
    } else {
        return Ok(None);
    };
    // The path the spawn resolution settled on rides along:
    // the host side looks its answer up by it, so a bare
    // program name invoked under a command-specific `PATH`
    // reaches the artifact that search found, not a
    // namesake in the working directory (see
    // `ToolRunRequest::resolved_program`). Both callers run
    // this only after the spawn gate has accepted the
    // command, so the resolution is the one that succeeded.
    let resolved_program = resolve_program(state).ok().and_then(|path| {
        crate::platform::os_str_bytes(path.as_os_str())
            .map(|b| b.into_owned())
    });
    let request = crate::interp::ToolRunRequest {
        program: state.program.clone(),
        args: state.args.clone(),
        argv0: state.argv0.clone(),
        envs: state.envs.clone(),
        env_clear: state.env_clear,
        cwd: state.cwd.clone(),
        resolved_program,
        output_captured,
        stdin,
    };
    match (runner.0)(&request) {
        Ok(outcome) => Ok(Some(outcome)),
        Err(reason) => Err(unsupported(reason)),
    }
}

/// The result of observing a child's end (see
/// `Interpreter::child_finish`).
pub(super) enum ChildWait {
    Running,
    Finished(i32),
    IoError(Value),
}

/// What a command's `pre_exec` run settled for its
/// spawn (see [`Interpreter::run_pre_exec`]): the
/// child's working directory when the closures moved
/// it, the bytes the closures wrote to the child's
/// stdout and stderr before its program starts, the
/// resource limits they set for the child, and the
/// `io::Error` value of the first closure that failed
/// -- the spawn's own failure, when it is set -- and
/// the child's own end when a closure's guest outcome
/// ended it before its program started, in the
/// exit-code convention of a finished child (negative
/// for a signal death).
#[derive(Default)]
pub(super) struct PreExecOutcome {
    pub cwd: Option<Vec<u8>>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub rlimits: Vec<(i32, u64, u64)>,
    pub error: Option<Value>,
    pub child_end: Option<i32>,
}

/// The end a `pre_exec` closure's error settles for
/// its child (see `run_pre_exec`), when the error is a
/// guest outcome: a panic aborts the child (SIGABRT,
/// 6), an abort dies on the signal its message names
/// (SIGABRT when it names none), and a
/// `process::exit` ends the child with its code. An
/// interpreter failure settles nothing and propagates
/// as the run's error, as before.
fn pre_exec_child_end(error: &InterpError) -> Option<i32> {
    match error {
        InterpError::Panic { .. } => Some(-6),
        InterpError::Abort { message } => {
            let signal = message
                .strip_prefix("guest terminated by signal ")
                .and_then(|rest| rest.trim().parse::<i32>().ok())
                .unwrap_or(6);
            Some(-signal)
        }
        InterpError::ProcessExit { code } => Some(*code),
        _ => None,
    }
}

/// The run error a child end settles for an `exec`:
/// the replacing process is the child, so its death is
/// the run's -- a signal death as an abort outcome
/// naming the signal, an exit as a process exit.
pub(super) fn child_end_error(end: i32) -> InterpError {
    if end < 0 {
        InterpError::Abort {
            message: format!("guest terminated by signal {}", -end),
        }
    } else {
        InterpError::ProcessExit { code: end }
    }
}

impl PreExecOutcome {
    /// Fold the run's settlement into the command state
    /// a spawn is about to serve: the child's working
    /// directory and limits replace the recorded ones.
    pub(super) fn apply_to(
        &self,
        state: &mut crate::interp::CommandState,
    ) {
        if let Some(cwd) = &self.cwd {
            state.cwd = Some(cwd.clone());
        }
        state.pre_exec_rlimits = self.rlimits.clone();
    }

    /// Prepend the closures' stream bytes to a finished
    /// child's collected streams: the closures ran
    /// before the child's program, so their bytes come
    /// first in both streams.
    pub(super) fn prepend_to(
        &self,
        outcome: &mut crate::interp::ToolRunOutcome,
    ) {
        if !self.stdout.is_empty() {
            let mut stdout = self.stdout.clone();
            stdout.extend_from_slice(&outcome.stdout);
            outcome.stdout = stdout;
        }
        if !self.stderr.is_empty() {
            let mut stderr = self.stderr.clone();
            stderr.extend_from_slice(&outcome.stderr);
            outcome.stderr = stderr;
        }
    }
}

/// The spawn request a command denotes, for the process
/// host: the recorded builder state, the interpreter's own
/// resolution of the program, and the stdio wiring the entry
/// point settles on -- `output` pipes the streams it
/// collects and nulls the child's stdin, `status` / `spawn`
/// inherit what the guest did not configure.
fn process_spawn_request(
    state: &crate::interp::CommandState,
    output_captured: bool,
    stdio_files: [Option<std::fs::File>; 3],
    child_sigpipe: u64,
    guest_exe: Option<&[u8]>,
) -> crate::interp::ProcessSpawnRequest {
    use crate::interp::ProcessStdio;
    let [stdin_file, stdout_file, stderr_file] = stdio_files;
    let wire = |config: Option<crate::interp::StdioConfig>,
                default: ProcessStdio,
                file: Option<std::fs::File>|
     -> ProcessStdio {
        match config {
            Some(crate::interp::StdioConfig::Inherit) => {
                ProcessStdio::Inherit
            }
            Some(crate::interp::StdioConfig::Null) => ProcessStdio::Null,
            Some(crate::interp::StdioConfig::Piped) => ProcessStdio::Piped,
            Some(crate::interp::StdioConfig::File(_)) => match file {
                Some(file) => ProcessStdio::Fd(file),
                // The caller resolves the file of every
                // file-form configuration before the request
                // is built and rejects a missing one; inherit
                // is the neutral wire for one that is absent.
                None => ProcessStdio::Inherit,
            },
            // Rejected by the caller's stdio check before the
            // request is built; inherit is the neutral wire.
            Some(crate::interp::StdioConfig::Unmodelled) => {
                ProcessStdio::Inherit
            }
            None => default,
        }
    };
    crate::interp::ProcessSpawnRequest {
        program: state.program.clone(),
        args: state.args.clone(),
        argv0: state.argv0.clone(),
        envs: state.envs.clone(),
        env_clear: state.env_clear,
        cwd: state.cwd.clone(),
        // A spawn of the run's own guest executable resolves
        // to the configured path itself, the spelling the
        // host's self-run judgement compares against: the
        // filesystem resolution of the native stand-in can
        // come back spelled differently than the path the
        // run configured (on Windows a backslash path goes
        // through the PATH-search branch), and the host then
        // does not recognise its own program (Issue #1312).
        resolved_program: if guest_exe
            .is_some_and(|exe| exe == state.program.as_slice())
        {
            Some(state.program.clone())
        } else {
            resolve_program(state).ok().and_then(|path| {
                crate::platform::os_str_bytes(path.as_os_str())
                    .map(|b| b.into_owned())
            })
        },
        stdin: wire(
            state.stdin_stdio,
            if output_captured {
                ProcessStdio::Null
            } else {
                ProcessStdio::Inherit
            },
            stdin_file,
        ),
        stdout: wire(
            state.stdout_stdio,
            if output_captured {
                ProcessStdio::Piped
            } else {
                ProcessStdio::Inherit
            },
            stdout_file,
        ),
        stderr: wire(
            state.stderr_stdio,
            if output_captured {
                ProcessStdio::Piped
            } else {
                ProcessStdio::Inherit
            },
            stderr_file,
        ),
        child_sigpipe,
        uid: state.uid,
        gid: state.gid,
        groups: state.groups.clone(),
        rlimits: state.pre_exec_rlimits.clone(),
    }
}

/// Reject an invocation the process host cannot wire: a
/// stdio configuration the model does not decode (see
/// `check_stdio_modelled`, which covers the output streams
/// for the tool model; the host also wires the child's
/// stdin, so its configuration is checked here too).
fn check_host_stdio(
    state: &crate::interp::CommandState,
) -> InterpResult<()> {
    for config in [
        state.stdin_stdio,
        state.stdout_stdio,
        state.stderr_stdio,
    ] {
        if config == Some(crate::interp::StdioConfig::Unmodelled) {
            return Err(unsupported(
                "a stdio configuration this run does not model (an unrecognized form)"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

/// A `std::process::Child` value denoting child-table id
/// `id`: the handle -- the sys `Process` value, the id in
/// its first slot and the not-yet-observed status slot
/// empty -- and the three stdio handle slots. A stream the
/// guest configured piped carries its handle value: the
/// pipe end's file-table id under the handle wrapper chain
/// (see `file_value`), so the guest reads and writes the
/// pipe through the ordinary file model, and dropping the
/// handle closes its end. A stream wired any other way
/// leaves its slot empty, as std leaves it.
fn child_value(
    id: u64,
    stdin: Option<u64>,
    stdout: Option<u64>,
    stderr: Option<u64>,
) -> Value {
    let slot = |file: Option<u64>| match file {
        Some(file_id) => some_value(file_value(file_id)),
        None => none_value(),
    };
    Value::Enum {
        variant: 0,
        fields: vec![
            Value::Enum {
                variant: 0,
                fields: vec![Value::Uint(u128::from(id)), none_value()],
            },
            slot(stdin),
            slot(stdout),
            slot(stderr),
        ],
    }
}

/// A `Cow<str>` value over the given bytes: borrowed when
/// they are valid UTF-8, owned with replacement characters
/// otherwise (the host `from_utf8_lossy` semantics); in this
/// model both variants carry the string data itself.
pub(super) fn cow_str_value(bytes: &[u8]) -> Value {
    match std::str::from_utf8(bytes) {
        Ok(text) => Value::Enum {
            variant: 0,
            fields: vec![Value::Str(text.to_string())],
        },
        Err(_) => Value::Enum {
            variant: 1,
            fields: vec![Value::Str(
                String::from_utf8_lossy(bytes).into_owned(),
            )],
        },
    }
}

/// A `Vec<u8>` value in the element-list form: one
/// interpreter `Value` per byte. This is the small-buffer
/// form; a host-supplied buffer past
/// `BYTE_BUFFER_AGGREGATE_LIMIT` takes the real aggregate
/// form instead (see `Interpreter::byte_buffer_value`).
pub(super) fn byte_vec_value(bytes: &[u8]) -> Value {
    Value::Enum {
        variant: 0,
        fields: bytes.iter().map(|b| Value::Uint(u128::from(*b))).collect(),
    }
}

impl<'a> Interpreter<'a> {
    /// An `OsString` value in std's shape: `OsString { inner: Buf {
    /// inner: Vec<u8> } }`, the same nesting `pathbuf_value` builds
    /// for the `OsString` inside a `PathBuf`. The inner vector is
    /// the shared host-ingress byte-buffer value (see
    /// `byte_buffer_value`): a long path or environment value
    /// takes the aggregate form, not the element list.
    pub(super) fn os_string_value(&self, bytes: &[u8]) -> Value {
        Value::Enum {
            variant: 0,
            fields: vec![Value::Enum {
                variant: 0,
                fields: vec![self.byte_buffer_value(bytes)],
            }],
        }
    }
}

/// A `std::process::ExitStatus` value: the platform wait
/// status in std's own layout (the outer struct wraps the sys
/// status struct, which wraps the raw `c_int`). An exited
/// process's raw status carries its code in the high byte; a
/// process ended by a signal carries the signal number in the
/// low byte, as `waitpid` reports it. The guest's own
/// `ExitStatus::code` body decodes it from there.
pub(super) fn exit_status_value(exit_code: i32) -> Value {
    let raw: i32 = if exit_code >= 0 {
        exit_code << 8
    } else {
        -exit_code
    };
    Value::Enum {
        variant: 0,
        fields: vec![Value::Enum {
            variant: 0,
            fields: vec![Value::Int(i128::from(raw))],
        }],
    }
}

/// A `std::process::Output` value: the exit status and the two
/// captured byte vectors, in declaration order.
/// The `Stdio` configuration a stdio argument value
/// denotes. The public `std::process::Stdio` is a one-field
/// wrapper over the sys enum (`Inherit` 0, `Null` 1,
/// `MakePipe` 2, `Fd` 3, `StaticFd` 4); the sys-level setter
/// receives the sys value unwrapped. The `Fd` form denotes
/// the file its payload handle carries: the payload is a
/// file handle value (a `File`, a child pipe handle), whose
/// wrapper chain bottoms out at the file-table id
/// (`file_handle_id`). The value the conversion hands the
/// setter may also arrive as that bare chain under the
/// public wrapper, with no enum layer in between; both
/// shapes decode to the same configuration. A shape the
/// model does not decode is
/// [`StdioConfig::Unmodelled`](crate::interp::StdioConfig::Unmodelled).
fn stdio_config_of(value: &Value) -> crate::interp::StdioConfig {
    use crate::interp::StdioConfig;
    let inner = match value {
        Value::Enum { fields, .. } if fields.len() == 1 => &fields[0],
        other => other,
    };
    match inner {
        Value::Enum { variant: 0, fields } if fields.is_empty() => StdioConfig::Inherit,
        Value::Enum { variant: 1, fields } if fields.is_empty() => StdioConfig::Null,
        Value::Enum { variant: 2, fields } if fields.is_empty() => StdioConfig::Piped,
        Value::Enum { variant: 3, fields } if fields.len() == 1 => {
            match crate::interp::file_handle_id(&fields[0]) {
                Some(id) => StdioConfig::File(id),
                None => StdioConfig::Unmodelled,
            }
        }
        // The bare handle chain (see the doc above): a
        // one-field wrapper chain bottoming out at the
        // file-table id.
        Value::Enum { variant: 0, fields } if fields.len() == 1 => {
            match crate::interp::file_handle_id(inner) {
                Some(id) => StdioConfig::File(id),
                None => StdioConfig::Unmodelled,
            }
        }
        _ => StdioConfig::Unmodelled,
    }
}

/// Record a stdio setter's configuration on the command it
/// names: the builtin's own name says which stream it
/// configures. The stdin configuration is recorded for the
/// process host's wiring (the tool model never feeds a
/// child's stdin and ignores it).
pub(super) fn record_stdio_config(state: &mut crate::interp::CommandState, name: &str, value: &Value) {
    let config = stdio_config_of(value);
    if name.ends_with("::stdout") {
        state.stdout_stdio = Some(config);
    } else if name.ends_with("::stderr") {
        state.stderr_stdio = Some(config);
    } else if name.ends_with("::stdin") {
        state.stdin_stdio = Some(config);
    }
}

/// Reject an invocation whose stdio configuration the
/// model does not route (see `StdioConfig::Unmodelled`):
/// running it with a guessed routing would expose output
/// the guest configured away, or hide output it kept.
pub(super) fn check_stdio_modelled(state: &crate::interp::CommandState) -> InterpResult<()> {
    for config in [state.stdout_stdio, state.stderr_stdio] {
        if config == Some(crate::interp::StdioConfig::Unmodelled) {
            return Err(unsupported(
                "a stdio configuration this run does not model (an unrecognized form)"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

/// Where one stream's bytes go for an invocation, under
/// its configuration: `output` collects the streams it
/// pipes, `status` relays the streams it inherits, and a
/// stream redirected to null -- or, for `status`, to a
/// pipe nobody reads -- goes nowhere observable. An
/// unmodelled configuration never reaches the routing
/// (`check_stdio_modelled` rejects it first); it is
/// grouped with the discards defensively.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StdioRoute {
    Collect,
    Relay,
    Discard,
    /// The stream's bytes go to the file the configuration
    /// names (see `StdioConfig::File`): the invocation's
    /// collected bytes are written into that file-table
    /// entry, and the stream contributes nothing to the
    /// guest's own streams or to its `Output`.
    File,
}

pub(super) fn stdio_route(
    config: Option<crate::interp::StdioConfig>,
    output_captured: bool,
) -> StdioRoute {
    use crate::interp::StdioConfig;
    match (config, output_captured) {
        (Some(StdioConfig::File(_)), _) => StdioRoute::File,
        (Some(StdioConfig::Null), _) | (Some(StdioConfig::Unmodelled), _) => {
            StdioRoute::Discard
        }
        (Some(StdioConfig::Piped), false) => StdioRoute::Discard,
        (Some(StdioConfig::Piped), true) | (None, true) => StdioRoute::Collect,
        (Some(StdioConfig::Inherit), _) | (None, false) => StdioRoute::Relay,
    }
}

/// The largest byte buffer the element-list form
/// (`byte_vec_value`) may carry: past this many bytes a
/// host-supplied buffer takes the real aggregate form
/// instead (see `Interpreter::byte_buffer_value`). The
/// rule covers every host-ingress site -- a collected
/// child stream, a file read, an `OsString`'s bytes, the
/// byte vector an error value carries -- because the
/// disease is the same at each of them: the element list
/// stores one interpreter `Value` per byte, and every
/// clone of the value multiplies them.
pub(super) const BYTE_BUFFER_AGGREGATE_LIMIT: usize = 4096;

impl<'a> Interpreter<'a> {
    /// A `std::process::Output` value over a collected
    /// child's streams (see `collected_bytes_value` for the
    /// streams' own shapes).
    pub(super) fn process_output_value(
        &self,
        exit_code: i32,
        stdout: &[u8],
        stderr: &[u8],
    ) -> Value {
        Value::Enum {
            variant: 0,
            fields: vec![
                exit_status_value(exit_code),
                self.collected_bytes_value(stdout),
                self.collected_bytes_value(stderr),
            ],
        }
    }

    /// The `Vec<u8>` value of one collected child stream:
    /// the shared host-ingress byte-buffer value (see
    /// `byte_buffer_value`).
    fn collected_bytes_value(&self, bytes: &[u8]) -> Value {
        self.byte_buffer_value(bytes)
    }

    /// The `Vec<u8>` value of a host-supplied byte buffer:
    /// the value every host-ingress site builds -- a
    /// collected child stream, a file read, an `OsString`'s
    /// bytes, the byte vector an error value carries.
    ///
    /// Small buffers take the element-list form
    /// (`byte_vec_value`), as they always have. A large
    /// buffer cannot: the element list stores one
    /// interpreter `Value` per byte (tens of bytes each), so
    /// a buffer of tens of megabytes -- the
    /// `io-stdout-blocking-writes` record collects
    /// 20 x 100 x 32 KiB = 62.5 MiB of child stdout, and
    /// `parallel-reproducible-build` reads ~5 MiB binaries
    /// and compares them -- materialised gigabytes in the
    /// parent (the read-and-compare cycle of that record
    /// peaked the driver near 9.5 GB of RSS), and every
    /// clone of the value (a move, a field read, an
    /// iteration step) multiplied them, blowing the
    /// driver's per-record memory limit many times over
    /// (measured past 20 GB of RSS for the stdout record).
    /// A large buffer therefore takes the vector's real
    /// aggregate form instead: the bytes live once, as a
    /// byte block in a fresh allocation, the value is the
    /// `[RawVec, len]` pair pointing at it, and cloning the
    /// value is O(1) -- the same shape the guest's own
    /// vector bodies build and consume.
    pub(super) fn byte_buffer_value(&self, bytes: &[u8]) -> Value {
        if bytes.len() <= BYTE_BUFFER_AGGREGATE_LIMIT {
            return byte_vec_value(bytes);
        }
        let len = bytes.len();
        let id = self.alloc_insert(Value::Bytes(bytes.to_vec()));
        self.mark_elem_block(id);
        self.record_alloc_layout(id, len as u64, 1);
        let ptr = Value::Ref(RefTarget::Alloc {
            id,
            projection: Vec::new(),
        });
        Value::Enum {
            variant: 0,
            fields: vec![raw_vec_value(ptr, len), Value::Uint(len as u128)],
        }
    }
}

/// Registration fragment of the builtin name registry: the process environment surface.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn env_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::env::args" => Builtin::EnvArgs,
        "std::env::args_os" => Builtin::EnvArgsOs,
        "std::env::vars" => Builtin::EnvVars,
        "std::env::vars_os" => Builtin::EnvVarsOs,
        "std::env::current_exe" => Builtin::EnvCurrentExe,
        "std::env::var::inner" => Builtin::EnvVarInner,
        "std::env::split_paths" => Builtin::EnvSplitPaths,
        "std::env::join_paths" => Builtin::EnvJoinPaths,
        "std::sys::env::unix::getenv" => Builtin::EnvGetenv,
        "std::sys::env::unix::setenv" => Builtin::EnvSetenv,
        "std::sys::env::unix::unsetenv" => Builtin::EnvUnsetenv,
        "std::env::current_dir" => Builtin::EnvCurrentDir,
        "std::sys::paths::unix::getcwd" => Builtin::EnvCurrentDir,
        "std::env::temp_dir" => Builtin::EnvTempDir,
        "std::sys::paths::unix::temp_dir" => Builtin::EnvTempDir,
        "std::env::home_dir" => Builtin::EnvHomeDir,
        "std::sys::paths::unix::home_dir" => Builtin::EnvHomeDir,
        "std::sys::paths::unix::chdir" => Builtin::SysChdir,
        _ => return None,
    })
}

/// Registration fragment of the builtin name registry: process exit, abort and unreachable.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn process_exit_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::process::exit" => Builtin::ProcessExit,
        "std::process::abort" => Builtin::ProcessAbort,
        "std::intrinsics::abort" | "core::intrinsics::abort" => {
            Builtin::IntrinsicsAbort
        }
        "std::intrinsics::unreachable" | "core::intrinsics::unreachable" => {
            Builtin::IntrinsicsUnreachable
        }
        _ => return None,
    })
}

/// Registration fragment of the builtin name registry: the `Command` builder surface.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn command_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::sys::process::unix::common::Command::new" => Builtin::ProcessCommandNew,
        "std::sys::process::unix::common::Command::arg" => Builtin::ProcessCommandArg,
        "std::sys::process::unix::common::Command::cwd" => Builtin::ProcessCommandCwd,
        "std::sys::process::unix::common::Command::env_mut" => Builtin::ProcessCommandEnvMut,
        "std::sys::process::env::CommandEnv::set" => Builtin::ProcessCommandEnvSet,
        "std::sys::process::env::CommandEnv::remove" => Builtin::ProcessCommandEnvRemove,
        "std::sys::process::env::CommandEnv::clear" => Builtin::ProcessCommandEnvClear,
        "std::sys::process::unix::common::Command::pre_exec" => {
            Builtin::ProcessCommandPreExec
        }
        "std::sys::process::unix::common::Command::stdin" => Builtin::ProcessCommandStdio,
        "std::sys::process::unix::common::Command::stdout" => Builtin::ProcessCommandStdio,
        "std::sys::process::unix::common::Command::stderr" => Builtin::ProcessCommandStdio,
        "std::sys::process::unix::unix::Command::spawn" => Builtin::ProcessSpawn,
        "std::sys::process::unix::unix::Command::exec" => Builtin::ProcessCommandExec,
        "std::env::current_exe" => Builtin::CurrentExe,
        "std::process::id" => Builtin::ProcessId,
        _ => return None,
    })
}

/// Registration fragment of the builtin name registry: the `std::process` public surface.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn command_api_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::process::Command::new" => Builtin::ProcessCommandNewPublic,
        "std::process::Command::arg" => Builtin::ProcessCommandArgPublic,
        "std::process::Command::current_dir" => Builtin::ProcessCommandCwdPublic,
        "std::process::Command::env" => Builtin::ProcessCommandEnvPublic,
        "std::process::Command::env_remove" => Builtin::ProcessCommandEnvRemovePublic,
        "std::process::Command::env_clear" => Builtin::ProcessCommandEnvClearPublic,
        "std::process::Command::stdin" => Builtin::ProcessCommandStdioPublic,
        "std::process::Command::stdout" => Builtin::ProcessCommandStdioPublic,
        "std::process::Command::stderr" => Builtin::ProcessCommandStdioPublic,
        "std::os::unix::process::CommandExt::uid" => Builtin::ProcessCommandUid,
        "std::os::unix::process::CommandExt::gid" => Builtin::ProcessCommandGid,
        "std::os::unix::process::CommandExt::groups" => Builtin::ProcessCommandGroups,
        "std::os::unix::process::CommandExt::arg0" => Builtin::ProcessCommandArg0,
        "std::os::unix::process::CommandExt::pre_exec" => {
            Builtin::ProcessCommandPreExec
        }
        "std::os::unix::process::CommandExt::before_exec" => {
            Builtin::ProcessCommandPreExec
        }
        "std::sys::process::unix::common::Command::set_arg_0" => {
            Builtin::ProcessCommandArg0
        }
        "std::process::Command::spawn" => Builtin::ProcessSpawn,
        "std::os::unix::process::CommandExt::exec" => Builtin::ProcessCommandExec,
        "std::process::Command::output" => Builtin::ProcessOutput,
        "std::process::Command::status" => Builtin::ProcessSpawn,
        "std::process::Child::wait" => Builtin::ProcessChildWait,
        "std::process::Child::try_wait" => Builtin::ProcessChildTryWait,
        "std::process::Child::kill" => Builtin::ProcessChildKill,
        "std::process::Child::wait_with_output" => {
            Builtin::ProcessChildWaitWithOutput
        }
        "std::process::Child::id" => Builtin::ProcessChildId,
        "std::sys::process::output" => Builtin::ProcessOutput,
        _ => return None,
    })
}

/// Registration fragment of the builtin name registry:
/// the raw-descriptor constructor trait.
///
/// One contiguous slice of the table that [`lookup`]
/// chains in registry order; the fragment lives with
/// the family that serves these builtins, so a new name
/// is registered here, in the family's own module, and
/// nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn raw_fd_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::os::fd::FromRawFd::from_raw_fd"
        | "std::os::unix::io::FromRawFd::from_raw_fd" => Builtin::FromRawFd,
        _ => return None,
    })
}

/// Registration fragment of the builtin name registry:
/// the `std::sys::pipe` leaf.
///
/// One contiguous slice of the table that [`lookup`]
/// chains in registry order; the fragment lives with
/// the family that serves these builtins, so a new name
/// is registered here, in the family's own module, and
/// nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn sys_pipe_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::sys::pipe::unix::pipe" => Builtin::SysPipe,
        _ => return None,
    })
}

impl<'a> Interpreter<'a> {
    /// `std::sys::pipe::unix::pipe() ->
    /// io::Result<(Pipe, Pipe)>`: a host pipe whose
    /// ends enter the file table -- the same host
    /// construction as the libc `pipe` claim (see
    /// `exec_libc_pipe`) -- answered as the sys
    /// layer's own pair: each `Pipe` is a `FileDesc`
    /// value over the end's table id, the shape
    /// `std::io::pipe`'s collected body wraps into
    /// `PipeReader` / `PipeWriter` and the descriptor
    /// surface reads back. std's own body calls
    /// `pipe2(O_CLOEXEC)`; the model's descriptors
    /// carry no close-on-exec flag (the descriptor
    /// routing's `F_GETFD` answers none set), so the
    /// plain host pipe is the faithful construction
    /// here.
    pub(super) fn exec_sys_pipe(&mut self, name: &str) -> InterpResult<Value> {
        let (reader, writer) = match std::io::pipe() {
            Ok(pair) => pair,
            Err(error) => return Ok(io_result_err(host_io_error(&error))),
        };
        let (Some(read_file), Some(write_file)) = (
            crate::platform::file_from_pipe_reader(reader),
            crate::platform::file_from_pipe_writer(writer),
        ) else {
            return Err(unsupported(format!(
                "call to {name}: pipe is not modelled on this host platform"
            )));
        };
        let read_id = self.register_file(read_file);
        let write_id = self.register_file(write_file);
        Ok(io_result_ok(Value::Tuple(vec![
            file_desc_value(read_id),
            file_desc_value(write_id),
        ])))
    }

    /// `FromRawFd::from_raw_fd(fd) -> Self`: build the
    /// handle value of the call's `Self` type around a
    /// guest descriptor number. In the descriptor model
    /// the number the guest holds is the handle's
    /// identity (a file handle's table id, a descriptor
    /// the routing rerouted), so a `File` is the
    /// file-handle chain over the number and a `Stdio`
    /// is the file-form configuration wrapping that
    /// chain — the shapes the file and stdio models
    /// already read back. The two bottom layers of the
    /// chain are served on their own as well: std's own
    /// stdio construction (executed from its MIR under a
    /// MIR sysroot, phase 2) builds its raw handles
    /// through `FileDesc::from_raw_fd`, and the value is
    /// the same descriptor word under the layer's own
    /// one-field wrappers — the shape the collected
    /// `FileDesc` method bodies project back out, and
    /// whose drop plan is a no-op for the standard
    /// descriptors (the file counter starts at 3, so
    /// descriptors 0–2 never name a table entry a drop
    /// could close; descriptor 0's entry re-registers on
    /// demand). A socket `Self` has a different value
    /// shape and is declined.
    pub(super) fn exec_from_raw_fd(
        &mut self,
        _frames: &mut Vec<Frame>,
        name: &str,
        generic_args: &[String],
        vals: &[Value],
    ) -> InterpResult<Value> {
        let fd = as_i128(&vals[0], name)?;
        if fd < 0 {
            return Err(unsupported(format!(
                "call to {name}: a negative descriptor number"
            )));
        }
        let self_ty = generic_args.first().map(|t| t.as_str()).unwrap_or("");
        if self_ty == "std::process::Stdio" {
            return Ok(Value::Enum {
                variant: 0,
                fields: vec![Value::Enum {
                    variant: 3,
                    fields: vec![file_value(fd as u64)],
                }],
            });
        }
        if self_ty == "std::fs::File" || self_ty.is_empty() {
            return Ok(file_value(fd as u64));
        }
        if self_ty == "std::os::fd::OwnedFd" {
            return Ok(Value::Enum {
                variant: 0,
                fields: vec![Value::Int(fd)],
            });
        }
        if self_ty == "std::sys::fd::unix::FileDesc" {
            return Ok(Value::Enum {
                variant: 0,
                fields: vec![Value::Enum {
                    variant: 0,
                    fields: vec![Value::Int(fd)],
                }],
            });
        }
        Err(unsupported(format!(
            "call to {name}: from_raw_fd for {self_ty} is not modelled"
        )))
    }
}
