//! The process that owns the terminals.
//!
//! A session host holds the pseudoterminals, the shells and agents running
//! inside them, and the authoritative emulator state for each — everything
//! that today dies when a window closes. Windows become clients: they attach,
//! they draw, and they are allowed to die without taking the work with them.
//!
//! It carries no user interface and never links one. That is not tidiness: it
//! is what lets the thing that must not die be a small program that does one
//! job, while the thing that dies often stays free to change.
//!
//! ## The handover, which is the only hard part
//!
//! A client attaching has missed everything printed so far, so it is sent a
//! snapshot of the grid and then the live byte stream. Between those two there
//! is a seam, and a byte that falls in it is either lost or drawn twice.
//!
//! The fence closes it, and the fence is the terminal's own lock. TD's read loop
//! (`vt::pump`) copies each chunk to the attached client and parses it in one
//! step under that lock, so a snapshot taken holding it cannot land inside a
//! chunk. Holding it, the snapshot is taken and the client's stream is
//! installed together, and every byte falls on exactly one side: read before,
//! and therefore already in the snapshot; or read after, and therefore sent
//! live.
//!
//! One kind of byte sits between those sides unless something moves it: output
//! inside a synchronized update (DEC 2026), which the core's parser holds back
//! until the program closes the update. It has been copied to nobody yet and
//! drawn nowhere yet. So the fence flushes any open update into the grid before
//! it encodes — which the parser can only be asked to do because it lives
//! inside the lock too. alacritty's loop kept its parser outside, and a
//! snapshot taken mid-update there silently left those bytes out.
//!
//! Until 2026-09-25 this fence was alacritty's `FairMutex` lease paired with its
//! unfair lock, correct only because alacritty's reader held the lease across a
//! whole read. Owning the loop made it one ordinary lock.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::vt::{self, Event as TermEvent, Listener, Msg, Notifier, TermMode, WindowSize};

use crate::gridwire;
use crate::hostproto::{
    host_socket_path, parse_stream_greeting, ClosedPane, GridCheck, Outcome, PaneGeom, PaneId,
    PaneInfo, Persisted, Push, Reply, Request, WireMode, DESKTOP_KEYS, ENV_PANE_ID, ENV_SESSION,
    ENV_TAG, LAYOUT_SCHEMA, PROTO_VERSION,
};
use crate::session::PaneRuntime;

/// How many chunks may queue for a client before it is considered gone.
///
/// A client that cannot keep up must not become the terminal's problem: the
/// pane's reader (its own `td-pump` thread, `vt/pump.rs`) is what sends into
/// this queue, so back-pressure here would stall the pane's reads, and with
/// them the program, behind a slow window. Past this depth the stream is
/// dropped, the client sees its socket close, and it re-attaches — which costs
/// a snapshot and is always correct, because a snapshot is the truth.
const SINK_DEPTH: usize = 512;

/// Somewhere a pane's output goes: one attached client's byte stream.
///
/// Owns a thread rather than writing inline, for the same reason as the depth
/// limit — a socket write that blocks would block the emulator.
struct Sink {
    chunks: SyncSender<Vec<u8>>,
    /// Bytes handed to this client, the opening snapshot included.
    ///
    /// The client counts what it reads off the socket; this counts what was
    /// written to it, and a divergence check is meaningless unless the two are
    /// counting the same bytes. Incremented only after the queue accepts a
    /// chunk, so a chunk dropped for a client that fell behind is never
    /// claimed as sent.
    enqueued: AtomicU64,
    /// Which attachment this is.
    ///
    /// A superseded client is still reading its socket when its successor
    /// takes over, and it will notice the takeover a moment later. Without a
    /// serial it cannot tell "my stream ended" from "the pane has no stream",
    /// so on the way out it tidies away whatever it finds — which by then is
    /// the new window's. That bug is invisible to every test that attaches
    /// once, and presents as a terminal going dead seconds after a reattach.
    serial: u64,
}

impl Sink {
    fn new(stream: UnixStream, serial: u64) -> Self {
        let (chunks, queue) = sync_channel::<Vec<u8>>(SINK_DEPTH);
        std::thread::spawn(move || {
            let mut stream = stream;
            for chunk in queue {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
            }
            // Dropping the stream closes it, which is how the client learns
            // that it is no longer attached.
            let _ = stream.shutdown(std::net::Shutdown::Both);
        });
        Self {
            chunks,
            enqueued: AtomicU64::new(0),
            serial,
        }
    }

    /// Queue bytes. `false` means this client is gone or too far behind, and
    /// the caller should drop it.
    fn send(&self, bytes: &[u8]) -> bool {
        if self.chunks.try_send(bytes.to_vec()).is_err() {
            return false;
        }
        self.enqueued
            .fetch_add(bytes.len() as u64, Ordering::SeqCst);
        true
    }

    /// How far down this client's stream we are.
    fn enqueued(&self) -> u64 {
        self.enqueued.load(Ordering::SeqCst)
    }
}

/// A pane's output, on its way to the emulator, copied to whoever is watching.
///
/// The copy happens on the read loop's thread, under the terminal's lock, just
/// before the chunk is parsed — which is what makes the attach fence work. Tee
/// somewhere else and the ordering guarantee evaporates.
struct HostTap {
    sink: Arc<Mutex<Option<Sink>>>,
    /// Set whenever this pane produces anything, and cleared by whoever asks.
    ///
    /// A flag rather than a timestamp, and deliberately: this runs on the
    /// reader thread for every chunk of every pane, and asking the clock there
    /// would put a syscall in the path a keystroke's echo takes. Whether
    /// anything was said since the last look is all a twelve-hour idle needs to
    /// know.
    spoke: Arc<AtomicBool>,
    /// Rewrites a picture sent by reference — a temporary file, shared
    /// memory — into one carrying its pixels, in the copy the window gets.
    /// This tap runs before the host's own core parses the chunk, and that
    /// core deletes what it reads, so here is the only place the window's copy
    /// can still be made. See [`crate::picturewire`].
    pictures: crate::picturewire::Inliner,
    /// The attachment the last chunk was copied to, by serial, so a window
    /// attached since then is noticed at its first chunk.
    fed: Option<u64>,
}

impl vt::pump::Tap for HostTap {
    fn tap(&mut self, bytes: &[u8]) {
        self.spoke.store(true, Ordering::Relaxed);
        // A window attached since the last chunk has a snapshot taken between
        // two chunks, and if that fell inside a picture being copied through,
        // what is left of it is not for this window (`join_mid_stream`).
        let attached = self.sink.held().as_ref().map(|sink| sink.serial);
        if attached.is_some() && attached != self.fed {
            self.pictures.join_mid_stream();
        }
        self.fed = attached;
        self.pictures.watched(attached.is_some());
        let bytes = self.pictures.feed(bytes);
        if bytes.is_empty() {
            return;
        }
        let mut held = self.sink.held();
        if let Some(sink) = held.as_ref() {
            if !sink.send(&bytes) {
                // Gone or hopelessly behind: drop it here rather than letting
                // the queue grow. The client re-attaches.
                *held = None;
            }
        }
    }
}

