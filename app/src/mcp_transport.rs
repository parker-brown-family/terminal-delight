//! The live stdio JSON-RPC transport for the read-only MCP server.
//!
//! The protocol ([`crate::mcp`]) is pure; the pane snapshot lives on gpui's
//! main thread; a JSON-RPC server must block on stdin; and the push feed must
//! write to stdout from a *different* thread than the request loop. So the
//! transport is four cooperating pieces around one channel each:
//!
//!   • **reader thread** — blocks on stdin. Static methods (`initialize`,
//!     `tools/list`, `ping`, `logging/setLevel`) are answered instantly with no
//!     snapshot, so the handshake never waits on the GUI. `tools/call` asks the
//!     bridge for a fresh snapshot (5 s budget) and, on timeout, returns a
//!     JSON-RPC error rather than dropping the request (no client hang).
//!   • **bridge** (gpui main thread) — sleeps on its request channel. The
//!     notifier requests snapshots only while its client accepts events.
//!   • **notifier thread** — tails exposed agent transcripts off the main
//!     thread, diffs them through [`mcp::Watcher`], and emits
//!     `notifications/message` so an orchestrator reacts without polling.
//!   • **writer thread** — the *single* owner of stdout; both the reader
//!     (responses) and the notifier (notifications) funnel lines through it, so
//!     the two streams never interleave-corrupt.
//!
//! Opt-in via `TD_MCP`; process-wide singleton. It never writes to a PTY.
//!
//! **stdio is not the only way in.** The shared main-thread *bridge* lives in
//! ([`start_bridge`]) — the one main-thread round-trip every transport shares —
//! and [`respond`] turns a JSON-RPC line into a response line against it. stdio
//! requires the MCP client to be our PARENT (it pipes our stdin/stdout), which
//! a desktop-launched GUI terminal never is; the ctl socket ([`crate::ctl`])
//! carries the same protocol to a terminal that is ALREADY running, which is
//! how an agent inside a pane reaches the window hosting it.

use futures::{channel::mpsc as ui_channel, StreamExt};
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use gpui::Context;

use crate::{mcp, mcp_tail, paneident, session, Workspace};

/// What the reader thread asks the bridge (gpui main thread) to do. Both
/// variants carry a one-shot channel the bridge answers on, so the reader can
/// block with a budget and never hang. Reads and writes share the one bridge so
/// every touch of pane state happens on the main thread — the reader never
/// mutates anything itself.
enum UiReq {
    /// Produce a fresh pane snapshot (every `tools/call` needs one to gate on
    /// policy and read identities/grades).
    Snapshot(mcp::SnapshotFor, mpsc::Sender<mcp::Snapshot>),
    /// Apply a parsed `set_pane_config` batch and report the per-target outcome.
    Apply(
        Vec<mcp::ConfigUpdate>,
        Claim,
        mpsc::Sender<Vec<mcp::ApplyOutcome>>,
    ),
    /// `grep`: carry the verified caller to the grid read, so queued searches
    /// cannot keep using a relationship that was revoked after the snapshot.
    Search(
        String,
        usize,
        Option<u64>,
        mpsc::Sender<Vec<mcp::PaneMatches>>,
    ),
    /// `open_document`: open a document in the caller's pane or tab. The
    /// reply is the router's own line, which for a split arrives only once the
    /// workspace has handled the pane's request — after this tick — so the
    /// sender travels with the request rather than being answered here. Taken
    /// up under a [`Claim`], as every request that changes something is.
    Open(mcp::OpenRequest, Claim, mpsc::Sender<String>),
    /// `ask_agent`: an agent's question for another, decided and answered by
    /// the window, which holds the Threshing Floor's chart and the seat facts.
    /// The [`Claim`] settles who has the last word when the window is slow.
    Ask(mcp::AskCall, Claim, mpsc::Sender<mcp::AskReply>),
}

/// Why the window gave no answer to a request that changes something.
#[derive(Debug, PartialEq)]
enum NoAnswer {
    /// There is no window to act, or it went without answering.
    Gone,
    /// The caller stopped waiting first, so nothing was done and nothing will be.
    NotTaken,
    /// The window took the request up and has not said how it ended.
    StillWorking,
}

/// Send the window something to do and wait for what came of it. If `budget`
/// runs out before the window takes it up, the request is dropped unread
/// ([`NoAnswer::NotTaken`]). Once taken, the caller waits `grace` more for the
/// answer, or until there is one when `grace` is `None`.
fn await_window<T>(
    budget: Duration,
    grace: Option<Duration>,
    send: impl FnOnce(Claim, mpsc::Sender<T>) -> bool,
) -> Result<T, NoAnswer> {
    let (tx, rx) = mpsc::channel();
    let claim = Claim::default();
    if !send(claim.clone(), tx) {
        return Err(NoAnswer::Gone);
    }
    match rx.recv_timeout(budget) {
        Ok(answer) => Ok(answer),
        Err(RecvTimeoutError::Disconnected) => Err(NoAnswer::Gone),
        Err(RecvTimeoutError::Timeout) if claim.abandon() => Err(NoAnswer::NotTaken),
        Err(RecvTimeoutError::Timeout) => match grace {
            None => rx.recv().map_err(|_| NoAnswer::Gone),
            Some(more) => rx.recv_timeout(more).map_err(|e| match e {
                RecvTimeoutError::Disconnected => NoAnswer::Gone,
                RecvTimeoutError::Timeout => NoAnswer::StillWorking,
            }),
        },
    }
}

/// `set_pane_config`, over the bridge.
fn apply_in_window(
    updates: &[mcp::ConfigUpdate],
    budget: Duration,
    send: impl FnOnce(UiReq) -> bool,
) -> Vec<mcp::ApplyOutcome> {
    await_window(budget, None, |claim, tx| {
        send(UiReq::Apply(updates.to_vec(), claim, tx))
    })
    .unwrap_or_else(|why| {
        refuse_all(
            updates,
            match why {
                NoAnswer::Gone => "terminal-delight UI gone",
                _ => "terminal-delight UI not ready; nothing was changed",
            },
        )
    })
}

