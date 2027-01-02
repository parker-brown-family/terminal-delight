//! The window's side of the conversation with a session host.
//!
//! Everything here runs in the GUI process and knows nothing about gpui: a
//! connection, some verbs, and the two ways a window ends up talking to a host
//! — finding one already running, or starting one. That split matters more than
//! it looks. A window that can only start a host cannot survive its own death;
//! a window that can only find one cannot be the first to open.
//!
//! **Requests are synchronous and replies are matched by place.** The host
//! answers every line on the control connection with one line, in order, so
//! a call writes a line, steps over the answers still owed to earlier
//! requests (a resize nobody waited on, a call that timed out), and reads the
//! next one as its own. That is deliberately dull: a reader
//! thread and a router buy nothing while the host has no unsolicited messages
//! to send, and would have to be unpicked when it does.
//!
//! **Every function that touches the filesystem has an injectable twin.** The
//! ambient one reads the runtime directory; the `_at` one is told a path. That
//! is the same discipline `instance.rs` follows, and for the same reason: a
//! test that had to set `XDG_RUNTIME_DIR` would be setting it for every other
//! test in the process, which is how a suite acquires failures nobody can
//! reproduce.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::hostproto::{
    host_socket_path, stream_greeting, ClientKind, ClosedPane, Outcome, PaneGeom, PaneId, PaneInfo,
    Persisted, Push, Reply, Request, PROTO_VERSION,
};

/// How long any single control exchange may take before the window gives up on
/// it. Long enough for a host under load, short enough that a wedged one costs
/// a visible stall rather than a hung window.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a probe waits on a socket that exists. Short: this runs once per
/// candidate session at launch, and the answer comes off a local socket in
/// microseconds when it comes at all.
pub const PROBE_BUDGET: Duration = Duration::from_millis(250);

/// How long to wait for a host we just started to answer its first hello.
pub const SPAWN_BUDGET: Duration = Duration::from_secs(10);

/// Whether asking for a terminal produced one.
///
/// Not a bare bool at the call site: the two cases call for different things,
/// and a `false` read at a distance looks like failure, which this is the
/// opposite of. `Already` means the session was doing what you asked for
/// before you asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    Freshly,
    Already,
}

/// What a probe found.
///
/// Four states, and the distinctions are the point. A socket that exists but
/// will not answer is not the same thing as no host at all: the first is a
/// machine in a state somebody should look at, the second is an ordinary cold
/// start, and collapsing them starts a second host beside a sick one. Nor is
/// either the same as a host that answers and refuses, which is healthy, is
/// holding somebody's terminals, and is the only one of the three a launch may
/// act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostProbe {
    Live {
        proto: u32,
        session: String,
        panes: usize,
        /// Whether a window currently holds any of this host's panes. A host
        /// with panes and nobody watching them is exactly what a relaunch
        /// should adopt.
        attended: bool,
        /// The host process's own pid, so a caller can tell whether this is the
        /// host that forked the terminal it is sitting in. `0` from a host
        /// built before the field existed — not a pid, so it matches nothing.
        host: u32,
    },
    NoSocket,
    Unresponsive,
    /// The socket answered and refused us: it is a host from a build whose
    /// protocol this one does not speak.
    ///
    /// Its own number is deliberately not carried. The refusal names both
    /// versions in prose for a person reading a log, but nothing in the reply
    /// is a field, and inventing one here would put a number in the record
    /// that nobody measured. What this state says is exactly what was
    /// observed: a healthy host, and no common language.
    ///
    /// Kept apart from `Unresponsive` because they call for opposite things. A
    /// host that will not answer is a machine somebody should look at, and is
    /// left alone. A host that answers and refuses is a decision: the approved
    /// one is that it checkpoints and stands down so the newer build can start
    /// from the file it leaves.
    Skewed,
}

impl HostProbe {
    pub fn is_live(&self) -> bool {
        matches!(self, HostProbe::Live { .. })
    }

    /// A host whose panes no window is holding — the kill-and-relaunch case,
    /// and the only one a launch adopts without being told to.
    pub fn is_free(&self) -> bool {
        matches!(
            self,
            HostProbe::Live {
                attended: false,
                ..
            }
        )
    }

    /// Nothing is there — the only state in which it is safe to start a host.
    ///
    /// Not the negation of [`is_live`]: a host that will not answer is neither
    /// live nor absent, and starting a second one over its socket would leave
    /// its terminals running where nothing can reach them.
    pub fn is_absent(&self) -> bool {
        matches!(self, HostProbe::NoSocket)
    }

    /// A live host this build cannot talk to.
    pub fn is_skewed(&self) -> bool {
        matches!(self, HostProbe::Skewed)
    }
}

/// Ask a session's host who it is, without becoming its window.
///
/// Announces itself as a tool, which the host records and acts on in no way —
/// what keeps this harmless is that it opens no pane stream, and a stream is
/// the only thing that takes a pane from whoever is drawing it. Worth saying
/// because every launch probes every candidate host.
pub fn probe_host(key: &str) -> HostProbe {
    probe_at(&host_socket_path(key), PROBE_BUDGET)
}

pub fn probe_at(path: &Path, budget: Duration) -> HostProbe {
    let Ok(stream) = UnixStream::connect(path) else {
        // Either there is no socket, or there is a file nothing is listening
        // on — a host that died without tidying up. Neither is a live host,
        // and both are ordinary.
        return HostProbe::NoSocket;
    };
    let _ = stream.set_read_timeout(Some(budget));
    let _ = stream.set_write_timeout(Some(budget));
    let Ok(mut conn) = Conn::over(stream, budget) else {
        return HostProbe::Unresponsive;
    };
    match conn.hello(ClientKind::Tool) {
        Ok(Reply::Hello {
            proto,
            session,
            panes,
            attended,
            host,
            marks: _,
        }) => HostProbe::Live {
            proto,
            session,
            panes,
            attended,
            host,
        },
        // It answered, and what it said was that it cannot speak to us. That
        // is a healthy host on the wrong side of a protocol change, which is a
        // different fact from a host that will not answer at all — and the
        // only one of the two anybody may act on.
        Err(err) if err.to_string().contains(crate::hostproto::VERSION_REFUSAL) => {
            HostProbe::Skewed
        }
        // It answered something, or nothing, but not a greeting. A host in that
        // state is a fact worth carrying, not an absence.
        _ => HostProbe::Unresponsive,
    }
}

/// Every session with a socket on this machine. Candidates to probe, not facts.
pub fn sockets_present() -> Vec<String> {
    match host_socket_path("x").parent() {
        Some(dir) => sockets_present_in(dir),
        None => vec![],
    }
}

pub fn sockets_present_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut out: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?;
            name.strip_prefix("session-")?
                .strip_suffix(".sock")
                .map(str::to_string)
        })
        .collect();
    out.sort();
    out
}

/// How long a host we cannot speak to is given to write its file and go.
///
/// Generous, because what it is doing in that time is a checkpoint: reading
/// every pane's working directory out of `/proc` and writing the session file.
/// The alternative to waiting is starting a second host over a socket the
/// first still holds, which is the failure this whole path exists to avoid.
pub const STAND_DOWN_BUDGET: Duration = Duration::from_secs(5);

/// A session's pane table, asked as a tool rather than as its window.
///
/// Announces `ClientKind::Tool`, opens no pane stream, and so takes nothing
/// from whoever is drawing them — the same harmlessness [`probe_host`] relies
/// on. It exists for the one question a process inside a pane needs answered
/// about itself: which of these panes am I in? The shell pid it matches on is
/// on its own parent chain, so the answer is derived rather than declared.
///
/// An empty vector for a host that is absent, unreachable, or speaking a
/// protocol this build cannot: none of those is "you are in no pane", and the
/// caller keeps the two apart by having already located the host.
pub fn panes_of(key: &str) -> Vec<PaneInfo> {
    let Ok(stream) = UnixStream::connect(host_socket_path(key)) else {
        return vec![];
    };
    let Ok(mut conn) = Conn::over(stream, PROBE_BUDGET) else {
        return vec![];
    };
    if conn.hello(ClientKind::Tool).is_err() {
        return vec![];
    }
    if conn.send(&Request::ListPanes).is_err() {
        return vec![];
    }
    conn.expect(|reply| match reply {
        Reply::Panes { panes } => Ok(panes),
        other => Err(other),
    })
    .unwrap_or_default()
}

/// Ask a host this build cannot speak to to checkpoint and stand down, and
/// wait until it has gone.
///
/// The approved path through a protocol break, and the only one: the old host
/// writes what it holds, exits, and the new build starts from the file it
/// left. That degrades a version bump to exactly what a window used to do —
/// the terminals end with the process — once, deliberately, instead of the
/// alternative that shipped, which was a second window rising beside a live
/// host with both of them writing one session file.
///
/// The hello is expected to be refused. Being refused for a version is what
/// earns this connection the right to ask for this one thing and nothing else.
pub fn stand_down_at(path: &Path, budget: Duration) -> std::io::Result<()> {
    let stream = UnixStream::connect(path)?;
    let mut conn = Conn::over(stream, budget)?;
    // Refused, and the refusal is read here rather than left in the stream —
    // an unread error line would be taken for the answer to the next thing
    // asked, which is the only thing this connection has to ask.
    let _ = conn.hello(ClientKind::Window);
    ask_to_stop(conn, path, budget)
}

