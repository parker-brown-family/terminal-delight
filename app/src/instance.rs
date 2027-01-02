//! Which saved session this window owns.
//!
//! Terminal Delight used to persist exactly one session: the first window wrote
//! `~/.config/terminal-delight/state.toml`, and every later launch opened a
//! throwaway scratch window that restored nothing and saved nothing. On a tiling
//! compositor that is the wrong unit of work. You keep a window per *workspace*
//! — one for the client, one for the tooling — and under the old rule every
//! window but the first was disposable, silently holding agents that no restart
//! could bring back.
//!
//! Identity is a **session id**: a stable handle TD owns (`1`, `2`, `work`),
//! never a property of the desktop. Each id owns `sessions/<id>.toml`, and
//! ownership is a kernel-held `flock` on `sessions/<id>.lock` — one live window
//! per session, every other window a scratch terminal. The lock lives on the
//! open file description, so the kernel drops it however the process dies; a
//! SIGKILL can never leave a session looking occupied.
//!
//! The first cut of this keyed sessions to *the Hyprland workspace the window was
//! born on*, which read well and failed badly: the key recorded birth while the
//! user reasons about location. Open on workspace 2, drag the window to 1, close
//! it there, reopen from there — and you got a stranger, because the session you
//! wanted was filed under a number you had left behind an hour ago. Workspaces
//! are switched, moved between, and renamed for reasons that have nothing to do
//! with sessions; ambient, user-mutable state makes a poor primary key.
//!
//! So launch *adopts* rather than invents: [`resolve_session`] takes the
//! most-recently-saved session nobody is holding, which is what "reopen my
//! terminal" has always meant. The workspace survives only as a **ranking hint**
//! — a session records where it was last saved, and a cold launch prefers the one
//! last seen here. Ambient data is fine for breaking ties and poison for naming
//! things, so a move or a rename now costs you a slightly different session
//! instead of all of them.
//!
//! std + libc only — no gpui — so all of it stays unit-testable.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// The key used off Hyprland, and by anything that cannot name a workspace —
/// one session, exactly like every version before this one.
pub const DEFAULT_KEY: &str = "default";

/// A session id is only ever this many characters of filename.
const KEY_MAX: usize = 64;

/// How far [`fresh_session`] will count before giving up and opening a scratch
/// window. Far past any real desktop; it exists so the search always terminates.
const MAX_SESSIONS: usize = 1024;

/// How long to wait on the compositor before falling back to [`DEFAULT_KEY`].
/// The socket is local and answers in microseconds; this exists purely so a
/// wedged compositor cannot hang the window open.
const IPC_TIMEOUT: Duration = Duration::from_millis(250);

/// How long [`current_workspace`] trusts its last answer. Long enough that a
/// burst of saves costs one round trip, short enough that dragging a window to
/// another workspace is recorded almost immediately.
const WORKSPACE_TTL: Duration = Duration::from_secs(2);

// ---- process-wide binding ----

struct Bound {
    key: String,
    /// The ownership claim. Parked here for the life of the process because
    /// dropping the `File` closes the fd and releases the flock — which would
    /// hand the workspace away while our window is still on screen. Behind a
    /// mutex so [`release`] can drop it early at quit-start.
    lock: Mutex<Option<File>>,
}

static BOUND: OnceLock<Bound> = OnceLock::new();

/// Set by [`release`] at quit-start; read by the save path. Separate from the
/// lock so persistence is disarmed even when this process never held one.
static RELEASED: AtomicBool = AtomicBool::new(false);

/// Bind this process to `key`, holding `lock` open for the rest of the run.
/// Called once, from `main`, before any state is read or written.
pub fn bind(key: String, lock: Option<File>) {
    let _ = BOUND.set(Bound {
        key,
        lock: Mutex::new(lock),
    });
}

/// Release the ownership claim NOW, ahead of process exit. Wired to quit-start
/// (`on_app_quit` runs before the slow PTY/GPU teardown that keeps a closing
/// process alive for seconds), so a close → immediate reopen on the same
/// workspace re-claims the session and restores, instead of finding the dying
/// window still holding the lock and booting as a scratch terminal.
pub fn release() {
    // ORDER MATTERS. Disarm persistence BEFORE dropping the lock, never after:
    // between the two there is a window in which the session is claimable by a
    // new window while this dying process still believes it may write. A
    // periodic save landing in that window overwrites state the new owner has
    // already adopted — the corpse clobbering its successor.
    //
    // Before #195 the victim was always the same workspace, which made it look
    // like a niche race. Now that any window can adopt any free session, the
    // victim is whoever adopted next. Guarded by
    // `release_disarms_persistence_before_it_frees_the_lock`.
    RELEASED.store(true, Ordering::SeqCst);
    if let Some(b) = BOUND.get() {
        if let Ok(mut lock) = b.lock.lock() {
            let _ = lock.take();
        }
    }
}

/// True once [`release`] has run. This process has given its session up and must
/// not write to it again — the save path checks this before persisting.
pub fn released() -> bool {
    RELEASED.load(Ordering::SeqCst)
}

/// The session key this process was bound to (before `bind`, and in tests, the
/// default — so every path helper stays usable without a compositor).
pub fn key() -> &'static str {
    BOUND.get().map(|b| b.key.as_str()).unwrap_or(DEFAULT_KEY)
}

// ---- paths ----

/// THE config root, for every module. `$XDG_CONFIG_HOME/terminal-delight` when
/// that is set, else `~/.config/terminal-delight`.
///
/// This used to be derived independently in five places — `instance`, `theme`,
/// `plugins` and `dirlogo` each hardcoded `~/.config`, while `bell` alone
/// honoured `XDG_CONFIG_HOME`. On a box that sets XDG_CONFIG_HOME the bell
/// sounds and everything else lived in different directories, and every future
/// config bug had five sites to be wrong in. One accessor, one answer.
pub fn config_dir() -> PathBuf {
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(x).join("terminal-delight");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config/terminal-delight")
}

fn sessions_dir_in(config: &Path) -> PathBuf {
    config.join("sessions")
}

fn state_file_in(config: &Path, key: &str) -> PathBuf {
    sessions_dir_in(config).join(format!("{key}.toml"))
}

fn lock_file_in(config: &Path, key: &str) -> PathBuf {
    sessions_dir_in(config).join(format!("{key}.lock"))
}

/// Where this window reads and writes its layout.
pub fn state_path() -> PathBuf {
    state_file_in(&config_dir(), key())
}

/// The single state file every version before per-workspace sessions wrote.
pub fn legacy_state_path() -> PathBuf {
    config_dir().join("state.toml")
}

// ---- key resolution ----

/// A workspace name becomes a filename, so keep it to characters that cannot
/// walk out of the sessions directory: Hyprland's own `special:magic` lands as
/// `special-magic`, and a name of nothing but separators falls back to the
/// default rather than producing an empty filename.
pub fn sanitize_key(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .take(KEY_MAX)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.chars().all(|c| c == '-') {
        DEFAULT_KEY.to_string()
    } else {
        cleaned
    }
}

/// The focused workspace, used only to choose a session at launch.
pub fn current_workspace() -> Option<String> {
    static CACHE: OnceLock<Mutex<Option<Cached>>> = OnceLock::new();
    cached_workspace(&CACHE, || hypr_active_workspace().map(|w| sanitize_key(&w)))
}

/// The workspace containing this process's window. Focus elsewhere must not
/// change a session's restore hint. An absent or ambiguous window stays unknown.
pub fn window_workspace() -> Option<String> {
    static CACHE: OnceLock<Mutex<Option<Cached>>> = OnceLock::new();
    cached_workspace(&CACHE, || {
        workspace_for_window(&hypr_reply("j/clients")?, std::process::id())
    })
}

/// Cache each kind of workspace independently: launch focus is not window location.
fn cached_workspace(
    cache: &OnceLock<Mutex<Option<Cached>>>,
    ask: impl Fn() -> Option<String>,
) -> Option<String> {
    let cell = cache.get_or_init(|| Mutex::new(None));
    // A poisoned cache is not worth a panic over a tie-break hint: just ask.
    let Ok(mut slot) = cell.lock() else {
        return ask();
    };
    if let Some(hit) = slot.as_ref() {
        if hit.at.elapsed() < WORKSPACE_TTL {
            return hit.value.clone();
        }
    }
    let value = ask();
    *slot = Some(Cached {
        value: value.clone(),
        at: Instant::now(),
    });
    value
}

/// The last answer the compositor gave, and when it gave it.
struct Cached {
    value: Option<String>,
    at: Instant,
}

/// `$TD_SESSION`, if it names anything. The escape hatch that reaches any session
/// from any workspace — precedence #1 everywhere it appears.
fn explicit_session() -> Option<String> {
    std::env::var("TD_SESSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| sanitize_key(&s))
}

/// The key a *scratch* window borrows to read a theme from. It never writes, so
/// this only has to name a session whose look is the right one to inherit: the
/// session it was torn off from, which is the most recently saved one — held or
/// not. Ranking (rather than the old workspace number) is what keeps a tear-off
/// looking like its parent now that ids are not workspaces.
pub fn resolve_key() -> String {
    theme_key_in(
        &config_dir(),
        explicit_session().as_deref(),
        current_workspace().as_deref(),
    )
}

/// `explicit` and `here` are passed in rather than read from the environment —
/// the same discipline [`resolve_session_in`] follows, and for the same reason.
/// Reading `$TD_SESSION` in here made the tests non-hermetic in the one place it
/// matters most: TD exports `TD_SESSION` into every pane it opens, so running
/// `cargo test` INSIDE Terminal Delight resolved every key to the developer's
/// live session and two tests failed. They passed in CI, which has no TD_SESSION
/// — a green pipeline hiding a red desk. Guarded by
/// `the_theme_key_ignores_the_ambient_td_session_env`.
fn theme_key_in(config: &Path, explicit: Option<&str>, here: Option<&str>) -> String {
    explicit
        .map(str::to_string)
        .or_else(|| rank(scan_sessions(config), here).into_iter().next())
        .unwrap_or_else(|| DEFAULT_KEY.to_string())
}

// ---- session resolution ----

/// A saved session nobody has claimed yet — what a cold launch ranks, then tries
/// to take.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    id: String,
    /// The state file's mtime: how "most recent" is decided.
    saved: SystemTime,
    /// Where this session was last saved, if it recorded it. A hint, never an id.
    workspace: Option<String>,
    /// Panes the session holds, if it recorded them. `None` on files written
    /// before the field existed — counted as substantial, never demoted.
    panes: Option<usize>,
}