/// `open_document`, over the bridge. A split is answered only once a pane has
/// made room for it, so this one may be taken up and still be unanswered.
fn open_in_window(
    request: &mcp::OpenRequest,
    budget: Duration,
    send: impl FnOnce(UiReq) -> bool,
) -> mcp::OpenOutcome {
    match await_window(budget, Some(OPEN_GRACE), |claim, tx| {
        send(UiReq::Open(request.clone(), claim, tx))
    }) {
        Ok(reply) => mcp::open_outcome(&reply),
        Err(why) => Err(match why {
            NoAnswer::Gone => "terminal-delight UI gone",
            NoAnswer::NotTaken => "terminal-delight UI not ready; the document was not opened",
            NoAnswer::StillWorking => {
                "terminal-delight is still opening the document; look before asking again"
            }
        }
        .to_string()),
    }
}

/// Who has the last word on one ask: the window, once it takes the ask up,
/// or the connection that sent it, once that stops waiting. Exactly one of
/// the two wins, so an ask the caller was told went unanswered is never
/// acted on, and an ask the window acted on is always answered with what it
/// did. Before this, a window slow to answer (seconds after a swap onto a new
/// build) had the caller told "not in this window" while the ask stayed
/// queued and the window started the team a moment later (issue #1577).
#[derive(Clone, Default)]
pub(crate) struct Claim(Arc<AtomicU8>);

impl Claim {
    const WAITING: u8 = 0;
    const TAKEN: u8 = 1;
    const ABANDONED: u8 = 2;

    /// The window, before it acts: whether it may. False once the caller
    /// stopped waiting.
    pub(crate) fn take(&self) -> bool {
        self.0
            .compare_exchange(
                Self::WAITING,
                Self::TAKEN,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }

    /// The caller, out of patience: whether the window will now never act.
    /// False when the window already took the ask, and its answer is coming.
    fn abandon(&self) -> bool {
        self.0
            .compare_exchange(
                Self::WAITING,
                Self::ABANDONED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }
}

/// Send one ask to the window and wait for its answer, up to `budget`. If
/// the budget runs out before the window took the ask up, the caller is told
/// nothing was done ([`Refusal::Unanswered`]) and the window drops the ask
/// when it gets to it. If the window took it up first, its answer is what
/// the caller gets, however long it takes to arrive.
///
/// [`Refusal::Unanswered`]: crate::threshing_floor::Refusal::Unanswered
fn ask_window(
    call: mcp::AskCall,
    budget: Duration,
    send: impl FnOnce(UiReq) -> bool,
) -> mcp::AskReply {
    use crate::threshing_floor::Refusal;
    await_window(budget, None, |claim, tx| send(UiReq::Ask(call, claim, tx))).unwrap_or_else(
        |why| {
            mcp::AskReply::Refused(match why {
                NoAnswer::Gone => Refusal::Gone,
                NoAnswer::NotTaken | NoAnswer::StillWorking => Refusal::Unanswered,
            })
        },
    )
}

/// The window's side of an ask: act only if the caller is still waiting.
/// `None` is an ask the caller gave up on, which is dropped unread.
fn serve_ask<T>(claim: &Claim, act: impl FnOnce() -> T) -> Option<T> {
    claim.take().then(act)
}

/// Build a uniform refusal for a whole batch (used when the UI is gone/wedged).
fn refuse_all(updates: &[mcp::ConfigUpdate], why: &str) -> Vec<mcp::ApplyOutcome> {
    updates
        .iter()
        .map(|(t, _)| (t.clone(), Err(why.to_string())))
        .collect()
}

/// How long a `tools/call` waits for the UI to produce a snapshot before the
/// client gets a "not ready" error instead of hanging.
const SNAPSHOT_BUDGET: Duration = Duration::from_secs(5);
/// How much longer an open the window has taken up may run. Together with
/// [`SNAPSHOT_BUDGET`], twice over (the snapshot is asked for first), it stays
/// near the ten seconds the relay waits.
const OPEN_GRACE: Duration = Duration::from_secs(2);
/// How many recent events to tail per pane when diffing the push feed.
const PUSH_TAIL: usize = 50;

/// Every transport wakes the same main-thread receiver when it has work.
static BRIDGE: OnceLock<ui_channel::UnboundedSender<UiReq>> = OnceLock::new();

fn bridge_send(req: UiReq) -> bool {
    BRIDGE
        .get()
        .is_some_and(|tx| tx.unbounded_send(req).is_ok())
}

/// Start the stdio MCP server once per process. Call from `Workspace::build`.
/// No-op on a second call. Brings the bridge up with it, wired to the push feed.
pub fn start(config: &mcp::McpConfig, cx: &mut Context<Workspace>) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }

    start_bridge(cx);
    let (push_tx, push_rx) = mpsc::channel::<bool>();
    let exposed = Arc::new(AtomicBool::new(config.enabled && config.events));
    let policy = exposed.clone();
    let wake = push_tx.clone();
    cx.observe_self(move |ws, _| {
        let enabled = ws.mcp.enabled && ws.mcp.events;
        if policy.swap(enabled, Ordering::Relaxed) != enabled {
            let _ = wake.send(true);
        }
    })
    .detach();
    let (out_tx, out_rx) = mpsc::channel::<String>(); // reader + notifier → writer

    // Shared, lock-free control bits: the desired log severity (gates the push
    // feed) and whether the client has handshaken (no notifications before).
    let level = Arc::new(AtomicU8::new(mcp::log_severity("info")));
    let active = Arc::new(AtomicBool::new(false));

    // Writer: the single owner of stdout.
    let _ = thread::Builder::new()
        .name("td-mcp-out".into())
        .spawn(move || {
            let mut out = std::io::stdout();
            while let Ok(line) = out_rx.recv() {
                if writeln!(out, "{line}").is_err() || out.flush().is_err() {
                    break;
                }
            }
        });

    // Notifier: tails transcripts off-thread and emits the push feed.
    {
        let out_tx = out_tx.clone();
        let level = Arc::clone(&level);
        let active = Arc::clone(&active);
        let home = session::home_dir();
        let _ = thread::Builder::new()
            .name("td-mcp-notify".into())
            .spawn(move || {
                notify_loop(
                    push_snapshots(push_rx, &active, &level, &exposed),
                    out_tx,
                    level.clone(),
                    active.clone(),
                    home,
                )
            });
    }