/// Ask the host on `conn` to save and exit, and wait until it is gone.
///
/// It answers when its session is on disk, which on a busy disk can take longer
/// than `budget`. A late answer is still a host on its way out, so that wait is
/// followed by the one for its socket rather than ending the call, and only a
/// host that is there after both is an error.
fn ask_to_stop(mut conn: Conn, path: &Path, budget: Duration) -> std::io::Result<()> {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    conn.send(&Request::Shutdown)?;
    match conn.expect(|reply| match reply {
        Reply::ShuttingDown => Ok(()),
        other => Err(other),
    }) {
        Err(e) if !matches!(e.kind(), WouldBlock | TimedOut) => return Err(e),
        _ => {}
    }
    // Gone means gone. The next thing the caller does is bind that socket, and
    // a host that is still holding it would refuse — correctly, and for a
    // reason that would look nothing like this one by the time it surfaced.
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if probe_at(path, PROBE_BUDGET).is_absent() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(std::io::Error::new(
        TimedOut,
        format!(
            "the host at {} was asked to save and stop and is still there",
            path.display()
        ),
    ))
}

/// Ask the host at `path` to save its session and exit, as a tool rather than
/// a window. The uninstaller uses this: a window hello would make the host
/// write the uninstaller's pid into `session-<key>.window`, and a removal must
/// not leave behind a record claiming it is the session's window.
pub fn close_at(path: &Path, budget: Duration, allow: &dyn Fn(u32) -> bool) -> std::io::Result<()> {
    let stream = UnixStream::connect(path)?;
    // Who is listening, by the kernel's word rather than the socket's name:
    // nothing is asked of a process the caller has not vouched for.
    let peer = peer_pid(&stream)?;
    if !allow(peer) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "the process listening at {} (pid {peer}) is not one this removal covers",
                path.display()
            ),
        ));
    }
    let mut conn = Conn::over(stream, budget)?;
    // Answered or refused for a version: either way the reply is read here so
    // it is not taken for the answer to the shutdown.
    let _ = conn.hello(ClientKind::Tool);
    ask_to_stop(conn, path, budget)
}

fn peer_pid(stream: &UnixStream) -> std::io::Result<u32> {
    use std::os::unix::io::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt writes at most `len` bytes into `cred`, which we own.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 || cred.pid <= 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(cred.pid as u32)
}

/// One control connection, and the rule that a reply is read by its place.
struct Conn {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    /// Answers the host still owes on this stream: one for every request
    /// written and not yet answered. The host answers each control line with
    /// exactly one line, in order (`host::control_loop`), so a reply's place in
    /// the stream says which request it answers, and this count is how a call
    /// finds its own place. It covers a resize nobody waits for
    /// (`announce_resize`) and a call that gave up on a slow host alike: both
    /// leave an answer in the stream that is not the next caller's.
    owed: usize,
    /// The start of a reply line a timeout cut short. Kept rather than dropped,
    /// because the rest of that line is still coming, and a reader that started
    /// afresh would take its tail for a whole reply.
    partial: Vec<u8>,
}

impl Conn {
    fn over(stream: UnixStream, timeout: Duration) -> std::io::Result<Self> {
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        Ok(Self {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
            owed: 0,
            partial: Vec::new(),
        })
    }

    fn send(&mut self, request: &Request) -> std::io::Result<()> {
        let mut line = serde_json::to_string(request)
            .map_err(|e| std::io::Error::other(format!("could not encode a request: {e}")))?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.owed = self.owed.saturating_add(1);
        Ok(())
    }

    /// One whole line from the host, however many reads it takes.
    ///
    /// A timeout returns the error and keeps what had arrived, so the next
    /// call picks the line up where this one stopped.
    fn read_reply_line(&mut self) -> std::io::Result<String> {
        self.reader.read_until(b'\n', &mut self.partial)?;
        if self.partial.last() != Some(&b'\n') {
            // `read_until` stops short of a newline only at the end of the stream.
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the session host closed the connection",
            ));
        }
        let bytes = std::mem::take(&mut self.partial);
        String::from_utf8(bytes)
            .map_err(|e| std::io::Error::other(format!("a reply that is not text: {e}")))
    }

    /// Read replies until this call's own answer arrives, and return it if it
    /// satisfies `want`.
    ///
    /// Answers owed to earlier requests come first and are stepped over
    /// whatever they say: an earlier call that timed out, or a resize nobody
    /// waited for, left them there, and the same verb asked twice has answers
    /// of the same shape, so only the count can tell them apart. Taking a late
    /// answer for this call's own would leave every later call of that verb
    /// reading one answer behind (issue #1582).
    ///
    /// A reply of the wrong shape in this call's place is stepped over too,
    /// up to a bound: a host that says something nobody asked for must not
    /// make the next answer look like a refusal.
    fn expect<T>(&mut self, want: impl Fn(Reply) -> Result<T, Reply>) -> std::io::Result<T> {
        let mut unexpected = 0usize;
        loop {
            let line = self.read_reply_line()?;
            let earlier = self.owed > 1;
            self.owed = self.owed.saturating_sub(1);
            if earlier {
                continue;
            }
            let reply: Reply = serde_json::from_str(line.trim())
                .map_err(|e| std::io::Error::other(format!("unreadable reply: {e} ({line})")))?;
            if let Reply::Error { msg } = &reply {
                return Err(std::io::Error::other(SaidNo(format!(
                    "session host refused: {msg}"
                ))));
            }
            match want(reply) {
                Ok(value) => return Ok(value),
                Err(_stray) => {
                    unexpected += 1;
                    if unexpected >= 64 {
                        return Err(std::io::Error::other(
                            "the session host never sent the reply that was asked for",
                        ));
                    }
                }
            }
        }
    }

    fn hello(&mut self, kind: ClientKind) -> std::io::Result<Reply> {
        self.send(&Request::Hello {
            proto: PROTO_VERSION,
            kind,
        })?;
        self.expect(|reply| match reply {
            hello @ Reply::Hello { .. } => Ok(hello),
            other => Err(other),
        })
    }
}

/// A window's live connection to the host that owns its panes.
///
/// Shared: a pane's resize announcements come off the terminal event loop's own
/// thread, so the connection is behind a mutex and every caller is one of many.
pub struct HostLink {
    conn: Mutex<Conn>,
    session: String,
    /// Where this host listens — remembered rather than recomputed, so a link
    /// opened at a given path keeps talking to that host even if the ambient
    /// runtime directory changes underneath it.
    socket: PathBuf,
    /// Set the moment an exchange finds the connection gone (`host_is_gone`).
    ///
    /// A window whose host has gone must stop writing the session file. It no
    /// longer knows what the session contains — its panes are replicas of
    /// terminals that no longer exist — and the layout it would write is a
    /// picture of a corpse. Keeping yesterday's file is better: it at least
    /// describes work that once ran.
    ///
    /// Never set by a slow answer or a refused request. The flag is never
    /// cleared and the save path is its one reader, so setting it for a host
    /// that is merely busy stops every save for the rest of the window's life
    /// while its panes go on working. Tabs opened after that are missing from
    /// the file, and the next window adopts them bare, out of their projects.
    lost: AtomicBool,
    /// The pid the host gave for itself when this link was opened, or `0` from
    /// a host built before it said. It is how a link that has to be opened
    /// again tells the same host from a new one under the same session name:
    /// a new host numbers its panes from 1 again, and a pane number carried
    /// across that would name a stranger.
    host_pid: std::sync::atomic::AtomicU32,
    /// Whether it writes its run on the layouts it is given (`Reply::Hello`).
    marks: bool,
    /// The road saves take, so that a save a busy host is slow to answer holds
    /// up no other call (issue 1623).
    saves: Mutex<SaveRoad>,
}

/// Which connection the next save goes over.
#[derive(Default)]
struct SaveRoad {
    /// A connection of their own. Opened with the first save, and again after
    /// one that found it gone.
    own: Option<Conn>,
    /// A save went over the shared connection and has no answer yet. Until one
    /// that follows it there is answered, saves stay on it: the host answers
    /// one connection in order and two in any, so a later layout sent by the
    /// other road could be written before this one and then over by it.
    shared_owes: bool,
}

/// What opening a link again found on the other end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reopened {
    /// The host this link was talking to before. Its panes are the same panes.
    SameHost,
    /// A different host answers under this session's name, or one that does
    /// not say which it is. Nothing this window holds describes its panes.
    AnotherHost,
}

/// Whether a host answering with `now` is the one that answered with `before`.
/// Unknown on either side is not the same host: a host that will not say
/// which it is cannot be shown to be the one whose panes this window holds.
pub fn same_host(before: u32, now: u32) -> bool {
    before != 0 && before == now
}

/// Which run of a session host this is, for a file that names its panes by
/// number: a new host counts from 1 again, so a number means nothing without
/// it (issue 1697). The process, when it started, and the boot it started in,
/// because pids come round again.
///
/// `None` when this machine cannot say: a host from before it told its pid, or
/// a kernel with no `/proc`. That is not "another run".
pub fn run_of(pid: u32) -> Option<String> {
    let start = crate::agentrest_io::start_of(i32::try_from(pid).ok().filter(|p| *p > 0)?)?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{}-{pid}-{start}", boot.trim().get(..8)?))
}

/// Whether two files, or a file and a host, number their panes alike. `None`
/// when either does not say.
pub fn same_run(a: Option<&str>, b: Option<&str>) -> Option<bool> {
    Some(a? == b?)
}

/// A host's own no, as distinct from an answer that never came: after this one
/// nothing was done.
#[derive(Debug)]
struct SaidNo(String);

