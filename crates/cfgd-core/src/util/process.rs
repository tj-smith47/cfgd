//! Spawning external commands, and knowing what resolves on this machine.
//!
//! # The 30-second memo convention
//!
//! Four process-scoped memos sit at a 30s ceiling — [`command_path`]'s,
//! `ENUMERATION_MEMO_TTL`, `AVAILABLE_VERSION_MEMO_TTL` and `REPO_REFRESH_TTL`
//! — and a fifth picks the same number rather than inventing one. The rule the
//! number encodes: a memo whose FIRST bound is
//! [`command_resolution_generation`] (everything cfgd itself does) needs a
//! second bound for the changes cfgd cannot see — a package a human installed
//! by hand, a tag someone pushed — and 30s is short enough that a long-lived
//! daemon notices within one tick and long enough that a single CLI invocation
//! never pays the question twice.
//!
//! Each keeps its OWN named constant: they answer four different questions, and
//! one shared constant would make tuning any of them move the other three.
//! Every one is pinnable from tests by its own RAII guard, and every one caps
//! its entry count so its size is independent of how long the process runs.

use super::fs_perms::is_executable;

/// Grace period between SIGTERM and SIGKILL when a watchdog kills a child.
/// A SIGTERM-trapping child gets a chance to clean up; if it's still alive
/// past this window the watchdog escalates to SIGKILL so the daemon can
/// reclaim the slot regardless of what the child does.
pub const KILL_GRACE_PERIOD: std::time::Duration = std::time::Duration::from_secs(2);

/// Result of [`command_output_with_timeout_outcome`]: the captured process
/// output plus whether the watchdog had to terminate the child for exceeding
/// the timeout.
///
/// On timeout the `output` carries a signal-killed exit status, which is
/// indistinguishable from a genuine non-zero exit. Callers that must treat a
/// hang as a hard error (rather than as a normal failure exit) inspect
/// [`timed_out`](CommandOutcome::timed_out).
pub struct CommandOutcome {
    /// Captured stdout/stderr and exit status of the child process.
    pub output: std::process::Output,
    /// `true` if the watchdog terminated the child because it exceeded the
    /// timeout. When `true`, `output.status` reflects the kill signal, not the
    /// command's own exit code.
    pub timed_out: bool,
}

/// How many spawns a program file reported busy is given, and the backoff
/// ladder between them: 1 ms doubling to a 32 ms ceiling, so the whole ladder
/// costs under 200 ms before the error is handed back.
const BUSY_PROGRAM_ATTEMPTS: u32 = 10;
const BUSY_PROGRAM_FIRST_WAIT: std::time::Duration = std::time::Duration::from_millis(1);
const BUSY_PROGRAM_MAX_WAIT: std::time::Duration = std::time::Duration::from_millis(32);

/// Whether the OS refused this spawn for a reason that a sibling finishing its
/// own work takes away.
///
/// Two refusals qualify, and both are about what some OTHER thread of this
/// process is holding at the instant of the `exec`.
///
/// The program file is still open for writing somewhere else: a `fork` between
/// that file's open and close inherits the writable descriptor until the child
/// `exec`s. Unix names that refusal and nothing else shares the name
/// (`ETXTBSY`). Windows has no equivalent kind: `CreateProcess` against a file
/// another handle holds without sharing comes back as a sharing violation (raw
/// os error 32), and the same race reached through a handle opened for
/// exclusive access comes back as access denied, so both join the ladder
/// there. Neither widens to Unix, where raw 32 is `EPIPE` and access denied is
/// a permission fact that no wait changes.
///
/// Or the descriptor table is full at this instant (`EMFILE`, and its
/// system-wide sibling `ENFILE`): every spawn here takes three pipes plus the
/// child's own descriptors, so concurrent spawns can crowd a low soft limit
/// even though each one hands its descriptors back a moment later.
/// [`raise_open_file_limit`] moves the limit itself; this keeps the spawn that
/// arrives during the crowd from failing a run over it. Rust names no
/// `ErrorKind` for either, so they are matched by errno.
fn spawn_refusal_is_transient(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::ExecutableFileBusy {
        return true;
    }
    #[cfg(unix)]
    {
        if matches!(e.raw_os_error(), Some(libc::EMFILE) | Some(libc::ENFILE)) {
            return true;
        }
    }
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
            || e.kind() == std::io::ErrorKind::PermissionDenied
        {
            return true;
        }
    }
    false
}

/// Raise this process's soft open-file limit toward its hard one, once.
///
/// macOS ships a 256-descriptor soft limit against a hard limit in the tens of
/// thousands, and cfgd's own work is descriptor-hungry: every spawn takes three
/// pipes, and lanes spawn concurrently. A soft limit nobody raised is what
/// turns a perfectly ordinary eight-way filter-script run into
/// `io error: Too many open files`.
///
/// Raising it is the process's own business: the limit is per-process, the
/// hard limit is the administrator's statement of the ceiling, and nothing
/// outside this process observes the change. `RLIM_INFINITY` as the hard limit
/// does not mean the kernel will hand out that many (macOS caps a process at
/// `kern.maxfilesperproc`), so the raise is clamped to a number comfortably
/// under every such cap.
///
/// Best-effort and idempotent: a kernel that refuses leaves the limit where it
/// was, and the spawn ladder still absorbs a momentary exhaustion. Called from
/// the spawn seam rather than from each binary's `main`, so a test binary, a
/// new binary and an embedding caller all get it without remembering to.
pub fn raise_open_file_limit() {
    static RAISED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    RAISED.get_or_init(|| {
        #[cfg(unix)]
        raise_soft_nofile_toward(NOFILE_WANT);
    });
}

/// Well under macOS's `kern.maxfilesperproc` and Linux's `nr_open`, and far
/// past anything cfgd's own lanes need.
#[cfg(unix)]
const NOFILE_WANT: libc::rlim_t = 8192;

/// The raise itself, outside the once-guard [`raise_open_file_limit`] wraps it
/// in.
///
/// Split out because a guarded call answers nothing about whether the raise
/// works: whoever spawned first in this process consumed the one call, and
/// `cargo` hands a test binary a soft limit already at the hard one, so the
/// wrapper is a no-op by the time anything can watch it.
#[cfg(unix)]
fn raise_soft_nofile_toward(want: libc::rlim_t) {
    // SAFETY: both calls take a pointer to a fully initialized `rlimit` this
    // frame owns, and neither retains it.
    unsafe {
        let mut limit = std::mem::zeroed::<libc::rlimit>();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return;
        }
        let ceiling = if limit.rlim_max == libc::RLIM_INFINITY {
            want
        } else {
            limit.rlim_max.min(want)
        };
        if limit.rlim_cur >= ceiling {
            return;
        }
        limit.rlim_cur = ceiling;
        libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
    }
}

/// Spawn `cmd`, giving a refusal another thread of this process caused a few
/// more tries.
///
/// Writing an executable and running it races every other thread in the
/// process: a `fork` anywhere between the file's open and close inherits the
/// writable descriptor until that child reaches its own `exec`, and an `exec` of
/// that same file in this thread fails for as long as the descriptor lives
/// (`ETXTBSY`). Cargo's own process builder retries for this reason. The
/// descriptor table filling up under concurrent spawns is the same shape of
/// problem with the same answer. `spawn_refusal_is_transient` decides which
/// refusals that covers on this host; every other error comes straight back,
/// unretried.
///
/// Which hosts refuse at all is a per-platform fact: Linux and the BSDs answer
/// `ETXTBSY` while the descriptor lives, script and native binary alike, and
/// Windows answers a sharing violation. macOS refuses neither shape, so the
/// ladder there spends a retry only on a crowded descriptor table.
///
/// This and its two siblings ([`command_output`], [`command_status`]) are the
/// ONE start of a [`std::process::Command`]'s child in the workspace, one per
/// way `std` offers: a path calling `spawn`, `output` or `status` for itself is
/// a path the ladder and the limit raise above do not reach. The spawn count
/// travels beside the outcome so a test can state that the ladder really ran, a
/// claim the spawned child alone cannot support.
pub fn spawn_past_a_transient_refusal(
    cmd: &mut std::process::Command,
) -> (std::io::Result<std::process::Child>, u32) {
    past_a_transient_refusal(|| spawn_serialized(cmd))
}

/// Held across every spawn on Apple targets ([`spawn_serialized`]).
#[cfg(target_vendor = "apple")]
static APPLE_SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `cmd.spawn()`, holding `APPLE_SPAWN_LOCK` across the call on Apple
/// targets and nothing elsewhere.
///
/// On Apple targets `std` creates a child's stdio pipes with `pipe()` and
/// marks them close-on-exec with a second call, so a child another thread
/// forks between the two inherits both ends of a pipe that belongs to a
/// sibling. The sibling's reader then sees no end of file until that
/// unrelated child, and anything it leaves running, exits. Holding one lock
/// across each spawn keeps every pipe's close-on-exec mark ahead of any other
/// thread's fork; the lock is released before the caller waits or reads.
/// Linux and FreeBSD create the pipes with `pipe2(O_CLOEXEC)` in one call, so
/// no lock is taken there. A poisoned lock is still a lock: the guard is taken
/// back from the poison, since the `()` it guards holds no state a panic
/// could have left half written.
fn spawn_serialized(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    #[cfg(target_vendor = "apple")]
    let _held = APPLE_SPAWN_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cmd.spawn()
}

/// The ladder itself, over whichever of the three ways a
/// [`std::process::Command`] starts a child the caller asked for.
///
/// One body, so the retry set, the wait ladder and the descriptor-limit raise
/// cannot differ between spawning for a handle, for the captured output, or
/// for the exit status alone.
fn past_a_transient_refusal<T>(
    mut start: impl FnMut() -> std::io::Result<T>,
) -> (std::io::Result<T>, u32) {
    raise_open_file_limit();
    let mut wait = BUSY_PROGRAM_FIRST_WAIT;
    for attempt in 1..BUSY_PROGRAM_ATTEMPTS {
        match start() {
            Err(e) if spawn_refusal_is_transient(&e) => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(BUSY_PROGRAM_MAX_WAIT);
            }
            outcome => return (outcome, attempt),
        }
    }
    (start(), BUSY_PROGRAM_ATTEMPTS)
}

/// [`spawn_past_a_transient_refusal`] for a caller with no claim to make about
/// how many attempts the ladder spent.
pub fn spawn_child(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    spawn_past_a_transient_refusal(cmd).0
}

/// [`spawn_child`] for a caller that wants the child run to completion and its
/// output captured: stdin reads `/dev/null` (`NUL` on Windows) and stdout and
/// stderr are both captured, whatever stdio the caller set. A caller wanting
/// any other stdio runs the child through [`command_status`] or
/// [`spawn_child`].
///
/// [`std::process::Command::output`] spawns a child of its own, so a call site
/// reaching it directly is outside the ladder and the limit raise exactly as a
/// bare `spawn` would be. On Apple targets the child is spawned under the
/// spawn lock (`spawn_serialized`) and its output read after the lock is
/// released, which is why the stdio is set here: `wait_with_output` reads what
/// `output` would have captured only when the pipes are asked for.
pub fn command_output(cmd: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(target_vendor = "apple")]
    {
        spawn_child(cmd)?.wait_with_output()
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        past_a_transient_refusal(|| cmd.output()).0
    }
}