    // Reader: blocks on stdin, routes each request.
    {
        let out_tx = out_tx.clone();
        let level = Arc::clone(&level);
        let active = Arc::clone(&active);
        let _ = thread::Builder::new()
            .name("td-mcp".into())
            .spawn(move || serve_stdio(out_tx, level, active, push_tx));
    }
}

/// A socket-only window registers no timer. Receiving a request schedules the UI.
pub fn start_bridge(cx: &mut Context<Workspace>) {
    let (req_tx, mut req_rx) = ui_channel::unbounded();
    if BRIDGE.set(req_tx).is_err() {
        return;
    }
    cx.spawn(async move |this, cx| {
        while let Some(req) = req_rx.next().await {
            match req {
                UiReq::Snapshot(need, reply) => {
                    match this.update(cx, |ws, cx| {
                        mcp::timed("snapshot", || scoped_snapshot(ws, cx, need))
                    }) {
                        Ok(s) => {
                            let _ = reply.send(s);
                        }
                        Err(_) => {
                            let _ = reply.send(mcp::Snapshot::empty());
                            return;
                        }
                    }
                }
                UiReq::Apply(updates, claim, reply) => {
                    match this.update(cx, |ws, cx| {
                        serve_ask(&claim, || ws.apply_mcp_config(&updates, cx))
                    }) {
                        Ok(Some(out)) => {
                            let _ = reply.send(out);
                        }
                        // The caller gave up and was told nothing was changed.
                        Ok(None) => {}
                        Err(_) => {
                            let _ =
                                reply.send(refuse_all(&updates, "terminal-delight UI not ready"));
                            return;
                        }
                    }
                }
                UiReq::Search(needle, cap, caller, reply) => {
                    match this.update(cx, |ws, cx| ws.mcp_search(&needle, cap, caller, cx)) {
                        Ok(hits) => {
                            let _ = reply.send(hits);
                        }
                        Err(_) => {
                            let _ = reply.send(Vec::new());
                            return;
                        }
                    }
                }
                UiReq::Open(request, claim, reply) => {
                    let answer = reply.clone();
                    if this
                        .update(cx, |ws, cx| {
                            serve_ask(&claim, || ws.mcp_open(request, reply, cx))
                        })
                        .is_err()
                    {
                        let _ = answer.send("err terminal-delight UI not ready".into());
                        return;
                    }
                }
                UiReq::Ask(request, claim, reply) => {
                    let mut window_gone = false;
                    let answer = serve_ask(&claim, || {
                        this.update(cx, |ws, cx| ws.ask_bridge(&request, cx))
                            .unwrap_or_else(|_| {
                                window_gone = true;
                                mcp::AskReply::Refused(crate::threshing_floor::Refusal::Gone)
                            })
                    });
                    if let Some(answer) = answer {
                        let _ = reply.send(answer);
                    }
                    if window_gone {
                        return;
                    }
                }
            }
        }
    })
    .detach();
}

/// Build a fresh snapshot from the live workspace (runs on the main thread).
#[cfg(test)]
pub(crate) fn snapshot_of(ws: &mut Workspace, cx: &mut Context<Workspace>) -> mcp::Snapshot {
    scoped_snapshot(ws, cx, mcp::SnapshotFor::Other)
}

fn scoped_snapshot(
    ws: &mut Workspace,
    cx: &mut Context<Workspace>,
    need: mcp::SnapshotFor,
) -> mcp::Snapshot {
    use mcp::SnapshotFor::*;
    let coord = matches!(need, Coordination | Engineering);
    if coord {
        ws.sync_coordination_scope(cx);
    }
    let runtime = !matches!(
        need,
        Panes { compact: true, .. } | Identity | Engineering | Coordination | Documents
    );
    let filter_facts = matches!(
        need,
        Panes {
            filter_facts: true,
            ..
        }
    );
    mcp::Snapshot {
        config: ws.mcp.clone(),
        panes: ws.mcp_panes(cx, runtime, filter_facts),
        outer_grade: ws.mcp_outer_grade(cx),
        instance: Some(here()),
        // Filled in by the transport that has a caller to name; the bridge
        // serves every transport and knows nothing about who asked.
        caller: None,
        peer_in_pane: false,
        peer_over_ssh: None,
        peer_under_claude_daemon: false,
        far_door_local: far_door_local(),
        engineering: if matches!(need, Engineering) && ws.coordination_full_scope() {
            ws.eng_reports()
        } else {
            vec![]
        },
        coordination: coord.then(|| ws.coord_authorized.clone()),
        engineering_allowed: coord && ws.coordination_full_scope(),
        documents: if matches!(need, Documents) {
            ws.mcp_documents(cx)
        } else {
            vec![]
        },
        chart: ws.chart.clone(),
        lost: ws.floor_lost_lines(cx),
        orgs: ws.floor_orgs.clone(),
        promoted: ws.team.orchestrators.clone(),
        moved: ws.mcp_moves(cx),
        far: if matches!(need, Panes { far: true, .. }) {
            ws.far_seen(cx)
        } else {
            vec![]
        },
    }
}

/// Who this window is, for the stamp on every tool result.
///
/// Built here rather than in [`mcp`] so that module stays pure protocol: it
/// needs the process-wide session binding and this executable's own path, and
/// neither belongs in a file that is otherwise data and JSON.
///
/// The build is the executable's file name because that is what actually
/// differs between two windows on one box — they are installed as
/// `td-<sha>-<label>` and cut over by moving a symlink, so `CARGO_PKG_VERSION`
/// reads the same in a window three commits behind and in one built from HEAD.
fn here() -> mcp::Instance {
    mcp::Instance {
        session: crate::instance::key().to_string(),
        window: std::process::id(),
        build: std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())),
    }
}

/// Whether this window was launched to take the far door from a local
/// process (`TD_FAR_DOOR_LOCAL=1`, for the two-home rig). Read once: the
/// environment a window starts with is the whole of the claim.
fn far_door_local() -> bool {
    static LOCAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LOCAL.get_or_init(|| std::env::var("TD_FAR_DOOR_LOCAL").as_deref() == Ok("1"))
}

/// Answer ONE JSON-RPC line against the bridge. `None` for a notification or an
/// unparseable line (both get no reply, per JSON-RPC).
///
/// This is the whole protocol surface a transport needs: stdio calls it per
/// stdin line, the ctl socket calls it per `mcp rpc` connection. Static methods
/// (`initialize`, `tools/list`, `ping`) short-circuit with no main-thread
/// round-trip, so a handshake answers instantly even while the UI is busy.
/// Blocks up to [`SNAPSHOT_BUDGET`], so callers must not run it on a thread that
/// owns an accept loop.
pub(crate) fn respond(line: &str) -> Option<String> {
    respond_as(line, None, None)
}