impl std::fmt::Display for SaidNo {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SaidNo {}

/// Whether the host answered, and its answer was no.
pub fn said_no(err: &std::io::Error) -> bool {
    err.get_ref().is_some_and(|e| e.is::<SaidNo>())
}

/// Does this error mean the host is gone, rather than slow or saying no?
///
/// A timeout leaves its answer owed on the stream, and the next exchange
/// steps over it by count (`Conn::expect`), so a busy host costs one failed
/// call and nothing more, even when the next call is the same verb.
pub fn host_is_gone(err: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        err.kind(),
        UnexpectedEof | BrokenPipe | ConnectionReset | ConnectionAborted | NotConnected
    )
}

impl HostLink {
    /// Connect as the window. A hello of kind `Window` is what makes this
    /// connection the one that may take panes.
    pub fn attach(key: &str) -> std::io::Result<Arc<Self>> {
        Self::attach_at(&host_socket_path(key))
    }

    pub fn attach_at(path: &Path) -> std::io::Result<Arc<Self>> {
        let stream = UnixStream::connect(path)?;
        let mut conn = Conn::over(stream, EXCHANGE_TIMEOUT)?;
        let (session, host_pid, marks) = match conn.hello(ClientKind::Window)? {
            Reply::Hello {
                proto,
                session,
                host,
                marks,
                ..
            } => {
                // The one compatibility fact. A build number never gates:
                // adjacent builds must keep talking or every update becomes a
                // forced restart of everything running.
                if let Err(msg) = crate::hostproto::version_check(proto) {
                    return Err(std::io::Error::other(msg));
                }
                (session, host, marks)
            }
            other => return Err(std::io::Error::other(format!("odd greeting: {other:?}"))),
        };
        // Record this window against the session, beside the socket it just
        // greeted. The HOST does this too, on the same hello — but the host is
        // the half that cannot be upgraded without killing the terminals it
        // holds, so a session started by an older build would otherwise leave
        // every agent in it unable to find its window (#355) until those
        // terminals were thrown away. Both sides writing the same fact costs a
        // few bytes and makes the upgrade a window relaunch.
        crate::hostproto::write_window_pid_beside(path, &session, std::process::id());
        Ok(Arc::new(Self {
            conn: Mutex::new(conn),
            session,
            socket: path.to_path_buf(),
            lost: AtomicBool::new(false),
            host_pid: std::sync::atomic::AtomicU32::new(host_pid),
            marks,
            saves: Mutex::default(),
        }))
    }

    /// Open the control connection again, on the socket this link was opened
    /// at, and say whether the same host answered.
    ///
    /// For a window whose road to its host can drop while the host carries on:
    /// another machine's session, reached through a forwarded socket. Every
    /// holder of this link keeps the one it has, so a pane's resize
    /// announcements and the divergence guard pick up where they stopped.
    ///
    /// `lost` is cleared only for the same host. The rule that flag keeps is
    /// that a window which no longer knows what its session contains stops
    /// handing over layouts; a window that has found the same host again does
    /// know, and one that has found a different host does not.
    pub fn reconnect(&self) -> std::io::Result<Reopened> {
        let stream = UnixStream::connect(&self.socket)?;
        let mut conn = Conn::over(stream, EXCHANGE_TIMEOUT)?;
        let host = match conn.hello(ClientKind::Window)? {
            Reply::Hello {
                proto,
                session,
                host,
                ..
            } => {
                if let Err(msg) = crate::hostproto::version_check(proto) {
                    return Err(std::io::Error::other(msg));
                }
                if session != self.session {
                    return Err(std::io::Error::other(format!(
                        "session '{session}' answers where '{}' was",
                        self.session
                    )));
                }
                host
            }
            other => return Err(std::io::Error::other(format!("odd greeting: {other:?}"))),
        };
        let before = self.host_pid.load(Ordering::SeqCst);
        if !same_host(before, host) {
            return Ok(Reopened::AnotherHost);
        }
        *self.conn.lock().unwrap_or_else(|p| p.into_inner()) = conn;
        *self.saves.lock().unwrap_or_else(|p| p.into_inner()) = SaveRoad::default();
        self.lost.store(false, Ordering::SeqCst);
        Ok(Reopened::SameHost)
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    /// Where this host listens, so a second connection can be opened to it.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Whether this window has lost the host it was talking to.
    pub fn lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    fn exchange<T>(
        &self,
        request: Request,
        want: impl Fn(Reply) -> Result<T, Reply>,
    ) -> std::io::Result<T> {
        let mut conn = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = conn.send(&request).and_then(|()| conn.expect(want));
        if result.as_ref().is_err_and(host_is_gone) {
            self.lost.store(true, Ordering::SeqCst);
        }
        result
    }

    /// The run of the host behind this link ([`run_of`]). Only of one on this
    /// machine: another machine's pid is some other process here.
    pub fn run(&self) -> Option<String> {
        if crate::far::current().is_some() {
            return None;
        }
        run_of(self.host_pid.load(Ordering::SeqCst))
    }

    /// Whose numbers a file marked `mark` holds, as this host's window reads it.
    ///
    /// A host that marks every layout it is given never saved one without a
    /// mark. Such a file is an older build's, from before this host started, and
    /// its numbers are no more this host's than another run's are.
    pub fn numbered_by<'a>(&self, mark: Option<&'a str>) -> Option<&'a str> {
        mark.or(self.marks.then_some("an older build's host"))
    }

    /// What the host is running, for a window about to be built from it. A busy
    /// host is asked again: what this window does without an answer is far worse
    /// than a few seconds' wait.
    ///
    /// The host answers one connection in order, so this also says what became
    /// of anything asked before it on this link whose answer never came.
    pub fn first_listing(&self) -> std::io::Result<Vec<PaneInfo>> {
        let mut tries = 1;
        loop {
            match self.list_panes() {
                Err(err) if tries < LISTING_TRIES && !host_is_gone(&err) => tries += 1,
                answer => return answer,
            }
        }
    }

    pub fn list_panes(&self) -> std::io::Result<Vec<PaneInfo>> {
        self.exchange(Request::ListPanes, |reply| match reply {
            Reply::Panes { panes } => Ok(panes),
            other => Err(other),
        })
    }

    /// Start a terminal, and have the host type the recipe that puts an agent
    /// back in its conversation.
    ///
    /// The recipe travels WITH the request rather than being typed afterwards
    /// by this window, and the two are one change: the host refuses to type a
    /// recipe this session is already running, and a window that went on typing
    /// it anyway would hand-deliver the second agent the refusal exists to
    /// prevent.
    ///
    /// `Started::Already` means the session was doing what was asked for before
    /// it was asked, and the pane in the reply is the one doing it.
    pub fn spawn_pane(
        &self,
        cwd: Option<String>,
        resume: Option<String>,
        geom: PaneGeom,
        desktop: Option<std::collections::BTreeMap<String, String>>,
    ) -> std::io::Result<(PaneInfo, Started)> {
        self.exchange(
            Request::SpawnPane {
                cwd,
                resume,
                geom,
                desktop,
            },
            |reply| match reply {
                Reply::Spawned { outcome, started } => Ok((outcome, started)),
                other => Err(other),
            },
        )
        .and_then(|(outcome, started)| {
            let info = unwrap_outcome(outcome)?;
            Ok((
                info,
                if started {
                    Started::Freshly
                } else {
                    Started::Already
                },
            ))
        })
    }

    /// Declare intent to take a pane, and tell the host the size it will be
    /// shown at. The handover itself happens when the byte stream connects.
    pub fn attach_pane(&self, pane: PaneId, geom: PaneGeom) -> std::io::Result<PaneInfo> {
        self.exchange(Request::AttachPane { pane, geom }, |reply| match reply {
            Reply::Attached { outcome, .. } => Ok(outcome),
            other => Err(other),
        })
        .and_then(unwrap_outcome)
    }

    #[allow(dead_code)]
    pub fn close_pane(&self, pane: PaneId) -> std::io::Result<ClosedPane> {
        self.exchange(Request::ClosePane { pane }, |reply| match reply {
            Reply::Closed { outcome, .. } => Ok(outcome),
            other => Err(other),
        })
        .and_then(unwrap_outcome)
    }

    /// Tell the host a pane's new size, without waiting to be told it worked.
    ///
    /// Dragging a window edge produces one of these a frame. Waiting for each
    /// would put a socket round trip inside the resize path — on the terminal's
    /// own event-loop thread, where the resize originates — and the answer
    /// would be discarded anyway. The reply is owed on the stream
    /// (`Conn::owed`) and the next exchange steps over it by count.
    pub fn announce_resize(&self, pane: PaneId, geom: PaneGeom) {
        let mut conn = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match conn.send(&Request::Resize { pane, geom }) {
            Ok(()) => {}
            Err(err) if host_is_gone(&err) => self.lost.store(true, Ordering::SeqCst),
            Err(_) => {}
        }
    }

    /// A second connection carrying one pane's bytes: keystrokes up, terminal
    /// output down, and nothing else. Handed straight to the emulator.
    pub fn open_pane_stream(&self, pane: PaneId) -> std::io::Result<UnixStream> {
        let mut stream = UnixStream::connect(&self.socket)?;
        stream.write_all(stream_greeting(pane).as_bytes())?;
        Ok(stream)
    }

    /// Hand the host this window's layout to write.
    ///
    /// The window stops writing the session file when it is attached, and this
    /// is where its saves go instead. Two processes with different ideas of the
    /// tree taking turns overwriting one file is not a race that can be tuned
    /// away — it is one where the loser's work disappears — so there is one
    /// writer, and it is the one holding the terminals, because only it can say
    /// where a pane is or what would resume the agent inside it.
    ///
    /// A refusal comes back as an outcome rather than an error: the verb
    /// worked, and its answer was no.
    ///
    /// Waits for the host, for up to [`EXCHANGE_TIMEOUT`], so never called on
    /// the thread that draws: `savelane` calls it from one of its own. It goes
    /// over a connection of its own where there is one, so that wait holds up
    /// nothing else this window asks the host; where that connection cannot be
    /// had, over the shared one, which is also what finds the host gone.
    pub fn save(
        &self,
        schema: u32,
        body: String,
        allow_shrink: bool,
    ) -> std::io::Result<Persisted> {
        let request = Request::Save {
            schema,
            body,
            allow_shrink,
        };
        let want = |reply: Reply| match reply {
            Reply::Saved { outcome } => Ok(outcome),
            other => Err(other),
        };
        let mut road = self.saves.lock().unwrap_or_else(|p| p.into_inner());
        if road.own.is_none() && !road.shared_owes {
            road.own = self.open_save_road().ok();
        }
        if let Some(own) = &mut road.own {
            let sent = own.send(&request);
            let cut = sent.is_err();
            let answer = sent.and_then(|()| own.expect(want));
            let gone = answer.as_ref().is_err_and(host_is_gone);
            // A request cut short would run into the next one on the same
            // connection, so that one is given up with it.
            if cut || gone {
                road.own = None;
            }
            if !gone {
                return answer.and_then(unwrap_outcome);
            }
        }
        use std::io::ErrorKind::{TimedOut, WouldBlock};
        let answer = self.exchange(request, want);
        road.shared_owes = answer
            .as_ref()
            .is_err_and(|e| matches!(e.kind(), WouldBlock | TimedOut));
        answer.and_then(unwrap_outcome)
    }

    /// A second connection to the same host, for saves. Announced as a tool,
    /// because it takes no panes, and refused if it reaches any host but the
    /// one this window's panes are in: a layout is only true of its own.
    fn open_save_road(&self) -> std::io::Result<Conn> {
        let stream = UnixStream::connect(&self.socket)?;
        let mut conn = Conn::over(stream, PROBE_BUDGET)?;
        let ours = self.host_pid.load(Ordering::SeqCst);
        match conn.hello(ClientKind::Tool)? {
            Reply::Hello { host, .. } if same_host(ours, host) => {}
            other => return Err(std::io::Error::other(format!("not our host: {other:?}"))),
        }
        for half in [conn.reader.get_ref(), &conn.writer] {
            half.set_read_timeout(Some(EXCHANGE_TIMEOUT))?;
            half.set_write_timeout(Some(EXCHANGE_TIMEOUT))?;
        }
        Ok(conn)
    }

    /// Ask the host what its own copy of a pane looks like right now.
    ///
    /// Refused for a pane nobody is attached to, which is right: the offset is
    /// per-attachment and a pane with no stream has no place in it to point at.
    pub fn grid_check(&self, pane: PaneId) -> std::io::Result<crate::hostproto::GridCheck> {
        self.exchange(Request::GridCheck { pane }, |reply| match reply {
            Reply::GridChecked { outcome, .. } => Ok(outcome),
            other => Err(other),
        })
        .and_then(unwrap_outcome)
    }

    /// Ask the host to exit. Used by a client that cannot speak its protocol
    /// version, and by anything tidying up after a test.
    #[allow(dead_code)]
    pub fn shutdown(&self) -> std::io::Result<()> {
        self.exchange(Request::Shutdown, |reply| match reply {
            Reply::ShuttingDown => Ok(()),
            other => Err(other),
        })
    }
}

