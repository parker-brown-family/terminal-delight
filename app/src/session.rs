//! VS-Code-style session capture: per-pane cwd + agent (claude/codex) session
//! identity, so a crash or close-everything reboots straight back into work.
//!
//! Capture answers two questions per pane, straight from the kernel:
//!   1. WHERE — the foreground process's cwd (falls back to the shell's).
//!   2. WHO — if the foreground process is an agent, a shell command that
//!      resumes that exact conversation (`claude --resume <id>`, `codex
//!      resume <id>`), synthesized from the cmdline when the id is visible
//!      there, otherwise recovered from the agent's own session store on disk
//!      (~/.claude/history.jsonl, ~/.claude/projects/<cwd-slug>/*.jsonl,
//!      ~/.codex/sessions/**.jsonl). Anything recovered from disk by mtime or
//!      history must be newer than the agent process, or it is some earlier
//!      conversation in the same directory and we fall back to `--continue`
//!      rather than reopen it.
//!
//! Restore = spawn the shell in `cwd`, then type `resume` into the PTY.
//! Everything here is std+libc only — no gpui — so it stays testable.

use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// What a pane needs at spawn time to pick its work back up.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct PaneRestore {
    pub cwd: Option<String>,
    /// Command typed into the fresh shell (newline appended by the caller's PTY writer).
    pub resume: Option<String>,
    /// Filesystem path to a user-chosen header logo image (png/jpg/jpeg/svg), if set.
    /// Shown to the left of the program label in this pane's header; a user setting
    /// (not kernel-captured), so it lives only here, threaded through save/restore.
    pub logo: Option<String>,
    /// The sticky note on this pane's glass — its text, its tilt seed and its
    /// pin. Like `logo` it is a user setting rather than something captured from
    /// the kernel — and like `logo` it must survive a restart, because a note
    /// that only lives as long as the window is a note you have to write again
    /// every morning.
    pub note: Option<crate::sticky::Saved>,
    /// A program to run as the pane's process instead of the shell — the `-e`
    /// of a launch through `xdg-terminal-exec`. When it is set nothing is typed
    /// into the pane: `resume` is a line for a shell, and there is no shell.
    /// Never saved: only a quick window carries one, and a quick window never
    /// writes a session.
    pub program: Option<(String, Vec<String>)>,
    /// The mark the pane wears in its header for the app-id it was launched
    /// under (`launch_mark` in main.rs). Never saved, for the same reason.
    pub mark: Option<&'static str>,
}

/// What capture() learned about a live pane. Field-for-field what we persist.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct PaneRuntime {
    pub cwd: Option<String>,
    pub resume: Option<String>,
}

/// Just the pane's live cwd — the cheap slice of `capture` (one tcgetpgrp +
/// one readlink, no agent-session scan) for callers that POLL, like the
/// workspace's per-directory-logo sweep.
pub fn capture_cwd(master: Option<&File>, shell_pid: u32) -> Option<String> {
    let fg = master.and_then(fg_pgid).unwrap_or(shell_pid);
    proc_cwd(fg).or_else(|| proc_cwd(shell_pid))
}

/// Snapshot one pane whose pseudoterminal belongs to another process.
///
/// Same two facts as [`capture`], reached the long way round: the foreground
/// process group is recorded in `/proc/<pid>/stat` as well as being askable
/// through a descriptor, so a window attached to a session host can still say
/// what a pane is doing and where it is doing it. What it cannot do is hold the
/// descriptor, which is the whole reason this exists.
///
/// A pane whose process has gone reports nothing rather than the last thing it
/// knew: pids are recycled, and a stale one would name a stranger.
pub fn capture_via_proc(shell_pid: u32) -> PaneRuntime {
    match probe_external(shell_pid, &home_dir()) {
        Ok(report) => PaneRuntime {
            cwd: report.cwd,
            resume: report.resume,
        },
        // The probe refuses a process with no controlling terminal, which a
        // pane's shell always has while it lives; the cwd is still worth
        // asking for on its own, since a shell sitting at a prompt with no
        // foreground child is the common case.
        Err(_) => PaneRuntime {
            cwd: proc_cwd(shell_pid),
            resume: None,
        },
    }
}

/// Snapshot one live pane from its PTY master + shell pid.
pub fn capture(master: Option<&File>, shell_pid: u32) -> PaneRuntime {
    let fg = master.and_then(fg_pgid).unwrap_or(shell_pid);
    let cwd = proc_cwd(fg).or_else(|| proc_cwd(shell_pid));
    let resume = if fg != shell_pid {
        let comm = proc_read(fg, "comm");
        let cmdline = proc_words(fg);
        agent_resume(&comm, &cmdline, cwd.as_deref(), Path::new(&home()), fg)
    } else {
        None
    };
    PaneRuntime { cwd, resume }
}