/// Whether a refusal to this caller should say claude-daemon is running it
/// (issue 1542): only for a caller with no pane, and only when the peer's own
/// ancestry passes through Claude Code's background host. A placed caller's
/// ancestry is not read.
fn under_claude_daemon(peer_in_pane: bool, caller: Option<&mcp::Caller>, ancestry: &[u32]) -> bool {
    !peer_in_pane
        && caller.and_then(|c| c.pane).is_none()
        && crate::ctl::under_claude_bg_pty_host(ancestry)
}

/// [`respond`], with the caller named.
///
/// `caller` is what a relay worked out about ITSELF from its own process tree —
/// which session it is in and which pane. It reaches the snapshot rather than
/// the transport because it is per-request data the protocol layer needs: a
/// pane-scoped verb can then default to the pane that called it instead of
/// making the agent guess its own pid out of a listing.
pub(crate) fn respond_as(
    line: &str,
    caller: Option<crate::ctl::Caller>,
    peer_pid: Option<u32>,
) -> Option<String> {
    let Some(need) = mcp::snapshot_for(line) else {
        return mcp::handle_line(line, &mcp::Snapshot::empty(), |_, _| vec![]);
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    if !bridge_send(UiReq::Snapshot(need, reply_tx)) {
        return mcp::error_response(line, -32000, "terminal-delight UI not ready");
    }
    match reply_rx.recv_timeout(SNAPSHOT_BUDGET) {
        Ok(mut snap) => {
            let ancestry = crate::ctl::peer_ancestry(peer_pid).collect::<Vec<_>>();
            snap.peer_in_pane = snap
                .panes
                .iter()
                .any(|p| p.pid > 1 && ancestry.contains(&p.pid));
            // Asked only for the far door's methods: the walk reads /proc
            // for every parent, and no other verb needs the answer.
            if mcp::is_far_line(line) {
                snap.peer_over_ssh = peer_pid.and_then(crate::ctl::arrived_over_ssh);
            }
            snap.caller = caller.map(|c| {
                let verified = crate::ctl::verify_caller(c, &ancestry, |pane| {
                    snap.panes
                        .iter()
                        .find(|p| p.pane_id == Some(pane))
                        .map(|p| p.pid)
                });
                mcp::Caller {
                    session: verified.session,
                    pane: verified.pane,
                }
            });
            // A caller with no verified pane may be a Claude session that
            // claude-daemon moved out of its pane (issue 1542). Asked only
            // then, so a placed caller never pays for the /proc reads, and it
            // changes the refusal's words, not what is refused.
            snap.peer_under_claude_daemon =
                under_claude_daemon(snap.peer_in_pane, snap.caller.as_ref(), &ancestry);
            let home = session::home_dir();
            if mcp::names_agents(line) {
                let bound = paneident::resolve(&fleet_facts(&snap.panes), &home);
                stamp_agents(&mut snap.panes, &bound);
            }
            // The write capability: a set_pane_config batch is applied on the
            // gpui main thread via the same bridge, bounded by the same budget.
            // Reads (list_panes/pane_events/get_pane_config) never invoke this.
            let apply = |updates: &[mcp::ConfigUpdate]| -> Vec<mcp::ApplyOutcome> {
                apply_in_window(updates, SNAPSHOT_BUDGET, bridge_send)
            };
            // The read capability for `grep`: search exposed panes' grids on the
            // gpui main thread via the same bridge + budget. Reads other than
            // grep never invoke this closure.
            let search = |needle: &str, cap: usize| -> Vec<mcp::PaneMatches> {
                let (tx, rx) = mpsc::channel();
                let caller = snap.caller.as_ref().and_then(|c| c.pane);
                if !bridge_send(UiReq::Search(needle.to_string(), cap, caller, tx)) {
                    return Vec::new();
                }
                rx.recv_timeout(SNAPSHOT_BUDGET).unwrap_or_default()
            };
            // The layout capability for `open_document`, the same round-trip
            // and budget. The window answers with the router's own line, sent
            // when the split, the focus or the square has happened.
            let open = |request: &mcp::OpenRequest| -> mcp::OpenOutcome {
                open_in_window(request, SNAPSHOT_BUDGET, bridge_send)
            };
            let ask = |call: &mcp::AskCall| -> mcp::AskReply {
                // A copy is priced here, on this connection's thread: which
                // conversation the pane holds is a fact about the whole
                // window, and reading its size is file work the window's
                // thread must not wait on.
                let mut call = call.clone();
                if let mcp::AskCall::Question(req) = &mut call {
                    if req.copy {
                        let bound = paneident::resolve(&fleet_facts(&snap.panes), &home);
                        req.price = Some(crate::askcopy::price(&bound, req.target));
                    }
                }
                ask_window(call, SNAPSHOT_BUDGET, bridge_send)
            };
            mcp::handle_line_asking(
                line,
                &snap,
                |p, n| tail_for(p, &snap.panes, n, &home),
                apply,
                search,
                open,
                ask,
            )
        }
        Err(RecvTimeoutError::Disconnected) | Err(RecvTimeoutError::Timeout) => {
            mcp::error_response(line, -32000, "terminal-delight UI not ready")
        }
    }
}

/// The reader loop: one request line in, one response line out (via the writer).
fn serve_stdio(
    out_tx: mpsc::Sender<String>,
    level: Arc<AtomicU8>,
    active: Arc<AtomicBool>,
    push: mpsc::Sender<bool>,
) {
    let stdin = std::io::stdin();
    let mut line = String::new();
    loop {
        line.clear();
        match stdin.read_line(&mut line) {
            Ok(0) | Err(_) => break, // EOF or broken pipe
            Ok(_) => {}
        }
        let req = line.trim();
        if req.is_empty() {
            continue;
        }

        // Transport-stateful, snapshot-independent bookkeeping.
        if let Some(sev) = mcp::log_level_from(req) {
            level.store(sev, Ordering::Relaxed);
            let _ = push.send(true);
        }
        if mcp::is_initialize(req) && !active.swap(true, Ordering::Relaxed) {
            let _ = push.send(true);
        }

        if let Some(resp) = respond(req) {
            if out_tx.send(resp).is_err() {
                break; // writer gone
            }
        }
    }
    let _ = push.send(false);
}

/// Resolve a pane's recent tool events by tailing its own transcript. Shared by
/// the request path (`pane_events`) and the push feed. Pure IO, off the main
/// thread; only ever sees panes the policy already marked exposed.
///
/// Takes the whole window, not just the pane being asked about: which
/// conversation a pane holds is a fact about the set — two panes may not hold
/// one — and asking pane by pane is what returned another agent's tool calls
/// under the pid you asked for (#564, and the duplicate session ids in
/// `list_panes` that made it look like a display bug).
///
/// A pane whose conversation cannot be evidenced returns no events, which is
/// the honest answer and a different one from "this agent has run no tools".
fn tail_for(
    p: &mcp::PaneInfo,
    fleet: &[mcp::PaneInfo],
    limit: usize,
    home: &std::path::Path,
) -> Vec<mcp::ToolEvent> {
    match paneident::certain(&fleet_facts(fleet), home).get(&p.pid) {
        Some(path) => mcp_tail::tail_tool_events(path, limit),
        None => vec![],
    }
}

/// Give each agent pane the conversation it is proven to hold: its lasting
/// name, which a verb about another agent can be given instead of a pid. Only
/// a certain bond names an agent. A guess (the last conversation spoken into in
/// a shared directory) is where an agent probably is, and a prompt aimed by one
/// would land on the wrong agent. A pane already named, by its sleep record,
/// keeps that name.
fn stamp_agents(panes: &mut [mcp::PaneInfo], bound: &HashMap<u32, paneident::Bound>) {
    for p in panes.iter_mut().filter(|p| p.agent.is_none()) {
        p.agent = bound
            .get(&p.pid)
            .filter(|b| b.is_certain())
            .map(|b| b.session_id.clone());
    }
}

/// Every agent pane in a snapshot, as the resolver wants them.
fn fleet_facts(panes: &[mcp::PaneInfo]) -> Vec<paneident::PaneFacts> {
    panes
        .iter()
        .filter(|p| p.is_agent)
        .map(|p| paneident::PaneFacts {
            shell_pid: p.pid,
            mode: p.mode.clone(),
            cwd: p.cwd.clone(),
            resume: p.session.clone(),
        })
        .collect()
}

fn push_snapshots<'a>(
    demand: mpsc::Receiver<bool>,
    active: &'a AtomicBool,
    level: &'a AtomicU8,
    exposed: &'a AtomicBool,
) -> impl Iterator<Item = mcp::Snapshot> + 'a {
    std::iter::from_fn(move || loop {
        if !active.load(Ordering::Relaxed)
            || !exposed.load(Ordering::Relaxed)
            || level.load(Ordering::Relaxed) > mcp::log_severity("info")
        {
            if demand.recv() != Ok(true) {
                return None;
            }
            continue;
        }
        match demand.recv_timeout(Duration::from_secs(1)) {
            Ok(true) => continue,
            Ok(false) | Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let (tx, rx) = mpsc::channel();
        if !bridge_send(UiReq::Snapshot(mcp::SnapshotFor::Push, tx)) {
            return None;
        }
        if let Ok(snap) = rx.recv_timeout(SNAPSHOT_BUDGET) {
            return Some(snap);
        }
    })
}