fn unwrap_outcome<T>(outcome: Outcome<T>) -> std::io::Result<T> {
    match outcome {
        Outcome::Ok(value) => Ok(value),
        Outcome::Err(msg) => Err(std::io::Error::other(SaidNo(msg))),
    }
}

/// Listen to a host for as long as the window lives.
///
/// **Its own connection, deliberately.** [`HostLink`] is synchronous — every
/// call writes a line and reads until the answer it asked for arrives — and a
/// host talking unasked on that connection would land its news in the middle of
/// somebody's reply. Rather than teach the request path to route, the window
/// opens a second connection whose entire job is to listen, which also means a
/// host that never speaks costs a blocked thread and nothing else.
///
/// Announced as a tool: this connection attaches no panes and must never take
/// one from the window that is using them.
pub fn watch(socket: &Path) -> std::io::Result<futures::channel::mpsc::UnboundedReceiver<Push>> {
    let mut conn = open_watch(socket)?;
    let socket = socket.to_path_buf();
    let (tx, rx) = futures::channel::mpsc::unbounded();
    std::thread::spawn(move || {
        loop {
            if !relay_pushes(&mut conn, &tx) {
                return; // the window has gone
            }
            // The feed dropped: a host restart, a socket hiccup, an EOF. It
            // used to end here for good, and the window heard nothing more for
            // the rest of its life without being able to say so (issue #466).
            // Say so once, then keep trying, more slowly each time, until the
            // host answers again or the window goes.
            eprintln!("terminal-delight: the session host's push feed dropped; reconnecting");
            let mut wait = RECONNECT_FIRST;
            conn = loop {
                if tx.is_closed() {
                    return;
                }
                std::thread::sleep(wait);
                match open_watch(&socket) {
                    Ok(c) => {
                        eprintln!("terminal-delight: the session host's push feed is back");
                        break c;
                    }
                    Err(_) => wait = (wait * 2).min(RECONNECT_MAX),
                }
            };
        }
    });
    Ok(rx)
}

/// The first wait before a dropped push feed is tried again, and the longest.
const RECONNECT_FIRST: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(30);

/// Open a listening connection: greet as a tool, ask to watch, and wait with
/// no read timeout.
fn open_watch(socket: &Path) -> std::io::Result<Conn> {
    let stream = UnixStream::connect(socket)?;
    // No read timeout: waiting is the point. A watcher that gave up after five
    // seconds of quiet would report a healthy host as gone every time nothing
    // happened, which on a terminal is most of the time.
    let mut conn = Conn::over(stream, EXCHANGE_TIMEOUT)?;
    match conn.hello(ClientKind::Tool)? {
        Reply::Hello { proto, .. } => {
            if let Err(msg) = crate::hostproto::version_check(proto) {
                return Err(std::io::Error::other(msg));
            }
        }
        other => return Err(std::io::Error::other(format!("odd greeting: {other:?}"))),
    }
    conn.send(&Request::Watch)?;
    conn.expect(|reply| match reply {
        Reply::Watching => Ok(()),
        other => Err(other),
    })?;
    let _ = conn.reader.get_ref().set_read_timeout(None);
    Ok(conn)
}

/// Hand every push on `conn` to the window until the connection ends. False
/// when the window has gone, true when the feed dropped.
fn relay_pushes(conn: &mut Conn, tx: &futures::channel::mpsc::UnboundedSender<Push>) -> bool {
    let mut line = String::new();
    loop {
        line.clear();
        match conn.reader.read_line(&mut line) {
            Ok(0) | Err(_) => return true,
            Ok(_) => {}
        }
        // Read as a document first and dispatched on which key it carries.
        // A reply and a push are different kinds of sentence and neither
        // parses as the other, so trying one type and then the next would
        // make an ordinary message look like a broken one.
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        if value.get("push").is_none() {
            continue;
        }
        let Ok(push) = serde_json::from_value::<Push>(value) else {
            continue;
        };
        if tx.unbounded_send(push).is_err() {
            return false;
        }
    }
}

/// How often a host is asked what it is running before a window gives up on it.
const LISTING_TRIES: usize = 3;

/// A session's host, and what it was running when this window asked.
#[derive(Clone)]
pub struct Reached {
    pub link: Arc<HostLink>,
    pub panes: Vec<PaneInfo>,
}

/// Why a window has no host.
#[derive(Debug)]
pub struct Unreached {
    pub err: std::io::Error,
    /// A host is there all the same. Every terminal in the session's file is
    /// then still running, so a window that brought the session back from that
    /// file would start each agent a second time in its own conversation, and
    /// write the file the host is writing. Only with no host at all may it.
    pub running: bool,
}

/// Finish reaching a host: `link` is what connecting to `socket` gave, and
/// `held` whether a host holds the session whatever its socket says.
pub fn reach(
    link: std::io::Result<Arc<HostLink>>,
    socket: &Path,
    held: impl FnOnce() -> bool,
) -> Result<Reached, Unreached> {
    let listed = link.and_then(|link| Ok((link.first_listing()?, link)));
    match listed {
        Ok((panes, link)) => Ok(Reached { link, panes }),
        Err(err) => Err(Unreached {
            err,
            running: !probe_at(socket, PROBE_BUDGET).is_absent() || held(),
        }),
    }
}