/// [`spawn_child`] for a caller that wants only the child's exit status, its
/// output going wherever the command's own stdio says.
///
/// [`std::process::Command::status`] spawns a child of its own, so the same
/// reasoning as [`command_output`] applies. `status` is `spawn` then `wait`
/// with `spawn`'s own stdio defaults, so on Apple targets it is exactly that,
/// the spawn under the spawn lock and the wait outside it.
pub fn command_status(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::ExitStatus> {
    #[cfg(target_vendor = "apple")]
    {
        spawn_child(cmd)?.wait()
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        past_a_transient_refusal(|| cmd.status()).0
    }
}

/// Run a [`std::process::Command`] with a timeout, surfacing whether the timeout fired.
///
/// On timeout the watchdog sends SIGTERM, waits [`KILL_GRACE_PERIOD`] for the
/// child to exit cleanly, then escalates to SIGKILL (Unix); on Windows the
/// first kill already ended the child's job. The returned
/// [`CommandOutcome::timed_out`] is `true`.
///
/// The child is spawned through [`spawn_sharing_terminal`]: on Unix it stays
/// in cfgd's foreground process group, so a `sudo` password prompt or an ssh
/// host-key question can still read the terminal, and the kill reaches the
/// child alone. On Windows it joins a job, and the kill ends everything it
/// started.
///
/// Stdio is configured here, not by callers: stdout and stderr are piped and
/// stdin is null, matching [`std::process::Command::output`]. `spawn` alone
/// defaults every stream to *inherit*, which fails twice over — the child's
/// output bypasses the `output` module straight onto the terminal, and the
/// captured buffers come back empty, so the text every caller here parses or
/// reports is silently blank.
///
/// The pipes are drained by reader threads and the exit status is collected
/// with [`Child::wait`](std::process::Child::wait), never `wait_with_output`.
/// A killed child whose descendants inherited its pipe write ends leaves those
/// pipes open, so `wait_with_output` would block past the timeout it exists to
/// enforce — a shell-wrapped command (`run_guard_command`, a user `run:` body)
/// backgrounding a daemon is enough to trigger it. Readers get
/// `PIPE_DRAIN_GRACE` after child exit to reach EOF; past that they are
/// abandoned and whatever they captured so far is returned.
pub fn command_output_with_timeout_outcome(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<CommandOutcome> {
    output_with_timeout(cmd, timeout, spawn_sharing_terminal)
}

/// [`command_output_with_timeout_outcome`] for a command spawned through
/// [`spawn_tree`], so a timeout kills every process the command started along
/// with the command itself.
///
/// For a shell-wrapped body (a guard, a user `run:` line) whose shell forks
/// its last command (bash does, dash execs it): without it, the grandchild
/// outlives the timeout holding the pipes the child was handed.
pub fn command_tree_output_with_timeout_outcome(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<CommandOutcome> {
    output_with_timeout(cmd, timeout, spawn_tree)
}

fn output_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
    spawn: impl FnOnce(&mut std::process::Command) -> std::io::Result<(std::process::Child, TreeKill)>,
) -> std::io::Result<CommandOutcome> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    // Held for the whole run, not just the spawn: the child resolves its
    // program through `PATH` and reads its inherited working directory after
    // exec, so both must stay stable until it exits. Re-entrant, so a caller
    // that already holds the guard (e.g. `try_git_cmd`) is unaffected.
    // Compiled out of release builds.
    #[cfg(any(test, feature = "test-helpers"))]
    let _spawn_guard = crate::test_helpers::path_env_read_guard();

    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let (mut child, kill) = spawn(cmd)?;

    let abandoned = Arc::new(AtomicBool::new(false));
    let (drained_tx, drained_rx) = mpsc::channel();
    let stdout_buf = spawn_pipe_reader(child.stdout.take(), &abandoned, drained_tx.clone());
    let stderr_buf = spawn_pipe_reader(child.stderr.take(), &abandoned, drained_tx);

    let (tx, rx) = mpsc::channel();
    let timed_out = Arc::new(AtomicBool::new(false));
    let timed_out_watchdog = Arc::clone(&timed_out);

    let watchdog = std::thread::spawn(move || {
        if rx.recv_timeout(timeout).is_ok() {
            return;
        }
        timed_out_watchdog.store(true, Ordering::SeqCst);
        kill.end(KILL_GRACE_PERIOD, |bound| rx.recv_timeout(bound).is_ok());
    });

    // The leader is reaped only after the watchdog is done with its group:
    // while it is an unreaped zombie its pid cannot be reused, so the
    // SIGKILL to `-pid` cannot reach an unrelated group that took the number.
    let status = if exited_unreaped(&child) {
        let _ = tx.send(());
        let _ = watchdog.join();
        child.wait()
    } else {
        let status = child.wait();
        let _ = tx.send(());
        let _ = watchdog.join();
        status
    };
    let status = status?;

    let deadline = std::time::Instant::now() + PIPE_DRAIN_GRACE;
    for _ in 0..2 {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if drained_rx.recv_timeout(remaining).is_err() {
            break;
        }
    }
    abandoned.store(true, Ordering::SeqCst);

    Ok(CommandOutcome {
        output: std::process::Output {
            status,
            stdout: take_pipe_buffer(&stdout_buf),
            stderr: take_pipe_buffer(&stderr_buf),
        },
        timed_out: timed_out.load(Ordering::SeqCst),
    })
}

/// How long the pipe readers get to reach EOF after the child has exited,
/// before they are abandoned and their partial capture is returned. Only ever
/// elapses when a surviving descendant still holds the child's pipe write end.
const PIPE_DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Drain one child pipe on its own thread into a shared buffer, signalling
/// `drained` at EOF.
///
/// The buffer is shared rather than returned through the channel so that an
/// abandoned reader's partial capture is still readable; the reader checks
/// `abandoned` each chunk so it stops growing the buffer once nobody is left
/// to read it.
fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    source: Option<R>,
    abandoned: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    drained: std::sync::mpsc::Sender<()>,
) -> std::sync::Arc<std::sync::Mutex<Vec<u8>>> {
    use std::sync::atomic::Ordering;

    let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let Some(mut source) = source else {
        let _ = drained.send(());
        return buffer;
    };
    let sink = std::sync::Arc::clone(&buffer);
    let abandoned = std::sync::Arc::clone(abandoned);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match source.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if abandoned.load(Ordering::SeqCst) {
                        break;
                    }
                    sink.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = drained.send(());
    });
    buffer
}

fn take_pipe_buffer(buffer: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>) -> Vec<u8> {
    std::mem::take(&mut *buffer.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Run a [`std::process::Command`] with a timeout, discarding the timeout signal.
///
/// Thin wrapper over [`command_output_with_timeout_outcome`] for callers that
/// only need the captured output. Callers that must distinguish a hang from a
/// non-zero exit should use [`command_output_with_timeout_outcome`] directly.
pub fn command_output_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    command_output_with_timeout_outcome(cmd, timeout).map(|o| o.output)
}

/// Block until `child` has exited, leaving it unreaped, so its pid stays
/// reserved until [`std::process::Child::wait`] collects it. `false` when the
/// platform or the call cannot do that, and the caller reaps as it waits.
#[cfg(unix)]
fn exited_unreaped(child: &std::process::Child) -> bool {
    waitid_exited(child, 0)
}

/// Whether `child` has exited, read by `waitid` with `WNOWAIT` plus `flags`
/// (`WNOHANG` returns at once while it still runs), leaving it unreaped.
#[cfg(unix)]
fn waitid_exited(child: &std::process::Child, flags: libc::c_int) -> bool {
    loop {
        // SAFETY: an all-zero `siginfo_t` is a valid value of that plain C
        // struct.
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        // SAFETY: `info` is a writable `siginfo_t` this frame owns, which
        // `waitid` only writes and does not retain; `WNOWAIT` leaves the child
        // waitable for the `Child::wait` that follows.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | flags,
            )
        };
        if rc == 0 {
            // Under `WNOHANG` a child still running also returns 0; only a
            // reported exit fills in `si_signo`, which starts zeroed.
            return info.si_signo == libc::SIGCHLD;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// Windows holds the pid for as long as the `Child`'s process handle is open,
/// and a job is ended by its handle, so nothing needs the child unreaped.
#[cfg(windows)]
fn exited_unreaped(_child: &std::process::Child) -> bool {
    false
}

/// How long [`TreeKill::end`] waits on Windows for a child whose job (or
/// process) was just terminated to report its exit before terminating it
/// again. Termination is final there, so the wait only covers the kernel
/// tearing the processes down.
#[cfg(windows)]
const TERMINATED_EXIT_BOUND: std::time::Duration = std::time::Duration::from_secs(1);

/// Wait up to `bound` for `child` to exit, answering whether it did. The
/// child is left unreaped, so a group kill after this still names its pid.
#[cfg(unix)]
pub fn exits_within(child: &std::process::Child, bound: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + bound;
    loop {
        if waitid_exited(child, libc::WNOHANG) {
            return true;
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        // sleep-ok: an exit seen without reaping raises no event to wait on.
        std::thread::sleep(left.min(std::time::Duration::from_millis(50)));
    }
}

/// Wait up to `bound` for `child` to exit, answering whether it did, and
/// leave it unreaped.
#[cfg(windows)]
pub fn exits_within(child: &std::process::Child, bound: std::time::Duration) -> bool {
    job::exits_within(child, bound)
}

/// How a spawned child is killed: alone, or with every process it started.
///
/// Returned by the spawn that made the child, so whether the child leads a
/// tree of its own is a fact recorded when the tree was set up and never
/// re-derived from the pid later. Moved into the watchdog thread that kills
/// it, so it has one owner.
pub struct TreeKill {
    pid: u32,
    /// The child leads its own process group (Unix), so a signal to `-pid`
    /// reaches every process in the tree.
    #[cfg(unix)]
    grouped: bool,
    /// The job every process of the tree belongs to (Windows).
    #[cfg(windows)]
    job: Option<job::Job>,
}

impl TreeKill {
    /// A child killed by its own pid, for a spawn that set up no tree.
    pub fn child_alone(pid: u32) -> Self {
        Self {
            pid,
            #[cfg(unix)]
            grouped: false,
            #[cfg(windows)]
            job: None,
        }
    }

    /// Ask the tree to exit: SIGTERM to the group (or the child) on Unix;
    /// on Windows, where nothing is catchable, the whole job ends here.
    pub fn terminate(&self) {
        #[cfg(unix)]
        signal_tree(self.pid, self.grouped, nix::sys::signal::Signal::SIGTERM);
        #[cfg(windows)]
        match &self.job {
            Some(job) => job.terminate(),
            None => terminate_process(self.pid),
        }
    }

    /// End the tree after a timeout: [`TreeKill::terminate`], then, while
    /// the tree may still be acting on that request, up to `grace` before
    /// [`TreeKill::force_kill`].
    ///
    /// On Unix the request is a SIGTERM, which the tree may catch and act on,
    /// so it gets the grace period. A group whose leader exits early still
    /// waits the period out and is sent SIGKILL: a descendant may ignore
    /// SIGTERM. On Windows the terminate already ended the job (or the
    /// child), so this returns as soon as the child has exited, and waits no
    /// longer than a second for that.
    ///
    /// `exited(bound)` waits up to `bound` for the child to exit and says
    /// whether it did, without reaping it: [`exits_within`], or the answer of
    /// a thread that waits on the child.
    pub fn end(
        &self,
        grace: std::time::Duration,
        mut exited: impl FnMut(std::time::Duration) -> bool,
    ) {
        self.terminate();
        #[cfg(windows)]
        {
            let _ = grace;
            if !exited(TERMINATED_EXIT_BOUND) {
                self.force_kill();
            }
        }
        #[cfg(unix)]
        {
            let grace_ends = std::time::Instant::now() + grace;
            if exited(grace) {
                if !self.grouped {
                    return;
                }
                // sleep-ok: the end of a grace period raises no event to wait on.
                std::thread::sleep(grace_ends.saturating_duration_since(std::time::Instant::now()));
            }
            self.force_kill();
        }
    }

    /// End the tree after the grace period: SIGKILL to the group (or the
    /// child) on Unix, the same termination as [`TreeKill::terminate`] on
    /// Windows.
    pub fn force_kill(&self) {
        #[cfg(unix)]
        signal_tree(self.pid, self.grouped, nix::sys::signal::Signal::SIGKILL);
        #[cfg(windows)]
        self.terminate();
    }
}

#[cfg(unix)]
fn signal_tree(pid: u32, grouped: bool, signal: nix::sys::signal::Signal) {
    use nix::unistd::Pid;
    // A negative pid names the process group whose id it is: the child
    // leads one only when `spawn_tree` made it, which `grouped` records.
    let target = if grouped { -(pid as i32) } else { pid as i32 };
    let _ = nix::sys::signal::kill(Pid::from_raw(target), signal);
}

/// Spawn `cmd` as the root of a process tree of its own, so a timeout or an
/// abort ends every process the command starts: a shell body forking its
/// last command, a script backgrounding a helper.
///
/// On Unix the child leads a new process group. That also takes it out of
/// the terminal's foreground group, so a command that must read the
/// controlling terminal (an interactive script, `sudo` prompting for a
/// password) is spawned with [`spawn_child`] instead.
///
/// On Windows the child starts suspended, joins a job object, and only then
/// runs, so nothing it starts can escape the job before the job exists. A
/// job cfgd could not create or join (a parent job that forbids nesting)
/// leaves the child killed alone, as [`spawn_child`] would. The job ends with
/// a cfgd that is killed, however it is killed. Dropping the [`TreeKill`] lets
/// the processes go instead: a command that exits normally keeps whatever it
/// deliberately left running, as it does on Unix.
pub fn spawn_tree(
    cmd: &mut std::process::Command,
) -> std::io::Result<(std::process::Child, TreeKill)> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        let child = spawn_child(cmd)?;
        let kill = TreeKill {
            pid: child.id(),
            grouped: true,
        };
        Ok((child, kill))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
        let mut child = spawn_child(cmd)?;
        let job = job::Job::adopt(&child);
        if let Err(e) = job::resume_main_thread(child.id()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        let kill = TreeKill {
            pid: child.id(),
            job,
        };
        Ok((child, kill))
    }
}

/// Spawn a command that may prompt on the controlling terminal, together with
/// the kill that ends it on a timeout.
///
/// On Unix the child stays in cfgd's own foreground process group, where a
/// read of the terminal (`read`, a `sudo` password, pinentry) prompts; in a
/// group of its own it would stop on SIGTTIN instead. The kill therefore
/// reaches the child alone. On Windows console input does not depend on job
/// membership, so the child is spawned through [`spawn_tree`] and a timeout
/// ends everything it started.
pub fn spawn_sharing_terminal(
    cmd: &mut std::process::Command,
) -> std::io::Result<(std::process::Child, TreeKill)> {
    #[cfg(unix)]
    {
        let child = spawn_child(cmd)?;
        let kill = TreeKill::child_alone(child.id());
        Ok((child, kill))
    }
    #[cfg(windows)]
    {
        spawn_tree(cmd)
    }
}

/// The Win32 calls behind [`spawn_tree`] and [`TreeKill`], the only `unsafe`
/// they need.
#[cfg(windows)]
mod job {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};

    /// An owned job object handle. The job ends every process in it when this
    /// process dies holding the handle, and lets them go on drop.
    pub(super) struct Job(HANDLE);

    // SAFETY: a job handle is a kernel object reference; every call made
    // through it (`TerminateJobObject`, `CloseHandle`) is thread-safe.
    unsafe impl Send for Job {}

    impl Job {
        /// A new job holding `child`, or `None` when either step fails.
        pub(super) fn adopt(child: &std::process::Child) -> Option<Self> {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW,
            };
            // SAFETY: both pointers may be null (default security, unnamed
            // job); the result is null on failure, checked below.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                tracing::debug!(error = %std::io::Error::last_os_error(), "cannot create a job object; the child is killed alone");
                return None;
            }
            let job = Job(handle);
            if let Err(e) = job.set_ends_with_its_last_handle(true) {
                tracing::debug!(error = %e, "cannot tie the job object to this process; its children outlive a killed cfgd");
            }
            // SAFETY: `job.0` is the live handle created above, and the
            // process handle is borrowed from `child`, which outlives the call.
            let assigned =
                unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) };
            if assigned == 0 {
                tracing::debug!(error = %std::io::Error::last_os_error(), "cannot join the child to a job object; it is killed alone");
                return None;
            }
            Some(job)
        }

        /// Whether the system ends every process in the job when its last
        /// handle closes, which a killed process's handles do on their own.
        fn set_ends_with_its_last_handle(&self, ends: bool) -> std::io::Result<()> {
            use windows_sys::Win32::System::JobObjects::{
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectExtendedLimitInformation, SetInformationJobObject,
            };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            if ends {
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            }
            // SAFETY: `self.0` is a live job handle owned by `self`; `limits` is
            // the structure this information class reads, passed with its size,
            // and the call only reads it.
            let set = unsafe {
                SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&limits).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if set == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        /// End every process in the job.
        pub(super) fn terminate(&self) {
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            // SAFETY: `self.0` is a live job handle owned by `self`.
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            if let Err(e) = self.set_ends_with_its_last_handle(false) {
                // Closing now would end what the command left running, so the
                // handle stays open for as long as this process lives.
                tracing::debug!(error = %e, "cannot release the job object's processes; its handle stays open");
                return;
            }
            // SAFETY: `self.0` was returned by `CreateJobObjectW` and is
            // closed exactly once, here.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Wait on `child`'s process handle for up to `bound`.
    pub(super) fn exits_within(child: &std::process::Child, bound: std::time::Duration) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let millis = u32::try_from(bound.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: the process handle is borrowed from `child`, which outlives
        // the call; the wait only reads it.
        unsafe { WaitForSingleObject(child.as_raw_handle() as HANDLE, millis) == WAIT_OBJECT_0 }
    }

    /// Resume the one thread of a process spawned with `CREATE_SUSPENDED`.
    ///
    /// The standard library keeps the main thread's handle to itself, so the
    /// thread is found by its owner in a thread snapshot.
    pub(super) fn resume_main_thread(pid: u32) -> std::io::Result<()> {
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows_sys::Win32::System::Threading::{
            OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        };
        // SAFETY: a thread snapshot takes no pointer; the result is
        // `INVALID_HANDLE_VALUE` on failure, checked below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = false;
        // SAFETY: `snapshot` is live and `entry` is a writable
        // `THREADENTRY32` whose `dwSize` is set, as both calls require.
        let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: opening a thread by id takes no pointer; the result
                // is null on failure, checked below.
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if !thread.is_null() {
                    // SAFETY: `thread` is the live handle opened above, closed
                    // exactly once right after.
                    resumed |= unsafe { ResumeThread(thread) } != u32::MAX;
                    // SAFETY: as above.
                    unsafe { CloseHandle(thread) };
                }
            }
            // SAFETY: as for `Thread32First`.
            more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
        }
        // SAFETY: `snapshot` is live and closed exactly once, here.
        unsafe { CloseHandle(snapshot) };
        if resumed {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "cannot resume the suspended child (pid {pid})"
            )))
        }
    }
}

