//! External commands: bounded, optionally in their own process group, and the git helpers built on them.

use super::*;

/// A finished external command: Python's `subprocess.CompletedProcess`.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// What the command said: its stderr, or its stdout when stderr is empty, trimmed.
    pub fn said(&self) -> &str {
        let err = self.stderr.trim();
        if err.is_empty() { self.stdout.trim() } else { err }
    }
}

/// The bound on an external call unless the caller names another: a hung tool never holds a verdict.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Installs, downloads, pack builds, document renders and commits that run the project's own hooks.
pub const LONG_TIMEOUT: Duration = Duration::from_secs(300);

/// Options for `run_cmd`: extra env, a timeout (DEFAULT_TIMEOUT unless set; None waits for ever), stdin text, and
/// whether the child runs in its own process group, which is killed when the child exits or times out.
#[derive(Debug, Clone)]
pub struct Opts<'a> {
    pub env: &'a [(&'a str, &'a str)],
    pub timeout: Option<Duration>,
    pub input: Option<&'a str>,
    pub group: bool,
}

impl Default for Opts<'_> {
    fn default() -> Self {
        Self { env: &[], timeout: Some(DEFAULT_TIMEOUT), input: None, group: false }
    }
}

impl Opts<'_> {
    /// The defaults with LONG_TIMEOUT.
    pub fn long() -> Self {
        Self { timeout: Some(LONG_TIMEOUT), ..Self::default() }
    }
}

/// A timeout in seconds from config: 0 (or less) is none, a missing value is `default`.
pub fn timeout_of(value: Option<&Value>, default: u64) -> Option<Duration> {
    let secs = value.and_then(Value::as_f64).unwrap_or(default as f64);
    (secs > 0.0).then(|| Duration::from_secs_f64(secs))
}

/// The env var a child reads its bound from: whole seconds, absent when it may run for ever.
pub const CALL_TIMEOUT_VAR: &str = "SDLC_CALL_TIMEOUT";

/// Run an external tool without a shell; never fails on a non-zero exit. A timeout is exit 124 with the reason in stderr.
/// The child sees its bound in CALL_TIMEOUT_VAR (and the hooks it runs, e.g. git's, see it too).
pub fn run_cmd(ctx: &Ctx, argv: &[&str], opts: Opts) -> Output {
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..]).current_dir(&ctx.root).env_clear().envs(ctx.env.vars()).env_remove(CALL_TIMEOUT_VAR).envs(opts.env.iter().copied());
    if let Some(t) = opts.timeout {
        cmd.env(CALL_TIMEOUT_VAR, t.as_secs_f64().ceil().to_string());
    }
    spawn(cmd, argv[0], opts)
}

/// Run a `[commands]` string from .sdlc.toml through `sh -c`.
pub fn run_shell(ctx: &Ctx, line: &str, opts: Opts) -> Output {
    run_cmd(ctx, &["sh", "-c", line], opts)
}