impl Candidate {
    /// A session worth preferring over a throwaway one. A single pane is what a
    /// "open a terminal, run one command, close it" window leaves behind; more
    /// than that is work someone arranged. Unknown (a pre-field file) counts as
    /// substantial — a session that predates the field must not be demoted by it.
    fn substantial(&self) -> bool {
        self.panes.is_none_or(|p| p > 1)
    }
}

/// Which session this window opens, and the claim that makes it ours:
///  1. `$TD_SESSION` — an explicit name, and the escape hatch for reaching any
///     session from anywhere. Honoured even if it names nothing yet.
///  2. the most-recently-saved session nobody is holding, preferring one last
///     saved on `here` when several are free.
///  3. a fresh id, when every saved session is live (or there are none).
pub fn resolve_session() -> (String, Claim) {
    resolve_session_in(
        &config_dir(),
        explicit_session().as_deref(),
        current_workspace().as_deref(),
    )
}

/// `explicit` and `here` are passed in rather than read from the environment, so
/// every branch of the precedence order is reachable from a test.
fn resolve_session_in(
    config: &Path,
    explicit: Option<&str>,
    here: Option<&str>,
) -> (String, Claim) {
    if let Some(id) = explicit {
        let claim = claim_in(config, id);
        return (id.to_string(), claim);
    }
    adopt_or_fresh(config, here)
}

/// Steps 2 and 3 of [`resolve_session`].
fn adopt_or_fresh(config: &Path, here: Option<&str>) -> (String, Claim) {
    for id in rank(scan_sessions(config), here) {
        let claim = claim_in(config, &id);
        if claim.owned {
            return (id, claim);
        }
    }
    fresh_session(config)
}

/// Every saved session on disk. Only `<id>.toml` counts: the sibling `.tmp`,
/// `.last-good` and hand-made rescue copies are not sessions and must never be
/// adopted as one.
fn scan_sessions(config: &Path) -> Vec<Candidate> {
    let Ok(entries) = std::fs::read_dir(sessions_dir_in(config)) else {
        return vec![];
    };
    entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension()? != "toml" {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let saved = e.metadata().ok()?.modified().ok()?;
            let body = std::fs::read_to_string(&path).ok();
            let workspace = body
                .as_deref()
                .and_then(|b| toml_top_level_string(b, "last_workspace"));
            let panes = body
                .as_deref()
                .and_then(|b| toml_top_level_usize(b, "panes"));
            Some(Candidate {
                id,
                saved,
                workspace,
                panes,
            })
        })
        .collect()
}

/// Adoption order: this workspace first, then SUBSTANTIAL sessions, then newest.
/// Ties break on the id so the order is total and the tests cannot flake on two
/// files sharing a timestamp.
///
/// The substantial rule exists because recency alone gets bulldozed. Open a
/// second window to run one command, close it, and that one-pane session is now
/// the most recently saved — so the next launch adopts IT and the twelve-tab
/// session you actually work in becomes reachable only by knowing `$TD_SESSION`
/// exists. A throwaway must never displace arranged work.
///
/// It is deliberately a CLASS test, not "biggest wins": among real sessions
/// recency still decides, so today's work beats last week's. Ranking purely on
/// size would make a session you abandoned permanently sticky.
fn rank(mut cands: Vec<Candidate>, here: Option<&str>) -> Vec<String> {
    cands.sort_by(|a, b| {
        let mine = |c: &Candidate| here.is_some() && c.workspace.as_deref() == here;
        mine(b)
            .cmp(&mine(a))
            .then_with(|| b.substantial().cmp(&a.substantial()))
            .then_with(|| b.saved.cmp(&a.saved))
            .then_with(|| a.id.cmp(&b.id))
    });
    cands.into_iter().map(|c| c.id).collect()
}

/// The lowest unused ordinal, claimed. Bounded because a machine with a thousand
/// live sessions is a bug report, not a workflow — and an unbounded search here
/// would hang the window open.
fn fresh_session(config: &Path) -> (String, Claim) {
    for n in 1..=MAX_SESSIONS {
        let id = n.to_string();
        if state_file_in(config, &id).exists() {
            continue;
        }
        let claim = claim_in(config, &id);
        if claim.owned {
            return (id, claim);
        }
    }
    // Every ordinal is spoken for: open as a scratch window rather than fight.
    (
        DEFAULT_KEY.to_string(),
        Claim {
            owned: false,
            lock: None,
        },
    )
}

/// Pull `key = "value"` out of the top-level table of a TOML file, stopping at
/// the first `[table]` header so a pane's own `last_workspace` could never be
/// mistaken for the session's. Hand-rolled for the same reason [`json_string`]
/// is: one string of one file does not earn a parser in the boot path.
/// A top-level integer, read the same cheap way as [`toml_top_level_string`] —
/// scan_sessions runs on every launch and must not deserialise whole sessions.
fn toml_top_level_usize(src: &str, key: &str) -> Option<usize> {
    for line in src.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            return None;
        }
        let Some(rest) = line.strip_prefix(key) else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        return rest.trim().parse().ok();
    }
    None
}

fn toml_top_level_string(src: &str, key: &str) -> Option<String> {
    for line in src.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            return None;
        }
        let Some(rest) = line.strip_prefix(key) else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start().strip_prefix('"')?;
        return rest.find('"').map(|end| rest[..end].to_string());
    }
    None
}

// ---- ownership ----

/// The outcome of claiming a session key: whether this window owns the saved
/// session, and the lock file whose open fd is what makes that true.
pub struct Claim {
    pub owned: bool,
    pub lock: Option<File>,
}

/// Take ownership of `key`'s saved session, or report it taken.
///
/// `flock`, not a pid file: the kernel releases it when the last fd on the open
/// file description closes, so a crash, an OOM kill, or a compositor restart can
/// never strand a workspace. A config directory we cannot even create means
/// persistence is broken for everyone, and a normal window is still better than
/// a scratch one, so that case claims ownership without a lock to show for it.
pub fn claim_in(config: &Path, key: &str) -> Claim {
    // FAIL CLOSED. This used to return `owned: true, lock: None` when the lock
    // could not be arbitrated, on the reasoning that a normal window beats a
    // scratch one. That trade is wrong: an unarbitrated claim is indistinguishable
    // from a real one, so TWO windows can both believe they own a session and
    // both resume its agents — two Claude processes on one conversation, both
    // billing, both writing. A scratch window is an annoyance you can see; a
    // duplicated agent is a cost you find out about later.
    //
    // #195 widened the exposure: adoption walks a list of candidates, so a launch
    // now makes several claim attempts where it used to make one.
    let unarbitrated = |why: &str| {
        eprintln!(
            "terminal-delight: cannot arbitrate ownership of session '{key}' ({why}); \
             opening a scratch window rather than risk two windows owning it. \
             State will not be saved."
        );
        Claim {
            owned: false,
            lock: None,
        }
    };
    if DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(sessions_dir_in(config))
        .is_err()
    {
        return unarbitrated("sessions directory is not creatable");
    }
    let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock_file_in(config, key))
    else {
        return unarbitrated("lock file is not openable");
    };
    // A look (`lock_held_in`) shares the lock for an instant, and that is enough
    // to refuse a claim. If a look of our own gets in, nobody owns the session
    // and the claim tries again. The second is only so that it always ends.
    let give_up = Instant::now() + Duration::from_secs(1);
    while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        if lock_held_in(config, key) || Instant::now() > give_up {
            return Claim {
                owned: false,
                lock: None,
            };
        }
        std::thread::sleep(Duration::from_micros(200));
    }
    // Purely so `cat sessions/2.lock` names the window holding the workspace.
    let _ = file.set_len(0);
    let _ = writeln!(file, "{}", std::process::id());
    Claim {
        owned: true,
        lock: Some(file),
    }
}

/// One-time upgrade from the single-session era: the old `state.toml` becomes
/// whichever session claims it first. The `rename` *is* the claim — atomic, so
/// two windows starting together cannot both inherit it, and nothing is left
/// behind for a third to adopt later.
pub fn adopt_legacy(legacy: &Path, dest: &Path) -> bool {
    if dest.exists() || !legacy.exists() {
        return false;
    }
    if let Some(dir) = dest.parent() {
        let _ = DirBuilder::new().recursive(true).mode(0o700).create(dir);
    }
    std::fs::rename(legacy, dest).is_ok()
}

/// Where every single-session build parked its machine-global master lock.
/// Probed — never kept — during the legacy upgrade: a held lock means a
/// pre-upgrade window is LIVE, still treating `state.toml` as its working
/// state and still holding the agents recorded in it.
fn legacy_master_lock_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("terminal-delight-master.lock")
}

/// True while a pre-upgrade (single-session) window is still running. Adopting
/// `state.toml` under a live master would resurrect every agent that window is
/// still running — one conversation, two processes burning tokens — and the
/// master rewrites the file on its next save anyway, re-arming the same trap
/// for the next launch. So the upgrade simply waits: once the old window
/// exits, its final save lands in `state.toml` and the next launch adopts it.
pub fn legacy_master_live() -> bool {
    legacy_master_live_at(&legacy_master_lock_path())
}