/// Send a graceful termination signal to a process by PID.
/// Unix: sends SIGTERM. Windows: calls TerminateProcess.
#[cfg(unix)]
pub fn terminate_process(pid: u32) {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
}

#[cfg(windows)]
pub fn terminate_process(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    // SAFETY: `OpenProcess` is always sound to call with valid flags; it
    // returns NULL on failure (checked below) or a valid owned handle.
    // `TerminateProcess` and `CloseHandle` are called only with that owned
    // handle, and `CloseHandle` runs exactly once per successful open, so
    // there is no double-close or use-after-close.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
}

/// Check if the current process is running with elevated privileges.
/// Unix: checks euid == 0. Windows: checks IsUserAnAdmin().
#[cfg(unix)]
pub fn is_root() -> bool {
    use nix::unistd::geteuid;
    geteuid().is_root()
}

#[cfg(windows)]
pub fn is_root() -> bool {
    use windows_sys::Win32::UI::Shell::IsUserAnAdmin;
    // SAFETY: `IsUserAnAdmin` takes no parameters, has no preconditions,
    // and returns a BOOL. It is safe to call from any thread at any time.
    unsafe { IsUserAnAdmin() != 0 }
}

/// Get the system hostname as a String. Returns "unknown" on failure.
pub fn hostname_string() -> String {
    hostname::get()
        .map(|h| h.to_string_lossy().to_string())
        .unwrap_or_else(|_| "unknown".to_string())
}

/// How a finished child process ended, as one clause a message can embed.
///
/// The ONE rendering of an `ExitStatus` for a human, and the reason no caller
/// writes `status.code().unwrap_or(-1)`: a process killed by a signal has no
/// exit code at all, so that idiom prints `exit code -1` — a number no process
/// ever returned — for the most common failure an interrupted run produces. A
/// `cfgd apply` stopped with Ctrl-C reported exactly that for the install it
/// killed.
pub fn exit_status_reason(status: &std::process::ExitStatus) -> String {
    if let Some(code) = status.code() {
        return format!("exit code {code}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return match signal_name(signal) {
                Some(name) => format!("killed by signal {signal} ({name})"),
                None => format!("killed by signal {signal}"),
            };
        }
    }
    "terminated without an exit code".to_string()
}

/// The name for the signals a user is likely to have sent or to recognise;
/// `None` for the rest, which the number alone describes well enough.
#[cfg(unix)]
fn signal_name(signal: i32) -> Option<&'static str> {
    match signal {
        1 => Some("SIGHUP"),
        2 => Some("SIGINT"),
        6 => Some("SIGABRT"),
        9 => Some("SIGKILL"),
        11 => Some("SIGSEGV"),
        13 => Some("SIGPIPE"),
        15 => Some("SIGTERM"),
        _ => None,
    }
}

/// Extract stdout from a `Command` output as a trimmed, lossy UTF-8 string.
pub fn stdout_lossy_trimmed(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Extract stderr from a `Command` output as a trimmed, lossy UTF-8 string.
pub fn stderr_lossy_trimmed(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

/// Resolve a command to its full executable path via a PATHEXT-aware `$PATH` walk.
///
/// On Windows, tries executable extensions in invocation-preference order
/// (`.exe`/`.com` first, then the script-shim forms `.ps1`/`.cmd`/`.bat`) and
/// returns the first `$PATH` entry holding a real, executable file. This is what
/// makes a bare name like `scoop` — which ships only as `scoop.ps1`/`scoop.cmd`,
/// never `scoop.exe` — resolve to its shim path instead of reporting "not found":
/// a caller can then launch the shim correctly (a native `Command::new("scoop")`
/// only ever finds `scoop.exe`). On Unix, resolves the bare name against the exec
/// bit. Returns `None` when nothing on `$PATH` matches.
///
/// The answer is memoized per command name, keyed to the exact `PATH` value and
/// the [`command_resolution_generation`] it was computed under, because the walk
/// is one `stat` per candidate directory (times five extensions on Windows) and
/// the callers are loops: the apply dispatcher asks whether a manager is
/// available once per dispatch iteration per slot, the module planner asks
/// inside a sort key, and the secret planner asks once per declared reference.
/// A miss is the expensive case — it stats every directory on `PATH` before
/// answering — so negative answers are memoized too.
///
/// The `PATH` read is bracketed by `path_env_read_guard`, the re-entrant guard
/// a production `PATH` reader takes at its own seam or says in a
/// `// path-read-ok:` why it cannot.
pub fn command_path(cmd: &str) -> Option<std::path::PathBuf> {
    // A walk landing inside a test's empty-`PATH` window answers "not found"
    // for every manager on the machine, and the caller acts on that answer at
    // once — the memo cannot even carry it, being keyed by the `PATH` value.
    // Re-entrant, so a writer probing under its own window is unaffected.
    // Compiled out of release builds.
    #[cfg(any(test, feature = "test-helpers"))]
    let _path_guard = crate::test_helpers::path_env_read_guard();
    let path_env = std::env::var_os("PATH");
    let generation = command_resolution_generation();
    if let Some(memoized) = memoized_command_path(cmd, path_env.as_deref(), generation) {
        return memoized;
    }
    let resolved = walk_for_command(cmd, path_env.as_deref());
    remember_command_path(cmd, path_env.as_deref(), generation, &resolved);
    resolved
}

/// The uncached walk behind [`command_path`]: every `PATH` entry first, then
/// every directory a bootstrap registered this run.
fn walk_for_command(cmd: &str, path_env: Option<&std::ffi::OsStr>) -> Option<std::path::PathBuf> {
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".com", ".ps1", ".cmd", ".bat"]
    } else {
        &[""]
    };
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            if let Some(hit) = probe_dir_for_command(&dir, cmd, extensions) {
                return Some(hit);
            }
        }
    }
    for dir in bootstrapped_path_dirs() {
        if let Some(hit) = probe_dir_for_command(&dir, cmd, extensions) {
            return Some(hit);
        }
    }
    None
}

/// One command name's resolution, plus everything it was resolved under.
///
/// The key travels with the entry rather than sitting on the map as a whole,
/// which costs a copy of `PATH` per command name and buys two things: a lookup
/// under a different `PATH` cannot evict an entry it merely disagrees with (the
/// test suite changes `PATH` on one thread while another asks about it), and a
/// value is only ever returned to a caller whose exact key produced it.
struct MemoizedPath {
    /// The `PATH` this was resolved against. `None` is a real value, distinct
    /// from an empty string: an unset `PATH` contributes no directories at all,
    /// while `""` splits into one empty entry that POSIX reads as the current
    /// directory.
    path: Option<std::ffi::OsString>,
    generation: u64,
    computed: std::time::Instant,
    resolved: Option<std::path::PathBuf>,
}

static COMMAND_PATH_MEMO: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, MemoizedPath>>,
> = std::sync::OnceLock::new();

/// How long a memoized resolution stands before it is recomputed, bounding the
/// staleness cfgd cannot see coming: the generation counter covers every install
/// cfgd performs itself, but a daemon runs for weeks beside a user who installs
/// things with their own hands, and an answer pinned for the process's lifetime
/// would never notice.
const COMMAND_PATH_MEMO_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Millisecond override of [`COMMAND_PATH_MEMO_TTL`], or [`u64::MAX`] for "no
/// override". It exists so a test never depends on wall time: a test asserting
/// that a memoized answer STANDS pins the TTL out of reach, and one asserting
/// that it expires pins it to zero. Both claims are then about the mechanism
/// rather than about how long two adjacent statements happened to take.
#[cfg(any(test, feature = "test-helpers"))]
static COMMAND_PATH_MEMO_TTL_OVERRIDE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

/// How long a memoized resolution stands, honouring the test override.
fn command_path_memo_ttl() -> std::time::Duration {
    #[cfg(any(test, feature = "test-helpers"))]
    {
        let millis = COMMAND_PATH_MEMO_TTL_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed);
        if millis != u64::MAX {
            return std::time::Duration::from_millis(millis);
        }
    }
    COMMAND_PATH_MEMO_TTL
}