pub(super) fn spawn(mut cmd: Command, name: &str, opts: Opts) -> Output {
    if opts.group {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(if opts.input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Output { code: 127, stdout: String::new(), stderr: format!("{name} not found on PATH") };
        }
        Err(e) => {
            return Output { code: 126, stdout: String::new(), stderr: e.to_string() };
        }
    };
    if let (Some(text), Some(mut stdin)) = (opts.input, child.stdin.take()) {
        let text = text.to_owned();
        std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    }
    // Each reader keeps what it has read so far, so a pipe still held open past the wait gives up its output, not nothing.
    type Reader = (std::sync::Arc<std::sync::Mutex<Vec<u8>>>, std::sync::mpsc::Receiver<()>);
    let pipe = |r: Option<Box<dyn Read + Send>>| -> Reader {
        let (tx, rx) = std::sync::mpsc::channel();
        let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&buf);
        std::thread::spawn(move || {
            if let Some(mut r) = r {
                let mut chunk = [0u8; 8192];
                while let Ok(n) = r.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut b) = sink.lock() {
                        b.extend_from_slice(&chunk[..n]);
                    }
                }
            }
            let _ = tx.send(());
        });
        (buf, rx)
    };
    let out = pipe(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = pipe(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let deadline = opts.timeout.map(|t| Instant::now() + t);
    let status = loop {
        // In a group the child is left unreaped until its group is killed: its pid, and so the group id, cannot be
        // reused by another process before the kill.
        let done = if opts.group { exited(child.id()) } else { child.try_wait().map(|s| s.is_some()) };
        match done {
            Ok(true) => {
                if opts.group {
                    // Whatever the command left running (a dev server, a watcher) goes with it, and lets go of the pipes.
                    kill_group(child.id());
                }
                break child.wait().ok();
            }
            Ok(false) if deadline.is_some_and(|d| Instant::now() >= d) => {
                if opts.group {
                    kill_group(child.id());
                }
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(false) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break None,
        }
    };
    // A process the child started can hold the pipes open after the child exits (a server a rollback leaves running, a
    // daemon that inherits stdio): once the child has exited its pipes get a short grace, and its own exit code stands.
    // A child the deadline killed gets what is left of the deadline.
    let until = match (status.is_some(), deadline) {
        (false, Some(d)) => d,
        _ => Instant::now() + EXIT_GRACE,
    };
    let wait = |(buf, rx): Reader| {
        let _ = rx.recv_timeout(until.saturating_duration_since(Instant::now()));
        buf.lock().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
    };
    let (stdout, stderr) = (wait(out), wait(err));
    match status {
        Some(status) => Output { code: status.code().unwrap_or(-1), stdout, stderr },
        None => Output { code: 124, stdout, stderr: format!("timed out after {}s", opts.timeout.map_or(0.0, |t| t.as_secs_f64())) },
    }
}

/// How long the pipes of a child that has exited may stay open before its output is taken as it stands.
const EXIT_GRACE: Duration = Duration::from_secs(1);

/// Whether the child `pid` has exited, without reaping it (`waitid` with `WNOWAIT`).
pub(super) fn exited(pid: u32) -> std::io::Result<bool> {
    let id = libc::id_t::from(pid);
    // SAFETY: an all-zero siginfo_t is a valid value for waitid(2) to fill in.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: waitid(2) writes only into `info`, which lives for the call.
    let r = unsafe { libc::waitid(libc::P_PID, id, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: waitid(2) filled `info` (or left it zeroed when the child has not exited).
    Ok(unsafe { info.si_pid() } != 0)
}

/// SIGKILL to every process in the group `pgid` leads: a child spawned with `process_group(0)` and what it started.
pub(super) fn kill_group(pgid: u32) {
    if let Ok(pgid) = i32::try_from(pgid) {
        // SAFETY: kill(2) with a negative pid signals a process group; it reads and writes no memory of ours.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// The first executable called `name` on the env's PATH (Python's `shutil.which`).
pub fn which(ctx: &Ctx, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    ctx.env
        .get("PATH")
        .unwrap_or("")
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

pub fn run_git(ctx: &Ctx, args: &[&str]) -> Output {
    run_git_with(ctx, args, Opts::default())
}

/// `git <args>` with `opts`: Opts::long() for a checkout or a commit, which run the project's git hooks.
pub fn run_git_with(ctx: &Ctx, args: &[&str], opts: Opts) -> Output {
    let mut argv = vec!["git"];
    argv.extend_from_slice(args);
    run_cmd(ctx, &argv, opts)
}

/// `git <args>` stdout without its trailing newlines.
pub fn git(ctx: &Ctx, args: &[&str]) -> String {
    run_git(ctx, args).stdout.trim_end_matches('\n').to_owned()
}

pub fn head_commit(ctx: &Ctx) -> String {
    git(ctx, &["rev-parse", "HEAD"])
}

pub fn author(ctx: &Ctx) -> String {
    let name = git(ctx, &["config", "user.name"]);
    if !name.is_empty() {
        return name;
    }
    ctx.env.get("USER").unwrap_or("unknown").to_owned()
}

/// Staged, unstaged and untracked paths in one git call, limited to `paths` when given.
pub fn changed_files(ctx: &Ctx, paths: &[&str]) -> Vec<String> {
    let mut args = vec!["status", "--porcelain", "--untracked-files=all"];
    if !paths.is_empty() {
        args.push("--");
        args.extend_from_slice(paths);
    }
    let mut out: Vec<String> = git(ctx, &args).lines().filter(|l| l.len() > 3).map(|l| l[3..].rsplit(" -> ").next().unwrap_or("").to_owned()).collect();
    out.sort();
    out
}