/// Take a `std` lock whether or not a thread panicked while holding it.
///
/// The host is never restarted and owns every pane, so a lock that stays
/// poisoned after one panic would leave a process that is up while every
/// window and agent has lost it: each later request panics on its first look.
/// Every lock in this file guards state that is valid between any two of its
/// statements — single assignments, a map insert or remove, a counter, the
/// `()` that serialises writers of a file replaced by an atomic rename — so
/// the value a recovered lock hands back is one a reader could have seen
/// anyway. The commit that brought this in names what each lock can expose.
trait Held<T: ?Sized> {
    fn held(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> Held<T> for Mutex<T> {
    fn held(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A pane's geometry in the shape the core and the kernel take it.
fn window_size(geom: PaneGeom) -> WindowSize {
    WindowSize {
        num_lines: geom.rows,
        num_cols: geom.cols,
        cell_width: geom.cell_width,
        cell_height: geom.cell_height,
    }
}

/// The size a pane's core is told: its grid, and one cell's pixels.
fn term_size(geom: PaneGeom) -> vt::TermSize {
    vt::TermSize::new(
        geom.cols as usize,
        geom.rows as usize,
        geom.cell_width,
        geom.cell_height,
    )
}

/// Ships terminal events off the reader thread. The host answers some of them
/// (a program asking what the terminal is gets an answer) and records others.
///
/// The title is recorded here, on the reader thread, rather than by the thread
/// the events are shipped to. The core calls this while it parses a chunk,
/// under the terminal's lock, so the title and the grid an attach snapshots
/// under that lock describe the same moment. Recorded on the far side of the
/// channel, a title set in the last chunk before an attach could still be in
/// flight: the window would miss it in the snapshot and, the chunk being
/// parsed already, never see it live either.
struct HostProxy {
    events: Sender<TermEvent>,
    title: Arc<Mutex<Option<String>>>,
}

impl Listener for HostProxy {
    fn send_event(&self, event: TermEvent) {
        match &event {
            TermEvent::Title(title) => {
                *self.title.held() = Some(title.clone());
            }
            TermEvent::ResetTitle => *self.title.held() = None,
            _ => {}
        }
        let _ = self.events.send(event);
    }
}

/// One live terminal.
struct HostPane {
    term: vt::Shared,
    /// Where keystrokes go.
    input: Notifier,
    sink: Arc<Mutex<Option<Sink>>>,
    shell_pid: u32,
    /// Our own handle on the pseudoterminal master, never read from and never
    /// written to. It exists for the one question only the process holding a
    /// master may ask — which process group is in the foreground — which is
    /// why the watcher and the checkpoint had to move here with the terminals.
    master: vt::pty::Monitor,
    /// The size the pane is now. Shared with the thread that answers a
    /// program's size questions, which must read it at the moment it answers:
    /// a copy taken at spawn answered every question with the size the pane
    /// was born at (#718).
    geom: Arc<Mutex<PaneGeom>>,
    ended: Arc<AtomicBool>,
    /// What the last checkpoint read: where the pane is, and what would put
    /// its agent back. Seeded with the spawn request, then replaced by
    /// readings.
    runtime: Mutex<PaneRuntime>,
    /// What the last watcher tick saw in the foreground, and `None` until one
    /// has.
    mode: Mutex<Option<WireMode>>,
    /// Whether an agent runs under this pane's shell, and since when not.
    agent: Mutex<AgentHere>,
    /// Whether the last watcher tick found the alternate screen up.
    ///
    /// Kept because the interesting thing is the *transition*. A client that
    /// attached while a full-screen program was running was sent that program's
    /// screen and nothing else — the alternate grid is the only one a snapshot
    /// can read — so its scrollback starts empty behind it, and the moment the
    /// program exits is the moment that has to be repaired.
    on_alt: AtomicBool,
    /// The title the program in this pane set last (OSC 0 or 2), and `None`
    /// until it sets one or after it resets it. Written by [`HostProxy`] as the
    /// core parses, read by [`HostPane::snapshot`].
    ///
    /// A window that attaches starts every pane at the placeholder title, and
    /// a program sets its title when something changes, not on a clock: an
    /// idle agent's pane read `shell` for hours after a window swap (#1117).
    title: Arc<Mutex<Option<String>>>,
}

/// Whether the agent whose resume line a pane keeps is still running in it.
///
/// The line itself cannot say. A reading that finds no agent never clears it,
/// because that is also what a pane reads while the machine is shutting down
/// and its agents were stopped first, and clearing it there would lose every
/// agent's place. So an agent a person quit stayed on record as running: the
/// next host started it again, and asking for its conversation again was
/// answered with the shell it had left (#1675).
#[derive(Clone, Copy, Debug, PartialEq)]
enum AgentHere {
    /// None has been seen. The line may be one that was typed a moment ago.
    Unseen,
    Running,
    /// One ran here, and since this moment the shell has been at its prompt
    /// with no agent under it.
    Left(Instant),
}

/// How long a pane's agent must have been gone before a new host leaves it
/// gone. A shutdown stops the agents first and the host within a minute or
/// two, and those agents are to come back.
const QUIT_FOR: Duration = Duration::from_secs(10 * 60);

impl AgentHere {
    fn after(self, agent_in_front: bool, gone: impl FnOnce() -> bool) -> Self {
        match self {
            _ if agent_in_front => AgentHere::Running,
            AgentHere::Running if gone() => AgentHere::Left(Instant::now()),
            same => same,
        }
    }
}

/// What a spawn did.
pub struct Spawn {
    pub info: PaneInfo,
    /// Whether a terminal was actually started, or this session was already
    /// running the recipe it was asked for.
    pub started: bool,
}

impl HostPane {
    /// Whether this pane is the one already running `recipe`.
    ///
    /// A pane whose child has gone is not running anything, whatever it was
    /// started to run — its leaf wants a fresh terminal, not a binding to a
    /// corpse.
    ///
    /// Only a recipe that names a CONVERSATION can be run twice in a way that
    /// costs anything, so only one of those suppresses a spawn. `claude`,
    /// `claude --continue` and `codex resume --last` name none: they are a
    /// request for an agent, and refusing the second of them hands one pane's
    /// terminal to two leaves — which is the failure this check exists to
    /// prevent, reached by the check itself. It bit the client's own repair for
    /// this, which rewrites a repeated recipe down to bare `claude` and then
    /// asked for two of them.
    ///
    /// Nor is one whose agent has left, unless it is asleep: then the pane is
    /// where it wakes.
    fn runs(&self, recipe: &str, asleep: impl FnOnce() -> bool) -> bool {
        crate::session::resume_session_id(recipe).is_some()
            && !self.ended.load(Ordering::SeqCst)
            && (!matches!(*self.agent.held(), AgentHere::Left(_)) || asleep())
            && self.runtime.held().resume.as_deref().is_some_and(|line| {
                crate::session::resume_session_id(line) == crate::session::resume_session_id(recipe)
            })
    }

    /// What a window attaching now is sent first: the title the program set
    /// last, then the grid. Call under the terminal's lock, as `term` proves.
    ///
    /// The title goes in front of the paint rather than after it, so the
    /// snapshot still ends with its modes and its tail stays recognisable.
    fn snapshot(&self, term: &vt::Term) -> Vec<u8> {
        let mut out = match self.title.held().as_deref() {
            Some(title) => gridwire::title_sequence(title).into_bytes(),
            None => Vec::new(),
        };
        out.extend(gridwire::encode_snapshot(term));
        out
    }

    fn info(&self, pane: PaneId) -> PaneInfo {
        let runtime = self.runtime.held();
        PaneInfo {
            pane,
            shell_pid: self.shell_pid,
            cwd: runtime.cwd.clone(),
            resume: runtime.resume.clone(),
            mode: self.mode.held().clone(),
            attached: self.sink.held().is_some(),
            ended: self.ended.load(Ordering::SeqCst),
            geom: *self.geom.held(),
        }
    }
}

/// How often a host looks at its own panes.
///
/// Two clocks, each with two speeds. The attached numbers are the ones a window
/// has always run: 800 ms to notice what a pane is running, 30 s to write down
/// where it is. The detached ones are the bill for the whole feature — hosts
/// now outlive the windows watching them, so a fleet of headless hosts polling
/// at window speed would be a battery drain nobody asked for and nobody can
/// see.
#[derive(Clone, Copy, Debug)]
pub struct Cadence {
    pub watch_attached: Duration,
    pub watch_detached: Duration,
    pub checkpoint_attached: Duration,
    pub checkpoint_detached: Duration,
    /// How long a host nobody is using waits before it stops.
    pub idle_exit: Duration,
    /// How often it looks to see whether that has happened.
    pub idle_check: Duration,
}

impl Default for Cadence {
    fn default() -> Self {
        Self {
            watch_attached: Duration::from_millis(800),
            watch_detached: Duration::from_secs(5),
            checkpoint_attached: Duration::from_secs(30),
            checkpoint_detached: Duration::from_secs(5 * 60),
            // Twelve hours, decided at Gate 2 and recorded under "Host
            // lifetime". Generous on purpose: it needs no heuristic about
            // whether a silent agent is thinking, and a heuristic is what would
            // eventually kill something irreplaceable in a way nobody could
            // reproduce.
            idle_exit: Duration::from_secs(12 * 60 * 60),
            idle_check: Duration::from_secs(5 * 60),
        }
    }
}

impl Cadence {
    fn watch(&self, attended: bool) -> Duration {
        if attended {
            self.watch_attached
        } else {
            self.watch_detached
        }
    }

    fn checkpoint(&self, attended: bool) -> Duration {
        if attended {
            self.checkpoint_attached
        } else {
            self.checkpoint_detached
        }
    }
}

/// A control connection's write half, shared by the two things that write to
/// it: the answer to a verb, and a push, which answers nothing.
///
/// One mutex, so two lines can never interleave into one. It is held only for
/// as long as a single small write, and the socket carries a send timeout, so a
/// client that has stopped reading holds up nobody but itself.
struct Conn {
    id: u64,
    write: Mutex<UnixStream>,
    /// The pid on the other end of this control connection (SO_PEERCRED at
    /// accept). Recorded for one narrow use: a `window` hello writes it so an
    /// agent's `terminal-delight mcp` relay can find the window's ctl socket —
    /// which it can no longer reach by walking its own process tree, because a
    /// hosted pane is a child of the host, not the window. It gates nothing and
    /// drops no connection: this is not steal.
    peer_pid: Option<u32>,
}

impl Conn {
    fn new(id: u64, stream: UnixStream, peer_pid: Option<u32>) -> Self {
        Self {
            id,
            write: Mutex::new(stream),
            peer_pid,
        }
    }

    /// Write one line. `false` means this connection is finished.
    fn say(&self, line: &str) -> bool {
        let mut out = self.write.held();
        out.write_all(line.as_bytes()).is_ok()
    }
}

/// The most live terminals one host will hold.
///
/// Generous, and a sanity cap rather than a policy: the real per-window limit
/// is the client's `MAX_PANES` of four, and this is the number that stops a
/// script talking to the socket in a loop from spawning until the machine
/// falls over. In a house that runs agents in loops that is a live class of
/// accident rather than a hypothetical one. It must stay well above
/// `LEGACY_PANE_CEILING` so that restoring an old eight-pane layout never
/// meets it.
pub const HOST_PANE_SANITY_CAP: usize = 64;

/// How many terminals whose child has exited stay in the table.
///
/// They cannot leave the moment they die. A window that has just seen a stream
/// end asks the host whether the terminal exited or was taken from it, and a
/// pane the host has already forgotten answers "exited" to both — which is the
/// wrong answer to one of them, and costs a running pane its place on screen.
/// So the dead are kept, and kept bounded: oldest first, by ids that only ever
/// go up. Sixteen is enough for any window to have asked its question long
/// before the answer is evicted.
///
/// This is deliberately not the third state that a held-for-a-person pane will
/// need. A terminal whose child exited on its own and one a person closed and
/// may want back are different facts, and collapsing them here would leave the
/// close-undo work with nowhere to put the difference.
const EXITED_KEEP: usize = 16;

/// How long a write to a client may take before that client is written off.
///
/// A push is a hundred-odd bytes into a socket somebody is reading; taking a
/// quarter of a second over it means nobody is. The number matters because this
/// write happens on the watcher's thread, and a clock that can be stopped by
/// one wedged window is not a clock.
const WRITE_WITHIN: Duration = Duration::from_millis(250);

/// The clock the upkeep threads sleep on, and the bell that cuts a sleep short.
///
/// A detached checkpoint sleeps five minutes, and a window arriving must not
/// have to wait out the rest of it to be served — so attaching rings this, both
/// loops wake, and the next tick is at attached speed. It counts rings rather
/// than raising a flag because two loops are listening, and a flag one of them
/// clears is a wake the other never hears.
struct Upkeep {
    rung: Mutex<u64>,
    bell: Condvar,
}

impl Upkeep {
    fn new() -> Self {
        Self {
            rung: Mutex::new(0),
            bell: Condvar::new(),
        }
    }

    fn ring(&self) {
        *self.rung.held() += 1;
        self.bell.notify_all();
    }

    /// Sleep until the bell rings or `period` is up, whichever comes first.
    fn listen(&self, heard: &mut u64, period: Duration) {
        let rung = self.rung.held();
        let (rung, _) = self
            .bell
            .wait_timeout_while(rung, period, |rung| *rung == *heard)
            .unwrap_or_else(PoisonError::into_inner);
        *heard = *rung;
    }
}

/// A client's hold on a pane, and the proof it still has it.
pub struct Attachment {
    /// What was attached to. Nothing reads it yet — the control reply that
    /// carries it back to a window arrives with the window, in the attach
    /// slice — but attaching without reporting what you attached to would be
    /// the sort of API that gets one added later in a hurry.
    #[allow(dead_code)]
    pub info: PaneInfo,
    pub serial: u64,
}

/// Everything one session's host owns.
pub struct Host {
    key: String,
    /// What a pane runs instead of the login shell, if anything.
    ///
    /// Read once, here, rather than at every spawn: it is a property of the
    /// host process, and reading the environment repeatedly from threads that
    /// serve connections is how a program acquires a race it cannot see.
    shell: Option<String>,
    panes: Mutex<HashMap<PaneId, Arc<HostPane>>>,
    next_pane: AtomicU64,
    /// Which run of a host this is, written on every layout whose pane numbers
    /// are its own ([`crate::hostctl::run_of`]).
    run: Option<String>,
    next_serial: AtomicU64,
    shutdown: AtomicBool,
    upkeep: Arc<Upkeep>,
    /// Whether any pane has produced output since this was last asked.
    spoke: Arc<AtomicBool>,
    /// When this host was first found doing nothing, or `None` if it is not.
    idle_since: Mutex<Option<Instant>>,
    /// Where this session's saved state lives, and what to write into it.
    ///
    /// `None` in a host nobody has told, which is every host in this file's
    /// tests. A checkpoint with nowhere to write writes nothing, rather than
    /// working out a path and writing over somebody's real session.
    state_file: Mutex<Option<std::path::PathBuf>>,
    /// The last layout a client handed over, and the shape it said it was.
    layout: Mutex<Option<(u32, toml::Value)>>,
    /// Held for the whole of a write, so only one happens at a time.
    ///
    /// Two things in this process write the session file — a client's `save`
    /// on its own connection, and the checkpoint on the upkeep thread — and
    /// without this they overlap. The shrink guard reads what is on disk and
    /// then writes, and another write landing between those two makes the
    /// reading it decided on stale; and `last_written` could name one write
    /// while the disk holds another.
    ///
    /// Being the session's single writer is a claim about processes; this is
    /// what makes it true inside one.
    writing: Mutex<()>,
    /// The file's contents as this host last left them, so a write it did not
    /// make can be told from one it did.
    ///
    /// The text rather than a timestamp: exact, and it cannot be defeated by
    /// two writes landing inside one tick of whatever resolution the filesystem
    /// keeps. A session file is a few kilobytes.
    last_written: Mutex<Option<String>>,
    /// Control connections that asked to be told when something changes.
    watchers: Mutex<Vec<Arc<Conn>>>,
    /// The windows connected now, by connection. One is here from its hello,
    /// before it has attached a single pane.
    windows: Mutex<std::collections::HashSet<u64>>,
    next_conn: AtomicU64,
    /// How many times each clock has come round. Nothing in production reads
    /// them; they are how a test tells a host that has backed off from one that
    /// has stopped.
    watches: AtomicU64,
    checkpoints: AtomicU64,
}

impl Drop for Host {
    /// Cut short whatever the upkeep threads are sleeping through, so a dropped
    /// host's threads notice within a wake rather than within five minutes.
    fn drop(&mut self) {
        self.upkeep.ring();
    }
}

impl Host {
    pub fn new(key: impl Into<String>) -> Arc<Self> {
        let shell = std::env::var_os("TD_HOST_SHELL")
            .filter(|v| !v.is_empty())
            .map(|v| v.to_string_lossy().into_owned());
        Self::with_shell(key, shell)
    }

    pub fn with_shell(key: impl Into<String>, shell: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            key: key.into(),
            shell,
            panes: Mutex::new(HashMap::new()),
            next_pane: AtomicU64::new(1),
            run: crate::hostctl::run_of(std::process::id()),
            next_serial: AtomicU64::new(1),
            shutdown: AtomicBool::new(false),
            upkeep: Arc::new(Upkeep::new()),
            spoke: Arc::new(AtomicBool::new(false)),
            idle_since: Mutex::new(None),
            state_file: Mutex::new(None),
            writing: Mutex::new(()),
            layout: Mutex::new(None),
            last_written: Mutex::new(None),
            watchers: Mutex::new(Vec::new()),
            windows: Mutex::default(),
            next_conn: AtomicU64::new(1),
            watches: AtomicU64::new(0),
            checkpoints: AtomicU64::new(0),
        })
    }

    /// [`Host::spawn_pane_on`] on the host's own desktop: what a test means by
    /// a pane. A window's request always says which desktop it is on.
    #[cfg(test)]
    pub fn spawn_pane(
        &self,
        cwd: Option<String>,
        resume: Option<String>,
        geom: PaneGeom,
    ) -> io::Result<Spawn> {
        self.spawn_pane_on(cwd, resume, geom, None)
    }

    /// Start a terminal: a real pseudoterminal, a real child, and an emulator
    /// whose grid is the truth every client will be shown.
    ///
    /// It starts on the desktop of the window asking. `desktop`
    /// is that window's display connection; the new terminal gets it in place
    /// of the host's own, which can be from a desktop long gone or from before
    /// there was one (issue 1043). An agent resumed here is typed into that
    /// terminal, so it inherits the same. Only [`DESKTOP_KEYS`] are taken
    /// from it, and a variable the window did not send is left as the host
    /// has it rather than cleared or invented.
    pub fn spawn_pane_on(
        &self,
        cwd: Option<String>,
        resume: Option<String>,
        geom: PaneGeom,
        desktop: Option<&std::collections::BTreeMap<String, String>>,
    ) -> io::Result<Spawn> {
        // The pane table is held from the check to the insert, and that is the
        // whole of the fix rather than an implementation detail. A client
        // deciding what to start compares a saved layout against a list it took
        // a moment earlier, so an agent can begin in a pane the list never
        // showed and the client starts a second copy of it. Two agents on one
        // conversation, both billing, both writing the same transcript. Only
        // the process that holds the table and does the spawning can check
        // without a gap.
        let mut panes = self.panes.held();
        if let Some(recipe) = resume.as_deref() {
            if let Some((id, running)) = panes
                .iter()
                .find(|(id, pane)| pane.runs(recipe, || self.asleep(**id)))
            {
                return Ok(Spawn {
                    info: running.info(*id),
                    started: false,
                });
            }
        }
        // Every terminal this host has ever held arrived through here, so this
        // is the one place where both of its bounds can be kept. The dead are
        // pruned first: they are what a long-running host accumulates, and a
        // corpse must not be able to hold the cap against a live pane.
        forget_the_oldest_dead(&mut panes);
        let live = panes
            .values()
            .filter(|pane| !pane.ended.load(Ordering::SeqCst))
            .count();
        if live >= HOST_PANE_SANITY_CAP {
            return Err(io::Error::other(format!(
                "this session already holds its limit of {HOST_PANE_SANITY_CAP} terminals"
            )));
        }
        let pane = PaneId(self.next_pane.fetch_add(1, Ordering::SeqCst));
        let mut options = vt::pty::Options {
            working_directory: cwd
                .as_ref()
                .map(std::path::PathBuf::from)
                .filter(|d| d.is_dir()),
            ..Default::default()
        };
        // Anything running in this pane can now find out where it is without
        // walking /proc and guessing — which is how session identity used to
        // be inferred, and how it used to be inferred wrongly.
        options
            .env
            .insert(ENV_SESSION.to_string(), self.key.clone());
        options
            .env
            .insert(ENV_PANE_ID.to_string(), pane.0.to_string());
        // And the tag the window's bench signs its typed lines with, so what
        // runs here can tell an operator's line from one it merely read.
        // Minted on first use by whichever side asks first — see
        // [`crate::surfacefeed::session_tag`].
        options.env.insert(
            ENV_TAG.to_string(),
            crate::surfacefeed::session_tag(&self.key),
        );
        for (key, value) in desktop.into_iter().flatten() {
            if DESKTOP_KEYS.contains(&key.as_str()) && !value.is_empty() && !value.contains('\0') {
                options.env.insert(key.clone(), value.clone());
            }
        }
        if self.shell.is_none() {
            if let Err(error) = crate::skills::shell_environment(&mut options.env) {
                eprintln!("TD skill command bridge unavailable: {error}");
            }
        }
        if let Some(program) = &self.shell {
            options.shell = Some((program.clone(), vec![]));
        }

        let pty = vt::pty::spawn(&options, window_size(geom))?;
        let shell_pid = pty.child().id();
        // Taken before the pseudoterminal is handed to the read loop, and the
        // reason the foreground watcher can live here at all.
        let master = pty.monitor();
        let sink: Arc<Mutex<Option<Sink>>> = Arc::new(Mutex::new(None));
        let (events, incoming) = std::sync::mpsc::channel();
        let tap = HostTap {
            sink: sink.clone(),
            spoke: self.spoke.clone(),
            pictures: Default::default(),
            fed: None,
        };

        let title = Arc::new(Mutex::new(None));
        let proxy: Arc<dyn Listener> = Arc::new(HostProxy {
            events,
            title: title.clone(),
        });
        let term = vt::shared(vt::Term::new(term_size(geom), proxy.clone()));
        let (input, _thread) =
            vt::pump::spawn(term.clone(), proxy, Box::new(pty), Some(Box::new(tap)))?;
        let answers = input.clone();

        let ended = Arc::new(AtomicBool::new(false));
        let exit_flag = ended.clone();
        let exit_sink = sink.clone();
        let geom = Arc::new(Mutex::new(geom));
        let live_geom = geom.clone();
        std::thread::spawn(move || {
            for event in incoming {
                match event {
                    // A program asking the terminal a question — its size, or
                    // simply what it is — gets its answer here, exactly once.
                    // Answered anywhere else and an interactive program hangs
                    // waiting; answered twice and it reads the second reply as
                    // input the user typed.
                    TermEvent::PtyWrite(text) => {
                        answers.notify(text.into_bytes());
                    }
                    // `CSI 14 t`, answered from the size the pane is at the
                    // moment of asking — `resize` writes the same geometry
                    // this reads. (`CSI 16 t` arrives as a `PtyWrite`: the
                    // core answers it from the cell size it was last told.)
                    TermEvent::TextAreaSizeRequest(format) => {
                        let now = *live_geom.held();
                        answers.notify(format(window_size(now)).into_bytes());
                    }
                    // The program in this terminal is gone, so the stream
                    // watching it is over. Nothing else tells a window: the
                    // socket stays open on its own, and a window drawing a
                    // terminal whose shell exited has no way to find out.
                    //
                    // **The flag first, then the hangup, and the order is
                    // load-bearing.** A window that sees its stream close asks
                    // whether the pane is still running, because a stream also
                    // closes when somebody takes the pane away, and `ended` is
                    // the difference between the two. The close is *caused by*
                    // dropping the sink, which happens after the store, so any
                    // observation of the close happens after it — the window
                    // cannot see the hangup and then be told the pane is fine.
                    //
                    // `Exit` as well as `ChildExit`: the read loop sends a
                    // status only when it could read one, and `Exit` always,
                    // last. A pane whose status was lost has still ended.
                    TermEvent::ChildExit(_) | TermEvent::Exit => {
                        exit_flag.store(true, Ordering::SeqCst);
                        *exit_sink.held() = None;
                    }
                    _ => {}
                }
            }
        });

        let host_pane = Arc::new(HostPane {
            term,
            input,
            sink,
            shell_pid,
            master,
            geom,
            ended,
            // The directory it was asked for is a claim, and the first
            // checkpoint replaces it with a reading. Nothing is claimed about
            // the agent inside it until something has looked.
            // Both seeded with what this pane was asked to be, and both
            // replaced by readings once there is something to read. The recipe
            // has to be here before the agent has started, or a second spawn
            // arriving in that gap would find nothing and start it again.
            runtime: Mutex::new(PaneRuntime {
                cwd,
                resume: resume.clone(),
            }),
            mode: Mutex::new(None),
            agent: Mutex::new(AgentHere::Unseen),
            on_alt: AtomicBool::new(false),
            title,
        });
        // Typed here rather than by the window, because the host is what
        // decided not to type it a second time. It goes into the same input
        // queue a person's keystrokes do and waits for the shell's first read.
        // Whether a recipe is safe to resume is settled where it is recorded —
        // `session::safe_resume_id` — and a client that wanted to type this
        // itself could always open a byte stream and do so.
        if let Some(recipe) = resume {
            host_pane
                .input
                .send(Msg::Input(format!("{recipe}\n").into_bytes().into()));
        }
        let info = host_pane.info(pane);
        panes.insert(pane, host_pane);
        drop(panes);
        // New work for both clocks. A host nobody is watching sleeps five
        // minutes between checkpoints, and a pane that has just appeared must
        // not spend them unread — a restore starting four of them would leave a
        // whole layout unknown for as long.
        self.upkeep.ring();
        Ok(Spawn {
            info,
            started: true,
        })
    }

    pub fn list_panes(&self) -> Vec<PaneInfo> {
        let panes = self.panes.held();
        let mut out: Vec<PaneInfo> = panes.iter().map(|(id, p)| p.info(*id)).collect();
        out.sort_by_key(|i| i.pane);
        out
    }

    /// Whether any client currently holds a pane's stream.
    pub fn attended(&self) -> bool {
        self.panes.held().values().any(|p| p.sink.held().is_some())
    }

    /// Whether a window has this session: one holds a pane's stream, or one
    /// other than `asking` has said hello and not gone. Without the second, a
    /// launch in the moment between a window's hello and its first pane read
    /// the session as free and took its panes (issue 1651).
    fn has_a_window(&self, asking: Option<u64>) -> bool {
        self.attended() || self.windows.held().iter().any(|id| Some(*id) != asking)
    }

    /// Type into a pane.
    pub fn write_to(&self, pane: PaneId, bytes: Vec<u8>) -> bool {
        let panes = self.panes.held();
        match panes.get(&pane) {
            Some(p) => p.input.send(Msg::Input(bytes.into())),
            None => false,
        }
    }

    /// One pane, out from under the table's lock, for a verb that goes on to
    /// take the pane's terminal lock.
    ///
    /// That lock is held while the read loop parses a chunk, and parsing can
    /// now take a while: a picture is read and decoded inside it. Waiting for
    /// one pane's lock while holding the table would stop every other pane's
    /// keystrokes, spawns and attaches behind it — the reason [`pane_list`]
    /// exists, applied to the verbs that name one pane.
    ///
    /// [`pane_list`]: Host::pane_list
    fn pane(&self, pane: PaneId) -> Option<Arc<HostPane>> {
        self.panes.held().get(&pane).cloned()
    }

    pub fn resize(&self, pane: PaneId, geom: PaneGeom) -> Outcome<()> {
        let Some(p) = self.pane(pane) else {
            return Outcome::Err(format!("no pane {pane}"));
        };
        *p.geom.held() = geom;
        p.input.resize(window_size(geom));
        p.term.lock().resize(term_size(geom));
        Outcome::Ok(())
    }

    /// Attach a client's byte stream to a pane: snapshot, then live output,
    /// with nothing lost or doubled between them.
    ///
    /// Supersedes whoever held it. A window relaunching after a crash must not
    /// be refused by the ghost of the window it is replacing, so the newest
    /// attach wins and the previous stream is closed.
    pub fn attach(&self, pane: PaneId, stream: UnixStream) -> Outcome<Attachment> {
        let Some(p) = self.pane(pane) else {
            return Outcome::Err(format!("no pane {pane}"));
        };

        // The fence. The read loop copies and parses each chunk under this
        // lock, so holding it waits out any chunk in flight and the grid below
        // is complete as of that moment — once an open synchronized update has
        // been drawn into it (see the module note).
        let mut term = p.term.lock();
        term.flush_sync();

        let snapshot = p.snapshot(&term);
        let serial = self.next_serial.fetch_add(1, Ordering::SeqCst);
        let sink = Sink::new(stream, serial);
        // The snapshot is queued before the stream is installed, so it cannot
        // arrive behind the live bytes that follow it.
        if !sink.send(&snapshot) {
            return Outcome::Err("client went away during the handover".into());
        }
        *p.sink.held() = Some(sink);

        drop(term);
        // The same rule, through the other door: a client can attach to a pane
        // whose child went while nobody was watching, and a stream that never
        // closes would leave it drawing a dead terminal for as long as the
        // window is open. It is shown the final screen — the snapshot is
        // already queued — and then the stream ends, which is the truth.
        //
        // Read after installing, never before. An exit landing between the two
        // would otherwise be missed by both: the exit thread would clear a sink
        // that was not there yet, and this would install one over a pane whose
        // child had already gone.
        if p.ended.load(Ordering::SeqCst) {
            *p.sink.held() = None;
        }
        // Somebody is watching again. Both clocks are sleeping through a
        // detached period, and waiting one out before serving a window that has
        // already arrived is the sort of lag nobody can attribute later.
        self.upkeep.ring();
        Outcome::Ok(Attachment {
            info: p.info(pane),
            serial,
        })
    }

    /// Let go of a pane's stream, but only if it is still the one this client
    /// was given. A client that has been superseded owns nothing to release.
    pub fn detach(&self, pane: PaneId, serial: u64) {
        let panes = self.panes.held();
        let Some(p) = panes.get(&pane) else { return };
        let mut held = p.sink.held();
        if held.as_ref().is_some_and(|sink| sink.serial == serial) {
            *held = None;
        }
    }

    /// What this pane's authoritative grid hashes to, and how far down the
    /// attached client's stream that reading was taken.
    ///
    /// Under the same fence as the handover, and for the same reason. The read
    /// loop copies, counts and parses each chunk under the terminal's lock, so
    /// the hash and the byte count read under it describe the same moment. Taken outside it they would describe two, and the gap between
    /// them is precisely the quantity the guard measures — a guard fed a hash
    /// and an offset from different instants would report divergence for
    /// nothing, which is worse than no guard, because a loud repair costs a
    /// full snapshot every time it fires.
    ///
    /// No synchronized update is flushed here, unlike the handover: the window
    /// has read the same bytes and holds the same update open, so the two
    /// grids agree as they stand, and flushing one side would make them differ.
    pub fn grid_check(&self, pane: PaneId) -> Outcome<GridCheck> {
        let Some(p) = self.pane(pane) else {
            return Outcome::Err(format!("no pane {pane}"));
        };
        let term = p.term.lock();
        let held = p.sink.held();
        let Some(sink) = held.as_ref() else {
            // Nobody is reading this pane, so there is no stream and no offset
            // into one. Answering zero would hand a client a number it could
            // compare against and be confidently wrong about.
            return Outcome::Err(format!("pane {pane} has no attached client"));
        };
        Outcome::Ok(GridCheck {
            pane,
            stream_offset: sink.enqueued(),
            hash: gridwire::grid_hash(&term),
        })
    }

    /// Close a pane: hang up its owned process group, the way a terminal window
    /// closing always has.
    ///
    /// This is the only thing that kills. A client disconnecting, crashing or
    /// being replaced does not come through here.
    pub fn close_pane(&self, pane: PaneId) -> Outcome<ClosedPane> {
        let Some(p) = self.panes.held().remove(&pane) else {
            return Outcome::Err(format!("no pane {pane}"));
        };
        // The loop owns the unreaped child. A number cached in this table must
        // never authorize a signal, especially for an already-ended pane.
        // Waiting happens outside the pane-table lock.
        let cleanup = p.input.close();
        Outcome::Ok(ClosedPane {
            shell_pid: p.shell_pid,
            signalled: cleanup.as_ref().is_some_and(|r| r.hangup_sent),
            cleanup,
        })
    }

    pub fn pane_count(&self) -> usize {
        self.panes.held().len()
    }

    /// Every pane, out from under the table's lock.
    ///
    /// The upkeep reads `/proc` and takes each terminal's own lock, and doing
    /// either while holding the pane table would stall every verb behind a
    /// process that happens to be stopped.
    fn pane_list(&self) -> Vec<(PaneId, Arc<HostPane>)> {
        self.panes
            .held()
            .iter()
            .map(|(id, pane)| (*id, pane.clone()))
            .collect()
    }

    /// Take over writing this session's saved state, seeding from whatever is
    /// already on disk.
    ///
    /// The seed is what makes a host useful before any window has spoken to it:
    /// a checkpoint can merge fresh working directories into the layout that
    /// was there when it started, rather than having nothing to merge into and
    /// writing nothing for as long as nobody saves.
    pub fn persist_to(&self, path: std::path::PathBuf) {
        let found = std::fs::read_to_string(&path).ok();
        let seed = found
            .as_deref()
            .and_then(|body| body.parse::<toml::Value>().ok());
        *self.last_written.held() = found;
        if let Some(body) = seed {
            // Assumed to be this build's shape, because it is what this build
            // and its predecessors wrote. A newer client will say otherwise on
            // its first save and the assumption is replaced.
            *self.layout.held() = Some((LAYOUT_SCHEMA, body));
        }
        *self.state_file.held() = Some(path);
    }

    /// Take a client's layout and write it.
    pub fn save(&self, schema: u32, body: &str, allow_shrink: bool) -> Outcome<Persisted> {
        let parsed = match body.parse::<toml::Value>() {
            Ok(parsed) => parsed,
            Err(err) => return Outcome::Err(format!("the layout is not readable TOML: {err}")),
        };
        self.persist_layout(Some((schema, parsed)), allow_shrink)
    }

    /// Write the session's state: the client's layout, with what only this
    /// process can know filled in.
    ///
    /// The host is the single writer. It has the pseudoterminals, so it is the
    /// only thing that can say where a pane is or what would resume the agent
    /// in it; and being the only writer is what stops two processes with
    /// different ideas of the tree taking turns overwriting each other.
    pub fn persist_now(&self, allow_shrink: bool) -> Outcome<Persisted> {
        self.persist_layout(None, allow_shrink)
    }

    fn persist_layout(
        &self,
        offered: Option<(u32, toml::Value)>,
        allow_shrink: bool,
    ) -> Outcome<Persisted> {
        // One writer at a time, for the whole read-decide-write. See `writing`.
        let _writing = self.writing.held();
        let Some(path) = self.state_file.held().clone() else {
            return Outcome::Err("this host was never told where to write".into());
        };
        // A write with nothing offered is the host's own clock — a checkpoint
        // or the idle exit — and the layout it holds may be older than the
        // file. Look under this same hold, or a backup a person restored in
        // between is written over: the idle exit never looked at all, and a
        // checkpoint looked under a hold of its own, released before this one.
        // A window's save is not asked: it is showing the live tree, and wins.
        if offered.is_none() {
            self.adopt_while_writing(&path);
        }
        // A window's layout names this host's panes: it is showing them. Said on
        // the layout, for the next host to read.
        let offered = offered.map(|(schema, mut layout)| {
            if let (Some(run), Some(table)) = (&self.run, layout.as_table_mut()) {
                table.insert(RUN_KEY.into(), toml::Value::String(run.clone()));
            }
            (schema, layout)
        });
        let (schema, layout) = match offered.as_ref() {
            Some((schema, layout)) => (*schema, layout.clone()),
            None => match self.layout.held().clone() {
                Some(existing) => existing,
                None => return Outcome::Err("no layout has been handed over yet".into()),
            },
        };

        // Live readings go by pane number, and the layout this host found on disk
        // when it started has its predecessor's: pane 2 there is another tab's
        // terminal here, and its conversation would be written on the wrong leaf
        // (issue 1697). So they go only into a layout that is this run's.
        let merged = schema == LAYOUT_SCHEMA && takes_readings(&layout, self.run.as_deref());
        let body = if merged {
            let mut body = merge_capture_into_layout(&layout, &self.runtimes());
            let quit = self.agents_quit(QUIT_FOR, |pane| self.asleep(pane));
            mark_quit(&mut body, &quit);
            body
        } else {
            layout
        };
        let (leaves, tabs) = count_layout(&body);

        // The guard reads what is actually on disk, and counts it the same way
        // it counts what is offered. A client's own idea of how many panes it
        // has is not evidence — that number is written by whoever is saving,
        // and a save that has lost track of the tree has lost track of the
        // count with it.
        let (had_leaves, had_tabs) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|disk| disk.parse::<toml::Value>().ok())
            .map(|disk| count_layout(&disk))
            .unwrap_or((0, 0));
        if crate::is_catastrophic_shrink(had_leaves, had_tabs, leaves, tabs, allow_shrink) {
            return Outcome::Ok(Persisted::RefusedShrink {
                had_leaves,
                had_tabs,
                offered_leaves: leaves,
                offered_tabs: tabs,
            });
        }
        // Only install an offered layout once it has passed the shrink guard,
        // so a refused shrink cannot poison later periodic checkpoints.
        if let Some(accepted) = offered {
            *self.layout.held() = Some(accepted);
        }

        let mut body = body;
        // The count the file carries is the one the host walked. Session
        // ranking reads it without parsing the tree, so a stale or invented
        // number there decides which session a cold launch reopens.
        if let Some(table) = body.as_table_mut() {
            table.insert("panes".into(), toml::Value::Integer(leaves as i64));
        }
        let Ok(text) = toml::to_string(&body) else {
            return Outcome::Err("the layout could not be written back as TOML".into());
        };
        crate::rotate_state_backup(&path);
        match crate::session::write_atomic(&path, &text) {
            Ok(()) => {
                *self.last_written.held() = Some(text);
                Outcome::Ok(Persisted::Written {
                    leaves,
                    tabs,
                    merged,
                })
            }
            Err(err) => Outcome::Err(format!("could not write {}: {err}", path.display())),
        }
    }

    /// Take a write this host did not make as the new starting point.
    ///
    /// Holding the pen does not mean nothing else may ever write. The session
    /// file is a plain document in a directory a person can open, and the
    /// documented way to recover a bad save is to copy a backup over it — which
    /// a host that never looks again silently undoes on its next checkpoint,
    /// because the copy it seeded at boot outlives everything.
    ///
    /// So when the file has changed underneath, the later write is the one that
    /// stands, and the host carries on from there. A client's own `save` still
    /// wins over this: the window is showing the live tree, and that is a
    /// better account of the session than anything on disk.
    ///
    /// A file that will not parse is left for the next tick and this host keeps
    /// what it has — half a write is not a layout.
    fn adopt_a_foreign_write(&self) {
        let _writing = self.writing.held();
        let Some(path) = self.state_file.held().clone() else {
            return;
        };
        self.adopt_while_writing(&path);
    }

    /// The body of [`Host::adopt_a_foreign_write`], for a caller that already
    /// holds `writing` — which is what lets `persist_layout` look and write
    /// under one hold rather than two (`verify/layout-writers`).
    fn adopt_while_writing(&self, path: &std::path::Path) {
        let found = std::fs::read_to_string(path).ok();
        if *self.last_written.held() == found {
            return;
        }
        let Some(body) = found
            .as_deref()
            .and_then(|text| text.parse::<toml::Value>().ok())
        else {
            return;
        };
        eprintln!(
            "terminal-delight serve: {} changed underneath this host — carrying on \
             from what is there rather than writing over it",
            path.display()
        );
        *self.layout.held() = Some((LAYOUT_SCHEMA, body));
        *self.last_written.held() = found;
    }

    /// What the last checkpoint read from each pane.
    fn runtimes(&self) -> std::collections::BTreeMap<u64, PaneRuntime> {
        self.pane_list()
            .into_iter()
            .map(|(id, pane)| (id.0, pane.runtime.held().clone()))
            .collect()
    }

    /// Whether a window put this pane's agent to sleep. The window writes that
    /// down; to this host the agent is only gone.
    fn asleep(&self, pane: PaneId) -> bool {
        let store = crate::agentrest_io::load_store(&self.key);
        crate::hostctl::same_run(store.host.as_deref(), self.run.as_deref()) != Some(false)
            && store.asleep.contains_key(&pane.0.to_string())
    }

    /// For each pane this host has seen an agent in, whether a person quit it at
    /// least `for_this_long` ago. One that is asleep was not quit.
    fn agents_quit(
        &self,
        for_this_long: Duration,
        asleep: impl Fn(PaneId) -> bool,
    ) -> std::collections::HashMap<u64, bool> {
        let quit = |(id, pane): (PaneId, Arc<HostPane>)| {
            let agent = *pane.agent.held();
            let gone = match agent {
                AgentHere::Unseen => return None,
                AgentHere::Running => false,
                AgentHere::Left(at) => at.elapsed() >= for_this_long && !asleep(id),
            };
            Some((id.0, gone))
        };
        self.pane_list().into_iter().filter_map(quit).collect()
    }

    /// Start telling this connection about changes.
    fn watch(&self, conn: &Arc<Conn>) {
        let mut watchers = self.watchers.held();
        if !watchers.iter().any(|w| w.id == conn.id) {
            watchers.push(conn.clone());
        }
    }

    /// Stop. Called when a connection ends, however it ends — a subscription
    /// that outlived its socket would be a write to a closed descriptor on
    /// every tick, for the life of the host.
    fn unwatch(&self, id: u64) {
        self.watchers.held().retain(|w| w.id != id);
    }

    /// Tell every watching connection about something that happened.
    ///
    /// The handles come out from under the lock before a byte is written, so a
    /// window that has stopped reading delays only itself, and a write that
    /// fails costs that connection its subscription rather than costing the
    /// host its clock.
    fn broadcast(&self, push: &Push) {
        let watching: Vec<Arc<Conn>> = self.watchers.held().clone();
        if watching.is_empty() {
            return;
        }
        let Ok(mut line) = serde_json::to_string(push) else {
            return;
        };
        line.push('\n');
        let gone: Vec<u64> = watching
            .iter()
            .filter(|conn| !conn.say(&line))
            .map(|conn| conn.id)
            .collect();
        if !gone.is_empty() {
            self.watchers.held().retain(|w| !gone.contains(&w.id));
        }
    }

    /// Start the two clocks: the foreground watcher, and the checkpoint.
    ///
    /// Both hold a weak reference. A host that is dropped — which in tests is
    /// every host, at the end of every test — must not be kept alive by its own
    /// upkeep, and a pair of threads per host that never exit is the kind of
    /// leak that shows up as a suite getting slower and never as a failure.
    pub fn start_upkeep(self: &Arc<Self>, cadence: Cadence) {
        upkeep_loop(self, cadence, Cadence::watch, Host::watch_once);
        upkeep_loop(self, cadence, Cadence::checkpoint, Host::checkpoint_once);
        lifetime_loop(self, cadence);
    }

    /// Whether anything is using this session right now.
    ///
    /// Read generously, and on purpose. A window holding a pane's byte stream
    /// is the plain case; a connection that asked to be told about changes is
    /// also a client, and a host that stopped underneath one would be ending a
    /// session somebody has open. The cost of being too generous is a process
    /// that lingers; the cost of being too eager is somebody's work.
    fn being_used(&self) -> bool {
        self.attended() || !self.watchers.held().is_empty()
    }

    /// One look at whether this host is still wanted, and the end of it if not.
    ///
    /// Two rules from the decision, and neither is a heuristic. **Never while a
    /// client is attached**, whatever the panes are printing — an attached
    /// window is proof the session is wanted. And **checkpoint before going**,
    /// so what is left on disk is fresh rather than hours stale.
    pub fn idle_once(&self, budget: Duration) {
        // Cleared whether or not it is needed: this is the only reader, and a
        // flag left set would make the next look think somebody had spoken.
        let spoke = self.spoke.swap(false, Ordering::Relaxed);
        let mut since = self.idle_since.held();
        if self.being_used() || spoke {
            *since = None;
            return;
        }
        let waiting = *since.get_or_insert_with(Instant::now);
        if waiting.elapsed() < budget {
            return;
        }
        drop(since);

        eprintln!(
            "terminal-delight serve: session '{}' has had nobody attached and \
             nothing to say for {} hours — checkpointing and stopping",
            self.key,
            budget.as_secs() / 3600
        );
        let _ = self.persist_now(false);
        self.stop();
    }

    /// Bring this host to a stop, by the one door it has.
    ///
    /// The accept loop is asleep waiting for a connection, so it is given one.
    /// Without that a host would keep running until somebody happened to knock,
    /// which is a stop that depends on a stranger arriving — and going out this
    /// way means the socket is removed and the session released in the order
    /// that has already been got right, rather than in a second copy of it.
    fn stop(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.upkeep.ring();
        let _ = UnixStream::connect(host_socket_path(&self.key));
    }

    /// One pass of the foreground watcher: ask each pane's pseudoterminal what
    /// is running in it, and keep the answer.
    pub fn watch_once(&self) {
        self.watches.fetch_add(1, Ordering::SeqCst);
        for (id, pane) in self.pane_list() {
            let Some(master) = pane.master.file() else {
                continue;
            };
            let detected = classify_foreground(&master, pane.shell_pid);
            {
                let mut agent = pane.agent.held();
                *agent = agent.after(detected.as_ref().is_some_and(wire_is_agent), || {
                    crate::session::fg_pgid(&master) == Some(pane.shell_pid)
                        && agent_under(pane.shell_pid, 4) == Some(false)
                });
            }
            // Read every tick, not only when there is a demotion to weigh: the
            // sticky rule wants to know whether the alternate screen is up, and
            // the heal below wants to know whether it has just come down.
            let on_alt = pane.term.lock().mode().contains(TermMode::ALT_SCREEN);
            let was_on_alt = pane.on_alt.swap(on_alt, Ordering::SeqCst);

            let next = {
                let mut held = pane.mode.held();
                let next = next_mode(held.as_ref(), detected, on_alt);
                let changed = *held != next;
                *held = next.clone();
                changed.then_some(next).flatten()
            };
            // On the change, never on the clock. A window that wanted the
            // current state of everything asked `list-panes` for it.
            if let Some(mode) = next {
                // The moment what a pane is running changes is the moment its
                // directory and its resume recipe may have changed with it, so
                // read them now rather than at the next checkpoint.
                //
                // This is not tidiness. A window planning an attach reads
                // `list-panes` before anything it does rings this host's clock,
                // and it binds a leaf whose pane is gone to a live pane running
                // exactly its resume line. On the checkpoint's clock alone that
                // line is up to five minutes late on a host nobody is watching,
                // so a pane whose agent had just started would look like no
                // agent at all — and the leaf would type `claude --resume <id>`
                // into a second terminal: two agents on one conversation.
                record_reading(&pane);
                self.broadcast(&Push::Mode { pane: id, mode });
            }

            if was_on_alt && !on_alt {
                self.heal_after_the_alternate_screen(&pane);
            }
        }
    }

    /// Send an attached client the history a full-screen program was hiding.
    ///
    /// A snapshot can only read the grid that is active, so a client that
    /// attached to a pane running `vim` was sent the alternate screen and
    /// nothing behind it. Its scrollback is empty and its primary grid is
    /// blank, and no amount of live output will fill them in, because that
    /// history was written before it arrived. The moment the program exits is
    /// the moment to hand it over.
    ///
    /// The bytes are exactly what an attach sends, under exactly the same
    /// fence, which is the argument that this is correct: a snapshot already
    /// lands the terminal in a known state and clears the screen and the
    /// scrollback before painting, so the replica ends up where a fresh attach
    /// would have put it. The real `?1049l` reached it earlier through the byte
    /// stream — that is how the watcher noticed at all — so it is on its
    /// primary screen by now and the paint lands on the right grid.
    fn heal_after_the_alternate_screen(&self, pane: &HostPane) {
        let mut term = pane.term.lock();
        term.flush_sync();
        let mut held = pane.sink.held();
        let Some(sink) = held.as_ref() else {
            return;
        };
        if !sink.send(&pane.snapshot(&term)) {
            *held = None;
        }
    }

    /// One checkpoint: read from each pane the two things only the process
    /// holding its pseudoterminal can read — where it actually is, and what
    /// would put its agent back in the conversation it was having.
    ///
    /// It records rather than writes. The session file also carries window
    /// bounds, tab names and a theme, none of which a host has ever seen, so
    /// the window stays the one that writes it; what moved here is the half
    /// that stopped being answerable from a window at all. The verb that hands
    /// the layout over for the host to merge and write arrives with the
    /// attaching client.
    pub fn checkpoint_once(&self) {
        self.checkpoints.fetch_add(1, Ordering::SeqCst);
        for (_, pane) in self.pane_list() {
            record_reading(&pane);
        }
        // Before writing, look. Something else may have written this file since
        // the last time, and a checkpoint that does not check is what makes a
        // host's copy permanent.
        self.adopt_a_foreign_write();
        // And then the point of having read them. A host with nowhere to write
        // or nothing to write says so and is ignored here: a checkpoint is a
        // clock, not a request, and there is nobody to tell.
        let _ = self.persist_now(false);
    }

    /// How many times each clock has come round.
    #[cfg(test)]
    fn upkeep_counts(&self) -> (u64, u64) {
        (
            self.watches.load(Ordering::SeqCst),
            self.checkpoints.load(Ordering::SeqCst),
        )
    }

    /// Read a pane's grid as text. Used by tests and by anything that wants to
    /// know what a terminal is showing without drawing it.
    #[cfg(test)]
    fn row_text(&self, pane: PaneId, row: i32) -> Option<String> {
        let panes = self.panes.held();
        let p = panes.get(&pane)?;
        let term = p.term.lock();
        Some(
            term.row(vt::Line(row))
                .iter()
                .map(|cell| cell.c)
                .collect::<String>()
                .trim_end()
                .to_string(),
        )
    }
}

/// The clock that ends a host nobody is using.
///
/// Its own loop rather than a third job on the checkpoint's, because it is the
/// only one whose answer is "stop", and because the period it looks on has
/// nothing to do with whether anybody is watching — a host with nobody
/// attached is exactly the one this is counting.
fn lifetime_loop(host: &Arc<Host>, cadence: Cadence) {
    let ghost = Arc::downgrade(host);
    let upkeep = host.upkeep.clone();
    std::thread::spawn(move || {
        let mut heard = 0;
        loop {
            let Some(host) = ghost.upgrade() else { return };
            if host.shutdown.load(Ordering::SeqCst) {
                return;
            }
            host.idle_once(cadence.idle_exit);
            drop(host);
            upkeep.listen(&mut heard, cadence.idle_check);
        }
    });
}

/// One upkeep clock: do the work, then sleep for as long as being watched or
/// not says to.
///
/// The host is upgraded from a weak reference for the work and let go of before
/// the sleep, so the sleep never keeps it alive.
fn upkeep_loop(
    host: &Arc<Host>,
    cadence: Cadence,
    period: fn(&Cadence, bool) -> Duration,
    tick: fn(&Host),
) {
    let ghost = Arc::downgrade(host);
    let upkeep = host.upkeep.clone();
    std::thread::spawn(move || {
        let mut heard = 0;
        loop {
            let Some(host) = ghost.upgrade() else { return };
            if host.shutdown.load(Ordering::SeqCst) {
                return;
            }
            tick(&host);
            let sleep_for = period(&cadence, host.attended());
            drop(host);
            upkeep.listen(&mut heard, sleep_for);
        }
    });
}

/// Read from a pane the two things only the process holding its pseudoterminal
/// can read, and keep whichever of them answered.
///
/// A reading that failed is not a pane in no directory running nothing: only an
/// answer replaces an answer.
fn record_reading(pane: &HostPane) {
    let Some(master) = pane.master.file() else {
        return;
    };
    let fresh = crate::session::capture(Some(&master), pane.shell_pid);
    let mut held = pane.runtime.held();
    if fresh.cwd.is_some() {
        held.cwd = fresh.cwd;
    }
    if fresh.resume.is_some() {
        held.resume = fresh.resume;
    }
}

/// Whether `layout`'s pane numbers are those of the host whose run this is.
fn takes_readings(layout: &toml::Value, run: Option<&str>) -> bool {
    layout.get(RUN_KEY).and_then(toml::Value::as_str) == run
}

/// Fill a saved layout's leaves in with what the panes are actually doing.
///
/// Over `toml::Value`, never through the layout's own Rust types, and that is
/// the whole design rather than an implementation detail. A window one version
/// newer than this host writes fields this host has never heard of; parsing the
/// body into a type here would drop every one of them on the way back out, and
/// the loss would surface much later as somebody's settings quietly reverting.
/// So the host walks for the two things it alone can know, edits those, and
/// leaves the document otherwise exactly as it arrived.
///
/// A leaf without a `pane_id` is a pane this host is not running — a legacy
/// file, or a window that owns its own terminals — and is not touched. A leaf
/// whose pane the host has no reading for keeps what it had: a checkpoint that
/// could not read a directory must not erase the last one that could.
fn merge_capture_into_layout(
    layout: &toml::Value,
    live: &std::collections::BTreeMap<u64, PaneRuntime>,
) -> toml::Value {
    let mut merged = layout.clone();
    let Some(tabs) = merged.get_mut("tabs").and_then(|tabs| tabs.as_array_mut()) else {
        return merged;
    };
    // One reading per terminal, to the first leaf that names it.
    //
    // The client strips a repeated resume line before it sends the tree
    // (`dedupe_resumes` in `main.rs`) precisely so two panes cannot come back
    // onto one conversation. Filling every leaf that names a pane id puts it
    // straight back: two leaves saying `pane_id = 3` both received pane 3's
    // recipe, the client's repair was undone on every checkpoint, and the
    // duplicate outlived restart after restart. Found in a real session file on
    // 2026-09-15, where one agent was named by two tabs and neither could draw.
    let mut filled: std::collections::HashSet<u64> = std::collections::HashSet::new();
    for tab in tabs.iter_mut() {
        if let Some(node) = tab.get_mut("node") {
            fill_leaves(node, live, &mut filled);
        }
    }
    merged
}

/// The recursive half: a node is a `Leaf` table or a `Split` holding two more.
fn fill_leaves(
    node: &mut toml::Value,
    live: &std::collections::BTreeMap<u64, PaneRuntime>,
    filled: &mut std::collections::HashSet<u64>,
) {
    if let Some(leaf) = node.get_mut("Leaf").and_then(|leaf| leaf.as_table_mut()) {
        let Some(runtime) = leaf
            .get("pane_id")
            .and_then(toml::Value::as_integer)
            .and_then(|id| u64::try_from(id).ok())
            // A second leaf naming a terminal an earlier leaf already took is
            // not a pane to describe — it is the duplicate, and it keeps
            // whatever the client decided to send for it.
            .filter(|id| filled.insert(*id))
            .and_then(|id| live.get(&id))
        else {
            return;
        };
        if let Some(cwd) = &runtime.cwd {
            leaf.insert("cwd".into(), toml::Value::String(cwd.clone()));
        }
        if let Some(resume) = &runtime.resume {
            leaf.insert("resume".into(), toml::Value::String(resume.clone()));
        }
        return;
    }
    if let Some(split) = node.get_mut("Split") {
        for side in ["a", "b"] {
            if let Some(child) = split.get_mut(side) {
                fill_leaves(child, live, filled);
            }
        }
    }
}

/// Where a saved layout says which run of the host its pane numbers are from.
/// `StateFile::host` in `main.rs` is the same key.
const RUN_KEY: &str = "host";

/// Say on each leaf whether its agent was quit, where this host has seen one in
/// its pane. Any other leaf keeps the word it has: a host that has just started
/// has seen nothing, and it writes the file before the window reads which agents
/// to start.
///
/// Beside the resume line and not in place of it, because the line is what a
/// window that does not know this word goes by.
fn mark_quit(layout: &mut toml::Value, quit: &std::collections::HashMap<u64, bool>) {
    fn walk(node: &mut toml::Value, quit: &std::collections::HashMap<u64, bool>) {
        if let Some(leaf) = node.get_mut("Leaf").and_then(toml::Value::as_table_mut) {
            let pane = leaf.get("pane_id").and_then(toml::Value::as_integer);
            match pane.and_then(|id| quit.get(&u64::try_from(id).ok()?)) {
                Some(true) => drop(leaf.insert("agent_quit".into(), true.into())),
                Some(false) => drop(leaf.remove("agent_quit")),
                None => {}
            }
        } else if let Some(split) = node.get_mut("Split") {
            for side in ["a", "b"] {
                if let Some(child) = split.get_mut(side) {
                    walk(child, quit);
                }
            }
        }
    }
    let tabs = layout.get_mut("tabs").and_then(toml::Value::as_array_mut);
    for tab in tabs.into_iter().flatten() {
        if let Some(node) = tab.get_mut("node") {
            walk(node, quit);
        }
    }
}

/// Whether an agent runs under this process, in front or behind: one a person
/// suspended with Ctrl+Z is still theirs. `None` when the kernel would not say.
fn agent_under(pid: u32, levels: usize) -> Option<bool> {
    let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).ok()?;
    for child in children.split_whitespace().filter_map(|c| c.parse().ok()) {
        let comm = std::fs::read_to_string(format!("/proc/{child}/comm")).unwrap_or_default();
        if wire_is_agent(&classify(&comm, &crate::session::proc_words(child)))
            || (levels > 1 && agent_under(child, levels - 1) == Some(true))
        {
            return Some(true);
        }
    }
    Some(false)
}