/// The push feed: each periodic snapshot is tailed and diffed into
/// `notifications/message`. Exits when the bridge drops `snap_rx` (window gone)
/// or the writer disappears.
fn notify_loop(
    snapshots: impl IntoIterator<Item = mcp::Snapshot>,
    out_tx: mpsc::Sender<String>,
    level: Arc<AtomicU8>,
    active: Arc<AtomicBool>,
    home: std::path::PathBuf,
) {
    let mut watcher = mcp::Watcher::default();
    for snap in snapshots {
        // Don't push before the client handshakes, if the client raised the log
        // level past info, or if exposure/events are off.
        if !active.load(Ordering::Relaxed)
            || level.load(Ordering::Relaxed) > mcp::log_severity("info")
            || !(snap.config.enabled && snap.config.events)
        {
            continue;
        }
        // One resolution for the whole snapshot, then a tail per pane: the
        // binding is a property of the set, and recomputing it per pane would
        // also re-walk every transcript in every project directory.
        let bound = paneident::certain(&fleet_facts(&snap.panes), &home);
        let mut tailed: HashMap<u32, Vec<mcp::ToolEvent>> = HashMap::new();
        // Pushed events reach every connection at once, so each pane carries
        // the reach an agent nobody can name gets: a seated pane is not pushed.
        let pushable: Vec<mcp::PaneInfo> = snap
            .panes
            .iter()
            .map(|p| mcp::PaneInfo {
                reach: Some(crate::threshing_floor::anonymous_reach(
                    &snap.config,
                    &p.party(),
                )),
                ..p.clone()
            })
            .collect();
        for p in pushable
            .iter()
            .filter(|p| p.is_agent && p.reach >= Some(crate::threshing_floor::Reach::Read))
        {
            let events = match bound.get(&p.pid) {
                Some(path) => mcp_tail::tail_tool_events(path, PUSH_TAIL),
                None => vec![],
            };
            tailed.insert(p.pid, events);
        }
        for n in watcher.diff(&pushable, &tailed) {
            if out_tx.send(mcp::encode_notification(&n)).is_err() {
                return; // writer gone
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An ask the window never got to in time is answered "unanswered", and
    /// the window, reaching it later, drops it without acting (issue #1577:
    /// the caller was told "not in this window" and the team started anyway).
    #[test]
    fn an_ask_the_caller_gave_up_on_is_never_acted_on() {
        use crate::threshing_floor::Refusal;
        let parked = std::sync::Mutex::new(None);
        let answer = ask_window(
            mcp::AskCall::Answer {
                caller_pane: 1,
                ask_id: crate::threshing_floor::AskId(1),
            },
            Duration::from_millis(10),
            |req| {
                *parked.lock().unwrap() = Some(req);
                true
            },
        );
        assert_eq!(answer, mcp::AskReply::Refused(Refusal::Unanswered));
        let Some(UiReq::Ask(_, claim, reply)) = parked.lock().unwrap().take() else {
            panic!("the ask was sent");
        };
        let mut acted = false;
        let late = serve_ask(&claim, || {
            acted = true;
            mcp::AskReply::Refused(Refusal::NoLine)
        });
        assert!(late.is_none() && !acted, "the window dropped it unread");
        drop(reply);
    }

    /// The other side of the race: a window that took the ask up before the
    /// caller's patience ran out is waited for, and its answer is the one the
    /// caller gets, not a refusal that disagrees with what it did.
    #[test]
    fn an_ask_the_window_took_up_is_answered_with_what_it_did() {
        use crate::threshing_floor::Refusal;
        let done = mcp::AskReply::Refused(Refusal::PromptBusy);
        let window = std::sync::Mutex::new(None);
        let answer = ask_window(
            mcp::AskCall::Answer {
                caller_pane: 1,
                ask_id: crate::threshing_floor::AskId(1),
            },
            Duration::from_millis(10),
            |req| {
                let UiReq::Ask(_, claim, reply) = req else {
                    unreachable!()
                };
                let done = done.clone();
                *window.lock().unwrap() = Some(thread::spawn(move || {
                    let answer = serve_ask(&claim, || {
                        // Taken at once, answered long after the budget.
                        thread::sleep(Duration::from_millis(80));
                        done
                    });
                    let _ = reply.send(answer.expect("taken before the caller gave up"));
                }));
                true
            },
        );
        assert_eq!(answer, done);
        let late = window.lock().unwrap().take();
        if let Some(t) = late {
            t.join().unwrap();
        }
    }

    /// A change and an open the caller was told did not happen are dropped too.
    /// Only asks had this: a busy window told an agent "not ready" about a
    /// colour change or a document, then did it anyway some seconds later.
    #[test]
    fn a_change_or_an_open_the_caller_gave_up_on_is_never_carried_out() {
        let parked = std::sync::Mutex::new(Vec::new());
        let park = |req| {
            parked.lock().unwrap().push(req);
            true
        };
        let soon = Duration::from_millis(10);
        let update = (mcp::Target::Outer, mcp::ConfigPatch::default());
        let changed = apply_in_window(&[update], soon, park);
        let why = changed[0].1.as_ref().unwrap_err();
        assert!(why.contains("nothing was changed"), "{why}");
        let request = mcp::OpenRequest {
            pid: 1,
            target: mcp::Opening::Side(crate::flyout::Target::File {
                path: "/tmp/a.md".into(),
            }),
            placement: mcp::Placement::Side,
        };
        let opened = open_in_window(&request, soon, park).unwrap_err();
        assert!(opened.contains("was not opened"), "{opened}");

        let parked = parked.into_inner().unwrap();
        assert_eq!(parked.len(), 2, "both reached the window's queue");
        for req in parked {
            let (UiReq::Apply(_, claim, _) | UiReq::Open(_, claim, _)) = req else {
                panic!("a change and an open were sent");
            };
            assert_eq!(serve_ask(&claim, || "acted"), None);
        }
    }

    /// An open the window took up but never finished answering has an end, and
    /// is not reported as one that did not happen.
    #[test]
    fn an_open_still_under_way_says_so() {
        let kept = std::sync::Mutex::new(None);
        let short = Duration::from_millis(10);
        let answer = await_window::<String>(short, Some(short), |claim, tx| {
            assert!(claim.take(), "the window took it up");
            *kept.lock().unwrap() = Some(tx);
            true
        });
        assert_eq!(answer, Err(NoAnswer::StillWorking));
    }

    /// A window that answers inside the budget is simply answered, and a
    /// window that is not there at all is "gone", as before.
    #[test]
    fn an_ask_answered_in_time_or_not_sent_reads_as_before() {
        use crate::threshing_floor::Refusal;
        let call = mcp::AskCall::Answer {
            caller_pane: 1,
            ask_id: crate::threshing_floor::AskId(1),
        };
        let answer = ask_window(call.clone(), Duration::from_secs(5), |req| {
            let UiReq::Ask(_, claim, reply) = req else {
                unreachable!()
            };
            let _ =
                reply.send(serve_ask(&claim, || mcp::AskReply::Refused(Refusal::NoLine)).unwrap());
            true
        });
        assert_eq!(answer, mcp::AskReply::Refused(Refusal::NoLine));
        let answer = ask_window(call, Duration::from_secs(5), |_| false);
        assert_eq!(answer, mcp::AskReply::Refused(Refusal::Gone));
    }

    /// The case the issue asks for, on a real window: a `start_team` the
    /// caller gave up on reaches the window late and no team is queued or
    /// started. The control, the same request still awaited, is decided.
    #[gpui::test]
    fn a_start_team_the_caller_gave_up_on_starts_no_team(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _other) = crate::threshing_floor_view::floor_test_fixture(cx);
        let spec = crate::team::parse(
            &serde_json::json!({
                "name": "late crew",
                "project": std::env::temp_dir(),
                "agents": [{ "role": "review", "harness": "codex" }]
            }),
            None,
        )
        .expect("a well-formed team");
        let call = mcp::AskCall::Team {
            caller_pane: 10,
            spec,
        };
        let tabs_before = ws.update(cx, |ws, cx| {
            ws.mcp.enabled = true;
            ws.mcp.team = true;
            let lead = ws
                .threshing_floor_seat_leaf(crate::threshing_floor::SeatId(100), cx)
                .expect("the lead's pane");
            ws.team_promote(&lead, true, cx);
            ws.tabs.len()
        });
        let gave_up = Claim::default();
        assert!(gave_up.abandon(), "the caller's budget ran out first");
        ws.update(cx, |ws, cx| {
            let late = serve_ask(&gave_up, || ws.ask_bridge(&call, cx));
            assert!(late.is_none(), "the window dropped it");
            assert_eq!(ws.team.queued(), 0, "and queued no team");
        });
        cx.update(|w, cx| ws.update(cx, |ws, cx| ws.team_drain(w, cx)));
        ws.update(cx, |ws, _| {
            assert_eq!(ws.tabs.len(), tabs_before, "nothing started")
        });
        // The control: the same request, still awaited, reaches the decision.
        let awaited = Claim::default();
        ws.update(cx, |ws, cx| {
            let answer = serve_ask(&awaited, || ws.ask_bridge(&call, cx));
            assert!(
                matches!(answer, Some(mcp::AskReply::Said(_))),
                "the window answers in words: {answer:?}"
            );
        });
    }

    /// #1503 on a real window: closing a worker's pane marks the line to it as
    /// lost in the snapshot agents are answered from, and bringing the pane
    /// back from the trash mends it.
    #[gpui::test]
    fn closing_a_workers_pane_loses_the_line_and_reopening_it_mends_it(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::threshing_floor::{Rung, SeatId};
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _other) = crate::threshing_floor_view::floor_test_fixture(cx);
        let (lead, worker) = (SeatId(100), SeatId(101));
        let lost = |ws: &gpui::Entity<Workspace>, cx: &mut gpui::VisualTestContext| {
            ws.update(cx, |ws, cx| snapshot_of(ws, cx).lost.noticed(lead, worker))
        };
        let pane = ws.update(cx, |ws, cx| {
            ws.chart.draw(lead, worker, Rung::Prompt);
            ws.threshing_floor_seat_leaf(worker, cx)
                .expect("the worker's pane")
        });
        assert_eq!(lost(&ws, cx), None, "both panes are here");
        cx.update(|w, cx| ws.update(cx, |ws, cx| ws.close_pane(pane.entity_id(), w, cx)));
        let at = lost(&ws, cx);
        assert!(matches!(at, Some(Some(_))), "lost while it ran: {at:?}");
        assert!(cx.update(|w, cx| ws.update(cx, |ws, cx| ws.reopen_newest(w, cx))));
        assert_eq!(lost(&ws, cx), None, "the pane is back with its seat");
    }

    /// Claude Code's per-project transcript-dir slug (mirrors session.rs).
    fn slug(cwd: &str) -> String {
        cwd.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    }

    fn agent_snapshot(pid: u32, cwd: &str) -> mcp::Snapshot {
        mcp::Snapshot {
            config: mcp::McpConfig {
                enabled: true,
                expose: mcp::Expose::AgentsOnly,
                events: true,
                writable: false,
                team: false,
                reader: false,
            },
            panes: vec![mcp::PaneInfo {
                project: None,
                state: None,
                tab: 0,
                title: "work".into(),
                mode: "CLAUDE".into(),
                is_agent: true,
                pid,
                pane_id: Some(1),
                cwd: Some(cwd.into()),
                session: Some("claude --resume x".into()),
                tool: None,
                note: None,
                reach: None,
                access: crate::threshing_floor::AgentAccess::Open,
                seat: None,
                name: None,
                agent: None,
                dormancy: None,
                cache: None,
                grade: mcp::GradeReport::default(),
            }],
            outer_grade: mcp::GradeReport::default(),
            instance: Some(mcp::Instance {
                session: "1".into(),
                window: 99,
                build: Some("td-test".into()),
            }),
            caller: None,
            peer_in_pane: false,
            peer_over_ssh: None,
            peer_under_claude_daemon: false,
            far_door_local: false,
            engineering: vec![],
            coordination: None,
            engineering_allowed: false,
            documents: vec![],
            chart: crate::threshing_floor::Chart::default(),
            lost: crate::threshing_floor::LostLines::default(),
            orgs: crate::threshing_floor::Orgs::default(),
            promoted: Default::default(),
            moved: vec![],
            far: vec![],
        }
    }

    fn append_tool_use(path: &std::path::Path, tool: &str, summary: &str) {
        let line = format!(
            r#"{{"type":"assistant","timestamp":"ts-{summary}","message":{{"content":[{{"type":"tool_use","name":"{tool}","input":{{"command":"{summary}"}}}}]}}}}"#
        );
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }

    /// One pushed line, or a failure that says which one never came.
    ///
    /// A bare `recv()` here is a HANG rather than a test failure: a change that
    /// stops the feed leaves the whole suite sitting on a channel with 1327
    /// green tests above it and no result line, which is exactly how this one
    /// wedged a run while a resolver change was being written. Waiting has to
    /// have an end, and the end has to name what it was waiting for.
    fn next(rx: &mpsc::Receiver<String>, waiting_for: &str) -> String {
        rx.recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("no push arrived; expected {waiting_for}"))
    }

    /// A pid no process can have.
    ///
    /// Linux caps pids at `/proc/sys/kernel/pid_max`, which is at most 2^22 on
    /// this architecture, so nothing above it ever has a `/proc` entry. The test
    /// pane below needs that: a pane whose agent CANNOT be read is the one case
    /// where [`crate::paneident`] falls back to the pane's own resume line, and
    /// a pid that merely happens to be free on the machine running the suite is
    /// not the same thing. This test used 4242 and passed here for a year and
    /// failed in CI the first time it ran there, because a busy runner had a
    /// process sitting on it.
    const NO_SUCH_PID: u32 = u32::MAX - 1;

    /// End-to-end push feed over a REAL transcript file (no gpui): first sight
    /// announces the agent without replaying history, and a tool call written
    /// afterwards is pushed as a `notifications/message`. The barrier (reading
    /// the first notification) guarantees the bookmark is set before we append,
    /// so this is deterministic — no sleeps.
    #[test]
    fn push_feed_announces_then_streams_new_tool_calls() {
        let home = std::env::temp_dir().join(format!("td-push-{}", std::process::id()));
        let cwd = "/w/push-x";
        let proj = home.join(".claude/projects").join(slug(cwd));
        std::fs::create_dir_all(&proj).unwrap();
        // Named for the pane's session id ("claude --resume x") so the tailer
        // resolves it by the fd-accurate id, not newest-by-mtime.
        let transcript = proj.join("x.jsonl");
        append_tool_use(&transcript, "Bash", "first"); // pre-existing history

        let (snap_tx, snap_rx) = mpsc::channel::<mcp::Snapshot>();
        let (out_tx, out_rx) = mpsc::channel::<String>();
        let level = Arc::new(AtomicU8::new(mcp::log_severity("info")));
        let active = Arc::new(AtomicBool::new(true)); // pretend the client handshaked
        let h = home.clone();
        let handle = thread::spawn(move || notify_loop(snap_rx, out_tx, level, active, h));

        // 1st poll: first sight ⇒ agent_appeared, history NOT replayed.
        snap_tx.send(agent_snapshot(NO_SUCH_PID, cwd)).unwrap();
        let first: serde_json::Value =
            serde_json::from_str(&next(&out_rx, "agent_appeared")).unwrap();
        assert_eq!(first["method"], "notifications/message");
        assert_eq!(first["params"]["data"]["event"], "agent_appeared");
        assert_eq!(first["params"]["data"]["pid"], NO_SUCH_PID);

        // A new tool call lands, then the next poll arrives → it is pushed.
        append_tool_use(&transcript, "Edit", "second");
        snap_tx.send(agent_snapshot(NO_SUCH_PID, cwd)).unwrap();
        let second: serde_json::Value = serde_json::from_str(&next(&out_rx, "tool_call")).unwrap();
        assert_eq!(second["params"]["data"]["event"], "tool_call");
        assert_eq!(second["params"]["data"]["tool"], "Edit");
        assert_eq!(second["params"]["data"]["summary"], "second");

        drop(snap_tx); // ends the loop cleanly
        handle.join().unwrap();
        std::fs::remove_dir_all(&home).ok();
    }

    /// The feed stays silent until the client has handshaked (active=false).
    #[test]
    fn push_feed_is_silent_before_handshake() {
        let home = std::env::temp_dir().join(format!("td-push-silent-{}", std::process::id()));
        let cwd = "/w/silent";
        let proj = home.join(".claude/projects").join(slug(cwd));
        std::fs::create_dir_all(&proj).unwrap();
        append_tool_use(&proj.join("s.jsonl"), "Bash", "x");

        let (snap_tx, snap_rx) = mpsc::channel::<mcp::Snapshot>();
        let (out_tx, out_rx) = mpsc::channel::<String>();
        let level = Arc::new(AtomicU8::new(mcp::log_severity("info")));
        let active = Arc::new(AtomicBool::new(false)); // NOT handshaked
        let h = home.clone();
        let handle = thread::spawn(move || notify_loop(snap_rx, out_tx, level, active, h));

        snap_tx.send(agent_snapshot(7, cwd)).unwrap();
        drop(snap_tx);
        handle.join().unwrap();
        assert!(
            out_rx.recv().is_err(),
            "nothing should be pushed before initialize"
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// Only a proven binding names an agent. A guessed one (the last
    /// conversation spoken into, in a directory several agents share) would
    /// aim a prompt at whichever agent spoke last, so it names nothing; and a
    /// pane its sleep record already named keeps that name.
    #[test]
    fn only_a_certain_binding_gives_an_agent_its_name() {
        use crate::paneident::Bound;
        use crate::vitals::Bond;
        let pane = |pid: u32, agent: Option<&str>| mcp::PaneInfo {
            pid,
            agent: agent.map(String::from),
            ..agent_snapshot(pid, "/w").panes[0].clone()
        };
        let mut panes = vec![pane(1, None), pane(2, None), pane(3, Some("asleep-conv"))];
        let bound = |id: &str, bond| Bound {
            session_id: id.into(),
            path: format!("/t/{id}.jsonl").into(),
            bond,
        };
        let map: HashMap<u32, Bound> = [
            (1, bound("declared-conv", Bond::Declared)),
            (2, bound("guessed-conv", Bond::Guess)),
            (3, bound("other-conv", Bond::Declared)),
        ]
        .into_iter()
        .collect();
        stamp_agents(&mut panes, &map);
        let names: Vec<Option<&str>> = panes.iter().map(|p| p.agent.as_deref()).collect();
        assert_eq!(names, [Some("declared-conv"), None, Some("asleep-conv")]);
    }

    /// The relay's reading, over a real process tree: a peer whose parent was
    /// started as Claude Code's background host is read as under the daemon
    /// when it has no pane, and a caller placed in a pane is not (issue 1542).
    #[test]
    fn a_peer_below_claude_daemons_host_is_read_as_under_it_only_without_a_pane() {
        use std::os::unix::process::CommandExt;
        // `claude bg-pty-host …`, as the daemon names it, with a child: the
        // child plays the relay, the shell the host above it.
        let mut host = std::process::Command::new("/bin/sh")
            .arg0("claude")
            .args([
                "-c",
                "sleep 30 & echo $!; wait",
                "bg-pty-host",
                "--bg-pty-host",
                "/tmp/s",
            ])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("start a stand-in");
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(host.stdout.take().expect("stdout")),
            &mut line,
        )
        .expect("the child's pid");
        let relay: u32 = line.trim().parse().expect("a pid");
        // The shell prints the pid before that child has become `sleep`, and
        // until then the child carries the host's own arguments, which would
        // answer every reading below without a walk. Wait for it to be itself.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let relay_args = loop {
            let args = std::fs::read_to_string(format!("/proc/{relay}/cmdline"));
            let is_sleep = args.as_ref().is_ok_and(|a| a.starts_with("sleep\0"));
            if is_sleep || std::time::Instant::now() > deadline {
                break args;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        let ancestry: Vec<u32> = crate::ctl::peer_ancestry(Some(relay)).collect();
        let unplaced = mcp::Caller {
            session: "s".into(),
            pane: None,
        };
        let placed = mcp::Caller {
            session: "s".into(),
            pane: Some(3),
        };
        let anonymous = under_claude_daemon(false, None, &ancestry);
        let located = under_claude_daemon(false, Some(&unplaced), &ancestry);
        let in_a_pane = under_claude_daemon(false, Some(&placed), &ancestry);
        // The same relay with nothing above it: not this test's own ancestry,
        // which really does pass through the daemon when an agent it hosts
        // runs the tests.
        let elsewhere = under_claude_daemon(false, None, &[relay]);
        let _ = std::process::Command::new("kill")
            .arg(relay.to_string())
            .status();
        let _ = host.kill();
        let _ = host.wait();
        assert!(
            relay_args.as_ref().is_ok_and(|a| a.starts_with("sleep\0")),
            "the relay never became `sleep`: {relay_args:?}"
        );
        assert!(
            ancestry.contains(&host.id()),
            "the walk never reached the stand-in: {ancestry:?}"
        );
        assert!(
            anonymous && located,
            "an unplaced caller under the daemon was not read as under it"
        );
        assert!(
            !in_a_pane,
            "a caller placed in a pane was read as under the daemon"
        );
        assert!(!elsewhere, "a peer under no daemon was read as under one");
    }
}