fn legacy_master_live_at(path: &Path) -> bool {
    let Ok(file) = OpenOptions::new().write(true).open(path) else {
        return false; // no lock file → no pre-upgrade window ever ran here
    };
    // Non-blocking probe. Success takes the lock for the lifetime of this fd —
    // dropping `file` at return releases it untouched, so the probe can never
    // steal a workspace from anyone.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

// ---- Hyprland IPC ----

/// Ask the compositor which workspace is active. Hyprland answers on a unix
/// socket under its instance signature, so this needs no `hyprctl` on PATH and
/// puts no subprocess in the boot path.
fn hypr_active_workspace() -> Option<String> {
    json_string(&hypr_reply("j/activeworkspace")?, "name")
}

fn hypr_reply(command: &str) -> Option<String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok();
    socket_candidates(&sig, runtime.as_deref())
        .into_iter()
        .find_map(|sock| request(&sock, command))
}

/// Read only the owning window's workspace, never another window's title or
/// the active-workspace response. More than one match cannot identify a window.
fn workspace_for_window(reply: &str, pid: u32) -> Option<String> {
    let clients: Vec<serde_json::Value> = serde_json::from_str(reply).ok()?;
    let mut windows = clients
        .iter()
        .filter(|client| client.get("pid").and_then(|v| v.as_u64()) == Some(u64::from(pid)));
    let window = windows.next()?;
    if windows.next().is_some() {
        return None;
    }
    let name = window.get("workspace")?.get("name")?.as_str()?;
    (!name.is_empty()).then(|| sanitize_key(name))
}

/// Hyprland ≥0.40 keeps its sockets under `$XDG_RUNTIME_DIR/hypr/<sig>/`; older
/// builds used `/tmp/hypr/<sig>/`. Try the current layout first.
fn socket_candidates(sig: &str, runtime: Option<&str>) -> Vec<PathBuf> {
    let mut out = vec![];
    if let Some(rt) = runtime.filter(|r| !r.is_empty()) {
        out.push(Path::new(rt).join("hypr").join(sig).join(".socket.sock"));
    }
    out.push(Path::new("/tmp/hypr").join(sig).join(".socket.sock"));
    out
}

/// One request/response on the compositor's control socket. Hyprland closes the
/// connection once it has answered, which is what ends the read.
fn request(sock: &Path, cmd: &str) -> Option<String> {
    let mut stream = UnixStream::connect(sock).ok()?;
    stream.set_read_timeout(Some(IPC_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(IPC_TIMEOUT)).ok()?;
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).ok()?;
    (!reply.is_empty()).then_some(reply)
}

/// Pull `"<key>": "<value>"` out of a flat JSON reply. Hyprland puts `id` and
/// `name` first, ahead of anything user-controlled like a window title, so the
/// first match is the field we asked for — and a whole JSON dependency for one
/// string of one reply would be more machinery than it earns.
fn json_string(src: &str, key: &str) -> Option<String> {
    let after_key = src.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = src.get(after_key..)?.trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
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

// ---- hosted resolution (TD_SESSIOND) ----

/// How the resolved session is reached when a session host owns the terminals.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Route {
    /// A host is already running this session and no window is holding its
    /// panes. Attach to it: the work is still there, and the window that used
    /// to be watching it is not.
    AttachLive,
    /// Nothing is running this session. Start a host, then attach.
    SpawnHost,
}

/// A resolved hosted session: which one, and how it is reached.
///
/// No ownership claim, unlike [`resolve_session`], and that absence is the
/// point. A hosted window writes nothing — it hands its layout to the host,
/// which is the only writer — so the lock that arbitrates "who may write this
/// session's file" is not the window's to hold. The host holds its own, which
/// answers the question that does apply to it: who is serving these terminals.
///
/// The practical difference shows up when a window is killed: the kernel drops
/// whatever the window held, so a window-held lock left the session momentarily
/// unowned between the kill and the next launch, with the terminals still
/// running. Now nothing changes hands, because nothing was in the window's
/// hands.
pub struct Resolved {
    pub id: String,
    pub route: Route,
}

/// Which session a hosted window opens.
///
/// The ordering differs from [`resolve_session`] in exactly one way, and it is
/// the point of the whole feature: **a live host with nobody watching it
/// outranks the newest file on disk.** A file describes work that has stopped;
/// a host is work that is still running. After a window is killed, its host is
/// the thing that should be found — not a saved layout that would respawn
/// shells beside the ones already going.
///
///  1. `$TD_SESSION` — an explicit name still wins everything, as everywhere
///     else. Live host → attach to it; no host → start one.
///  2. any session whose host answers and reports nobody attached, best-ranked
///     first. THE kill-and-relaunch case.
///  3. the most-recently-saved session with no live host, and no window running
///     it without one → start a host for it.
///  4. a fresh id → start a host for it.
pub fn resolve_session_hosted() -> Resolved {
    resolve_hosted_in(
        &config_dir(),
        explicit_session().as_deref(),
        current_workspace().as_deref(),
        &crate::hostctl::sockets_present,
        &crate::hostctl::probe_host,
    )
}

/// The injectable core, like [`resolve_session_in`]: `hosts` lists the session
/// names with sockets and `probe` says what each one really is, so every tier
/// is reachable from a test without a host process anywhere.
pub fn resolve_hosted_in(
    config: &Path,
    explicit: Option<&str>,
    here: Option<&str>,
    hosts: &dyn Fn() -> Vec<String>,
    probe: &dyn Fn(&str) -> crate::hostctl::HostProbe,
) -> Resolved {
    if let Some(id) = explicit {
        let route = if probe(id).is_live() {
            Route::AttachLive
        } else {
            Route::SpawnHost
        };
        return Resolved {
            id: id.to_string(),
            route,
        };
    }

    // Tier 2: a running host nobody is watching, best-ranked first. Sessions
    // with a saved file rank by the same rules a cold launch has always used;
    // a host with no file yet is still a candidate, just not a preferred one —
    // it has no recorded work to prefer.
    let ranked = rank(scan_sessions(config), here);
    let live = hosts();
    let ordered = ranked
        .iter()
        .filter(|id| live.contains(id))
        .cloned()
        .chain(live.iter().filter(|id| !ranked.contains(id)).cloned())
        .collect::<Vec<_>>();
    for id in ordered {
        if !probe(&id).is_free() {
            continue;
        }
        // No claim, and no second gate: the host said nobody is watching these
        // terminals, and that is the whole question. A window that also had to
        // win a file lock would refuse to adopt a session whose lock a dead
        // window had not finished dropping — refusing to show somebody their
        // work because of a formality about a file it is not going to write.
        return Resolved {
            id,
            route: Route::AttachLive,
        };
    }

    // Tier 3: a saved session with nothing running it at all. Start one.
    //
    // "Nothing at all" is stricter than "not attachable": a host that answers
    // nothing is not an empty session, and starting a second host over its
    // socket would strand whatever it is holding. A session in that state is
    // left entirely alone until somebody looks at it.
    for id in ranked {
        let found = probe(&id);
        // A host that answers and refuses this build is the one case where a
        // live socket does not protect the session behind it: nothing here can
        // talk to it, so leaving it alone means the session is unreachable for
        // as long as it runs, and this launch opens a stranger instead. It is
        // taken, and `spawn_host` asks it to checkpoint and stand down first —
        // the approved degrade, once, per protocol bump.
        if !found.is_absent() && !found.is_skewed() {
            continue;
        }
        // No host, and still not free: a window that could not reach one is
        // running the session's terminals itself and holds its lock. A host
        // started beside it would start every agent a second time.
        if lock_held_in(config, &id) {
            continue;
        }
        return Resolved {
            id,
            route: Route::SpawnHost,
        };
    }

    // Tier 4: nothing to adopt at all. The id has to be one nothing else is
    // using — neither a saved session file nor a running/unresponsive host
    // socket that has not written its file yet.
    Resolved {
        id: fresh_hosted_id(config, &live),
        route: Route::SpawnHost,
    }
}

/// The lowest ordinal no saved session or live host socket is using.
///
/// Deliberately not [`fresh_session`], which claims as it goes: on the hosted
/// path there is nothing for a window to claim, and the arbitration that
/// matters happens when a host binds its socket.
fn fresh_hosted_id(config: &Path, live: &[String]) -> String {
    for n in 1..=MAX_SESSIONS {
        let id = n.to_string();
        if !state_file_in(config, &id).exists() && !live.iter().any(|l| l == &id) {
            return id;
        }
    }
    DEFAULT_KEY.to_string()
}

// ---- the other sessions (issue 196) ----

/// What one of this machine's other sessions is doing, as far as listing it
/// can tell without taking anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// Its host is running and no window is showing it: its terminals are
    /// still going, and opening it attaches to them.
    Idle,
    /// A saved file and no host: opening it starts one from the file.
    Saved,
    /// A window is showing it now: its host says a window is attached, or,
    /// with no host, a window running its own terminals holds the session's
    /// lock. Opening it again would take that window's panes (or start its
    /// terminals twice), so it is listed and not offered.
    InWindow,
    /// A socket that will not answer, or a host from a build this one cannot
    /// speak to. Somebody should look at it; starting a host over it would
    /// strand whatever it holds, so it is not offered either.
    Unreachable,
}

/// One session on this machine other than the one this window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherSession {
    pub id: String,
    /// When its file was last written. `None`: a running host that has not
    /// saved yet, not a session saved at the epoch.
    pub saved: Option<SystemTime>,
    /// Panes it holds: the host's count while one is running, else the
    /// file's. `None` when neither said.
    pub panes: Option<usize>,
    /// The workspace it was last saved on, if its file recorded one.
    pub workspace: Option<String>,
    pub state: SessionState,
}