/// Count a saved layout's panes and tabs by walking it.
///
/// The same walk that does the merging, so the number that feeds the shrink
/// guard is the host's own reading of the tree rather than a field somebody
/// wrote into it. An envelope whose top-level `panes` says six while its tree
/// holds one must not be able to talk its way past the guard.
fn count_layout(layout: &toml::Value) -> (usize, usize) {
    let Some(tabs) = layout.get("tabs").and_then(toml::Value::as_array) else {
        return (0, 0);
    };
    let leaves = tabs
        .iter()
        .filter_map(|tab| tab.get("node"))
        .map(count_leaves)
        .sum();
    (leaves, tabs.len())
}

fn count_leaves(node: &toml::Value) -> usize {
    if node.get("Leaf").is_some() {
        return 1;
    }
    match node.get("Split") {
        Some(split) => ["a", "b"]
            .iter()
            .filter_map(|side| split.get(side))
            .map(count_leaves)
            .sum(),
        None => 0,
    }
}

/// What is in the foreground of this pane, by the kernel's own account.
///
/// Relocated from the window (pane.rs's `foreground_mode`), because the
/// question is `tcgetpgrp` on a pseudoterminal master and the host is what
/// holds one now.
///
/// `None` means the kernel would not say — a pane whose child has gone, most
/// often — and it is deliberately not `Shell`. The window could collapse those
/// two because it was looking at its own terminal and could see for itself; a
/// value that travels to another process cannot, because nothing on the far end
/// can tell a reading from a stand-in.
fn classify_foreground(master: &File, shell_pid: u32) -> Option<WireMode> {
    use std::os::fd::AsRawFd;
    let pgid = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    if pgid <= 0 {
        return None;
    }
    if pgid as u32 == shell_pid {
        return Some(WireMode::Shell);
    }
    let comm = std::fs::read_to_string(format!("/proc/{pgid}/comm")).unwrap_or_default();
    let cmdline = crate::session::proc_words(pgid as u32);
    let mode = classify(&comm, &cmdline);
    let environment = std::fs::read(format!("/proc/{pgid}/environ")).ok();
    Some(classify_local(mode, environment.as_deref()))
}

/// The naming rule, kept pure so it can be tested without a terminal. The same
/// vocabulary the window has always used (pane.rs's `PaneMode::classify`).
fn classify(comm: &str, cmdline: &str) -> WireMode {
    let comm = comm.trim();
    if crate::pane::runs_claude(comm, cmdline) {
        WireMode::Claude
    } else if crate::pane::runs_codex(comm, cmdline) {
        WireMode::Codex
    } else if matches!(comm, "ssh" | "mosh-client" | "et" | "telnet") {
        WireMode::Remote
    } else if matches!(comm, "bash" | "zsh" | "fish" | "sh" | "dash" | "nu") {
        WireMode::Shell
    } else {
        WireMode::Other(comm.to_string())
    }
}

fn classify_local(mode: WireMode, environment: Option<&[u8]>) -> WireMode {
    if !matches!(mode, WireMode::Claude | WireMode::Codex | WireMode::Remote)
        && environment.is_some_and(crate::launcher::local_agent_environment)
    {
        WireMode::Other(crate::launcher::LOCAL_AGENT_MODE.into())
    } else {
        mode
    }
}

fn wire_is_agent(mode: &WireMode) -> bool {
    matches!(mode, WireMode::Claude | WireMode::Codex)
        || matches!(mode, WireMode::Other(name) if name == crate::launcher::LOCAL_AGENT_MODE)
}

/// What a pane's mode becomes, given what it was and what was just seen.
///
/// Two rules live here, and both are about refusing to write down a guess.
///
/// An agent spends much of its time with something else in the foreground —
/// bash, node, rg — which reads as an ordinary shell for as long as that child
/// runs, and a pane that renames itself twice a second is worse than one that is
/// a beat behind. So while the alternate screen is up, which is where an agent's
/// own interface lives, an agent stays an agent. When it exits and the plain
/// shell comes back on the normal screen, the demotion is real and it happens.
///
/// And a reading the kernel would not give never overwrites one it did.
fn next_mode(
    current: Option<&WireMode>,
    detected: Option<WireMode>,
    on_alt: bool,
) -> Option<WireMode> {
    let Some(detected) = detected else {
        return current.cloned();
    };
    let was_agent = current.is_some_and(wire_is_agent);
    let still_agent = wire_is_agent(&detected);
    if was_agent && !still_agent && on_alt {
        return current.cloned();
    }
    Some(detected)
}

/// Whether the peer on this socket is the same user we are.
///
/// The whole authorisation model, and deliberately the whole of it: the socket
/// lives in a private directory, and this confirms at the moment of connection
/// what the directory implies. Nothing further up the stack repeats the claim,
/// so nothing further up can be wrong about it.
/// Keep the pane table's dead down to [`EXITED_KEEP`], oldest first.
///
/// Pane ids are minted from a counter that only goes up and are never reused,
/// so sorting them is sorting by age — no clock, and nothing to be wrong about
/// when two panes die inside one tick of one.
fn forget_the_oldest_dead(panes: &mut HashMap<PaneId, Arc<HostPane>>) {
    let mut dead: Vec<PaneId> = panes
        .iter()
        .filter(|(_, pane)| pane.ended.load(Ordering::SeqCst))
        .map(|(id, _)| *id)
        .collect();
    if dead.len() <= EXITED_KEEP {
        return;
    }
    dead.sort_unstable();
    let surplus = dead.len() - EXITED_KEEP;
    for id in dead.into_iter().take(surplus) {
        panes.remove(&id);
    }
}

fn peer_is_us(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let ok = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut cred).cast::<libc::c_void>(),
            &mut len,
        )
    } == 0;
    ok && cred.uid == unsafe { libc::getuid() }
}

/// The pid on the other end, from SO_PEERCRED. Used only to record which window
/// is attached, so the `mcp` relay can find its ctl socket by session rather
/// than by a process-ancestry walk the split severed.
pub(crate) fn peer_pid(stream: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let ok = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut cred).cast::<libc::c_void>(),
            &mut len,
        )
    } == 0;
    (ok && cred.pid > 0).then_some(cred.pid as u32)
}

/// Serve one connection: either a control conversation or a pane's byte
/// stream, decided by its first line.
fn serve_connection(host: &Arc<Host>, stream: UnixStream) {
    if !peer_is_us(&stream) {
        return;
    }
    let Ok(reader_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_half);
    let mut first = String::new();
    if reader.read_line(&mut first).is_err() || first.is_empty() {
        return;
    }

    // A byte stream announces itself and then stops talking in messages.
    if let Some(pane) = parse_stream_greeting(&first) {
        if let Outcome::Ok(held) = host.attach(pane, stream) {
            keep_typing(host, pane, held.serial, reader);
        }
        return;
    }

    // A client that has stopped reading must not be able to hold the watcher's
    // thread, which writes to this same socket.
    let _ = stream.set_write_timeout(Some(WRITE_WITHIN));
    let pid = peer_pid(&stream);
    let conn = Arc::new(Conn::new(
        host.next_conn.fetch_add(1, Ordering::SeqCst),
        stream,
        pid,
    ));
    control_loop(host, &conn, first, reader);
    // However this connection ended, it is no longer anybody to push to, and no
    // longer a window.
    host.unwatch(conn.id);
    host.windows.held().remove(&conn.id);
}