/// Pin the memo TTL, or hand back the default with `None`. Returns what was
/// pinned before, so a guard can put it back.
///
/// Reach for it through `test_helpers::CommandPathMemoTtlGuard`, never directly.
#[cfg(any(test, feature = "test-helpers"))]
pub(crate) fn set_command_path_memo_ttl_override(millis: Option<u64>) -> Option<u64> {
    let prior = COMMAND_PATH_MEMO_TTL_OVERRIDE.swap(
        millis.unwrap_or(u64::MAX),
        std::sync::atomic::Ordering::Relaxed,
    );
    (prior != u64::MAX).then_some(prior)
}

/// Entry ceiling before the map is dropped wholesale. Command names come from a
/// closed set of provider and tool names, so this is never reached in practice;
/// it exists so a long-lived daemon cannot grow the map without bound if one
/// day they come from config.
const COMMAND_PATH_MEMO_CAP: usize = 1024;

fn command_path_memo()
-> std::sync::MutexGuard<'static, std::collections::HashMap<String, MemoizedPath>> {
    // A poisoned lock still holds usable resolutions: a panic in another thread
    // is no reason to stop answering where a binary lives.
    COMMAND_PATH_MEMO
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The memoized answer for `cmd`, or `None` when it has to be walked for.
///
/// The lock is released before that walk — it is never held across a filesystem
/// probe, a spawn, or a `PATH_ENV_LOCK` acquisition.
fn memoized_command_path(
    cmd: &str,
    path_env: Option<&std::ffi::OsStr>,
    generation: u64,
) -> Option<Option<std::path::PathBuf>> {
    let memo = command_path_memo();
    let entry = memo.get(cmd)?;
    if entry.generation != generation
        || entry.path.as_deref() != path_env
        || entry.computed.elapsed() >= command_path_memo_ttl()
    {
        return None;
    }
    Some(entry.resolved.clone())
}

/// Record what the walk found, under the exact key it was computed for.
fn remember_command_path(
    cmd: &str,
    path_env: Option<&std::ffi::OsStr>,
    generation: u64,
    resolved: &Option<std::path::PathBuf>,
) {
    let mut memo = command_path_memo();
    if memo.len() >= COMMAND_PATH_MEMO_CAP {
        memo.clear();
    }
    memo.insert(
        cmd.to_string(),
        MemoizedPath {
            path: path_env.map(std::ffi::OsStr::to_os_string),
            generation,
            computed: std::time::Instant::now(),
            resolved: resolved.clone(),
        },
    );
}

/// Bumped by everything that can change what a command name resolves to: a
/// bootstrap that put a manager on the machine, an install that landed a binary
/// in a directory already on `PATH`, a lifecycle script that ran an installer of
/// its own, and every registration of a bootstrapped directory.
///
/// It is the shared key behind both memos — [`command_path`]'s and
/// `ProviderRegistry`'s availability sweep — so one bump makes both re-ask, and
/// a mid-apply bootstrap still flips "unavailable" to "available" on the very
/// next question instead of on the next process.
static COMMAND_RESOLUTION_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// The current value of the resolution generation. A memo stamps its entries
/// with this and recomputes whenever it has moved.
pub fn command_resolution_generation() -> u64 {
    COMMAND_RESOLUTION_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

/// Declare that something may have changed what commands resolve to.
///
/// Call it from any path that installs, provisions, or otherwise puts a binary
/// on the machine — the cost is one atomic increment, and the cost of missing
/// one is a manager that stays "not available" for the rest of the run after the
/// bootstrap that installed it succeeded.
///
/// A path that TAKES a binary off the machine bumps it for the mirror reason: a
/// memo still answering `Some(path)` for something the run just deleted has the
/// next tick plan against a tool that is gone. Every path of either shape calls
/// it — the package install and uninstall arms, a manager provision (BEFORE the
/// outcome propagates, since a cascade that failed at its last step may still
/// have installed the manager), lifecycle script execution (a `preApply` hook
/// installing a toolchain is the one effect cfgd cannot predict), and the
/// orphaned-package prune (unconditionally and before its outcome is matched, a
/// partial failure having already removed whatever it removed). Registering a
/// bootstrapped PATH directory bumps it too, from
/// [`register_bootstrapped_path_dirs`].
pub fn invalidate_command_resolution() {
    COMMAND_RESOLUTION_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// First `dir/cmd{ext}` that is a real, executable file, in `extensions` order.
fn probe_dir_for_command(
    dir: &std::path::Path,
    cmd: &str,
    extensions: &[&str],
) -> Option<std::path::PathBuf> {
    for ext in extensions {
        let candidate = dir.join(format!("{cmd}{ext}"));
        if candidate.is_file()
            && std::fs::metadata(&candidate)
                .map(|m| is_executable(&candidate, &m))
                .unwrap_or(false)
        {
            return Some(candidate);
        }
    }
    None
}

/// PATH directories contributed by a package manager cfgd bootstrapped during
/// this process's lifetime.
///
/// A bootstrap installs into a prefix that did not exist when cfgd started, so
/// the inherited `PATH` cannot name it — and the next action in the same apply
/// is routinely the install that needs it, as when brew lands `pipx` and the
/// following action is `pipx install pynvim`. Rewriting the process's own
/// `PATH` would be the obvious fix and is not available: `std::env::set_var` is
/// unsound once any thread is live, and the daemon runs several. Holding the
/// directories beside `PATH` and searching them after it gives the same
/// resolution with none of that exposure.
static BOOTSTRAPPED_PATH_DIRS: std::sync::RwLock<Vec<std::path::PathBuf>> =
    std::sync::RwLock::new(Vec::new());

/// Make `dirs` visible to every later [`command_path`] / [`command_available`]
/// call in this process. Idempotent — a directory already registered is not
/// re-added, so a manager bootstrapped twice in one run resolves the same way.
pub fn register_bootstrapped_path_dirs(dirs: &[String]) {
    if dirs.is_empty() {
        return;
    }
    // A poisoned lock still holds a usable directory list: a panic in another
    // thread is no reason to stop resolving binaries that exist on disk.
    let mut guard = BOOTSTRAPPED_PATH_DIRS
        .write()
        .unwrap_or_else(|e| e.into_inner());
    for dir in dirs {
        let path = std::path::PathBuf::from(dir);
        if !guard.contains(&path) {
            guard.push(path);
        }
    }
    drop(guard);
    // The directories are searched by `command_path`, so anything it already
    // answered was answered without them.
    invalidate_command_resolution();
}

/// Compose a `PATH` value whose leading entries are `dirs`, followed by
/// everything already in `current`.
///
/// `None` when the value would not change — `dirs` is empty, or every one of
/// them is already on `current` — so a caller can leave the environment alone
/// rather than re-setting a variable to itself. `None` also when the join
/// fails, which happens when a directory contains the platform separator and
/// would silently split into two bogus entries; keeping the original `PATH` is
/// the safe answer.
///
/// The ONE composition of that string. Two callers need it and they must agree,
/// because they hand the same directories to two halves of the same run: a
/// lifecycle script's environment (`reconciler::scripts`) and a package
/// manager's child process (`packages::shared::pkg_run`). Prepending rather
/// than appending matches `generate_env_file_content` — a script, a package
/// manager and the login shell that follows them must resolve a command the
/// same way, and cfgd installed the manager's copy on purpose.
pub fn path_with_dirs_prepended(current: &str, dirs: &[std::path::PathBuf]) -> Option<String> {
    if dirs.is_empty() {
        return None;
    }
    // An empty `PATH` has no entries at all. `split_paths("")` yields one EMPTY
    // entry, which POSIX reads as the current directory — composing that back
    // would put `.` on the PATH of every child, which is not what an unset PATH
    // asked for.
    let existing: Vec<std::path::PathBuf> = if current.is_empty() {
        Vec::new()
    } else {
        std::env::split_paths(current).collect()
    };
    let mut merged: Vec<std::path::PathBuf> = Vec::new();
    for dir in dirs {
        if !existing.contains(dir) && !merged.contains(dir) {
            merged.push(dir.clone());
        }
    }
    if merged.is_empty() {
        return None;
    }
    merged.extend(existing);
    match std::env::join_paths(&merged) {
        Ok(joined) => Some(joined.to_string_lossy().into_owned()),
        Err(e) => {
            tracing::warn!("cannot add bootstrapped PATH directories: {e}");
            None
        }
    }
}

/// [`path_with_dirs_prepended`] over THIS PROCESS's `PATH`.
///
/// The read is bracketed by the re-entrant read guard a production `PATH`
/// reader takes at its own seam, which is why it lives here rather than at the
/// call site: a consumer outside cfgd-core cannot name the `test-helpers`
/// feature the guard is gated on, and an unsynchronized read ahead of a
/// guarded spawn re-opens the window the lock exists to close.
pub fn process_path_with_dirs_prepended(dirs: &[std::path::PathBuf]) -> Option<String> {
    if dirs.is_empty() {
        return None;
    }
    #[cfg(any(test, feature = "test-helpers"))]
    let _path_guard = crate::test_helpers::path_env_read_guard();
    path_with_dirs_prepended(&std::env::var("PATH").unwrap_or_default(), dirs)
}

/// Snapshot of the directories registered by [`register_bootstrapped_path_dirs`].
pub fn bootstrapped_path_dirs() -> Vec<std::path::PathBuf> {
    BOOTSTRAPPED_PATH_DIRS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Replace the registry with `dirs`, discarding everything registered since it
/// was snapshotted. Test-only: a bootstrap that happened cannot un-happen, so
/// production never rewinds this list. Reach for it through
/// [`crate::test_helpers::BootstrappedPathDirsGuard`] rather than calling it
/// directly.
#[cfg(any(test, feature = "test-helpers"))]
pub fn restore_bootstrapped_path_dirs(dirs: Vec<std::path::PathBuf>) {
    *BOOTSTRAPPED_PATH_DIRS
        .write()
        .unwrap_or_else(|e| e.into_inner()) = dirs;
    // Rewinding the registry changes what `command_path` resolves exactly as
    // registering does, so the memo built over the old list has to go too.
    invalidate_command_resolution();
}

/// Check if a command is available on the system via PATH lookup.
/// On Windows, tries common executable extensions (.exe, .cmd, .bat, .ps1, .com)
/// since executables require an extension to be found. Thin `is_some()` view over
/// [`command_path`], so availability and path resolution can never disagree.
pub fn command_available(cmd: &str) -> bool {
    command_path(cmd).is_some()
}

/// Build a `tracing_subscriber::EnvFilter` from `RUST_LOG` if set, falling
/// back to `default`. Consolidates the four identical
/// `EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(..))`
/// scaffolds in `cfgd/main.rs`, `cfgd/cli/plugin.rs`, `cfgd-operator/main.rs`,
/// and `cfgd-csi/main.rs`.
pub fn tracing_env_filter(default: &str) -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default))
}

/// Read an environment variable, falling back to `default` when it is unset or
/// not valid UTF-8.
///
/// The one spelling of that read for the two server binaries, which configure
/// themselves entirely from the environment: `cfgd-csi` and `cfgd-operator`
/// each carried a byte-identical copy.
pub fn env_or(var: &str, default: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| default.to_string())
}

/// Which stop request arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownRequest {
    /// Ctrl-C / SIGINT.
    Interrupt,
    /// SIGTERM — how a container runtime and a service manager ask.
    Terminate,
}

/// Resolve when this process is asked to stop, reporting which request arrived.
///
/// The ONE registration-and-select for the two server binaries; a caller adds
/// its own logging and error type around it. Reporting WHICH request arrived is
/// what lets a caller keep a per-signal log line without owning the select.
///
/// The daemon's own `ShutdownSignals` is deliberately not folded in: it warns
/// and keeps running when a handler cannot be registered (so a daemon that can
/// hear one signal stays responsive to the other) and answers with a POSIX
/// `128 + signum` exit code. A server that cannot install its handler has no
/// such half-working state to preserve, so this reports the failure instead.
///
/// Unix-only, like the two copies it replaced: both callers are Linux server
/// binaries, and a Windows arm nobody runs would be an unproven code path.
#[cfg(unix)]
pub async fn await_shutdown_request() -> std::io::Result<ShutdownRequest> {
    // The live region's cursor hook must leave the signal to this select.
    crate::output::claim_termination_signals();
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| std::io::Error::other(format!("failed to register SIGTERM handler: {e}")))?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => Ok(ShutdownRequest::Interrupt),
        _ = sigterm.recv() => Ok(ShutdownRequest::Terminate),
    }
}

/// Check that a CLI tool is available on PATH, returning a unified error
/// string otherwise. Before this helper, six `if !command_available("X")`
/// gates across `oci.rs` and `cli/module.rs` each produced a slightly
/// different "not found" message; strings had diverged in production. Pass
/// `install_hint` (a short imperative like "install it from https://...")
/// to make the hint specific; `None` falls back to a generic "install it
/// or add it to PATH".
pub fn require_tool(name: &str, install_hint: Option<&str>) -> std::result::Result<(), String> {
    if command_available(name) {
        return Ok(());
    }
    Err(match install_hint {
        Some(hint) => format!("{name} not found — {hint}"),
        None => format!("{name} not found — install it or add it to PATH"),
    })
}

