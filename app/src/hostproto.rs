//! The words a client and a session host say to each other.
//!
//! One line of JSON per message on the control connection, and raw bytes on a
//! second connection per pane — keystrokes up, terminal output down. Newline
//! framing because every other seam in this codebase already uses it, and JSON
//! because the alternative is a binary format nobody can read in a log at three
//! in the morning.
//!
//! This module is pure: types, a version check, and where the socket lives.
//! Both sides depend on it and neither side's runtime does, so the contract can
//! be tested without a process on either end.
//!
//! **Identity is not on the wire.** Nothing here carries a user, a token or a
//! capability, and that is deliberate: authorisation is a property of the
//! connection — a same-user socket in a private directory — and the moment it
//! becomes a field in a message, every future transport inherits a security
//! model designed for a local pipe.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Bumped only for a change that an older peer would misread. Fields may be
/// added within a version: both sides ignore what they do not recognise, which
/// is what lets a client and host from adjacent builds keep working.
pub const PROTO_VERSION: u32 = 1;

/// Stamped into every pane the host spawns, so anything running inside a
/// terminal can find out which session and which pane it is in without
/// walking `/proc` and guessing.
pub const ENV_SESSION: &str = "TD_SESSION";
pub const ENV_PANE_ID: &str = "TD_PANE_ID";
/// The session's tag: what the window types in front of every line the bench
/// puts into a pane, so an agent can tell an operator's line from text it
/// merely read. Minted by [`session_tag`].
pub const ENV_TAG: &str = "TD_TAG";

/// The variables that say how to reach the desktop a window is on: its display
/// servers, its runtime directory and its X authority. A host can outlive the
/// desktop it started under, or start before there was one, so a shell it
/// spawns gets these from the window asking for it (issue 1043), and the
/// launcher puts the same four in front of an agent it types into a shell
/// that already exists. Only these; a client cannot use them to set anything
/// else in a host's terminal.
pub const DESKTOP_KEYS: [&str; 4] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "XAUTHORITY",
];

/// The desktop variables `read` holds, by name. A variable that is unset or
/// empty is left out rather than sent empty: a missing display is not an
/// empty one, and the shell then keeps whatever its host started with. `None`
/// when none of them is set, so a window with no desktop sends nothing.
pub fn desktop_environment(
    read: impl Fn(&str) -> Option<String>,
) -> Option<std::collections::BTreeMap<String, String>> {
    let found: std::collections::BTreeMap<_, _> = DESKTOP_KEYS
        .into_iter()
        .filter_map(|key| {
            read(key)
                .filter(|value| !value.is_empty() && !value.contains('\0'))
                .map(|value| (key.to_string(), value))
        })
        .collect();
    (!found.is_empty()).then_some(found)
}

/// A pane's durable name.
///
/// Not a process id. A pid is the address of a thing that dies, gets recycled,
/// and means nothing to a second process that was not there when it was born —
/// and addressing panes by pid is where four separate session cross-wiring
/// incidents came from. The host mints these, they outlive the shells inside
/// them, and the pid becomes a mere attribute that anyone may report.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct PaneId(pub u64);

impl std::fmt::Display for PaneId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A terminal's size, in both the units that matter: cells for the emulator,
/// pixels per cell for anything that draws.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct PaneGeom {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Default for PaneGeom {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        }
    }
}

/// What kind of thing is talking. Descriptive, and deliberately not a
/// permission.
///
/// It gates nothing, and after 2026-09-10 it is not meant to. The Gate 3 policy
/// it was drawn for — a `Window` hello drops the previous window, a `Tool` never
/// steals — was deleted rather than built: no user asked for it, and the
/// authorisation boundary is the peer-uid check on the socket, which is a
/// property of the connection rather than a claim inside a payload. A `kind`
/// that decided anything would be exactly such a claim, and a peer that wanted
/// a pane could simply write `window` in it.
///
/// What it is still worth: a host log and a `list-panes` reader can say what
/// sort of thing is on the other end, and every client already sends it.
/// Attaching is arbitrated where it actually happens — opening a pane's byte
/// stream, most recent wins, per pane (issue 351, issue 353).
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum ClientKind {
    /// A window: something drawing panes for a person.
    Window,
    /// A command-line client, a script, or a probe asking which sessions are
    /// alive.
    Tool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "verb", rename_all = "kebab-case")]