impl OtherSession {
    /// Whether a new window may be started on it. Only a session nobody is
    /// showing, and only by a name `$TD_SESSION` will carry unchanged: a
    /// hand-named file whose name the sanitiser rewrites would open a
    /// different session.
    pub fn openable(&self) -> bool {
        matches!(self.state, SessionState::Idle | SessionState::Saved)
            && sanitize_key(&self.id) == self.id
    }
}

/// Every session on this machine but `current`, in the order a cold launch
/// would consider them. Reads files and asks hosts who they are; takes no
/// lock and writes nothing, so listing can never claim a session.
pub fn other_sessions() -> Vec<OtherSession> {
    other_sessions_in(
        &config_dir(),
        key(),
        current_workspace().as_deref(),
        &crate::hostctl::sockets_present,
        &crate::hostctl::probe_host,
    )
}

/// The injectable core of [`other_sessions`], shaped like
/// [`resolve_hosted_in`]: saved sessions first in [`rank`]'s order, then
/// running hosts that have no file yet.
pub fn other_sessions_in(
    config: &Path,
    current: &str,
    here: Option<&str>,
    hosts: &dyn Fn() -> Vec<String>,
    probe: &dyn Fn(&str) -> crate::hostctl::HostProbe,
) -> Vec<OtherSession> {
    let files = scan_sessions(config);
    let order = rank(files.clone(), here);
    let live = hosts();
    let ids = order
        .iter()
        .cloned()
        .chain(live.iter().filter(|id| !order.contains(id)).cloned())
        .filter(|id| id != current)
        .collect::<Vec<_>>();
    ids.into_iter()
        .filter_map(|id| {
            let file = files.iter().find(|c| c.id == id);
            let (state, host_panes) =
                session_state_in(config, &id, file.is_some(), live.contains(&id), probe)?;
            Some(OtherSession {
                saved: file.map(|c| c.saved),
                panes: host_panes.or(file.and_then(|c| c.panes)),
                workspace: file.and_then(|c| c.workspace.clone()),
                id,
                state,
            })
        })
        .collect()
}

/// What one session is doing now, and its host's pane count if one is
/// running. `None` when there is nothing to open: no saved file and no host
/// answering, which is what a socket a dead host left behind looks like.
fn session_state_in(
    config: &Path,
    id: &str,
    has_file: bool,
    has_socket: bool,
    probe: &dyn Fn(&str) -> crate::hostctl::HostProbe,
) -> Option<(SessionState, Option<usize>)> {
    use crate::hostctl::HostProbe;
    let found = if has_socket || !has_file {
        probe(id)
    } else {
        HostProbe::NoSocket
    };
    match found {
        HostProbe::Live {
            attended, panes, ..
        } => Some((
            if attended {
                SessionState::InWindow
            } else {
                SessionState::Idle
            },
            Some(panes),
        )),
        HostProbe::NoSocket if !has_file => None,
        // No host, so any window on it runs its own terminals and holds the
        // session's lock.
        HostProbe::NoSocket if lock_held_in(config, id) => Some((SessionState::InWindow, None)),
        HostProbe::NoSocket => Some((SessionState::Saved, None)),
        HostProbe::Unresponsive | HostProbe::Skewed => Some((SessionState::Unreachable, None)),
    }
}

/// Whether `id` may still be opened, asked again at the moment of opening:
/// the listing a person pressed may be seconds old, and in between another
/// window may have opened the same session.
pub fn still_openable(id: &str) -> bool {
    let config = config_dir();
    let has_file = state_file_in(&config, id).exists();
    let has_socket = crate::hostctl::sockets_present().iter().any(|s| s == id);
    session_state_in(
        &config,
        id,
        has_file,
        has_socket,
        &crate::hostctl::probe_host,
    )
    .is_some_and(|(state, _)| {
        OtherSession {
            id: id.to_string(),
            saved: None,
            panes: None,
            workspace: None,
            state,
        }
        .openable()
    })
}

/// Whether a window running its own terminals has `id`, so that a session host
/// must not be started for it. Asked by [`crate::hostctl::spawn_host`] inside
/// the spawn gate.
pub fn window_owns(id: &str) -> bool {
    lock_held_in(&config_dir(), id)
}

/// What a window that could not get a session host may do about the session.
pub enum Fallback {
    /// It is this window's to run, and the claim's lock says so to everyone who
    /// asks for as long as the window lives.
    Ours(Claim),
    /// A host came up after all, while this window waited its turn.
    HostIsUp,
    /// Another window is running it, or nobody can say that none is.
    Taken,
}

/// Take `key` for a window that is about to run the session's terminals itself,
/// because no host could be reached.
///
/// **One session, one set of terminals**: a host's, or those of the one window
/// that holds the session's lock. Until this was claimed the window held
/// nothing, its session read as free, and the next launch started every agent
/// in it a second time (issue 1651).
///
/// Decided inside the gate a host is started in ([`lock_host_spawn`]), so the
/// two cannot pass each other: whoever is second finds the other's lock, or its
/// host. `host_is_up` is asked in there.
pub fn claim_fallback(key: &str, host_is_up: impl FnOnce() -> bool) -> Fallback {
    claim_fallback_in(&config_dir(), key, host_is_up)
}

fn claim_fallback_in(config: &Path, key: &str, host_is_up: impl FnOnce() -> bool) -> Fallback {
    let _gate = lock_host_spawn_in(config, key);
    if host_is_up() {
        return Fallback::HostIsUp;
    }
    match claim_in(config, key) {
        claim if claim.owned => Fallback::Ours(claim),
        _ => Fallback::Taken,
    }
}

/// Whether some process holds `id`'s session lock, asked without keeping
/// it: the same non-blocking probe [`legacy_master_live_at`] makes, whose fd
/// is dropped at return, so the probe never takes a session from anyone. No
/// lock file means no window ever claimed it.
fn lock_held_in(config: &Path, id: &str) -> bool {
    let Ok(file) = OpenOptions::new()
        .write(true)
        .open(lock_file_in(config, id))
    else {
        return false;
    };
    // Shared, so that two looks at one moment do not see each other and both
    // answer "held". An owner has it exclusively, which a shared look still
    // fails against.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) != 0 }
}

/// The command that opens `id` in a window of its own: this build, told the
/// session by name. Everything that names THIS window (its session, its pane,
/// a scratch or seed request) is taken out, so the new window resolves `id`
/// and nothing else of ours rides along.
pub fn open_session_command(exe: &Path, id: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    for var in [
        // A window running its own terminals passes this to every pane; the
        // new window should resolve the session the way a plain launch does,
        // attaching to a host that is already running it.
        "TD_NO_SESSIOND",
        "TD_PANE_ID",
        "TD_TAG",
        "TD_SCRATCH",
        "TD_SEED_CWD",
        "TD_SEED_RESUME",
        "TD_DEMO",
        "TD_DEMO_STATE",
        crate::far::ENV_NAME,
        crate::far::ENV_DEST,
        crate::far::ENV_SESSION,
    ] {
        cmd.env_remove(var);
    }
    cmd.env("TD_SESSION", id)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd
}

/// The lock two windows contend on when both decide, at the same instant, that
/// a session needs a host.
///
/// Held across probe-spawn-wait, so the loser finds the winner's host rather
/// than starting a second one over its socket. `None` when the lock cannot be
/// arbitrated at all — a machine where the config directory is unwritable is
/// already broken in louder ways, and refusing to start a terminal over it
/// would be the wrong trade.
pub fn lock_host_spawn(key: &str) -> Option<File> {
    lock_host_spawn_in(&config_dir(), key)
}