/// Crash-safe write: tmp file + rename, so a crash mid-write never truncates
/// the last good state.
///
/// **Two writers at once both succeed, and the last rename wins whole.** Each
/// stages through a name of its own ([`staging_path`]). They used to share one,
/// so the first rename took the file away from the second, which failed with a
/// bare "No such file or directory" (#1628).
///
/// **A link is written through.** `path` may be a link into a dotfiles
/// repository, and a rename over it would leave the repository with the old text
/// and the link gone.
///
/// That is all it promises. A caller that reads the file, decides, and then
/// writes still needs a lock around the three, because a write landing in
/// between makes the decision stale: `Host::writing` is one.
pub fn write_atomic(path: &Path, body: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        // 0700 dir: the state it holds (cwd history + agent session ids) is the
        // user's alone, so keep it owner-only on multi-user machines.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let real = std::fs::canonicalize(path);
    let path = real.as_deref().unwrap_or(path);
    let tmp = staging_path(path);
    let written = (|| {
        // 0600 file for the same reason — never world-readable.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        // No later write reuses this name, so nothing else would clear it.
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Replace a settings file that a person may also edit by hand. If what is
/// there cannot be read as `T`, it is their edit with a slip in it, and `body`
/// holds none of it: theirs is kept beside it as `<name>.unreadable` first.
pub fn write_settings<T: serde::de::DeserializeOwned>(path: &Path, body: &str) -> io::Result<()> {
    if let Ok(theirs) = std::fs::read_to_string(path) {
        if toml::from_str::<T>(&theirs).is_err() {
            keep_unreadable(path, &theirs)?;
        }
    }
    write_atomic(path, body)
}

/// Keep `text`, what `path` held and this build could not read, beside it as
/// `<name>.unreadable`, before something writes over it.
pub fn keep_unreadable(path: &Path, text: &str) -> io::Result<()> {
    let mut kept = path.as_os_str().to_owned();
    kept.push(".unreadable");
    write_atomic(Path::new(&kept), text)
}

/// Take the lock on `path`, for a change that reads the file and writes it
/// back: two windows then do it one after the other. Dropping it lets go.
pub fn hold(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("toml.lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// Where to stage a write to `path`: beside it, so the rename stays on one
/// filesystem, under a name no other writer uses, in this process or another.
///
/// It ends in `.tmp`, which is how a folder listing and the uninstall export
/// know to leave it out.
pub fn staging_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

/// Start a program nobody here waits for, and answer its pid.
///
/// Somebody still has to take its exit, or it stays in the process table until
/// this window closes: one entry for every link, folder and notice opened.
pub(crate) fn spawn_and_reap(cmd: &mut std::process::Command) -> io::Result<u32> {
    let mut child = cmd.spawn()?;
    let pid = child.id();
    let _ = std::thread::Builder::new()
        .name("td-reap".into())
        .stack_size(64 * 1024)
        .spawn(move || child.wait());
    Ok(pid)
}

// ---- kernel-side plumbing ----

pub(crate) fn fg_pgid(master: &File) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let pgid = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    (pgid > 0).then_some(pgid as u32)
}

/// The foreground process group of `pid`'s terminal — `tpgid`, field 8 of its
/// stat line, and the pid a keystroke typed into that pane reaches.
///
/// `None` when the process has no controlling terminal or its stat cannot be
/// read. Public because the question "which of these processes is the pane's"
/// is asked in two places, and the kernel's answer beats both of the guesses
/// that were being made instead.
pub fn foreground_pid(pid: u32) -> Option<u32> {
    let stat = proc_read(pid, "stat");
    let tpgid = stat_field_after_comm(&stat, 6)?;
    (tpgid > 0).then_some(tpgid as u32)
}

fn proc_cwd(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

fn proc_read(pid: u32, what: &str) -> String {
    File::open(format!("/proc/{pid}/{what}"))
        .ok()
        .and_then(|file| read_at_once(file).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default()
}

/// Everything in a `/proc` file, asked for in one read.
///
/// The process can end between two reads, and the second then finds nothing.
/// `read_to_string` asks for 32 bytes first, so a command line could come back
/// cut inside the conversation's id, and be saved as the agent's own.
fn read_at_once(mut file: impl io::Read) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; 64 * 1024];
    let mut got = 0;
    loop {
        match file.read(&mut bytes[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
        if got == bytes.len() {
            bytes.resize(got * 2, 0);
        }
    }
    bytes.truncate(got);
    Ok(bytes)
}

/// A process's command line for a person to read.
fn proc_cmdline(pid: u32) -> String {
    proc_read(pid, "cmdline").replace('\0', " ")
}

/// A process's command line for this module to read: one word per argument.
pub(crate) fn proc_words(pid: u32) -> String {
    command_words(&proc_read(pid, "cmdline"))
}

/// `/proc/<pid>/cmdline` as words that `split_whitespace` gives back one
/// argument at a time.
///
/// The kernel separates arguments with NUL, and turning those into spaces loses
/// where an argument ends. A prompt is one argument with spaces in it, so
/// `claude "what does --dangerously-skip-permissions do?"` read as a pane
/// launched with that flag, and [`carried_flags`] typed it back on restore. The
/// spaces inside an argument become U+001F, which no flag, id or path we accept
/// contains. A line with no NUL inside it is a title the program wrote over its
/// own arguments (`npm exec …`) and is left as words.
fn command_words(raw: &str) -> String {
    let raw = raw.trim_end_matches('\0');
    if !raw.contains('\0') {
        return raw.to_string();
    }
    raw.split('\0')
        .map(|arg| match arg {
            "" => "\u{1f}".to_string(),
            arg => arg.replace(char::is_whitespace, "\u{1f}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| ".".into())
}

// ---- agent identity ----

/// The push-style agent-session ledger. `td-agent-ledger` (a Claude Code
/// SessionStart/SessionEnd hook, wired by scripts/install-recovery-hook.sh)
/// records each live agent process's CURRENT session id at
/// `<home>/.local/state/terminal-delight/agent-ledger/<pid>.json` on every id
/// mint — launch, `/clear`, in-pane `/resume`, compaction — and removes it at
/// SessionEnd. Reading it beats forensics because rotation can never go
/// stale; the forensic chain below stays as the fallback for agents running
/// without the hook.
fn ledger_dir(home: &Path) -> PathBuf {
    home.join(".local/state/terminal-delight/agent-ledger")
}

/// The ledger's session id for a live agent pid — present, parseable, and
/// shell-safe, or nothing. A forged/corrupt entry must fall through to
/// forensics, never into a command line.
fn ledger_session_for(pid: u32, home: &Path) -> Option<String> {
    let body = std::fs::read_to_string(ledger_dir(home).join(format!("{pid}.json"))).ok()?;
    crate::recover::json_str(&body, "session_id").filter(|id| safe_resume_id(id))
}

/// CLI flags worth re-asserting on a resume line. `claude --resume` restores
/// the conversation but NOT flag-specified modes (documented behavior), so a
/// pane launched `claude --permission-mode plan` must resurrect with the same
/// flag or come back in the wrong mode — and the same goes for the model it was
/// pinned to and the effort level it was launched at. Allowlisted and sanitized:
/// the result is typed into a fresh shell.
fn carried_flags(cmdline: &str) -> String {
    fn safe_val(v: &str) -> bool {
        !v.is_empty()
            && v.len() <= 64
            && v.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
    }
    let mut out = String::new();
    let mut words = cmdline.split_whitespace().peekable();
    while let Some(w) = words.next() {
        match w {
            "--permission-mode" | "--model" | "--effort" => {
                if let Some(v) = words.peek().copied().filter(|v| safe_val(v)) {
                    out.push_str(&format!(" {w} {v}"));
                    words.next();
                }
            }
            "--dangerously-skip-permissions" => out.push_str(" --dangerously-skip-permissions"),
            _ => {}
        }
    }
    out
}

/// Synthesize the resume command for an agent foreground process, or None if
/// the process isn't an agent we know how to resume.
fn agent_resume(
    comm: &str,
    cmdline: &str,
    cwd: Option<&str>,
    home: &Path,
    pid: u32,
) -> Option<String> {
    // A process caught as it starts or ends still has its name and has no
    // command line. That is no reading, and the last good one stands: a guess
    // here would replace the conversation's own id with "the newest one".
    if cmdline.trim().is_empty() {
        return None;
    }
    let c = comm.trim();
    if crate::pane::runs_claude(c, cmdline) {
        let id = pick_session(
            // Everything the process itself says about which conversation it is
            // in: a pushed ledger entry, a descriptor it holds, its own command
            // line. Both sources end up typed into a shell, so anything that is
            // not a plain id is rejected before use.
            declared_session(pid, cwd, cmdline, home),
            // A FRESH `claude` names nothing: bind by the transcript BORN at
            // this process's start (issue #157). Still evidence about THIS
            // process, so it is safe to ask with neighbours around.
            || cwd.and_then(|d| claude_session_by_start(pid, d, home)),
            // Both of these answer "the newest conversation in this directory",
            // and that is the same answer for every pane sharing one.
            || {
                cwd.and_then(|d| {
                    history_session_for(d, home, proc_start_unix(pid))
                        .or_else(|| claude_session_for(d, home, proc_start_unix(pid)))
                })
            },
            cwd.is_some_and(|d| another_agent_shares("claude", pid, d)),
        );
        // `--resume` restores the conversation but not flag-specified modes —
        // re-assert the allowlisted flags the live process was launched with.
        let flags = carried_flags(cmdline);
        Some(match id {
            Some(id) => format!("claude --resume {id}{flags}"),
            // --continue picks the most recent conversation for this cwd
            None => format!("claude --continue{flags}"),
        })
    } else if crate::pane::runs_codex(c, cmdline) {
        let id = pick_session(
            codex_session_from_fds(pid, home).or_else(|| {
                arg_after(cmdline, &["resume", "--resume"])
                    .filter(|v| looks_like_uuid(v))
                    .map(str::to_string)
            }),
            || None,
            // Newest rollout whose header mentions this cwd — one answer for
            // every codex pane in that directory, so the same hazard reached
            // another way, and gated the same way.
            || cwd.and_then(|d| codex_session_for(d, home)),
            cwd.is_some_and(|d| another_agent_shares("codex", pid, d)),
        );
        Some(match id {
            Some(id) => format!("codex resume {id}"),
            None => "codex resume --last".to_string(),
        })
    } else {
        None
    }
}

/// The rung order, with the one rule that matters kept where it can be read and
/// tested: a DIRECTORY-WIDE answer may not be given to a pane that has company.
///
/// `declared` is what the process said. `own` is evidence about this process
/// (its start time against a transcript's birth). `dir_wide` is "the newest
/// conversation in this directory" — true for the directory, not about this
/// pane, and identical for every pane in it. When `shared` is true that last
/// rung is not asked at all, and the caller falls back to `--continue`, which
/// puts the question to the agent itself at restore time, when it can answer.
///
/// Pure and generic over the two closures so the decision can be tested without
/// `/proc`, a `HOME`, or a single file on disk. The closures are lazy because
/// each one is a directory scan nobody should pay for once an earlier rung has
/// answered.
fn pick_session(
    declared: Option<String>,
    own: impl FnOnce() -> Option<String>,
    dir_wide: impl FnOnce() -> Option<String>,
    shared: bool,
) -> Option<String> {
    declared
        .or_else(own)
        .or_else(|| if shared { None } else { dir_wide() })
        .filter(|id| safe_resume_id(id))
}

/// The value following any of `keys` in a space-joined cmdline.
fn arg_after<'a>(cmdline: &'a str, keys: &[&str]) -> Option<&'a str> {
    let mut words = cmdline.split_whitespace().peekable();
    while let Some(w) = words.next() {
        if keys.contains(&w) {
            return words.peek().copied().filter(|v| !v.starts_with('-'));
        }
    }
    None
}

fn looks_like_uuid(v: &str) -> bool {
    v.len() >= 32 && v.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// A resume id is interpolated into a command line that gets typed straight
/// into a fresh shell, so it must not be able to break out of the command.
/// Session ids are uuids (hex + dashes) or transcript filename stems; allow
/// only those plain characters and reject shell metacharacters / whitespace.
/// It may not begin with a dash either: `--resume` takes an optional value, so
/// an id shaped like a flag would be read as one (issue #1641).
pub(crate) fn safe_resume_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The session id inside a resume command — `claude --resume <id>` / `-r <id>`
/// / `codex resume <id>` — used to match a live pane against its on-disk
/// transcript (so the recover manifest can tell live agents from dead ones).
pub fn resume_session_id(resume: &str) -> Option<String> {
    arg_after(resume, &["--resume", "-r", "resume"])
        .map(str::to_string)
        .filter(|id| safe_resume_id(id))
}

/// Claude Code's per-project transcript dir slug: every non-alphanumeric
/// character of the absolute cwd becomes '-'.
pub(crate) fn claude_slug(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Most recent Claude Code session id for `cwd`: newest *.jsonl in
/// ~/.claude/projects/<slug>/ — the file stem IS the session uuid.
///
/// Refuses to answer with a transcript older than the agent process itself
/// (`not_before`, unix seconds). An id last written *before* this agent started
/// belongs to some earlier conversation in that directory — a previous pane's,
/// or yesterday's — and typing it into the restored shell would silently reopen
/// the wrong history. Declining leaves `claude --continue`, which asks Claude
/// Code the same question at restore time, when it can actually answer it.
fn claude_session_for(cwd: &str, home: &Path, not_before: Option<u64>) -> Option<String> {
    let dir = home.join(".claude/projects").join(claude_slug(cwd));
    let newest = newest_jsonl(&dir)?;
    written_since(&newest, not_before)
        .then(|| newest.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .flatten()
}

/// `~/.claude/history.jsonl` records every prompt as
/// `{"display":…,"timestamp":<ms>,"project":"<cwd>","sessionId":"<uuid>"}`.
/// The newest line for this directory *names* the conversation the agent is in,
/// where the transcript scans can only infer it from file times. Answers to the
/// same `not_before` staleness rule as [`claude_session_for`].
fn history_session_for(cwd: &str, home: &Path, not_before: Option<u64>) -> Option<String> {
    let body = std::fs::read_to_string(home.join(".claude/history.jsonl")).ok()?;
    for line in body.lines().rev() {
        if json_tail_string(line, "project").as_deref() != Some(cwd) {
            continue;
        }
        // Lines are appended in time order, so the first match walking backwards
        // is the newest for this directory; if that one predates the agent,
        // nothing further back can help either.
        if let Some(floor) = not_before {
            match json_tail_number(line, "timestamp") {
                Some(ms) if ms / 1000 >= floor => {}
                _ => return None,
            }
        }
        return json_tail_string(line, "sessionId").filter(|id| looks_like_uuid(id));
    }
    None
}

/// Has `path` been touched since `floor` (unix seconds)? A transcript only names
/// the *live* conversation if the agent has written to it since it started.
fn written_since(path: &Path, floor: Option<u64>) -> bool {
    let Some(floor) = floor else { return true };
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .is_some_and(|d| d.as_secs() >= floor)
}

/// [`proc_start_time`] as plain unix seconds — the staleness floor the disk
/// lookups compare against. `None` (unreadable /proc, or the pid 0 the tests
/// pass) means we could not tell, and every source is trusted as it was before.
pub(crate) fn proc_start_unix(pid: u32) -> Option<u64> {
    proc_start_time(pid)?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// Read `"<key>": <value>` from the *end* of a JSON line.
///
/// The scan runs right-to-left on purpose: the first field on a history line is
/// the prompt the user typed, which can contain anything at all — including text
/// shaped like `"project":"/somewhere/else"`. Claude Code's own fields come
/// last, so only the rightmost match can be trusted.
fn json_tail<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.rfind(&format!("\"{key}\""))? + key.len() + 2;
    Some(line.get(at..)?.trim_start().strip_prefix(':')?.trim_start())
}

fn json_tail_string(line: &str, key: &str) -> Option<String> {
    let rest = json_tail(line, key)?.strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(value),
            '\\' => value.push(chars.next()?),
            _ => value.push(c),
        }
    }
    None
}

fn json_tail_number(line: &str, key: &str) -> Option<u64> {
    let rest = json_tail(line, key)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Bind a FRESH `claude` pid (no --resume on its cmdline) to its session by
/// matching the process start time to the transcript file BORN closest to it: a
/// new session's `<id>.jsonl` is created when the process starts, so each same-cwd
/// pane maps to its OWN file. This restores the per-pane binding the open-fd scan
/// gave us before Claude Code >= 2.1.195 stopped holding the transcript open
/// (issue #157). None if start/birth times are unavailable — the caller then
/// falls back to the newest-jsonl heuristic, so this is never worse than before.
fn claude_session_by_start(pid: u32, cwd: &str, home: &Path) -> Option<String> {
    let start = proc_start_time(pid)?;
    let dir = home.join(".claude/projects").join(claude_slug(cwd));
    let mut cands: Vec<(String, SystemTime)> = Vec::new();
    for entry in std::fs::read_dir(&dir).ok()?.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(born) = entry.metadata().and_then(|m| m.created()) else {
            continue;
        };
        if let Some(id) = p.file_stem().map(|s| s.to_string_lossy().into_owned()) {
            cands.push((id, born));
        }
    }
    pick_session_by_birth(start, &cands, Duration::from_secs(120))
}

/// Pure pick: the session id whose transcript was born closest to `start`, within
/// `window` (so an unrelated OLD transcript can't match a fresh process). Ties
/// break on the id for determinism. None if nothing is in-window. Split out so the
/// binding logic is unit-testable without `/proc` or the filesystem.
fn pick_session_by_birth(
    start: SystemTime,
    cands: &[(String, SystemTime)],
    window: Duration,
) -> Option<String> {
    cands
        .iter()
        .filter(|(id, _)| safe_resume_id(id))
        .filter_map(|(id, born)| {
            // absolute |born - start|, regardless of which is later
            let d = born.duration_since(start).unwrap_or_else(|e| e.duration());
            (d <= window).then_some((d, id.clone()))
        })
        .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, id)| id)
}

/// Wall-clock start time of process `pid`, from `/proc/<pid>/stat` field 22
/// (clock ticks since boot) + `/proc/stat` `btime`. None if either is unreadable.
fn proc_start_time(pid: u32) -> Option<SystemTime> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm (field 2) is wrapped in parens and may itself contain ')', so the
    // numeric fields begin after the LAST ')'. starttime is field 22 → index 19.
    let rest = stat.rsplit_once(')')?.1;
    let ticks: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz <= 0 {
        return None;
    }
    let btime = boot_time()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(btime + ticks / hz as u64))
}

/// Seconds-since-epoch the machine booted, from `/proc/stat` `btime`.
fn boot_time() -> Option<u64> {
    std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime "))
        .and_then(|v| v.trim().parse().ok())
}

/// Most recent Codex rollout whose header mentions `cwd`:
/// ~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl — uuid from the name,
/// cwd matched against the first bytes of the file.
fn codex_session_for(cwd: &str, home: &Path) -> Option<String> {
    codex_rollout_for(cwd, home).and_then(|p| rollout_uuid(&p))
}

/// The on-disk rollout *file* for `cwd` (the path `codex_session_for` lifts its
/// uuid from). Shared so the read-only MCP event tailer can follow the same
/// transcript instead of re-deriving the layout.
fn codex_rollout_for(cwd: &str, home: &Path) -> Option<PathBuf> {
    let root = home.join(".codex/sessions");
    let mut rollouts: Vec<PathBuf> = vec![];
    collect_jsonl(&root, &mut rollouts, 4);
    rollouts.sort_by_key(|p| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH)
    });
    rollouts
        .into_iter()
        .rev()
        .take(20)
        .find(|p| rollout_cwd(&rollout_head(p)).as_deref() == Some(cwd))
}

/// The directory a rollout's first record says its conversation is in.
///
/// Read as the field it is. Looking for the path anywhere in the head gave a
/// pane in `~/Work` the conversation of one in `~/Work/project` (issue #584).
/// The head can be cut mid-record, so this reads the one string rather than
/// parsing the record.
fn rollout_cwd(head: &str) -> Option<String> {
    let at = head.find("\"cwd\"")? + "\"cwd\"".len();
    let value = head[at..].trim_start().strip_prefix(':')?;
    serde_json::Deserializer::from_str(value)
        .into_iter::<String>()
        .next()?
        .ok()
}

/// The rollout file of Codex conversation `session`, wherever it is filed.
pub(crate) fn codex_rollout_named(session: &str, home: &Path) -> Option<PathBuf> {
    let mut rollouts = vec![];
    collect_jsonl(&home.join(".codex/sessions"), &mut rollouts, 4);
    rollouts
        .into_iter()
        .find(|p| is_codex_rollout_of(p, home, session))
}

/// How much of a rollout's start [`codex_rollout_for`] matches a cwd against:
/// the `session_meta` line, which names it, comes first.
const ROLLOUT_HEAD: u64 = 4096;

/// The first [`ROLLOUT_HEAD`] bytes of a rollout, and never more.
///
/// This used to read the whole file and then look at its first 4 KiB. A long
/// Codex conversation runs to tens of megabytes, the binding sweep asks once a
/// second for every Codex pane, and a cwd no recent rollout names reads all
/// twenty: Parker's window read 470 MB/s doing it, with a 51 MB rollout open in
/// one poll of every ten (#964).
fn rollout_head(p: &Path) -> String {
    use std::io::Read;
    let mut head = Vec::new();
    let _ = File::open(p).and_then(|f| f.take(ROLLOUT_HEAD).read_to_end(&mut head));
    String::from_utf8_lossy(&head).into_owned()
}

// `claude_transcript(cwd, resume, home)` used to live here: the pane's session
// id if its resume command carried one, and otherwise the newest `.jsonl` in
// that project directory. It is deleted rather than guarded, because the
// fallback half was not a weaker answer, it was a wrong one — the same file
// handed to every pane sharing a directory, which is how eight benches came to
// read one conversation (#564). Nothing may ask that question per pane again:
// [`crate::paneident`] answers it for the whole window at once, and answers
// "unknown" where the evidence stops.
//
// A regression test in `paneident` fails the build if a reader reaches for
// `newest_jsonl` again.

/// Path to the newest Codex rollout JSONL for `cwd`, or None. The codex half of
/// [`crate::paneident`]'s binding — same hazard, so the caller there bonds it by
/// how many codex panes share the directory.
pub fn codex_transcript(cwd: &str, home: &Path) -> Option<PathBuf> {
    codex_rollout_for(cwd, home)
}

/// `$HOME` as a path (or `.`), exposed so callers that already know a pane's
/// cwd can resolve its transcript without re-reading the env themselves.
pub fn home_dir() -> PathBuf {
    PathBuf::from(home())
}

/// `rollout-2026-06-12T10-00-00-<uuid>.jsonl` → uuid (the last 36 chars of the stem).
pub(crate) fn rollout_uuid(p: &Path) -> Option<String> {
    let stem = p.file_stem()?.to_string_lossy();
    let tail: String = stem
        .chars()
        .rev()
        .take(36)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    looks_like_uuid(&tail).then_some(tail)
}

/// The Claude session id the live process is *actively holding open* — read
/// straight from its open file descriptors (`/proc/<pid>/fd` → the `<id>.jsonl`
/// transcript it has open). Unlike the mtime scan, this binds the id to THIS
/// process, so two panes in the same cwd resolve to their own sessions instead
/// of both grabbing whichever transcript was touched last.
fn claude_session_from_fds(pid: u32, cwd: Option<&str>, home: &Path) -> Option<String> {
    // Confine the match to this cwd's project dir when we know it, so an
    // unrelated transcript the process happens to have open can't leak in.
    let root = match cwd {
        Some(d) => home.join(".claude/projects").join(claude_slug(d)),
        None => home.join(".claude/projects"),
    };
    open_jsonl_under(pid, &root)
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
}

/// The session id from the per-process scratchpad directory Claude Code holds
/// open: `/tmp/claude-<uid>/<project-slug>/<session-id>/…`.
///
/// This is the replacement for the transcript descriptor that
/// [`claude_session_from_fds`] used to find. Claude Code >= 2.1.195 opens,
/// appends and closes the transcript, so that scan answers None on every live
/// agent on this machine — measured across 40 of them, not one hit. The
/// scratchpad is different: it is opened once and held, so it binds a session id
/// to a *pid*, which is the one thing no amount of file-time forensics can do.
///
/// Confined to the pane's own cwd slug when we know it. An agent that started in
/// one repository and `cd`-ed into another keeps a descriptor naming the first —
/// right about the session, wrong about which project directory holds its
/// transcript — so a mismatched slug is refused rather than believed. Observed
/// live: a pane in `td-comments-app` holding a `terminal-delight` scratchpad.
///
/// The highest descriptor wins. A `/clear` mints a new session and opens a
/// second scratchpad while the first may still be held; the later open is the
/// live one.
fn scratchpad_session_from_fds(pid: u32, cwd: Option<&str>) -> Option<String> {
    let want = cwd.map(claude_slug);
    let mut best: Option<(u32, String)> = None;
    for e in std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?.flatten() {
        let Ok(target) = std::fs::read_link(e.path()) else {
            continue;
        };
        let Some((slug, id)) = scratchpad_parts(&target.to_string_lossy()) else {
            continue;
        };
        if want.as_deref().is_some_and(|w| w != slug) {
            continue;
        }
        let fd: u32 = e.file_name().to_string_lossy().parse().unwrap_or(0);
        if best.as_ref().is_none_or(|(seen, _)| fd > *seen) {
            best = Some((fd, id));
        }
    }
    best.map(|(_, id)| id).filter(|id| safe_resume_id(id))
}

/// Split `/tmp/claude-<uid>/<project-slug>/<session-id>[/…]` into its slug and
/// session id. Pure, because the shape IS the rung: tested without `/proc`.
///
/// Anchored on the `/tmp/claude-<digits>/` prefix and on a 36-character id, so a
/// path that merely contains the word claude cannot be read as a session.
fn scratchpad_parts(target: &str) -> Option<(String, String)> {
    let rest = target.strip_prefix("/tmp/claude-")?;
    let (uid, rest) = rest.split_once('/')?;
    if uid.is_empty() || !uid.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (slug, rest) = rest.split_once('/')?;
    let id = rest.split('/').next().unwrap_or(rest);
    if id.len() != 36 || !looks_like_uuid(id) {
        return None;
    }
    Some((slug.to_string(), id.to_string()))
}

/// Every source that amounts to an agent NAMING its own session, in order of how
/// directly it says so. No file times, no directory scans, no preference between
/// live conversations: either something on this machine records which
/// conversation THIS PROCESS is in, or the answer is None and the caller has to
/// treat that as unknown.
///
/// Shared by the resume line and by [`crate::paneident`] so the two can never
/// disagree about what counts as a claim.
pub fn declared_session(
    agent_pid: u32,
    cwd: Option<&str>,
    cmdline: &str,
    home: &Path,
) -> Option<String> {
    ledger_session_for(agent_pid, home)
        .or_else(|| claude_session_from_fds(agent_pid, cwd, home))
        .or_else(|| scratchpad_session_from_fds(agent_pid, cwd))
        .or_else(|| arg_after(cmdline, &["--resume", "-r", "--session-id"]).map(str::to_string))
        .filter(|id| safe_resume_id(id))
}

/// Codex equivalent: the rollout `<uuid>.jsonl` the live process holds open,
/// or one of its descendants does. A pane's foreground process is often not
/// `codex` itself but a wrapper that runs it as a child (the skills bridge's
/// skill-manager, `mise` shims), and reading only the wrapper's descriptors
/// found nothing, so every such pane was saved as `codex resume --last` and two
/// in one folder could not both come back (issue #1447).
fn codex_session_from_fds(pid: u32, home: &Path) -> Option<String> {
    let root = home.join(".codex/sessions");
    std::iter::once(pid)
        .chain(descendants(pid, 3))
        .find_map(|p| open_jsonl_under(p, &root))
        .as_deref()
        .and_then(rollout_uuid)
}

/// The live descendants of `pid`, nearest first, at most `depth` generations
/// down. Read from `/proc/<n>/stat`'s parent field; a process that ends during
/// the walk is simply missed.
fn descendants(pid: u32, depth: usize) -> Vec<u32> {
    let parents: Vec<(u32, u32)> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n: u32 = e.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{n}/stat")).ok()?;
            // The command name is in parentheses and may hold spaces; the
            // parent pid is the second field after the last ')'.
            let ppid = stat
                .rsplit_once(')')?
                .1
                .split_whitespace()
                .nth(1)?
                .parse()
                .ok()?;
            Some((n, ppid))
        })
        .collect();
    let mut out = vec![];
    let mut frontier = vec![pid];
    for _ in 0..depth {
        let next: Vec<u32> = parents
            .iter()
            .filter(|(_, pp)| frontier.contains(pp))
            .map(|(n, _)| *n)
            .collect();
        if next.is_empty() {
            break;
        }
        out.extend(&next);
        frontier = next;
    }
    out
}