pub enum Request {
    /// First line of every control connection.
    Hello {
        proto: u32,
        kind: ClientKind,
    },
    ListPanes,
    SpawnPane {
        #[serde(default)]
        cwd: Option<String>,
        /// The line that puts an agent back in a conversation, if this pane is
        /// being started to hold one.
        ///
        /// The host types it, and the host is also the only thing that can
        /// refuse to type it twice: it holds the pane table and performs the
        /// spawn, so it is the one place the check and the creation happen
        /// without a gap. A client checking a list it took a moment earlier
        /// cannot be exact, and the cost of being wrong is two agents on one
        /// conversation, both billing and both writing the same transcript.
        ///
        /// Absent means an ordinary terminal, deduplicated against nothing.
        #[serde(default)]
        resume: Option<String>,
        geom: PaneGeom,
        /// The asking window's desktop connection ([`desktop_environment`]),
        /// set in the new terminal so it, and an agent resumed in it, reach
        /// the desktop the person is on rather than the one the host started
        /// under. Only [`DESKTOP_KEYS`] are honoured. Absent from older
        /// windows and from tools: the terminal then inherits the host's.
        /// Left off the wire when absent, and an older host ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        desktop: Option<std::collections::BTreeMap<String, String>>,
    },
    /// Declare intent to attach and set the size. The pane's bytes then flow
    /// on a second connection, which is where the actual handover happens.
    AttachPane {
        pane: PaneId,
        geom: PaneGeom,
    },
    /// Never sent on the byte stream: a size is a fact, not part of the
    /// terminal's output, and mixing them means guessing where one ends.
    Resize {
        pane: PaneId,
        geom: PaneGeom,
    },
    /// Intent, and the only thing that kills: hang up the pane's process tree.
    ClosePane {
        pane: PaneId,
    },
    /// Ask what the authoritative grid hashes to, so a client can check its own
    /// copy against it.
    GridCheck {
        pane: PaneId,
    },
    /// Hand the session's layout to the host, which writes it.
    ///
    /// `body` is TOML and the host does not read most of it. It fills in the
    /// two things only the process holding the pseudoterminals can know — where
    /// each pane is and what would resume the agent in it — and writes the rest
    /// back exactly as it arrived. A host that parsed this into a type of its
    /// own would silently drop every field written by a client newer than
    /// itself, and the loss would surface as settings that quietly reset.
    ///
    /// `allow_shrink` is the client saying a tree that lost most of its panes
    /// lost them on purpose. Absent means no, which is the safe reading: the
    /// saves that shrink a session by accident are the ones nobody asked for.
    Save {
        schema: u32,
        body: String,
        #[serde(default)]
        allow_shrink: bool,
    },
    /// Ask to be told when something changes, instead of asking repeatedly.
    ///
    /// Opt-in, and deliberately a verb rather than a property of `hello`: a
    /// client written before pushes existed reads one line per verb it sent,
    /// and a line it did not ask for is an error to it. Nothing is pushed to a
    /// connection that has not said this.
    Watch,
    Shutdown,
}

/// Something the host says without being asked.
///
/// A separate word from [`Reply`] because it answers no verb, and calling it a
/// reply would make "one reply per request" false for every client reading the
/// connection. Tagged `push`, so a client can tell the two apart on the key
/// before it knows anything else about the line.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "push", rename_all = "kebab-case")]
pub enum Push {
    /// What a pane is running has changed. Sent on the change, not on a clock:
    /// the current mode of every pane is what `list-panes` is for.
    Mode { pane: PaneId, mode: WireMode },
}

/// The answer to a write, per target, said truthfully.
///
/// A queue acknowledgement is not an outcome — it says a message was accepted,
/// not that anything happened. Every verb that changes something answers with
/// one of these instead.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome<T> {
    Ok(T),
    Err(String),
}

impl<T> Outcome<T> {
    /// Used by tests today and by the client when it arrives; kept here rather
    /// than written twice at two call sites later.
    #[allow(dead_code)]
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }
}

/// What a pane is running, as far as the kernel will say.
///
/// The host is what answers this now. `tcgetpgrp` answers whoever holds the
/// pseudoterminal, and a window that has stopped owning terminals cannot ask
/// the question at all.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum WireMode {
    Shell,
    Claude,
    Codex,
    Remote,
    /// Anything else, named: `vim`, `htop`, whatever is in front.
    Other(String),
}

/// What the host knows about a pane. Everything absent is `None` rather than a
/// stand-in value: a pane whose working directory has not been read yet is not
/// a pane in the root directory, and a pane nobody has classified yet is not a
/// pane running a shell.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PaneInfo {
    pub pane: PaneId,
    pub shell_pid: u32,
    /// Where the pane actually is, as of the last checkpoint. Seeded with the
    /// directory it was asked to start in, and replaced by a live reading once
    /// the host has managed to take one — those stop being the same thing the
    /// moment somebody types `cd`.
    #[serde(default)]
    pub cwd: Option<String>,
    /// The line that would put an agent back in the conversation this pane was
    /// having. `None` for a pane running no agent, and equally for one nobody
    /// has looked at yet, which is why a checkpoint never overwrites a known
    /// recipe with a reading it failed to take.
    #[serde(default)]
    pub resume: Option<String>,
    /// What is in the foreground. `None` until the watcher has classified it.
    #[serde(default)]
    pub mode: Option<WireMode>,
    /// Whether a window currently holds this pane's byte stream.
    pub attached: bool,
    /// Whether the process inside it has gone.
    pub ended: bool,
    pub geom: PaneGeom,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "reply", rename_all = "kebab-case")]