/// One control conversation: a verb in, a line out, until somebody hangs up.
fn control_loop(
    host: &Arc<Host>,
    conn: &Arc<Conn>,
    first: String,
    mut reader: BufReader<UnixStream>,
) {
    let mut line = first;
    loop {
        let reply = handle_control_line(host, &line, Some(conn));
        let shutting = matches!(reply, Reply::ShuttingDown);
        let mut out = serde_json::to_string(&reply).unwrap_or_else(|e| {
            format!(r#"{{"reply":"error","msg":"could not encode a reply: {e}"}}"#)
        });
        out.push('\n');
        let heard = conn.say(&out);
        // Before asking whether the answer landed: a client may say "stand
        // down" and hang up, and the host has already checkpointed for it.
        if shutting {
            host.stop();
            return;
        }
        if !heard {
            return;
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

/// Everything after a byte stream's greeting is keystrokes.
fn keep_typing(host: &Arc<Host>, pane: PaneId, serial: u64, mut reader: BufReader<UnixStream>) {
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if !host.write_to(pane, buf[..read].to_vec()) {
                    break;
                }
            }
        }
    }
    // This client is gone. That kills nothing — closing a pane is a verb, and
    // this is not it — and it releases nothing that is no longer ours, because
    // by now the stream may belong to the window that replaced us.
    host.detach(pane, serial);
}

/// Answer one control line.
///
/// Nothing here consults what the connection said earlier, and that is the
/// design rather than an omission: authorisation is the peer-uid check taken
/// in `serve_connection` before a byte is parsed, and a verb that trusted a
/// claim in its own payload is what Gate 1 ruled out. The one place the wire
/// is stateful is `watch`, which is a subscription and has to know which
/// connection to push to.
fn handle_control_line(host: &Arc<Host>, line: &str, conn: Option<&Arc<Conn>>) -> Reply {
    let request: Request = match serde_json::from_str(line.trim()) {
        Ok(request) => request,
        Err(err) => {
            return Reply::Error {
                msg: format!("unreadable request: {err}"),
            }
        }
    };
    match request {
        Request::Hello { proto, kind } => match crate::hostproto::version_check(proto) {
            Ok(()) => {
                // A peer's kind still gates nothing and drops no connection —
                // this is not steal. It records exactly one fact: a `window`
                // hello writes the window's pid to `session-<key>.window`, so
                // an agent's `terminal-delight mcp` relay can find the window's
                // ctl socket by session. The process-ancestry walk it used to
                // rely on cannot cross from a hosted pane (a child of the host)
                // to its window (a sibling). A client that skips hello is still
                // answered; it simply records no window.
                if matches!(kind, crate::hostproto::ClientKind::Window) {
                    if let Some(pid) = conn.and_then(|c| c.peer_pid) {
                        crate::hostproto::write_window_pid(&host.key, pid);
                    }
                    host.windows.held().extend(conn.map(|c| c.id));
                }
                Reply::Hello {
                    proto: PROTO_VERSION,
                    session: host.key.clone(),
                    panes: host.pane_count(),
                    attended: host.has_a_window(conn.map(|c| c.id)),
                    // Read live rather than stored: a pid that came out of
                    // `getpid` cannot be stale, and the whole point of the
                    // field is that a caller compares it against its own
                    // parent chain.
                    host: std::process::id(),
                    marks: host.run.is_some(),
                }
            }
            // Refused by name, and nothing else changes. This is the
            // connection the version-break path runs on: the peer that was
            // just told it cannot be understood is the one that goes on to
            // say "checkpoint and stand down", and it is answered because
            // nothing here asks a connection what it negotiated first. The
            // refusal and the repair travel the same wire, which is why that
            // wire stays open.
            Err(msg) => Reply::Error { msg },
        },
        Request::ListPanes => Reply::Panes {
            panes: host.list_panes(),
        },
        Request::SpawnPane {
            cwd,
            resume,
            geom,
            desktop,
        } => match host.spawn_pane_on(cwd, resume, geom, desktop.as_ref()) {
            Ok(spawn) => Reply::Spawned {
                outcome: Outcome::Ok(spawn.info),
                started: spawn.started,
            },
            Err(err) => Reply::Spawned {
                outcome: Outcome::Err(format!("could not start a terminal: {err}")),
                started: false,
            },
        },
        Request::AttachPane { pane, geom } => {
            // Intent and size. The handover itself happens when the byte
            // stream connects, because that is when there is something to hand
            // the pane over to.
            let resized = host.resize(pane, geom);
            Reply::Attached {
                pane,
                outcome: match resized {
                    Outcome::Ok(()) => {
                        let panes = host.panes.held();
                        match panes.get(&pane) {
                            Some(p) => Outcome::Ok(p.info(pane)),
                            None => Outcome::Err(format!("no pane {pane}")),
                        }
                    }
                    Outcome::Err(msg) => Outcome::Err(msg),
                },
            }
        }
        Request::Resize { pane, geom } => Reply::Resized {
            pane,
            outcome: host.resize(pane, geom),
        },
        Request::ClosePane { pane } => Reply::Closed {
            pane,
            outcome: host.close_pane(pane),
        },
        Request::GridCheck { pane } => Reply::GridChecked {
            pane,
            outcome: host.grid_check(pane),
        },
        Request::Save {
            schema,
            body,
            allow_shrink,
        } => Reply::Saved {
            outcome: host.save(schema, &body, allow_shrink),
        },
        Request::Watch => match conn {
            Some(conn) => {
                host.watch(conn);
                Reply::Watching
            }
            // Unreachable from a socket — every control line arrives on one.
            // The shape exists so the verb table can be exercised without a
            // connection, and answering rather than pretending is the rule
            // everywhere else here.
            None => Reply::Error {
                msg: "watching is a property of a connection, and this line arrived on none".into(),
            },
        },
        Request::Shutdown => {
            // Checkpoint on the way out, and the order is the whole point. A
            // host is asked to stand down by a client that cannot speak its
            // protocol, and what happens next is that the newer build reads
            // this file and starts from it — so the file has to be what the
            // session was a moment ago, not what it was at the last tick of a
            // clock that may have been five minutes back. This degrades a
            // protocol break to exactly what a window used to do, once, and
            // deliberately: the terminals go with the host, and the layout
            // survives them.
            host.checkpoint_once();
            Reply::ShuttingDown
        }
    }
}

/// `terminal-delight serve --session <key>` — run a session host until it is
/// told to stop.
pub fn run_cli(args: &[String]) -> i32 {
    let mut key = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--session" => key = rest.next().cloned(),
            other => {
                eprintln!("terminal-delight serve: unexpected argument `{other}`");
                return 2;
            }
        }
    }
    let Some(key) = key else {
        eprintln!("usage: terminal-delight serve --session <key>");
        return 2;
    };
    // A host started by anything other than a window (which hands it the log
    // file itself) would otherwise write into /dev/null.
    crate::diag::route_stderr(&crate::diag::Role::Host(key.clone()));
    crate::diag::install_crash_record(crate::diag::Role::Host(key.clone()));

    let path = host_socket_path(&key);
    if let Some(dir) = path.parent() {
        if let Err(err) = std::fs::create_dir_all(dir) {
            eprintln!(
                "terminal-delight serve: cannot create {}: {err}",
                dir.display()
            );
            return 1;
        }
        // The directory is the authorisation model; make it say so.
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }

    let (listener, claim) = match take_session(
        &crate::instance::config_dir(),
        &path,
        &key,
        SOCKET_APPEARS_WITHIN,
    ) {
        Ok(taken) => taken,
        Err((why, code)) => {
            eprintln!("terminal-delight serve: {why}");
            return code;
        }
    };

    let host = Host::new(&key);
    // The host is this session's writer from here on. Told where before the
    // first client can ask for anything, so a save arriving in the first
    // moments has somewhere to go.
    host.persist_to(state_file_for(&crate::instance::config_dir(), &key));
    // The clocks start with the host, not with a window: a session nobody is
    // looking at still has to know where its panes are.
    host.start_upkeep(Cadence::default());
    for stream in listener.incoming() {
        if host.shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else {
            // Out of file descriptors, the next try fails at once too.
            std::thread::sleep(crate::ctl::ACCEPT_PAUSE);
            continue;
        };
        let serving = host.clone();
        std::thread::spawn(move || serve_connection(&serving, stream));
    }
    // Order, and it is the whole of the reason this is written out rather than
    // left to the end of the scope: the socket goes while the session is still
    // held. Let go first and a new host could take the session and bind this
    // path between the two statements, and the file removed would be its front
    // door rather than ours.
    let _ = std::fs::remove_file(&path);
    drop(claim);
    0
}

/// How long a host that lost the race waits for the winner's socket to appear.
///
/// The winner takes the session and then binds, so the two are microseconds
/// apart and this is generous. It exists because losing gracefully means
/// telling the caller that a host exists, and a probe run a moment too early
/// would report one that does not — which is the two-windows-at-once case, the
/// commonest way to get here at all.
const SOCKET_APPEARS_WITHIN: Duration = Duration::from_secs(2);

/// Become this session's host, or explain why not.
///
/// `Ok` is the listener together with the lock file whose open descriptor *is*
/// the claim — hold it for the life of the process. `Err` is what to print and
/// what to exit with.
///
/// The order is the fix. A socket file is not proof of a live host: one is left
/// behind by a host that was killed, and one belongs to a host that is running,
/// and nothing about the file tells the two apart. Removing it to find out is
/// how a second host took a first host's front door and left it running with
/// terminals nobody could reach any more (#335). So the session is claimed
/// first, with a lock the kernel releases when its holder dies, and only the
/// holder of that claim ever touches the path.
fn take_session(
    config: &Path,
    socket: &Path,
    key: &str,
    budget: Duration,
) -> Result<(UnixListener, File), (String, i32)> {
    let claim = match claim_host(config, key) {
        Ok(claim) => claim,
        Err(holder) => {
            // Somebody else is this session's host. Whatever is at that path is
            // their front door, and this process will not touch it.
            let by = match holder {
                Some(pid) => format!(" by process {pid}"),
                None => String::new(),
            };
            return Err(if socket_answers_within(socket, budget) {
                // The caller wanted a host for this session and there is one.
                (format!("session '{key}' is already served{by}"), 0)
            } else {
                (
                    format!(
                        "session '{key}' is held{by}, but nothing is answering on {}.                          Refusing to start a second host over it — that would strand                          whatever the first one is holding.",
                        socket.display()
                    ),
                    1,
                )
            });
        }
    };
    // The claim is held, so no live host can be listening here: the only
    // process allowed to bind this path is the one holding it, and that is now
    // us. Anything at the path is therefore a corpse — a host that was killed
    // without getting to tidy up — and this is the first moment at which
    // clearing it is safe rather than a guess.
    let _ = std::fs::remove_file(socket);
    match UnixListener::bind(socket) {
        Ok(listener) => Ok((listener, claim)),
        Err(err) => Err((format!("cannot listen on {}: {err}", socket.display()), 1)),
    }
}

/// Where a session's saved layout lives.
///
/// The layout under `sessions/` belongs to instance.rs, which puts every one of
/// a session's files there; this spells it out rather than calling in, because
/// the accessor there resolves the key from the environment and a host knows
/// its own key without asking.
fn state_file_for(config: &Path, key: &str) -> std::path::PathBuf {
    config.join("sessions").join(format!("{key}.toml"))
}

/// Take this session's host lock, or say who holds it.
///
/// `flock`, for the reason `instance::claim_in` gives for the window's own
/// lock: the kernel releases it when the last descriptor on the open file
/// description closes, so a crash, an OOM kill or a compositor restart can
/// never strand a session. A pid file can go stale and a socket file can go
/// stale; this cannot.
///
/// Deliberately **not** `instance::claim_in`'s lock, though it sits beside it.
/// That one answers *who may write this session's saved state*, and today that
/// is the window — a hosted window claims the session and then starts a host
/// for it, so a host taking the window's lock would refuse to start for the
/// very window that asked for it. This one answers *who is serving this
/// session's terminals*. The two become one question when the host becomes the
/// file's writer, and not before.
fn claim_host(config: &Path, key: &str) -> Result<File, Option<u32>> {
    use std::io::Write as _;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    // The layout belongs to instance.rs, which keeps every session's files
    // under `sessions/`; the host's lock lives with them so that one directory
    // answers everything about a session.
    let sessions = config.join("sessions");
    if std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&sessions)
        .is_err()
        && !sessions.is_dir()
    {
        // Nowhere to arbitrate. Refusing is the fail-closed answer: an
        // unarbitrated host is indistinguishable from an arbitrated one, and
        // two of those is the bug.
        return Err(None);
    }
    let lock = host_lock_path(config, key);
    let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock)
    else {
        return Err(None);
    };
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        // Held. Read who by — the holder writes its pid in, so a person looking
        // at a session that will not start is told which process to look at
        // rather than left to guess.
        return Err(std::fs::read_to_string(&lock)
            .ok()
            .and_then(|body| body.trim().parse().ok()));
    }
    let _ = file.set_len(0);
    let _ = writeln!(file, "{}", std::process::id());
    Ok(file)
}

/// Whether a living host holds this session, whatever its socket answers.
///
/// Asked by trying for the lock [`claim_host`] keeps, shared and let go at
/// once. Only a lock that is held says yes: where locks do not work no host
/// can be running either, because a host refuses to start without one.
pub fn session_is_held(config: &Path, key: &str) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(file) = File::open(host_lock_path(config, key)) else {
        return false;
    };
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
    locked != 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
}

fn host_lock_path(config: &Path, key: &str) -> std::path::PathBuf {
    config.join("sessions").join(format!("{key}.host.lock"))
}

/// Whether something is listening on `socket` within `budget`.
///
/// A connection that is accepted is proof of a live listener, which a file at
/// the path is not.
fn socket_answers_within(socket: &Path, budget: Duration) -> bool {
    let deadline = std::time::Instant::now() + budget;
    loop {
        if UnixStream::connect(socket).is_ok() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A host with real pseudoterminals and real children, driven the way a client
/// will drive it — but with both ends in one process, so the tests are fast
/// and nothing has to be cleaned up off-disk.
/// A host for a window's own tests: `panes` panes running `cat`, served on
/// `socket` for as long as the test process lives.
#[cfg(test)]
pub(crate) fn cat_host(socket: &Path, panes: usize) -> Arc<Host> {
    let host = Host::with_shell("test", Some("/bin/cat".into()));
    {
        let _guard = crate::testsync::forks_and_locks();
        for _ in 0..panes {
            host.spawn_pane(None, None, PaneGeom::default())
                .expect("start a pane");
        }
    }
    let listener = UnixListener::bind(socket).expect("bind");
    let serving = host.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let host = serving.clone();
            std::thread::spawn(move || serve_connection(&host, stream));
        }
    });
    host
}

/// A session's host as `serve` starts one, for a test that runs it as a process
/// of its own and kills it. It runs `shell` in every pane and looks at them many
/// times a second, so a test need not wait for the clocks.
#[cfg(test)]
pub(crate) fn serve_for_a_test(key: &str, shell: &str) {
    let path = host_socket_path(key);
    let config = crate::instance::config_dir();
    let (listener, _claim) =
        take_session(&config, &path, key, SOCKET_APPEARS_WITHIN).expect("the session");
    let host = Host::with_shell(key, Some(shell.into()));
    host.persist_to(state_file_for(&config, key));
    let often = Duration::from_millis(60);
    host.start_upkeep(Cadence {
        watch_attached: often,
        watch_detached: often,
        checkpoint_attached: often,
        checkpoint_detached: often,
        ..Cadence::default()
    });
    for stream in listener.incoming().flatten() {
        if host.shutdown.load(Ordering::SeqCst) {
            break;
        }
        let serving = host.clone();
        std::thread::spawn(move || serve_connection(&serving, stream));
    }
    let _ = std::fs::remove_file(&path);
}

#[cfg(test)]
mod owning {
    use std::io::Read;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::hostproto::ClientKind;

    fn within(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        done()
    }

    /// `cat` is the ideal child for these tests: it starts instantly, reads no
    /// startup files, prints no prompt, and echoes exactly what it is given.
    ///
    /// Passed in rather than set in the environment. Tests share one process,
    /// and `set_var` mutates a table every other thread may be reading — which
    /// is not a theory: doing it here made unrelated session tests fail about
    /// half the time, and they were the ones that looked broken.
    fn host_with_cat_pane() -> (Arc<Host>, PaneId) {
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let info = spawn_guarded(&host);
        (host, info.pane)
    }

    /// Wait for all that a line written to a new `cat` pane makes: the
    /// terminal's echo on row 0 and `cat`'s own copy on row 1, each with a line
    /// ending. Nothing more is coming once the second ending has put the cursor
    /// on row 2.
    fn both_copies_are_in(host: &Arc<Host>, pane: PaneId, line: &str) -> bool {
        within(Duration::from_secs(5), || {
            host.row_text(pane, 1).as_deref() == Some(line)
                && host.panes.lock().expect("panes")[&pane]
                    .term
                    .lock()
                    .cursor()
                    .point
                    .line
                    .0
                    == 2
        })
    }

    /// The two halves of #462, joined: what this host puts in its census is
    /// what a window reading that census corrects itself with.
    ///
    /// The window's own rule is unit-tested beside it in `main.rs`, and the
    /// host's classification is tested above — and both of those were already
    /// right while eleven running agents sat in a window that called them
    /// shells for five hours. What nothing tested is the sentence that joins
    /// them, because nothing in the window ever said it: the census was read
    /// once, at attach, and after that the only path was an event that (
    /// measured against a live host, forty seconds, 24 panes) never fires.
    ///
    /// So this is deliberately end to end over the protocol half: a real host,
    /// a real `list-panes` reply, and the real decision a sweep makes from it.
    #[test]
    fn a_window_reading_this_hosts_census_corrects_a_pane_it_has_wrong() {
        let (host, pane) = host_with_cat_pane();
        *host.panes.lock().expect("panes")[&pane]
            .mode
            .lock()
            .expect("mode") = Some(WireMode::Claude);

        let census = host.list_panes();
        // Exactly the live shape: the window believes it is looking at a shell
        // and the host has known better the whole time.
        let believed = vec![(pane.0, crate::pane::PaneMode::Shell)];
        assert_eq!(
            crate::modes_to_apply(&census, &believed),
            vec![(pane.0, crate::pane::PaneMode::Claude)],
            "a window reading this census must come away with the host's answer"
        );

        // And a host that has not classified a pane hands over nothing to
        // convert — the census says `None`, which is not `Shell`.
        *host.panes.lock().expect("panes")[&pane]
            .mode
            .lock()
            .expect("mode") = None;
        assert!(
            crate::modes_to_apply(&host.list_panes(), &believed).is_empty(),
            "an unclassified pane must travel as an absence and stay one"
        );
    }

    /// Say one verb over a connection of this test's own and take the answer.
    ///
    /// Over a real socket pair rather than with no connection at all, because
    /// that is how every control line reaches the host, and a verb whose answer
    /// depends on which connection asked would otherwise be tested against a
    /// shape a client cannot produce.
    /// Says hello first, because every real client does — not because the host
    /// requires it. `answer_cold` is the same thing without the greeting, and
    /// the two agree on every verb, which is the property being kept.
    fn answer(host: &Arc<Host>, line: &str) -> Reply {
        let (_client, conn) = connection(host);
        handle_control_line(host, &hello_of(ClientKind::Tool), Some(&conn));
        handle_control_line(host, line, Some(&conn))
    }

    /// Say one verb over a connection that has said nothing at all.
    fn answer_cold(host: &Arc<Host>, line: &str) -> Reply {
        let (_client, conn) = connection(host);
        handle_control_line(host, line, Some(&conn))
    }

    /// A control connection that outlives one line, for the verbs whose answer
    /// depends on who has been saying what.
    ///
    /// The client half comes back with it and has to be kept: dropping it
    /// closes the socket under the host's own end, and a connection nobody is
    /// listening to is not the one a client would have opened.
    fn connection(host: &Arc<Host>) -> (UnixStream, Arc<Conn>) {
        let (client, server) = UnixStream::pair().expect("pair");
        let conn = Arc::new(Conn::new(
            host.next_conn.fetch_add(1, Ordering::SeqCst),
            server,
            None,
        ));
        (client, conn)
    }

    /// Say one verb on a connection that is having a conversation.
    fn say(host: &Arc<Host>, conn: &Arc<Conn>, line: &str) -> Reply {
        handle_control_line(host, line, Some(conn))
    }

    /// The greeting a client of that kind opens with.
    fn hello_of(kind: ClientKind) -> String {
        serde_json::to_string(&Request::Hello {
            proto: PROTO_VERSION,
            kind,
        })
        .expect("a hello")
    }

    /// Start a pane while holding the fork guard.
    ///
    /// Starting a terminal forks, and a fork briefly hands the child every
    /// descriptor this process holds — including locks another test is in the
    /// middle of asserting about. See `testsync`.
    fn spawn_guarded(host: &Arc<Host>) -> PaneInfo {
        let _guard = crate::testsync::forks_and_locks();
        host.spawn_pane(None, None, PaneGeom::default())
            .expect("start a pane")
            .info
    }