/// The conversation a live Codex is in right now: the rollout it holds open,
/// and nothing weaker. What a sleeper must wake into. The uuid a pane was
/// resumed with is not enough here: a `/new` since then moved it to another
/// conversation, and waking into the old one would look like lost work.
pub fn codex_held_session(agent_pid: u32, home: &Path) -> Option<String> {
    codex_session_from_fds(agent_pid, home).filter(|id| safe_resume_id(id))
}

/// Is `path` the rollout of Codex conversation `session` under `home`?
/// Rollouts are named `rollout-<time>-<uuid>.jsonl`.
pub fn is_codex_rollout_of(path: &Path, home: &Path, session: &str) -> bool {
    path.starts_with(home.join(".codex/sessions"))
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&format!("-{session}.jsonl")))
}

/// [`declared_session`] for codex: the rollout the process holds open, or the
/// uuid it was resumed with. Same contract — a claim or nothing.
pub fn codex_declared_session(agent_pid: u32, home: &Path) -> Option<String> {
    codex_session_from_fds(agent_pid, home)
        .or_else(|| {
            arg_after(&proc_words(agent_pid), &["resume", "--resume"])
                .filter(|v| looks_like_uuid(v))
                .map(str::to_string)
        })
        .filter(|id| safe_resume_id(id))
}