pub enum Reply {
    Hello {
        proto: u32,
        session: String,
        panes: usize,
        /// Whether any window is attached. A host with panes and nobody
        /// looking at them is precisely what a relaunch should find and adopt.
        attended: bool,
        /// This host's own pid.
        ///
        /// Here so that a process running inside one of its panes can recognise
        /// it. The host IS an ancestor of everything in its panes — it is what
        /// forked them — so a process that walks its own parents and then asks
        /// each live session socket "what is your pid" finds its own session
        /// without reading an environment variable anybody could have set,
        /// unset, or inherited from the wrong place.
        ///
        /// `0` from a host built before this field, which is not a pid and can
        /// never match one, so an older host simply fails to be recognised
        /// rather than claiming to be somebody.
        #[serde(default)]
        host: u32,
        /// Whether this host writes its own run on every layout a window hands
        /// it. A file with no run on it was then never saved through this host,
        /// so its pane numbers are another's. `false` from a host built before
        /// this field, whose files say nothing either way.
        #[serde(default)]
        marks: bool,
    },
    Panes {
        panes: Vec<PaneInfo>,
    },
    Spawned {
        outcome: Outcome<PaneInfo>,
        /// Whether a terminal was actually started.
        ///
        /// `false` says this session was already running the recipe that was
        /// asked for, and the pane in the outcome is the one running it — bind
        /// to that rather than to something new. Defaults to `true` when
        /// absent, which is what a host built before this could only have
        /// meant.
        #[serde(default = "a_pane_was_started")]
        started: bool,
    },
    Attached {
        pane: PaneId,
        outcome: Outcome<PaneInfo>,
    },
    Resized {
        pane: PaneId,
        outcome: Outcome<()>,
    },
    Closed {
        pane: PaneId,
        outcome: Outcome<ClosedPane>,
    },
    GridChecked {
        pane: PaneId,
        outcome: Outcome<GridCheck>,
    },
    Saved {
        outcome: Outcome<Persisted>,
    },
    /// This connection will now be told when something changes.
    Watching,
    ShuttingDown,
    /// An unreadable line, an unknown verb, or a version that cannot be
    /// spoken. Always an answer — never a silent fall-through, which is the
    /// failure mode this whole feature started with.
    Error {
        msg: String,
    },
}

/// One integrity probe: what the host's own copy of a terminal hashes to, and
/// how far down this client's stream that reading was taken.
///
/// The offset is what makes the comparison mean anything. A client that has not
/// yet read as far as the host had written is *behind*, which is a different
/// finding from being *wrong* — and without a stated offset the two are
/// indistinguishable, so a guard would call for a repair on every busy pane.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridCheck {
    pub pane: PaneId,
    /// Bytes written to this client's stream, the opening snapshot included, at
    /// the moment the hash was taken. The client's own clock is bytes consumed
    /// from the socket, and these count the same things.
    pub stream_offset: u64,
    pub hash: u64,
}

/// A reply with no word on the matter came from a host that only ever started
/// panes.
fn a_pane_was_started() -> bool {
    true
}

/// The layout shape this build knows how to read.
///
/// Bumped when the saved tree changes shape enough that walking it for panes
/// would be wrong — not when a field is added, which is every other week. A
/// body carrying a schema this build does not know is written through
/// untouched rather than refused: a save that lands without fresh working
/// directories loses a little, and a save refused loses the lot.
pub const LAYOUT_SCHEMA: u32 = 1;

/// What became of a save, said truthfully.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Persisted {
    Written {
        /// What the host counted in the tree it wrote — its own walk, never the
        /// client's claim.
        leaves: usize,
        tabs: usize,
        /// Whether the host filled in live working directories and resume
        /// lines. `false` means the body's schema is one this build does not
        /// know how to walk, so it was written through as it arrived.
        merged: bool,
    },
    /// The tree offered would have lost most of the session, and nobody said
    /// that was deliberate. Nothing was written; what is on disk still stands.
    RefusedShrink {
        had_leaves: usize,
        had_tabs: usize,
        offered_leaves: usize,
        offered_tabs: usize,
    },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ClosedPane {
    pub shell_pid: u32,
    /// Whether the hangup signal actually reached a process group. `false`
    /// is not proof of exit; inspect `cleanup` when this host supports it.
    pub signalled: bool,
    /// Absent for an older host, an ended loop, or an acknowledgement timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<crate::vt::pump::CloseReport>,
}

/// The first line of a byte-stream connection, which says which pane it
/// carries. Everything after it is the terminal's own bytes.
///
/// Written here beside the parser that reads it, so the two cannot drift. The
/// host only ever parses; the client that writes one arrives in the attach
/// slice, and until then the round-trip test is what keeps the pair honest.
#[allow(dead_code)]
pub fn stream_greeting(pane: PaneId) -> String {
    format!("stream {pane}\n")
}

/// Parse that greeting back.
///
/// Strict on everything except the line ending: this greeting is written by
/// our own code, so accepting a sloppier spelling only widens what the host
/// has to be correct about.
pub fn parse_stream_greeting(line: &str) -> Option<PaneId> {
    line.trim_end_matches(['\r', '\n'])
        .strip_prefix("stream ")?
        .parse()
        .ok()
        .map(PaneId)
}

/// How a version refusal opens, and the one phrase either side may match on.
///
/// A refusal arrives as an ordinary `Reply::Error`, because that is the shape
/// every build can read — including the old one, which is precisely who
/// receives it when the number changes. So the machine-readable part has to
/// live in the text, and it lives here rather than being spelled out twice.
pub const VERSION_REFUSAL: &str = "protocol mismatch";

/// Whether a peer speaking `theirs` can be understood.
///
/// Names both numbers when it cannot, because "protocol mismatch" alone sends
/// the reader to a changelog to work out which side is old.
pub fn version_check(theirs: u32) -> Result<(), String> {
    if theirs == PROTO_VERSION {
        Ok(())
    } else {
        Err(format!(
            "{VERSION_REFUSAL}: this build speaks {PROTO_VERSION}, the other side speaks {theirs}"
        ))
    }
}

/// Where a session's host listens.
///
/// Keyed by the session, not by a process id. A pid-keyed name has to be
/// swept when it goes stale and can be re-used by an unrelated process; a
/// session-keyed one is claimed by whoever holds that session's lock, which is
/// already the thing that arbitrates ownership.
pub fn host_socket_path(key: &str) -> PathBuf {
    runtime_dir().join(format!("session-{key}.sock"))
}