/// The value a test build's `env_var` seam holds, read from the environment:
/// the ONE place a test seam is read. Most seams name a program
/// (`CFGD_<NAME>_BIN`); a value seam stands in for a fact read off the host
/// (`CFGD_HOSTNAME` for [`crate::short_hostname`], `CFGD_MACHINE_ID` for
/// [`crate::machine_fingerprint`]).
///
/// A release build compiles no read and answers `None` for every seam, so an
/// exported `CFGD_MODPROBE_BIN` (kept across `sudo -E`, for one) can never
/// choose the program cfgd runs, and an exported `CFGD_MACHINE_ID` can never
/// claim another machine's binding. A test build (`cfg(test)` or cfgd-core's
/// `test-helpers` feature, which the integration tests' `cfgd` binary carries)
/// reads the variable under the PATH read guard, and an empty `env_var` (`""`)
/// names no seam.
pub fn tool_override(env_var: &str) -> Option<String> {
    #[cfg(any(test, feature = "test-helpers"))]
    {
        if env_var.is_empty() {
            return None;
        }
        // A sibling test pins this seam under the PATH lock; the read waits it out.
        let _seam_guard = crate::test_helpers::path_env_read_guard();
        std::env::var(env_var).ok()
    }
    #[cfg(not(any(test, feature = "test-helpers")))]
    {
        let _ = env_var;
        None
    }
}

/// Resolve an external tool's binary path, honoring a per-tool env-var test
/// seam through [`tool_override`]. A release build reads no env var and gets
/// `default` (which `Command` resolves via `PATH`); tests set `env_var` to an
/// absolute path of a shim binary. This is the SOLE supported override pattern
/// for external CLIs.
///
/// Empty `env_var` (`""`) is treated as "no seam" and returns `default`
/// unchanged; callers may dispatch a per-binary seam via match and fall
/// through to `""` for unseamed binaries without panicking.
///
/// Naming convention: every active seam uses `CFGD_<NAME>_BIN` (e.g.
/// `CFGD_COSIGN_BIN`, `CFGD_AGE_BIN`, `CFGD_BREW_BIN`, `CFGD_APT_CACHE_BIN`).
/// New backends MUST follow this shape and reuse this helper rather than
/// reinventing the override surface — keeps the test-shim ergonomics uniform.
/// Pair every seam consumer with `serial_test::serial` because env-var mutation
/// is process-global.
pub fn tool_binary_name(env_var: &str, default: &str) -> String {
    tool_override(env_var).unwrap_or_else(|| default.to_string())
}

/// Hand a child the values a test's `with_test_dir_env` guards give `vars`,
/// so a tool that resolves those directories itself agrees with this thread.
/// A release build changes nothing: the child inherits the process
/// environment, which is where `dir_env_os` read the values from.
pub fn pass_dir_env_overlay(cmd: &mut std::process::Command, vars: &[&str]) {
    for (var, value) in super::paths::dir_env_overlay_of(vars) {
        match value {
            Some(value) => {
                cmd.env(var, value);
            }
            None => {
                cmd.env_remove(var);
            }
        }
    }
}

/// Build a `cmd.exe` command that runs `line` as a user typing it at a prompt
/// would.
///
/// `Command::arg` escapes for `CommandLineToArgvW`, which `cmd.exe` does not
/// implement: it turns every `"` into `\"`, and `cmd` reads that backslash as
/// part of a filename. The line is therefore appended unescaped. With `/S`,
/// `cmd` takes off exactly the pair of quotes added here; without it, a line
/// that opens with a quoted path and holds another quoted argument loses its
/// own first and last quote.
///
/// Defined on every platform because `shell: cmd` is a config value a Unix host
/// can parse and dispatch; the spawn fails there.
pub fn cmd_exe_line(line: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("cmd.exe");
    cmd.args(["/S", "/C"]);
    // `cmd` skips a line break in front of a command, except behind a quote, and
    // one that ends the line (a `run: |` block) would stand before the last quote.
    let line = format!("\"{}\"", line.trim());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::raw_arg(&mut cmd, line);
    #[cfg(not(windows))]
    cmd.arg(line);
    cmd
}

/// Build a `Command` for an external tool, honoring [`tool_binary_name`]'s
/// env-var override. Sets `stderr` to piped so callers can surface the
/// tool's stderr in error messages without spamming the user's terminal.
pub fn tool_cmd(env_var: &str, default: &str) -> std::process::Command {
    let binary = tool_binary_name(env_var, default);
    // No file is at this name, so the spawn fails as a missing binary's does.
    #[cfg(any(test, feature = "test-helpers"))]
    let binary = if crate::test_helpers::take_unspawnable(env_var) {
        format!("{binary}.unspawnable")
    } else {
        binary
    };
    let mut cmd = std::process::Command::new(binary);
    cmd.stderr(std::process::Stdio::piped());
    cmd
}

/// Verify an external tool is available, honoring [`tool_binary_name`]'s
/// env-var override.
///
/// When `env_var` is unset, falls through to a normal PATH lookup via
/// [`require_tool`]. When set, treats the value as an absolute path and
/// only checks that the file exists — no PATH walking. This mirrors how
/// `Command::new(absolute_path)` actually executes the binary in tests.
///
/// Pair this with [`tool_cmd`] so `is_available` checks and command
/// construction both go through the same seam.
pub fn require_tool_with_seam(
    env_var: &str,
    default: &str,
    install_hint: Option<&str>,
) -> std::result::Result<(), String> {
    // A sibling test pins this seam under the PATH lock; the read waits it out.
    // Compiled out of release builds.
    #[cfg(any(test, feature = "test-helpers"))]
    let _seam_guard = crate::test_helpers::path_env_read_guard();
    if let Some(custom) = tool_override(env_var) {
        let p = std::path::Path::new(&custom);
        if p.is_file() {
            return Ok(());
        }
        return Err(format!("{env_var} points to {custom} which is not a file"));
    }
    // no-provision-route-ok: this is the refusal itself, shared by every tool
    // including the ones no manager packages; the caller decides whether a
    // route exists and reaches `provision_tool` when one does.
    require_tool(default, install_hint)
}

/// Test-seam env var for every `systemctl` invocation in the workspace.
///
/// Named once here because five call sites across three crates spawn
/// `systemctl` and a test can only redirect them all when they agree on the
/// spelling. See [`systemctl_cmd`].
pub const SYSTEMCTL_BIN_ENV: &str = "CFGD_SYSTEMCTL_BIN";

/// Build a `Command` for `systemctl`, honoring [`SYSTEMCTL_BIN_ENV`].
///
/// Every `systemctl` shell-out goes through here, and every one of them is
/// bounded by [`command_output_with_timeout`]: on a host where systemd is
/// installed but not running (a container, WSL, a chroot), a bare
/// `systemctl` call blocks for the D-Bus connect timeout — around 90
/// seconds — per unit, which a `cfgd diff` over several units turns into
/// minutes of silence.
pub fn systemctl_cmd() -> std::process::Command {
    tool_cmd(SYSTEMCTL_BIN_ENV, "systemctl")
}

/// Whether `systemctl` resolves, honoring [`SYSTEMCTL_BIN_ENV`].
///
/// Never `command_available("systemctl")` at a call site: that answers from
/// `PATH` while the spawn answers from the seam, so a test that redirected the
/// binary reads "unavailable" and skips the very branch it installed the shim
/// for.
pub fn systemctl_available() -> bool {
    command_available_with_seam(SYSTEMCTL_BIN_ENV, "systemctl")
}

/// Build a `Command` for `launchctl` loading, starting or unloading a launchd
/// job (`bootstrap`, `enable`, `bootout`, `unload`), honoring
/// [`crate::LAUNCHCTL_BIN_ENV`]. A session write (`launchctl setenv`) goes
/// through [`crate::launchctl_setenv`] instead.
///
/// Under test it refuses to hand back the real tool when the seam is unset: a
/// job is loaded into the host's own launchd, which no test home contains.
pub fn launchctl_job_cmd() -> std::process::Command {
    #[cfg(any(test, feature = "test-helpers"))]
    {
        // A sibling test pins this seam under the PATH lock; the read waits it out.
        let _seam_guard = crate::test_helpers::path_env_read_guard();
        assert!(
            tool_override(crate::LAUNCHCTL_BIN_ENV).is_some(),
            "{} must point at a stand-in before a test loads, starts or unloads a launchd job",
            crate::LAUNCHCTL_BIN_ENV
        );
    }
    tool_cmd(crate::LAUNCHCTL_BIN_ENV, "launchctl")
}

/// Whether `launchctl` resolves, honoring [`crate::LAUNCHCTL_BIN_ENV`], so the
/// availability answer and the spawn read the same seam.
pub fn launchctl_available() -> bool {
    command_available_with_seam(crate::LAUNCHCTL_BIN_ENV, "launchctl")
}

/// Test-seam env var for every `reg` invocation in the workspace.
///
/// Named here for the same reason as [`SYSTEMCTL_BIN_ENV`]: the Windows
/// registry is read and written from two places — the user-session environment
/// refresh (`util/env_session.rs`) and the `windowsRegistry` configurator — and
/// a test can only redirect both when they agree on the spelling. The registry
/// is not a path, so redirecting the binary is the only sandbox a test has.
pub const REG_BIN_ENV: &str = "CFGD_REG_BIN";

/// Build a `Command` for `reg`, honoring [`REG_BIN_ENV`].
pub fn reg_cmd() -> std::process::Command {
    tool_cmd(REG_BIN_ENV, "reg")
}

/// Test-seam env var for every `sc.exe` invocation, the Windows Service
/// Control Manager client the daemon service verbs drive.
///
/// The service database is not a path, so no test home contains it: under
/// test a service verb with this variable unset spawns nothing, and a test
/// that sets it drives the real spawn path against a stand-in.
pub const SC_BIN_ENV: &str = "CFGD_SC_BIN";

/// Build a `Command` for `sc.exe`, honoring [`SC_BIN_ENV`].
pub fn sc_cmd() -> std::process::Command {
    tool_cmd(SC_BIN_ENV, "sc.exe")
}