/// First open file descriptor of `pid` that resolves to a `*.jsonl` under
/// `root`. Returns None when `/proc/<pid>/fd` is unreadable (no such pid, or the
/// agent has the transcript closed right now) — callers fall back to the
/// on-disk mtime scan.
fn open_jsonl_under(pid: u32, root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    for e in entries.flatten() {
        if let Ok(target) = std::fs::read_link(e.path()) {
            if target.extension().is_some_and(|x| x == "jsonl") && target.starts_with(root) {
                return Some(target);
            }
        }
    }
    None
}

// ---- who else is in this directory ----

/// One live agent process, as the sibling scan sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentProc {
    pid: u32,
    comm: String,
    cwd: Option<String>,
}

/// Pure: is some process other than `me` running `comm` in `cwd`?
///
/// The question every directory-wide rung has to ask before it answers. "The
/// newest conversation in this directory" is a fine answer for the only agent
/// there and a coin-flip for the fourteenth.
fn shares_cwd(procs: &[AgentProc], comm: &str, me: u32, cwd: &str) -> bool {
    procs
        .iter()
        .any(|p| p.pid != me && p.comm == comm && p.cwd.as_deref() == Some(cwd))
}

/// How long a sibling census is reused. `capture` runs per pane on a ~2s sweep,
/// so without this a twenty-pane window would walk `/proc` twenty times a tick
/// for an answer that changes when a pane is opened, not between panes.
const SIBLING_TTL: Duration = Duration::from_secs(2);

type Census = std::sync::Mutex<Option<(SystemTime, std::sync::Arc<Vec<AgentProc>>)>>;
static CENSUS: std::sync::OnceLock<Census> = std::sync::OnceLock::new();

/// Every live `claude` / `codex` process, memoised for [`SIBLING_TTL`].
fn live_agents() -> std::sync::Arc<Vec<AgentProc>> {
    let cell = CENSUS.get_or_init(|| std::sync::Mutex::new(None));
    let now = SystemTime::now();
    // A poisoned lock means another thread panicked mid-update; the census is
    // only ever a cache, so fall through and scan.
    if let Ok(guard) = cell.lock() {
        if let Some((at, list)) = guard.as_ref() {
            if now.duration_since(*at).unwrap_or(SIBLING_TTL) < SIBLING_TTL {
                return list.clone();
            }
        }
    }
    let list = std::sync::Arc::new(scan_agents());
    if let Ok(mut guard) = cell.lock() {
        *guard = Some((now, list.clone()));
    }
    list
}

fn scan_agents() -> Vec<AgentProc> {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let comm = proc_read(pid, "comm").trim().to_string();
        if comm != "claude" && comm != "codex" {
            continue;
        }
        // Codex's server is no agent of its own: it works for the ones here.
        if comm == "codex"
            && proc_words(pid)
                .split_whitespace()
                .any(|w| w == "app-server")
        {
            continue;
        }
        out.push(AgentProc {
            pid,
            comm,
            cwd: proc_cwd(pid),
        });
    }
    out
}