/// Where a hosted session records the pid of the window currently attached to
/// it. An agent's `terminal-delight mcp` relay reads this to find the window's
/// ctl socket (`ctl-<pid>.sock`) — it can no longer walk its own process tree
/// to the window, because a hosted pane is a child of the host, not the window.
/// A stale value is harmless: the relay tolerates a dead pid and falls back.
pub fn window_pid_path(key: &str) -> PathBuf {
    runtime_dir().join(format!("session-{key}.window"))
}

/// Record the attached window's pid for this session (best-effort; a failed
/// write just means the relay falls back to its process-tree walk).
pub fn write_window_pid(key: &str, pid: u32) {
    write_window_pid_at(&window_pid_path(key), pid);
}

/// The same file, addressed from the SOCKET the window actually connected to
/// rather than from the ambient runtime directory.
///
/// The window writes this record as well as the host, and it has to, because
/// the host that wrote it is the half that cannot be upgraded without killing
/// the terminals it is holding. A session hosted by an older build answers
/// hello and records nothing, so an agent in one of its panes finds no window
/// and loses its `mcp__terminal-delight__*` tools — until the host is restarted,
/// which costs every process in that session. A window that records itself
/// makes the upgrade a window relaunch again.
///
/// Addressed beside the socket for the same reason [`crate::hostctl::HostLink`]
/// remembers its socket path: a link opened at a given path keeps talking to
/// that host even if the ambient runtime directory changes underneath it, and
/// the record has to land where that host's readers will look.
pub fn window_pid_beside(socket: &Path, key: &str) -> PathBuf {
    socket
        .parent()
        .map(|dir| dir.join(format!("session-{key}.window")))
        .unwrap_or_else(|| window_pid_path(key))
}

/// Record the window's pid beside the socket it is attached to.
pub fn write_window_pid_beside(socket: &Path, key: &str, pid: u32) {
    write_window_pid_at(&window_pid_beside(socket, key), pid);
}

fn write_window_pid_at(path: &Path, pid: u32) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, pid.to_string());
}

/// Where a session keeps the tag its bench signs with. See [`session_tag`].
pub fn tag_path(key: &str) -> PathBuf {
    runtime_dir().join(format!("session-{key}.tag"))
}

/// The tag this session's bench types in front of every line it puts into a
/// pane — `[workbench:<tag>] …` — and that the host stamps into every pane as
/// `$TD_TAG`, so an agent can tell a line its operator pressed from one it
/// merely read somewhere.
///
/// A file beside the socket rather than a field on the host, because the host
/// is the half that only upgrades by dying: a window from this build attached
/// to a host from an older one still needs the same tag the panes will carry
/// once that host is replaced, and whichever side asks first mints it. Eight
/// characters from `/dev/urandom`, written `0600` and never rewritten. It is a
/// secret from a web page — not from anything running as this user, which can
/// read the file or the environment either way.
pub fn session_tag(key: &str) -> String {
    session_tag_at(&tag_path(key))
}

/// The same, at an explicit path — the seam the tests use.
pub fn session_tag_at(path: &Path) -> String {
    if let Some(existing) = read_tag(path) {
        return existing;
    }
    let fresh = mint_tag();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    // `create_new`: if two processes mint at once, exactly one write lands
    // and the other reads it back — the panes and the bench must agree.
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut f) => {
            let _ = f.write_all(fresh.as_bytes());
            fresh
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match read_tag(path) {
            Some(theirs) => theirs,
            None => {
                // Something is there and it is not a tag. Replace it, so the
                // next asker — the host, stamping a pane — reads this one
                // rather than minting a third.
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(path)
                {
                    let _ = f.write_all(fresh.as_bytes());
                }
                fresh
            }
        },
        Err(_) => fresh,
    }
}

fn read_tag(path: &Path) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let s = s.trim();
    (s.len() == TAG_LEN && s.bytes().all(|b| TAG_ALPHABET.contains(&b))).then(|| s.to_string())
}

const TAG_LEN: usize = 8;
/// Lowercase letters and digits minus the four a person misreads in a
/// terminal: no `l`, `1`, `o`, `0`. Thirty-two symbols, so a byte modulo the
/// alphabet is uniform.
const TAG_ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";

fn mint_tag() -> String {
    let mut raw = [0u8; TAG_LEN];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| {
        use std::io::Read as _;
        f.read_exact(&mut raw)
    });
    if read.is_err() {
        // Not a machine this runs on. Still never hand out the same tag twice:
        // the clock and the pid are a poor secret and a fine tie-breaker.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
            ^ (std::process::id() as u64).rotate_left(32);
        for (i, b) in raw.iter_mut().enumerate() {
            *b = (seed >> (i * 8)) as u8;
        }
    }
    raw.iter()
        .map(|b| TAG_ALPHABET[(*b as usize) % TAG_ALPHABET.len()] as char)
        .collect()
}

/// The private, per-user directory the sockets live in — the same one the
/// existing control sockets use. Same-user access to it is the entire
/// authorisation model, which is why nothing on the wire repeats the claim.
fn runtime_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("terminal-delight");
    }
    // Matches ctl.rs's fallback: a uid-scoped directory under /tmp, created
    // 0700 by whoever binds the socket.
    PathBuf::from(format!("/tmp/terminal-delight-{}", unsafe {
        libc::getuid()
    }))
}