/// Start a session host for `key`, and wait for it to be ready to talk.
///
/// Two windows launching at the same moment both find no host and both try to
/// start one — and the second would unlink the first's socket and bind its own,
/// leaving a live host with live terminals that nothing can reach. So the
/// probe, the spawn and the wait happen inside a file lock, and the loser comes
/// out of it finding the winner's host already running.
///
/// The lock is the same primitive that arbitrates session ownership, for the
/// same reason: the kernel drops it however the process dies, so a crash here
/// cannot leave a session unstartable.
pub fn spawn_host(key: &str, budget: Duration) -> std::io::Result<Arc<HostLink>> {
    let _spawn_lock = crate::instance::lock_host_spawn(key);
    // Inside the lock, ask again: while we waited, the window we were racing
    // may have started the very host we were about to duplicate.
    let found = probe_host(key);
    if found.is_live() {
        return HostLink::attach(key);
    }
    // A window that could not reach a host is running this session's terminals
    // itself (`instance::claim_fallback`). A host started now would bring the
    // session back from its file and start each of its agents a second time.
    if crate::instance::window_owns(key) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::ResourceBusy,
            "another window is running its terminals without one",
        ));
    }
    // A host from a build that cannot speak to this one. It is asked to
    // checkpoint and stand down before anything else happens, because the
    // alternative is what the reviews found: this process opens a window that
    // owns its own terminals while that host keeps its own, and two processes
    // write one session file. Waited for rather than fired and forgotten — the
    // next thing done here is bind the socket it is still holding.
    if found.is_skewed() {
        eprintln!(
            "terminal-delight: the host for session '{key}' speaks a protocol this build does \
             not — asking it to checkpoint and stand down"
        );
        stand_down_at(&host_socket_path(key), STAND_DOWN_BUDGET)?;
    }

    let exe = std::env::current_exe()?;
    let (log_out, log_err) = host_logs(key);
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("serve")
        .arg("--session")
        .arg(key)
        .stdin(std::process::Stdio::null())
        // A host outlives the window that started it, so its output cannot go
        // to that window's terminal. It goes to the host's log under the state
        // directory, which survives the reboot a runtime directory does not.
        .stdout(log_out)
        .stderr(log_err);
    // Its own session leader. Without this the host stays in the launching
    // window's process group and dies with the terminal that started it —
    // precisely the loss this feature exists to end, and one that no `kill -9`
    // test would ever catch, because -9 sends no hangup to anybody.
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    await_host(cmd.spawn()?, &host_socket_path(key), key, budget)
}

/// Wait for the host `child` was started to be, or found already there.
fn await_host(
    mut child: std::process::Child,
    socket: &Path,
    key: &str,
    budget: Duration,
) -> std::io::Result<Arc<HostLink>> {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if probe_at(socket, PROBE_BUDGET).is_live() {
            return HostLink::attach_at(socket);
        }
        if let Ok(Some(status)) = child.try_wait() {
            // A host that exits is not necessarily a host that failed. `serve`
            // refuses to start a second host for a session somebody else is
            // already serving, and says so by exiting 0 — which is an answer
            // ("one exists, go and connect to it"), not an error. So the socket
            // is asked before the exit code is believed, and after a 0 it is
            // asked for as long as there is time: that host is there, and slow.
            if probe_at(socket, PROBE_BUDGET).is_live() {
                return HostLink::attach_at(socket);
            }
            if status.success() {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            return Err(std::io::Error::other(format!(
                "the session host exited before it was ready ({status}) — see {}",
                host_log_path(key).display()
            )));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!(
            "the session host did not answer within {budget:?} — see {}",
            host_log_path(key).display()
        ),
    ))
}

fn host_log_path(key: &str) -> PathBuf {
    crate::diag::log_path(&crate::diag::Role::Host(key.to_string()))
}

/// The host's log, for its stdout and its stderr. [`crate::diag::open_log`]
/// sets an oversized log aside and marks where this host's lines begin; the
/// host's own [`crate::diag::route_stderr`] then leaves the file it was handed.
fn host_logs(key: &str) -> (std::process::Stdio, std::process::Stdio) {
    let null = || (std::process::Stdio::null(), std::process::Stdio::null());
    let Ok(file) = crate::diag::open_log(&crate::diag::Role::Host(key.to_string())) else {
        return null();
    };
    match file.try_clone() {
        Ok(second) => (second.into(), file.into()),
        Err(_) => (std::process::Stdio::null(), file.into()),
    }
}