/// How many live agents of one kind are sitting in this directory, machine-wide.
///
/// The census is not scoped to a window, and that is the point: a resolver can
/// only see the panes of the window it runs in, while the directory is shared by
/// every window on the machine. A pane that looks like the only agent in a
/// repository to its own window, and is not, would otherwise be bound by
/// elimination to a conversation belonging to somebody else's pane.
///
/// Zero means the scan could not read `/proc` at all — callers must treat that
/// as unknown rather than as an empty machine, since the asking process is
/// itself an agent's child and can never legitimately count nothing.
pub fn live_agents_in(comm: &str, cwd: &str) -> usize {
    live_agents()
        .iter()
        .filter(|p| p.comm == comm && p.cwd.as_deref() == Some(cwd))
        .count()
}

/// Is another agent of the same kind sitting in this directory?
///
/// An unreadable `/proc` answers false — not because that means "alone", but
/// because a machine that cannot be asked cannot be told, and on one of those
/// the pane list itself is already broken. Every caller is a rung that was
/// unconditional before this existed, so failing this way is never worse than
/// the behaviour it guards.
fn another_agent_shares(comm: &str, me: u32, cwd: &str) -> bool {
    shares_cwd(&live_agents(), comm, me, cwd)
}

fn newest_jsonl(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .max_by_key(|p| {
            std::fs::metadata(p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH)
        })
}