/// One of every request the host can be sent.
///
/// Kept beside one of every reply, and used three times over: the round-trip
/// tests read them, the conformance tests take the field names the host emits
/// from them, and a separate test proves against serde's own variant list that
/// nothing has been left out of them.
#[cfg(test)]
fn every_request() -> Vec<Request> {
    let geom = PaneGeom::default();
    vec![
        Request::Hello {
            proto: PROTO_VERSION,
            kind: ClientKind::Window,
        },
        Request::ListPanes,
        Request::SpawnPane {
            cwd: Some("/home/me".into()),
            resume: Some("claude --resume 4a1c".into()),
            geom,
            desktop: desktop_environment(|key| {
                (key == "WAYLAND_DISPLAY").then(|| "wayland-1".into())
            }),
        },
        Request::AttachPane {
            pane: PaneId(3),
            geom,
        },
        Request::Resize {
            pane: PaneId(3),
            geom,
        },
        Request::ClosePane { pane: PaneId(3) },
        Request::GridCheck { pane: PaneId(3) },
        Request::Save {
            schema: LAYOUT_SCHEMA,
            body: "panes = 1\n".into(),
            allow_shrink: false,
        },
        Request::Watch,
        Request::Shutdown,
    ]
}

/// One of every reply the host can send, and every shape inside them: an
/// outcome that succeeded and one that failed, a mode that is a plain name and
/// one that carries a program's.
#[cfg(test)]
fn every_reply() -> Vec<Reply> {
    let info = PaneInfo {
        pane: PaneId(1),
        shell_pid: 4242,
        cwd: Some("/home/me".into()),
        resume: Some("claude --resume 4a1c".into()),
        mode: Some(WireMode::Claude),
        attached: true,
        ended: false,
        geom: PaneGeom::default(),
    };
    let other = PaneInfo {
        pane: PaneId(2),
        mode: Some(WireMode::Other("vim".into())),
        ..info.clone()
    };
    vec![
        Reply::Hello {
            proto: PROTO_VERSION,
            session: "2".into(),
            panes: 2,
            attended: false,
            host: 4141,
            marks: true,
        },
        Reply::Panes {
            panes: vec![info.clone(), other],
        },
        Reply::Spawned {
            outcome: Outcome::Ok(info.clone()),
            started: true,
        },
        Reply::Spawned {
            outcome: Outcome::Ok(info.clone()),
            started: false,
        },
        Reply::Attached {
            pane: PaneId(1),
            outcome: Outcome::Err("no such pane".into()),
        },
        Reply::Resized {
            pane: PaneId(1),
            outcome: Outcome::Ok(()),
        },
        Reply::Closed {
            pane: PaneId(1),
            outcome: Outcome::Ok(ClosedPane {
                shell_pid: 4242,
                signalled: true,
                cleanup: None,
            }),
        },
        Reply::GridChecked {
            pane: PaneId(1),
            outcome: Outcome::Ok(GridCheck {
                pane: PaneId(1),
                stream_offset: 8192,
                hash: 0xcbf2_9ce4_8422_2325,
            }),
        },
        Reply::Saved {
            outcome: Outcome::Ok(Persisted::Written {
                leaves: 3,
                tabs: 2,
                merged: true,
            }),
        },
        Reply::Saved {
            outcome: Outcome::Ok(Persisted::RefusedShrink {
                had_leaves: 6,
                had_tabs: 3,
                offered_leaves: 1,
                offered_tabs: 1,
            }),
        },
        Reply::Watching,
        Reply::ShuttingDown,
        Reply::Error { msg: "nope".into() },
    ]
}

/// One of every push the host can send unasked.
#[cfg(test)]
fn every_push() -> Vec<Push> {
    vec![Push::Mode {
        pane: PaneId(1),
        mode: WireMode::Claude,
    }]
}

#[cfg(test)]
mod wire {
    use super::*;

    /// Round-trip every message, since the whole contract rests on both sides
    /// reading the same bytes the same way.
    #[test]
    fn every_message_survives_one_line_of_json() {
        for request in every_request() {
            let line = serde_json::to_string(&request).expect("serialise");
            assert!(!line.contains('\n'), "a message must be one line: {line}");
            let back: Request = serde_json::from_str(&line).expect("deserialise");
            assert_eq!(
                serde_json::to_string(&back).unwrap(),
                line,
                "round trip changed the message"
            );
        }
    }

    #[test]
    fn replies_survive_one_line_of_json() {
        for reply in every_reply() {
            let line = serde_json::to_string(&reply).expect("serialise");
            assert!(!line.contains('\n'), "a reply must be one line: {line}");
            serde_json::from_str::<Reply>(&line).expect("deserialise");
        }
    }

    #[test]
    fn an_unknown_field_does_not_break_a_peer_from_a_later_build() {
        // The rule that lets adjacent builds keep talking: a version is bumped
        // for a change that would be MISREAD, not for one that adds something.
        let line = r#"{"verb":"hello","proto":1,"kind":"window","future_field":true}"#;
        let parsed: Request = serde_json::from_str(line).expect("tolerate a new field");
        assert!(matches!(
            parsed,
            Request::Hello {
                kind: ClientKind::Window,
                ..
            }
        ));
    }

    #[test]
    fn a_version_mismatch_names_both_sides() {
        assert!(version_check(PROTO_VERSION).is_ok());
        let complaint = version_check(PROTO_VERSION + 7).expect_err("must refuse");
        assert!(
            complaint.contains(&PROTO_VERSION.to_string()),
            "{complaint}"
        );
        assert!(
            complaint.contains(&(PROTO_VERSION + 7).to_string()),
            "{complaint}"
        );
    }