/// Like [`command_available`] but also returns true when the env-var seam
/// points at an existing file. Use in `is_available()` checks where the
/// caller wants a bool, not a `Result`.
pub fn command_available_with_seam(env_var: &str, default: &str) -> bool {
    // A sibling test pins this seam under the PATH lock; the read waits it out.
    // Compiled out of release builds.
    #[cfg(any(test, feature = "test-helpers"))]
    let _seam_guard = crate::test_helpers::path_env_read_guard();
    if let Some(custom) = tool_override(env_var) {
        return std::path::Path::new(&custom).is_file();
    }
    command_available(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    #[test]
    fn a_signal_killed_child_is_named_by_its_signal_not_by_a_code_it_never_returned() {
        // These spawn `sh` by bare name, so they resolve it through `PATH` and
        // belong under the read guard like every other production reader —
        // without it the spawn fails outright while another test holds `PATH`
        // pointed at a tempdir of its own.
        let _path = crate::test_helpers::path_env_read_guard();
        let ok = std::process::Command::new("sh")
            .args(["-c", "exit 7"])
            .status()
            .expect("spawn");
        assert_eq!(exit_status_reason(&ok), "exit code 7");

        #[cfg(unix)]
        {
            let killed = std::process::Command::new("sh")
                .args(["-c", "kill -INT $$"])
                .status()
                .expect("spawn");
            assert_eq!(
                exit_status_reason(&killed),
                "killed by signal 2 (SIGINT)",
                "`status.code().unwrap_or(-1)` renders this as `exit code -1`"
            );
        }
    }

    #[test]
    fn hostname_string_returns_non_empty() {
        let h = hostname_string();
        assert!(!h.is_empty());
        assert_ne!(h, "unknown");
    }

    #[test]
    fn stdout_lossy_trimmed_trims_whitespace() {
        let output = std::process::Output {
            status: std::process::ExitStatus::default(),
            stdout: b"  hello world  \n".to_vec(),
            stderr: Vec::new(),
        };
        assert_eq!(stdout_lossy_trimmed(&output), "hello world");
    }

    #[test]
    fn stderr_lossy_trimmed_trims_whitespace() {
        let output = std::process::Output {
            status: std::process::ExitStatus::default(),
            stdout: Vec::new(),
            stderr: b"\nerror message\n  ".to_vec(),
        };
        assert_eq!(stderr_lossy_trimmed(&output), "error message");
    }

    #[test]
    fn stdout_lossy_trimmed_handles_invalid_utf8() {
        let output = std::process::Output {
            status: std::process::ExitStatus::default(),
            stdout: vec![0xFF, 0xFE, b'a', b'b'],
            stderr: Vec::new(),
        };
        let result = stdout_lossy_trimmed(&output);
        assert!(result.contains("ab"));
    }

    #[test]
    fn command_available_finds_sh() {
        let _path = crate::test_helpers::path_env_read_guard();
        assert!(command_available("sh"));
    }

    #[test]
    #[serial]
    fn command_path_resolves_a_tool_only_a_registered_dir_holds() {
        // The window this brackets is the BOOTSTRAPPED REGISTRY, not `PATH`:
        // the two resolutions below straddle a registry write, and a
        // concurrent `capture_and_clear()` between them would empty the list
        // the second one resolves through. `command_path`'s own guard is
        // released between the calls and so cannot hold that span.
        let _path = crate::test_helpers::path_env_read_guard();
        let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture();
        let dir = tempfile::tempdir().expect("tempdir");
        let stem = "cfgd-probe-registered-tool";
        let expected = crate::test_helpers::write_probe_tool(dir.path(), stem);

        assert!(
            command_path(stem).is_none(),
            "probe tool must not resolve before its directory is registered"
        );

        register_bootstrapped_path_dirs(&[dir.path().to_string_lossy().into_owned()]);

        assert_eq!(command_path(stem).as_deref(), Some(expected.as_path()));
        assert!(command_available(stem));
    }

    #[test]
    #[serial]
    fn path_still_wins_over_a_registered_dir() {
        // Declared before the `EnvVarGuard` below so it drops last, bracketing
        // the whole window in which `PATH` holds this test's tempdir.
        let _path_excl = crate::test_helpers::path_env_mutation_guard();
        let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture();
        let on_path = tempfile::tempdir().expect("tempdir");
        let registered = tempfile::tempdir().expect("tempdir");
        let stem = "cfgd-probe-shadowed-tool";
        let preferred = crate::test_helpers::write_probe_tool(on_path.path(), stem);
        crate::test_helpers::write_probe_tool(registered.path(), stem);

        register_bootstrapped_path_dirs(&[registered.path().to_string_lossy().into_owned()]);
        let _path =
            crate::test_helpers::EnvVarGuard::set("PATH", &on_path.path().to_string_lossy());

        assert_eq!(command_path(stem).as_deref(), Some(preferred.as_path()));
    }

    /// `u64::MAX` millis is the "no override" sentinel. A pin asking for a
    /// ceiling that large means "out of reach", so it must not fold back into
    /// the 30s default the caller pinned to escape.
    #[test]
    #[serial]
    fn a_command_path_ceiling_pinned_at_the_sentinel_is_still_a_pin() {
        let _ttl = crate::test_helpers::CommandPathMemoTtlGuard::pinned(
            std::time::Duration::from_millis(u64::MAX),
        );
        assert!(command_path_memo_ttl() > COMMAND_PATH_MEMO_TTL);
    }

    /// A memoized answer is reused until something declares it may have moved.
    ///
    /// The observation is the filesystem changing under a resolution already
    /// made: without a memo the second lookup finds the file the first one
    /// missed, so this test cannot pass on an uncached walk. It also pins the
    /// two halves of the contract that make that safe — a miss is memoized (the
    /// expensive case in the dispatcher's hot loop), and an invalidation is
    /// enough on its own, with no `PATH` change and no directory registered.
    #[test]
    #[serial]
    fn a_memoized_miss_stands_until_something_invalidates_it() {
        // Declared before the `EnvVarGuard`s below so it drops last, bracketing
        // the whole window in which `PATH` is this test's tempdir.
        let _path_excl = crate::test_helpers::path_env_mutation_guard();
        let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
        // "Still stands" is the claim, so the TTL must not be able to retire the
        // entry between two adjacent statements on a stalled runner.
        let _ttl = crate::test_helpers::CommandPathMemoTtlGuard::never_expires();
        let stem = "cfgd-probe-memoized-miss";

        // Each attempt gets its own directory, so a retry memoizes its own miss
        // rather than reading one an abandoned attempt already recorded.
        let (dir, expected, memoized) =
            crate::test_helpers::measured_in_a_stable_generation(|| {
                let dir = tempfile::tempdir().expect("tempdir");
                let path =
                    crate::test_helpers::EnvVarGuard::set("PATH", &dir.path().to_string_lossy());
                assert!(
                    command_path(stem).is_none(),
                    "nothing named {stem} exists yet"
                );
                let expected = crate::test_helpers::write_probe_tool(dir.path(), stem);
                let memoized = command_path(stem);
                drop(path);
                (dir, expected, memoized)
            });

        assert!(
            memoized.is_none(),
            "the memoized miss must answer without re-walking PATH"
        );

        let _path = crate::test_helpers::EnvVarGuard::set("PATH", &dir.path().to_string_lossy());
        invalidate_command_resolution();

        assert_eq!(
            command_path(stem).as_deref(),
            Some(expected.as_path()),
            "an invalidation must make the next lookup walk again"
        );
    }

    /// The TTL is the only thing that retires an answer nothing in cfgd caused
    /// to change — a binary a human installed by hand beside a running daemon.
    /// Pinned to zero, every entry is expired the moment it is stored, so the
    /// second lookup finds a file written after the first one missed. With the
    /// expiry arm removed the memoized miss answers instead.
    #[test]
    #[serial]
    fn an_expired_memo_entry_is_walked_for_again() {
        let _path_excl = crate::test_helpers::path_env_mutation_guard();
        let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
        let _ttl = crate::test_helpers::CommandPathMemoTtlGuard::always_expired();
        let dir = tempfile::tempdir().expect("tempdir");
        let _path = crate::test_helpers::EnvVarGuard::set("PATH", &dir.path().to_string_lossy());
        let stem = "cfgd-probe-memo-expiry";

        assert!(
            command_path(stem).is_none(),
            "nothing named {stem} exists yet"
        );
        let expected = crate::test_helpers::write_probe_tool(dir.path(), stem);

        assert_eq!(
            command_path(stem).as_deref(),
            Some(expected.as_path()),
            "an expired entry must be walked for again, with nothing invalidated"
        );
    }

    /// A memoized answer belongs to the `PATH` it was computed under, so a
    /// changed `PATH` is recomputed with no invalidation call at all — which is
    /// what keeps every `ProbePath` / `EnvVarGuard` fixture in the suite honest.
    #[test]
    #[serial]
    fn a_changed_path_is_resolved_again_without_an_invalidation() {
        let _path_excl = crate::test_helpers::path_env_mutation_guard();
        let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
        let empty = tempfile::tempdir().expect("tempdir");
        let holding = tempfile::tempdir().expect("tempdir");
        let stem = "cfgd-probe-path-rekey";
        let expected = crate::test_helpers::write_probe_tool(holding.path(), stem);

        let first = crate::test_helpers::EnvVarGuard::set("PATH", &empty.path().to_string_lossy());
        assert!(command_path(stem).is_none());
        drop(first);

        let _second =
            crate::test_helpers::EnvVarGuard::set("PATH", &holding.path().to_string_lossy());
        assert_eq!(
            command_path(stem).as_deref(),
            Some(expected.as_path()),
            "a lookup under a different PATH must not read the old PATH's answer"
        );
    }

    /// A resolution arriving inside a test's empty-`PATH` window QUEUES on the
    /// gate instead of answering from that window.
    ///
    /// The queue is the whole claim: a walk let through would report every
    /// manager on the machine missing, and its caller acts on that at once —
    /// a module's bare package "cannot be resolved" mid-plan, on a host that
    /// holds every manager it names. So the reader is observed parked, with no
    /// sleep standing in for the observation, and the answer it finally gives
    /// is the one the RESTORED `PATH` justifies: `None`, the probe tool having
    /// only ever lived in the window's own directory.
    #[test]
    #[serial]
    fn a_resolution_queues_behind_a_tests_empty_path_window() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stem = "cfgd-probe-queued-reader";
        crate::test_helpers::write_probe_tool(dir.path(), stem);

        let excl = crate::test_helpers::path_env_mutation_guard();
        let dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
        let path = crate::test_helpers::EnvVarGuard::set("PATH", &dir.path().to_string_lossy());

        // Non-vacuous: the tool really is resolvable through the window's
        // `PATH`. This thread already holds the exclusive guard, so its own
        // read guard is the re-entrant no-op that keeps the probe from
        // queueing behind itself.
        assert!(
            command_path(stem).is_some(),
            "the probe tool must resolve while the window's PATH is in force"
        );

        let name = stem.to_string();
        let reader = std::thread::spawn(move || command_path(&name));
        // THIS reader's park is the claim: a gate-wide count would be
        // satisfied by any other test's reader queueing in the same window,
        // which is exactly the case an unguarded `command_path` produces.
        assert!(
            crate::test_helpers::await_queued_path_reader(
                reader.thread().id(),
                std::time::Duration::from_secs(5)
            ),
            "the resolution never queued on the gate — it read the window's PATH"
        );

        // `PATH` first, the registry next, the gate last: the reader is
        // admitted only once the environment it will read is the real one.
        drop(path);
        drop(dirs);
        drop(excl);

        assert_eq!(
            reader.join().expect("the reader thread finishes"),
            None,
            "the reader answered from the window's PATH instead of the restored one"
        );
    }

    /// The generation is what a bootstrap moves, and it moves for BOTH memos:
    /// registering a directory is one way, and a bare invalidation — what an
    /// install landing a binary in a directory already on `PATH` reports — is
    /// the other.
    #[test]
    #[serial]
    fn registering_a_directory_moves_the_resolution_generation() {
        let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture();
        let dir = tempfile::tempdir().expect("tempdir");
        let before = command_resolution_generation();

        register_bootstrapped_path_dirs(&[dir.path().to_string_lossy().into_owned()]);
        let after_register = command_resolution_generation();
        assert!(
            after_register > before,
            "registering a directory changes what command_path resolves"
        );

        invalidate_command_resolution();
        assert!(command_resolution_generation() > after_register);
    }

    #[test]
    #[serial]
    fn registering_the_same_dir_twice_records_it_once() {
        let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture();
        let dir = tempfile::tempdir().expect("tempdir");
        let entry = dir.path().to_string_lossy().into_owned();

        register_bootstrapped_path_dirs(std::slice::from_ref(&entry));
        register_bootstrapped_path_dirs(&[entry]);

        let hits = bootstrapped_path_dirs()
            .into_iter()
            .filter(|p| p == dir.path())
            .count();
        assert_eq!(hits, 1);
    }

    #[test]
    #[serial]
    fn the_test_guard_unregisters_dirs_registered_inside_its_scope() {
        // Production never rewinds this registry, so a fixture that registers a
        // real host directory would otherwise change what every later test in
        // the binary can resolve — the shape that made an empty-PATH "git is
        // missing" test pass on Linux and fail on macOS.
        let before = bootstrapped_path_dirs();
        let dir = tempfile::tempdir().expect("tempdir");
        {
            let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture();
            register_bootstrapped_path_dirs(&[dir.path().to_string_lossy().into_owned()]);
            assert!(
                bootstrapped_path_dirs().iter().any(|p| p == dir.path()),
                "registration must take effect inside the guard's scope"
            );
        }
        assert_eq!(
            bootstrapped_path_dirs(),
            before,
            "the guard must leave the registry exactly as it found it"
        );
    }

    #[test]
    #[serial]
    fn registering_nothing_leaves_the_list_alone() {
        let before = bootstrapped_path_dirs();
        register_bootstrapped_path_dirs(&[]);
        assert_eq!(bootstrapped_path_dirs(), before);
    }

    #[test]
    fn command_available_rejects_nonexistent() {
        assert!(!command_available("absolutely-not-a-real-command-xyz"));
    }

    #[test]
    fn command_path_resolves_sh_to_a_real_executable_file() {
        let _path = crate::test_helpers::path_env_read_guard();
        let p = command_path("sh").expect("sh is on PATH");
        assert!(p.is_file(), "resolved sh must be a real file: {p:?}");
        // Stem, not file_name: on Windows the resolved binary is `sh.exe`, so its
        // file_name is `sh.exe` while its stem is `sh` on every platform.
        assert_eq!(p.file_stem().and_then(|f| f.to_str()), Some("sh"));
    }

    #[test]
    fn command_path_returns_none_for_nonexistent() {
        assert!(command_path("absolutely-not-a-real-command-xyz").is_none());
    }

    #[test]
    fn command_path_and_command_available_agree() {
        let _path = crate::test_helpers::path_env_read_guard();
        assert_eq!(command_available("sh"), command_path("sh").is_some());
        assert_eq!(
            command_available("absolutely-not-a-real-command-xyz"),
            command_path("absolutely-not-a-real-command-xyz").is_some()
        );
    }

    #[test]
    fn require_tool_succeeds_for_sh() {
        let _path = crate::test_helpers::path_env_read_guard();
        assert!(require_tool("sh", None).is_ok());
    }

    #[test]
    fn require_tool_fails_for_nonexistent() {
        let err = require_tool("not-a-real-tool-xyz", None).unwrap_err();
        assert!(err.contains("not-a-real-tool-xyz"));
        assert!(err.contains("not found"));
    }

    #[test]
    fn require_tool_includes_custom_hint() {
        let err = require_tool("missing-tool", Some("install via cargo")).unwrap_err();
        assert!(err.contains("install via cargo"));
    }

    #[test]
    #[serial]
    fn tool_binary_name_empty_env_var_returns_default() {
        assert_eq!(tool_binary_name("", "cosign"), "cosign");
    }

    #[test]
    #[serial]
    fn tool_binary_name_reads_env_var() {
        let _guard = crate::test_helpers::EnvVarGuard::set("CFGD_TEST_TOOL_BIN", "/custom/path");
        assert_eq!(
            tool_binary_name("CFGD_TEST_TOOL_BIN", "default"),
            "/custom/path"
        );
    }

    #[test]
    #[serial]
    fn tool_binary_name_unset_env_returns_default() {
        let _guard = crate::test_helpers::EnvVarGuard::unset("CFGD_TEST_TOOL_BIN_UNSET");
        assert_eq!(
            tool_binary_name("CFGD_TEST_TOOL_BIN_UNSET", "fallback"),
            "fallback"
        );
    }

    #[test]
    #[serial]
    fn require_tool_with_seam_env_pointing_to_file_succeeds() {
        let tmp = tempfile::TempDir::new().unwrap();
        let bin = tmp.path().join("tool");
        std::fs::write(&bin, "").unwrap();
        let _guard =
            crate::test_helpers::EnvVarGuard::set("CFGD_TEST_SEAM_BIN", bin.to_str().unwrap());
        assert!(require_tool_with_seam("CFGD_TEST_SEAM_BIN", "tool", None).is_ok());
    }

    #[test]
    #[serial]
    fn require_tool_with_seam_env_pointing_to_missing_file_fails() {
        let _guard = crate::test_helpers::EnvVarGuard::set("CFGD_TEST_SEAM_BAD", "/no/such/file");
        let err = require_tool_with_seam("CFGD_TEST_SEAM_BAD", "tool", None).unwrap_err();
        assert!(err.contains("CFGD_TEST_SEAM_BAD"));
        assert!(err.contains("not a file"));
    }

    #[test]
    #[serial]
    fn require_tool_with_seam_no_env_falls_through() {
        let _guard = crate::test_helpers::EnvVarGuard::unset("CFGD_TEST_SEAM_NONE");
        assert!(require_tool_with_seam("CFGD_TEST_SEAM_NONE", "sh", None).is_ok());
    }

    #[test]
    #[serial]
    fn command_available_with_seam_env_file_exists() {
        let tmp = tempfile::TempDir::new().unwrap();
        let bin = tmp.path().join("tool");
        std::fs::write(&bin, "").unwrap();
        let _guard =
            crate::test_helpers::EnvVarGuard::set("CFGD_TEST_AVAIL_SEAM", bin.to_str().unwrap());
        assert!(command_available_with_seam(
            "CFGD_TEST_AVAIL_SEAM",
            "nonexistent"
        ));
    }

    #[test]
    #[serial]
    fn command_available_with_seam_env_file_missing() {
        let _guard = crate::test_helpers::EnvVarGuard::set("CFGD_TEST_AVAIL_BAD", "/no/such/file");
        assert!(!command_available_with_seam("CFGD_TEST_AVAIL_BAD", "sh"));
    }

    #[test]
    #[serial]
    fn command_available_with_seam_no_env_falls_through() {
        let _guard = crate::test_helpers::EnvVarGuard::unset("CFGD_TEST_AVAIL_NONE");
        assert!(command_available_with_seam("CFGD_TEST_AVAIL_NONE", "sh"));
    }

    // `tool_binary_name`'s own tests pin the resolution rule; what is unproven
    // there is the wiring — that the factory asks the seam at all rather than
    // handing `Command::new` the default it was passed.
    #[test]
    #[serial]
    fn tool_cmd_program_follows_the_env_seam() {
        let _unset = crate::test_helpers::EnvVarGuard::unset("CFGD_TEST_TOOL_CMD_BIN");
        assert_eq!(
            tool_cmd("CFGD_TEST_TOOL_CMD_BIN", "echo").get_program(),
            std::ffi::OsStr::new("echo")
        );

        let _seam =
            crate::test_helpers::EnvVarGuard::set("CFGD_TEST_TOOL_CMD_BIN", "/shim/bin/echo");
        assert_eq!(
            tool_cmd("CFGD_TEST_TOOL_CMD_BIN", "echo").get_program(),
            std::ffi::OsStr::new("/shim/bin/echo"),
            "the factory must build the command from the seam, not the default"
        );
    }

    // std exposes no getter for a `Command`'s configured stdio, so the piped
    // stderr this factory sets is only observable on a spawned child, where
    // `stderr` is `Some` exactly when the stream was piped rather than
    // inherited. Asserting on the built `Command` alone would prove nothing.
    #[cfg(unix)]
    #[test]
    fn tool_cmd_pipes_stderr_on_the_spawned_child() {
        let _path = crate::test_helpers::path_env_read_guard();
        let mut child = tool_cmd("", "sh")
            .arg("-c")
            .arg("")
            .spawn()
            .expect("sh must spawn");
        assert!(
            child.stderr.is_some(),
            "tool_cmd must pipe stderr so callers can quote it in error messages"
        );
        let _ = child.wait();
    }

    #[test]
    fn command_output_with_timeout_succeeds() {
        let _path = crate::test_helpers::path_env_read_guard();
        let mut cmd = std::process::Command::new("echo");
        cmd.arg("hello");
        let output =
            command_output_with_timeout(&mut cmd, std::time::Duration::from_secs(5)).unwrap();
        assert!(output.status.success());
        assert!(stdout_lossy_trimmed(&output).contains("hello"));
    }

    #[test]
    fn command_output_with_timeout_kills_on_exceed() {
        let _path = crate::test_helpers::path_env_read_guard();
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("60");
        let result = command_output_with_timeout(&mut cmd, std::time::Duration::from_millis(100));
        assert!(
            result.is_ok(),
            "process should be killed but still return output"
        );
        let output = result.unwrap();
        assert!(!output.status.success());
    }

    #[test]
    fn a_cmd_line_reaches_cmd_inside_one_pair_of_quotes() {
        for line in [r#""C:\a b\c.exe" -File "C:\x y.ps1" -Hold"#, "echo hi"] {
            for given in [
                line.to_string(),
                format!("\r\n{line}"),
                format!("{line}\n"),
                format!("{line}\r\n"),
            ] {
                let cmd = cmd_exe_line(&given);
                let args: Vec<_> = cmd.get_args().map(|a| a.to_str().unwrap()).collect();
                assert_eq!(args, ["/S", "/C", &format!("\"{line}\"")]);
            }
        }
    }

    /// On Windows a timed-out command is killed with everything it started,
    /// whatever path ran it: job membership leaves console input alone, so
    /// nothing there needs the child killed alone. The direct child is a
    /// `cmd` waiting on a second `cmd` that writes the marker.
    #[cfg(windows)]
    #[test]
    fn a_timed_out_command_on_windows_kills_every_process_it_started() {
        use std::os::windows::process::CommandExt;
        let _path = crate::test_helpers::path_env_read_guard();
        let tmp = crate::test_helpers::spaced_marker_dir();
        let marker = tmp.path().join("grandchild-outlived-the-command");
        let shown = marker.display();
        crate::test_helpers::assert_a_timeout_kill_stops_the_write(
            &marker,
            std::time::Duration::from_secs(3),
            |timeout| {
                let mut cmd = std::process::Command::new("cmd");
                cmd.raw_arg(format!(
                    "/C cmd /C \"ping -n 3 127.0.0.1 >NUL & echo x> \"{shown}\"\" & exit 0"
                ));
                command_output_with_timeout_outcome(&mut cmd, timeout)
                    .expect("cmd runs")
                    .timed_out
            },
        );
    }

    /// A cfgd ended by `TerminateProcess` runs no destructor, so the system has
    /// to end what it started. This test re-runs itself as that cfgd.
    #[cfg(windows)]
    #[test]
    fn a_killed_cfgd_on_windows_takes_the_processes_it_started_with_it() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };
        const TEST_PATH: &str =
            "util::process::tests::a_killed_cfgd_on_windows_takes_the_processes_it_started_with_it";
        const PID_FILE_VAR: &str = "CFGD_TEST_KILLED_PARENT_PID_FILE";

        let _path = crate::test_helpers::path_env_read_guard();
        if let Some(pid_file) = std::env::var_os(PID_FILE_VAR) {
            let mut cmd = std::process::Command::new("ping");
            cmd.args(["-n", "120", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let (mut child, _kill) = spawn_tree(&mut cmd).expect("ping starts");
            crate::atomic_write_str(std::path::Path::new(&pid_file), &child.id().to_string())
                .expect("the pid is written");
            let _ = child.wait();
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("pid");
        let mut parent =
            std::process::Command::new(std::env::current_exe().expect("the test binary"))
                .args(["--exact", TEST_PATH, "--nocapture", "--test-threads", "1"])
                .env(PID_FILE_VAR, &pid_file)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("the test binary runs again");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let pid: u32 = loop {
            if pid_file.exists() {
                let pid = std::fs::read_to_string(&pid_file).expect("the pid is readable");
                break pid.parse().expect("a pid");
            }
            if std::time::Instant::now() > deadline {
                let _ = parent.kill();
                panic!("the parent never started its child");
            }
            // sleep-ok: another process's file write raises no event to wait on.
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        // Opened while the child runs, so the pid cannot name another process.
        // SAFETY: opening a process by id takes no pointer; the result is null
        // on failure, checked below.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!handle.is_null(), "the child is not running");
        // SAFETY: `handle` is the live handle opened above; the wait only reads it.
        let before = unsafe { WaitForSingleObject(handle, 0) };

        // `Child::kill` is `TerminateProcess` on Windows.
        parent.kill().expect("the parent is killed");
        let _ = parent.wait();
        // SAFETY: as above.
        let after = unsafe { WaitForSingleObject(handle, 30_000) };
        // SAFETY: `handle` is live and closed exactly once, here.
        unsafe { CloseHandle(handle) };
        assert_eq!(before, WAIT_TIMEOUT, "the child ended before its parent");
        assert_eq!(after, WAIT_OBJECT_0, "the child outlived its parent");
    }

    /// Dropping the kill of a command that exited lets go of what it left
    /// running: a hook may start a program meant to stay.
    #[cfg(windows)]
    #[test]
    fn a_process_a_finished_command_left_running_on_windows_outlives_the_kill() {
        use std::os::windows::process::CommandExt;
        let _path = crate::test_helpers::path_env_read_guard();
        let tmp = crate::test_helpers::spaced_marker_dir();
        let marker = tmp.path().join("left-running");
        let mut cmd = std::process::Command::new("cmd");
        cmd.raw_arg(format!(
            "/C start \"\" /B cmd /C \"ping -n 4 127.0.0.1 >NUL & echo x> \"{}\"\"",
            marker.display()
        ))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
        let (mut child, kill) = spawn_tree(&mut cmd).expect("cmd starts");
        assert!(child.wait().expect("cmd exits").success());
        assert!(!marker.exists(), "nothing was left running");
        drop(kill);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !marker.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the process the command left running was ended"
            );
            // sleep-ok: another process's file write raises no event to wait on.
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_lone_force_kill_signals_sigkill() {
        // Spawn a SIGTERM-trapping child, force-kill it alone, assert it exits
        // with SIGKILL (signal 9).
        //
        // The spawn resolves `sh` off the process-global `PATH`, so it is a
        // successful resolution and takes the read guard: a concurrent test
        // emptying `PATH` to drive a not-found branch otherwise fails this one
        // with `NotFound` on a claim that has nothing to do with lookup.
        let _path = crate::test_helpers::path_env_read_guard();
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("trap '' TERM; sleep 30")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();

        TreeKill::child_alone(pid).force_kill();

        let status = child.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            status.signal(),
            Some(9),
            "expected SIGKILL (9), got status: {status:?}"
        );
    }

    #[test]
    fn is_root_returns_bool() {
        let _ = is_root();
    }

    #[test]
    fn tracing_env_filter_uses_default_when_no_env() {
        let filter = tracing_env_filter("warn");
        let s = format!("{filter}");
        assert!(s.contains("warn") || !s.is_empty());
    }

    // A command that sleeps past a short timeout is terminated and reported as
    // timed_out; the signal-killed exit status alone could not convey this.
    #[cfg(unix)]
    #[test]
    fn command_outcome_reports_timeout_for_hung_command() {
        let _path = crate::test_helpers::path_env_read_guard();
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("5");
        let outcome =
            command_output_with_timeout_outcome(&mut cmd, std::time::Duration::from_millis(100))
                .expect("spawn should succeed");
        assert!(outcome.timed_out, "a hung command must report timed_out");
    }

    // A fast command finishes before the timeout fires; timed_out stays false.
    #[cfg(unix)]
    #[test]
    fn command_outcome_no_timeout_for_fast_command() {
        let _path = crate::test_helpers::path_env_read_guard();
        let mut cmd = std::process::Command::new("true");
        let outcome =
            command_output_with_timeout_outcome(&mut cmd, std::time::Duration::from_secs(5))
                .expect("spawn should succeed");
        assert!(
            !outcome.timed_out,
            "a fast command must not report timed_out"
        );
        assert!(outcome.output.status.success());
    }

    // Callers pass a bare Command and configure no stdio. Spawning without
    // piping inherits the parent's terminal, which both leaks the child's
    // output past the `output` module and hands back empty capture buffers —
    // every caller that parses this text would silently read "".
    #[cfg(unix)]
    #[test]
    fn command_output_captures_both_streams_without_caller_piping() {
        let _path = crate::test_helpers::path_env_read_guard();
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg("echo to-stdout; echo to-stderr >&2");
        let output =
            command_output_with_timeout(&mut cmd, std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(stdout_lossy_trimmed(&output), "to-stdout");
        assert_eq!(stderr_lossy_trimmed(&output), "to-stderr");
    }

    // A killed child's descendants keep the pipe write ends open, so waiting
    // for pipe EOF would outlast the timeout by however long the descendant
    // lives — here 30s against a 200ms timeout.
    #[cfg(unix)]
    #[test]
    fn command_output_returns_when_descendant_holds_pipe_open() {
        let _path = crate::test_helpers::path_env_read_guard();
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg("sleep 30 & echo $!; sleep 30");

        let started = std::time::Instant::now();
        let outcome =
            command_output_with_timeout_outcome(&mut cmd, std::time::Duration::from_millis(200))
                .expect("spawn should succeed");
        let elapsed = started.elapsed();

        let orphan = stdout_lossy_trimmed(&outcome.output);
        if let Ok(pid) = orphan.parse::<u32>() {
            TreeKill::child_alone(pid).force_kill();
        }

        assert!(outcome.timed_out, "the watchdog must report the timeout");
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "returned in {elapsed:?}; a surviving descendant must not extend the wait"
        );
        assert!(
            !orphan.is_empty(),
            "output written before the kill must still be captured"
        );
    }

    /// A program file held open for writing: each platform's real answer, and
    /// what the ladder does about it.
    ///
    /// Linux refuses the exec with `ETXTBSY` for as long as the writable
    /// descriptor lives, so the probe holds one open and the attempt count is
    /// what says the ladder waited it out. macOS execs the file as it stands,
    /// so the first attempt is the one that spawns; that arm is asserted rather
    /// than skipped, because a macOS answer that changed would otherwise leave
    /// the ladder's behaviour there unstated.
    #[cfg(unix)]
    #[test]
    fn a_program_file_held_open_for_writing_is_spawned_once_the_writer_closes() {
        let _path = crate::test_helpers::path_env_read_guard();
        let tmp = tempfile::TempDir::new().unwrap();
        let program = tmp.path().join("busy");
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
        crate::set_file_permissions(&program, 0o755).unwrap();
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&program)
            .unwrap();

        #[cfg(target_os = "macos")]
        {
            std::process::Command::new(&program)
                .spawn()
                .expect("macOS execs a program file that is open for writing")
                .wait()
                .unwrap();

            let mut cmd = std::process::Command::new(&program);
            let (spawned, attempts) = spawn_past_a_transient_refusal(&mut cmd);
            let status = spawned.expect("nothing refused the spawn").wait().unwrap();
            drop(writer);

            assert!(status.success());
            assert_eq!(
                attempts, 1,
                "nothing was refused, so nothing was retried; {attempts} attempt(s) \
                 means macOS began answering ETXTBSY"
            );
        }

        #[cfg(not(target_os = "macos"))]
        {
            let refused = std::process::Command::new(&program)
                .spawn()
                .expect_err("a program file open for writing cannot be executed");
            assert_eq!(refused.kind(), std::io::ErrorKind::ExecutableFileBusy);

            let releasing = std::thread::spawn(move || {
                // The release has to land while the ladder is already retrying, and
                // 20ms sits well inside its ~160ms budget.
                // sleep-ok: a spawn attempt publishes no observable to wait on
                std::thread::sleep(std::time::Duration::from_millis(20));
                drop(writer);
            });
            let mut cmd = std::process::Command::new(&program);
            let (spawned, attempts) = spawn_past_a_transient_refusal(&mut cmd);
            let status = spawned
                .expect("the ladder must wait the writer out")
                .wait()
                .unwrap();
            releasing.join().unwrap();

            assert!(status.success());
            assert!(
                attempts >= 2,
                "the first spawn was refused, so the child came from a retry; \
             {attempts} attempt(s) means the ladder was never exercised"
            );
        }
    }

    /// Only a refusal some other thread of this process takes away reaches the
    /// retry ladder: the program file still open for writing (`ETXTBSY`) and a
    /// descriptor table full at this instant (`EMFILE`, `ENFILE`). A broken
    /// pipe carries raw os error 32 on Unix, which is Windows' sharing
    /// violation number and nothing to wait out here, and a permission refusal
    /// is a fact no wait changes.
    #[cfg(unix)]
    #[test]
    fn a_unix_spawn_refusal_no_sibling_takes_away_leaves_the_ladder() {
        for refusal in [
            std::io::Error::from_raw_os_error(32),
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            std::io::Error::from(std::io::ErrorKind::NotFound),
        ] {
            assert!(
                !spawn_refusal_is_transient(&refusal),
                "{refusal:?} must come straight back"
            );
        }
        for refusal in [
            std::io::Error::from(std::io::ErrorKind::ExecutableFileBusy),
            std::io::Error::from_raw_os_error(libc::EMFILE),
            std::io::Error::from_raw_os_error(libc::ENFILE),
        ] {
            assert!(
                spawn_refusal_is_transient(&refusal),
                "{refusal:?} is a refusal a sibling takes away, so the ladder must wait it out"
            );
        }
    }

    /// The raise moves the soft limit to the ceiling it names.
    ///
    /// The condition is CREATED here rather than inherited: `cargo` raises its
    /// own soft limit to the hard one and the test binary inherits it, so a
    /// runner never starts under the ceiling and an assertion about a limit
    /// the test found holds whether or not the raise does anything. So the pin
    /// lowers the soft limit itself, calls the raise, reads the limit back and
    /// restores what it found before asserting anything. It calls the body
    /// rather than [`raise_open_file_limit`] for the second reason the same
    /// claim used to be empty: the wrapper's one call is usually spent by
    /// whichever test spawned first.
    ///
    /// The lowered window is process-global, so the pin takes the unnamed
    /// serial lock, and it lowers to half the ceiling rather than to a host
    /// default: a sibling thread opening a file during the window must not be
    /// refused, and half the ceiling is both far past anything a test binary
    /// holds open and far under the number the raise must reach.
    ///
    /// An unreadable limit fails the test rather than passing it: the claim is
    /// about a number, and no number was read.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn the_soft_descriptor_limit_is_raised_toward_its_hard_one() {
        // SAFETY: every call takes a pointer to a fully initialized `rlimit`
        // this frame owns, and none retains it.
        let read = || unsafe {
            let mut limit = std::mem::zeroed::<libc::rlimit>();
            assert_eq!(
                libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit),
                0,
                "the descriptor limit must be readable for this claim to mean anything"
            );
            limit
        };
        let before = read();
        let ceiling = if before.rlim_max == libc::RLIM_INFINITY {
            NOFILE_WANT
        } else {
            before.rlim_max.min(NOFILE_WANT)
        };
        let lower_soft_nofile = |soft: libc::rlim_t| unsafe {
            let limit = libc::rlimit {
                rlim_cur: soft,
                rlim_max: before.rlim_max,
            };
            assert_eq!(
                libc::setrlimit(libc::RLIMIT_NOFILE, &limit),
                0,
                "the pin must be able to put the soft limit where it wants it"
            );
        };
        lower_soft_nofile(ceiling / 2);
        raise_soft_nofile_toward(NOFILE_WANT);
        let after = read();
        lower_soft_nofile(before.rlim_cur);
        assert!(
            after.rlim_cur >= ceiling,
            "the raise left the soft limit at {}, under the {ceiling} its hard limit of {} allows",
            after.rlim_cur,
            before.rlim_max
        );
        assert_eq!(
            read().rlim_cur,
            before.rlim_cur,
            "the pin must leave the descriptor limit where it found it"
        );
    }

    /// Windows reports a program file another handle still holds as a sharing
    /// violation or as access denied, neither of which carries a kind of its
    /// own, so both are what the ladder waits out there. `write_tool_shim`
    /// writes a `.cmd` shim and spawns it, which is exactly that race.
    #[cfg(windows)]
    #[test]
    fn a_windows_spawn_refusal_naming_a_held_program_file_joins_the_ladder() {
        for refusal in [
            std::io::Error::from_raw_os_error(32),
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            std::io::Error::from(std::io::ErrorKind::ExecutableFileBusy),
        ] {
            assert!(
                spawn_refusal_is_transient(&refusal),
                "{refusal:?} names a program file still being written"
            );
        }
        assert!(
            !spawn_refusal_is_transient(&std::io::Error::from(std::io::ErrorKind::NotFound)),
            "a missing program is not a race"
        );
    }

    /// The separator is the platform's, so the assertions build their
    /// expectation with `join_paths` rather than hardcoding `:`.
    fn joined(parts: &[&str]) -> String {
        std::env::join_paths(parts.iter().map(std::path::Path::new))
            .expect("no separator inside a fixture path")
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn a_bootstrapped_dir_lands_in_front_of_the_path_it_is_added_to() {
        let composed = path_with_dirs_prepended(
            &joined(&["/usr/bin", "/bin"]),
            &[std::path::PathBuf::from("/home/linuxbrew/.linuxbrew/bin")],
        )
        .expect("a new directory changes the value");
        assert_eq!(
            composed,
            joined(&["/home/linuxbrew/.linuxbrew/bin", "/usr/bin", "/bin"])
        );
    }

    #[test]
    fn a_dir_already_on_the_path_composes_nothing_rather_than_duplicating_itself() {
        assert_eq!(
            path_with_dirs_prepended(
                &joined(&["/usr/bin", "/opt/bin"]),
                &[std::path::PathBuf::from("/opt/bin")],
            ),
            None,
            "an unchanged PATH must not be re-set"
        );
        assert_eq!(
            path_with_dirs_prepended("/usr/bin", &[]),
            None,
            "nothing to add is nothing to change"
        );
    }

    #[test]
    fn repeated_dirs_are_added_once_and_keep_the_order_they_were_given() {
        let composed = path_with_dirs_prepended(
            "/usr/bin",
            &[
                std::path::PathBuf::from("/opt/a"),
                std::path::PathBuf::from("/opt/b"),
                std::path::PathBuf::from("/opt/a"),
            ],
        )
        .expect("two new directories change the value");
        assert_eq!(composed, joined(&["/opt/a", "/opt/b", "/usr/bin"]));
    }

    #[test]
    fn an_empty_current_path_yields_the_dirs_alone() {
        let composed = path_with_dirs_prepended("", &[std::path::PathBuf::from("/opt/a")])
            .expect("a directory is added to nothing");
        assert_eq!(
            composed, "/opt/a",
            "an unset PATH contributes no entries — least of all the empty one \
             `split_paths` invents, which POSIX reads as the current directory"
        );
    }

    #[test]
    #[serial]
    fn env_or_falls_back_only_when_the_variable_is_unset() {
        let _g = crate::test_helpers::EnvVarGuard::unset("CFGD_TEST_ENV_OR_UNSET");
        assert_eq!(env_or("CFGD_TEST_ENV_OR_UNSET", "fallback"), "fallback");
    }

    #[test]
    #[serial]
    fn env_or_reads_the_variable_when_it_is_set() {
        let _g = crate::test_helpers::EnvVarGuard::set("CFGD_TEST_ENV_OR_SET", "explicit");
        assert_eq!(env_or("CFGD_TEST_ENV_OR_SET", "fallback"), "explicit");
    }

    #[test]
    #[serial]
    fn env_or_keeps_an_explicitly_empty_value() {
        // Set-to-empty is a deliberate caller action and is distinct from
        // unset: a server that reads "" must see the operator's own clearing,
        // not the default it was configured away from.
        let _g = crate::test_helpers::EnvVarGuard::set("CFGD_TEST_ENV_OR_EMPTY", "");
        assert_eq!(env_or("CFGD_TEST_ENV_OR_EMPTY", "fallback"), "");
    }

    /// Drive the wait against a 50 ms timer with no signal sent. The timeout is
    /// the expected arm — what the test proves is that handler registration
    /// runs without panicking or erroring, and the hard deadline keeps a
    /// never-resolving future from blocking the suite.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn await_shutdown_request_registers_its_handlers() {
        let waited = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            await_shutdown_request(),
        )
        .await;
        assert!(
            waited.is_err(),
            "no signal was sent, so the timeout must be what fires"
        );
    }
}