pub(crate) fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>, depth: u8) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() && depth > 0 {
            collect_jsonl(&p, out, depth - 1);
        } else if p.extension().is_some_and(|x| x == "jsonl") {
            out.push(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that has ended leaves nothing in the process table.
    #[test]
    fn a_program_nobody_waits_for_is_still_taken_when_it_ends() {
        let pid = spawn_and_reap(&mut std::process::Command::new("true")).unwrap();
        assert!(
            crate::testsync::soon(|| !Path::new(&format!("/proc/{pid}")).exists()),
            "process {pid} was left behind: {}",
            proc_read(pid, "stat")
        );
        assert!(spawn_and_reap(&mut std::process::Command::new("/no/such/program")).is_err());
    }

    /// Issue #1447: the rollout a Codex child holds open is found from the
    /// pane's foreground wrapper, so the pane is saved as `codex resume <id>`.
    /// The wrapper here is a real `sh` whose child holds the file. Mutation:
    /// reading only the wrapper's own descriptors (dropping `descendants`)
    /// fails it.
    #[test]
    fn a_wrapped_codex_is_resumed_by_the_rollout_its_child_holds() {
        let home = std::env::temp_dir().join(format!("td-codex-wrap-{}", std::process::id()));
        let day = home.join(".codex/sessions/2026/11/18");
        std::fs::create_dir_all(&day).unwrap();
        let id = "0199aaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        let rollout = day.join(format!("rollout-2026-11-18T01-00-00-{id}.jsonl"));
        std::fs::write(&rollout, "{}\n").unwrap();
        let mut wrapper = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("sleep 30 3<'{}' & wait", rollout.display()))
            .spawn()
            .unwrap();
        let pid = wrapper.id();
        let mut found = None;
        for _ in 0..50 {
            found = codex_session_from_fds(pid, &home);
            if found.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        for child in descendants(pid, 3) {
            let _ = std::process::Command::new("kill")
                .arg(child.to_string())
                .status();
        }
        let _ = wrapper.kill();
        let _ = wrapper.wait();
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(found.as_deref(), Some(id));
    }

    #[test]
    fn a_codex_rollout_is_matched_by_its_conversation_and_its_home() {
        let home = Path::new("/home/p");
        let id = "01a17de4-1646-7ec2-ab79-08b7b2d184af";
        let rollout =
            Path::new("/home/p/.codex/sessions/2026/10/27/rollout-2026-10-27T08-04-22-01a17de4-1646-7ec2-ab79-08b7b2d184af.jsonl");
        assert!(is_codex_rollout_of(rollout, home, id));
        assert!(!is_codex_rollout_of(
            rollout,
            home,
            "01a17de4-1646-7ec2-ab79-08b7b2d184ae"
        ));
        assert!(!is_codex_rollout_of(rollout, Path::new("/home/q"), id));
        assert!(!is_codex_rollout_of(
            Path::new("/home/p/.claude/projects/x/01a17de4-1646-7ec2-ab79-08b7b2d184af.jsonl"),
            home,
            id
        ));
    }

    #[test]
    fn slug_matches_claude_code_layout() {
        assert_eq!(
            claude_slug("/home/user/Code/terminal-delight"),
            "-home-user-Code-terminal-delight"
        );
    }

    #[test]
    fn birth_match_binds_each_pane_to_its_own_session_not_the_newest() {
        // #157: the collision the open-fd scan used to prevent. Two FRESH same-cwd
        // panes start at different times; each session's transcript is born at its
        // own pane's start. The newest file must NOT win for the older pane.
        let secs = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let win = Duration::from_secs(120);
        let cands = vec![
            ("aaaaaaaa".to_string(), secs(1_000_004)), // pane A: born 4s after start
            ("bbbbbbbb".to_string(), secs(1_003_400)), // pane B: born ~57min later
            ("01dsessn".to_string(), secs(900_000)),   // an ancient transcript
        ];
        // Pane A (start 1_000_000) → its OWN session, not the newest (bbbb).
        assert_eq!(
            pick_session_by_birth(secs(1_000_000), &cands, win).as_deref(),
            Some("aaaaaaaa")
        );
        // Pane B (start ~1_003_398) → bbbb.
        assert_eq!(
            pick_session_by_birth(secs(1_003_398), &cands, win).as_deref(),
            Some("bbbbbbbb")
        );
        // A process whose start matches nothing in-window → None (caller falls
        // back to the newest-jsonl heuristic — never worse than before).
        assert_eq!(pick_session_by_birth(secs(2_000_000), &cands, win), None);
        // The ancient transcript is out of window for a fresh-ish start.
        assert_eq!(pick_session_by_birth(secs(950_000), &cands, win), None);
    }

    #[test]
    fn resume_id_must_be_shell_safe() {
        let home = Path::new("/nonexistent");
        // a cmdline arg carrying shell metacharacters must NOT be typed into the
        // shell — fall back to the safe cwd-scoped resume instead.
        assert_eq!(
            agent_resume(
                "claude",
                "claude --resume a;rm~-rf~/",
                Some("/tmp"),
                home,
                0
            )
            .as_deref(),
            Some("claude --continue"),
            "unsafe id rejected, falls back to --continue"
        );
        // a plain uuid still rides through untouched
        let id = "48be90b8-5777-44b6-bb6f-1c6069205c0d";
        assert_eq!(
            agent_resume(
                "claude",
                &format!("claude --resume {id}"),
                Some("/tmp"),
                home,
                0,
            )
            .as_deref(),
            Some("claude --resume 48be90b8-5777-44b6-bb6f-1c6069205c0d")
        );
        assert!(safe_resume_id(id));
        assert!(safe_resume_id("bbbb-new_2"));
        assert!(!safe_resume_id("a;b"));
        assert!(!safe_resume_id("$(whoami)"));
        assert!(!safe_resume_id(""));
        // Issue #1641: a flag is made of the same characters an id is.
        assert!(!safe_resume_id("--dangerously-skip-permissions"));
        assert!(!safe_resume_id("-r"));
    }

    /// What a person asked an agent is not how they launched it. The words of a
    /// prompt used to be read as flags, so a question about skipping permissions
    /// came back from a restart as an agent that skips them. Mutation: making
    /// `command_words` a plain `replace('\0', " ")` fails every line.
    #[test]
    fn a_prompt_that_names_a_flag_does_not_set_it() {
        let home = Path::new("/nonexistent");
        let resumed =
            |raw: &str| agent_resume("claude", &command_words(raw), Some("/tmp"), home, 0).unwrap();
        for prompt in [
            "what does --dangerously-skip-permissions do?",
            "compare --model opus with --effort max",
            "explain claude --resume abc123 to me",
            "one\n--dangerously-skip-permissions\ttwo",
        ] {
            assert_eq!(
                resumed(&format!("claude\0{prompt}\0")),
                "claude --continue",
                "{prompt}"
            );
        }
        // The flags beside a prompt are still the launch's own.
        assert_eq!(
            resumed("claude\0--model\0opus\0fix the --effort low bug\0"),
            "claude --continue --model opus"
        );
        // An empty argument is an argument: it is not skipped to reach the next.
        assert_eq!(resumed("claude\0--model\0\0opus\0"), "claude --continue");
        // A title a program wrote over its arguments has no NULs to keep.
        assert_eq!(
            command_words("npm exec @openai/codex\0\0"),
            "npm exec @openai/codex"
        );
    }

    /// The same, asked of a real process: what the kernel hands back is what
    /// `command_words` was written for.
    #[test]
    fn a_live_process_is_read_one_argument_at_a_time() {
        let mut child = std::process::Command::new("sh")
            .args([
                "-c",
                "read _; exit",
                "what does --dangerously-skip-permissions do?",
            ])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The kernel lets `spawn` return a moment before it has put the new
        // program's arguments in place, and a busy machine shows the gap: none,
        // or still this test's own.
        let mut words = String::new();
        crate::testsync::soon(|| {
            words = proc_words(child.id());
            words.starts_with("sh ")
        });
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(words.split_whitespace().count(), 4, "{words:?}");
        assert_eq!(carried_flags(&words), "");
    }

    /// `vim ~/Work/codex-tools/x` was saved as `codex resume --last`.
    #[test]
    fn an_editor_open_on_a_codex_path_gets_no_resume() {
        let home = Path::new("/nonexistent");
        for (comm, cmdline) in [
            ("vim", "vim /home/p/Work/codex-tools/x.rs"),
            ("less", "less /home/p/.config/codex/config.toml"),
        ] {
            assert_eq!(agent_resume(comm, cmdline, Some("/tmp"), home, 0), None);
        }
    }

    /// Issue #584: a directory is matched whole. The newest rollout belongs to a
    /// folder inside the pane's, which a substring match took for the pane's own.
    #[test]
    fn a_rollout_in_a_folder_below_is_not_this_folders() {
        let home = tmp_home("rollout-nested");
        let day = home.join(".codex/sessions/2026/12/28");
        std::fs::create_dir_all(&day).unwrap();
        let write = |id: &str, cwd: &str, age: u64| {
            let path = day.join(format!("rollout-2026-12-28T09-00-00-{id}.jsonl"));
            let cwd = serde_json::to_string(cwd).unwrap();
            let line = format!(r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":{cwd},"#);
            std::fs::write(&path, line).unwrap();
            let at = SystemTime::now() - Duration::from_secs(age);
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(at)
                .unwrap();
            path
        };
        let mine = write(ID_A, "/home/p/Work", 60);
        let below = write(ID_B, "/home/p/Work/project", 0);
        assert_eq!(codex_transcript("/home/p/Work", &home), Some(mine));
        assert_eq!(codex_transcript("/home/p/Work/project", &home), Some(below));
        assert_eq!(codex_transcript("/home/p", &home), None);
        // A path JSON has to escape is still the same path.
        let odd = write("0199aaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", "/w/a \"b\"\\c", 0);
        assert_eq!(codex_transcript("/w/a \"b\"\\c", &home), Some(odd));
    }

    #[test]
    fn resume_arg_ignores_a_following_flag() {
        // `--resume` with a flag (not an id) after it must not capture the flag.
        let home = Path::new("/nonexistent");
        assert_eq!(
            agent_resume("claude", "claude --resume --verbose", Some("/tmp"), home, 0).as_deref(),
            Some("claude --continue")
        );
    }

    #[test]
    fn resume_id_lifted_from_cmdline() {
        let home = Path::new("/nonexistent");
        assert_eq!(
            agent_resume(
                "claude",
                "claude --resume 48be90b8-5777-44b6-bb6f-1c6069205c0d",
                Some("/tmp"),
                home,
                0,
            )
            .as_deref(),
            Some("claude --resume 48be90b8-5777-44b6-bb6f-1c6069205c0d")
        );
        assert_eq!(
            agent_resume("claude", "claude -r abc123", Some("/tmp"), home, 0).as_deref(),
            Some("claude --resume abc123")
        );
        // bare `claude`, no transcripts on disk → cwd-scoped continue
        assert_eq!(
            agent_resume("claude", "claude", Some("/tmp"), home, 0).as_deref(),
            Some("claude --continue")
        );
    }

    /// #564, at the rung where it starts. A directory-wide answer is the same
    /// answer for everyone in that directory, so a pane with company must not be
    /// given it — however confidently the scan produces one.
    #[test]
    fn a_directory_wide_answer_is_refused_to_a_pane_that_has_company() {
        let dir_wide = || Some("newest-in-the-folder".to_string());
        // Alone: the scan is the best available answer and is taken.
        assert_eq!(
            pick_session(None, || None, dir_wide, false).as_deref(),
            Some("newest-in-the-folder"),
        );
        // With a neighbour: nothing, which the caller turns into `--continue`.
        assert_eq!(pick_session(None, || None, dir_wide, true), None);
        // A claim is unaffected by the company a pane keeps.
        assert_eq!(
            pick_session(Some("mine".into()), || None, dir_wide, true).as_deref(),
            Some("mine"),
        );
        // So is evidence about this process in particular.
        assert_eq!(
            pick_session(None, || Some("born-with-me".into()), dir_wide, true).as_deref(),
            Some("born-with-me"),
        );
    }

    /// The gate is not allowed to be free: an earlier rung answering must stop
    /// the later scans from running at all, or every pane pays for a directory
    /// walk it never uses on every sweep.
    #[test]
    fn a_settled_rung_stops_the_ones_below_it_from_running() {
        let mut asked = 0;
        let id = pick_session(
            Some("mine".into()),
            || {
                asked += 1;
                None
            },
            || None,
            false,
        );
        assert_eq!(id.as_deref(), Some("mine"));
        assert_eq!(asked, 0, "the later rungs were never asked");
    }

    /// An id that would be typed into a shell is still filtered at the end,
    /// whichever rung produced it.
    #[test]
    fn no_rung_can_smuggle_an_unsafe_id_through() {
        assert_eq!(
            pick_session(Some("a;rm -rf ~".into()), || None, || None, false),
            None
        );
        assert_eq!(
            pick_session(None, || Some("$(x)".into()), || None, false),
            None
        );
        assert_eq!(
            pick_session(None, || None, || Some("../../etc".into()), false),
            None
        );
    }

    #[test]
    fn a_sibling_is_another_process_of_the_same_kind_in_the_same_directory() {
        let procs = vec![
            AgentProc {
                pid: 1,
                comm: "claude".into(),
                cwd: Some("/work/a".into()),
            },
            AgentProc {
                pid: 2,
                comm: "claude".into(),
                cwd: Some("/work/a".into()),
            },
            AgentProc {
                pid: 3,
                comm: "codex".into(),
                cwd: Some("/work/a".into()),
            },
            AgentProc {
                pid: 4,
                comm: "claude".into(),
                cwd: Some("/work/b".into()),
            },
            AgentProc {
                pid: 5,
                comm: "claude".into(),
                cwd: None,
            },
        ];
        assert!(shares_cwd(&procs, "claude", 1, "/work/a"), "pid 2 is there");
        // Itself is never its own company — the bug this would cause is a pane
        // that can never resolve.
        assert!(!shares_cwd(&procs, "claude", 4, "/work/b"));
        // A codex pane is not a claude pane's company: they read different
        // directories and cannot collide.
        assert!(!shares_cwd(&procs, "codex", 3, "/work/a"));
        // An unreadable cwd is nobody's neighbour.
        assert!(!shares_cwd(&procs, "claude", 9, "/work/c"));
    }

    #[test]
    fn a_scratchpad_path_names_a_session_and_a_lookalike_does_not() {
        let id = "9b44c0c1-555d-442a-bfc2-2ab703f93b64";
        let good = format!("/tmp/claude-1000/-home-parker-Work-terminal-delight/{id}/tasks");
        assert_eq!(
            scratchpad_parts(&good),
            Some(("-home-parker-Work-terminal-delight".into(), id.into()))
        );
        // The directory itself, with nothing under it, still names the session.
        assert_eq!(
            scratchpad_parts(&format!("/tmp/claude-1000/-proj/{id}")).map(|(_, i)| i),
            Some(id.to_string())
        );
        // Not a uid.
        assert_eq!(
            scratchpad_parts(&format!("/tmp/claude-abc/-proj/{id}")),
            None
        );
        // Not a session id: the shape is the whole rung, so a short or
        // non-hex tail must not be read as one.
        assert_eq!(scratchpad_parts("/tmp/claude-1000/-proj/scratchpad"), None);
        assert_eq!(
            scratchpad_parts(&format!("/tmp/claude-1000/-proj/{}", &id[..30])),
            None
        );
        // A path that merely contains the word.
        assert_eq!(
            scratchpad_parts(&format!("/home/me/claude-1000/-proj/{id}")),
            None
        );
    }

    #[test]
    fn codex_resume_forms() {
        let home = Path::new("/nonexistent");
        let id = "0196f9a1-2222-7333-8444-555566667777";
        assert_eq!(
            agent_resume("codex", &format!("codex resume {id}"), None, home, 0),
            Some(format!("codex resume {id}"))
        );
        assert_eq!(
            agent_resume("codex", "codex", Some("/tmp"), home, 0).as_deref(),
            Some("codex resume --last")
        );
    }

    /// A process that ends after the first read of its command line.
    #[test]
    fn a_command_line_is_never_cut_short_by_its_process_ending() {
        struct Ends(Option<&'static [u8]>);
        impl io::Read for Ends {
            fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
                let Some(line) = self.0.take() else {
                    return Ok(0);
                };
                let n = line.len().min(into.len());
                into[..n].copy_from_slice(&line[..n]);
                Ok(n)
            }
        }
        let line: &[u8] = b"claude\0--resume\0aaaaaaaa-1111-4111-8111-111111111111\0";
        assert_eq!(read_at_once(Ends(Some(line))).unwrap(), line);
    }

    #[test]
    fn non_agents_get_no_resume() {
        let home = Path::new("/nonexistent");
        assert_eq!(agent_resume("vim", "vim src/main.rs", None, home, 0), None);
        // An agent caught as it ends has a name and no command line. Reading
        // that as "names no conversation" saved `claude --continue` over its id.
        assert_eq!(agent_resume("claude", "", Some("/tmp"), home, 0), None);
        assert_eq!(agent_resume("codex", "", Some("/tmp"), home, 0), None);
        assert_eq!(agent_resume("bash", "bash", None, home, 0), None);
    }

    #[test]
    fn claude_session_recovered_from_disk() {
        let tmp = std::env::temp_dir().join(format!("td-sess-test-{}", std::process::id()));
        let proj = tmp.join(".claude/projects").join(claude_slug("/work/x"));
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("aaaa-old.jsonl"), "{}").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(proj.join("bbbb-new.jsonl"), "{}").unwrap();
        assert_eq!(
            claude_session_for("/work/x", &tmp, None).as_deref(),
            Some("bbbb-new")
        );
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    fn tmp_home(tag: &str) -> crate::testsync::Scratch {
        let dir = crate::testsync::Scratch::new(&format!("sess-{tag}"));
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        dir
    }

    /// A rollout is matched on its head, and only its head is read: a 51 MB
    /// rollout read whole once a second per Codex pane was most of what the
    /// window did with its time (#964).
    #[test]
    fn a_rollout_is_matched_on_its_head_and_only_the_head_is_read() {
        let home = tmp_home("rollout-head");
        let day = home.join(".codex/sessions/2026/10/16");
        std::fs::create_dir_all(&day).unwrap();
        let id = "01a14581-4fbb-74a1-ad94-917f70be457b";
        let rollout = day.join(format!("rollout-2026-10-16T09-17-44-{id}.jsonl"));
        let meta = r#"{"type":"session_meta","payload":{"cwd":"/work/here"}}"#;
        // The body names another directory, past the head, the way a long
        // conversation's later lines mention every path it touched.
        let body = format!("{meta}\n{}\n/work/elsewhere\n", "x".repeat(64 * 1024));
        std::fs::write(&rollout, body).unwrap();

        let head = rollout_head(&rollout);
        assert_eq!(head.len() as u64, ROLLOUT_HEAD, "the head, not the file");
        assert!(head.starts_with(meta));
        assert_eq!(codex_transcript("/work/here", &home), Some(rollout));
        assert_eq!(codex_transcript("/work/elsewhere", &home), None);
    }

    fn history_line(ts_ms: u64, project: &str, id: &str) -> String {
        format!(
            "{{\"display\":\"hi\",\"pastedContents\":{{}},\"timestamp\":{ts_ms},\"project\":\"{project}\",\"sessionId\":\"{id}\"}}"
        )
    }

    const ID_A: &str = "48be90b8-5777-44b6-bb6f-1c6069205c0d";
    const ID_B: &str = "142fecf9-897f-4157-9f99-f36903f9faf0";

    #[test]
    fn history_names_the_conversation_for_a_directory() {
        let home = tmp_home("hist");
        let other = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        std::fs::write(
            home.join(".claude/history.jsonl"),
            [
                history_line(1_700_000_100_000, "/work/x", ID_A),
                history_line(1_700_000_200_000, "/work/other", other),
                history_line(1_700_000_300_000, "/work/x", ID_B),
            ]
            .join("\n"),
        )
        .unwrap();

        // the newest line for this directory wins; other projects are invisible
        assert_eq!(
            history_session_for("/work/x", &home, None).as_deref(),
            Some(ID_B)
        );
        assert_eq!(
            history_session_for("/work/other", &home, None).as_deref(),
            Some(other)
        );
        assert_eq!(history_session_for("/work/absent", &home, None), None);

        // an explicit mapping beats a transcript file, which can only guess by
        // mtime (pid 0 here: no fd scan and no birth match, so the fresh-claude
        // path falls through to history vs newest-mtime)
        let proj = home.join(".claude/projects").join(claude_slug("/work/x"));
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("cccccccc-stale.jsonl"), "{}").unwrap();
        let want = format!("claude --resume {ID_B}");
        assert_eq!(
            agent_resume("claude", "claude", Some("/work/x"), &home, 0).as_deref(),
            Some(want.as_str())
        );
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_typed_prompt_cannot_forge_the_history_fields() {
        let home = tmp_home("forge");
        // the prompt is the first field on the line and is entirely user-typed:
        // someone can paste a whole fake record into it
        let forged = format!(
            "{{\"display\":\"look: \\\"project\\\":\\\"/work/x\\\",\\\"sessionId\\\":\\\"deadbeef\\\"\",\"timestamp\":1700000300000,\"project\":\"/work/other\",\"sessionId\":\"{ID_B}\"}}"
        );
        std::fs::write(home.join(".claude/history.jsonl"), forged).unwrap();
        // reading right-to-left, only the real trailing fields are ever seen
        assert_eq!(history_session_for("/work/x", &home, None), None);
        assert_eq!(
            history_session_for("/work/other", &home, None).as_deref(),
            Some(ID_B)
        );
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn an_id_older_than_the_agent_belongs_to_another_conversation() {
        let home = tmp_home("stale");
        let entry = 1_700_000_300u64;
        std::fs::write(
            home.join(".claude/history.jsonl"),
            history_line(entry * 1000, "/work/x", ID_B),
        )
        .unwrap();

        // the agent was running when that prompt was typed → its conversation
        assert_eq!(
            history_session_for("/work/x", &home, Some(entry - 10)).as_deref(),
            Some(ID_B)
        );
        // the agent started afterwards → that id is a *previous* session in the
        // same directory, so the pane restores with --continue instead
        assert_eq!(
            history_session_for("/work/x", &home, Some(entry + 10)),
            None
        );

        // the transcript scan answers to the same rule
        let proj = home.join(".claude/projects").join(claude_slug("/work/y"));
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("bbbb-new.jsonl"), "{}").unwrap();
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(
            claude_session_for("/work/y", &home, Some(now - 60)).as_deref(),
            Some("bbbb-new")
        );
        assert_eq!(claude_session_for("/work/y", &home, Some(now + 60)), None);

        // our own start time is readable and plausible — the floor is real
        let started = proc_start_unix(std::process::id()).expect("our own start time");
        assert!(started <= now, "started {started} is not after now {now}");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn open_fd_scan_binds_id_to_the_live_process() {
        // The whole point of the fd scan: the session id comes from a transcript
        // the *running* process actually holds open, not from whichever file in
        // the cwd was touched last. Prove it against our own open fd.
        let tmp = std::env::temp_dir().join(format!("td-fd-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let live = tmp.join("48be90b8-aaaa-bbbb-cccc-1c6069205c0d.jsonl");
        let _held = std::fs::File::create(&live).unwrap(); // keep the fd open
        let pid = std::process::id();
        assert_eq!(open_jsonl_under(pid, &tmp).as_deref(), Some(live.as_path()));
        // a different root must not match this process's fd
        assert_eq!(open_jsonl_under(pid, Path::new("/nonexistent")), None);
        // a dead/unknown pid yields nothing (callers fall back to the mtime scan)
        assert_eq!(open_jsonl_under(0, &tmp), None);
        drop(_held);
        std::fs::remove_dir_all(&tmp).ok();
    }

    /// What `claude_transcript_follows_the_panes_own_session_not_newest` used to
    /// assert, inverted. That test pinned BOTH halves of the old resolver: follow
    /// the pane's own id when it has one, and take the directory's newest file
    /// when it does not — and the second half is the defect. The id half now
    /// lives in [`declared_session`], and the fallback half has no function left
    /// to test because it has no caller left to serve.
    #[test]
    fn the_newest_file_in_a_directory_is_nobody_s_session() {
        let tmp = std::env::temp_dir().join(format!("td-tx-{}", std::process::id()));
        let proj = tmp.join(".claude/projects").join(claude_slug("/work/y"));
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("aaaa-mine.jsonl"), "{}").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(proj.join("bbbb-newer.jsonl"), "{}").unwrap();
        // The scan still exists — the fleet resolver needs a directory listing —
        // but nothing turns it into "this pane's conversation" any more.
        assert!(newest_jsonl(&proj).is_some_and(|p| p.ends_with("bbbb-newer.jsonl")));
        // A claim, on the other hand, is still followed exactly.
        assert_eq!(
            declared_session(0, Some("/work/y"), "claude --resume aaaa-mine", &tmp).as_deref(),
            Some("aaaa-mine"),
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn atomic_write_replaces_not_truncates() {
        let tmp = std::env::temp_dir().join(format!("td-atomic-{}.toml", std::process::id()));
        write_atomic(&tmp, "first").unwrap();
        write_atomic(&tmp, "second").unwrap();
        assert_eq!(std::fs::read_to_string(&tmp).unwrap(), "second");
        std::fs::remove_file(&tmp).unwrap();
    }

    #[test]
    fn writers_of_one_path_at_once_all_succeed_and_leave_nothing_behind() {
        let dir = std::env::temp_dir().join(format!("td-atomic-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("one.toml");
        const WRITERS: usize = 8;
        let gate = std::sync::Barrier::new(WRITERS);
        let failed = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for n in 0..WRITERS {
                let (gate, path, failed) = (&gate, &path, &failed);
                scope.spawn(move || {
                    for _ in 0..8 {
                        gate.wait();
                        if let Err(e) = write_atomic(path, &n.to_string().repeat(4096)) {
                            failed.lock().unwrap().push(e.to_string());
                        }
                    }
                });
            }
        });
        assert_eq!(failed.into_inner().unwrap(), Vec::<String>::new());
        let left = std::fs::read_to_string(&path).unwrap();
        assert_eq!(left.len(), 4096);
        assert!(
            left.bytes().all(|b| b == left.as_bytes()[0]),
            "two writes mixed"
        );
        // A write that cannot land clears its staging file too.
        let blocked = dir.join("folder");
        std::fs::create_dir_all(blocked.join("full")).unwrap();
        assert!(write_atomic(&blocked, "x").is_err());
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["folder", "one.toml"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_is_a_link_is_written_through() {
        let dir = crate::testsync::Scratch::new("atomic-link");
        let (theirs, link) = (dir.path().join("dotfiles.toml"), dir.path().join("a.toml"));
        std::fs::write(&theirs, "old").unwrap();
        std::os::unix::fs::symlink(&theirs, &link).unwrap();
        write_atomic(&link, "new").unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "new");
        // One that leads nowhere has nothing to write through.
        std::fs::remove_file(&theirs).unwrap();
        write_atomic(&link, "again").unwrap();
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "again");
    }

    #[test]
    fn state_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        // it holds cwd history + agent session ids — must never be world-readable
        let tmp = std::env::temp_dir().join(format!("td-perm-{}.toml", std::process::id()));
        write_atomic(&tmp, "secret cwds").unwrap();
        let mode = std::fs::metadata(&tmp).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "state file must be 0600, got {mode:o}");
        std::fs::remove_file(&tmp).unwrap();
    }
}

// ---------------------------------------------------------------- probe ----
// td-send forensics: given the pid of a tile's shell (or the tile's direct
// child), work out what is actually running in it and whether TD could re-run
// it faithfully. Read-only /proc work — no ptrace, no PTY fds (we don't own
// them); tpgid from stat is the kernel telling us the foreground group.

/// What a probed tile is running, by migration class.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProbeKind {
    /// An idle shell prompt — faithful: reopen at cwd.
    Idle,
    /// A resumable agent (claude/codex) — faithful: re-run the resume line.
    Agent,
    /// A tmux client attached (or `new -A`) to a session — faithful: re-attach.
    Tmux,
    /// Anything else in the foreground (vim, htop…) — NOT faithful; refuse.
    Other,
}

impl ProbeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProbeKind::Idle => "idle",
            ProbeKind::Agent => "agent",
            ProbeKind::Tmux => "tmux",
            ProbeKind::Other => "other",
        }
    }
}