    /// A panic on any thread holding the pane table must not make the host
    /// refuse every request after it.
    ///
    /// The host is never restarted and owns every pane, so a poisoned table
    /// with `expect` behind it is a process that stays up while every window
    /// and every agent loses it: each later connection panics on its first
    /// look at the table. The drill panics a thread under the real lock, checks
    /// that the lock really is poisoned (a drill that poisoned nothing would
    /// pass with the guard removed), and then asks for the census over a real
    /// control line and starts a second pane.
    #[test]
    fn a_panic_under_the_pane_table_does_not_take_the_host_with_it() {
        let (host, pane) = host_with_cat_pane();
        let poisoner = host.clone();
        let _ = std::thread::spawn(move || {
            let _held = poisoner.panes.lock();
            panic!("drill: a bug in some verb while the pane table is held");
        })
        .join();
        assert!(
            host.panes.is_poisoned(),
            "the drill must poison the pane table, or this test proves nothing"
        );

        let listed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            answer(&host, r#"{"verb":"list-panes"}"#)
        }));
        assert!(
            matches!(listed, Ok(Reply::Panes { ref panes }) if panes.iter().any(|p| p.pane == pane)),
            "after a panic under the pane table, list-panes must still answer with the pane"
        );
        let spawned =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| spawn_guarded(&host)));
        assert!(
            spawned.is_ok(),
            "after a panic under the pane table, a new pane must still start"
        );
    }

    /// The same promise for the lock a save holds from read to write: a panic
    /// there must not refuse every later save for the life of the host.
    #[test]
    fn a_panic_during_a_write_does_not_refuse_every_later_save() {
        let scratch = scratch("poisoned-write");
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        host.persist_to(state_file_in(&scratch));
        let poisoner = host.clone();
        let _ = std::thread::spawn(move || {
            let _held = poisoner.writing.lock();
            panic!("drill: a bug between the read and the write");
        })
        .join();
        assert!(
            host.writing.is_poisoned(),
            "the drill must poison `writing`"
        );

        let saved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            host.save(LAYOUT_SCHEMA, "[[tabs]]\nname = \"one\"\n", false)
        }));
        assert!(
            matches!(saved, Ok(Outcome::Ok(Persisted::Written { .. }))),
            "a save after a panic mid-write must still be written"
        );
    }

    #[test]
    fn a_pane_is_a_real_child_that_echoes_what_it_is_told() {
        let (host, pane) = host_with_cat_pane();
        assert!(host.write_to(pane, b"marco\n".to_vec()));

        assert!(
            within(Duration::from_secs(5), || {
                host.row_text(pane, 0).as_deref() == Some("marco")
            }),
            "the pane never showed what was typed into it: {:?}",
            host.row_text(pane, 0)
        );
        let info = &host.list_panes()[0];
        assert!(info.shell_pid > 0, "a pane has a real process");
        assert!(!info.attached, "nobody is watching yet");
    }

    /// Every row the pane is showing, top to bottom.
    fn screen_rows(host: &Host, pane: PaneId) -> Vec<String> {
        let lines = host.panes.lock().expect("panes")[&pane]
            .term
            .lock()
            .screen_lines();
        (0..lines as i32)
            .filter_map(|row| host.row_text(pane, row))
            .collect()
    }

    /// Ask the program in `pane` to send `question` to its terminal, and wait
    /// for `reply` to appear on its screen.
    ///
    /// `cat` hands the question back to the terminal, which parses it as a
    /// real query; the host's answer is then typed into the pane like any
    /// keystroke, and the line discipline echoes it as `^[[…t`. So the answer
    /// is readable on the screen without any client attached — which is also
    /// how a program would see it.
    fn answers_on_screen(host: &Host, pane: PaneId, question: &[u8], reply: &str) {
        assert!(host.write_to(pane, question.to_vec()));
        assert!(
            within(Duration::from_secs(5), || screen_rows(host, pane)
                .iter()
                .any(|row| row.contains(reply))),
            "no {reply:?} on the screen after {question:?}: {:?}",
            screen_rows(host, pane)
        );
    }

    /// #718. A program asking a hosted pane for its text area in pixels
    /// (`CSI 14 t`) is told the size the pane is now.
    ///
    /// The answering thread used to build the reply from the geometry passed
    /// into `spawn_pane`, captured by value when the thread started, while
    /// `resize` wrote a different copy — so every pane answered with the size
    /// it was born at, forever. Image programs (chafa, video players) size
    /// what they draw from this reply, so after a split they drew at the old
    /// size.
    #[test]
    fn a_size_question_is_answered_with_the_size_the_pane_is_now() {
        let (host, pane) = host_with_cat_pane();
        let now = PaneGeom {
            cols: 50,
            rows: 10,
            cell_width: 10,
            cell_height: 24,
        };
        assert!(host.resize(pane, now).is_ok());
        // 10 rows of 24 pixels, 50 columns of 10: height first, as xterm says.
        answers_on_screen(&host, pane, b"\x1b[14t\n", "[4;240;500t");
    }

    /// `CSI 16 t` asks for one cell in pixels. The core answers it from the
    /// cell size it was last told, and `resize` tells it — so the answer is
    /// the pane's cell now, not the one it was born with.
    #[test]
    fn a_cell_size_question_is_answered_by_the_host() {
        let (host, pane) = host_with_cat_pane();
        let now = PaneGeom {
            cols: 50,
            rows: 10,
            cell_width: 10,
            cell_height: 24,
        };
        assert!(host.resize(pane, now).is_ok());
        answers_on_screen(&host, pane, b"\x1b[16t\n", "[6;24;10t");
    }

    /// The host leaves a colour question (`OSC 11 ; ?`) to the window, which
    /// answers it from the pane's theme. The host has no theme, and an answer
    /// from here as well would reach the program as typed input: two replies
    /// to one question (issue 719).
    ///
    /// The first marker is typed after the question, so once it is on the
    /// screen the host has parsed the question and written any reply into
    /// the pane's input. The second marker is typed after that, so once it is
    /// on the screen any reply has been echoed ahead of it.
    #[test]
    fn a_colour_question_is_left_to_the_window() {
        let (host, pane) = host_with_cat_pane();
        answers_on_screen(&host, pane, b"\x1b]11;?\x07\nfirst\n", "first");
        answers_on_screen(&host, pane, b"second\n", "second");
        let rows = screen_rows(&host, pane);
        assert!(
            !rows.iter().any(|row| row.contains("]11;rgb:")),
            "the host answered a colour question: {rows:?}"
        );
    }

    #[test]
    fn attaching_delivers_the_history_it_missed_and_then_the_live_bytes() {
        // The whole point of the handover: a client that was not there for the
        // first line still sees it, and sees the second line after it, once.
        let (host, pane) = host_with_cat_pane();
        host.write_to(pane, b"before you arrived\n".to_vec());
        // BOTH copies before attaching — the terminal's echo on row 0 and
        // cat's own print on row 1. The comment on the last assertion knew
        // every line appears twice; this wait did not, and let cat's copy
        // land live after a snapshot that held the echo. Same race as the
        // socket test, same fix.
        assert!(within(Duration::from_secs(5), || {
            host.row_text(pane, 0).as_deref() == Some("before you arrived")
                && host.row_text(pane, 1).as_deref() == Some("before you arrived")
        }));

        let (client, server) = UnixStream::pair().expect("socket pair");
        assert!(host.attach(pane, server).is_ok());

        host.write_to(pane, b"after you arrived\n".to_vec());

        let mut client = client;
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut seen = Vec::new();
        let mut buf = [0u8; 8192];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match client.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => {
                    seen.extend_from_slice(&buf[..read]);
                    let text = String::from_utf8_lossy(&seen);
                    if text.contains("before you arrived") && text.contains("after you arrived") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let text = String::from_utf8_lossy(&seen);
        let (snapshot, live) = split_snapshot(&text);
        assert!(
            snapshot.contains("before you arrived"),
            "the snapshot did not carry what the client missed: {snapshot:?}"
        );
        assert!(
            live.contains("after you arrived"),
            "live output did not follow the snapshot: {live:?}"
        );
        // The fence's promise, stated exactly: a byte is in the snapshot or in
        // the live stream, never in both. Counting occurrences cannot say this
        // — a pseudoterminal echoes what is typed into it, so every line
        // legitimately appears twice — which is how an earlier version of this
        // test managed to be flaky and right-looking at the same time.
        assert!(
            !live.contains("before you arrived"),
            "output already in the snapshot was sent live as well: {live:?}"
        );
    }

    /// A window that attaches is told the title the pane's program set last,
    /// with nothing asked of the program (#1117).
    ///
    /// Before, a new window started every pane at `shell`, and an idle agent's
    /// pane read `shell` for hours after a window swap, until its program
    /// happened to set a title again. The window's side is played by a core
    /// fed the attached stream, as a replica is; what it hears is what the
    /// pane's header is set from (`TerminalView`'s `TermEvent::Title` arm).
    /// `cat` prints the sequence back, which is how it reaches the terminal as
    /// output; the line discipline's own echo of it is `^[`, which sets nothing.
    #[test]
    fn a_window_that_attaches_is_told_the_title_the_program_set_last() {
        let (host, pane) = host_with_cat_pane();
        host.write_to(pane, b"\x1b]2;an older title\x07\n".to_vec());
        host.write_to(pane, b"\x1b]2;my title\x07\n".to_vec());
        let recorded = host.pane(pane).expect("pane").title.clone();
        assert!(
            within(Duration::from_secs(5), || {
                recorded.lock().unwrap().as_deref() == Some("my title")
            }),
            "the host never recorded the title: {:?}",
            recorded.lock().unwrap()
        );

        let (client, server) = UnixStream::pair().expect("socket pair");
        assert!(host.attach(pane, server).is_ok());
        // Nothing more is written, so a title the window hears came in the
        // snapshot, not live.
        let heard = Arc::new(Heard::default());
        let listener: Arc<dyn vt::Listener> = heard.clone();
        let mut window = vt::Term::new(vt::TermSize::new(100, 28, 8, 16), listener);
        let mut client = client;
        client
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let mut buf = [0u8; 8192];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && heard.titles().is_empty() {
            if let Ok(read) = client.read(&mut buf) {
                window.advance(&buf[..read]);
            }
        }
        assert_eq!(
            heard.titles(),
            vec!["my title".to_string()],
            "the attaching window was not told the pane's last title"
        );
    }

    /// The titles a window's core heard, in order.
    #[derive(Default)]
    struct Heard(Mutex<Vec<String>>);
    impl Heard {
        fn titles(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }
    impl vt::Listener for Heard {
        fn send_event(&self, event: TermEvent) {
            if let TermEvent::Title(title) = event {
                self.0.lock().unwrap().push(title);
            }
        }
    }

    /// A picture a program sends as a temporary file reaches an attached
    /// window as a picture.
    ///
    /// The host's core reads a temporary file and deletes it, and it reads
    /// first, so the window's core used to find nothing there and drew
    /// nothing (seen in a hidden window, 2026-09-25). The window's side is
    /// played here by a core fed the attached stream, as a replica is. `cat`
    /// prints the command back, which is how it reaches the terminal as
    /// output.
    #[cfg(not(feature = "core-alacritty"))]
    #[test]
    fn a_picture_sent_as_a_temporary_file_reaches_the_attached_window() {
        use base64::Engine;
        let (host, pane) = host_with_cat_pane();
        let (client, server) = UnixStream::pair().expect("socket pair");
        assert!(host.attach(pane, server).is_ok());

        let path = std::env::temp_dir().join(format!(
            "tty-graphics-protocol-host-test-{}.rgb",
            std::process::id()
        ));
        std::fs::write(&path, [0xff, 0x00, 0x00]).expect("one red pixel");
        let reference =
            base64::engine::general_purpose::STANDARD.encode(path.to_str().unwrap().as_bytes());
        let command = format!("\x1b_Ga=T,q=2,f=24,s=1,v=1,t=t;{reference}\x1b\\\n");
        host.write_to(pane, command.into_bytes());

        let heard: Arc<dyn vt::Listener> = Arc::new(Silence);
        let mut window = vt::Term::new(vt::TermSize::new(100, 28, 8, 16), heard);
        let mut client = client;
        client
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let mut buf = [0u8; 8192];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && window.pictures().is_empty() {
            if let Ok(read) = client.read(&mut buf) {
                window.advance(&buf[..read]);
            }
        }
        assert_eq!(
            window.pictures().len(),
            1,
            "the window's core never received the picture"
        );
        assert!(
            within(Duration::from_secs(2), || !path.exists()),
            "the host's core still deletes the file it read"
        );
    }

    #[cfg(not(feature = "core-alacritty"))]
    struct Silence;
    #[cfg(not(feature = "core-alacritty"))]
    impl vt::Listener for Silence {
        fn send_event(&self, _event: TermEvent) {}
    }

    /// Split what a client received into the snapshot and everything after it.
    ///
    /// A snapshot ends by restoring the modes, and line wrap is the last one
    /// written, so its final bytes are that mode change. Ordinary terminal
    /// output does not contain it.
    fn split_snapshot(text: &str) -> (&str, &str) {
        const TAIL: &str = "\x1b[?7";
        match text.rfind(TAIL) {
            // the mode letter follows the code
            Some(at) => text.split_at((at + TAIL.len() + 1).min(text.len())),
            None => ("", text),
        }
    }

    #[test]
    fn a_second_attach_supersedes_the_first() {
        // A window relaunching must not be refused by the ghost of the window
        // it replaces, so the newest attach wins and the old stream closes.
        let (host, pane) = host_with_cat_pane();
        let (first_client, first_server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, first_server).is_ok());
        assert!(host.list_panes()[0].attached);

        let (_second_client, second_server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, second_server).is_ok());

        let mut first_client = first_client;
        first_client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buf = [0u8; 4096];
        let mut closed = false;
        for _ in 0..64 {
            match first_client.read(&mut buf) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(_) => continue, // its own snapshot, still draining
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        assert!(
            closed,
            "the superseded client was left holding a live stream"
        );
        assert!(host.list_panes()[0].attached, "the new client holds it");
    }

    #[test]
    fn a_superseded_client_leaving_does_not_take_its_successors_stream() {
        // Found by driving the real binary, and invisible to any test that
        // attaches once. The superseded window is still reading when it is
        // replaced; it notices a moment later and tidies up on the way out.
        // Without an identity on the attachment it tidies away whatever it
        // finds — which is by then the new window's stream — and the terminal
        // that just came back goes dead a second after it arrived.
        let (host, pane) = host_with_cat_pane();

        let (_first_client, first_server) = UnixStream::pair().expect("pair");
        let first = match host.attach(pane, first_server) {
            Outcome::Ok(held) => held,
            Outcome::Err(err) => panic!("{err}"),
        };

        let (_second_client, second_server) = UnixStream::pair().expect("pair");
        let second = match host.attach(pane, second_server) {
            Outcome::Ok(held) => held,
            Outcome::Err(err) => panic!("{err}"),
        };
        assert_ne!(first.serial, second.serial);

        // The superseded client's reader now exits and releases what it holds.
        host.detach(pane, first.serial);

        assert!(
            host.list_panes()[0].attached,
            "the departing client released its successor's stream"
        );

        // And when the current one leaves, it does release.
        host.detach(pane, second.serial);
        assert!(!host.list_panes()[0].attached);
    }

    #[test]
    fn a_client_going_away_kills_nothing() {
        // The product promise, at its smallest: closing a window is not
        // closing a terminal.
        let (host, pane) = host_with_cat_pane();
        let (client, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, server).is_ok());
        drop(client);

        host.write_to(pane, b"still here\n".to_vec());
        assert!(
            within(Duration::from_secs(5), || {
                host.row_text(pane, 0).as_deref() == Some("still here")
            }),
            "the pane died with its client"
        );
        assert_eq!(host.pane_count(), 1);
        assert!(!host.list_panes()[0].ended, "the child is still running");
    }

    #[test]
    fn closing_a_pane_hangs_up_its_process_tree() {
        // The other half of the same promise: an explicit close is intent, and
        // intent kills.
        let (host, pane) = host_with_cat_pane();
        let pid = host.list_panes()[0].shell_pid;

        let outcome = host.close_pane(pane);
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(host.pane_count(), 0, "the pane is gone from the table");

        assert!(
            within(Duration::from_secs(5), || {
                // ESRCH: no such process. Signal 0 asks without sending.
                (unsafe { libc::kill(pid as i32, 0) }) != 0
            }),
            "the child outlived the close"
        );
    }

    #[test]
    fn every_control_line_gets_exactly_one_answer_in_order() {
        // The window matches a reply to its request by place: the n-th line
        // back answers the n-th line sent (`hostctl::Conn::owed`). That holds
        // only while the host answers every line once, nonsense and blank
        // lines included, and never speaks unasked on a connection that has
        // not asked to watch. A host that dropped one answer, or doubled one,
        // would leave every later call reading the wrong reply (#1582).
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let (client, server) = UnixStream::pair().expect("pair");
        let conn = Arc::new(Conn::new(1, server.try_clone().expect("clone"), None));
        let asked = [
            r#"{"verb":"list-panes"}"#,
            "this is not a request",
            "",
            r#"{"verb":"grid-check","pane":99}"#,
            r#"{"verb":"list-panes","an_unknown_field":true}"#,
        ];
        let mut writer = client.try_clone().expect("clone");
        for line in &asked[1..] {
            writer
                .write_all(format!("{line}\n").as_bytes())
                .expect("write a request");
        }
        drop(writer);
        let _ = client.shutdown(std::net::Shutdown::Write);
        let serving = host.clone();
        let first = format!("{}\n", asked[0]);
        let served = std::thread::spawn(move || {
            control_loop(&serving, &conn, first, BufReader::new(server));
        });
        let _ = client.set_read_timeout(Some(Duration::from_secs(5)));
        let mut answers = Vec::new();
        let mut reader = BufReader::new(client);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => answers.push(line),
            }
        }
        served.join().expect("the conversation");
        let shapes: Vec<String> = answers
            .iter()
            .map(|line| {
                let value: serde_json::Value = serde_json::from_str(line.trim()).expect("json");
                value["reply"].as_str().unwrap_or("?").to_string()
            })
            .collect();
        assert_eq!(
            shapes,
            ["panes", "error", "error", "grid-checked", "panes"],
            "one answer per line, in the order asked"
        );
    }

    #[test]
    fn the_wire_answers_every_verb_and_refuses_nonsense() {
        let (host, pane) = host_with_cat_pane();

        let hello = answer(
            &host,
            &serde_json::to_string(&Request::Hello {
                proto: PROTO_VERSION,
                kind: ClientKind::Window,
            })
            .unwrap(),
        );
        assert!(matches!(hello, Reply::Hello { panes: 1, .. }), "{hello:?}");

        let listed = answer(&host, r#"{"verb":"list-panes"}"#);
        assert!(matches!(listed, Reply::Panes { ref panes } if panes.len() == 1));

        let resized = answer(
            &host,
            &serde_json::to_string(&Request::Resize {
                pane,
                geom: PaneGeom {
                    cols: 100,
                    rows: 30,
                    cell_width: 8,
                    cell_height: 16,
                },
            })
            .unwrap(),
        );
        assert!(matches!(
            resized,
            Reply::Resized {
                outcome: Outcome::Ok(()),
                ..
            }
        ));
        assert_eq!(host.list_panes()[0].geom.cols, 100);

        // A version we cannot speak is refused by name, not ignored.
        let mismatched = answer(&host, r#"{"verb":"hello","proto":99,"kind":"window"}"#);
        match mismatched {
            Reply::Error { msg } => assert!(msg.contains("99"), "{msg}"),
            other => panic!("a bad version was accepted: {other:?}"),
        }

        // Garbage gets an answer too. Silence is what started all of this.
        assert!(matches!(
            answer(&host, "{not json at all"),
            Reply::Error { .. }
        ));
        assert!(matches!(
            answer(&host, r#"{"verb":"teleport"}"#),
            Reply::Error { .. }
        ));

        // A verb naming a pane that does not exist says so.
        let closed = answer(&host, r#"{"verb":"close-pane","pane":9999}"#);
        assert!(
            matches!(
                closed,
                Reply::Closed {
                    outcome: Outcome::Err(_),
                    ..
                }
            ),
            "{closed:?}"
        );
    }

    #[test]
    fn a_session_stops_starting_terminals_at_the_host_cap() {
        // Gate 3 put a generous ceiling on the host and nothing implemented
        // it. The window's own cap of four protects the window and nothing
        // else: anything that can open the socket can ask for terminals in a
        // loop, and in a house that runs agents in loops that is a way to lose
        // a machine rather than a hypothetical.
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let _guard = crate::testsync::forks_and_locks();
        for n in 0..HOST_PANE_SANITY_CAP {
            assert!(
                host.spawn_pane(None, None, PaneGeom::default()).is_ok(),
                "the host refused terminal {n}, below its own cap"
            );
        }
        let Err(refused) = host.spawn_pane(None, None, PaneGeom::default()) else {
            panic!("the cap let one more terminal through");
        };
        assert!(
            refused.to_string().contains("64"),
            "refused without saying what the limit is: {refused}"
        );
        assert_eq!(host.pane_count(), HOST_PANE_SANITY_CAP);
    }

    #[test]
    fn terminals_whose_children_have_gone_do_not_pile_up() {
        // A host lives for hours and holds every pane whose child exited, so
        // an ordinary session's churn grows the table for as long as the host
        // runs. They cannot go the instant they die — a window that has lost a
        // stream asks whether the pane ended or was taken, and a forgotten
        // pane answers "ended" to both — so they are kept, and bounded.
        let host = Host::with_shell("test", Some("/bin/true".into()));
        let _guard = crate::testsync::forks_and_locks();
        let wanted = EXITED_KEEP + 6;
        for _ in 0..wanted {
            host.spawn_pane(None, None, PaneGeom::default())
                .expect("start a terminal");
        }
        // Not a count: the sweep runs on every spawn, so the dead are already
        // being bounded while this loop is still spawning, and waiting for
        // twenty-two corpses to be visible at once would be waiting for the
        // thing under test to fail.
        assert!(
            within(Duration::from_secs(10), || {
                let held = host.list_panes();
                !held.is_empty() && held.iter().all(|p| p.ended)
            }),
            "the children never exited: {:?}",
            host.list_panes()
        );

        // The next spawn is where the table is swept — the one place every
        // pane this host will ever hold passes through.
        let newest = host
            .spawn_pane(None, None, PaneGeom::default())
            .expect("start a terminal")
            .info
            .pane;
        // Without the newest: the sweep ran before it existed, and its
        // `/bin/true` may or may not have ended by the time the table is read,
        // which made this 17 on a busy machine (#1625).
        let held: Vec<_> = host
            .list_panes()
            .into_iter()
            .filter(|p| p.pane != newest)
            .collect();
        let dead = held.iter().filter(|p| p.ended).count();
        assert!(
            dead <= EXITED_KEEP,
            "the host is holding {dead} dead terminals: {held:?}"
        );

        // And what it kept is the recent ones: a window asking about the pane
        // that died a moment ago must still get an answer, while the one that
        // died twenty terminals back is nobody's question any more.
        assert!(
            held.iter().any(|p| p.pane.0 == wanted as u64),
            "the pane that died last is the one it forgot: {held:?}"
        );
        assert!(
            !held.iter().any(|p| p.pane.0 == 1),
            "the first terminal of the session is still in the table: {held:?}"
        );
    }

    #[test]
    fn a_connection_that_never_said_hello_is_served_like_any_other() {
        // The wire is stateless on purpose, and this test says so out loud
        // because a gate was built here on 2026-09-10 and reversed the same
        // day. Authorisation is the peer-uid check on the connection, taken
        // before a byte is parsed — a property of every connection rather than
        // a claim in a payload, which is exactly the condition Gate 1 set when
        // it deferred remote attach. A hello adds no authority to that, and
        // requiring one would close the door the version-break repair walks
        // through: a new binary meeting an old host has to be able to say
        // "stand down" to a peer it could never negotiate with.
        let scratch = scratch("cold");
        let (host, pane) = host_with_cat_pane();
        host.persist_to(state_file_in(&scratch));

        assert!(
            matches!(
                answer_cold(
                    &host,
                    &save_line("active = 0\n\n[[tabs]]\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n")
                ),
                Reply::Saved {
                    outcome: Outcome::Ok(_)
                }
            ),
            "a connection that skipped the greeting was refused the save"
        );
        match answer_cold(&host, r#"{"verb":"list-panes"}"#) {
            Reply::Panes { panes } => assert_eq!(panes.len(), 1, "{panes:?}"),
            other => panic!("a question was refused: {other:?}"),
        }
        match answer_cold(&host, &format!(r#"{{"verb":"close-pane","pane":{pane}}}"#)) {
            Reply::Closed {
                outcome: Outcome::Ok(_),
                ..
            } => {}
            other => panic!("a connection that skipped the greeting could not close: {other:?}"),
        }
        assert!(
            matches!(
                answer_cold(&host, r#"{"verb":"shutdown"}"#),
                Reply::ShuttingDown
            ),
            "a connection that skipped the greeting could not stop the host — \
             which is the version-break path, and it has to work"
        );
    }

    /// A window that asks the host to stand down may be gone before the answer
    /// is written. The host has checkpointed for it by then, and a host that
    /// stays up holds the session's name against the build that asked.
    /// Mutation: looking at whether the answer landed first fails here.
    #[test]
    fn a_host_told_to_stand_down_by_a_client_that_hung_up_still_goes() {
        let host = Host::with_shell("test", None);
        let (client, server) = UnixStream::pair().expect("pair");
        let reader = BufReader::new(server.try_clone().expect("clone"));
        let conn = Arc::new(Conn::new(1, server, None));
        drop(client);
        control_loop(&host, &conn, "{\"verb\":\"shutdown\"}\n".into(), reader);
        assert!(host.shutdown.load(Ordering::SeqCst));
    }

    #[test]
    fn a_host_asked_to_stand_down_writes_what_it_had_before_it_goes() {
        // What makes a protocol break survivable. The old host is asked to go
        // by a build that cannot speak to it, and everything the session was
        // has to be in the file by the time it does — the newer build has no
        // other way to learn it. A checkpoint clock that last ran five minutes
        // ago is not that.
        let scratch = scratch("standdown");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());
        assert!(matches!(
            answer(
                &host,
                &save_line("active = 0\n\n[[tabs]]\nname = \"WHAT WAS RUNNING\"\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n")
            ),
            Reply::Saved { outcome: Outcome::Ok(_) }
        ));
        // Taken away, so that what is there afterwards can only have been
        // written on the way out. A file changed underneath is a different
        // case with a rule of its own — the host adopts it — and this test
        // would be answering that question instead of this one.
        std::fs::remove_file(&path).expect("take the file away");
        let (_, checkpoints) = host.upkeep_counts();

        assert!(matches!(
            answer(&host, r#"{"verb":"shutdown"}"#),
            Reply::ShuttingDown
        ));

        assert_eq!(
            host.upkeep_counts().1,
            checkpoints + 1,
            "standing down did not checkpoint"
        );
        let left = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("a host stood down without writing anything: {e}"));
        assert!(
            left.contains("WHAT WAS RUNNING"),
            "a host stood down without writing what it was holding: {left}"
        );
    }

    #[test]
    fn a_peer_whose_version_we_cannot_speak_may_still_ask_us_to_stand_down() {
        // The path a protocol bump walks out through, and the reason the wire
        // stays stateless: the approved recovery is that the old host
        // checkpoints and goes, and the only peer who can ask for that is the
        // one that was just told it cannot be understood. A gate that made the
        // refusal final would have closed the door and the repair with it.
        let (host, _pane) = host_with_cat_pane();
        let (_client, conn) = connection(&host);

        match say(
            &host,
            &conn,
            r#"{"verb":"hello","proto":99,"kind":"window"}"#,
        ) {
            Reply::Error { msg } => assert!(msg.contains("99"), "{msg}"),
            other => panic!("a version we cannot speak was accepted: {other:?}"),
        }
        // A refusal is about one number, not about the peer: it keeps
        // whatever the socket already gave it.
        assert!(matches!(
            say(&host, &conn, r#"{"verb":"list-panes"}"#),
            Reply::Panes { .. }
        ));
        // And it may ask for the thing that makes recovery possible.
        assert!(
            matches!(
                say(&host, &conn, r#"{"verb":"shutdown"}"#),
                Reply::ShuttingDown
            ),
            "the refused peer could not ask the host to stand down"
        );
    }

    #[test]
    fn two_windows_on_one_session_share_its_panes() {
        // The accepted v1 behaviour, written down because it was briefly the
        // opposite. A window-level steal was built on 2026-09-10 — a second
        // `window` hello dropped the first window's connection and every pane
        // sink it held — and reversed the same day: no user asked for it, the
        // authorisation boundary is the peer-uid check on the socket, and
        // anything that can open a second window on this session can already
        // do far worse than watch it.
        //
        // So: saying hello costs nobody anything, and what arbitrates a pane
        // is attaching to it. Most recent attach wins that pane; every other
        // pane stays exactly where it was; both windows stay live.
        let scratch = scratch("shared");
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let first_pane = spawn_guarded(&host).pane;
        let second_pane = spawn_guarded(&host).pane;
        host.persist_to(state_file_in(&scratch));
        let layout = "active = 0\n\n[[tabs]]\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n";

        let (_a_client, window_a) = connection(&host);
        assert!(matches!(
            say(&host, &window_a, &hello_of(ClientKind::Window)),
            Reply::Hello { .. }
        ));
        let (mut a_first, server) = UnixStream::pair().expect("pair");
        let a_holds_first = match host.attach(first_pane, server) {
            Outcome::Ok(held) => held,
            Outcome::Err(err) => panic!("{err}"),
        };
        let (_a_second, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(second_pane, server).is_ok());

        // A second window arrives and says what it is. Under the steal this
        // was the moment window A lost everything.
        let (_b_client, window_b) = connection(&host);
        assert!(matches!(
            say(&host, &window_b, &hello_of(ClientKind::Window)),
            Reply::Hello { .. }
        ));
        assert!(
            host.list_panes().iter().all(|p| p.attached),
            "a window saying hello took another window's streams: {:?}",
            host.list_panes()
        );
        assert!(
            matches!(
                say(&host, &window_a, &save_line(layout)),
                Reply::Saved {
                    outcome: Outcome::Ok(_)
                }
            ),
            "a window saying hello cost the other one the session file"
        );

        // B attaches to one pane. That pane, and only that pane, changes hands
        // — and A's stream for it ends, which is the mechanism that lets A
        // find out rather than guess.
        let (_b_first, server) = UnixStream::pair().expect("pair");
        let b_holds_first = match host.attach(first_pane, server) {
            Outcome::Ok(held) => held,
            Outcome::Err(err) => panic!("{err}"),
        };
        assert_ne!(
            a_holds_first.serial, b_holds_first.serial,
            "the second attach reused the first one's claim"
        );
        a_first
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("a timeout");
        let mut buf = [0u8; 4096];
        let mut closed = false;
        for _ in 0..64 {
            match a_first.read(&mut buf) {
                Ok(0) | Err(_) => {
                    closed = true;
                    break;
                }
                Ok(_) => continue, // its own snapshot, still draining
            }
        }
        assert!(
            closed,
            "the pane changed hands without ending the old stream"
        );

        // Everything else is untouched: the other pane is still A's, both
        // panes are still attended, and both windows can still act.
        assert!(
            host.list_panes().iter().all(|p| p.attached),
            "the second pane lost its stream to an attach on the first: {:?}",
            host.list_panes()
        );
        for (name, conn) in [("the first", &window_a), ("the second", &window_b)] {
            assert!(
                matches!(
                    say(&host, conn, &save_line(layout)),
                    Reply::Saved {
                        outcome: Outcome::Ok(_)
                    }
                ),
                "{name} window was frozen out"
            );
        }
    }

    #[test]
    fn a_tools_hello_takes_nothing_from_the_window_using_the_session() {
        // Nor does anybody else's: this is the same claim as the shared-panes
        // test from the other end, kept because a probe hellos on every launch
        // and a regression here would show up as every launch stealing.
        let (host, pane) = host_with_cat_pane();
        let (_client, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, server).is_ok());

        let (_tool_client, tool) = connection(&host);
        say(&host, &tool, &hello_of(ClientKind::Tool));
        say(&host, &tool, r#"{"verb":"list-panes"}"#);

        assert!(
            host.list_panes()[0].attached,
            "a tool saying hello took the window's stream"
        );
    }

    /// A window has its session from its hello, before its first pane, and
    /// until it goes. A tool's hello never counts as one.
    #[test]
    fn a_window_has_the_session_before_it_has_attached_a_pane() {
        let dir = crate::testsync::Scratch::new("host-hello");
        let path = dir.join("session-test.sock");
        let host = cat_host(&path, 1);
        let taken = || {
            let (_client, tool) = connection(&host);
            let said = say(&host, &tool, &hello_of(ClientKind::Tool));
            matches!(said, Reply::Hello { attended: true, .. })
        };
        assert!(!taken() && !taken(), "only tools have asked");
        let window = crate::hostctl::HostLink::attach_at(&path).expect("attach");
        assert!(taken(), "a second window would take this one's panes");
        drop(window);
        assert!(crate::testsync::soon(|| !taken()), "it has gone");
    }

    /// A save of `layout`, as a client would send it.
    fn save_line(layout: &str) -> String {
        serde_json::to_string(&Request::Save {
            schema: LAYOUT_SCHEMA,
            body: layout.to_string(),
            allow_shrink: false,
        })
        .expect("a save")
    }

    #[test]
    fn a_tool_asking_questions_never_costs_a_window_its_pane() {
        // Attaching is a property of opening a byte stream, not of saying
        // hello — which is what makes this safe by construction rather than by
        // a check somebody has to remember. It matters because resolving a
        // session probes every candidate host, and if asking could steal, then
        // every launch would detach the window already running.
        let (host, pane) = host_with_cat_pane();
        let (_client, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, server).is_ok());
        assert!(host.list_panes()[0].attached);

        for line in [
            serde_json::to_string(&Request::Hello {
                proto: PROTO_VERSION,
                kind: ClientKind::Tool,
            })
            .unwrap(),
            r#"{"verb":"list-panes"}"#.to_string(),
        ] {
            answer(&host, &line);
        }
        assert!(
            host.list_panes()[0].attached,
            "a tool's questions detached the window"
        );
    }

    #[test]
    fn a_pane_knows_which_session_and_pane_it_is() {
        // The stale comment made true: identity is handed down rather than
        // inferred by walking /proc, which is where the cross-wiring came from.
        let host = Host::with_shell("session-under-test", Some("/bin/cat".into()));
        let info = spawn_guarded(&host);

        let environ = environ_after_exec(info.shell_pid, "/bin/cat");
        let told = |want: String| environ.contains(&want);
        assert!(
            told("TD_SESSION=session-under-test".into()),
            "the child was not told its session"
        );
        assert!(
            told(format!("TD_PANE_ID={}", info.pane)),
            "the child was not told its pane"
        );
        let tag = crate::hostproto::session_tag("session-under-test");
        assert!(
            told(format!("TD_TAG={tag}")),
            "the child was not told the tag its bench signs with"
        );
    }

    /// The environment a child process was started with, read once it has
    /// exec'd `program` (until then /proc shows the test parent's).
    ///
    /// Two waits, because the kernel points `exe` at the new program when it
    /// swaps in the new address space and records where that space keeps its
    /// environment only later: `environ` reads empty in between, and on a busy
    /// machine the child can be preempted right there (#1595, #1646). An
    /// environment that arrives without what the caller wants still fails the
    /// caller's own assertions.
    fn environ_after_exec(pid: u32, program: &str) -> Vec<String> {
        let executable = std::fs::canonicalize(program).expect("fixture executable");
        let mut environ = Vec::new();
        assert!(
            crate::testsync::soon(|| {
                let exec_done = std::fs::read_link(format!("/proc/{pid}/exe"))
                    .is_ok_and(|path| path == executable);
                if exec_done {
                    environ = std::fs::read(format!("/proc/{pid}/environ"))
                        .expect("read the child's environment");
                }
                !environ.is_empty()
            }),
            "the fixture child did not exec with an environment"
        );
        environ
            .split(|b| *b == 0)
            .map(|item| String::from_utf8_lossy(item).into_owned())
            .collect()
    }

    #[test]
    fn a_pane_is_started_on_the_desktop_of_the_window_asking() {
        // Issue 1043. A host outlives windows and can start before the
        // desktop does, so what it inherited says nothing about the desktop
        // the person is on. The window asking for the terminal says, and its
        // answer is the one the child gets: a synthetic display here, which no
        // test runner has, so it can only have come from the request.
        let host = Host::with_shell("desktop-under-test", Some("/bin/cat".into()));
        let desktop: std::collections::BTreeMap<String, String> = [
            ("DISPLAY", ":1043"),
            ("WAYLAND_DISPLAY", "wayland-issue-1043"),
            ("XAUTHORITY", "/tmp/xauth-issue-1043"),
            // Not a desktop variable: a client cannot set this in a terminal.
            ("LD_PRELOAD", "/tmp/not-a-desktop-variable.so"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let info = {
            let _guard = crate::testsync::forks_and_locks();
            host.spawn_pane_on(None, None, PaneGeom::default(), Some(&desktop))
                .expect("start a pane")
                .info
        };
        let environ = environ_after_exec(info.shell_pid, "/bin/cat");
        for want in [
            "DISPLAY=:1043",
            "WAYLAND_DISPLAY=wayland-issue-1043",
            "XAUTHORITY=/tmp/xauth-issue-1043",
        ] {
            assert!(
                environ.iter().any(|item| item == want),
                "the child was not started on the window's desktop: {want} missing"
            );
        }
        assert!(
            !environ.iter().any(|item| item.starts_with("LD_PRELOAD=")),
            "a variable that is not a desktop variable reached the child"
        );
    }

    #[test]
    fn an_agent_resumed_by_the_host_reaches_the_window_s_desktop() {
        // Issue 1043, the restored half. The recipe arrives on the wire
        // beside the window's desktop and the host types it into the new
        // shell, so what the recipe runs sees the window's display. The
        // recipe here writes the display it sees to a file, standing in for an
        // agent that needs it to paste an image.
        let host = Host::with_shell("resume-desktop", Some("/bin/sh".into()));
        let out = std::env::temp_dir().join(format!("td-desktop-1043-{}", std::process::id()));
        let _ = std::fs::remove_file(&out);
        let recipe = format!(
            "printf '%s|%s' \"$WAYLAND_DISPLAY\" \"$DISPLAY\" > {}",
            out.display()
        );
        let request = serde_json::json!({
            "verb": "spawn-pane",
            "resume": recipe,
            "geom": PaneGeom::default(),
            "desktop": {"WAYLAND_DISPLAY": "wayland-issue-1043", "DISPLAY": ":1043"},
        })
        .to_string();
        let reply = {
            let _guard = crate::testsync::forks_and_locks();
            answer(&host, &request)
        };
        assert!(
            matches!(reply, Reply::Spawned { started: true, .. }),
            "the host did not start the terminal: {reply:?}"
        );
        assert!(
            within(Duration::from_secs(10), || std::fs::read_to_string(&out)
                .is_ok_and(|s| s.contains('|'))),
            "the resumed command never ran"
        );
        let seen = std::fs::read_to_string(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        assert_eq!(
            seen, "wayland-issue-1043|:1043",
            "the resumed command saw another desktop"
        );
    }

    #[test]
    fn the_watcher_names_what_is_running_in_a_real_pane() {
        // The relocated question, asked where it can now be answered: only the
        // process holding the pseudoterminal can call tcgetpgrp on it.
        let (host, _pane) = host_with_cat_pane();
        assert_eq!(
            host.list_panes()[0].mode,
            None,
            "a pane nobody has looked at claims to be nothing"
        );

        // A child that has been forked but has not yet taken the terminal has
        // no foreground group, so the first tick may legitimately learn
        // nothing. Polling is the honest way to wait for that.
        assert!(
            within(Duration::from_secs(5), || {
                host.watch_once();
                host.list_panes()[0].mode.is_some()
            }),
            "the watcher never classified a live pane"
        );
        assert_eq!(
            host.list_panes()[0].mode,
            Some(WireMode::Shell),
            "this pane's own program is what is in front of it"
        );
    }

    #[test]
    fn brief_launch_local_foreground_is_measured_in_a_real_host_pane() {
        let host = Host::with_shell("test", Some("/bin/sh".into()));
        let started = spawn_agent(&host, "TD_LOCAL_AGENT=1 cat");
        assert!(
            within(Duration::from_secs(5), || {
                host.watch_once();
                host.list_panes().iter().any(|p| {
                    p.pane == started.info.pane
                        && p.mode == Some(WireMode::Other(crate::launcher::LOCAL_AGENT_MODE.into()))
                })
            }),
            "the declared foreground local program was not observed"
        );
        assert!(host.write_to(started.info.pane, vec![4]));
        assert!(
            within(Duration::from_secs(5), || {
                host.watch_once();
                host.list_panes()
                    .iter()
                    .any(|p| p.pane == started.info.pane && p.mode == Some(WireMode::Shell))
            }),
            "the enclosing shell inherited the local agent label after the program exited"
        );
    }

    #[test]
    fn brief_launch_local_declaration_is_classified_and_retires_to_shell() {
        let local = WireMode::Other(crate::launcher::LOCAL_AGENT_MODE.into());
        let other = WireMode::Other("python".into());
        assert_eq!(
            classify_local(other.clone(), Some(b"TD_LOCAL_AGENT=1\0")),
            local
        );
        assert_eq!(classify_local(other.clone(), None), other);
        assert_eq!(
            classify_local(WireMode::Codex, Some(b"TD_LOCAL_AGENT=1\0")),
            WireMode::Codex
        );
        assert_eq!(
            next_mode(Some(&local), Some(WireMode::Shell), true),
            Some(local.clone())
        );
        assert_eq!(
            next_mode(Some(&local), Some(WireMode::Shell), false),
            Some(WireMode::Shell)
        );
    }

    #[test]
    fn the_naming_rule_is_the_one_the_window_has_always_used() {
        assert_eq!(classify("claude", "claude"), WireMode::Claude);
        assert_eq!(
            classify("node", "/home/me/.local/bin/claude --resume 4a1c"),
            WireMode::Claude,
            "an agent run through a launcher is still the agent"
        );
        assert_eq!(classify("codex", "codex"), WireMode::Codex);
        assert_eq!(classify("ssh", "ssh box"), WireMode::Remote);
        assert_eq!(classify("bash", "-bash"), WireMode::Shell);
        assert_eq!(
            classify("vim", "vim src/host.rs"),
            WireMode::Other("vim".into()),
            "anything else is reported by name rather than lumped in"
        );
    }

    #[test]
    fn an_agent_keeps_its_name_through_the_children_it_runs() {
        // An agent shells out constantly; each child is the foreground group
        // for as long as it runs. Renaming the pane every time flickers the
        // header, so the agent's own screen holds its identity.
        let claude = WireMode::Claude;
        assert_eq!(
            next_mode(Some(&claude), Some(WireMode::Shell), true),
            Some(WireMode::Claude),
            "a child process renamed the pane out from under the agent"
        );
        // And when the agent has actually gone, the demotion is real.
        assert_eq!(
            next_mode(Some(&claude), Some(WireMode::Shell), false),
            Some(WireMode::Shell),
            "the pane stayed an agent after the agent exited"
        );
        // A promotion is never held back by the rule.
        assert_eq!(
            next_mode(Some(&WireMode::Shell), Some(WireMode::Codex), true),
            Some(WireMode::Codex)
        );
    }

    #[test]
    fn a_mode_the_kernel_would_not_give_never_overwrites_one_it_did() {
        // The whole reason classify_foreground answers with an Option. A window
        // could collapse "cannot say" into "shell" because it was looking at
        // its own terminal; this value travels to a process that cannot tell
        // the two apart.
        assert_eq!(
            next_mode(Some(&WireMode::Claude), None, false),
            Some(WireMode::Claude),
            "a failed reading erased a real one"
        );
        assert_eq!(next_mode(None, None, false), None);

        // And the failure is real: a file that is not a terminal has no
        // foreground process group.
        let not_a_terminal = File::open("/dev/null").expect("/dev/null");
        assert_eq!(classify_foreground(&not_a_terminal, 1), None);
    }

    #[test]
    fn the_checkpoint_reads_where_a_pane_actually_is() {
        // The other half of the relocation. `cwd` on the wire is a reading
        // taken through the pseudoterminal, not the directory the pane was
        // asked to start in — the two stop being the same thing the moment
        // somebody types `cd`.
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let info = spawn_guarded(&host);
        assert_eq!(
            info.cwd, None,
            "nothing was asked for, so nothing is claimed"
        );

        assert!(
            within(Duration::from_secs(5), || {
                host.checkpoint_once();
                host.list_panes()[0].cwd.is_some()
            }),
            "the checkpoint never read the pane's directory"
        );
        let read = host.list_panes()[0].cwd.clone().expect("a directory");
        assert_eq!(
            std::fs::canonicalize(&read).expect("the reported directory exists"),
            std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap(),
            "the checkpoint reported a directory the pane is not in"
        );
    }

    /// Start a pane holding a named conversation, under the fork guard.
    fn spawn_agent(host: &Arc<Host>, recipe: &str) -> Spawn {
        let _guard = crate::testsync::forks_and_locks();
        host.spawn_pane(None, Some(recipe.into()), PaneGeom::default())
            .expect("start a pane")
    }

    #[test]
    fn a_session_will_not_run_the_same_agent_twice() {
        // #339. A window decides what to start by comparing a saved layout
        // against a list of panes taken a moment earlier, so an agent can begin
        // in a pane that list never showed and the window starts a second copy.
        // Two agents on one conversation, both billing, both writing the same
        // transcript. The check has to happen where the spawning does.
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let first = spawn_agent(&host, "claude --resume 48be90b8");
        assert!(first.started, "the first one is a real terminal");

        let second = spawn_agent(&host, "claude --resume 48be90b8");
        assert!(
            !second.started,
            "a second terminal was started for a conversation already running in one"
        );
        assert_eq!(
            second.info.pane, first.info.pane,
            "the answer must name the pane already running it"
        );
        assert_eq!(host.pane_count(), 1, "two terminals exist for one agent");

        // A different conversation is a different terminal.
        let other = spawn_agent(&host, "claude --resume 0000ffff");
        assert!(other.started);
        assert_eq!(host.pane_count(), 2);
    }

    /// A host whose pane runs a real shell with a stand-in agent in it, started
    /// as `claude --resume 48be90b8`: a copy of the shell under that name, which
    /// runs until it is told to quit. The caller holds `forks_and_locks` for as
    /// long as it lives, or a test that counts agents finds this one.
    fn host_with_an_agent(tag: &str) -> (Arc<Host>, StandIn, Spawn) {
        let dir = crate::testsync::Scratch::new(tag);
        let (claude, agent) = (dir.path().join("claude"), dir.path().join("agent.sh"));
        crate::testsync::copy_program(Path::new("/bin/sh"), &claude);
        std::fs::write(
            &agent,
            "while read -r l; do [ \"$l\" = quit ] && exit; done\n",
        )
        .unwrap();
        let (claude, agent) = (claude.display(), agent.display());
        let recipe = format!("'{claude}' '{agent}' --resume 48be90b8");
        let host = Host::with_shell(tag, Some("/bin/sh".into()));
        let spawn = host
            .spawn_pane(None, Some(recipe), PaneGeom::default())
            .expect("start a pane");
        let shell = spawn.info.shell_pid;
        (host, StandIn { shell, _dir: dir }, spawn)
    }

    /// Ends a stand-in agent, and the shell it runs in, however its test ends.
    ///
    /// The shell too: `dash`, which is `/bin/sh` on Ubuntu, does not collect a
    /// background program that was killed until its next command, so the dead
    /// agent stayed listed under it and a test that counts agents found it.
    struct StandIn {
        shell: u32,
        _dir: crate::testsync::Scratch,
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            let children = format!("/proc/{0}/task/{0}/children", self.shell);
            let pids = || std::fs::read_to_string(&children).unwrap_or_default();
            let agents = pids();
            let agents = agents.split_whitespace().filter_map(|p| p.parse().ok());
            for pid in agents.chain([self.shell as i32]) {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            within(Duration::from_secs(5), || pids().trim().is_empty());
        }
    }

    /// Look until pane 0's agent is as `want` says.
    fn agent_becomes(host: &Arc<Host>, want: fn(AgentHere) -> bool) -> bool {
        within(Duration::from_secs(10), || {
            host.watch_once();
            let pane = host.pane_list().remove(0).1;
            let now = *pane.agent.held();
            want(now)
        })
    }

    #[test]
    fn an_agent_a_person_quit_is_not_running_in_its_shell() {
        // #1675. The line that resumes it stays, so asking for the conversation
        // again was answered with the shell the agent had left.
        let _guard = crate::testsync::forks_and_locks();
        let (host, _agent, first) = host_with_an_agent("agent-quit");
        assert!(agent_becomes(&host, |a| a == AgentHere::Running));
        let pane = host.pane_list().remove(0).1;
        // As a reading of a real one would leave it: this one keeps no
        // conversation to be read from.
        let line = "claude --resume 48be90b8".to_string();
        pane.runtime.held().resume = Some(line.clone());
        assert!(pane.runs(&line, || false), "it is running");
        let id = first.info.pane.0;
        let quit = |after, asleep: bool| host.agents_quit(after, |_| asleep)[&id];
        assert!(!quit(Duration::ZERO, false));

        pane.input.notify(b"quit\n".to_vec());
        assert!(agent_becomes(&host, |a| matches!(a, AgentHere::Left(_))));
        host.checkpoint_once();
        assert_eq!(pane.runtime.held().resume, Some(line.clone()));
        assert!(!pane.runs(&line, || false), "the shell is not the agent");
        assert!(pane.runs(&line, || true), "asleep, it wakes there");
        // It has only just gone, as it would have in a shutdown.
        assert!(!quit(QUIT_FOR, false));
        assert!(quit(Duration::ZERO, false));
        assert!(!quit(Duration::ZERO, true), "asleep, it was not quit");
    }

    #[test]
    fn a_suspended_agent_has_not_been_quit() {
        let _guard = crate::testsync::forks_and_locks();
        let (host, _agent, started) = host_with_an_agent("agent-suspended");
        assert!(agent_becomes(&host, |a| a == AgentHere::Running));
        host.pane_list().remove(0).1.input.notify(b"\x1a".to_vec());
        // The shell is at its prompt again, with the agent stopped behind it.
        let pane = host.pane_list().remove(0).1;
        let master = pane.master.file().unwrap();
        assert!(within(Duration::from_secs(10), || {
            crate::session::fg_pgid(&master) == Some(started.info.shell_pid)
        }));
        host.watch_once();
        assert_eq!(*pane.agent.held(), AgentHere::Running);
    }

    #[test]
    fn a_quit_agent_is_marked_beside_its_line_and_one_that_runs_is_not() {
        let layout = r#"
[[tabs]]
[tabs.node.Split]
dir = "Row"
ratio = 0.5
[tabs.node.Split.a.Leaf]
pane_id = 1
resume = "claude --resume 4a1c"
[tabs.node.Split.b.Leaf]
pane_id = 2
resume = "claude --resume 5b2d"
agent_quit = true
"#;
        let mut layout: toml::Value = layout.parse().unwrap();
        mark_quit(&mut layout, &[(1, true), (2, false)].into());
        let split = &layout["tabs"][0]["node"]["Split"];
        assert_eq!(split["a"]["Leaf"]["agent_quit"].as_bool(), Some(true));
        let line = split["a"]["Leaf"]["resume"].as_str();
        assert_eq!(line, Some("claude --resume 4a1c"));
        assert!(split["b"]["Leaf"].get("agent_quit").is_none());
    }

    #[test]
    fn a_new_host_leaves_the_word_of_the_last_one_for_the_window_to_read() {
        // It writes the file within milliseconds of starting, with no panes yet,
        // and took every mark off: each quit agent was started again.
        let scratch = crate::testsync::Scratch::new("quit-restart");
        let path = state_file_in(&scratch);
        let saved = "[[tabs]]\n[tabs.node.Leaf]\npane_id = 2\n\
                     resume = \"claude --resume 4a1c\"\nagent_quit = true\n";
        std::fs::write(&path, saved).unwrap();
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        host.persist_to(path.clone());
        host.checkpoint_once();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("panes = 1"), "it did write: {written}");
        assert!(written.contains("agent_quit = true"), "{written}");
    }

    #[test]
    fn asking_for_an_agent_twice_is_two_agents() {
        // The check is against running one CONVERSATION twice, and a recipe
        // that names none is not one: `claude`, `claude --continue`, `codex
        // resume --last` are each a request for an agent. Refusing the second
        // hands one terminal to two leaves, which is the failure the check
        // exists to prevent, arriving through the check.
        //
        // It is the client's own repair for a duplicate that asks this:
        // `dedupe_resumes` rewrites a repeated line down to bare `claude`, and
        // a layout holding two of those wants two agents.
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let first = spawn_agent(&host, "claude");
        assert!(first.started);
        let second = spawn_agent(&host, "claude");
        assert!(
            second.started,
            "a second agent was refused a terminal over a recipe that names no conversation"
        );
        assert_ne!(second.info.pane, first.info.pane);
        assert_eq!(host.pane_count(), 2);
    }

    #[test]
    fn a_pane_with_no_recipe_is_deduplicated_against_nothing() {
        // An ordinary terminal has no identity to be the same as. Two of them
        // are two of them, which is what asking for a second one means.
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        spawn_guarded(&host);
        spawn_guarded(&host);
        assert_eq!(host.pane_count(), 2);
    }

    #[test]
    fn a_conversation_whose_terminal_has_ended_is_started_again() {
        // A pane whose child has gone is not running anything, whatever it was
        // started to run. Binding a leaf to a corpse would show somebody a dead
        // screen where their agent should be.
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let first = spawn_agent(&host, "claude --resume 48be90b8");
        let pid = first.info.shell_pid;
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
        assert!(
            within(Duration::from_secs(5), || host.list_panes()[0].ended),
            "the pane never registered that its child had gone"
        );

        let again = spawn_agent(&host, "claude --resume 48be90b8");
        assert!(
            again.started,
            "a conversation whose terminal had ended was refused a new one"
        );
        assert_ne!(again.info.pane, first.info.pane);
    }

    #[test]
    fn the_host_types_the_recipe_it_was_handed() {
        // It types it because it is the thing that decided not to type it a
        // second time. Split between the two and the refusal means nothing —
        // the window would go on typing into a pane it did not start.
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let spawn = spawn_agent(&host, "marco");
        assert!(
            within(Duration::from_secs(5), || {
                host.row_text(spawn.info.pane, 0).as_deref() == Some("marco")
            }),
            "the host never typed what it was handed: {:?}",
            host.row_text(spawn.info.pane, 0)
        );
    }

    #[test]
    fn a_pane_whose_child_has_gone_keeps_the_last_directory_it_was_in() {
        // Only an answer replaces an answer. The reading fails the moment the
        // child does — `/proc` goes with it — and a reading that could not be
        // taken is not a pane in no directory: it is a pane nobody could ask.
        //
        // This is the pane a saved layout most needs to be right about. An
        // ended pane's leaf is what a restore reads to decide where to start
        // its replacement, and erasing the directory here would start it in the
        // wrong one.
        let (host, pane) = host_with_cat_pane();
        assert!(
            within(Duration::from_secs(5), || {
                host.checkpoint_once();
                host.list_panes()[0].cwd.is_some()
            }),
            "the pane was never read while it was alive"
        );
        let while_it_lived = host.list_panes()[0].cwd.clone().expect("a directory");

        let pid = host.list_panes()[0].shell_pid;
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
        assert!(
            within(Duration::from_secs(5), || host.list_panes()[0].ended),
            "the pane never registered that its child had gone"
        );
        assert!(
            within(Duration::from_secs(5), || {
                std::fs::read_link(format!("/proc/{pid}/cwd")).is_err()
            }),
            "the child's /proc entry is still readable, so this proves nothing"
        );

        host.checkpoint_once();
        assert_eq!(
            host.list_panes()[0].cwd.as_deref(),
            Some(while_it_lived.as_str()),
            "a reading that could not be taken erased one that had been"
        );
        let _ = pane;
    }

    #[test]
    fn a_host_nobody_is_watching_stops_polling_like_one_that_is() {
        // Hosts now outlive the windows watching them, so an idle one keeping
        // window cadence is a cost that scales with how well the feature works.
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        let info = spawn_guarded(&host);
        host.start_upkeep(Cadence {
            watch_attached: Duration::from_millis(20),
            watch_detached: Duration::from_secs(30),
            checkpoint_attached: Duration::from_millis(20),
            checkpoint_detached: Duration::from_secs(30),
            ..never_idles()
        });

        // Detached: one pass each, and then a long sleep. Twenty milliseconds
        // of cadence over this long would be dozens.
        std::thread::sleep(Duration::from_millis(400));
        let (watches, checkpoints) = host.upkeep_counts();
        assert!(
            watches <= 2 && checkpoints <= 2,
            "a host nobody is watching kept polling: {watches} watches, {checkpoints} checkpoints"
        );

        // A window arrives, and must not wait out the rest of a detached sleep
        // to be served.
        let (_client, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(info.pane, server).is_ok());
        assert!(
            within(Duration::from_secs(5), || {
                let (now_watches, now_checkpoints) = host.upkeep_counts();
                now_watches >= watches + 3 && now_checkpoints >= checkpoints + 3
            }),
            "attaching did not restore the attached cadence"
        );
    }

    #[test]
    fn a_grid_check_states_a_hash_and_the_offset_it_was_taken_at() {
        // The two ends have to be counting the same bytes, or the guard cannot
        // tell a client that is behind from one that is wrong.
        let (host, pane) = host_with_cat_pane();
        let (client, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, server).is_ok());
        host.write_to(pane, b"something to hash\n".to_vec());
        // Bytes still on their way when the count is taken would reach the
        // client too, and it would then have read more than was stated.
        assert!(both_copies_are_in(&host, pane, "something to hash"));

        let check = match host.grid_check(pane) {
            Outcome::Ok(check) => check,
            Outcome::Err(err) => panic!("{err}"),
        };
        assert_eq!(check.pane, pane);
        assert!(
            check.stream_offset > 0,
            "a snapshot alone is not zero bytes"
        );

        // What the host says it wrote is what the client can read: no more, and
        // no fewer.
        let mut client = client;
        client
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut read = 0u64;
        let mut buf = [0u8; 8192];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && read < check.stream_offset {
            match client.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => read += n as u64,
                Err(_) => {}
            }
        }
        assert_eq!(
            read, check.stream_offset,
            "the host's count of what it wrote is not what the client received"
        );
    }

    #[test]
    fn the_hash_is_the_grid_and_moves_only_when_the_grid_does() {
        let (host, pane) = host_with_cat_pane();
        let (_client, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, server).is_ok());
        host.write_to(pane, b"first\n".to_vec());
        assert!(both_copies_are_in(&host, pane, "first"));

        let hash_of = |host: &Arc<Host>| match host.grid_check(pane) {
            Outcome::Ok(check) => check.hash,
            Outcome::Err(err) => panic!("{err}"),
        };
        let settled = hash_of(&host);
        assert_eq!(settled, hash_of(&host), "a still terminal changed its hash");

        host.write_to(pane, b"second\n".to_vec());
        assert!(
            within(Duration::from_secs(5), || hash_of(&host) != settled),
            "the grid changed and the hash did not"
        );
    }

    #[test]
    fn a_pane_nobody_is_reading_has_no_offset_to_state() {
        // Unknown is not zero, on the wire most of all: a client handed 0 here
        // would compare its own offset against a number that means nothing.
        let (host, pane) = host_with_cat_pane();
        assert!(
            matches!(host.grid_check(pane), Outcome::Err(_)),
            "an unwatched pane claimed a stream offset"
        );
        assert!(matches!(host.grid_check(PaneId(9999)), Outcome::Err(_)));

        // Over the wire the same, with an answer rather than a silence.
        let checked = answer(&host, r#"{"verb":"grid-check","pane":9999}"#);
        assert!(
            matches!(
                checked,
                Reply::GridChecked {
                    outcome: Outcome::Err(_),
                    ..
                }
            ),
            "{checked:?}"
        );
    }

    #[test]
    fn a_pane_that_has_just_appeared_is_read_without_waiting_for_the_clock() {
        // Every period here is thirty seconds, so the only thing that can move
        // the count within the test is the spawn itself waking the clocks.
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        host.start_upkeep(Cadence {
            watch_attached: Duration::from_secs(30),
            watch_detached: Duration::from_secs(30),
            checkpoint_attached: Duration::from_secs(30),
            checkpoint_detached: Duration::from_secs(30),
            ..never_idles()
        });
        std::thread::sleep(Duration::from_millis(100));
        let (_, before) = host.upkeep_counts();

        spawn_guarded(&host);

        assert!(
            within(Duration::from_secs(5), || host.upkeep_counts().1 > before),
            "a pane that had just appeared waited for the clock instead of waking it"
        );
        assert!(
            within(Duration::from_secs(5), || host.list_panes()[0]
                .cwd
                .is_some()),
            "and nothing had read where it was"
        );
    }

    /// A config directory and a socket path of this test's own.
    ///
    /// Passed in rather than set in the environment, for the reason the shell
    /// is: tests share one process, and `set_var` mutates a table every other
    /// thread may be reading.
    /// The paths a host test needs, inside a scratch directory that takes
    /// itself away.
    ///
    /// The guard is `testsync::Scratch`, shared with every other test helper in
    /// the suite — this file had its own copy of the same idea, and a rule with
    /// two implementations is a rule that drifts. The tag keeps the `claim-`
    /// prefix so a stray directory can still be attributed to these tests at a
    /// glance.
    ///
    /// **Bind the scratch to a name before using these.** `scratch_of(&Scratch::new("x"))`
    /// drops the guard at the end of that statement and takes the directory
    /// with it, which fails loudly if the test touches it afterwards and
    /// silently if it does not.
    fn scratch(tag: &str) -> crate::testsync::Scratch {
        crate::testsync::Scratch::new(&format!("claim-{tag}"))
    }

    /// Where this test's session files live.
    fn config_in(scratch: &crate::testsync::Scratch) -> std::path::PathBuf {
        scratch.join("config")
    }

    /// A socket path of its own, with the runtime directory made — a host binds
    /// into it, and `bind` will not create the parent.
    fn socket_in(scratch: &crate::testsync::Scratch) -> std::path::PathBuf {
        let run = scratch.join("run");
        std::fs::create_dir_all(&run).expect("a private runtime dir");
        run.join("session.sock")
    }

    /// The saved state file, with its directory already made — a test standing
    /// in for a person restoring a backup writes it before anything else has.
    fn state_file_in(scratch: &crate::testsync::Scratch) -> std::path::PathBuf {
        let sessions = config_in(scratch).join("sessions");
        std::fs::create_dir_all(&sessions).expect("a sessions directory");
        sessions.join("under-test.toml")
    }

    fn inode_of(path: &std::path::Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path)
            .unwrap_or_else(|e| panic!("no {}: {e}", path.display()))
            .ino()
    }

    /// Short, because these tests all arrange for the answer to be immediate.
    const SOON: Duration = Duration::from_millis(200);

    #[test]
    fn a_second_host_never_takes_a_live_session_socket() {
        // #335. `serve` used to unlink whatever socket file it found and bind
        // its own, on the reasoning that a file left by a dead host is not a
        // running host. True, and it cannot tell that case from a live one — so
        // a second host took the first's front door and left it running, with
        // its terminals, and no name by which anything could reach them again.
        let _guard = crate::testsync::forks_and_locks();
        let scratch = scratch("clash");
        let (config, socket) = (config_in(&scratch), socket_in(&scratch));

        let (first, _claim) = take_session(&config, &socket, "clash", SOON)
            .expect("the first host takes the session");
        let front_door = inode_of(&socket);
        assert!(
            UnixStream::connect(&socket).is_ok(),
            "the first host is not listening, so this proves nothing"
        );

        let (why, code) = take_session(&config, &socket, "clash", SOON)
            .expect_err("a second host took a session that was already served");
        assert_eq!(
            code, 0,
            "a caller that wanted a host for this session has one: {why}"
        );

        assert_eq!(
            inode_of(&socket),
            front_door,
            "the second host replaced the first host's socket"
        );
        assert!(
            UnixStream::connect(&socket).is_ok(),
            "the first host was left running and unreachable"
        );
        drop(first);
    }

    #[test]
    fn a_socket_left_by_a_host_that_died_is_cleared_rather_than_honoured() {
        // The case the unconditional remove was written for, which has to keep
        // working: a host killed outright leaves its socket behind, and the
        // session must still be startable. A fix that refused here would trade
        // one unreachable session for a permanently unstartable one.
        let _guard = crate::testsync::forks_and_locks();
        let scratch = scratch("corpse");
        let (config, socket) = (config_in(&scratch), socket_in(&scratch));
        {
            let (listener, claim) =
                take_session(&config, &socket, "corpse", SOON).expect("the first host");
            drop(listener);
            drop(claim);
        }
        assert!(
            socket.exists(),
            "the corpse socket is what this test is about"
        );
        assert!(
            UnixStream::connect(&socket).is_err(),
            "nothing should be listening on a corpse"
        );

        let (_listener, _claim) = take_session(&config, &socket, "corpse", SOON)
            .expect("a socket left by a dead host blocked a fresh one");
    }

    #[test]
    fn a_session_held_by_something_that_never_answers_is_left_alone() {
        // The deliberate cost of refusing rather than taking over: a host that
        // holds its session and stops answering makes that session unstartable
        // until somebody looks. Loudly, and naming the process — because the
        // alternative, taking the session anyway, is killing terminals to fix a
        // terminal that might still be fine.
        let _guard = crate::testsync::forks_and_locks();
        let scratch = scratch("silent");
        let (config, socket) = (config_in(&scratch), socket_in(&scratch));
        let held = claim_host(&config, "silent").expect("hold the session");
        std::fs::write(&socket, b"whatever was here before").expect("something at the path");

        let (why, code) = take_session(&config, &socket, "silent", SOON)
            .expect_err("a second host started over a held session");
        assert_eq!(code, 1, "{why}");
        // The phrase, not the number: this test's own temp path carries the
        // process id too, so a looser assertion passed a version of the code
        // that named nothing at all.
        assert!(
            why.contains(&format!("process {}", std::process::id())),
            "a session that will not start must name what is holding it: {why}"
        );
        assert!(
            socket.exists(),
            "the second host removed a file that was not its to remove"
        );
        // A window asks the same thing before it brings a session back alone.
        assert!(session_is_held(&config, "silent"));
        drop(held);
        assert!(!session_is_held(&config, "silent"));
        assert!(!session_is_held(&config, "never-started"));
    }

    /// Read one line from a client, or say what arrived instead.
    fn one_line(client: &mut UnixStream, within: Duration) -> Option<String> {
        client.set_read_timeout(Some(within)).unwrap();
        let mut buf = [0u8; 4096];
        match client.read(&mut buf) {
            Ok(0) | Err(_) => None,
            Ok(read) => Some(String::from_utf8_lossy(&buf[..read]).into_owned()),
        }
    }

    /// A control connection of this test's own, registered to be told things.
    fn watching(host: &Arc<Host>) -> UnixStream {
        let (client, server) = UnixStream::pair().expect("pair");
        let conn = Arc::new(Conn::new(
            host.next_conn.fetch_add(1, Ordering::SeqCst),
            server,
            None,
        ));
        host.watch(&conn);
        client
    }

    #[test]
    fn a_connection_that_asked_is_told_when_a_pane_changes_what_it_runs() {
        // The relocation's other half. Until this existed the window ran its
        // own 800ms walk of /proc for every pane it was drawing, against panes
        // it no longer owns, duplicating the host's answer to the same
        // question.
        let (host, pane) = host_with_cat_pane();
        let mut window = watching(&host);

        // Prime it as an agent, so the tick has a real change to report: this
        // pane's program is `cat`, which reads as the shell it stands in for.
        *host.panes.lock().expect("panes")[&pane]
            .mode
            .lock()
            .expect("mode") = Some(WireMode::Claude);

        assert!(
            within(Duration::from_secs(5), || {
                host.watch_once();
                host.list_panes()[0].mode == Some(WireMode::Shell)
            }),
            "the watcher never saw the pane for what it is"
        );

        let line = one_line(&mut window, Duration::from_secs(5))
            .expect("a window that asked to be told was told nothing");
        let push: Push = serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("unreadable push {line:?}: {e}"));
        assert_eq!(
            push,
            Push::Mode {
                pane,
                mode: WireMode::Shell
            }
        );

        // And on the tick after, when nothing has changed, nothing is said. A
        // push per tick would be the polling it replaces, moved one process
        // over.
        host.watch_once();
        assert_eq!(
            one_line(&mut window, Duration::from_millis(200)),
            None,
            "the watcher pushed a change that did not happen"
        );
    }

    #[test]
    fn a_pane_that_changed_what_it_runs_is_read_without_waiting_for_the_checkpoint() {
        // What a pane is running changing is what makes its directory and its
        // resume recipe worth reading again — and something asks for them long
        // before the checkpoint comes round.
        //
        // A window planning an attach reads `list-panes` before anything it
        // does rings this host's clock, and binds a leaf whose pane is gone to
        // a live pane running exactly its resume line. On the checkpoint alone
        // that line is up to five minutes stale on a host nobody is watching,
        // so a pane whose agent had just started would read as no agent, and
        // the leaf would start `claude --resume <id>` in a second terminal.
        let (host, pane) = host_with_cat_pane();
        assert_eq!(host.list_panes()[0].cwd, None, "nothing has been read yet");

        // Prime it as an agent so the next tick is a change rather than a
        // repeat: this pane's own program is `cat`, which reads as the shell it
        // stands in for.
        *host.panes.lock().expect("panes")[&pane]
            .mode
            .lock()
            .expect("mode") = Some(WireMode::Claude);

        assert!(
            within(Duration::from_secs(5), || {
                host.watch_once();
                host.list_panes()[0].mode == Some(WireMode::Shell)
            }),
            "the watcher never saw the pane change"
        );

        let read = host.list_panes()[0]
            .cwd
            .clone()
            .expect("a pane that changed what it runs was never read");
        assert_eq!(
            std::fs::canonicalize(&read).expect("the reported directory exists"),
            std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap(),
            "the watcher recorded a directory the pane is not in"
        );
    }

    #[test]
    fn a_connection_that_never_asked_is_never_pushed_to() {
        // What makes this additive rather than a break: a client written before
        // pushes existed reads one line per verb it sent, and a line it did not
        // ask for is an error to it.
        let (host, pane) = host_with_cat_pane();
        let (mut quiet, server) = UnixStream::pair().expect("pair");
        let older = Arc::new(Conn::new(
            host.next_conn.fetch_add(1, Ordering::SeqCst),
            server,
            None,
        ));
        // Everything such a client does say, said: a hello and a question. It
        // is saying hello that must not sign it up for anything, which is the
        // easy mistake and the one that would break every client at once.
        for line in [
            r#"{"verb":"hello","proto":1,"kind":"window"}"#,
            r#"{"verb":"list-panes"}"#,
        ] {
            handle_control_line(&host, line, Some(&older));
        }
        let mut window = watching(&host);

        host.broadcast(&Push::Mode {
            pane,
            mode: WireMode::Codex,
        });

        assert!(
            one_line(&mut window, Duration::from_secs(5)).is_some(),
            "the connection that asked was told nothing"
        );
        assert_eq!(
            one_line(&mut quiet, Duration::from_millis(200)),
            None,
            "a connection that never asked to watch was pushed to anyway"
        );
    }

    #[test]
    fn a_connection_that_has_gone_stops_being_pushed_to() {
        // A subscription that outlived its socket would be a failed write on
        // every tick for the life of the host.
        let (host, pane) = host_with_cat_pane();
        // Held from the socket's making to its dropping: a test forking in
        // between hands its child a copy of the client's end, the drop then
        // closes nothing, and the pushes below succeed. That is a fork in
        // flight, not a dead connection kept on the list.
        let _no_fork_in_flight = crate::testsync::forks_and_locks();
        let window = watching(&host);
        assert_eq!(host.watchers.lock().expect("watchers").len(), 1);

        drop(window);
        // The first push after it went is what discovers it, once it has
        // really gone. The guard above keeps out the tests that take it; a
        // child of one that does not (the engstate tests' `git`) holds its copy
        // of the client's end until it execs, and beside those tests this
        // failed 2 runs in 100 and never alone (#732). So the pushes go on
        // until the close lands, and a dead connection kept on the list still
        // fails, two seconds later.
        let gone = crate::testsync::soon(|| {
            host.broadcast(&Push::Mode {
                pane,
                mode: WireMode::Shell,
            });
            host.watchers.lock().expect("watchers").is_empty()
        });
        assert!(gone, "a dead connection is still on the list");
    }

    #[test]
    fn leaving_a_full_screen_program_hands_over_the_history_it_was_hiding() {
        // A snapshot reads the grid that is active, so a client attaching to a
        // pane running vim is sent the alternate screen and nothing behind it.
        // Its scrollback starts empty and live output will never fill it, since
        // that history was written before it arrived.
        let (host, pane) = host_with_cat_pane();
        host.write_to(
            pane,
            b"history written before anyone was watching\n".to_vec(),
        );
        assert!(within(Duration::from_secs(5), || {
            host.row_text(pane, 0).as_deref() == Some("history written before anyone was watching")
        }));

        // Into the alternate screen, the way a full-screen program goes. The
        // newline matters: the line discipline holds a line until one arrives,
        // so without it the escape sits in the kernel's buffer and `cat` never
        // writes it back for the emulator to read.
        host.write_to(pane, b"\x1b[?1049h\n".to_vec());
        assert!(
            within(Duration::from_secs(5), || on_alt(&host, pane)),
            "the pane never entered the alternate screen"
        );

        let (mut client, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, server).is_ok());
        let arrived = drain(&mut client, Duration::from_millis(400));
        assert!(
            !arrived.contains("history written before anyone was watching"),
            "this test proves nothing unless the client really did miss it: {arrived:?}"
        );

        // The watcher has to have seen it up, to notice it come down.
        host.watch_once();

        host.write_to(pane, b"\x1b[?1049l\n".to_vec());
        assert!(
            within(Duration::from_secs(5), || !on_alt(&host, pane)),
            "the pane never left the alternate screen"
        );
        host.watch_once();

        let healed = drain(&mut client, Duration::from_secs(2));
        assert!(
            healed.contains("history written before anyone was watching"),
            "the client was left with an empty scrollback behind the screen it \
             had been watching: {healed:?}"
        );
    }

    fn on_alt(host: &Arc<Host>, pane: PaneId) -> bool {
        host.panes.lock().expect("panes")[&pane]
            .term
            .lock()
            .mode()
            .contains(TermMode::ALT_SCREEN)
    }

    /// Everything a client can be given inside `patience`.
    fn drain(client: &mut UnixStream, patience: Duration) -> String {
        client.set_read_timeout(Some(patience)).unwrap();
        let mut seen = Vec::new();
        let mut buf = [0u8; 8192];
        let deadline = Instant::now() + patience;
        while Instant::now() < deadline {
            match client.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(read) => seen.extend_from_slice(&buf[..read]),
            }
        }
        String::from_utf8_lossy(&seen).into_owned()
    }

    /// Wait for a client's stream to end, and say what it saw first.
    fn read_to_hangup(client: &mut UnixStream, patience: Duration) -> Option<String> {
        // Short timeout, long deadline. A quiet stretch is what waiting looks
        // like — the program has to be signalled, notice, and exit — so a read
        // that times out means keep waiting, and only an end or a real error
        // stops this.
        client
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut seen = Vec::new();
        let mut buf = [0u8; 8192];
        let deadline = Instant::now() + patience;
        while Instant::now() < deadline {
            match client.read(&mut buf) {
                // The stream ended, which is the thing being waited for.
                Ok(0) => return Some(String::from_utf8_lossy(&seen).into_owned()),
                Ok(read) => seen.extend_from_slice(&buf[..read]),
                // Waiting, not failing. A read times out because nothing has
                // happened yet, and it is interrupted because a signal arrived
                // — this test sends one, and the child's death sends another —
                // and neither says anything about the stream. A reader that
                // treated `Interrupted` as an ending would report a hangup that
                // never happened, which under the client's rule means asking
                // the host and being told the pane is fine: a live pane read as
                // a steal.
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => break,
            }
        }
        None
    }

    #[test]
    fn a_pane_whose_child_exits_hangs_up_the_stream_watching_it() {
        // #338. The host recorded the exit and kept it: the socket stayed open,
        // `attached` stayed true, and a window went on drawing a terminal whose
        // shell had gone, with no way to find out. Before panes moved out of the
        // window this arrived locally, as the pseudoterminal's own hangup.
        let (host, pane) = host_with_cat_pane();
        let (mut window, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, server).is_ok());
        host.write_to(pane, b"the last thing it said\n".to_vec());
        assert!(within(Duration::from_secs(5), || {
            host.row_text(pane, 0).as_deref() == Some("the last thing it said")
        }));

        // The program ends the ordinary way, of its own accord.
        let pid = host.list_panes()[0].shell_pid;
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);

        let final_screen = read_to_hangup(&mut window, Duration::from_secs(10))
            .expect("the stream to a terminal whose program has gone never ended");
        assert!(
            final_screen.contains("the last thing it said"),
            "the window lost the pane's last screen on the way out: {final_screen:?}"
        );

        // And the order the client depends on: by the time it can see the
        // hangup, the host already says the pane ended. A window reads a closed
        // stream as a steal unless the host says otherwise, so a hangup that
        // arrived first would make a dead pane look like a stolen one.
        assert!(
            host.list_panes()[0].ended,
            "the stream closed before the host would admit the pane had ended"
        );
    }

    #[test]
    fn attaching_to_a_pane_whose_child_has_gone_shows_it_and_then_ends() {
        // The same rule through the other door. A pane can end while nobody is
        // watching, and a client arriving afterwards would otherwise hold a
        // stream that never closes — the same dead terminal, drawn just as
        // convincingly, reached by a different route.
        let (host, pane) = host_with_cat_pane();
        host.write_to(pane, b"what it was doing when it stopped\n".to_vec());
        assert!(within(Duration::from_secs(5), || {
            host.row_text(pane, 0).as_deref() == Some("what it was doing when it stopped")
        }));
        let pid = host.list_panes()[0].shell_pid;
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
        assert!(
            within(Duration::from_secs(5), || host.list_panes()[0].ended),
            "the pane never registered that its child had gone"
        );

        let (mut latecomer, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, server).is_ok());

        let final_screen = read_to_hangup(&mut latecomer, Duration::from_secs(10))
            .expect("a client attaching to a pane whose child has gone was left holding it");
        assert!(
            final_screen.contains("what it was doing when it stopped"),
            "the latecomer was hung up on before it was shown anything: {final_screen:?}"
        );
    }

    /// A layout with everything awkward in it: a split, a leaf this host runs,
    /// a leaf it does not, and three fields no version of this build has ever
    /// heard of.
    const A_REAL_ENOUGH_LAYOUT: &str = r#"