    #[test]
    fn the_stream_greeting_round_trips_and_rejects_nonsense() {
        assert_eq!(
            parse_stream_greeting(&stream_greeting(PaneId(12))),
            Some(PaneId(12))
        );
        for junk in ["", "stream", "stream x", "attach 4", "  stream 4"] {
            assert_eq!(parse_stream_greeting(junk), None, "accepted {junk:?}");
        }
    }

    #[test]
    fn the_socket_is_named_for_the_session_and_lives_in_the_private_directory() {
        // Not the process id: a session-keyed name is claimed by whoever holds
        // the session's lock, so it cannot go stale under a recycled pid.
        let path = host_socket_path("2");
        assert!(path.ends_with("session-2.sock"), "{path:?}");
        assert!(
            path.parent().is_some_and(|p| {
                p.ends_with("terminal-delight") || p.to_string_lossy().contains("terminal-delight")
            }),
            "socket must sit in the private runtime directory: {path:?}"
        );
    }

    #[test]
    fn nothing_on_the_wire_carries_an_identity() {
        // Authorisation belongs to the connection. If a field ever appears
        // here that names a user or a token, the next transport will inherit a
        // security model that was only ever true of a local socket.
        let mut every_message = String::new();
        for request in [
            Request::Hello {
                proto: 1,
                kind: ClientKind::Window,
            },
            Request::ListPanes,
            Request::ClosePane { pane: PaneId(1) },
        ] {
            every_message.push_str(&serde_json::to_string(&request).unwrap());
        }
        for banned in ["uid", "user", "token", "secret", "auth", "cred"] {
            assert!(
                !every_message.contains(banned),
                "the wire grew an identity field: {banned}"
            );
        }
    }
}

#[cfg(test)]
mod desktop_tests {
    use super::*;

    #[test]
    fn only_the_desktop_variables_that_are_set_are_carried() {
        let read = |key: &str| match key {
            "WAYLAND_DISPLAY" => Some("wayland-1".to_string()),
            "DISPLAY" => Some(String::new()),
            "XAUTHORITY" => None,
            "XDG_RUNTIME_DIR" => Some("/run/user/1000".to_string()),
            _ => Some("never asked for".to_string()),
        };
        let found = desktop_environment(read).expect("two are set");
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            [
                ("WAYLAND_DISPLAY".to_string(), "wayland-1".to_string()),
                ("XDG_RUNTIME_DIR".to_string(), "/run/user/1000".to_string()),
            ],
            "an empty DISPLAY is not a display, and nothing else is read"
        );
        assert_eq!(
            desktop_environment(|_| None),
            None,
            "no desktop, nothing sent"
        );
    }

    #[test]
    fn a_spawn_without_a_desktop_is_the_wire_it_always_was() {
        // An older host reads what this writes, and this reads what an older
        // window writes: absent in, absent out.
        let old = r#"{"verb":"spawn-pane","cwd":null,"resume":null,"geom":{"cols":80,"rows":24,"cell_width":8,"cell_height":16}}"#;
        let Request::SpawnPane { desktop, .. } = serde_json::from_str::<Request>(old).unwrap()
        else {
            panic!("not a spawn")
        };
        assert_eq!(desktop, None);
        let written = serde_json::to_string(&Request::SpawnPane {
            cwd: None,
            resume: None,
            geom: PaneGeom {
                cols: 80,
                rows: 24,
                cell_width: 8,
                cell_height: 16,
            },
            desktop: None,
        })
        .unwrap();
        assert!(!written.contains("desktop"), "{written}");
    }
}

/// The page is the contract, and this is what makes that true.
///
/// A protocol document that describes an implementation drifts from it the
/// first time somebody adds a field in a hurry, and nothing fails. So the
/// page's own examples are fed to the host's own types, in both directions:
/// nothing may be documented that the host would not write, and nothing the
/// host writes may go undocumented.
#[cfg(test)]
mod contract {
    use std::collections::BTreeSet;

    use serde_json::Value;

    use super::*;