pub struct ProbeReport {
    pub shell_pid: u32,
    pub fg_pid: u32,
    pub kind: ProbeKind,
    pub comm: String,
    pub cwd: Option<String>,
    pub cmdline: String,
    pub resume: Option<String>,
}

/// The numeric field `idx` positions after the comm in a /proc stat line
/// (state=1, ppid=2, pgrp=3, session=4, tty_nr=5, tpgid=6). comm may contain
/// spaces and parens ("tmux: client"), so split after the LAST ')'.
fn stat_field_after_comm(stat: &str, idx: usize) -> Option<i64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(idx - 1)?.parse().ok()
}

/// Shells whose bare prompt makes a tile "idle" (faithfully reopenable).
fn is_shell_comm(comm: &str) -> bool {
    matches!(
        comm,
        "bash" | "zsh" | "fish" | "sh" | "dash" | "nu" | "nushell"
    )
}

/// A tmux invocation that re-runs faithfully: an attach (any spelling) or a
/// `new-session -A`. A bare `tmux` would mint a NEW session — not faithful.
fn tmux_attach_shaped(cmdline: &str) -> bool {
    let mut t = cmdline.split_whitespace();
    if t.next().map(|w| w.rsplit('/').next().unwrap_or(w)) != Some("tmux") {
        return false;
    }
    let words: Vec<&str> = t.collect();
    let attach = words
        .iter()
        .any(|w| matches!(*w, "attach" | "attach-session" | "a" | "at"));
    let new_a = (words.contains(&"new-session") || words.contains(&"new")) && words.contains(&"-A");
    attach || new_a
}