active = 0
panes = 99
a_field_from_a_later_build = "kept"

[[tabs]]
name = "one"
another_later_field = true

[tabs.node.Leaf]
pane_id = 1
cwd = "/where-it-was-an-hour-ago"
a_leaf_field_from_a_later_build = "kept"

[[tabs]]

[tabs.node.Split]
dir = "H"
ratio = 0.5

[tabs.node.Split.a.Leaf]
pane_id = 2

[tabs.node.Split.b.Leaf]
cwd = "/somebody-elses-terminal"
"#;

    fn live_panes() -> std::collections::BTreeMap<u64, PaneRuntime> {
        std::collections::BTreeMap::from([
            (
                1,
                PaneRuntime {
                    cwd: Some("/where-it-is-now".into()),
                    resume: Some("claude --resume 4a1c".into()),
                },
            ),
            (
                2,
                PaneRuntime {
                    cwd: Some("/the-other-one".into()),
                    resume: None,
                },
            ),
        ])
    }

    /// A state file of this test's own, with `n` tabs of one pane each.
    fn a_saved_session(path: &std::path::Path, tabs: usize) {
        let mut body = String::from("active = 0\n");
        for tab in 0..tabs {
            body.push_str(&format!(
                "\n[[tabs]]\nname = \"tab{tab}\"\n\n[tabs.node.Leaf]\ncwd = \"/somewhere\"\n"
            ));
        }
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("dir");
        std::fs::write(path, body).expect("write a session");
    }

    #[test]
    fn only_the_first_leaf_naming_a_terminal_is_told_what_it_is_running() {
        // The client strips a repeated resume line before it sends the tree
        // (`dedupe_resumes`), so that two panes cannot come back onto one
        // conversation. Writing the reading into every leaf that names the pane
        // id undoes that on every checkpoint — which is how a duplicate in a
        // real session file survived restart after restart on 2026-09-15, both
        // of its leaves carrying `claude --resume b040fc0f…` and neither able
        // to draw.
        let layout: toml::Value = r#"
active = 0

[[tabs]]
name = "the tab that has it"

[tabs.node.Leaf]
pane_id = 1
cwd = "/stale"

[[tabs]]
name = "the duplicate"

[tabs.node.Leaf]
pane_id = 1
cwd = "/stale"
resume = "claude"
"#
        .parse()
        .expect("a layout");
        let merged = merge_capture_into_layout(&layout, &live_panes());

        let first = &merged["tabs"][0]["node"]["Leaf"];
        assert_eq!(first["cwd"].as_str(), Some("/where-it-is-now"));
        assert_eq!(first["resume"].as_str(), Some("claude --resume 4a1c"));

        let second = &merged["tabs"][1]["node"]["Leaf"];
        assert_eq!(
            second["resume"].as_str(),
            Some("claude"),
            "the duplicate keeps what the client sent for it"
        );
        assert_eq!(
            second["cwd"].as_str(),
            Some("/stale"),
            "and is not described as the terminal it does not have"
        );
    }

    /// Issue 1697: the host looks at the file on a clock, and finds its
    /// predecessor's there until a window saves.
    #[test]
    fn a_checkpoint_writes_no_reading_into_another_hosts_layout() {
        let layout: toml::Value = A_REAL_ENOUGH_LAYOUT.parse().expect("a layout");
        let ours = |run: Option<&str>| {
            let mut layout = layout.clone();
            let table = layout.as_table_mut().expect("a table");
            run.map(|run| table.insert(RUN_KEY.into(), toml::Value::String(run.into())));
            takes_readings(&layout, Some("this-run"))
        };
        assert!(ours(Some("this-run")));
        assert!(!ours(Some("the-run-before")));
        assert!(!ours(None), "an older build's file says nothing either");
    }

    #[test]
    fn a_save_keeps_every_field_this_build_has_never_heard_of() {
        // The opaque envelope, which is the whole reason the host walks TOML
        // rather than parsing the layout into a type of its own. A window one
        // version newer writes fields this host does not know; parsing would
        // drop every one of them on the way back out, and it would surface much
        // later as somebody's settings quietly reverting.
        let layout: toml::Value = A_REAL_ENOUGH_LAYOUT.parse().expect("a layout");
        let merged = merge_capture_into_layout(&layout, &live_panes());

        assert_eq!(merged["a_field_from_a_later_build"].as_str(), Some("kept"));
        assert_eq!(
            merged["tabs"][0]["another_later_field"].as_bool(),
            Some(true)
        );
        let leaf = &merged["tabs"][0]["node"]["Leaf"];
        assert_eq!(
            leaf["a_leaf_field_from_a_later_build"].as_str(),
            Some("kept")
        );

        // And the two things the host alone can know are filled in.
        assert_eq!(leaf["cwd"].as_str(), Some("/where-it-is-now"));
        assert_eq!(leaf["resume"].as_str(), Some("claude --resume 4a1c"));
        assert_eq!(
            merged["tabs"][1]["node"]["Split"]["a"]["Leaf"]["cwd"].as_str(),
            Some("/the-other-one"),
            "a leaf inside a split was not reached"
        );

        // A leaf with no pane id is a terminal this host is not running — a
        // legacy file, or a window that owns its own — and is left alone.
        assert_eq!(
            merged["tabs"][1]["node"]["Split"]["b"]["Leaf"]["cwd"].as_str(),
            Some("/somebody-elses-terminal"),
            "the host edited a pane it does not run"
        );
    }

    #[test]
    fn the_tree_is_counted_rather_than_believed() {
        // `panes = 99` sits at the top of that layout, and the tree holds
        // three. The number that feeds the shrink guard has to be the walk.
        let layout: toml::Value = A_REAL_ENOUGH_LAYOUT.parse().expect("a layout");
        assert_eq!(count_layout(&layout), (3, 2));
    }

    #[test]
    fn a_save_that_would_lose_most_of_a_session_is_refused_and_the_file_stands() {
        let scratch = scratch("shrink");
        let path = state_file_in(&scratch);
        a_saved_session(&path, 6);
        let before = std::fs::read_to_string(&path).expect("read back");

        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());

        // One pane offered over six on disk, and the envelope claims otherwise.
        let outcome = host.save(
            LAYOUT_SCHEMA,
            "panes = 6\n\n[[tabs]]\n\n[tabs.node.Leaf]\ncwd = \"/x\"\n",
            false,
        );
        match outcome {
            Outcome::Ok(Persisted::RefusedShrink {
                had_leaves,
                offered_leaves,
                ..
            }) => {
                assert_eq!((had_leaves, offered_leaves), (6, 1));
            }
            other => panic!("a session that lost five of six panes was written: {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&path).expect("read back"),
            before,
            "the file changed under a refused save"
        );

        // And a shrink somebody asked for goes through.
        let outcome = host.save(
            LAYOUT_SCHEMA,
            "panes = 6\n\n[[tabs]]\n\n[tabs.node.Leaf]\ncwd = \"/x\"\n",
            true,
        );
        assert!(
            matches!(outcome, Outcome::Ok(Persisted::Written { leaves: 1, .. })),
            "a deliberate close was refused: {outcome:?}"
        );
    }

    #[test]
    fn a_refused_shrink_does_not_poison_later_checkpoints() {
        let scratch = scratch("shrink-poison");
        let path = state_file_in(&scratch);
        a_saved_session(&path, 6);

        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());

        let refused = host.save(
            LAYOUT_SCHEMA,
            "panes = 1\n\n[[tabs]]\n\n[tabs.node.Leaf]\ncwd = \"/x\"\n",
            false,
        );
        assert!(
            matches!(
                refused,
                Outcome::Ok(Persisted::RefusedShrink {
                    had_leaves: 6,
                    offered_leaves: 1,
                    ..
                })
            ),
            "expected RefusedShrink, got {refused:?}"
        );

        // Subsequent periodic checkpoint / shutdown persist must still write
        // the six-pane layout rather than hitting RefusedShrink forever.
        let checkpoint = host.persist_now(false);
        assert!(
            matches!(
                checkpoint,
                Outcome::Ok(Persisted::Written { leaves: 6, .. })
            ),
            "checkpoint after a refused shrink failed: {checkpoint:?}"
        );
    }

    #[test]
    fn the_count_the_file_carries_is_the_one_the_host_walked() {
        // `instance::scan_sessions` reads that integer without parsing the
        // tree, so it decides which session a cold launch reopens. A client
        // claim written straight through would rank sessions by a number
        // nobody checked.
        let scratch = scratch("recount");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());

        assert!(host
            .save(LAYOUT_SCHEMA, A_REAL_ENOUGH_LAYOUT, false)
            .is_ok());
        let written: toml::Value = std::fs::read_to_string(&path)
            .expect("read back")
            .parse()
            .expect("valid TOML");
        assert_eq!(
            written["panes"].as_integer(),
            Some(3),
            "the file kept the claim of 99 the client sent"
        );
    }

    #[test]
    fn a_layout_in_a_shape_this_build_does_not_know_is_written_through_untouched() {
        // Refusing would lose the whole save; writing it through loses only the
        // freshness of two fields, and the reply says which happened.
        let scratch = scratch("schema");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());

        let outcome = host.save(LAYOUT_SCHEMA + 98, A_REAL_ENOUGH_LAYOUT, false);
        assert!(
            matches!(
                outcome,
                Outcome::Ok(Persisted::Written { merged: false, .. })
            ),
            "a shape this build cannot walk was silently treated as one it can: {outcome:?}"
        );
        let written = std::fs::read_to_string(&path).expect("read back");
        assert!(
            written.contains("/where-it-was-an-hour-ago"),
            "an unreadable shape was edited anyway: {written}"
        );
    }

    #[test]
    fn a_host_nobody_told_where_to_write_writes_nowhere() {
        // Every other test in this file makes a host and never mentions a file.
        // If a checkpoint worked a path out for itself, they would all be
        // writing over somebody's real session.
        let host = Host::with_shell("test", None);
        assert!(matches!(host.persist_now(false), Outcome::Err(_)));
        host.checkpoint_once();
    }

    #[test]
    fn the_checkpoint_writes_with_nobody_watching() {
        // The point of the host holding the pen: a session with no window still
        // records where its panes are, so a crash loses recency and never the
        // layout.
        let scratch = scratch("checkpoint");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", Some("/bin/cat".into()));
        host.persist_to(path.clone());
        let info = spawn_guarded(&host);

        // A layout naming that pane, saved with a directory that is already
        // wrong.
        let body = format!(
            "active = 0\n\n[[tabs]]\n\n[tabs.node.Leaf]\npane_id = {}\ncwd = \"/nowhere-in-particular\"\n",
            info.pane
        );
        assert!(host.save(LAYOUT_SCHEMA, &body, false).is_ok());

        assert!(
            within(Duration::from_secs(5), || {
                host.checkpoint_once();
                std::fs::read_to_string(&path)
                    .map(|written| !written.contains("/nowhere-in-particular"))
                    .unwrap_or(false)
            }),
            "the checkpoint never replaced the saved directory with a reading: {:?}",
            std::fs::read_to_string(&path)
        );
        let written = std::fs::read_to_string(&path).expect("read back");
        let here = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        assert!(
            written.contains(here.to_str().expect("a path")),
            "the checkpoint wrote a directory the pane is not in: {written}"
        );
    }

    #[test]
    fn a_write_this_host_did_not_make_is_carried_on_from_rather_than_undone() {
        // The session file is a plain document in a directory a person can open,
        // and the documented recovery for a bad save is to copy a backup over
        // it. A host that seeded a copy at boot and never looked again undoes
        // that on its next checkpoint — silently, within thirty seconds, so the
        // person concludes the backup was no good.
        let scratch = scratch("foreign");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());
        assert!(host
            .save(
                LAYOUT_SCHEMA,
                "active = 0\n\n[[tabs]]\nname = \"WHAT THE HOST HAD\"\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n",
                false,
            )
            .is_ok());

        // Somebody restores a backup over it.
        std::fs::write(
            &path,
            "active = 0\n\n[[tabs]]\nname = \"WHAT WAS RESTORED\"\n\n[tabs.node.Leaf]\ncwd = \"/etc\"\n\n[[tabs]]\nname = \"AND ITS SECOND TAB\"\n\n[tabs.node.Leaf]\ncwd = \"/var\"\n",
        )
        .expect("restore a backup");

        host.checkpoint_once();

        let written = std::fs::read_to_string(&path).expect("read back");
        assert!(
            written.contains("WHAT WAS RESTORED"),
            "the host wrote its own copy over what somebody had just restored: {written}"
        );
        assert!(
            written.contains("AND ITS SECOND TAB"),
            "the restored session lost the tab the host's copy never had: {written}"
        );
        assert!(
            !written.contains("WHAT THE HOST HAD"),
            "the host's boot copy survived a later write: {written}"
        );
    }

    #[test]
    fn two_things_writing_at_once_still_leave_one_good_file() {
        // Two things in this process write the session file: a client's `save`
        // on its own connection, and the checkpoint on the upkeep thread. They
        // overlapped, and one failed with a puzzling "no such file". Found by a
        // soak, at two runs in forty. The writers no longer share a temporary
        // file, so an overlap shows as `last_written` naming one write while
        // the disk holds another, which is asked after every round.
        let scratch = scratch("onewriter");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());
        assert!(host
            .save(
                LAYOUT_SCHEMA,
                "active = 0\n\n[[tabs]]\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n",
                false,
            )
            .is_ok());

        // The barrier is the test. Eight threads started in a loop do not
        // overlap by starting — the first is several writes in before the last
        // exists — and the fault this guards appeared twice in forty soak
        // runs, so a green run that happened to serialise would prove nothing
        // and look exactly like a run that proved something. Every writer now
        // waits at the door before each write, so they arrive together, every
        // time, on purpose.
        //
        // Together at the door is the strongest thing available here, and it
        // is the right one: what is being tested is a mutex, so two threads
        // genuinely inside the interval at once is the state the mutex exists
        // to prevent. Line them all up in front of it and the first to take it
        // is holding it while seven others are asking.
        const WRITERS: usize = 8;
        let gate = Arc::new(std::sync::Barrier::new(WRITERS));
        let mut writers = Vec::new();
        for n in 0..WRITERS {
            let host = host.clone();
            let gate = gate.clone();
            let path = path.clone();
            let body = format!(
                "active = 0\n\n[[tabs]]\nname = \"writer {n}\"\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n"
            );
            writers.push(std::thread::spawn(move || {
                let mut outcomes = Vec::new();
                for _ in 0..8 {
                    gate.wait();
                    outcomes.push(host.save(LAYOUT_SCHEMA, &body, true));
                    // Noted, not asserted: a panic here would leave the other
                    // writers at the door for good.
                    if gate.wait().is_leader()
                        && *host.last_written.lock().expect("last written")
                            != std::fs::read_to_string(&path).ok()
                    {
                        outcomes.push(Outcome::Err("last_written is not the disk".into()));
                    }
                    gate.wait();
                    outcomes.push(host.persist_now(true));
                }
                outcomes
            }));
        }
        let outcomes: Vec<Outcome<Persisted>> = writers
            .into_iter()
            .flat_map(|writer| writer.join().expect("a writer thread"))
            .collect();

        for outcome in &outcomes {
            assert!(
                !matches!(outcome, Outcome::Err(_)),
                "a write failed while another was in flight: {outcome:?}"
            );
        }
        // And what is on disk is one of the things somebody wrote, whole.
        let written = std::fs::read_to_string(&path).expect("read back");
        assert!(
            written.parse::<toml::Value>().is_ok(),
            "the file left behind is not readable TOML: {written}"
        );
    }

    #[test]
    fn a_host_knows_its_own_writing_when_it_sees_it() {
        // The field the rule above rests on. Without it the host cannot tell a
        // write it made from one it did not, so every checkpoint reads the file
        // back as though a stranger had touched it — which today only means a
        // misleading line in the log, and is the wrong ground for anything that
        // ever acts on the difference more strongly than this does.
        let scratch = scratch("ownwriting");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());
        assert!(host
            .save(
                LAYOUT_SCHEMA,
                "active = 0\n\n[[tabs]]\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n",
                false,
            )
            .is_ok());

        assert_eq!(
            host.last_written.lock().expect("last written").as_deref(),
            std::fs::read_to_string(&path).ok().as_deref(),
            "the host does not recognise the file it just wrote"
        );
    }

    #[test]
    fn a_client_saving_still_wins_over_what_is_on_disk() {
        // The other side of the same rule. A window is showing the live tree,
        // which is a better account of the session than any file — so `save` is
        // not a merge with whatever happens to be on disk, it replaces it.
        let scratch = scratch("livewins");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());
        std::fs::write(
            &path,
            "active = 0\n\n[[tabs]]\nname = \"STALE\"\n\n[tabs.node.Leaf]\ncwd = \"/etc\"\n",
        )
        .expect("something else writes");

        assert!(host
            .save(
                LAYOUT_SCHEMA,
                "active = 0\n\n[[tabs]]\nname = \"WHAT THE WINDOW IS SHOWING\"\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n",
                false,
            )
            .is_ok());
        let written = std::fs::read_to_string(&path).expect("read back");
        assert!(
            written.contains("WHAT THE WINDOW IS SHOWING") && !written.contains("STALE"),
            "a live window's own layout lost to a file: {written}"
        );
    }

    /// A person restores a backup while no window is open — the documented
    /// recovery for a bad save, and the moment a person would do it — and the
    /// host's idle exit then checkpoints on its way out.
    ///
    /// `checkpoint_once` looks for a foreign write before it writes, but the
    /// idle exit called `persist_now` with no look at all, so the host wrote
    /// the layout it had been holding over the restore. Found by the
    /// `verify/layout-writers` model (`NeverRevertsARestore`, path: restore →
    /// idle exit), and reproduced here on the real host.
    #[test]
    fn a_restore_made_while_nobody_is_attached_survives_the_idle_exit() {
        let scratch = scratch("restore-then-idle");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());
        assert!(host
            .save(
                LAYOUT_SCHEMA,
                "active = 0\n\n[[tabs]]\nname = \"THE BAD SAVE\"\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n",
                false,
            )
            .is_ok());

        std::fs::write(
            &path,
            "active = 0\n\n[[tabs]]\nname = \"THE RESTORED BACKUP\"\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n",
        )
        .expect("restore a backup");
        host.idle_once(Duration::ZERO);

        let after = std::fs::read_to_string(&path).expect("the session file");
        assert!(
            after.contains("THE RESTORED BACKUP") && !after.contains("THE BAD SAVE"),
            "the idle exit wrote the host's old layout over a restored backup: {after}"
        );
    }

    #[test]
    fn half_a_write_is_not_a_layout() {
        // A file caught mid-write parses as nothing, and adopting nothing would
        // throw away a session to a race with somebody's editor.
        let scratch = scratch("halfwritten");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());
        assert!(host
            .save(
                LAYOUT_SCHEMA,
                "active = 0\n\n[[tabs]]\nname = \"THE REAL ONE\"\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n",
                false,
            )
            .is_ok());

        std::fs::write(&path, "active = 0\n\n[[tabs]\nname = \"trunc").expect("a partial write");
        host.adopt_a_foreign_write();

        let (_, layout) = host
            .layout
            .lock()
            .expect("layout")
            .clone()
            .expect("a layout");
        assert!(
            toml::to_string(&layout)
                .expect("serialise")
                .contains("THE REAL ONE"),
            "the host took an unparseable file as its session"
        );
    }

    /// A cadence whose idle clock will not fire inside a test.
    ///
    /// The real budget is twelve hours and is never shortened for convenience —
    /// tests that care about the idle clock name their own, and every other
    /// test says plainly that it is not the subject.
    fn never_idles() -> Cadence {
        Cadence {
            idle_exit: Duration::from_secs(60 * 60),
            idle_check: Duration::from_secs(60 * 60),
            ..Cadence::default()
        }
    }

    #[test]
    fn the_idle_budget_that_ships_is_the_one_that_was_approved() {
        // The branch that actually runs is the default one, and a policy that
        // exists only in a test's own cadence is a policy nothing enforces.
        assert_eq!(
            Cadence::default().idle_exit,
            Duration::from_secs(12 * 60 * 60),
            "the shipped idle budget is not the twelve hours that was decided"
        );
        assert!(
            Cadence::default().idle_check < Cadence::default().idle_exit,
            "a host that looks less often than it waits can never notice"
        );
    }

    #[test]
    fn a_host_nobody_has_used_for_long_enough_checkpoints_and_stops() {
        // Nothing ended a host, and that was never a choice anybody made: an
        // empty one sat at fifteen megabytes until a reboot. Hosted by default,
        // that is one per session, forever.
        let scratch = scratch("idle");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());
        assert!(host
            .save(
                LAYOUT_SCHEMA,
                "active = 0\n\n[[tabs]]\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n",
                false,
            )
            .is_ok());
        // Taken away rather than replaced with something shorter: a shorter
        // file is a *foreign write*, which this host rightly carries on from,
        // and the test would then be measuring that rule instead of this one.
        std::fs::remove_file(&path).expect("take the file away");

        host.start_upkeep(Cadence {
            idle_exit: Duration::from_millis(50),
            idle_check: Duration::from_millis(20),
            ..never_idles()
        });

        assert!(
            within(Duration::from_secs(5), || host
                .shutdown
                .load(Ordering::SeqCst)),
            "a host nobody has touched went on running"
        );
    }

    #[test]
    fn the_idle_stop_writes_before_it_goes() {
        // What is left on disk should be fresh rather than hours stale, and
        // this is the only thing that can have written it: no clock is started,
        // the budget is nothing, and `idle_once` is called by hand. Started
        // through `start_upkeep` instead, the checkpoint's own first tick
        // writes the file and the assertion proves nothing — which is how the
        // first version of this passed with the checkpoint removed.
        let scratch = scratch("idlewrite");
        let path = state_file_in(&scratch);
        let host = Host::with_shell("test", None);
        host.persist_to(path.clone());
        assert!(host
            .save(
                LAYOUT_SCHEMA,
                "active = 0\n\n[[tabs]]\n\n[tabs.node.Leaf]\ncwd = \"/tmp\"\n",
                false,
            )
            .is_ok());
        std::fs::remove_file(&path).expect("take the file away");

        host.idle_once(Duration::ZERO);

        assert!(
            host.shutdown.load(Ordering::SeqCst),
            "a host past its budget with nobody using it did not stop"
        );
        assert!(
            std::fs::read_to_string(&path)
                .expect("the host stopped without writing anything")
                .contains("tabs"),
            "the host stopped without checkpointing first"
        );
    }

    #[test]
    fn a_host_with_a_window_attached_never_stops() {
        // The hard rule: whatever the panes are printing, an attached window is
        // proof the session is wanted.
        let (host, pane) = host_with_cat_pane();
        let (_client, server) = UnixStream::pair().expect("pair");
        assert!(host.attach(pane, server).is_ok());

        host.start_upkeep(Cadence {
            idle_exit: Duration::from_millis(20),
            idle_check: Duration::from_millis(10),
            ..never_idles()
        });
        std::thread::sleep(Duration::from_millis(400));

        assert!(
            !host.shutdown.load(Ordering::SeqCst),
            "a host stopped underneath the window watching it"
        );
    }

    #[test]
    fn a_host_whose_panes_are_still_talking_never_stops() {
        // The other half of idle: nobody is attached, but the work is going on
        // without them, which is the whole product.
        let (host, pane) = host_with_cat_pane();
        assert!(!host.attended(), "nobody is watching this one");

        host.start_upkeep(Cadence {
            idle_exit: Duration::from_millis(50),
            idle_check: Duration::from_millis(20),
            ..never_idles()
        });
        for _ in 0..20 {
            host.write_to(pane, b"still working\n".to_vec());
            std::thread::sleep(Duration::from_millis(20));
            if host.shutdown.load(Ordering::SeqCst) {
                break;
            }
        }

        assert!(
            !host.shutdown.load(Ordering::SeqCst),
            "a host stopped while its terminals were still producing output"
        );
    }

    /// Where does a keystroke wait, inside the host, under load?
    ///
    /// The echo bench says an attached keystroke costs 2-3 ms more at p99 with
    /// eight panes flooding, while the median holds — a terminal that hiccups
    /// rather than a slow one — and it has already ruled out the window drawing
    /// eight copies of somebody else's output. Two of the remaining hypotheses
    /// are host-side, and this settles the first of them: a keystroke takes the
    /// global pane table (`write_to` does), which every other reader takes too.
    ///
    /// Measured here rather than reasoned about, because the honest answer to
    /// "which of three things is it" is a number.
    ///
    /// ```text
    /// cd app && TD_PROBE_FLOOD=8 cargo test --release --bin terminal-delight \
    ///     where_a_keystroke_waits -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "latency probe — run by hand, see the doc comment"]
    fn where_a_keystroke_waits_inside_the_host() {
        let flood: usize = std::env::var("TD_PROBE_FLOOD")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(8);
        let samples: usize = std::env::var("TD_PROBE_SAMPLES")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(2000);

        // One quiet pane to type into, and `flood` panes saturating the host's
        // reader thread beside it — the bench's stress case, host side only.
        let host = Host::with_shell("probe", Some("/bin/cat".into()));
        let quiet = spawn_guarded(&host).pane;
        let flooding = Host::with_shell("probe", Some("/bin/sh".into()));
        let mut flood_panes = Vec::new();
        for _ in 0..flood {
            flood_panes.push(spawn_guarded(&flooding).pane);
        }
        // Saturating by default, because that is the stress case the gate
        // names. `TD_PROBE_REALISTIC` swaps it for a busy-but-ordinary load — a
        // couple of thousand lines a second per pane, roughly a talkative build
        // — because a saturating writer and a real workload are not the same
        // question, and the gate is written about the second one.
        let realistic = std::env::var_os("TD_PROBE_REALISTIC").is_some();
        let program: &[u8] = if realistic {
            b"while :; do seq 1 200; sleep 0.1; done\n"
        } else {
            b"yes flooding-the-terminal-with-output\n"
        };
        for pane in &flood_panes {
            flooding.write_to(*pane, program.to_vec());
        }
        // Let the flood get going before anything is timed.
        std::thread::sleep(Duration::from_millis(750));

        let mut waited = Vec::with_capacity(samples);
        let mut sent = Vec::with_capacity(samples);
        // The control, and the point of the whole probe: an interval that does
        // nothing at all, taken in the same loop under the same load. Whatever
        // shows up here is this thread waiting for a core rather than waiting
        // for anything in this program, and it has to be subtracted by eye from
        // everything else before any of it means work.
        let mut nothing = Vec::with_capacity(samples);
        for _ in 0..samples {
            let idle_start = Instant::now();
            let idle_end = Instant::now();
            nothing.push(idle_end.duration_since(idle_start).as_micros() as u64);

            let before = Instant::now();
            let panes = host.panes.lock().expect("panes");
            let held = Instant::now();
            let pane = panes.get(&quiet).expect("the quiet pane");
            pane.input.send(Msg::Input(b"x".to_vec().into()));
            drop(panes);
            waited.push(held.duration_since(before).as_micros() as u64);
            sent.push(held.elapsed().as_micros() as u64);
            std::thread::sleep(Duration::from_micros(200));
        }

        waited.sort_unstable();
        sent.sort_unstable();
        nothing.sort_unstable();
        let at = |v: &[u64], q: f64| v[((v.len() as f64 * q) as usize).min(v.len() - 1)];
        println!(
            "{{\"probe\":\"keystroke\",\"flood\":{flood},\"realistic\":{realistic},\
             \"samples\":{samples},\
             \"lock_p50_us\":{},\"lock_p99_us\":{},\"lock_max_us\":{},\
             \"send_p50_us\":{},\"send_p99_us\":{},\"send_max_us\":{},\
             \"nothing_p50_us\":{},\"nothing_p99_us\":{},\"nothing_max_us\":{}}}",
            at(&waited, 0.50),
            at(&waited, 0.99),
            waited[waited.len() - 1],
            at(&sent, 0.50),
            at(&sent, 0.99),
            sent[sent.len() - 1],
            at(&nothing, 0.50),
            at(&nothing, 0.99),
            nothing[nothing.len() - 1],
        );

        for pane in flood_panes {
            let _ = flooding.close_pane(pane);
        }
    }

    #[test]
    fn the_upkeep_does_not_keep_a_dropped_host_alive() {
        // Every test here makes a host and drops it. Two threads holding a
        // strong reference would leave a pair behind per host for the life of
        // the suite, which shows up as a suite that gets slower and never as a
        // failure.
        let host = Host::with_shell("test", None);
        host.start_upkeep(Cadence::default());
        let ghost = Arc::downgrade(&host);
        drop(host);
        assert!(
            within(Duration::from_secs(5), || ghost.upgrade().is_none()),
            "the upkeep threads outlived the host they serve"
        );
    }
}