    /// The page itself, found through the crate rather than the working
    /// directory, so it is the same file whoever runs the suite and from
    /// wherever.
    fn page() -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/protocol/session-host-v1.md");
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("the protocol page is missing at {}: {e}", path.display()))
    }

    /// One fenced block, with whatever its opening line declared it to be.
    struct Block {
        declared: String,
        body: String,
        line: usize,
    }

    fn blocks(doc: &str) -> Vec<Block> {
        let mut out = Vec::new();
        let mut open: Option<(String, usize, Vec<String>)> = None;
        for (n, line) in doc.lines().enumerate() {
            if line.starts_with("```") {
                match open.take() {
                    Some((declared, at, body)) => out.push(Block {
                        declared,
                        body: body.join("\n"),
                        line: at,
                    }),
                    None => {
                        open = Some((
                            line.trim_start_matches('`').trim().to_string(),
                            n + 1,
                            Vec::new(),
                        ))
                    }
                }
            } else if let Some((_, _, body)) = open.as_mut() {
                body.push(line.to_string());
            }
        }
        assert!(
            open.is_none(),
            "a fenced block in the protocol page is never closed"
        );
        out
    }

    /// An example, as the page writes it and as the host would write it back.
    struct Checked {
        line: usize,
        written: Value,
        emitted: Value,
        tag: Option<String>,
    }

    fn reserialise<T>(block: &Block) -> Value
    where
        T: serde::de::DeserializeOwned + Serialize,
    {
        let parsed: T = serde_json::from_str(&block.body).unwrap_or_else(|e| {
            panic!(
                "the example at line {} is not something the host speaks: {e}\n{}",
                block.line, block.body
            )
        });
        serde_json::to_value(&parsed).expect("re-serialise")
    }

    /// Every JSON example on the page, parsed as the type its fence declares.
    ///
    /// A fence saying only `json` fails the suite. An example nobody said the
    /// type of cannot be checked against one, and an unchecked example is
    /// exactly the fiction this module exists to prevent.
    fn examples(doc: &str) -> Vec<Checked> {
        let mut out = Vec::new();
        for block in blocks(doc) {
            let Some(kind) = block.declared.strip_prefix("json") else {
                continue;
            };
            let written: Value = serde_json::from_str(&block.body).unwrap_or_else(|e| {
                panic!(
                    "the example at line {} is not JSON at all: {e}\n{}",
                    block.line, block.body
                )
            });
            let emitted = match kind.trim() {
                "request" => reserialise::<Request>(&block),
                "reply" => reserialise::<Reply>(&block),
                "push" => reserialise::<Push>(&block),
                "" => panic!(
                    "the example at line {} does not say what it is — open it \
                     with ```json request, ```json reply or ```json push",
                    block.line
                ),
                other => panic!(
                    "the example at line {} is declared `{other}`, which is not \
                     a message the host speaks",
                    block.line
                ),
            };
            let tag = written
                .get("verb")
                .or_else(|| written.get("reply"))
                .or_else(|| written.get("push"))
                .and_then(Value::as_str)
                .map(str::to_string);
            out.push(Checked {
                line: block.line,
                written,
                emitted,
                tag,
            });
        }
        assert!(!out.is_empty(), "the protocol page carries no examples");
        out
    }

    /// Every key the page's example uses that the host would not have written
    /// back. Serde ignores a field it does not know, so without this a page
    /// could describe a field that has never existed and every test would
    /// pass.
    fn unwritten(written: &Value, emitted: &Value, path: &str, out: &mut Vec<String>) {
        match (written, emitted) {
            (Value::Object(written), Value::Object(emitted)) => {
                for (key, value) in written {
                    let path = format!("{path}.{key}");
                    match emitted.get(key) {
                        Some(back) => unwritten(value, back, &path, out),
                        None => out.push(path),
                    }
                }
            }
            (Value::Array(written), Value::Array(emitted)) => {
                for (n, (value, back)) in written.iter().zip(emitted).enumerate() {
                    unwritten(value, back, &format!("{path}[{n}]"), out);
                }
            }
            (written, emitted) if written != emitted => out.push(format!(
                "{path} (the page says {written}, the host says {emitted})"
            )),
            _ => {}
        }
    }

    /// Every key name anywhere in a message.
    fn keys(value: &Value, out: &mut BTreeSet<String>) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    out.insert(key.clone());
                    keys(value, out);
                }
            }
            Value::Array(values) => values.iter().for_each(|v| keys(v, out)),
            _ => {}
        }
    }

    /// The variant names serde itself expects, read out of the complaint it
    /// makes about one it does not.
    ///
    /// Asking the deserialiser is what keeps this honest. A hand-kept list of
    /// verbs would be one more thing to remember, and the whole point is that
    /// a verb added to the host cannot escape the page.
    fn variants_of<T: serde::de::DeserializeOwned>(tag: &str) -> Vec<String> {
        let nonsense = format!(r#"{{"{tag}":"a-verb-no-build-will-ever-speak"}}"#);
        let complaint = serde_json::from_str::<T>(&nonsense)
            .err()
            .expect("a nonsense tag must be refused")
            .to_string();
        // Two spellings, because serde has two: `expected one of `a`, `b`` when
        // there are several and `expected `a`` when there is one. An enum with a
        // single variant is a normal thing to have — Push began as one — and
        // matching only the plural made this fail the moment it did.
        let (_, listed) = complaint.split_once("expected ").unwrap_or_else(|| {
            panic!("serde no longer names the variants it expects: {complaint}")
        });
        // `a`, `b`, `c` at line 1 column 9 — the names are the odd fields
        // between backticks, and the trailing position is not one of them.
        let names: Vec<String> = listed
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect();
        assert!(!names.is_empty(), "no variants read out of: {complaint}");
        names
    }

    fn documented_tags(doc: &str) -> BTreeSet<String> {
        examples(doc).into_iter().filter_map(|e| e.tag).collect()
    }

    #[test]
    fn every_json_example_in_the_protocol_page_parses() {
        // Parsing each one as the type its fence names IS the assertion.
        let found = examples(&page()).len();
        assert!(found >= 12, "only {found} examples — the page has thinned");
    }

    #[test]
    fn a_push_is_not_spelled_like_a_reply() {
        // The distinction the separate enum exists for: a client reads one line
        // per verb it sent, so it has to be able to tell an answer from
        // something that answers nothing, on the key, before it parses further.
        for push in every_push() {
            let line = serde_json::to_string(&push).expect("serialise");
            let value: Value = serde_json::from_str(&line).expect("parse");
            assert!(value.get("push").is_some(), "a push must be tagged: {line}");
            assert!(
                value.get("reply").is_none(),
                "a push claimed to be a reply: {line}"
            );
            assert!(
                serde_json::from_str::<Reply>(&line).is_err(),
                "a push deserialised as a reply, so nothing distinguishes them: {line}"
            );
        }
    }

    #[test]
    fn the_page_never_names_a_field_the_host_does_not_have() {
        for example in examples(&page()) {
            let mut missing = Vec::new();
            unwritten(&example.written, &example.emitted, "", &mut missing);
            assert!(
                missing.is_empty(),
                "the example at line {} names {missing:?}, which the host never writes",
                example.line
            );
        }
    }

    #[test]
    fn every_verb_and_every_reply_is_documented() {
        let documented = documented_tags(&page());
        for verb in variants_of::<Request>("verb") {
            assert!(
                documented.contains(&verb),
                "the host speaks `{verb}` and the protocol page does not mention it"
            );
        }
        for reply in variants_of::<Reply>("reply") {
            assert!(
                documented.contains(&reply),
                "the host answers `{reply}` and the protocol page does not mention it"
            );
        }
        for push in variants_of::<Push>("push") {
            assert!(
                documented.contains(&push),
                "the host pushes `{push}` and the protocol page does not mention it"
            );
        }
    }

    #[test]
    fn the_sample_messages_cover_every_variant() {
        // What makes the field check below airtight: the samples the field
        // names are taken from are themselves proven complete against serde.
        let sampled: BTreeSet<String> = every_request()
            .iter()
            .map(|r| {
                serde_json::to_value(r).unwrap()["verb"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .chain(every_reply().iter().map(|r| {
                serde_json::to_value(r).unwrap()["reply"]
                    .as_str()
                    .unwrap()
                    .to_string()
            }))
            .chain(every_push().iter().map(|p| {
                serde_json::to_value(p).unwrap()["push"]
                    .as_str()
                    .unwrap()
                    .to_string()
            }))
            .collect();
        for variant in variants_of::<Request>("verb")
            .into_iter()
            .chain(variants_of::<Reply>("reply"))
            .chain(variants_of::<Push>("push"))
        {
            assert!(
                sampled.contains(&variant),
                "`{variant}` has no sample message, so its fields are checked against nothing"
            );
        }
    }

    #[test]
    fn every_field_the_host_emits_appears_on_the_page() {
        let mut documented = BTreeSet::new();
        for example in examples(&page()) {
            keys(&example.written, &mut documented);
        }
        let mut emitted = BTreeSet::new();
        for request in every_request() {
            keys(&serde_json::to_value(&request).unwrap(), &mut emitted);
        }
        for reply in every_reply() {
            keys(&serde_json::to_value(&reply).unwrap(), &mut emitted);
        }
        for push in every_push() {
            keys(&serde_json::to_value(&push).unwrap(), &mut emitted);
        }
        let undocumented: Vec<&String> = emitted.difference(&documented).collect();
        assert!(
            undocumented.is_empty(),
            "the host writes {undocumented:?}, and the protocol page never mentions them"
        );
    }

    #[test]
    fn the_page_states_the_version_this_build_speaks() {
        let stated = format!("protocol version {PROTO_VERSION}");
        assert!(
            page().contains(&stated),
            "the page never says `{stated}`, so a bumped version leaves it describing the old one"
        );
    }

    #[test]
    fn the_page_quotes_the_refusal_this_build_writes() {
        // Not a paraphrase of the refusal: the refusal, so the words a client
        // author reads are the words their log will show.
        let refusal =
            version_check(PROTO_VERSION + 1).expect_err("a version we cannot speak is refused");
        assert!(
            page().contains(&refusal),
            "the page does not quote what the host actually writes: {refusal}"
        );
    }

    #[test]
    fn the_documented_stream_greeting_is_the_one_the_host_parses() {
        let doc = page();
        let shown: Vec<Block> = blocks(&doc)
            .into_iter()
            .filter(|b| b.declared == "stream")
            .collect();
        assert!(!shown.is_empty(), "the page never shows a stream greeting");
        for block in shown {
            for line in block.body.lines().filter(|l| !l.trim().is_empty()) {
                assert!(
                    parse_stream_greeting(line).is_some(),
                    "the greeting the page shows is one the host would refuse: {line:?}"
                );
            }
        }
    }

    #[test]
    fn the_page_names_the_socket_and_what_every_pane_is_stamped_with() {
        let doc = page();
        let socket = host_socket_path("<key>");
        let name = socket
            .file_name()
            .and_then(|n| n.to_str())
            .expect("a socket name");
        assert!(
            doc.contains(name),
            "the page does not name the socket the host binds: {name}"
        );
        for var in [ENV_SESSION, ENV_PANE_ID, ENV_TAG] {
            assert!(
                doc.contains(var),
                "the page does not name {var}, which every pane is stamped with"
            );
        }
    }

    #[test]
    fn a_session_tag_is_minted_once_and_read_back_the_same() {
        let dir = std::env::temp_dir().join(format!("td-tag-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("session-t.tag");
        let first = session_tag_at(&path);
        let second = session_tag_at(&path);
        assert_eq!(first, second, "the second ask reads what the first minted");
        assert_eq!(first.len(), TAG_LEN);
        assert!(first.bytes().all(|b| TAG_ALPHABET.contains(&b)), "{first}");
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the tag file is private to the user");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_sessions_do_not_share_a_tag_and_a_corrupt_file_is_replaced() {
        let dir = std::env::temp_dir().join(format!("td-tag-test2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = session_tag_at(&dir.join("session-a.tag"));
        let b = session_tag_at(&dir.join("session-b.tag"));
        assert_ne!(a, b, "two sessions minted the same tag");
        let bad = dir.join("session-c.tag");
        std::fs::write(&bad, "not a tag at all\n").unwrap();
        let c = session_tag_at(&bad);
        assert_eq!(
            c.len(),
            TAG_LEN,
            "a corrupt file yields a well-formed tag: {c}"
        );
        assert_eq!(
            session_tag_at(&bad),
            c,
            "and the replacement is what the next asker reads"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