#[cfg(test)]
mod talking {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("td-hostctl-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn nothing_there_is_not_a_host_and_is_not_an_error() {
        let dir = tmp("absent");
        assert_eq!(
            probe_at(&dir.join("session-nobody.sock"), PROBE_BUDGET),
            HostProbe::NoSocket
        );
        assert!(sockets_present_in(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_socket_nobody_listens_on_is_a_candidate_but_not_a_host() {
        // The exact residue a host killed with -9 leaves behind. It must read
        // as "no host" — a relaunch that treated it as live would attach to
        // nothing and show the user an empty window instead of their work.
        let dir = tmp("stale");
        let path = dir.join("session-stale.sock");
        std::fs::write(&path, b"").expect("write a stale socket file");
        assert_eq!(sockets_present_in(&dir), vec!["stale".to_string()]);
        assert_eq!(probe_at(&path, PROBE_BUDGET), HostProbe::NoSocket);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_listener_that_never_answers_is_unresponsive_not_absent() {
        // Unknown is not zero. A host wedged mid-answer is a machine somebody
        // should look at; reporting it as "no host" would start a second one
        // beside it and split the session's panes across two processes.
        let dir = tmp("wedged");
        let path = dir.join("session-wedged.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        // Accept, then say nothing at all.
        let held = std::thread::spawn(move || listener.accept().map(|(s, _)| s));
        let verdict = probe_at(&path, Duration::from_millis(200));
        assert_eq!(verdict, HostProbe::Unresponsive, "{verdict:?}");
        drop(held.join());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A host that greets every caller and answers each listing with the next of
    /// `listings`, the last one again and again. It says nothing to the first
    /// `deaf` callers.
    fn stand_in_host(
        path: &Path,
        deaf: usize,
        listings: Vec<&'static str>,
    ) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
        let listener = std::os::unix::net::UnixListener::bind(path).expect("bind");
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        std::thread::spawn(move || {
            let mut silent = Vec::new();
            for (nth, stream) in listener.incoming().flatten().enumerate() {
                if nth < deaf {
                    silent.push(stream);
                    continue;
                }
                let (listings, count) = (listings.clone(), count.clone());
                std::thread::spawn(move || {
                    let mut writer = stream.try_clone().expect("clone");
                    for line in BufReader::new(stream).lines().map_while(Result::ok) {
                        let said = if line.contains("hello") {
                            format!(
                                r#"{{"reply":"hello","proto":{PROTO_VERSION},"session":"s","panes":1,"attended":false,"host":7}}"#
                            )
                        } else {
                            let at = count.fetch_add(1, Ordering::SeqCst);
                            listings[at.min(listings.len() - 1)].to_string()
                        };
                        if writer.write_all(format!("{said}\n").as_bytes()).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        asked
    }

    const BUSY: &str = r#"{"reply":"error","msg":"busy"}"#;
    const NONE_RUNNING: &str = r#"{"reply":"panes","panes":[]}"#;

    /// A window that has no answer from a host has to know whether one is
    /// there. With one there, bringing the session back from its file would
    /// start every agent in it a second time.
    #[test]
    fn a_host_that_does_not_answer_is_told_apart_from_no_host() {
        let dir = crate::testsync::Scratch::new("hostctl-reach");
        let late = || Err(std::io::ErrorKind::TimedOut.into());
        let nobody = dir.join("session-nobody.sock");
        let running = |r: Result<Reached, Unreached>| r.err().map(|u| u.running);
        assert_eq!(running(reach(late(), &nobody, || false)), Some(false));
        assert_eq!(
            running(reach(late(), &nobody, || true)),
            Some(true),
            "a host whose socket is gone still holds its session"
        );

        let deaf = dir.join("session-deaf.sock");
        stand_in_host(&deaf, usize::MAX, vec![]);
        assert_eq!(running(reach(late(), &deaf, || false)), Some(true));

        // It greets, and never says what it is running.
        let shy = dir.join("session-shy.sock");
        let asked = stand_in_host(&shy, 0, vec![BUSY]);
        assert_eq!(
            running(reach(HostLink::attach_at(&shy), &shy, || false)),
            Some(true)
        );
        assert_eq!(asked.load(Ordering::SeqCst), LISTING_TRIES);

        let busy = dir.join("session-busy.sock");
        stand_in_host(&busy, 0, vec![BUSY, NONE_RUNNING]);
        let reached = reach(HostLink::attach_at(&busy), &busy, || false);
        assert!(reached.is_ok_and(|r| r.panes.is_empty()), "asked again");
    }

    /// `serve` ends with 0 when the session already has a host. That host may be
    /// too busy to greet at once, and it is waited for: given up on, it was
    /// taken for no host at all.
    #[test]
    fn a_busy_host_that_is_already_there_is_waited_for() {
        let dir = crate::testsync::Scratch::new("hostctl-await");
        let path = dir.join("session-late.sock");
        stand_in_host(&path, 4, vec![NONE_RUNNING]);
        let ended = |code: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", code])
                .spawn()
                .expect("a shell")
        };
        let link = await_host(ended("exit 0"), &path, "late", Duration::from_secs(20));
        assert!(link.is_ok(), "{:?}", link.err());

        // One that failed is still said at once.
        let nobody = dir.join("session-nobody.sock");
        let began = Instant::now();
        assert!(await_host(ended("exit 1"), &nobody, "x", Duration::from_secs(20)).is_err());
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_host_that_refuses_our_version_is_skewed_rather_than_unresponsive() {
        // The two look identical from a distance — neither answers a greeting
        // — and they call for opposite things. A host that will not answer is
        // left strictly alone; a host that answers and refuses is one this
        // build may ask to stand down, and must, or the session behind it is
        // unreachable for as long as it runs.
        let dir = tmp("refused-version");
        let path = dir.join("session-skew.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let served = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            let read = reader.read_line(&mut line);
            let mut writer = stream;
            let wrote = writer.write_all(
                b"{\"reply\":\"error\",\"msg\":\"protocol mismatch: this build speaks 2, \
                  the other side speaks 1\"}\n",
            );
            (line, read, wrote)
        });
        let verdict = probe_at(&path, EXCHANGE_TIMEOUT);
        let served = served.join();
        assert_eq!(verdict, HostProbe::Skewed, "the fake host said: {served:?}");
        assert!(verdict.is_skewed());
        assert!(!verdict.is_live() && !verdict.is_absent() && !verdict.is_free());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The upgrade path this exists for: a session whose HOST is an older
    /// build, answering hello and recording nothing.
    ///
    /// Before this, the only way to give the agents in such a session their
    /// `mcp__terminal-delight__*` tools back was to restart the host — which
    /// throws away every process it is holding, which is the one cost the whole
    /// client-server split was built to avoid. The window records itself, so
    /// the upgrade is a window relaunch.
    #[test]
    fn a_window_records_itself_against_a_host_too_old_to_do_it() {
        let dir = tmp("recordself");
        let path = dir.join("session-recordself.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        // A pre-#355 host: it greets, and it writes no window record.
        let served = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let mut writer = stream;
            let _ = writer.write_all(
                format!(
                    "{{\"reply\":\"hello\",\"proto\":{PROTO_VERSION},\
                     \"session\":\"recordself\",\"panes\":3,\"attended\":false}}\n"
                )
                .as_bytes(),
            );
            // hold the connection open while the assertion runs
            std::thread::sleep(Duration::from_millis(300));
            line
        });

        let link = HostLink::attach_at(&path).expect("attach");
        assert_eq!(link.session(), "recordself");
        let record = dir.join("session-recordself.window");
        assert!(
            record.exists(),
            "the window attached and left no record of itself for the relay to find"
        );
        assert_eq!(
            std::fs::read_to_string(&record)
                .expect("read the record")
                .trim(),
            std::process::id().to_string(),
            "the record must name THIS window, not the host and not a stale pid"
        );
        // It lands beside the socket that was actually greeted — not in the
        // ambient runtime directory, which is a different place whenever a test
        // or a second desktop session is running.
        assert_eq!(
            crate::hostproto::window_pid_beside(&path, "recordself"),
            record
        );

        let _ = served.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn standing_a_host_down_asks_it_to_go_and_waits_until_it_has() {
        // What a launch does when it meets a host from another build. Both
        // halves matter: it has to ask, and it has to still be there when the
        // asking is over — the next thing the caller does is bind that socket.
        let dir = tmp("standdown");
        let path = dir.join("session-standdown.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let socket = path.clone();
        let served = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut said = Vec::new();
            for reply in [
                &b"{\"reply\":\"error\",\"msg\":\"protocol mismatch: this build speaks 2, the other side speaks 1\"}\n"[..],
                &b"{\"reply\":\"shutting-down\"}\n"[..],
            ] {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                said.push(line);
                let _ = writer.write_all(reply);
            }
            // A host that has stood down is gone, socket and all.
            drop(writer);
            drop(listener);
            let _ = std::fs::remove_file(&socket);
            said
        });

        stand_down_at(&path, Duration::from_secs(5)).expect("stand down");
        let said = served.join().expect("the conversation");
        assert!(
            said[0].contains(r#""verb":"hello""#),
            "it never introduced itself: {said:?}"
        );
        assert!(
            said[1].contains(r#""verb":"shutdown""#),
            "it never asked the host to go: {said:?}"
        );
        assert!(
            !path.exists(),
            "the caller was told the host had gone while its socket was still there"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_probe_never_claims_a_pane() {
        // Every launch probes every candidate. If a probe attached, opening a
        // second window would take the panes off the first one — so the kind on
        // the wire is the whole of that guarantee, and it is asserted here
        // rather than trusted.
        let dir = tmp("kind");
        let path = dir.join("session-kind.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let heard = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read the hello");
            let mut writer = stream;
            let _ = writer.write_all(
                b"{\"reply\":\"hello\",\"proto\":1,\"session\":\"kind\",\"panes\":2,\"attended\":false}\n",
            );
            line
        });
        let verdict = probe_at(&path, EXCHANGE_TIMEOUT);
        assert_eq!(
            verdict,
            HostProbe::Live {
                proto: 1,
                session: "kind".into(),
                panes: 2,
                attended: false,
                host: 0,
            }
        );
        assert!(verdict.is_free(), "a host nobody is watching is adoptable");
        let hello = heard.join().expect("the greeting");
        assert!(
            hello.contains(r#""kind":"tool""#),
            "a probe must announce itself as a tool: {hello}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reply_left_behind_by_a_resize_does_not_desynchronise_the_next_call() {
        // Resizes are fired and not waited on, so their acknowledgements arrive
        // whenever. A client that read the next line as its own answer would be
        // one reply behind for the rest of the session — and would read a
        // pane's geometry as its pane list.
        let dir = tmp("skew");
        let path = dir.join("session-skew.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            let _ = writer.write_all(
                b"{\"reply\":\"hello\",\"proto\":1,\"session\":\"skew\",\"panes\":0,\"attended\":false}\n",
            );
            line.clear();
            reader.read_line(&mut line).expect("list");
            // A stale resize acknowledgement first, then the real answer.
            let _ = writer.write_all(
                b"{\"reply\":\"resized\",\"pane\":9,\"outcome\":{\"ok\":null}}\n\
                  {\"reply\":\"panes\",\"panes\":[]}\n",
            );
        });
        let link = HostLink::attach_at(&path).expect("attach");
        assert_eq!(link.list_panes().expect("a pane list"), vec![]);
        assert!(!link.lost(), "a stale reply is not a lost host");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_host_that_hangs_up_is_recorded_as_lost() {
        // The window must know, because a window that keeps saving after its
        // host has gone writes a layout of dead panes over a good one.
        let dir = tmp("lost");
        let path = dir.join("session-lost.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            let _ = writer.write_all(
                b"{\"reply\":\"hello\",\"proto\":1,\"session\":\"lost\",\"panes\":0,\"attended\":false}\n",
            );
            // and then die, the way a killed host does
        });
        let link = HostLink::attach_at(&path).expect("attach");
        assert!(!link.lost(), "not lost until something actually fails");
        assert!(link.list_panes().is_err(), "the host is gone");
        assert!(link.lost(), "and the window knows it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slow_answer_is_not_a_lost_host() {
        // A host that takes longer than the exchange budget to answer is busy,
        // not gone. Marking it lost stops every save for the rest of the
        // window's life while the panes keep working, so tabs opened after the
        // stall never reach the file. On 2026-10-19 that dropped six tabs out of
        // their projects at the next window swap.
        let dir = tmp("slow");
        let path = dir.join("session-slow.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            let _ = writer.write_all(
                b"{\"reply\":\"hello\",\"proto\":1,\"session\":\"slow\",\"panes\":0,\"attended\":false}\n",
            );
            line.clear();
            reader.read_line(&mut line).expect("first list");
            std::thread::sleep(Duration::from_millis(400));
            let _ = writer.write_all(b"{\"reply\":\"panes\",\"panes\":[]}\n");
            line.clear();
            reader.read_line(&mut line).expect("second list");
            let _ = writer.write_all(b"{\"reply\":\"panes\",\"panes\":[]}\n");
        });
        let link = HostLink::attach_at(&path).expect("attach");
        // The real budget is five seconds; the test waits a tenth of one.
        let _ = link
            .conn
            .lock()
            .expect("conn")
            .reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(100)));
        assert!(link.list_panes().is_err(), "the first answer came too late");
        assert!(!link.lost(), "a timeout wrote the host off");
        std::thread::sleep(Duration::from_millis(400));
        assert!(link.list_panes().is_ok(), "the host was there all along");
        assert!(!link.lost(), "and the window still knows it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake host that greets, then answers each request with the next line
    /// of `answers` after waiting the paired delay. The window's link has a
    /// tenth of a second to hear each one.
    fn slow_host(
        name: &str,
        answers: Vec<(Duration, Vec<&'static [u8]>)>,
    ) -> (PathBuf, PathBuf, Arc<HostLink>) {
        let dir = tmp(name);
        let path = dir.join(format!("session-{name}.sock"));
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let session = name.to_string();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            let _ = writer.write_all(
                format!(
                    "{{\"reply\":\"hello\",\"proto\":1,\"session\":\"{session}\",\"panes\":0,\"attended\":false}}\n"
                )
                .as_bytes(),
            );
            for (wait, pieces) in answers {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                std::thread::sleep(wait);
                for (i, piece) in pieces.iter().enumerate() {
                    if i > 0 {
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    let _ = writer.write_all(piece);
                    let _ = writer.flush();
                }
            }
            std::thread::sleep(Duration::from_millis(600));
        });
        let link = HostLink::attach_at(&path).expect("attach");
        let _ = link
            .conn
            .lock()
            .expect("conn")
            .reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(100)));
        (dir, path, link)
    }

    /// A host that serves every connection, and says which connection each save
    /// came on, counted from the window's own. `answer` is how long it takes
    /// over each save in turn, and what it does with a tool that greets it.
    fn saving_host(
        path: &Path,
        slow: Vec<Duration>,
        greets_tools: impl Fn(usize) -> Option<u32> + Send + Sync + 'static,
    ) -> Arc<Mutex<Vec<(usize, String)>>> {
        let listener = std::os::unix::net::UnixListener::bind(path).expect("bind");
        let saves = Arc::new(Mutex::new(vec![]));
        let (log, slow, greets) = (
            saves.clone(),
            Arc::new(Mutex::new(slow)),
            Arc::new(greets_tools),
        );
        std::thread::spawn(move || {
            for (nth, stream) in listener.incoming().flatten().enumerate() {
                let (log, slow, greets) = (log.clone(), slow.clone(), greets.clone());
                std::thread::spawn(move || {
                    let mut writer = stream.try_clone().expect("clone");
                    for line in BufReader::new(stream).lines().map_while(Result::ok) {
                        let said = match serde_json::from_str(&line).expect("a request") {
                            Request::Hello { kind, .. } => {
                                let tool = matches!(kind, ClientKind::Tool);
                                let Some(pid) = (if tool { greets(nth) } else { Some(7) }) else {
                                    continue;
                                };
                                format!(
                                    r#"{{"reply":"hello","proto":{PROTO_VERSION},"session":"s","panes":1,"attended":false,"host":{pid}}}"#
                                )
                            }
                            Request::Save { body, .. } => {
                                log.lock().unwrap().push((nth, body));
                                let wait = {
                                    let mut slow = slow.lock().unwrap();
                                    (!slow.is_empty()).then(|| slow.remove(0))
                                };
                                std::thread::sleep(wait.unwrap_or_default());
                                serde_json::to_string(&Reply::Saved {
                                    outcome: Outcome::Ok(Persisted::Written {
                                        leaves: 1,
                                        tabs: 1,
                                        merged: true,
                                    }),
                                })
                                .unwrap()
                            }
                            _ => r#"{"reply":"panes","panes":[]}"#.to_string(),
                        };
                        if writer.write_all(format!("{said}\n").as_bytes()).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        saves
    }

    /// A save the host is slow over holds up nothing else the window asks.
    #[test]
    fn a_slow_save_does_not_hold_up_the_windows_other_calls() {
        let dir = crate::testsync::Scratch::new("hostctl-saveroad");
        let path = dir.join("session-s.sock");
        let saves = saving_host(&path, vec![Duration::from_secs(2)], |_| Some(7));
        let link = HostLink::attach_at(&path).expect("attach");
        let saving = {
            let link = link.clone();
            std::thread::spawn(move || link.save(1, "one".into(), false))
        };
        assert!(crate::testsync::soon(|| !saves.lock().unwrap().is_empty()));
        let began = Instant::now();
        assert!(link.list_panes().is_ok());
        let waited = began.elapsed();
        assert!(waited < Duration::from_secs(1), "waited {waited:?}");
        assert!(saving.join().unwrap().is_ok());
        assert_eq!(*saves.lock().unwrap(), [(1, "one".to_string())]);
    }

    /// The save road only ever reaches the host the window's panes are in, and
    /// where it cannot be had the save still goes, over the shared connection.
    /// While one is unanswered there, the next follows it rather than
    /// overtaking it by the other road.
    #[test]
    fn saves_keep_to_one_host_and_one_order() {
        let dir = crate::testsync::Scratch::new("hostctl-saveorder");
        let went = |name: &str, tool: fn(usize) -> Option<u32>, slow: Vec<Duration>| {
            let path = dir.join(format!("session-{name}.sock"));
            let saves = saving_host(&path, slow, tool);
            let link = HostLink::attach_at(&path).expect("attach");
            {
                let conn = link.conn.lock().unwrap();
                let shared = conn.reader.get_ref();
                let _ = shared.set_read_timeout(Some(Duration::from_millis(100)));
            }
            let answers: Vec<bool> = ["one", "two", "three"]
                .map(|body| {
                    let ok = link.save(1, body.into(), false).is_ok();
                    std::thread::sleep(Duration::from_millis(300));
                    ok
                })
                .into();
            assert!(!link.lost());
            let roads: Vec<usize> = saves.lock().unwrap().iter().map(|(nth, _)| *nth).collect();
            (answers, roads)
        };
        let all = vec![true; 3];
        assert_eq!(went("ours", |_| Some(7), vec![]), (all.clone(), vec![1; 3]));
        // Another host answers there, or one that will not say which it is.
        assert_eq!(
            went("other", |_| Some(8), vec![]),
            (all.clone(), vec![0; 3])
        );
        assert_eq!(went("mute", |_| Some(0), vec![]), (all, vec![0; 3]));
        // Deaf to the first tool: the first save goes by the shared connection
        // and is slow there. The second follows it, and the third is free.
        assert_eq!(
            went(
                "deaf",
                |nth| (nth > 1).then_some(7),
                vec![Duration::from_millis(250)]
            ),
            (vec![false, true, true], vec![0, 0, 2])
        );
    }

    const ONE_PANE: &[u8] = b"{\"reply\":\"panes\",\"panes\":[{\"pane\":1,\"shell_pid\":1,\"attached\":false,\"ended\":false,\"geom\":{\"cols\":80,\"rows\":80,\"cell_width\":80,\"cell_height\":80}}]}\n";
    const NO_PANES: &[u8] = b"{\"reply\":\"panes\",\"panes\":[]}\n";

    /// A host that is slow to save is still stopping. The wait for its answer
    /// used to end the call with "Resource temporarily unavailable", and
    /// whoever asked was told it had failed.
    #[test]
    fn a_host_slow_to_save_has_still_been_stopped() {
        let dir = tmp("slowsave");
        let host = |name: &str, goes: bool| {
            let path = dir.join(name);
            let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().expect("accept");
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                reader.read_line(&mut line).expect("hello");
                let _ = (&stream).write_all(b"{\"reply\":\"error\",\"msg\":\"older\"}\n");
                reader.read_line(&mut line).expect("shutdown");
                // Longer than the caller's patience for an answer.
                std::thread::sleep(Duration::from_millis(500));
                if !goes {
                    std::thread::sleep(Duration::from_secs(3));
                }
            });
            path
        };
        let wait = Duration::from_millis(400);
        let slow = host("slow.sock", true);
        stand_down_at(&slow, wait).expect("it stopped, late");
        let slow = host("slow-tool.sock", true);
        close_at(&slow, wait, &|_| true).expect("it stopped, late");
        let stuck = host("stuck.sock", false);
        let said = stand_down_at(&stuck, wait).unwrap_err().to_string();
        assert!(said.contains("still there"), "{said}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_late_answer_is_not_the_next_answer() {
        // The same verb twice: the first answer arrives after the caller gave
        // up, carrying one pane. The second asking must get the second answer,
        // which is empty. Matching by shape alone took the late one-pane list
        // for the second answer, and every later list read one behind (#1582).
        let slow = Duration::from_millis(400);
        let (dir, _path, link) = slow_host(
            "late",
            vec![
                (slow, vec![ONE_PANE]),
                (Duration::ZERO, vec![NO_PANES]),
                (Duration::ZERO, vec![ONE_PANE]),
            ],
        );
        assert!(link.list_panes().is_err(), "the first answer came too late");
        std::thread::sleep(Duration::from_millis(400));
        let second = link.list_panes().expect("the second asking is answered");
        assert_eq!(
            second.len(),
            0,
            "the second asking got the first one's late answer"
        );
        let third = link.list_panes().expect("the third asking is answered");
        assert_eq!(third.len(), 1, "the third asking read one answer behind");
        assert!(!link.lost(), "a slow host is not a lost one");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_late_refusal_is_not_the_next_calls_refusal() {
        // The late answer is an error this time. It belongs to the call that
        // gave up, and the next call must not fail with it.
        let (dir, _path, link) = slow_host(
            "refusal",
            vec![
                (
                    Duration::from_millis(400),
                    vec![b"{\"reply\":\"error\",\"msg\":\"busy\"}\n"],
                ),
                (Duration::ZERO, vec![NO_PANES]),
            ],
        );
        assert!(link.list_panes().is_err(), "the first answer came too late");
        std::thread::sleep(Duration::from_millis(400));
        let second = link.list_panes();
        assert!(
            second.is_ok(),
            "the second asking failed with the first one's refusal: {:?}",
            second.err()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_answer_cut_by_a_timeout_is_finished_not_dropped() {
        // Half a reply arrives inside the budget and the rest after it. The
        // half that was read must not be thrown away, or the next read starts
        // mid-line and takes the tail for a broken reply.
        let (head, tail) = ONE_PANE.split_at(40);
        let head: &'static [u8] = head;
        let tail: &'static [u8] = tail;
        let (dir, _path, link) = slow_host(
            "cut",
            vec![
                (Duration::ZERO, vec![head, tail]),
                (Duration::ZERO, vec![NO_PANES]),
            ],
        );
        assert!(
            link.list_panes().is_err(),
            "the answer was cut by the timeout"
        );
        std::thread::sleep(Duration::from_millis(500));
        let second = link.list_panes().expect("the second asking is answered");
        assert_eq!(
            second.len(),
            0,
            "the second asking got the first one's answer"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_watching_connection_hears_changes_and_is_not_confused_by_replies() {
        // The listening half, against a host that says all the things a host
        // says: a greeting, an acknowledgement, and then news — with an
        // ordinary reply in the middle of the news, because a connection that
        // asked one question still gets its answer on the same wire, and a
        // watcher that mistook a reply for a change would either drop it as
        // broken or, worse, treat it as one.
        let dir = tmp("watching");
        let path = dir.join("session-watching.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let heard = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut hello = String::new();
            reader.read_line(&mut hello).expect("the greeting");
            let _ = writer.write_all(
                b"{\"reply\":\"hello\",\"proto\":1,\"session\":\"watching\",\"panes\":1,\"attended\":false}\n",
            );
            let mut asked = String::new();
            reader.read_line(&mut asked).expect("the watch verb");
            let _ = writer.write_all(b"{\"reply\":\"watching\"}\n");
            let _ = writer.write_all(
                b"{\"push\":\"mode\",\"pane\":1,\"mode\":\"claude\"}\n\
                  {\"reply\":\"panes\",\"panes\":[]}\n\
                  {\"push\":\"mode\",\"pane\":2,\"mode\":{\"other\":\"vim\"}}\n",
            );
            std::thread::sleep(Duration::from_millis(400));
            (hello, asked)
        });

        let mut news = watch(&path).expect("start watching");
        let first =
            futures::executor::block_on(futures::StreamExt::next(&mut news)).expect("a change");
        assert_eq!(
            first,
            Push::Mode {
                pane: PaneId(1),
                mode: crate::hostproto::WireMode::Claude
            }
        );
        let second = futures::executor::block_on(futures::StreamExt::next(&mut news))
            .expect("the change after the reply");
        assert_eq!(
            second,
            Push::Mode {
                pane: PaneId(2),
                mode: crate::hostproto::WireMode::Other("vim".into())
            },
            "a reply in the middle must be stepped over, not mistaken for news"
        );

        let (hello, asked) = heard.join().expect("the host thread");
        assert!(
            hello.contains(r#""kind":"tool""#),
            "a listening connection attaches nothing and must say so: {hello}"
        );
        assert!(asked.contains(r#""verb":"watch""#), "{asked}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #466: a push feed that drops is opened again, and what the host
    /// says afterwards still reaches the window. Mutation: returning from the
    /// thread when the feed drops (the old behaviour) leaves the second push
    /// unheard.
    #[test]
    fn a_dropped_push_feed_reconnects_and_keeps_listening() {
        let dir = tmp("redial");
        let path = dir.join("session-redial.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        std::thread::spawn(move || {
            for pane in [1u64, 2] {
                let (stream, _) = listener.accept().expect("accept");
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut writer = stream;
                let mut line = String::new();
                reader.read_line(&mut line).expect("hello");
                let _ = writer.write_all(
                    b"{\"reply\":\"hello\",\"proto\":1,\"session\":\"redial\",\"panes\":0,\"attended\":false}\n",
                );
                line.clear();
                reader.read_line(&mut line).expect("watch");
                let _ = writer.write_all(b"{\"reply\":\"watching\"}\n");
                let _ = writer.write_all(
                    format!("{{\"push\":\"mode\",\"pane\":{pane},\"mode\":\"shell\"}}\n")
                        .as_bytes(),
                );
                // The first connection hangs up here, as a restarting host would.
                if pane == 2 {
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        });
        let mut news = watch(&path).expect("start watching");
        let next = |news: &mut futures::channel::mpsc::UnboundedReceiver<Push>| {
            futures::executor::block_on(futures::StreamExt::next(news))
        };
        assert_eq!(
            next(&mut news),
            Some(Push::Mode {
                pane: PaneId(1),
                mode: crate::hostproto::WireMode::Shell
            })
        );
        assert_eq!(
            next(&mut news),
            Some(Push::Mode {
                pane: PaneId(2),
                mode: crate::hostproto::WireMode::Shell
            }),
            "the feed dropped and was never opened again"
        );
        drop(news);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_watcher_outlives_a_long_silence() {
        // Silence is the normal state of a terminal nobody is typing into, and
        // it lasts longer than any exchange timeout. A watcher that gave up on
        // quiet would leave the window showing whatever the modes were when it
        // attached, with nothing to say it had stopped listening — so what is
        // asserted here is not that nothing arrives during the silence, but
        // that something still arrives AFTER it.
        let dir = tmp("quiet");
        let path = dir.join("session-quiet.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            let _ = writer.write_all(
                b"{\"reply\":\"hello\",\"proto\":1,\"session\":\"quiet\",\"panes\":0,\"attended\":false}\n",
            );
            line.clear();
            reader.read_line(&mut line).expect("watch");
            let _ = writer.write_all(b"{\"reply\":\"watching\"}\n");
            // Longer than EXCHANGE_TIMEOUT, which is the point.
            std::thread::sleep(EXCHANGE_TIMEOUT + Duration::from_secs(2));
            let _ = writer.write_all(b"{\"push\":\"mode\",\"pane\":4,\"mode\":\"shell\"}\n");
            std::thread::sleep(Duration::from_millis(200));
        });

        let mut news = watch(&path).expect("start watching");
        let after_the_quiet = futures::executor::block_on(futures::StreamExt::next(&mut news));
        assert_eq!(
            after_the_quiet,
            Some(Push::Mode {
                pane: PaneId(4),
                mode: crate::hostproto::WireMode::Shell
            }),
            "a watcher that survived the silence should still be listening; \
             None here means it hung up on a healthy host"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_signal_arriving_mid_answer_is_not_the_host_hanging_up() {
        // A read interrupted by a signal fails with EINTR, and to anything that
        // treats an error as an ending it is indistinguishable from the far end
        // closing. That confusion is expensive here in both directions: a
        // window that read a stray signal as a lost host would stop writing its
        // session file while the host sat there perfectly healthy, and — since
        // a window now asks the host to explain an ending — a spurious hangup
        // on a pane stream would have it conclude the pane was stolen and
        // freeze a terminal that is running fine.
        //
        // std retries on `Interrupted` inside `read_until`, which is what makes
        // this safe. That is a documented behaviour of somebody else's code,
        // which is exactly the kind of thing worth a test rather than a
        // comment: it is load-bearing here, and nothing in this file would
        // notice if it changed.
        // Counted, because a test that never actually got interrupted would
        // pass for the wrong reason and keep passing if the retry disappeared.
        static ARRIVED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        extern "C" fn nothing(_: libc::c_int) {
            ARRIVED.fetch_add(1, Ordering::Relaxed);
        }

        let dir = tmp("signals");
        let path = dir.join("session-signals.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            let _ = writer.write_all(
                b"{\"reply\":\"hello\",\"proto\":1,\"session\":\"signals\",\"panes\":0,\"attended\":false}\n",
            );
            line.clear();
            reader.read_line(&mut line).expect("list");
            // Answer late, so the reader is genuinely blocked while the signals
            // land rather than racing them.
            std::thread::sleep(Duration::from_millis(400));
            let _ = writer.write_all(b"{\"reply\":\"panes\",\"panes\":[]}\n");
        });

        let link = HostLink::attach_at(&path).expect("attach");

        // A handler with no SA_RESTART, so the signal interrupts the read
        // instead of the kernel quietly restarting it — the hostile case.
        let previous = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            let mut old: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = nothing as *const () as usize;
            action.sa_flags = 0;
            libc::sigaction(libc::SIGUSR1, &action, &mut old);
            old
        };
        // Signal THIS thread only: every other test in the process is running
        // beside this one and none of them asked to be interrupted.
        let waiting = unsafe { libc::syscall(libc::SYS_gettid) } as libc::pid_t;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let storm = std::thread::spawn(move || {
            for _ in 0..40 {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                unsafe {
                    libc::syscall(libc::SYS_tgkill, libc::getpid(), waiting, libc::SIGUSR1);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        });

        let answer = link.list_panes();
        stop.store(true, Ordering::SeqCst);
        storm.join().expect("the signaller");
        unsafe { libc::sigaction(libc::SIGUSR1, &previous, std::ptr::null_mut()) };

        assert!(
            ARRIVED.load(Ordering::Relaxed) > 0,
            "no signal ever reached the waiting thread, so this proved nothing"
        );
        assert!(
            answer.is_ok(),
            "a signal was read as the host going away: {:?}",
            answer.err()
        );
        assert!(!link.lost(), "and the window wrote itself off over it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_version_it_cannot_speak_is_refused_rather_than_half_understood() {
        let dir = tmp("version");
        let path = dir.join("session-version.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            let _ = writer.write_all(
                b"{\"reply\":\"hello\",\"proto\":99,\"session\":\"version\",\"panes\":0,\"attended\":false}\n",
            );
            std::thread::sleep(Duration::from_millis(200));
        });
        let said = match HostLink::attach_at(&path) {
            Ok(_) => panic!("a version this build cannot speak must be refused"),
            Err(refused) => refused.to_string(),
        };
        assert!(said.contains("99"), "name the other side's version: {said}");
        assert!(
            said.contains(&PROTO_VERSION.to_string()),
            "and our own: {said}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_burst_of_announced_resizes_does_not_break_the_next_rpc() {
        let dir = tmp("resize-burst");
        let path = dir.join("session-resize.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let req: Request = serde_json::from_str(line.trim()).expect("request json");
                let reply = match req {
                    Request::Hello { .. } => Reply::Hello {
                        proto: PROTO_VERSION,
                        session: "resize".into(),
                        panes: 0,
                        attended: false,
                        host: 0,
                        marks: false,
                    },
                    Request::Resize { pane, .. } => Reply::Resized {
                        pane,
                        outcome: Outcome::Ok(()),
                    },
                    Request::ListPanes => Reply::Panes { panes: Vec::new() },
                    other => panic!("unexpected request: {other:?}"),
                };
                let mut wire = serde_json::to_string(&reply).expect("encode reply");
                wire.push('\n');
                if writer.write_all(wire.as_bytes()).is_err() {
                    break;
                }
            }
        });

        let link = HostLink::attach_at(&path).expect("attach");
        let geom = PaneGeom {
            cols: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        };
        for _ in 0..70 {
            link.announce_resize(PaneId(1), geom);
        }
        let panes = link.list_panes();
        assert!(
            panes.is_ok(),
            "70 fire-and-forget resizes broke the next RPC: {:?}",
            panes.err()
        );
        drop(link);
        let _ = server.join();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