/// Classify a foreground process for migration. Pure — tested without /proc.
/// The agent check runs first: a derived resume line is the strongest evidence
/// and holds whether the agent sits in a shell or IS the tile's direct child.
fn classify(
    fg_is_probed_group: bool,
    comm: &str,
    cmdline: &str,
    resume: Option<&str>,
) -> ProbeKind {
    if resume.is_some() {
        return ProbeKind::Agent;
    }
    if comm.starts_with("tmux") && tmux_attach_shaped(cmdline) {
        return ProbeKind::Tmux;
    }
    if fg_is_probed_group && is_shell_comm(comm) {
        return ProbeKind::Idle;
    }
    ProbeKind::Other
}

/// Probe someone else's terminal by its shell (or direct-child) pid.
pub fn probe_external(shell_pid: u32, home: &Path) -> Result<ProbeReport, String> {
    let stat = proc_read(shell_pid, "stat");
    if stat.is_empty() {
        return Err(format!("no such process: {shell_pid}"));
    }
    let pgrp = stat_field_after_comm(&stat, 3).ok_or("unreadable stat (pgrp)")?;
    let tpgid = stat_field_after_comm(&stat, 6).ok_or("unreadable stat (tpgid)")?;
    if tpgid <= 0 {
        return Err(format!(
            "pid {shell_pid} has no controlling terminal (tpgid {tpgid})"
        ));
    }
    let fg_pid = tpgid as u32;
    let comm = proc_read(fg_pid, "comm").trim().to_string();
    if comm.is_empty() {
        return Err(format!("foreground group {fg_pid} vanished mid-probe"));
    }
    let words = proc_words(fg_pid);
    let cwd = proc_cwd(fg_pid).or_else(|| proc_cwd(shell_pid));
    let resume = agent_resume(&comm, &words, cwd.as_deref(), home, fg_pid);
    let kind = classify(tpgid == pgrp, &comm, &words, resume.as_deref());
    Ok(ProbeReport {
        shell_pid,
        fg_pid,
        kind,
        comm,
        cwd,
        cmdline: proc_cmdline(fg_pid),
        resume,
    })
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    #[test]
    fn stat_fields_survive_hostile_comms() {
        // pid (comm-with-spaces-and-parens) state ppid pgrp session tty tpgid
        let stat = "4242 (a) b) (c)) S 100 4300 4242 34823 4400 4194304";
        assert_eq!(stat_field_after_comm(stat, 2), Some(100)); // ppid
        assert_eq!(stat_field_after_comm(stat, 3), Some(4300)); // pgrp
        assert_eq!(stat_field_after_comm(stat, 6), Some(4400)); // tpgid
        assert_eq!(stat_field_after_comm("garbage no parens", 6), None);
    }

    #[test]
    fn tmux_reruns_only_when_attach_shaped() {
        assert!(tmux_attach_shaped("tmux attach -t rec"));
        assert!(tmux_attach_shaped("/usr/bin/tmux a"));
        assert!(tmux_attach_shaped("tmux new-session -A -s main"));
        assert!(!tmux_attach_shaped("tmux"));
        assert!(!tmux_attach_shaped("tmux new-session -s fresh"));
        assert!(!tmux_attach_shaped("vim tmux.conf"));
    }

    #[test]
    fn migration_classes_are_conservative() {
        assert_eq!(classify(true, "bash", "bash", None), ProbeKind::Idle);
        assert_eq!(classify(true, "zsh", "-zsh", None), ProbeKind::Idle);
        // an agent wins regardless of grouping — the resume line is the evidence
        assert_eq!(
            classify(
                false,
                "claude",
                "claude --resume abc",
                Some("claude --resume abc")
            ),
            ProbeKind::Agent
        );
        // tmux client comm is truncated ("tmux: client"): prefix match + shape
        assert_eq!(
            classify(false, "tmux: client", "tmux attach -t rec", None),
            ProbeKind::Tmux
        );
        // vim in the foreground must never be "faithful"
        assert_eq!(
            classify(false, "vim", "vim notes.md", None),
            ProbeKind::Other
        );
        // a shell that is NOT the foreground group (stopped-job weirdness) stays Other
        assert_eq!(classify(false, "bash", "bash", None), ProbeKind::Other);
    }
}

#[cfg(test)]
mod ledger_tests {
    use super::*;

    fn tmp_home(tag: &str) -> crate::testsync::Scratch {
        crate::testsync::Scratch::new(&format!("ledger-{tag}"))
    }

    fn write_ledger(home: &Path, pid: u32, sid: &str) {
        let dir = ledger_dir(home);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{pid}.json")),
            format!(r#"{{"session_id":"{sid}","pid":{pid},"ts":1}}"#),
        )
        .unwrap();
    }

    const ID: &str = "11111111-2222-3333-4444-555555555555";

    #[test]
    fn ledger_id_wins_over_every_forensic_source() {
        let home = tmp_home("wins");
        write_ledger(&home, 4242, ID);
        let r = agent_resume("claude", "claude", Some("/tmp/proj"), &home, 4242).unwrap();
        assert_eq!(r, format!("claude --resume {ID}"));
    }

    #[test]
    fn a_forged_ledger_id_never_reaches_a_shell() {
        let home = tmp_home("forged");
        write_ledger(&home, 4242, "$(rm -rf ~)");
        let r = agent_resume("claude", "claude", None, &home, 4242).unwrap();
        // the forged id is rejected and the chain falls through to --continue
        assert_eq!(r, "claude --continue");
    }

    #[test]
    fn a_missing_ledger_leaves_forensics_unchanged() {
        let home = tmp_home("gone");
        let r = agent_resume("claude", "claude", None, &home, 4242).unwrap();
        assert_eq!(r, "claude --continue");
    }

    #[test]
    fn recorded_cli_flags_ride_the_resume() {
        let home = tmp_home("flags");
        write_ledger(&home, 7, ID);
        let r = agent_resume(
            "claude",
            "claude --permission-mode plan --dangerously-skip-permissions",
            None,
            &home,
            7,
        )
        .unwrap();
        assert_eq!(
            r,
            format!("claude --resume {ID} --permission-mode plan --dangerously-skip-permissions")
        );
    }

    #[test]
    fn hostile_flag_values_are_dropped_sane_ones_carried() {
        assert_eq!(
            carried_flags("claude --model claude-opus-4.5"),
            " --model claude-opus-4.5"
        );
        assert_eq!(carried_flags("claude --permission-mode $(evil)"), "");
        assert_eq!(carried_flags("claude --permission-mode"), "");
        assert_eq!(carried_flags("claude --resume abc"), "");
        // the effort a pane was launched at is a flag, not conversation state,
        // so a resume that drops it comes back thinking at a different level
        assert_eq!(carried_flags("claude --effort max"), " --effort max");
        assert_eq!(carried_flags("claude --effort $(evil)"), "");
        assert_eq!(carried_flags("codex"), "");
    }
}