fn lock_host_spawn_in(config: &Path, key: &str) -> Option<File> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(sessions_dir_in(config))
        .ok()?;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(sessions_dir_in(config).join(format!("{key}.hostspawn.lock")))
        .ok()?;
    // Blocking, unlike the ownership claim: the winner holds this only for as
    // long as it takes a host to answer, and the right thing for the loser to
    // do is wait and then find it.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return None;
    }
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> crate::testsync::Scratch {
        crate::testsync::Scratch::new(&format!("inst-{tag}"))
    }

    use crate::testsync::soon;

    /// A saved session on disk, aged so that "most recent" is decided rather
    /// than raced.
    fn saved(config: &Path, id: &str, panes: usize, ago: Duration) {
        let dir = sessions_dir_in(config);
        std::fs::create_dir_all(&dir).unwrap();
        let path = state_file_in(config, id);
        std::fs::write(&path, format!("panes = {panes}\nactive = 0\n")).unwrap();
        let when = std::time::SystemTime::now() - ago;
        let stamp = filetime(when);
        let times = [stamp, stamp];
        let path_c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        unsafe { libc::utimes(path_c.as_ptr(), times.as_ptr()) };
    }

    fn filetime(when: std::time::SystemTime) -> libc::timeval {
        let secs = when
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as libc::time_t;
        libc::timeval {
            tv_sec: secs,
            tv_usec: 0,
        }
    }

    fn live(session: &str, attended: bool) -> crate::hostctl::HostProbe {
        crate::hostctl::HostProbe::Live {
            proto: 1,
            session: session.to_string(),
            panes: 2,
            attended,
            host: 1234,
        }
    }

    #[test]
    fn a_running_host_nobody_is_watching_beats_the_newest_file() {
        // THE kill-and-relaunch case, and the one line of ordering that the
        // whole feature turns on. Session 3 was saved most recently, so today's
        // launch would take it — but session 2's terminals are still running
        // with nobody looking at them, and a file describes work that stopped.
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-adopt");
        saved(&config, "2", 3, Duration::from_secs(600));
        saved(&config, "3", 3, Duration::from_secs(10));

        let resolved = resolve_hosted_in(&config, None, None, &|| vec!["2".to_string()], &|id| {
            if id == "2" {
                live("2", false)
            } else {
                crate::hostctl::HostProbe::NoSocket
            }
        });
        assert_eq!(resolved.id, "2");
        assert_eq!(resolved.route, Route::AttachLive);
        // and nothing was locked to do it: the terminals are the host's, the
        // file is the host's, and this window is only being shown them.
        assert!(
            !lock_file_in(&config, "2").exists() || claim_in(&config, "2").owned,
            "a hosted window must not be holding this session's lock"
        );
    }

    #[test]
    fn a_hosted_window_leaves_the_session_lock_alone_entirely() {
        // The property #337 asked for. A window killed with -9 has the kernel
        // drop everything it held, so a window-held session lock left the
        // session momentarily unowned with its terminals still running. Nothing
        // changes hands now, because nothing was in the window's hands — and
        // the proof is that the lock is still free to take afterwards, from
        // here, without contending with anybody.
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-no-claim");
        saved(&config, "2", 4, Duration::from_secs(60));

        let resolved = resolve_hosted_in(&config, None, None, &|| vec!["2".to_string()], &|_| {
            live("2", false)
        });
        assert_eq!(resolved.id, "2");
        assert_eq!(resolved.route, Route::AttachLive);

        let after = claim_in(&config, "2");
        assert!(
            after.owned,
            "resolving a hosted session must leave its lock free"
        );
    }

    #[test]
    fn a_session_whose_lock_is_held_is_still_adoptable_when_a_host_offers_it() {
        // A dead window's lock can outlive it by a moment, and a serverless
        // window elsewhere may legitimately hold one. Neither is a reason to
        // refuse somebody the terminals a host says nobody is watching: the
        // window is not going to write that file, so the lock is not its
        // business.
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-locked");
        saved(&config, "3", 4, Duration::from_secs(60));
        let held = claim_in(&config, "3");
        assert!(held.owned, "the test needs to hold the lock");

        let resolved = resolve_hosted_in(&config, None, None, &|| vec!["3".to_string()], &|_| {
            live("3", false)
        });
        assert_eq!(resolved.id, "3", "a held lock must not hide a live host");
        assert_eq!(resolved.route, Route::AttachLive);
        drop(held);
    }

    #[test]
    fn a_host_somebody_is_already_watching_is_left_alone() {
        // Opening a second window must not take the panes off the first one.
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-attended");
        saved(&config, "2", 3, Duration::from_secs(600));

        let resolved = resolve_hosted_in(&config, None, None, &|| vec!["2".to_string()], &|_| {
            live("2", true)
        });
        assert_ne!(resolved.id, "2", "the attended session was adopted anyway");
        assert_eq!(resolved.route, Route::SpawnHost);
    }

    #[test]
    fn a_saved_session_with_no_host_gets_one_started_for_it() {
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-spawn");
        saved(&config, "4", 5, Duration::from_secs(30));
        let resolved = resolve_hosted_in(&config, None, None, &|| vec![], &|_| {
            crate::hostctl::HostProbe::NoSocket
        });
        assert_eq!(resolved.id, "4");
        assert_eq!(resolved.route, Route::SpawnHost);
    }

    #[test]
    fn nothing_saved_and_nothing_running_is_a_fresh_session() {
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-fresh");
        let resolved = resolve_hosted_in(&config, None, None, &|| vec![], &|_| {
            crate::hostctl::HostProbe::NoSocket
        });
        assert_eq!(resolved.id, "1");
        assert_eq!(resolved.route, Route::SpawnHost);
    }

    #[test]
    fn an_explicit_session_wins_every_tier_and_is_honoured_either_way() {
        // `$TD_SESSION` is the escape hatch everywhere else in this file, and
        // hosting does not change that: naming a session reaches it whether or
        // not anything is running it, and whether or not a better candidate
        // exists.
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-explicit");
        saved(&config, "9", 8, Duration::from_secs(5));

        let attaching = resolve_hosted_in(
            &config,
            Some("work"),
            None,
            &|| vec!["9".to_string()],
            &|id| {
                if id == "work" {
                    live("work", false)
                } else {
                    live("9", false)
                }
            },
        );
        assert_eq!(attaching.id, "work");
        assert_eq!(attaching.route, Route::AttachLive);

        let starting = resolve_hosted_in(&config, Some("work"), None, &|| vec![], &|_| {
            crate::hostctl::HostProbe::NoSocket
        });
        assert_eq!(starting.id, "work");
        assert_eq!(starting.route, Route::SpawnHost);
    }

    #[test]
    fn a_socket_that_will_not_answer_is_not_adopted() {
        // Unknown is not free. A host in a state nobody can talk to must not be
        // treated as an empty session and taken over — and must not be treated
        // as absent either, which is what would start a second host beside it.
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-wedged");
        saved(&config, "2", 4, Duration::from_secs(60));
        let resolved = resolve_hosted_in(&config, None, None, &|| vec!["2".to_string()], &|_| {
            crate::hostctl::HostProbe::Unresponsive
        });
        assert_ne!(
            resolved.id, "2",
            "a session whose host will not speak was adopted"
        );
        // and no second host is started over the wedged one either
        assert_eq!(resolved.route, Route::SpawnHost);
        assert_eq!(resolved.id, "1", "a fresh session, not the wedged one");
    }

    #[test]
    fn a_host_with_no_saved_file_is_still_a_candidate() {
        // A session started and never saved is still running terminals. It
        // ranks below sessions with recorded work, and above nothing.
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-unsaved");
        let resolved = resolve_hosted_in(&config, None, None, &|| vec!["7".to_string()], &|_| {
            live("7", false)
        });
        assert_eq!(resolved.id, "7");
        assert_eq!(resolved.route, Route::AttachLive);
    }

    #[test]
    fn fresh_hosted_id_skips_live_and_unresponsive_hosts_without_state_files() {
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-unsaved-attended");
        let resolved = resolve_hosted_in(&config, None, None, &|| vec!["1".to_string()], &|id| {
            if id == "1" {
                live("1", true)
            } else {
                crate::hostctl::HostProbe::NoSocket
            }
        });
        assert_eq!(
            resolved.id, "2",
            "must not hand back an attended live host's id before its .toml exists"
        );
        assert_eq!(resolved.route, Route::SpawnHost);

        let wedged = resolve_hosted_in(&config, None, None, &|| vec!["1".to_string()], &|id| {
            if id == "1" {
                crate::hostctl::HostProbe::Unresponsive
            } else {
                crate::hostctl::HostProbe::NoSocket
            }
        });
        assert_eq!(
            wedged.id, "2",
            "must not hand back an unresponsive host's id before its .toml exists"
        );
        assert_eq!(wedged.route, Route::SpawnHost);
    }

    #[test]
    fn two_windows_cannot_both_be_in_the_host_spawn_gate() {
        // The gate exists because `serve` unlinks a live socket and rebinds:
        // two windows starting a host for one session at the same moment would
        // leave one of them running terminals nothing can reach.
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("hosted-gate");
        let held = lock_host_spawn_in(&config, "2").expect("first window takes the gate");

        let (tx, rx) = std::sync::mpsc::channel();
        let racing = {
            let config = config.to_path_buf();
            std::thread::spawn(move || {
                let second = lock_host_spawn_in(&config, "2");
                tx.send(second.is_some()).ok();
            })
        };
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "the second window walked straight into the gate"
        );
        drop(held);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(true),
            "and could not get in once the first let go"
        );
        racing.join().unwrap();
    }

    #[test]
    fn a_workspace_name_becomes_a_safe_filename() {
        assert_eq!(sanitize_key("2"), "2");
        assert_eq!(sanitize_key(" 7 "), "7");
        assert_eq!(sanitize_key("special:magic"), "special-magic");
        assert_eq!(sanitize_key("client work"), "client-work");
        // nothing may walk out of the sessions directory
        assert_eq!(sanitize_key("../../etc/passwd"), "------etc-passwd");
        assert!(!sanitize_key("../../etc/passwd").contains('/'));
        // an empty or separator-only name is no name at all
        assert_eq!(sanitize_key(""), DEFAULT_KEY);
        assert_eq!(sanitize_key("///"), DEFAULT_KEY);
        assert_eq!(sanitize_key(&"x".repeat(200)).len(), KEY_MAX);
    }

    #[test]
    fn each_key_gets_its_own_state_file() {
        let config = Path::new("/cfg");
        assert_eq!(
            state_file_in(config, "2"),
            Path::new("/cfg/sessions/2.toml")
        );
        assert_eq!(
            lock_file_in(config, "special-magic"),
            Path::new("/cfg/sessions/special-magic.lock")
        );
        // the unbound default keeps a single-session install on one file
        assert_eq!(
            state_file_in(config, DEFAULT_KEY),
            Path::new("/cfg/sessions/default.toml")
        );
    }

    #[test]
    fn one_window_per_key_and_the_lock_dies_with_it() {
        // Asserts who owns a lock, so it must not overlap a test that forks:
        // a forked child holds its parent's descriptors until it execs, which
        // makes a just-released lock read as still held. See `testsync`.
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("claim");
        let first = claim_in(&config, "2");
        assert!(
            first.owned && first.lock.is_some(),
            "first window owns ws 2"
        );
        // a second window on the same workspace is a scratch window
        assert!(!claim_in(&config, "2").owned, "ws 2 is taken");
        // ...but a different workspace is free
        let other = claim_in(&config, "7");
        assert!(other.owned, "ws 7 is its own session");
        // releasing the fd hands the workspace straight back — this is what makes
        // a crashed window recoverable without any cleanup pass. "Straight
        // back" as the kernel counts it: until 2026-10-07 this was asserted at
        // once, and failed in 2 of 34 full-suite runs, with a child of another
        // test's `git` or `bash` still holding a copy of the fd (#908). See
        // `soon`.
        drop(first);
        assert!(soon(|| claim_in(&config, "2").owned), "released on drop");
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn the_old_single_session_file_is_adopted_exactly_once() {
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("adopt");
        let legacy = config.join("state.toml");
        std::fs::write(&legacy, "active = 0").unwrap();
        let first = state_file_in(&config, "2");
        assert!(adopt_legacy(&legacy, &first), "first session inherits it");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "active = 0");
        assert!(!legacy.exists(), "the claim consumes the legacy file");
        // a second workspace starting later gets a fresh session, not a copy
        assert!(!adopt_legacy(&legacy, &state_file_in(&config, "7")));
        // and an existing session is never overwritten by a stray legacy file
        std::fs::write(&legacy, "active = 9").unwrap();
        assert!(!adopt_legacy(&legacy, &first));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "active = 0");
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn a_live_pre_upgrade_master_defers_the_legacy_adoption() {
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("legacy-live");
        let lock = config.join("master.lock");
        // no lock file at all: no pre-upgrade window ever ran → adopt freely
        assert!(!legacy_master_live_at(&lock));
        // a pre-upgrade window holds the old master lock → it is LIVE
        let held = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock)
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert!(legacy_master_live_at(&lock), "held lock reads as live");
        // the probe must not have stolen the lock from the live window
        assert!(legacy_master_live_at(&lock), "probe is non-destructive");
        // the old window exits (fd closes, kernel releases) → adoption may run.
        // Waited for, as in `one_window_per_key_and_the_lock_dies_with_it`.
        drop(held);
        assert!(
            soon(|| !legacy_master_live_at(&lock)),
            "released lock reads as gone"
        );
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn workspace_name_is_read_out_of_the_ipc_reply() {
        let reply = r#"{"id": 2, "name": "2", "monitor": "eDP-1", "windows": 3}"#;
        assert_eq!(json_string(reply, "name").as_deref(), Some("2"));
        assert_eq!(json_string(reply, "monitor").as_deref(), Some("eDP-1"));
        // a named workspace rides through as its name
        let named = r#"{"id": -99, "name": "special:magic", "monitor": "eDP-1"}"#;
        assert_eq!(json_string(named, "name").as_deref(), Some("special:magic"));
        assert_eq!(sanitize_key("special:magic"), "special-magic");
        // absent, non-string, and malformed fields all decline rather than guess
        assert_eq!(json_string(reply, "nope"), None);
        assert_eq!(json_string(reply, "id"), None);
        assert_eq!(json_string(r#"{"name": "unterminated"#, "name"), None);
        // an escaped quote inside the value does not end it early
        assert_eq!(
            json_string(r#"{"name": "a\"b"}"#, "name").as_deref(),
            Some("a\"b")
        );
    }

    #[test]
    fn socket_lookup_prefers_the_current_hyprland_layout() {
        let paths = socket_candidates("sig123", Some("/run/user/1000"));
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/run/user/1000/hypr/sig123/.socket.sock"),
                PathBuf::from("/tmp/hypr/sig123/.socket.sock"),
            ]
        );
        // no runtime dir: the legacy path is still worth a try
        assert_eq!(socket_candidates("sig123", None).len(), 1);
        assert_eq!(socket_candidates("sig123", Some("")).len(), 1);
    }

    // ---- session resolution ----

    /// Write `sessions/<id>.toml` with an mtime `age` seconds in the past, so a
    /// test can state "this one is older" instead of sleeping to earn it.
    fn session(config: &Path, id: &str, workspace: Option<&str>, age: u64) {
        let dir = config.join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let body = match workspace {
            Some(w) => format!("active = 0\nlast_workspace = \"{w}\"\n\n[theme]\nid = \"x\"\n"),
            None => "active = 0\n\n[theme]\nid = \"x\"\n".to_string(),
        };
        let path = dir.join(format!("{id}.toml"));
        std::fs::write(&path, body).unwrap();
        let when = SystemTime::now() - Duration::from_secs(age);
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    fn cand(id: &str, age: u64, workspace: Option<&str>) -> Candidate {
        cand_of(id, age, workspace, None)
    }

    fn cand_of(id: &str, age: u64, workspace: Option<&str>, panes: Option<usize>) -> Candidate {
        Candidate {
            id: id.into(),
            saved: SystemTime::now() - Duration::from_secs(age),
            workspace: workspace.map(Into::into),
            panes,
        }
    }

    #[test]
    fn a_throwaway_terminal_cannot_bulldoze_an_arranged_session() {
        // THE case this rule exists for. You keep a big multi-project session.
        // You open a second window to run one command and close it — that
        // one-pane session is now the most recently saved. Recency alone would
        // adopt it and hide the real one behind $TD_SESSION.
        let order = rank(
            vec![
                cand_of("scratch", 10, None, Some(1)), // newest, trivial
                cand_of("work", 4000, None, Some(30)), // older, arranged
            ],
            None,
        );
        assert_eq!(
            order,
            vec!["work", "scratch"],
            "a one-pane session must never displace an arranged one"
        );
    }

    #[test]
    fn among_substantial_sessions_recency_still_decides() {
        // Deliberately NOT "biggest wins": ranking purely on size would make a
        // session you abandoned weeks ago permanently sticky.
        let order = rank(
            vec![
                cand_of("huge-but-stale", 400_000, None, Some(40)),
                cand_of("todays-work", 60, None, Some(6)),
            ],
            None,
        );
        assert_eq!(
            order,
            vec!["todays-work", "huge-but-stale"],
            "among real sessions the newest still wins"
        );
    }

    #[test]
    fn a_session_predating_the_pane_count_is_never_demoted() {
        // Files written before `panes` existed report None. Treating that as
        // trivial would silently push every pre-upgrade session behind a fresh
        // one-pane window on the first launch after upgrading.
        let order = rank(
            vec![
                cand_of("fresh-trivial", 10, None, Some(1)),
                cand_of("legacy", 5000, None, None),
            ],
            None,
        );
        assert_eq!(order, vec!["legacy", "fresh-trivial"]);
    }

    #[test]
    fn the_workspace_hint_still_outranks_substance() {
        // The workspace hint is the FIRST key: a session you were just standing
        // on stays the one you get back, trivial or not.
        let order = rank(
            vec![
                cand_of("big-elsewhere", 10, Some("9"), Some(30)),
                cand_of("small-here", 5000, Some("1"), Some(1)),
            ],
            Some("1"),
        );
        assert_eq!(order, vec!["small-here", "big-elsewhere"]);
    }

    #[test]
    fn the_most_recently_saved_session_is_adopted_first() {
        let order = rank(
            vec![
                cand("1", 300, None),
                cand("2", 5, None),
                cand("7", 60, None),
            ],
            None,
        );
        assert_eq!(order, vec!["2", "7", "1"]);
    }

    #[test]
    fn the_workspace_is_only_a_tie_break() {
        // "1" is much older, but it is the session that was last open HERE
        let order = rank(
            vec![cand("1", 300, Some("3")), cand("2", 5, Some("9"))],
            Some("3"),
        );
        assert_eq!(order, vec!["1", "2"]);
        // ...and standing somewhere else, recency alone decides
        assert_eq!(
            rank(
                vec![cand("1", 300, Some("3")), cand("2", 5, Some("9"))],
                Some("4")
            ),
            vec!["2", "1"]
        );
        // off Hyprland there is no hint at all
        assert_eq!(
            rank(vec![cand("1", 300, Some("3")), cand("2", 5, None)], None),
            vec!["2", "1"]
        );
    }

    #[test]
    fn a_save_records_the_window_workspace_while_focus_is_elsewhere() {
        let clients = r#"[
            {"pid": 11, "workspace": {"name": "2"}, "focusHistoryID": 0},
            {"pid": 42, "workspace": {"name": "1"}, "focusHistoryID": 1,
             "title": "workspace name 2"}
        ]"#;
        let hint = workspace_for_window(clients, 42);
        assert_eq!(hint.as_deref(), Some("1"));
        let config = tmp("window-workspace");
        session(&config, "work", hint.as_deref(), 10);
        session(&config, "demo", Some("2"), 0);
        let resolved = resolve_hosted_in(
            &config,
            None,
            Some("1"),
            &|| vec!["work".into(), "demo".into()],
            &|id| live(id, false),
        );
        assert_eq!(resolved.id, "work");
        assert_eq!(resolved.route, Route::AttachLive);
    }

    #[test]
    fn an_unresolved_window_has_no_workspace_hint() {
        for clients in [
            "not json",
            "{}",
            "[]",
            r#"[{"pid":7,"workspace":{"name":"2"}}]"#,
            r#"[{"pid":42}]"#,
            r#"[{"pid":42,"workspace":{"name":""}}]"#,
            r#"[{"pid":42,"workspace":{"id":0}}]"#,
            r#"[{"pid":42,"workspace":{"name":"1"}},{"pid":42,"workspace":{"name":"2"}}]"#,
        ] {
            assert_eq!(workspace_for_window(clients, 42), None, "{clients}");
        }
    }

    #[test]
    fn a_cold_launch_reopens_the_session_you_last_used() {
        let _guard = crate::testsync::forks_and_locks();
        // The regression this whole change exists for. The real work opened on
        // workspace 2, was dragged to workspace 1, and was closed there — so it
        // is filed under the id `2` while its last save records workspace `1`.
        // An older, staler session happens to be called `1`.
        let config = tmp("adopt");
        session(&config, "1", Some("1"), 300);
        session(&config, "2", Some("1"), 10);
        // Reopening from workspace 1 must hand back the work, not the session
        // whose *name* matches where you happen to be standing.
        let (id, claim) = adopt_or_fresh(&config, Some("1"));
        assert_eq!(id, "2", "the newest free session, not the one named `1`");
        assert!(claim.owned);
    }

    #[test]
    fn a_live_session_is_skipped_for_the_next_one_down() {
        let config = tmp("skip");
        session(&config, "1", None, 300);
        session(&config, "2", None, 10);
        let held = adopt_or_fresh(&config, None); // takes "2" and keeps the flock
        assert_eq!(held.0, "2");
        let (id, claim) = adopt_or_fresh(&config, None);
        assert_eq!(id, "1", "the newest is busy, so take the next-newest");
        assert!(claim.owned);
        drop(held);
    }

    #[test]
    fn every_session_live_means_a_fresh_one_not_a_scratch_window() {
        let config = tmp("fresh");
        session(&config, "1", None, 10);
        let held = adopt_or_fresh(&config, None);
        assert_eq!(held.0, "1");
        let (id, claim) = adopt_or_fresh(&config, None);
        assert_eq!(id, "2", "the lowest unused ordinal");
        assert!(claim.owned);
        drop(held);
    }

    #[test]
    fn an_empty_install_starts_at_one() {
        let config = tmp("empty");
        let (id, claim) = adopt_or_fresh(&config, Some("7"));
        assert_eq!(id, "1", "the workspace never names the session");
        assert!(claim.owned);
    }

    #[test]
    fn only_real_session_files_are_ever_adopted() {
        let config = tmp("siblings");
        let dir = config.join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        // the debris that lives alongside a session: none of it is one
        for name in ["2.toml.last-good", "2.toml.tmp", "2.toml.rescue-2026-08-29"] {
            std::fs::write(dir.join(name), "active = 0\n").unwrap();
        }
        assert!(scan_sessions(&config).is_empty());
        let (id, _) = adopt_or_fresh(&config, None);
        assert_eq!(id, "1");
    }

    #[test]
    fn an_explicit_session_name_beats_everything_on_disk() {
        let config = tmp("explicit");
        session(&config, "1", Some("1"), 300);
        session(&config, "2", Some("1"), 10);
        // $TD_SESSION is the escape hatch: it must reach the session you named,
        // not the one adoption would have picked...
        let (id, claim) = resolve_session_in(&config, Some("1"), Some("1"));
        assert_eq!(id, "1");
        assert!(claim.owned);
        // ...including one that does not exist yet, so a name can be minted.
        let (id, claim) = resolve_session_in(&config, Some("client-work"), None);
        assert_eq!(id, "client-work");
        assert!(claim.owned);
        // and with nothing named, the same call adopts as usual
        assert_eq!(resolve_session_in(&config, None, Some("1")).0, "2");
    }

    #[test]
    fn a_scratch_window_borrows_the_look_of_the_session_it_came_from() {
        let config = tmp("theme");
        session(&config, "1", Some("1"), 300);
        session(&config, "4", Some("9"), 10);
        // A tear-off inherits from the newest session even though it is LIVE —
        // that is its parent. Ranking, not the workspace number, is what finds
        // it now that ids and workspaces have nothing to do with each other.
        let held = adopt_or_fresh(&config, None);
        assert_eq!(held.0, "4");
        assert_eq!(theme_key_in(&config, None, Some("9")), "4");
        // standing on workspace 1, the session last saved there wins the tie
        assert_eq!(theme_key_in(&config, None, Some("1")), "1");
        drop(held);
    }

    /// `set_var` is process-global and races with any concurrent `getenv`, so the
    /// handful of tests that must touch the environment take this first.
    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn claim_in_fails_closed_when_ownership_cannot_be_arbitrated() {
        // A config root whose `sessions` path is a FILE: the directory can never
        // be created, so ownership cannot be arbitrated. The old behaviour was to
        // claim anyway (`owned: true, lock: None`), which lets two windows both
        // believe they own a session and both resume its agents. #188.
        let config = tmp("failclosed");
        std::fs::write(config.join("sessions"), b"not a directory").unwrap();
        let claim = claim_in(&config, "1");
        assert!(
            !claim.owned,
            "an unarbitrated claim must NOT report ownership — two windows \
             owning one session duplicates its agents"
        );
        assert!(claim.lock.is_none());
    }

    #[test]
    fn a_normal_claim_still_owns_and_holds_the_lock() {
        // the fail-closed path must not have cost the happy path its lock
        let config = tmp("okclaim");
        let claim = claim_in(&config, "1");
        assert!(claim.owned);
        assert!(claim.lock.is_some(), "a real claim carries the flock");
    }

    #[test]
    fn release_disarms_persistence_before_it_frees_the_lock() {
        // #189: the save path checks `released()`. If the flag were set AFTER the
        // lock were dropped, a periodic save could land in the gap and clobber
        // state a newly-adopting window had already taken.
        assert!(!released(), "nothing has released yet in this process");
        let config = tmp("release");
        let claim = claim_in(&config, "1");
        assert!(claim.owned);
        bind("1".into(), claim.lock);
        release();
        assert!(released(), "release() must disarm persistence");
    }

    #[test]
    fn the_config_root_follows_xdg_config_home() {
        // #190: five modules used to derive this independently and only `bell`
        // honoured XDG_CONFIG_HOME, so on a box that sets it the bell sounds and
        // everything else lived in different directories.
        let _guard = env_lock();
        let base = tmp("xdg");
        // SAFETY: serialised by `env_lock`; restored before the guard drops.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", base.path()) };
        let got = config_dir();
        unsafe { std::env::remove_var("XDG_CONFIG_HOME") };
        assert_eq!(got, base.join("terminal-delight"));
    }

    #[test]
    fn the_theme_key_ignores_the_ambient_td_session_env() {
        // TD exports TD_SESSION into every pane it opens, so `cargo test` run
        // inside Terminal Delight has one set. `theme_key_in` must resolve from
        // its ARGUMENTS only — otherwise the developer's live session leaks into
        // every assertion and the suite goes red on the desk while staying green
        // in CI (which has no TD_SESSION). This is the regression that cost two
        // tests; it is cheap to pin and impossible to notice by hand.
        let _guard = env_lock();
        let config = tmp("ambient");
        session(&config, "1", None, 300);
        session(&config, "4", None, 10);
        // SAFETY: single-threaded within this test; the point is precisely that
        // the function under test must not consult this.
        unsafe { std::env::set_var("TD_SESSION", "not-a-real-session") };
        let got = theme_key_in(&config, None, None);
        unsafe { std::env::remove_var("TD_SESSION") };
        assert_eq!(
            got, "4",
            "theme_key_in read $TD_SESSION instead of its explicit argument"
        );
    }

    #[test]
    fn a_scratch_window_with_no_sessions_falls_back_to_the_default_look() {
        let config = tmp("theme-empty");
        assert_eq!(theme_key_in(&config, None, Some("7")), DEFAULT_KEY);
    }

    #[test]
    fn sessions_saved_in_the_same_instant_still_have_a_total_order() {
        // Equal mtimes must not leave the order down to readdir(), or which
        // session you get would vary run to run.
        let same = SystemTime::now();
        let at = |id: &str| Candidate {
            id: id.into(),
            saved: same,
            workspace: None,
            panes: None,
        };
        assert_eq!(
            rank(vec![at("7"), at("1"), at("3")], None),
            vec!["1", "3", "7"]
        );
        assert_eq!(
            rank(vec![at("3"), at("7"), at("1")], None),
            vec!["1", "3", "7"]
        );
    }

    #[test]
    fn the_workspace_hint_is_read_off_the_top_level_table_only() {
        assert_eq!(
            toml_top_level_string("active = 0\nlast_workspace = \"2\"\n", "last_workspace")
                .as_deref(),
            Some("2")
        );
        // a pane's own key, under a table header, is not the session's
        assert_eq!(
            toml_top_level_string(
                "active = 0\n[tabs.node.Leaf]\nlast_workspace = \"9\"\n",
                "last_workspace"
            ),
            None
        );
        assert_eq!(
            toml_top_level_string("active = 0\n", "last_workspace"),
            None
        );
        // a near-miss key must not answer for the real one
        assert_eq!(
            toml_top_level_string("last_workspace_id = \"4\"\n", "last_workspace"),
            None
        );
    }

    /// Issue 196: a launch took the newest session and said nothing of the
    /// rest. The listing names every other one, in the launch's own order,
    /// and never the one this window shows.
    #[test]
    fn other_sessions_lists_every_session_but_this_one_in_launch_order() {
        let config = tmp("others-order");
        saved(&config, "1", 3, Duration::from_secs(9000));
        saved(&config, "2", 3, Duration::from_secs(600));
        saved(&config, "3", 3, Duration::from_secs(10));
        saved(&config, "4", 1, Duration::from_secs(5));
        let none = |_: &str| crate::hostctl::HostProbe::NoSocket;
        let got = other_sessions_in(&config, "3", None, &Vec::new, &none);
        let ids: Vec<&str> = got.iter().map(|o| o.id.as_str()).collect();
        // Substantial sessions newest first, then the one-pane throwaway.
        assert_eq!(ids, ["2", "1", "4"]);
        assert!(got.iter().all(|o| o.state == SessionState::Saved));
        assert!(got.iter().all(OtherSession::openable));
        assert_eq!(got[0].panes, Some(3));
        assert!(got[0].saved.is_some());
    }

    /// A session a window shows is named and not offered; one whose host is
    /// running unwatched is offered; a sick or foreign host is named and left
    /// alone. A host's own pane count wins over its file's older one.
    #[test]
    fn other_sessions_says_which_ones_a_window_holds() {
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("others-state");
        for id in ["2", "3", "4", "5"] {
            saved(&config, id, 3, Duration::from_secs(60));
        }
        let hosts = || {
            vec![
                "2".to_string(),
                "3".to_string(),
                "4".to_string(),
                "5".to_string(),
            ]
        };
        let probe = |id: &str| match id {
            "2" => live("2", true),
            "3" => live("3", false),
            "4" => crate::hostctl::HostProbe::Unresponsive,
            _ => crate::hostctl::HostProbe::Skewed,
        };
        let got = other_sessions_in(&config, "1", None, &hosts, &probe);
        let state = |id: &str| {
            got.iter()
                .find(|o| o.id == id)
                .map(|o| (o.state, o.openable()))
        };
        assert_eq!(state("2"), Some((SessionState::InWindow, false)));
        assert_eq!(state("3"), Some((SessionState::Idle, true)));
        assert_eq!(state("4"), Some((SessionState::Unreachable, false)));
        assert_eq!(state("5"), Some((SessionState::Unreachable, false)));
        assert_eq!(got.iter().find(|o| o.id == "3").unwrap().panes, Some(2));
        // Listing took nothing: every lock is still free to take.
        for id in ["2", "3", "4", "5"] {
            assert!(
                claim_in(&config, id).owned,
                "listing held session {id}'s lock"
            );
        }
    }

    /// A host that has not written its file yet is still a session somebody
    /// can open; it has no saved time, which is unknown rather than old.
    #[test]
    fn a_live_host_with_no_file_is_listed() {
        let config = tmp("others-nofile");
        saved(&config, "2", 3, Duration::from_secs(60));
        let got = other_sessions_in(&config, "2", None, &|| vec!["7".to_string()], &|_| {
            live("7", false)
        });
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "7");
        assert_eq!(got[0].state, SessionState::Idle);
        assert_eq!(got[0].saved, None);
        assert!(got[0].openable());
    }

    /// A name `$TD_SESSION` would rewrite cannot be opened by it: offering it
    /// would open some other session.
    #[test]
    fn a_session_whose_name_the_sanitiser_rewrites_is_not_offered() {
        let config = tmp("others-odd");
        saved(&config, "my session", 3, Duration::from_secs(60));
        let got = other_sessions_in(&config, "1", None, &Vec::new, &|_| {
            crate::hostctl::HostProbe::NoSocket
        });
        assert_eq!(got.len(), 1);
        assert!(!got[0].openable());
    }

    /// Opening names the session and carries none of this window's identity,
    /// or the new window would resolve this window's session again.
    #[test]
    fn opening_a_session_names_it_and_sheds_this_windows_identity() {
        let cmd = open_session_command(Path::new("/bin/true"), "7");
        let envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(envs.contains(&("TD_SESSION".into(), Some("7".into()))));
        for gone in [
            "TD_NO_SESSIOND",
            "TD_PANE_ID",
            "TD_TAG",
            "TD_SCRATCH",
            "TD_SEED_RESUME",
            "TD_FAR_NAME",
        ] {
            assert!(envs.contains(&(gone.into(), None)), "{gone} rides along");
        }
        assert_eq!(cmd.get_program(), "/bin/true");
        assert_eq!(cmd.get_args().count(), 0);
    }

    /// A window running its own terminals (no session host) shows itself only
    /// by the session's lock. Offering its session would start its terminals
    /// twice, so it reads as held, and asking took nothing from it.
    #[test]
    fn a_session_a_hostless_window_holds_is_not_offered() {
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("others-hostless");
        saved(&config, "2", 3, Duration::from_secs(60));
        saved(&config, "3", 3, Duration::from_secs(90));
        let held = claim_in(&config, "2");
        assert!(held.owned, "the test needs to hold the lock");
        let none = |_: &str| crate::hostctl::HostProbe::NoSocket;
        let got = other_sessions_in(&config, "1", None, &Vec::new, &none);
        let state = |id: &str| got.iter().find(|o| o.id == id).map(|o| o.state);
        assert_eq!(state("2"), Some(SessionState::InWindow));
        assert_eq!(state("3"), Some(SessionState::Saved));
        drop(held);
        assert!(
            claim_in(&config, "3").owned,
            "the probe kept session 3's lock"
        );
    }

    /// A window that could not reach a host runs the session's terminals
    /// itself. From then on the session reads as open everywhere it is asked:
    /// a launch picks another, the list does not offer it, and no host is
    /// started for it. When the window goes, all of that ends (issue 1651).
    #[test]
    fn a_window_that_fell_back_holds_its_session() {
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("fallback-holds");
        saved(&config, "2", 3, Duration::from_secs(60));
        saved(&config, "3", 3, Duration::from_secs(90));
        let none = |_: &str| crate::hostctl::HostProbe::NoSocket;
        let picked = || resolve_hosted_in(&config, None, None, &Vec::new, &none).id;
        assert_eq!(picked(), "2");

        let Fallback::Ours(claim) = claim_fallback_in(&config, "2", || false) else {
            panic!("nobody else has it");
        };
        assert!(claim.owned && claim.lock.is_some());
        assert_eq!(picked(), "3", "the launch opened a session already open");
        let got = other_sessions_in(&config, "1", None, &Vec::new, &none);
        let two = got.iter().find(|o| o.id == "2").expect("it is listed");
        assert_eq!((two.state, two.openable()), (SessionState::InWindow, false));
        assert!(lock_held_in(&config, "2"), "a host would be started for it");
        assert!(matches!(
            claim_fallback_in(&config, "2", || false),
            Fallback::Taken
        ));

        drop(claim);
        assert!(crate::testsync::soon(|| picked() == "2"));
        // A host that came up while this window waited is the one to use, and
        // the window takes nothing.
        assert!(matches!(
            claim_fallback_in(&config, "2", || true),
            Fallback::HostIsUp
        ));
        assert!(!lock_held_in(&config, "2"));
    }

    /// Every launch without a host looks at every saved session's lock. A look
    /// is never mistaken for an owner: not by another look, and not by a window
    /// claiming the session. An owner is always seen.
    #[test]
    fn looking_at_a_lock_is_not_owning_it() {
        let _guard = crate::testsync::forks_and_locks();
        let config = tmp("lock-look");
        saved(&config, "2", 1, Duration::from_secs(60));
        drop(claim_in(&config, "2"));
        let done = AtomicBool::new(false);
        let (seen, refused, missed) = std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !done.load(Ordering::SeqCst) {
                        lock_held_in(&config, "2");
                    }
                });
            }
            let seen = (0..20_000).filter(|_| lock_held_in(&config, "2")).count();
            let (mut refused, mut missed) = (0, 0);
            for _ in 0..200 {
                match claim_fallback_in(&config, "2", || false) {
                    Fallback::Ours(claim) => {
                        missed += usize::from(!lock_held_in(&config, "2"));
                        drop(claim);
                    }
                    _ => refused += 1,
                }
            }
            done.store(true, Ordering::SeqCst);
            (seen, refused, missed)
        });
        assert_eq!(
            (seen, refused, missed),
            (0, 0, 0),
            "looks seen, claims refused, owners missed"
        );
    }

    /// Four windows open one session at the same moment, and hosts for it fail
    /// to start at random. However they interleave, the session ends with one
    /// set of terminals: one host's, or one window's.
    ///
    /// The locks and the gate are the real ones. A host is stood in for by its
    /// own lock file, which is what `session_is_held` reads.
    #[test]
    fn however_hosts_fail_one_session_has_one_set_of_terminals() {
        use std::sync::atomic::AtomicUsize;
        let _guard = crate::testsync::forks_and_locks();
        let (mut by_host, mut by_window) = (0, 0);
        for seed in 1..=400u64 {
            let config = tmp(&format!("fallback-race-{seed}"));
            let (config, mut rng) = (config.path(), crate::fuzz::Rng::new(seed));
            let hosts: Mutex<Option<File>> = Mutex::new(None);
            let up = || hosts.lock().unwrap().is_some();
            let (own, shown, beside) =
                (Mutex::new(vec![]), AtomicUsize::new(0), AtomicUsize::new(0));
            std::thread::scope(|s| {
                for _ in 0..4 {
                    let starts = rng.below(3) == 0;
                    let late = Duration::from_micros(rng.below(300) as u64);
                    let (hosts, up, own, shown, beside) = (&hosts, &up, &own, &shown, &beside);
                    s.spawn(move || {
                        std::thread::sleep(late);
                        // `hostctl::spawn_host`: the gate, a look, a start.
                        let reached = {
                            let _gate = lock_host_spawn_in(config, "2");
                            if up() {
                                true
                            } else if lock_held_in(config, "2") || !starts {
                                false
                            } else {
                                let file = File::create(config.join("host")).unwrap();
                                *hosts.lock().unwrap() = Some(file);
                                true
                            }
                        };
                        let fallback = || claim_fallback_in(config, "2", up);
                        match (!reached).then(fallback) {
                            None | Some(Fallback::HostIsUp) => shown.fetch_add(1, Ordering::SeqCst),
                            Some(Fallback::Ours(claim)) => {
                                own.lock().unwrap().push(claim);
                                0
                            }
                            Some(Fallback::Taken) => beside.fetch_add(1, Ordering::SeqCst),
                        };
                    });
                }
            });
            let windows = own.lock().unwrap().len();
            assert_eq!(
                windows + usize::from(up()),
                1,
                "seed {seed}: {windows} windows run it, and a host: {}",
                up()
            );
            let (shown, beside) = (shown.into_inner(), beside.into_inner());
            assert_eq!(windows + shown + beside, 4, "seed {seed}");
            assert!(up() || shown == 0, "seed {seed}: attached to nothing");
            by_host += usize::from(up());
            by_window += windows;
        }
        assert!(
            by_host > 50 && by_window > 20,
            "both endings must be reached: {by_host} by a host, {by_window} by a window"
        );
    }

    /// A socket a dead host left behind, with no saved file, is nothing to
    /// open: offering it would start an empty session.
    #[test]
    fn a_dead_socket_with_no_file_is_not_listed() {
        let config = tmp("others-deadsock");
        let got = other_sessions_in(&config, "1", None, &|| vec!["9".to_string()], &|_| {
            crate::hostctl::HostProbe::NoSocket
        });
        assert!(got.is_empty(), "{got:?}");
    }
}
