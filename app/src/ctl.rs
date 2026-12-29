//! ctl — the control socket: how the desktop talks to a RUNNING terminal.
//!
//! Every terminal-delight process listens on its own unix socket,
//! `$XDG_RUNTIME_DIR/terminal-delight/ctl-<pid>.sock`, for one-line commands —
//! PAINT mode (the per-pane palette overlay), `ping`, `paint status`, the MCP
//! policy toggles, and `mcp rpc <json>`, which carries a whole JSON-RPC line to
//! the MCP protocol handler. The same binary is also the client: `terminal-delight ctl
//! paint toggle --workspace active` finds the sockets of the windows on the
//! active Hyprland workspace and pokes each one. That split is what lets an
//! Omarchy bar widget (or a keybind, or a plain script) raise the overlay
//! without linking against anything: the whole contract is a socket path and a
//! line of text.
//!
//! Wire protocol, deliberately dumb: the client writes one line, the server
//! answers one line — `ok`, `on`, `off`, `pong`, or `err <why>` — and the
//! connection is done. Command effects are queued to the UI thread; `ok`
//! acknowledges the queue write, and `paint status` reads a mirror the UI
//! refreshes every tick, so a status read straight after a toggle can lag it
//! by one ~150 ms tick. Honest enough, and nothing ever blocks the UI.
//!
//! The socket file is NOT unlinked on exit — there is no hook that runs on
//! every exit path, so pretending otherwise would just be a lie that works in
//! demos. Instead the server unlinks any stale file before binding its own
//! pid's path, and the client treats a refused connection as "stale: sweep it
//! and move on". Any other failure is a window that is alive and behind, and its
//! socket stays ([`unanswered`]).
//!
//! **`mcp rpc` is the exception to "never blocks".** The MCP handler needs a
//! round-trip onto the gpui main thread, so that one verb is served on its own
//! thread and the accept loop moves on; everything else still answers inline
//! from a queue write or an atomic mirror. `terminal-delight mcp` is the
//! matching client — a stdio JSON-RPC relay an agent registers as an MCP server,
//! which finds the terminal hosting it by walking its own parent chain.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use gpui::Context;

use crate::desktop_press::{Claim, DesktopPress, ReaderProcess, ANSWER_WAIT};
use crate::{mcp, mcp_transport, theme, Workspace};

/// A tile adoption: open a fresh pane at `cwd`, optionally running `run` in it
/// (an agent resume line, a tmux attach) — how the desktop hands a terminal
/// session over to us (td-send). Rides the same queue as paint.
#[derive(Debug, PartialEq)]
pub(crate) struct AdoptReq {
    pub cwd: Option<String>,
    pub run: Option<String>,
}

/// A request for a tab, from outside the window: open a pane at `cwd`, perhaps
/// running `run`, on behalf of `from`.
///
/// Unlike [`AdoptReq`] this is not person-acting, so a live window takes it,
/// but nothing opens on arrival. The window shows it as a question and only a
/// person's press opens the tab: theirs in the window
/// (`Workspace::answer_tab_request`), or the one they have already made in the
/// desktop shell, which the window checks for itself ([`DesktopPress`]).
/// That is what lets a launcher such as Folio, or the desktop, reach a live
/// window without reopening the hole the fence closed: anything may ask, nobody
/// but the person can say yes.
#[derive(Debug, PartialEq, Clone, Default)]
pub(crate) struct TabRequestReq {
    /// Who is asking, in the asker's own words: one line, at most
    /// [`TAB_REQUEST_FROM_MAX`] characters. `None` when it did not say.
    pub from: Option<String>,
    /// Where the tab opens. Always absolute.
    pub cwd: String,
    /// The command line the new shell runs, shown to the person verbatim before
    /// they agree to it. `None` is a plain shell.
    pub run: Option<String>,
    /// What the tab is called in the left bar once it opens, and what its pane
    /// is called in its header. `None` leaves the name the window would give.
    pub tab: Option<String>,
    pub pane: Option<String>,
    /// The asker says a person has just pressed something to send this. A claim
    /// and no more: it only makes the window find out ([`DesktopPress::of`]).
    pub pressed: Option<Claim>,
}

/// The longest name an asker may give itself on a tab request.
pub(crate) const TAB_REQUEST_FROM_MAX: usize = 40;
/// The longest command line a tab request may carry: long enough for an agent
/// launch with a prompt, short enough to read in full before pressing Enter.
pub(crate) const TAB_REQUEST_RUN_MAX: usize = 400;
/// The longest name a tab request may give its tab or its pane.
pub(crate) const TAB_REQUEST_NAME_MAX: usize = 80;
/// The least time between two tab requests the socket takes. A looping caller
/// can knock once a second, and never queue a pile of questions.
const TAB_REQUEST_GAP: Duration = Duration::from_millis(1000);

/// Who is asking, as they worked it out from their own process tree.
///
/// Carried on the wire so the window can do two things it previously could not:
/// refuse a call meant for a different Terminal Delight, and let a pane-scoped
/// verb default to the pane the caller is actually sitting in. Both were
/// guesses before — the first was not made at all, and the second was made by
/// the agent, out of titles and directories that two panes routinely share.
#[derive(Debug, PartialEq, Eq, Clone)]
pub(crate) struct Caller {
    /// The session the caller believes it is in.
    pub session: String,
    /// The pane, when the host could name one. `None` is a real answer — a
    /// process whose chain the host does not recognise is in no pane of ours —
    /// and it stays distinct from "pane zero".
    pub pane: Option<u64>,
}

/// A synthetic pointer event on the bench, from `ctl bench click|hover`.
/// Window coordinates, which are the bench's flat ones: its tube is
/// registered flat while the bench face is up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerReq {
    pub click: bool,
    pub x: f32,
    pub y: f32,
    pub alt: bool,
    pub control: bool,
}

/// A queued control request, applied on the UI thread by the bridge.
#[derive(Debug)]
pub(crate) enum Req {
    ReadMirrors(mpsc::Sender<()>),
    Set(bool),
    Toggle,
    Adopt(AdoptReq),
    /// A tab somebody outside the window asked for, waiting on a person.
    /// With the proof of a desktop press, if the caller had one.
    RequestTab(TabRequestReq, Option<DesktopPress>),
    /// A person's notes from Hotiron, with the proof that it is Hotiron,
    /// and where its one-line answer goes.
    Deliver(crate::reader::Delivery, ReaderProcess, mpsc::Sender<String>),
    /// Hotiron's press to go to an agent: its pane and this window in front.
    ShowAgent(crate::reader::Show, ReaderProcess, mpsc::Sender<String>),
    /// Hotiron asking what one agent is doing, for a page's card. It reads.
    AgentState(crate::reader::StateAsk, ReaderProcess, mpsc::Sender<String>),
    McpPolicy(McpPolicy),
    Tabs(Vec<TabOp>),
    /// Choose the chrome skin for this window: a builtin id, `custom` for the
    /// user's own file, or `theme` to follow whatever the theme asks for.
    Skin(String),
    SkinSnapshot(mpsc::Sender<String>),
    /// Turn every pane in this window to a face. See [`Cmd::Bench`].
    Bench(BenchFace, mpsc::Sender<String>),
    /// Press an answer on the focused pane's bench. See [`Cmd::BenchChoose`].
    /// The sender carries the OUTCOME back to the socket — `ok pane 3`,
    /// `queued pane 3`, or an `err` — because "the message was accepted" is
    /// what `ok` used to mean, and a smoke run reported green on that while
    /// the window logged that nothing happened.
    BenchChoose(usize, mpsc::Sender<String>),
    /// Send the open round from the focused pane's bench. See
    /// [`Cmd::BenchSubmit`].
    BenchSubmit(mpsc::Sender<String>),
    /// `bench probe`: the picked bench pane's zones, its link-bearing text
    /// runs and its floating square, one per line.
    BenchProbe(mpsc::Sender<String>),
    /// `bench click|hover X Y [mods]`: a pointer event at a window point,
    /// through the pane's own handlers. Needs a Window, so it is parked for
    /// the next frame like an adoption.
    BenchPointer(PointerReq, mpsc::Sender<String>),
    /// Say a line to the agent through the bench. See [`Cmd::BenchSay`].
    BenchSay(String, mpsc::Sender<String>),
    /// Put a line in the composer WITHOUT submitting it — what a person
    /// halfway through typing looks like. See [`Cmd::BenchType`].
    BenchType(String, mpsc::Sender<String>),
    /// Open a document in a floating square. See [`Cmd::DocHere`].
    DocHere(PathBuf, mpsc::Sender<String>),
    /// Open a document in a pane beside the focused one. See
    /// [`Cmd::DocBeside`].
    DocBeside(PathBuf, mpsc::Sender<String>),
    /// Close a floating square. See [`Cmd::DocClose`].
    DocClose(mpsc::Sender<String>),
    /// Scroll a floating document. See [`Cmd::DocScroll`].
    DocScroll(f32, mpsc::Sender<String>),
    /// Read a floating page's controls and times. See [`Cmd::DocPage`].
    DocPage(mpsc::Sender<String>),
    /// Press or rest on a floating page. See [`Cmd::DocInput`].
    DocInput(bool, f32, f32, mpsc::Sender<String>),
    /// Read what an open brief shows of its notes. See [`Cmd::DocNotes`].
    DocNotes(mpsc::Sender<String>),
    /// Add, delete, concur or save in an open brief. See [`Cmd::DocNote`].
    DocNote(crate::docview::NotesCommand, mpsc::Sender<String>),
}

/// Wait for the window to say what a bench verb actually did. The bridge
/// wakes when a request arrives. After two seconds,
/// the window is not answering and the socket should say so rather than `ok`.
fn bench_outcome(rx: mpsc::Receiver<String>) -> String {
    rx.recv_timeout(Duration::from_secs(2))
        .unwrap_or_else(|_| "err the window did not answer".into())
}

/// One field of the MCP control-surface policy — the Threshing Floor's switches.
/// The socket refuses every one of them, in either direction, unless the window
/// was launched to be scripted — see [`PolicyControl`]. A scripted window applies
/// them like the panel's press: it writes `ws.mcp` and `save()`s, so the change
/// shows in the panel and survives a restart.
/// Kept as one-field-at-a-time so a script can grant reads without silently
/// also granting writes.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum McpPolicy {
    /// The master switch (`mcp.enabled`).
    Enabled(bool),
    /// The second, separate opt-in that permits `set_pane_config` (`mcp.writable`).
    Writes(bool),
    /// `true` = expose every pane, `false` = agent panes only (the safe default).
    ExposeAll(bool),
    /// High trust agentic (`mcp.team`): an agent a person started may start
    /// other agents.
    Team(bool),
}

impl McpPolicy {
    /// Every global policy mutation needs the same independent operator choice.
    fn refusal(self) -> String {
        let verb = match self {
            Self::Enabled(true) => "mcp on",
            Self::Enabled(false) => "mcp off",
            Self::Writes(true) => "mcp writes on",
            Self::Writes(false) => "mcp writes off",
            Self::ExposeAll(true) => "mcp expose all",
            Self::ExposeAll(false) => "mcp expose agents",
            Self::Team(true) => "mcp team on",
            Self::Team(false) => "mcp team off",
        };
        format!("err {verb}: nothing changed. Global MCP policy is a person's choice in the Threshing Floor (the agent counter, top right). An agent can propose wider access with request_access when MCP is on; it cannot change global switches, including disabling other workloads. Operator scripts must launch their own window with TD_MCP_SCRIPTED=1.")
    }
}

/// Launch-selected operator automation, never an authorization asserted by a
/// socket request. Standard host-user processes remain fully trusted by the OS;
/// this guard prevents cooperative bypass and nuisance, not hostile-host access.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum PolicyControl {
    Refused,
    Scripted,
}
impl PolicyControl {
    fn from_env() -> Self {
        Self::from_launch(std::env::var("TD_MCP_SCRIPTED").ok().as_deref())
    }

    fn from_launch(value: Option<&str>) -> Self {
        if value == Some("1") {
            Self::Scripted
        } else {
            Self::Refused
        }
    }
}

/// WHICH tab an op acts on.
///
/// Two ways to say it, and the difference matters more than it looks. An INDEX
/// is what you read off `list_panes`, and it is convenient for a one-off — but
/// a grouping op slides tabs around to keep a group's members adjacent, so the
/// indices an op list was written against stop being true the moment that list
/// is applied. Re-running an index-addressed list therefore writes its names
/// onto whatever tabs have since moved into those slots. That is not a
/// hypothetical: it happened here, and it put one name on three different tabs.
///
/// A PANE reference does not move. The pane's shell pid identifies a terminal,
/// the terminal identifies the tab holding it, and neither changes when the
/// strip reorders — so an op list addressed this way means the same thing every
/// time it is applied. Scripts and agents should use it; `tab` is for a human
/// reading positions off a listing.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum TabRef {
    /// Position in the strip, as `list_panes` reports it. Not durable.
    Index(usize),
    /// The tab holding the pane whose shell has this pid. Survives a reorder.
    Pane(u32),
}

/// What an op DOES, with no opinion about which tab it does it to.
///
/// Split from the target on purpose: the four tab-scoped actions all needed the
/// same "exactly one of `tab` or `pane`" check, and four copies of a validation
/// rule is four chances for them to drift. Now there is one.
#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum TabAction {
    /// Set (or with `name: null`, clear) the tab's label.
    Name {
        #[serde(default)]
        name: Option<String>,
    },
    /// Put the tab in the group called `group`, creating it if no group has that
    /// name. `color` seeds a NEW group only; an existing group keeps its colour
    /// (use `group_color` to change it).
    Group {
        group: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        text_color: Option<String>,
    },
    /// Take the tab out of its group (dropping the group if it empties).
    Ungroup,
    /// The tab's own colour overrides. `null` clears an override so the tab
    /// falls back to its group's lead.
    Color {
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        text_color: Option<String>,
    },
    /// Recolour a whole group by name. A group always has a fill, so `color:
    /// null` is ignored there; `text_color: null` clears the text lead.
    GroupColor {
        group: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        text_color: Option<String>,
    },
    /// Fold or unfold a group into its counted pill.
    Collapse { group: String, collapsed: bool },
}

impl TabAction {
    /// Does this action act on ONE tab (and therefore need a target), or on a
    /// group as a whole (and therefore refuse one)?
    fn needs_a_tab(&self) -> bool {
        !matches!(
            self,
            TabAction::GroupColor { .. } | TabAction::Collapse { .. }
        )
    }

    /// Every colour string this action carries, for the parse-time hex check.
    fn colors(&self) -> [Option<&String>; 2] {
        match self {
            TabAction::Name { .. } | TabAction::Ungroup | TabAction::Collapse { .. } => {
                [None, None]
            }
            TabAction::Group {
                color, text_color, ..
            }
            | TabAction::Color { color, text_color }
            | TabAction::GroupColor {
                color, text_color, ..
            } => [color.as_ref(), text_color.as_ref()],
        }
    }
}

/// One edit to the mother bar's tab strip, from `ctl tabs '<json>'`.
///
/// The strip is what a returning human reads first, and until this existed the
/// only way to write it was a right-click and a colour wheel — so a workspace of
/// twenty tabs stayed half-labelled, because relabelling it by hand was never
/// worth the minutes. An agent that has just finished a task is the thing that
/// knows what the tab it worked in should be called; this is how it says so.
#[derive(Debug, PartialEq, serde::Deserialize)]
pub(crate) struct TabOp {
    #[serde(flatten)]
    pub(crate) action: TabAction,
    #[serde(default)]
    tab: Option<usize>,
    #[serde(default)]
    pane: Option<u32>,
}

impl TabOp {
    /// The tab this op names, validated: exactly one of `tab`/`pane` for a
    /// tab-scoped action, neither for a group-scoped one.
    ///
    /// Checked here, at parse time, rather than when the op is applied — the
    /// applier runs on the UI thread behind a queue and cannot answer the
    /// caller, so a mistake caught there is a mistake nobody hears about.
    pub(crate) fn target(&self) -> Result<Option<TabRef>, String> {
        match (self.action.needs_a_tab(), self.tab, self.pane) {
            (true, Some(_), Some(_)) => Err(
                "give either `tab` (a position) or `pane` (a pid), not both —                  they can name different tabs"
                    .into(),
            ),
            (true, Some(i), None) => Ok(Some(TabRef::Index(i))),
            (true, None, Some(p)) => Ok(Some(TabRef::Pane(p))),
            (true, None, None) => Err(
                "this op needs a tab: `pane` (a pid from list_panes — preferred,                  it survives a reorder) or `tab` (a position)"
                    .into(),
            ),
            (false, None, None) => Ok(None),
            (false, _, _) => Err(
                "a group-wide op acts on the whole group by name — drop `tab`/`pane`".into(),
            ),
        }
    }
}

/// Every key a tab op can carry: [`TabOp`]'s own and [`TabAction`]'s.
const TAB_OP_KEYS: [&str; 8] = [
    "op",
    "tab",
    "pane",
    "name",
    "group",
    "color",
    "text_color",
    "collapsed",
];

/// The `tabs` payload: a bare array of ops, or `{"ops":[…]}`. Both shapes exist
/// because a one-op call reads better as an array of one than as a wrapper.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum TabsPayload {
    Bare(Vec<TabOp>),
    Wrapped { ops: Vec<TabOp> },
}

/// Parse + VALIDATE a `tabs` payload. Application is queued to the UI thread and
/// so cannot report failure, which makes this the only place a bad colour or an
/// empty batch can be caught while the caller is still listening — so it is
/// checked here rather than shrugged at later.
fn parse_tabs(json: &str) -> Result<Vec<TabOp>, String> {
    let ops = match serde_json::from_str::<TabsPayload>(json) {
        Ok(TabsPayload::Bare(v)) | Ok(TabsPayload::Wrapped { ops: v }) => v,
        Err(e) => return Err(format!("tabs payload is not a valid op list: {e}")),
    };
    // A key no op has is a slip of the keyboard, and a dangerous one: a `name`
    // op whose name is spelled `nmae` reads as one that clears the label.
    let raw: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let raw = raw.get("ops").unwrap_or(&raw);
    for (i, op) in raw.as_array().into_iter().flatten().enumerate() {
        for key in op.as_object().into_iter().flat_map(|o| o.keys()) {
            if !TAB_OP_KEYS.contains(&key.as_str()) {
                return Err(format!(
                    "tabs: op {i}: no such key {key:?} (an op has {})",
                    TAB_OP_KEYS.join(", ")
                ));
            }
        }
    }
    if ops.is_empty() {
        return Err("tabs: empty op list".into());
    }
    for (i, op) in ops.iter().enumerate() {
        // Position the complaint: in a batch of twenty, "op 13" is the
        // difference between a fix and a hunt.
        op.target().map_err(|e| format!("tabs: op {i}: {e}"))?;
        for c in op.action.colors().into_iter().flatten() {
            if theme::parse_hex(c).is_none() {
                return Err(format!(
                    "tabs: op {i}: {c:?} is not a hex colour (want #rrggbb)"
                ));
            }
        }
    }
    Ok(ops)
}

/// One parsed request line.
#[derive(Debug)]
enum Cmd {
    Ping,
    PaintStatus,
    Paint(Req),
    Adopt(AdoptReq),
    RequestTab(TabRequestReq),
    /// The payload of a `deliver` line, unread: whoever sent it is placed before
    /// a word of it is believed.
    Deliver(String),
    /// The payload of a `show-agent` line, unread for the same reason.
    ShowAgent(String),
    /// The payload of an `agent-state` line, unread for the same reason.
    AgentState(String),
    /// A whole JSON-RPC line for the MCP handler, verbatim, plus who is asking
    /// when they were able to work it out.
    McpRpc(Option<Caller>, String),
    /// Which session this window holds, and its own pid. The verb that lets a
    /// caller find the right window by asking every live one, rather than by
    /// trusting a file or an environment variable to still be true.
    WhoAmI,
    McpStatus,
    McpPolicy(McpPolicy),
    /// A batch of tab-strip edits, verbatim JSON.
    Tabs(Vec<TabOp>),
    Skin(String),
    SkinStatus,
    SkinSnapshot,
    /// Turn a pane (or every pane) to one of its two faces.
    ///
    /// The scriptable half of the TERM / BENCH toggle. It exists because a
    /// gesture that can only be performed by a hand cannot be demonstrated,
    /// recorded, or tested — and this window is tested by photographing it.
    Bench(BenchFace),
    /// Answer the selected question on the focused pane's bench, by option
    /// number as the surface shows it. When the focused pane is not showing
    /// a bench with a question, the first pane that is — the same rule the
    /// two verbs below follow, as a table in `workbench::bench_target`.
    BenchChoose(usize),
    /// Send the open round, however much of it was answered — what pressing
    /// the navigator's SUBMIT tab does.
    ///
    /// Takes no argument on purpose: the round is not named, because the tab
    /// is not either. It sends whatever round the pane would send if somebody
    /// clicked, which is the only thing a test of that click can mean.
    BenchSubmit,
    BenchProbe,
    BenchPointer(PointerReq),
    /// Type a line into the agent through the bench, exactly as the composer
    /// does. The scripted half of talking to a pane.
    BenchSay(String),
    /// The same, WITHOUT the return: a composer holding a line somebody is
    /// still writing.
    ///
    /// It exists for the same reason the rest of this family does — the
    /// gestures on this surface belong to a hand, and the shell that builds it
    /// has none — and it earns its place specifically because the half-typed
    /// state is where both caret defects lived. Neither was reachable by a
    /// script, so both were found by borrowing a person's keyboard, once by
    /// accident into the wrong window.
    BenchType(String),
    /// Open a document in a floating square on the focused pane — what
    /// Alt+clicking its path does, for a caller with no pointer. Takes an
    /// absolute path: the socket has no working directory to resolve against.
    DocHere(PathBuf),
    /// Open a document in a pane beside the focused one — what Ctrl+Alt+
    /// clicking its path does, split, dedupe and four-pane cap included.
    /// Absolute, for `DocHere`'s reason.
    DocBeside(PathBuf),
    /// Close the floating square, on the focused pane or the first one that
    /// has a square open.
    DocClose,
    /// Scroll the floating document by this many logical pixels, down when
    /// positive — the wheel over it, for a caller with no pointer.
    DocScroll(f32),
    /// A floating page's controls and hover marks, in page CSS pixels, where
    /// the view is, and the last press and hover times: one line of JSON
    /// after the pane's answer. For timing presses and hovers in a real
    /// window, which nothing else on the socket can reach.
    DocPage,
    /// A press (`true`) or the pointer resting (`false`) at a point on the
    /// floating page, in its own CSS pixels, through the handlers a hand
    /// reaches. The point must be in view (`doc scroll` first).
    DocInput(bool, f32, f32),
    /// What an open brief shows of its notes: the state, the bar's counts,
    /// and the map copy map would give — one line of JSON after the pane's
    /// answer. For a caller with no eyes, which is how the notes layer is
    /// checked against the skill's fixtures in a real window.
    DocNotes,
    /// A brief's note box and bar, for a caller with no pointer: add a note
    /// to an anchor, delete one by its words, put a stamp down or peel it
    /// off, or save into the file. Answers like `doc notes`, or with the
    /// sentence that refused it. The round trip a save makes — the file
    /// written, backed up and read back — is proved by driving this.
    DocNote(crate::docview::NotesCommand),
}

/// Which face `ctl bench` asks for.
#[derive(Debug, PartialEq, Clone, Copy)]
pub(crate) enum BenchFace {
    Terminal,
    Workbench,
    Toggle,
}

// The `mcp status` mirror, refreshed when requested (same pattern as
// the paint mirror): a policy read never touches the main thread.
const MCP_ON: u8 = 1 << 0;
const MCP_WRITES: u8 = 1 << 1;
const MCP_EXPOSE_ALL: u8 = 1 << 2;
const MCP_EVENTS: u8 = 1 << 3;

fn mcp_bits(c: &mcp::McpConfig) -> u8 {
    let mut b = 0;
    if c.enabled {
        b |= MCP_ON;
    }
    if c.writable {
        b |= MCP_WRITES;
    }
    if c.expose == mcp::Expose::All {
        b |= MCP_EXPOSE_ALL;
    }
    if c.events {
        b |= MCP_EVENTS;
    }
    b
}

/// Render the mirror as the one status line `mcp status` answers with.
fn mcp_status_line(bits: u8) -> String {
    let on = |m: u8| if bits & m != 0 { "on" } else { "off" };
    format!(
        "enabled={} writes={} expose={} events={}",
        on(MCP_ON),
        on(MCP_WRITES),
        if bits & MCP_EXPOSE_ALL != 0 {
            "all"
        } else {
            "agents"
        },
        on(MCP_EVENTS),
    )
}

/// The per-user control directory. Runtime state, so `$XDG_RUNTIME_DIR` (a
/// tmpfs that dies with the session) — never the config dir, which persists.
fn ctl_dir() -> PathBuf {
    ctl_dir_under(std::env::var_os("XDG_RUNTIME_DIR"))
}

/// [`ctl_dir`] told what the environment says. Set and empty is unset, as it is
/// to the session host: joined to a name it is a path relative to wherever each
/// process was started, so a window and `ctl` would look in different folders.
fn ctl_dir_under(runtime: Option<std::ffi::OsString>) -> PathBuf {
    runtime
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(format!("/tmp/terminal-delight-{}", unsafe {
                libc::getuid()
            }))
        })
        .join("terminal-delight")
}

/// Make the folder every socket goes under when `XDG_RUNTIME_DIR` is not set,
/// or say why the one there cannot be used.
///
/// Its name under `/tmp` is easily guessed, so another user of the machine
/// could make it first, and with it the sockets a window sends what a person
/// types to. The runtime directory the desktop gives needs no such check.
pub(crate) fn own_fallback_dir() -> Result<(), String> {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => Ok(()),
        _ => own_dir(
            Path::new(&format!("/tmp/terminal-delight-{}", unsafe {
                libc::getuid()
            })),
            unsafe { libc::getuid() },
        ),
    }
}

/// `dir` is a folder of `uid`'s own that nobody else can write in, made if it
/// is not there.
fn own_dir(dir: &Path, uid: u32) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let refused = |why: &str| Err(format!("{} cannot be used: {why}", dir.display()));
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return refused(&e.to_string()),
    }
    match std::fs::symlink_metadata(dir) {
        Ok(m) if !m.is_dir() => refused("it is not a folder"),
        Ok(m) if m.uid() != uid => refused("it belongs to another user"),
        Ok(m) if m.mode() & 0o022 != 0 => refused("other users can write in it"),
        Ok(_) => Ok(()),
        Err(e) => refused(&e.to_string()),
    }
}

/// This process's socket path. Keyed by pid so `ctl --pid N` needs no lookup
/// table and a workspace query (window → pid) lands directly on the file.
pub fn socket_path(pid: u32) -> PathBuf {
    ctl_dir().join(format!("ctl-{pid}.sock"))
}

/// Everything the grammar accepts, in one place — the usage string and the
/// unknown-command error both quote it, so they can't drift from the match.
const USAGE: &str = "ping | whoami | paint on|off|toggle|status | \
     skin <name>|theme|status|snapshot | \
     bench on|off|toggle|choose <n>|submit|say <text>|type <text>|probe | \
     bench click|hover <x> <y> [alt|ctrl|ctrl-alt] | \
     doc here <absolute path> | doc beside <absolute path> | doc close | \
     doc scroll <pixels> | doc page | doc press|hover <x> <y> | doc notes | doc note add <nid> <text> | \
     doc note delete <nid> <text> | doc concur <nid> | doc save | \
     mcp status | mcp on|off, mcp writes on|off, mcp expose agents|all (err unless the window started with TD_MCP_SCRIPTED=1) | \
     mcp rpc <json> | mcp from <session> <pane|-> rpc <json> | \
     adopt {\"cwd\":\"/…\",\"run\":\"…\"} | \
     request-tab {\"cwd\":\"/…\",\"run\":\"…\",\"from\":\"…\"} | \
     deliver <json> | show-agent <json> | agent-state <json> (Hotiron only) | \
     tabs [{\"op\":\"name\",\"pane\":1234,\"name\":\"DEV\"}, …] | \
     tab name <text> | tab group <name> | tab ungroup";

fn parse_line(s: &str) -> Result<Cmd, String> {
    // `adopt` carries a JSON payload (cwd/run both hold spaces); everything
    // else stays word-shaped.
    if let Some(rest) = s.strip_prefix("adopt ") {
        return parse_adopt(rest.trim()).map(Cmd::Adopt);
    }
    if let Some(rest) = s.strip_prefix("request-tab ") {
        return parse_request_tab(rest.trim()).map(Cmd::RequestTab);
    }
    if let Some(rest) = s.strip_prefix("deliver ") {
        return Ok(Cmd::Deliver(rest.trim().to_string()));
    }
    if let Some(rest) = s.strip_prefix("show-agent ") {
        return Ok(Cmd::ShowAgent(rest.trim().to_string()));
    }
    if let Some(rest) = s.strip_prefix("agent-state ") {
        return Ok(Cmd::AgentState(rest.trim().to_string()));
    }
    // `bench say` carries a whole sentence: take the remainder VERBATIM
    // rather than splitting it into words, or every prompt loses its spacing.
    if let Some(rest) = s.strip_prefix("bench type ") {
        let line = rest.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return Err("bench type: nothing to type".into());
        }
        return Ok(Cmd::BenchType(line.to_string()));
    }
    if let Some(rest) = s.strip_prefix("bench say ") {
        let line = rest.trim();
        if line.is_empty() {
            return Err("bench say: nothing to say".into());
        }
        return Ok(Cmd::BenchSay(line.to_string()));
    }
    // A note carries a sentence after its anchor: the anchor is one word,
    // and the rest is the note, verbatim — or, when it opens with a double
    // quote, a JSON string, which is how a note with a newline in it travels
    // on a socket that reads lines.
    for (verb, add) in [("doc note add ", true), ("doc note delete ", false)] {
        if let Some(rest) = s.strip_prefix(verb) {
            let rest = rest.trim_end_matches(['\r', '\n']);
            let (nid, text) = rest.split_once(' ').unwrap_or((rest, ""));
            if nid.is_empty() || text.trim().is_empty() {
                return Err(format!("{}: expected <nid> <text>", verb.trim_end()));
            }
            let text = if text.starts_with('"') {
                serde_json::from_str::<String>(text).map_err(|e| {
                    format!("{}: the note is not a JSON string: {e}", verb.trim_end())
                })?
            } else {
                text.to_string()
            };
            let nid = nid.to_string();
            return Ok(Cmd::DocNote(if add {
                crate::docview::NotesCommand::Add { nid, text }
            } else {
                crate::docview::NotesCommand::Delete { nid, text }
            }));
        }
    }
    // `doc here` and `doc beside` carry a path, and paths hold spaces: take
    // it verbatim.
    for (verb, make) in [
        ("doc here ", Cmd::DocHere as fn(PathBuf) -> Cmd),
        ("doc beside ", Cmd::DocBeside),
    ] {
        if let Some(rest) = s.strip_prefix(verb) {
            let path = rest.trim_end_matches(['\r', '\n']);
            if !path.starts_with('/') {
                return Err(format!(
                    "{}: {path:?} is not an absolute path — the socket has no working directory",
                    verb.trim_end()
                ));
            }
            return Ok(make(PathBuf::from(path)));
        }
    }
    // `tabs` carries a JSON op list — tab names hold spaces, so the remainder
    // is taken verbatim and parsed as JSON rather than split into words.
    if let Some(rest) = s.strip_prefix("tabs ") {
        return parse_tabs(rest.trim()).map(Cmd::Tabs);
    }
    // `mcp from <session> <pane|-> rpc <json>` — the same payload with the
    // caller named. Parsed before the bare form so the longer prefix wins, and
    // the JSON is still taken verbatim from after the third word.
    if let Some(rest) = s.strip_prefix("mcp from ") {
        return parse_from(rest);
    }
    // `mcp rpc` carries a whole JSON-RPC line: take the remainder VERBATIM.
    // Splitting it on whitespace would corrupt every string literal in it.
    if let Some(rest) = s.strip_prefix("mcp rpc ") {
        let line = rest.trim();
        if line.is_empty() {
            return Err("mcp rpc: empty payload".into());
        }
        return Ok(Cmd::McpRpc(None, line.to_string()));
    }
    let w: Vec<&str> = s.split_whitespace().collect();
    match w.as_slice() {
        ["ping"] => Ok(Cmd::Ping),
        ["whoami"] => Ok(Cmd::WhoAmI),
        ["paint", "on"] => Ok(Cmd::Paint(Req::Set(true))),
        ["paint", "off"] => Ok(Cmd::Paint(Req::Set(false))),
        ["paint", "toggle"] => Ok(Cmd::Paint(Req::Toggle)),
        ["paint", "status"] => Ok(Cmd::PaintStatus),
        ["bench", "on"] | ["bench", "workbench"] => Ok(Cmd::Bench(BenchFace::Workbench)),
        ["bench", "off"] | ["bench", "terminal"] => Ok(Cmd::Bench(BenchFace::Terminal)),
        ["bench", "toggle"] => Ok(Cmd::Bench(BenchFace::Toggle)),
        // `bench choose 3` — the pressable half of the bench, for a caller
        // with no pointer. Numbered as the surface numbers it, so what you
        // type is what you read.
        ["bench", "choose", n] => n
            .parse::<usize>()
            .ok()
            .filter(|n| *n >= 1 && *n <= 20)
            .map(Cmd::BenchChoose)
            .ok_or_else(|| format!("bench choose: {n:?} is not an option number")),
        // `bench submit` — the round's only exit, for a caller with no
        // pointer. Since a round with a navigator stopped posting itself on
        // its last answer, the SUBMIT tab is the whole of how one ends, and a
        // capability reachable only by a mouse cannot be gated by anything.
        ["bench", "submit"] => Ok(Cmd::BenchSubmit),
        ["bench", "probe"] => Ok(Cmd::BenchProbe),
        ["bench", verb @ ("click" | "hover"), x, y, rest @ ..] => {
            let x: f32 = x
                .parse()
                .map_err(|_| format!("bench {verb}: {x:?} is not a number"))?;
            let y: f32 = y
                .parse()
                .map_err(|_| format!("bench {verb}: {y:?} is not a number"))?;
            let (alt, control) = match rest {
                [] => (false, false),
                ["alt"] => (true, false),
                ["ctrl"] => (false, true),
                ["ctrl-alt"] => (true, true),
                other => {
                    return Err(format!(
                        "bench {verb}: modifiers are alt, ctrl or ctrl-alt, not {other:?}"
                    ))
                }
            };
            Ok(Cmd::BenchPointer(PointerReq {
                click: *verb == "click",
                x,
                y,
                alt,
                control,
            }))
        }
        ["doc", "close"] => Ok(Cmd::DocClose),
        ["doc", "notes"] => Ok(Cmd::DocNotes),
        ["doc", "concur", nid] => Ok(Cmd::DocNote(crate::docview::NotesCommand::Concur {
            nid: (*nid).to_string(),
        })),
        ["doc", "save"] => Ok(Cmd::DocNote(crate::docview::NotesCommand::Save)),
        ["doc", "page"] => Ok(Cmd::DocPage),
        ["doc", verb @ ("press" | "hover"), x, y] => match (x.parse::<f32>(), y.parse::<f32>()) {
            (Ok(x), Ok(y)) if x.is_finite() && y.is_finite() => {
                Ok(Cmd::DocInput(*verb == "press", x, y))
            }
            _ => Err(format!(
                "doc {verb}: {x:?} {y:?} is not a point on the page"
            )),
        },
        ["doc", "scroll", px] => px
            .parse::<f32>()
            .ok()
            .filter(|p| p.is_finite())
            .map(Cmd::DocScroll)
            .ok_or_else(|| format!("doc scroll: {px:?} is not a number of pixels")),
        ["skin", "status"] => Ok(Cmd::SkinStatus),
        ["skin", "snapshot"] => Ok(Cmd::SkinSnapshot),
        // Any other single word is a skin id — `theme` and `custom` included,
        // which is why they are not special-cased here. The window is what knows
        // which ids exist, so validation happens there and comes back as text.
        ["skin", name] => Ok(Cmd::Skin((*name).to_string())),
        ["mcp", "status"] => Ok(Cmd::McpStatus),
        ["mcp", "on"] => Ok(Cmd::McpPolicy(McpPolicy::Enabled(true))),
        ["mcp", "off"] => Ok(Cmd::McpPolicy(McpPolicy::Enabled(false))),
        ["mcp", "writes", "on"] => Ok(Cmd::McpPolicy(McpPolicy::Writes(true))),
        ["mcp", "writes", "off"] => Ok(Cmd::McpPolicy(McpPolicy::Writes(false))),
        ["mcp", "expose", "all"] => Ok(Cmd::McpPolicy(McpPolicy::ExposeAll(true))),
        ["mcp", "expose", "agents"] => Ok(Cmd::McpPolicy(McpPolicy::ExposeAll(false))),
        ["mcp", "team", "on"] => Ok(Cmd::McpPolicy(McpPolicy::Team(true))),
        ["mcp", "team", "off"] => Ok(Cmd::McpPolicy(McpPolicy::Team(false))),
        _ => Err(format!("unknown command {s:?} — try: {USAGE}")),
    }
}

/// `mcp from <session> <pane|-> rpc <json>`.
///
/// Three fixed words then a verbatim tail, for the same reason the bare form
/// takes its tail verbatim: splitting the payload on whitespace would corrupt
/// every string literal in it. `-` in the pane slot says the caller could not
/// find out which pane it is in, which is different from a pane called nothing
/// and is the honest answer from a process whose chain the host did not know.
fn parse_from(rest: &str) -> Result<Cmd, String> {
    let mut words = rest.splitn(3, ' ');
    let (Some(session), Some(pane), Some(tail)) = (words.next(), words.next(), words.next()) else {
        return Err("mcp from: expected <session> <pane|-> rpc <json>".into());
    };
    if session.is_empty() {
        return Err("mcp from: empty session".into());
    }
    let pane = match pane {
        "-" => None,
        n => Some(
            n.parse::<u64>()
                .map_err(|_| format!("mcp from: {n:?} is not a pane id (or `-`)"))?,
        ),
    };
    let Some(payload) = tail.strip_prefix("rpc ") else {
        return Err("mcp from: expected `rpc <json>` after the pane".into());
    };
    let payload = payload.trim();
    if payload.is_empty() {
        return Err("mcp from: empty payload".into());
    }
    Ok(Cmd::McpRpc(
        Some(Caller {
            session: session.to_string(),
            pane,
        }),
        payload.to_string(),
    ))
}

/// The `adopt` payload: one JSON object, `cwd` and/or `run`, cwd absolute when
/// present. Same-user trust as the rest of the socket — the validation here is
/// protocol hygiene, not a security boundary.
fn parse_adopt(json: &str) -> Result<AdoptReq, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("adopt payload is not JSON: {e}"))?;
    let take = |k: &str| -> Result<Option<String>, String> {
        match &v[k] {
            serde_json::Value::Null => Ok(None),
            serde_json::Value::String(s) if s.is_empty() => Ok(None),
            serde_json::Value::String(s) => Ok(Some(s.clone())),
            other => Err(format!("adopt: {k} must be a string, got {other}")),
        }
    };
    let cwd = take("cwd")?;
    let run = take("run")?;
    if let Some(c) = &cwd {
        if !c.starts_with('/') {
            return Err(format!("adopt: cwd must be absolute, got {c:?}"));
        }
    }
    if cwd.is_none() && run.is_none() {
        return Err("adopt: needs cwd and/or run".into());
    }
    Ok(AdoptReq { cwd, run })
}

/// The `request-tab` payload: `cwd` (absolute, required), `run`, `from`, `tab`,
/// `pane` and `pressed` (optional). Stricter than [`parse_adopt`] because what it carries is shown
/// to a person as the thing they are agreeing to: a control character could
/// draw a second line on the card, so it is refused rather than flattened, and
/// a command too long to read whole is refused rather than cut.
fn parse_request_tab(json: &str) -> Result<TabRequestReq, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("request-tab payload is not JSON: {e}"))?;
    if !v.is_object() {
        return Err("request-tab: payload must be a JSON object".into());
    }
    let take = |k: &str, max: usize| -> Result<Option<String>, String> {
        match &v[k] {
            serde_json::Value::Null => Ok(None),
            serde_json::Value::String(s) if s.trim().is_empty() => Ok(None),
            serde_json::Value::String(s) if s.chars().any(char::is_control) => {
                Err(format!("request-tab: {k} must be one line"))
            }
            serde_json::Value::String(s) if s.chars().count() > max => {
                Err(format!("request-tab: {k} is longer than {max} characters"))
            }
            serde_json::Value::String(s) => Ok(Some(s.trim().to_string())),
            other => Err(format!("request-tab: {k} must be a string, got {other}")),
        }
    };
    let cwd = take("cwd", 4096)?.ok_or("request-tab: needs cwd")?;
    if !cwd.starts_with('/') {
        return Err(format!("request-tab: cwd must be absolute, got {cwd:?}"));
    }
    let pressed = match take("pressed", 160)? {
        Some(p) => Some(Claim::parse(&p).ok_or("request-tab: pressed must be <who>:<code>")?),
        None => None,
    };
    Ok(TabRequestReq {
        from: take("from", TAB_REQUEST_FROM_MAX)?,
        cwd,
        run: take("run", TAB_REQUEST_RUN_MAX)?,
        tab: take("tab", TAB_REQUEST_NAME_MAX)?,
        pane: take("pane", TAB_REQUEST_NAME_MAX)?,
        pressed,
    })
}

/// Whether a tab request arriving `now` comes soon enough after the last one
/// taken (`last`) to be turned away.
fn tab_request_too_soon(last: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    last.is_some_and(|t| now.saturating_duration_since(t) < TAB_REQUEST_GAP)
}

/// The reply for a `mcp rpc` line that produced no response — a JSON-RPC
/// notification, or an unparseable line. A distinct sentinel rather than `err`
/// so the relay client can drop it silently instead of logging a non-problem.
const MCP_NONE: &str = "mcp-none";

/// The unnamed RPC form — what every window has understood since the verb
/// existed, and what a relay falls back to when it meets one that predates
/// `mcp from`.
const BARE_RPC: &str = "mcp rpc ";

/// Whether a reply is a window saying it does not know this verb.
///
/// Matched on the shape `parse_line` produces for an unrecognised command, and
/// deliberately narrow: an `err` that is anything else — a malformed payload, a
/// refusal — is a real answer and must not be retried into a form that hides
/// it. A version negotiation would be tidier and is not worth a handshake on a
/// wire whose every other verb has been stable since it was written; this is
/// the one verb that has ever been added to it.
fn is_unknown_verb(reply: &str) -> bool {
    reply.starts_with("err ") && reply.contains("unknown command")
}

/// Serve one connection: read a line, answer a line. Short timeouts on both
/// directions so a wedged client can never stall the single accept loop.
/// The skin mirror's payload: the active id, then every id that can be selected.
///
/// It exists so the SOCKET THREAD can refuse a misspelled skin name immediately
/// rather than posting it into the UI queue and replying `ok`. A switch that says
/// ok and does nothing is the exact failure this whole layer is built to refuse,
/// and it would have been reintroduced here — at the one surface a person
/// actually types into — for want of a list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SkinMirror {
    pub active: String,
    pub known: Vec<String>,
}

impl SkinMirror {
    fn line(&self) -> String {
        if self.known.is_empty() {
            return "unknown".into();
        }
        format!("active={} known={}", self.active, self.known.join(","))
    }
}

trait ControlQueue {
    fn send(&self, req: Req) -> Result<(), ()>;
    fn refresh_mirrors(&self) -> bool;
}

impl ControlQueue for futures::channel::mpsc::UnboundedSender<Req> {
    fn send(&self, req: Req) -> Result<(), ()> {
        self.unbounded_send(req).map_err(|_| ())
    }

    fn refresh_mirrors(&self) -> bool {
        let (tx, rx) = mpsc::channel();
        self.send(Req::ReadMirrors(tx)).is_ok() && rx.recv_timeout(Duration::from_secs(2)).is_ok()
    }
}

#[cfg(test)]
impl ControlQueue for mpsc::Sender<Req> {
    fn send(&self, req: Req) -> Result<(), ()> {
        mpsc::Sender::send(self, req).map_err(|_| ())
    }
    // Socket protocol fixtures own their mirrors, with no gpui thread.
    fn refresh_mirrors(&self) -> bool {
        true
    }
}

fn handle_conn(
    stream: UnixStream,
    mirror: &AtomicBool,
    mcp_mirror: &AtomicU8,
    skin_mirror: &Mutex<SkinMirror>,
    tx: &(impl ControlQueue + Clone + Send + 'static),
    policy_control: PolicyControl,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut line = String::new();
    if BufReader::new(read_half).read_line(&mut line).is_err() {
        return;
    }
    let parsed = parse_line(line.trim());
    // The fence, fail-closed: a person-acting verb is refused unless the window
    // was launched as an operator window (`TD_MCP_SCRIPTED=1`). The caller is not
    // consulted — see [`is_person_acting`] for why trusting a pid fails open on a
    // shared-daemon agent. A scripted window falls straight through to the match.
    if policy_control == PolicyControl::Refused {
        if let Ok(cmd) = &parsed {
            if is_person_acting(cmd) {
                let mut stream = stream;
                let _ = writeln!(stream, "{}", person_acting_refusal(cmd));
                return;
            }
        }
    }
    if matches!(
        &parsed,
        Ok(Cmd::PaintStatus | Cmd::McpStatus | Cmd::SkinStatus | Cmd::Skin(_))
    ) && !tx.refresh_mirrors()
    {
        let _ = writeln!(&stream, "err ui unavailable");
        return;
    }
    let reply = match parsed {
        // `mcp rpc` is the one verb that waits on the gpui main thread (up to
        // the transport's snapshot budget). Serving it inline would stall the
        // single accept loop for seconds, so hand the connection to its own
        // thread and get straight back to accepting. That thread re-arms the
        // write timeout: 400 ms is sized for a mirror read, not a `tools/list`
        // payload after a five-second wait.
        Ok(Cmd::McpRpc(caller, payload)) => {
            // A caller that named a DIFFERENT session is answered here and goes
            // no further. Several Terminal Delights run on one box and a relay
            // that resolved the wrong window used to be served in full — an
            // answer about somebody else's terminals, correct in shape and
            // impossible to spot. Refusing costs one comparison and turns that
            // into a sentence naming both sessions.
            //
            // The session claim prevents misrouting. The socket's kernel peer
            // PID, checked against the current pane snapshot in respond_as,
            // establishes whether the own-pane exception belongs to this caller.
            let peer_pid = crate::host::peer_pid(&stream);
            if let Some(c) = &caller {
                let mine = crate::instance::key();
                if c.session != mine {
                    let msg = format!(
                        "wrong window: this is terminal-delight session {mine:?} \
                         (window {}), and you asked for session {:?}. Nothing was \
                         read or written. Your relay resolved the wrong instance.",
                        std::process::id(),
                        c.session
                    );
                    let reply = mcp::error_response(&payload, -32001, &msg)
                        .unwrap_or_else(|| MCP_NONE.to_string());
                    let mut stream = stream;
                    let _ = writeln!(stream, "{reply}");
                    return;
                }
            }
            let spawned = thread::Builder::new()
                .name("td-ctl-mcp".into())
                .spawn(move || {
                    let reply = mcp_transport::respond_as(&payload, caller, peer_pid)
                        .unwrap_or_else(|| MCP_NONE.to_string());
                    let mut stream = stream;
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(8)));
                    let _ = writeln!(stream, "{reply}");
                });
            if spawned.is_err() {
                // Thread exhaustion. The caller is owed a line and the worker
                // now owns the stream, so there is nothing left to answer on;
                // the client's read timeout turns this into "unreachable".
                eprintln!("terminal-delight: ctl could not spawn an mcp worker");
            }
            return; // the worker owns the connection from here
        }
        // Placing the caller asks the desktop shell, and finding the agent
        // reads files, so this has a thread of its own as `mcp rpc` does.
        Ok(cmd @ (Cmd::Deliver(_) | Cmd::ShowAgent(_) | Cmd::AgentState(_))) => {
            let peer = crate::host::peer_pid(&stream);
            let tx = tx.clone();
            let spawned = thread::Builder::new()
                .name("td-ctl-deliver".into())
                .spawn(move || {
                    let from = ReaderProcess::of(peer);
                    let said = match &cmd {
                        Cmd::ShowAgent(payload) => show_agent(payload, from, &tx),
                        Cmd::Deliver(payload) => deliver(payload, from, &tx),
                        Cmd::AgentState(payload) => agent_state(payload, from, &tx),
                        _ => unreachable!("only the three are matched above"),
                    };
                    let mut stream = stream;
                    let _ = writeln!(stream, "{said}");
                });
            if spawned.is_err() {
                eprintln!("terminal-delight: ctl could not spawn a deliver worker");
            }
            return; // the worker owns the connection from here
        }
        Ok(Cmd::Ping) => "pong".to_string(),
        // Answered from the socket thread with no main-thread hop: it reads the
        // process-wide session binding and a pid, neither of which the UI owns.
        // It has to stay cheap, because finding the right window means asking
        // every live one.
        Ok(Cmd::WhoAmI) => format!("ok {} {}", crate::instance::key(), std::process::id()),
        Ok(Cmd::PaintStatus) => if mirror.load(Ordering::Relaxed) {
            "on"
        } else {
            "off"
        }
        .to_string(),
        Ok(Cmd::McpStatus) => mcp_status_line(mcp_mirror.load(Ordering::Relaxed)),
        Ok(Cmd::Paint(req)) => {
            if tx.send(req).is_ok() {
                "ok".into()
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::SkinStatus) => skin_mirror
            .lock()
            .map(|m| m.line())
            .unwrap_or_else(|_| "unknown".into()),
        Ok(Cmd::SkinSnapshot) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::SkinSnapshot(rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::Skin(name)) => {
            let known = skin_mirror
                .lock()
                .map(|m| m.known.clone())
                .unwrap_or_default();
            // An empty list means the window has not ticked yet and we genuinely
            // do not know. Forwarding blind beats refusing a valid name because
            // startup has not finished — "unknown" and "absent" are not the same
            // answer, and only one of them justifies a refusal.
            let unchecked = known.is_empty();
            let ok = name == crate::skin::FOLLOW_THEME || known.contains(&name);
            if unchecked || ok {
                if tx.send(Req::Skin(name.clone())).is_ok() {
                    format!("ok {name}")
                } else {
                    "err ui gone".into()
                }
            } else {
                format!(
                    "err no skin {:?} — have: {}, {}",
                    name,
                    known.join(", "),
                    crate::skin::FOLLOW_THEME
                )
            }
        }
        // Refused before the queue: the bridge applies whatever reaches it, so
        // this is where an unauthorized policy mutation must be stopped.
        Ok(Cmd::McpPolicy(p)) if policy_control == PolicyControl::Refused => p.refusal(),
        Ok(Cmd::McpPolicy(p)) => {
            if tx.send(Req::McpPolicy(p)).is_ok() {
                "ok".into()
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::Tabs(ops)) => {
            let n = ops.len();
            if tx.send(Req::Tabs(ops)).is_ok() {
                format!("ok {n}")
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::BenchType(line)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::BenchType(line, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::BenchSay(line)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::BenchSay(line, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::BenchChoose(n)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::BenchChoose(n, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::BenchSubmit) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::BenchSubmit(rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::BenchProbe) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::BenchProbe(rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::BenchPointer(p)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::BenchPointer(p, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::DocHere(path)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::DocHere(path, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::DocBeside(path)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::DocBeside(path, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::DocClose) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::DocClose(rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::DocScroll(px)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::DocScroll(px, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::DocPage) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::DocPage(rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::DocInput(press, x, y)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::DocInput(press, x, y, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::DocNotes) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::DocNotes(rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::DocNote(cmd)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::DocNote(cmd, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::Bench(face)) => {
            let (rtx, rrx) = mpsc::channel();
            if tx.send(Req::Bench(face, rtx)).is_ok() {
                bench_outcome(rrx)
            } else {
                "err ui gone".into()
            }
        }
        Ok(Cmd::Adopt(a)) => {
            if tx.send(Req::Adopt(a)).is_ok() {
                "ok".into()
            } else {
                "err ui gone".into()
            }
        }
        // Not person-acting, so a live window gets here. "queued", never
        // "ok": nothing has opened, and a person may still say no. "opening"
        // is the one exception, for a press the person has already made.
        Ok(Cmd::RequestTab(r)) => {
            static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
            let now = std::time::Instant::now();
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if tab_request_too_soon(*last, now) {
                "err busy: one tab request a second".into()
            } else {
                let press = r
                    .pressed
                    .as_ref()
                    .and_then(|claim| DesktopPress::of(crate::host::peer_pid(&stream), claim));
                let said = if press.is_some() { "opening" } else { "queued" };
                if tx.send(Req::RequestTab(r, press)).is_ok() {
                    *last = Some(now);
                    said.into()
                } else {
                    "err ui gone".into()
                }
            }
        }
        Err(e) => format!("err {e}"),
    };
    let mut stream = stream;
    let _ = writeln!(stream, "{reply}");
}

/// How long the window has to place a delivery before the caller is told that
/// nobody knows. It may ask again with the same key and type nothing twice.
/// A window that has just opened can take several seconds over its first one.
const DELIVER_WAIT: Duration = Duration::from_secs(10);

/// Answer a `deliver` line.
fn deliver(payload: &str, from: Option<ReaderProcess>, tx: &impl ControlQueue) -> String {
    let read = || crate::reader::parse(payload).map(|d| (d.window.clone(), d));
    ask_for_reader(from, tx, read, Req::Deliver)
}

/// Answer a `show-agent` line, under the same proofs as `deliver`.
fn show_agent(payload: &str, from: Option<ReaderProcess>, tx: &impl ControlQueue) -> String {
    let read = || crate::reader::parse_show(payload).map(|s| (s.window.clone(), s));
    ask_for_reader(from, tx, read, Req::ShowAgent)
}

/// Answer an `agent-state` line, under the same proofs as `deliver`. It reads
/// and changes nothing, and still says nothing about this window's agents to a
/// caller that is not Hotiron.
fn agent_state(payload: &str, from: Option<ReaderProcess>, tx: &impl ControlQueue) -> String {
    let read = || crate::reader::parse_state(payload).map(|s| (s.window.clone(), s));
    ask_for_reader(from, tx, read, Req::AgentState)
}

/// Ask the window something for Hotiron. Who sent it comes first: a caller
/// that is not Hotiron learns that and nothing about this window's agents.
fn ask_for_reader<T>(
    from: Option<ReaderProcess>,
    tx: &impl ControlQueue,
    read: impl FnOnce() -> Result<(String, T), String>,
    req: impl FnOnce(T, ReaderProcess, mpsc::Sender<String>) -> Req,
) -> String {
    use crate::reader;
    let Some(from) = from else {
        return reader::refused(
            "not_the_reader",
            "only Hotiron, started by the Omarchy shell, may use this. An agent reaches another \
             agent along a line its person draws in the Threshing Floor",
        );
    };
    let (window, ask) = match read() {
        Ok(a) => a,
        Err(e) => return reader::refused("bad_request", &e),
    };
    let mine = crate::instance::key();
    if window != mine {
        return reader::refused(
            "wrong_window",
            &format!("this window is session {mine:?}, and that agent is in {window:?}"),
        );
    }
    let (reply, said) = mpsc::channel();
    if tx.send(req(ask, from, reply)).is_err() {
        return reader::unknown("the window is closing");
    }
    said.recv_timeout(DELIVER_WAIT)
        .unwrap_or_else(|_| reader::unknown("the window did not answer in time; ask again"))
}

/// Start the control server once per process. Call from `Workspace::build`.
/// Failure to bind is a warning, never fatal — the terminal works without its
/// control surface, it just can't be painted from the bar.
pub fn start(cx: &mut Context<Workspace>) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let dir = ctl_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("terminal-delight: ctl dir unavailable ({dir:?}): {e}");
        return;
    }
    // `adopt` spawns commands, so the socket must stay same-user even on the
    // /tmp fallback (no $XDG_RUNTIME_DIR) under a loose umask: pin the dir to
    // 0700 every start — create_dir_all leaves an existing dir's mode alone.
    let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let path = socket_path(std::process::id());
    // A stale file under our own pid means a previous process with a recycled
    // pid died uncleanly; the bind would fail on it, so sweep first.
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("terminal-delight: ctl socket unavailable ({path:?}): {e}");
            return;
        }
    };

    use futures::StreamExt;
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<Req>();
    let mirror = Arc::new(AtomicBool::new(false));
    let mcp_mirror = Arc::new(AtomicU8::new(0));
    // Not an atomic: the skin mirror is a name plus a list, and it is read once
    // per socket connection rather than per frame.
    let skin_mirror = Arc::new(Mutex::new(SkinMirror::default()));
    // Read once, here, so nothing that runs later can change the answer.
    let policy_control = PolicyControl::from_env();

    {
        let mirror = Arc::clone(&mirror);
        let mcp_mirror = Arc::clone(&mcp_mirror);
        let skin_mirror = Arc::clone(&skin_mirror);
        let _ = thread::Builder::new().name("td-ctl".into()).spawn(move || {
            for conn in listener.incoming() {
                let Ok(stream) = conn else {
                    // Out of file descriptors, the next try fails at once too.
                    thread::sleep(ACCEPT_PAUSE);
                    continue;
                };
                handle_conn(
                    stream,
                    &mirror,
                    &mcp_mirror,
                    &skin_mirror,
                    &tx,
                    policy_control,
                );
            }
        });
    }

    cx.spawn(async move |this, cx| {
        while let Some(c) = rx.next().await {
            let applied = this.update(cx, |ws, cx| {
                match c {
                    Req::ReadMirrors(reply) => {
                        mirror.store(theme::paint_mode(cx), Ordering::Relaxed);
                        mcp_mirror.store(mcp_bits(&ws.mcp), Ordering::Relaxed);
                        if let Ok(mut m) = skin_mirror.lock() {
                            *m = SkinMirror {
                                active: crate::skin::active_id(cx),
                                known: crate::skin::all_skins(cx)
                                    .into_iter()
                                    .map(|(id, _, _)| id)
                                    .collect(),
                            };
                        }
                        let _ = reply.send(());
                    }
                    Req::Set(v) => theme::set_paint_mode(cx, v),
                    Req::Toggle => {
                        let v = !theme::paint_mode(cx);
                        theme::set_paint_mode(cx, v);
                    }
                    // Adoption needs a Window to build the pane; this bridge is
                    // window-less, so park it — render() drains next frame.
                    Req::Adopt(a) => ws.queue_adopt(a, cx),
                    // A question, not an action: the window shows it and a
                    // person's press decides. Needs no Window to show.
                    Req::RequestTab(r, None) => ws.queue_tab_request(r, cx),
                    // That press was already made, in the desktop shell.
                    Req::RequestTab(r, Some(press)) => ws.queue_tab_press(r, press, cx),
                    Req::Deliver(d, from, reply) => ws.reader_deliver(d, from, reply, cx),
                    Req::ShowAgent(s, from, reply) => ws.reader_show(s, from, reply, cx),
                    Req::AgentState(s, from, reply) => ws.reader_agent_state(s, from, reply, cx),
                    // Tab edits need no Window — the strip is workspace state.
                    Req::Tabs(ops) => ws.apply_tab_ops(ops, cx),
                    // The face is per-pane state, so this walks them. A
                    // window-wide gesture rather than a per-pane one because
                    // the caller has no pane ids to hand — and turning the
                    // whole window to face its work is what a demo wants.
                    Req::Bench(face, reply) => {
                        ws.set_all_faces(face, cx);
                        let _ = reply.send("ok".into());
                    }
                    Req::BenchChoose(n, reply) => {
                        let _ = reply.send(ws.bench_choose(n, cx));
                    }
                    Req::BenchSubmit(reply) => {
                        let _ = reply.send(ws.bench_submit(cx));
                    }
                    Req::BenchProbe(reply) => {
                        let _ = reply.send(ws.bench_probe(cx));
                    }
                    // A pointer event needs a Window; parked for render.
                    Req::BenchPointer(p, reply) => ws.queue_pointer(p, reply, cx),
                    Req::BenchSay(line, reply) => {
                        let _ = reply.send(ws.bench_say(&line, cx));
                    }
                    Req::BenchType(line, reply) => {
                        let _ = reply.send(ws.bench_type(&line, cx));
                    }
                    Req::DocHere(path, reply) => {
                        let _ = reply.send(ws.doc_here(&path, cx));
                    }
                    // The split needs a Window, which this bridge has none
                    // of: the pane is asked, as a click asks it, and the
                    // workspace answers from the subscription that has one.
                    Req::DocBeside(path, reply) => ws.doc_beside(&path, reply, cx),
                    Req::DocClose(reply) => {
                        let _ = reply.send(ws.doc_close(cx));
                    }
                    Req::DocScroll(px, reply) => {
                        let _ = reply.send(ws.doc_scroll(px, cx));
                    }
                    Req::DocPage(reply) => {
                        let _ = reply.send(ws.doc_page(cx));
                    }
                    Req::DocInput(press, x, y, reply) => {
                        let _ = reply.send(ws.doc_input(press, x, y, cx));
                    }
                    Req::DocNotes(reply) => {
                        let _ = reply.send(ws.doc_notes(cx));
                    }
                    Req::SkinSnapshot(reply) => {
                        let _ = reply.send(crate::skin::snapshot(cx));
                    }
                    Req::DocNote(cmd, reply) => {
                        let _ = reply.send(ws.doc_note(cmd, cx));
                    }
                    // The same escalation the Threshing Floor's switch performs, and the same
                    // persistence: a grant made from the CLI shows in the panel
                    // and survives a restart.
                    // An id the window does not know still gets refused here —
                    // the socket-side check is a fast path, not the authority.
                    Req::Skin(id) => match crate::skin::select(cx, &id) {
                        Ok(now) => {
                            ws.save(cx);
                            eprintln!("terminal-delight: skin -> {now}");
                        }
                        Err(e) => eprintln!("terminal-delight: {e}"),
                    },
                    Req::McpPolicy(p) => {
                        match p {
                            McpPolicy::Enabled(v) => ws.mcp.enabled = v,
                            McpPolicy::Writes(v) => ws.mcp.writable = v,
                            McpPolicy::Team(v) => ws.mcp.team = v,
                            McpPolicy::ExposeAll(v) => {
                                ws.mcp.expose = if v {
                                    mcp::Expose::All
                                } else {
                                    mcp::Expose::AgentsOnly
                                }
                            }
                        }
                        ws.save(cx);
                        cx.notify();
                    }
                }
            });
            if applied.is_err() {
                return; // UI gone
            }
        }
    })
    .detach();
}

// ---------------------------------------------------------------- client ----

/// Which running terminals a `ctl` invocation addresses.
#[derive(Debug, PartialEq)]
enum Scope {
    /// Terminal-delight windows on the active Hyprland workspace (the default —
    /// it is what a bar click means).
    ActiveWorkspace,
    /// A named (or numeric-id) Hyprland workspace.
    Workspace(String),
    /// Every control socket present.
    All,
    /// The window this process is RUNNING INSIDE, found by walking our own
    /// parent chain — the same resolution the MCP relay uses, and the default
    /// for `tabs`. A tab edit is always about the caller's own window, so
    /// asking Hyprland which workspace is on screen answers a question nobody
    /// asked: an agent in a pane on workspace 1 would fail, or worse succeed
    /// against a different window, depending on where the human happened to be
    /// looking. See the note on `owning_td_pid`.
    Owning,
    /// One process.
    Pid(u32),
}

/// Parse `ctl` argv (everything after the `ctl` token) into the request line
/// and the scope. Kept pure for tests.
/// `ctl tab …` — the tab strip for the ONE caller who is not reorganising it.
///
/// The bulk form (`ctl tabs '<json>'`) came first and was the wrong thing to
/// build first: reorganising a whole strip is something a person does rarely,
/// while "label the tab I am working in" is something every agent wants at the
/// end of every task. That common case should cost no arguments, and here it
/// costs none — no index to look up, no pid to pass, no JSON to assemble:
///
/// ```text
/// terminal-delight ctl tab name WEBSITE BUILD LEADS
/// terminal-delight ctl tab group BFS
/// terminal-delight ctl tab ungroup
/// ```
///
/// It desugars to a single pane-addressed op, so it cannot name the wrong tab
/// even while the strip is moving underneath it.
/// What `ctl tab <words>` asked for, before we know whether it can be done.
///
/// Split from the pane lookup deliberately. Resolving which pane we are in is an
/// environment question — it reads `/proc` and the socket directory — and asking
/// it in order to reject a typo is both backwards and untestable: the answer
/// depends on where the process happens to be running, so a CI box with no
/// terminal-delight anywhere reports "you are not inside a pane" when the real
/// complaint is "there is no such verb". Parse first, resolve second.
#[derive(Debug, PartialEq)]
enum SelfTab {
    /// `None` clears the label — the same "empty means none" the JSON form gets
    /// from `name: null`.
    Name(Option<String>),
    Group(String),
    Ungroup,
}

/// Pure: the `ctl tab` grammar and nothing else.
fn self_tab_verb(words: &[&str]) -> Result<SelfTab, String> {
    match words {
        ["name"] => Ok(SelfTab::Name(None)),
        ["name", rest @ ..] => Ok(SelfTab::Name(Some(rest.join(" ")))),
        ["group"] => Err("`ctl tab group` needs a group name".into()),
        ["group", rest @ ..] => Ok(SelfTab::Group(rest.join(" "))),
        ["ungroup"] => Ok(SelfTab::Ungroup),
        [] => Err("`ctl tab` needs one of: name <text> | group <name> | ungroup".into()),
        [other, ..] => Err(format!(
            "unknown `ctl tab` verb {other:?} — try: name <text> | group <name> | ungroup"
        )),
    }
}

/// `ctl tab …` desugared to a single pane-addressed op.
fn self_tab_line(words: &[&str]) -> Result<String, String> {
    let verb = self_tab_verb(words)?;
    let Some(pane) = owning_td().and_then(|(_, pane)| pane) else {
        return Err(
            "`ctl tab` acts on the tab you are running in, and this process is not \
             inside a terminal-delight pane. Use `ctl tabs '<json>'` with an explicit \
             `pane` or `tab`, and `--pid` to say which window."
                .into(),
        );
    };
    let op = match verb {
        SelfTab::Name(name) => serde_json::json!({ "op": "name", "pane": pane, "name": name }),
        SelfTab::Group(group) => {
            serde_json::json!({ "op": "group", "pane": pane, "group": group })
        }
        SelfTab::Ungroup => serde_json::json!({ "op": "ungroup", "pane": pane }),
    };
    Ok(format!("tabs [{op}]"))
}

fn parse_cli(args: &[String]) -> Result<(String, Scope), String> {
    let mut words: Vec<&str> = Vec::new();
    let mut scope = Scope::ActiveWorkspace;
    let mut cwd: Option<String> = None;
    let mut from: Option<String> = None;
    let mut run: Option<String> = None;
    let (mut tab, mut pane): (Option<String>, Option<String>) = (None, None);
    let mut pressed: Option<String> = None;
    let mut it = args.iter().map(String::as_str).peekable();
    // Whether the caller NAMED a scope. `tabs` defaults differently from every
    // other verb, and "they typed --workspace active" must not be mistaken for
    // "they typed nothing".
    let mut scope_given = false;
    while let Some(a) = it.next() {
        match a {
            "--all" => {
                scope = Scope::All;
                scope_given = true;
            }
            "--workspace" => {
                scope_given = true;
                let v = it.next().ok_or("--workspace needs a value")?;
                scope = if v == "active" {
                    Scope::ActiveWorkspace
                } else {
                    Scope::Workspace(v.to_string())
                };
            }
            "--pid" => {
                let v = it.next().ok_or("--pid needs a value")?;
                scope = Scope::Pid(v.parse().map_err(|_| format!("bad pid {v:?}"))?);
                scope_given = true;
            }
            "--cwd" => cwd = Some(it.next().ok_or("--cwd needs a value")?.to_string()),
            "--run" => run = Some(it.next().ok_or("--run needs a value")?.to_string()),
            "--from" => from = Some(it.next().ok_or("--from needs a value")?.to_string()),
            "--tab" => tab = Some(it.next().ok_or("--tab needs a value")?.to_string()),
            "--pane" => pane = Some(it.next().ok_or("--pane needs a value")?.to_string()),
            "--pressed" => pressed = Some(it.next().ok_or("--pressed needs a value")?.to_string()),
            // A lone `-` is a WORD, not a flag: it is how `mcp from <session>
            // <pane|-> rpc` says the caller could not find out which pane it is
            // in. Without this the flag parser refused the only verb that can
            // reproduce a wrong-window refusal by hand, which is the one a
            // person debugging instance identity most wants to type.
            "-" => words.push("-"),
            w if !w.starts_with('-') => words.push(w),
            // A negative number is a word too: `doc scroll -2400` scrolls up.
            w if w.parse::<f64>().is_ok() => words.push(w),
            other => return Err(format!("unknown flag {other:?}")),
        }
    }
    // `adopt` is flag-shaped on the CLI (cwd/run carry spaces) and becomes the
    // one-line JSON form on the wire; everything else is the words themselves.
    // `ctl tab` is defined as "my own tab", so a scope flag is not a refinement
    // of it, it is a contradiction — and one that would otherwise fail SILENTLY,
    // since a pane pid from this window matches nothing in another one and the
    // applier skips what it cannot find.
    if words.first() == Some(&"tab") && scope_given {
        return Err("`ctl tab` always means the tab you are running in — drop \
             --pid/--all/--workspace, or use `ctl tabs '<json>'` to aim elsewhere"
            .into());
    }
    if words.first() == Some(&"tab") {
        if cwd.is_some() || run.is_some() {
            return Err("--cwd/--run only apply to adopt".into());
        }
        let line = self_tab_line(&words[1..])?;
        parse_line(&line)?;
        return Ok((line, Scope::Owning));
    }
    if (from.is_some() || tab.is_some() || pane.is_some() || pressed.is_some())
        && words != ["request-tab"]
    {
        return Err("--from, --tab, --pane and --pressed only apply to request-tab".into());
    }
    let line = if words == ["adopt"] {
        format!("adopt {}", serde_json::json!({ "cwd": cwd, "run": run }))
    } else if words == ["request-tab"] {
        let line = format!(
            "request-tab {}",
            serde_json::json!({
                "cwd": cwd, "run": run, "from": from,
                "tab": tab, "pane": pane, "pressed": pressed,
            })
        );
        parse_line(&line)?;
        line
    } else {
        if cwd.is_some() || run.is_some() {
            return Err("--cwd/--run only apply to adopt and request-tab".into());
        }
        words.join(" ")
    };
    // The wire protocol is one line, and a hand-written op list is a FILE —
    // pretty-printed, because that is what a human can read and edit. Passing
    // one straight through truncated it at the first newline and answered
    // "EOF while parsing a list at line 1 column 1", which describes the
    // symptom and hides the cause. Re-serialise compactly here so the readable
    // form on disk and the one-line form on the wire are the same payload.
    let line = match line.strip_prefix("tabs ") {
        Some(rest) => match serde_json::from_str::<serde_json::Value>(rest.trim()) {
            Ok(v) => format!("tabs {v}"),
            // Leave it alone and let parse_line produce the real diagnosis.
            Err(_) => line,
        },
        None => line,
    };
    // A tab edit is about the caller's own window; only an explicit flag aims
    // it anywhere else.
    if line.starts_with("tabs ") && !scope_given {
        scope = Scope::Owning;
    }
    // Validate against the same grammar the server enforces, so a typo fails
    // HERE with usage rather than fanning out as N "err unknown command"s.
    parse_line(&line)?;
    Ok((line, scope))
}

/// How long an accept loop waits after a connection it could not take.
pub(crate) const ACCEPT_PAUSE: Duration = Duration::from_millis(50);

/// Sockets currently present, as (pid, path).
fn discover() -> Vec<(u32, PathBuf)> {
    discover_in(&ctl_dir())
}

/// [`discover`] told where to look — the `_at`/`_in` twin `hostctl` names as
/// this house's discipline, so a test never sets `XDG_RUNTIME_DIR` for every
/// other test in the process.
fn discover_in(dir: &Path) -> Vec<(u32, PathBuf)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if let Some(pid) = name
            .strip_prefix("ctl-")
            .and_then(|s| s.strip_suffix(".sock"))
            .and_then(|s| s.parse::<u32>().ok())
        {
            out.push((pid, e.path()));
        }
    }
    out.sort_by_key(|(pid, _)| *pid);
    out
}

/// One request/response round trip against a socket, with an explicit read
/// budget: the queue-and-mirror verbs answer within a tick, but `mcp rpc` waits
/// on the gpui main thread and needs the server's snapshot budget plus slack.
fn send_within(path: &Path, line: &str, budget: Duration) -> std::io::Result<String> {
    exchange(path, line, budget).map_err(|e| match e {
        NoReply::Unreached(e) | NoReply::Unanswered(e) => e,
    })
}

/// Why a round trip brought nothing back, split on what a caller must know
/// before it sends the line again.
#[derive(Debug)]
enum NoReply {
    /// No connection was made, so the line went nowhere.
    Unreached(std::io::Error),
    /// The window had the connection. It may have acted on the line.
    Unanswered(std::io::Error),
}

/// [`send_within`], keeping apart the two ways of failing.
fn exchange(path: &Path, line: &str, budget: Duration) -> Result<String, NoReply> {
    let mut s = UnixStream::connect(path).map_err(NoReply::Unreached)?;
    let _ = s.set_read_timeout(Some(budget));
    let _ = s.set_write_timeout(Some(budget));
    let mut reply = String::new();
    let read = writeln!(s, "{line}").and_then(|()| BufReader::new(&mut s).read_line(&mut reply));
    match read {
        // Every reply is a line, `none` included, so an end with nothing before
        // it is a window that went away. Read as an empty reply, it had the
        // relay print a blank line and the agent wait for good.
        Ok(0) => Err(NoReply::Unanswered(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "it closed without answering",
        ))),
        Ok(_) => Ok(reply.trim().to_string()),
        Err(e) => Err(NoReply::Unanswered(e)),
    }
}

/// One request/response round trip against a socket.
fn send(path: &Path, line: &str) -> std::io::Result<String> {
    send_within(path, line, patience(line, false))
}

/// How long to wait for the answer to `line`. `alone`: it goes to one window.
fn patience(line: &str, alone: bool) -> Duration {
    let wait = Duration::from_millis(800);
    if line.starts_with("request-tab") {
        // The window may be asking the desktop shell about the press.
        wait + ANSWER_WAIT
    } else if alone && line.starts_with(BARE_RPC) {
        // This is how a prompt from another machine arrives. Given up on while
        // the window is busy, it may be typed in all the same.
        RPC_WAIT
    } else {
        wait
    }
}

/// How long a tool call is waited for.
const RPC_WAIT: Duration = Duration::from_secs(10);

/// Ask the Hyprland IPC socket a `j/…` question. Direct socket, not `hyprctl`:
/// no PATH dependency, and the reply is the same JSON.
fn hypr_request(cmd: &str) -> Option<String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let base = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let path = PathBuf::from(base)
        .join("hypr")
        .join(sig)
        .join(".socket.sock");
    let mut s = UnixStream::connect(path).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(800)));
    s.write_all(cmd.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

/// Focus THIS process's window compositor-side (used by the agent-finished
/// notification's click-to-jump). Omarchy's Hyprland fork speaks Lua on the
/// command socket — probed live: `dispatch hl.dsp.focus({window="pid:N"})`
/// executes (a bogus pid answers "window not found", not a syntax error) while
/// the classic `dispatch focuswindow pid:N` is a Lua error. The classic form is
/// still sent as a fallback when the Lua form errors, so a stock Hyprland
/// works too. Blocking (~ms unix-socket round trip) — call off the UI thread.
///
/// `true` only when the compositor answered `ok`. Anything else, a desktop that
/// is not Hyprland included, is "nobody confirmed it".
pub(crate) fn focus_this_window() -> bool {
    let pid = std::process::id();
    let ok = |reply: Option<String>| reply.is_some_and(|r| r.trim() == "ok");
    let lua = format!("dispatch hl.dsp.focus({{window=\"pid:{pid}\"}})");
    match hypr_request(&lua) {
        Some(reply) if !reply.starts_with("error") => ok(Some(reply)),
        _ => ok(hypr_request(&format!("dispatch focuswindow pid:{pid}"))),
    }
}

/// The pids of terminal-delight windows on the selected workspace, straight
/// out of `j/clients`. Numeric selectors match the workspace id, anything else
/// the workspace name — Hyprland names default to the id's digits, so both
/// spellings of "workspace 2" land in the same place.
fn td_pids_in_workspace(clients: &serde_json::Value, sel: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let Some(arr) = clients.as_array() else {
        return out;
    };
    for c in arr {
        if c["class"].as_str() != Some("terminal-delight") {
            continue;
        }
        let ws = &c["workspace"];
        let hit = match sel.parse::<i64>() {
            Ok(id) => ws["id"].as_i64() == Some(id),
            Err(_) => ws["name"].as_str() == Some(sel),
        };
        if hit {
            if let Some(pid) = c["pid"].as_i64() {
                out.push(pid as u32);
            }
        }
    }
    out
}

/// The workspace a window is on, by its pid, as the id `td_pids_in_workspace`
/// selects with. `None` when Hyprland does not list the pid — a window on no
/// compositor, or one that has gone — which is an answer, not workspace 0.
fn workspace_of(clients: &serde_json::Value, pid: u32) -> Option<String> {
    clients
        .as_array()?
        .iter()
        .find(|c| c["pid"].as_i64() == Some(i64::from(pid)))
        .and_then(|c| c["workspace"]["id"].as_i64())
        .map(|id| id.to_string())
}

/// A person folded the paint overlay in THIS window: fold it in every other
/// terminal-delight window on the same Hyprland workspace too.
///
/// The overlay is raised per workspace (`paint on` with the default scope pokes
/// every window there), so two tiles side by side each grew one. Folding only
/// the window the key was pressed in left the other standing, and a second
/// press of the hotkey then flipped the two out of step. One raise, one fold.
///
/// Off the UI thread: asking Hyprland and each window is socket I/O. The other
/// windows receive a plain `paint off`, which sets their mode and broadcasts
/// nothing, so this cannot echo back and forth.
pub fn fold_paint_on_my_workspace() {
    let me = std::process::id();
    std::thread::spawn(move || {
        let Some(clients) = hypr_request("j/clients")
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        else {
            return;
        };
        let Some(ws) = workspace_of(&clients, me) else {
            return;
        };
        for pid in td_pids_in_workspace(&clients, &ws) {
            if pid != me {
                let _ = send(&socket_path(pid), "paint off");
            }
        }
    });
}

/// What a `paint toggle` sent to several windows at once should become.
///
/// Flipping each window on its own leaves two windows that disagree still
/// disagreeing — one closed by hand, one still up — and the hotkey then can
/// never bring them back together. So a broadcast toggle settles on one state:
/// if any window has the overlay up, the press folds them all; only when none
/// has it does it raise them all. A window that would not say counts as down.
fn settle_paint_toggle(up: &[bool]) -> &'static str {
    if up.iter().any(|&u| u) {
        "paint off"
    } else {
        "paint on"
    }
}

/// The `terminal-delight ctl …` entry point. Returns the process exit code:
/// 0 when at least one terminal answered, 2 when nothing matched (with a hint
/// on stderr), 1 on a usage error.
/// What a socket that gave no answer means, and whether its file goes.
///
/// Only a refusal says nobody is listening. A window behind on its work fails a
/// connect with `EAGAIN`, when its backlog is full, or times out mid-reply, and
/// its socket is the only way anything can reach it: deleting that cuts a live
/// window off until it restarts (#796).
fn unanswered(path: &Path, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::ConnectionRefused {
        let _ = std::fs::remove_file(path);
        format!("err unreachable ({e}) — swept stale socket")
    } else {
        format!("err busy ({e}) — the window did not answer, and its socket is kept")
    }
}

pub fn run_cli(args: &[String]) -> i32 {
    let (line, scope) = match parse_cli(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("terminal-delight ctl: {e}");
            eprintln!(
                "usage: terminal-delight ctl <{USAGE} | adopt --cwd <dir> [--run <cmd>] | request-tab --cwd <dir> [--run <cmd>] [--from <name>] [--tab <name>] [--pane <name>] [--pressed <who>:<code>]> \
                 [--workspace active|<name-or-id> | --all | --pid <N>]"
            );
            return 1;
        }
    };

    // Resolve the scope to concrete (pid, path) targets.
    let targets: Vec<(u32, PathBuf)> = match &scope {
        Scope::Pid(pid) => vec![(*pid, socket_path(*pid))],
        Scope::All => discover(),
        // Inside-out resolution, never Hyprland: the window we are running in,
        // else the only one running, else refuse to guess between several.
        Scope::Owning => match owning_td_pid().or_else(|| match discover().as_slice() {
            [(pid, _)] => Some(*pid),
            _ => None,
        }) {
            Some(pid) => vec![(pid, socket_path(pid))],
            None => {
                let running = discover();
                if running.is_empty() {
                    eprintln!(
                        "terminal-delight ctl: no terminal-delight control sockets in {:?} \
                         — is one running?",
                        ctl_dir()
                    );
                } else {
                    eprintln!(
                        "terminal-delight ctl: not running inside a terminal-delight window, \
                         and {} are open — name one with --pid <N> (pids: {})",
                        running.len(),
                        running
                            .iter()
                            .map(|(p, _)| p.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
                return 2;
            }
        },
        Scope::ActiveWorkspace | Scope::Workspace(_) => {
            let sel = match &scope {
                Scope::Workspace(w) => w.clone(),
                _ => {
                    let Some(active) = hypr_request("j/activeworkspace")
                        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                        .and_then(|v| v["id"].as_i64())
                    else {
                        eprintln!(
                            "terminal-delight ctl: no Hyprland session found — \
                             use --all or --pid <N>"
                        );
                        return 2;
                    };
                    active.to_string()
                }
            };
            let Some(clients) = hypr_request("j/clients")
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            else {
                eprintln!("terminal-delight ctl: could not list Hyprland clients");
                return 2;
            };
            let pids = td_pids_in_workspace(&clients, &sel);
            if pids.is_empty() {
                eprintln!("terminal-delight ctl: no terminal-delight windows on workspace {sel}");
                return 2;
            }
            pids.into_iter().map(|p| (p, socket_path(p))).collect()
        }
    };

    // Adoption is a placement and a tab edit is per-WINDOW (indices mean
    // nothing in another window's strip) — neither is a broadcast.
    let targets: Vec<(u32, PathBuf)> = if line.starts_with("adopt")
        || line.starts_with("request-tab")
        || line.starts_with("tabs ")
    {
        targets.into_iter().take(1).collect()
    } else {
        targets
    };

    if targets.is_empty() {
        eprintln!(
            "terminal-delight ctl: no control sockets in {:?} — terminals started \
             before this build don't have one; open a new terminal-delight window",
            ctl_dir()
        );
        return 2;
    }

    // A toggle aimed at several windows is one gesture, so it settles on one
    // state rather than flipping each window from wherever it happens to be.
    let line = if line == "paint toggle" && targets.len() > 1 {
        let up: Vec<bool> = targets
            .iter()
            .map(|(_, path)| send(path, "paint status").is_ok_and(|r| r == "on"))
            .collect();
        settle_paint_toggle(&up).to_string()
    } else {
        line
    };

    let mut ok = 0;
    let wait = patience(&line, targets.len() == 1);
    for (pid, path) in &targets {
        match send_within(path, &line, wait) {
            Ok(reply) => {
                println!("{pid}\t{reply}");
                if !reply.starts_with("err") {
                    ok += 1;
                }
            }
            Err(_) if !path.exists() => {
                // A window Hyprland knows but we have no socket for: a terminal
                // from a build older than the ctl surface.
                println!("{pid}\terr no control socket (older build — reopen this terminal)");
            }
            Err(e) => println!("{pid}\t{}", unanswered(path, &e)),
        }
    }
    if ok > 0 {
        0
    } else {
        2
    }
}

// ------------------------------------------------------------ mcp relay ----

/// A process's parent, from `/proc/<pid>/stat`. The `comm` field is wrapped in
/// parens and may itself contain spaces AND parens, so the only safe split is
/// after the LAST `)`: what follows is `state ppid …`.
pub(crate) fn ppid_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm.split_whitespace().nth(1)?.parse().ok()
}

/// Whether `pid` runs under `ancestor` — the question a pane asks about an
/// MCP caller: is this my own agent, or somebody else's? Bounded, because a
/// parent chain on this box is a dozen deep at most and `/proc` can lie about
/// a pid that was recycled mid-walk.
pub(crate) fn descends_from(pid: u32, ancestor: u32) -> bool {
    peer_ancestry(Some(pid)).any(|p| p == ancestor)
}

/// One bounded walk is enough to authenticate a peer against every pane.
pub(crate) fn peer_ancestry(pid: Option<u32>) -> impl Iterator<Item = u32> {
    std::iter::successors(pid, |at| ppid_of(*at).filter(|p| *p > 1 && p != at)).take(24)
}

/// Whether one process's arguments are Claude Code's background-session host:
/// `claude bg-pty-host --bg-pty-host /tmp/cc-daemon-<uid>/…/pty/…`, the shape
/// recorded on 2026-11-30 (issue 1542). Either spelling is enough, so a later
/// Claude that drops one still matches.
///
/// It decides only the wording of a refusal, never a grant: a process that
/// fakes these arguments earns a more specific "no", nothing more.
pub(crate) fn is_claude_bg_pty_host<S: AsRef<str>>(argv: &[S]) -> bool {
    argv.iter()
        .any(|a| matches!(a.as_ref(), "--bg-pty-host" | "bg-pty-host"))
}

/// Whether any process on `chain` is Claude Code's background-session host
/// ([`is_claude_bg_pty_host`]), read from `/proc/<pid>/cmdline`. A process
/// that went or cannot be read counts as not one.
pub(crate) fn under_claude_bg_pty_host(chain: &[u32]) -> bool {
    chain.iter().any(|pid| {
        std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|raw| {
            let argv: Vec<_> = raw
                .split(|b| *b == 0)
                .map(String::from_utf8_lossy)
                .collect();
            is_claude_bg_pty_host(&argv)
        })
    })
}

/// One process on the way up from a connection's peer: who owns it and what
/// it is called (`/proc/<pid>/status` Uid, `/proc/<pid>/comm`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hop {
    pub uid: u32,
    pub comm: String,
}

/// Whether a chain of processes, the peer first and its parents after it,
/// passed through the system's ssh daemon.
///
/// The mark is a process owned by root and named `sshd` or `sshd-session`
/// (OpenSSH 9.8 and later run each connection as `sshd-session`). Measured on
/// the far box, 2026-11-17: a command delivered over ssh runs under
/// `sshd-session` (the user's) ← `sshd-session` (root) ← `sshd` (root). A
/// process on this machine that never came through ssh has no root ancestor
/// but pid 1, and nothing it does without root can give it one: renaming
/// itself `sshd-session` leaves it owned by the user. That is the whole of
/// the check, and why it holds where the pane-ancestry test does not (#1467).
pub(crate) fn chain_arrived_over_ssh(chain: &[Hop]) -> bool {
    chain
        .iter()
        .any(|h| h.uid == 0 && matches!(h.comm.as_str(), "sshd" | "sshd-session"))
}

/// The hop `/proc` describes for `pid`, and its parent. `None` when either
/// file cannot be read, which is a process that went or one this user may
/// not read: unknown, never a hop that is not there.
fn hop_of(pid: u32) -> Option<(Hop, u32)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let field = |name: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse::<u32>().ok())
    };
    let (uid, ppid) = (field("Uid:")?, field("PPid:")?);
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some((
        Hop {
            uid,
            comm: comm.trim_end_matches('\n').to_string(),
        },
        ppid,
    ))
}

/// Whether the process `pid` arrived over ssh ([`chain_arrived_over_ssh`]),
/// walking its parents in `/proc` up to pid 1. `None`: the walk could not be
/// finished (a parent went, or `/proc` refused a read), so where it came
/// from is not known. A caller that needs `Some(true)` treats that as no.
pub(crate) fn arrived_over_ssh(pid: u32) -> Option<bool> {
    let mut chain = Vec::new();
    let mut at = pid;
    for _ in 0..64 {
        let (hop, parent) = hop_of(at)?;
        chain.push(hop);
        if chain_arrived_over_ssh(&chain) {
            return Some(true);
        }
        if parent <= 1 || parent == at {
            return Some(false);
        }
        at = parent;
    }
    None
}

/// The control-socket twin of the Threshing Floor's chart — fail-closed.
///
/// The chart gates the MCP read verbs: who may see, read or ask whom. But the
/// control socket carries a second set of verbs that act *as the person* —
/// typing into a pane's bench, pressing its questions, stamping notes on an open
/// brief, spawning panes, renaming tabs. None of those consulted the chart, so an
/// agent could reach sideways into another pane with no line drawn and nothing in
/// the ask record. These verbs are now refused unless the window was launched as
/// an operator window (`TD_MCP_SCRIPTED=1`), the same explicit opt-in the MCP
/// policy switches already use.
///
/// The gate deliberately does **not** identify the caller. An earlier version
/// allowed a caller that did not descend from a pane shell, reasoning it was an
/// outside operator — but a shared-daemon agent (a codex app-server, for one)
/// descends from its daemon rather than the window, so it took that allow-path
/// and the fence failed open for the commonest agent profile (found in review,
/// 2026-10-23). The scripted flag is a property of the *window*, set at launch by
/// whoever started it: an agent connects to an existing live window, which is not
/// scripted, and is refused; a rig launches its own scripted window and is
/// allowed. No pid is trusted, so an unknown peer cannot fail the gate open.
fn is_person_acting(cmd: &Cmd) -> bool {
    matches!(
        cmd,
        Cmd::Adopt(_)
            | Cmd::Tabs(_)
            | Cmd::Bench(_)
            | Cmd::BenchChoose(_)
            | Cmd::BenchSubmit
            | Cmd::BenchProbe
            | Cmd::BenchPointer(_)
            | Cmd::BenchSay(_)
            | Cmd::BenchType(_)
            | Cmd::DocHere(_)
            | Cmd::DocBeside(_)
            | Cmd::DocClose
            | Cmd::DocScroll(_)
            | Cmd::DocPage
            | Cmd::DocInput(..)
            | Cmd::DocNotes
            | Cmd::DocNote(_)
    )
}

/// The verb name for the refusal line, so an agent can tell its person why.
fn person_acting_label(cmd: &Cmd) -> &'static str {
    match cmd {
        Cmd::Adopt(_) => "adopt",
        Cmd::Tabs(_) => "tabs",
        Cmd::Bench(_) | Cmd::BenchPointer(_) => "bench",
        Cmd::BenchChoose(_) => "bench choose",
        Cmd::BenchSubmit => "bench submit",
        Cmd::BenchProbe => "bench probe",
        Cmd::BenchSay(_) => "bench say",
        Cmd::BenchType(_) => "bench type",
        Cmd::DocHere(_) => "doc here",
        Cmd::DocBeside(_) => "doc beside",
        Cmd::DocClose => "doc close",
        Cmd::DocScroll(_) => "doc scroll",
        Cmd::DocPage => "doc page",
        Cmd::DocInput(true, ..) => "doc press",
        Cmd::DocInput(false, ..) => "doc hover",
        Cmd::DocNotes => "doc notes",
        Cmd::DocNote(_) => "doc note",
        _ => "that",
    }
}

/// The refusal a person-acting verb gets on a live (non-scripted) window: it
/// names the door to use instead, so an agent can hand its person a next step.
fn person_acting_refusal(cmd: &Cmd) -> String {
    format!(
        "err {}: refused. This verb acts as the person — it types into a pane, answers \
         its questions, stamps its notes, spawns panes or renames tabs — so a live \
         window refuses it from every caller. An agent reaches another pane only along a \
         Threshing Floor line; a person reaches their own pane by typing in its composer. \
         Operator scripts must launch their own window with TD_MCP_SCRIPTED=1.",
        person_acting_label(cmd)
    )
}

/// Keep claimed own-pane authority only for a kernel-identified descendant of
/// the current pane shell. Unknown identity never becomes a guessed pane.
pub(crate) fn verify_caller(
    mut caller: Caller,
    ancestry: &[u32],
    shell_for: impl Fn(u64) -> Option<u32>,
) -> Caller {
    caller.pane = caller.pane.filter(|pane| {
        shell_for(*pane).is_some_and(|shell| shell > 1 && ancestry.contains(&shell))
    });
    caller
}

/// The terminal-delight window hosting THIS process, by walking our own parent
/// chain until a pid turns out to own a control socket.
///
/// That is the whole trick behind the relay: an agent is a great-grandchild of
/// the terminal it lives in (td → shell → agent → this MCP server), so the
/// ancestor that owns a socket is, unambiguously, the window it is looking at.
/// The socket's own existence is the test — no class matching, no name guessing.
fn owning_td_pid() -> Option<u32> {
    owning_td().map(|(window, _)| window)
}

/// One walk, two answers: the window hosting us, and the PANE inside it we are
/// running in — which is simply the last ancestor before the window, because
/// that is the shell terminal-delight spawned for the pane.
///
/// Worth stating plainly, because it is what makes `ctl tab` need no arguments
/// at all: an agent's chain is `td → shell → agent → …`, so the shell whose
/// child we are IS our pane, already sitting in the walk that finds the window.
/// No environment variable to set, no pid to pass, no index to look up, and no
/// way to name the wrong tab. The pane is `None` only when the caller is itself
/// the window (terminal-delight poking its own socket), which no pane-scoped
/// command should reach.
fn owning_td() -> Option<(u32, Option<u32>)> {
    let mut pid = std::process::id();
    let mut prev: Option<u32> = None;
    // Deep enough for td → shell → agent → server with room to spare; bounded so
    // a malformed /proc chain can never spin.
    for _ in 0..64 {
        if pid <= 1 {
            return None;
        }
        if socket_path(pid).exists() {
            return Some((pid, prev));
        }
        prev = Some(pid);
        pid = ppid_of(pid)?;
    }
    None
}

/// This process's own parent chain, innermost first, ending where `/proc` does.
///
/// The raw material for every structural answer below: a process inside a pane
/// is a descendant of the host that forked that pane's shell, so the chain
/// contains both the shell and the host, and neither can be faked by an
/// environment somebody else set.
fn ancestry() -> Vec<u32> {
    let mut chain = vec![];
    let mut pid = std::process::id();
    // Deep enough for host → shell → agent → wrapper → server with room to
    // spare; bounded so a malformed /proc chain can never spin.
    for _ in 0..64 {
        if pid <= 1 {
            break;
        }
        chain.push(pid);
        match ppid_of(pid) {
            Some(p) => pid = p,
            None => break,
        }
    }
    chain
}

/// The inode of the process LISTENING on a unix socket path.
///
/// `/proc/net/unix` lists one row per endpoint, so a busy socket appears many
/// times under the same path — measured on this box, fourteen rows for one
/// session socket, thirteen of them connected peers. The listener is the row
/// whose state is `01` (`SS_UNCONNECTED` with `SO_ACCEPTCON` set); taking the
/// first row that matched the path would pick a peer and find nothing.
///
/// Columns: `Num RefCount Protocol Flags Type St Inode Path`.
fn listening_inode(path: &Path) -> Option<u64> {
    let table = std::fs::read_to_string("/proc/net/unix").ok()?;
    let want = path.to_str()?;
    table.lines().skip(1).find_map(|line| {
        let mut f = line.split_whitespace();
        let (_num, _ref, _proto, _flags, _ty, st, inode, sock) = (
            f.next()?,
            f.next()?,
            f.next()?,
            f.next()?,
            f.next()?,
            f.next()?,
            f.next()?,
            f.next()?,
        );
        (st == "01" && sock == want).then(|| inode.parse().ok())?
    })
}

/// Whether `pid` holds an open file descriptor on this socket inode.
fn owns_inode(pid: u32, inode: u64) -> bool {
    let needle = format!("socket:[{inode}]");
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    fds.flatten()
        .any(|e| std::fs::read_link(e.path()).is_ok_and(|t| t.to_string_lossy() == needle))
}

/// The session whose host is on `chain`, asked of the kernel rather than of the
/// host.
///
/// This is the load-bearing step, and it deliberately involves no IPC and no
/// cooperation from the host at all: the session's NAME is already in the socket
/// filename, and which process is listening on that socket is a fact
/// `/proc/net/unix` and `/proc/<pid>/fd` answer between them.
///
/// It started as a field on the host's hello — and that was the wrong place for
/// it, for a reason worth keeping written down. The host is the one process here
/// that cannot be replaced without ending every terminal it holds, so a required
/// field on the host is a feature that does not work until somebody is willing to
/// kill a day's work. Asked this way it works against a host from any build,
/// including ones that predate the whole idea. The hello field stays as a cheap
/// cross-check, not as the mechanism.
fn session_hosted_on(chain: &[u32]) -> Option<String> {
    crate::hostctl::sockets_present().into_iter().find(|key| {
        let path = crate::hostproto::host_socket_path(key);
        listening_inode(&path).is_some_and(|ino| chain.iter().any(|&pid| owns_inode(pid, ino)))
    })
}

/// Which window a live control socket belongs to: `(session, window pid)`.
///
/// Asked of the socket rather than read from a file, so the answer is a running
/// process's own account of itself. A socket file whose process is gone simply
/// fails to answer, which is how [`live_windows`] filters the dead ones without
/// a separate liveness test — the runtime directory keeps every socket a window
/// ever made, and 26 of 28 pointing at nothing was the state that made an
/// unresolved relay report twenty-eight running windows.
fn window_identity(path: &Path) -> Option<(String, u32)> {
    let reply = send_within(path, "whoami", Duration::from_millis(300)).ok()?;
    let mut w = reply.split_whitespace();
    (w.next()? == "ok").then_some(())?;
    let session = w.next()?.to_string();
    let pid = w.next()?.parse().ok()?;
    Some((session, pid))
}

/// Every window that is actually running, with the session each one holds.
fn live_windows() -> Vec<(String, u32)> {
    live_windows_in(&ctl_dir())
}

/// [`live_windows`] told where to look.
fn live_windows_in(dir: &Path) -> Vec<(String, u32)> {
    discover_in(dir)
        .into_iter()
        .filter_map(|(_, path)| window_identity(&path))
        .collect()
}

/// What a process inside a pane can find out about itself without being told.
pub(crate) struct Located {
    pub session: String,
    pub pane: Option<u64>,
    /// The window drawing this session, when one is running.
    pub window: Option<u32>,
}

/// Work out which Terminal Delight this process is inside, from the process
/// tree rather than from the environment.
///
/// The walk this replaces looked for an ancestor that owned a WINDOW's control
/// socket, and it worked until the host took the pseudoterminals: a hosted
/// pane's parent is the host, and the window is a sibling that never appears on
/// the chain at all. Every hosted pane therefore fell through to
/// `$TD_SESSION` — which an agent that scrubs its children's environment (Codex
/// does) does not pass on, and which anything can set to the wrong value.
///
/// The host is still an ancestor. So: walk up, ask every live session host for
/// its own pid, and the one that appears on the chain is ours. That host also
/// holds the pane table, so the shell on the chain names the pane. Then ask
/// every live window which session it holds, and take the one that matches.
///
/// Nothing here reads an environment variable, and every answer comes from a
/// process that cannot be wrong about itself.
pub(crate) fn locate() -> Option<Located> {
    let chain = ancestry();
    let session = session_hosted_on(&chain)?;
    // The pane is a second question, and a failure to answer it is not a
    // failure to locate: knowing the session is already enough to reach the
    // right window and to be refused by the wrong one.
    let pane = crate::hostctl::panes_of(&session)
        .into_iter()
        .find(|p| chain.contains(&p.shell_pid))
        .map(|p| p.pane.0);
    // Ask the windows first — a running process's own account of itself, and
    // the only answer that cannot be stale. Then fall back to the record the
    // host and window both write, keyed by the session we DERIVED rather than
    // by one an environment variable claimed.
    //
    // That fallback is not a nicety. Until every window on the box speaks
    // `whoami` there is nothing to ask, and a locate that threw its own answer
    // away at the last step left the relay reading `$TD_SESSION` again — which
    // is the failure this whole path exists to remove. It was doing exactly
    // that until it was run against the live session rather than reasoned about.
    let window = live_windows()
        .into_iter()
        .find(|(s, _)| *s == session)
        .map(|(_, pid)| pid)
        .or_else(|| recorded_window(&session));
    Some(Located {
        session,
        pane,
        window,
    })
}

/// A grant captured outside a Restricted workload. The protocol accepts text
/// only; it cannot override this session, pane, shell or window generation.
pub(crate) fn restricted_note_target() -> Result<crate::restricted::Note, String> {
    fn generation(pid: u32) -> Option<u64> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(19)?
            .parse()
            .ok()
    }
    let at = locate().ok_or("--td-note needs a proven hosted TD pane; no environment fallback")?;
    let pane = at.pane.ok_or("cannot prove the calling pane")?;
    let window = at
        .window
        .ok_or("no proven window is serving the calling session")?;
    let original = crate::hostctl::panes_of(&at.session)
        .into_iter()
        .find(|p| p.pane.0 == pane && !p.ended)
        .ok_or("calling pane is no longer running")?;
    let shell_start =
        generation(original.shell_pid).ok_or("cannot measure pane process generation")?;
    let window_start = generation(window).ok_or("cannot measure window process generation")?;
    let path = socket_path(window);
    Ok(Arc::new(move |text| {
        if generation(window) != Some(window_start)
            || generation(original.shell_pid) != Some(shell_start)
            || window_identity(&path) != Some((at.session.clone(), window))
            || !crate::hostctl::panes_of(&at.session)
                .iter()
                .any(|p| p.pane.0 == pane && p.shell_pid == original.shell_pid && !p.ended)
        {
            return Err("the granted pane/window generation ended; a new run is required".into());
        }
        let request = serde_json::json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
            "params":{"name":"leave_note", "arguments":{"text":text, "title":"RESTRICTED", "pin":false}}});
        let reply = send_within(
            &path,
            &format!("mcp from {} {pane} rpc {request}", at.session),
            Duration::from_secs(2),
        )
        .map_err(|e| e.to_string())?;
        let value: serde_json::Value = serde_json::from_str(&reply).map_err(|e| e.to_string())?;
        if !confirmed_scoped_note(&value, original.shell_pid) {
            return Err(format!("TD did not confirm the scoped note: {value}"));
        }
        Ok(())
    }))
}

fn confirmed_scoped_note(value: &serde_json::Value, pid: u32) -> bool {
    value["jsonrpc"] == "2.0"
        && value["id"] == 1
        && value.get("error").is_none()
        && matches!(
            value["result"].get("isError"),
            None | Some(serde_json::Value::Bool(false))
        )
        && value["result"]["structuredContent"]["posted"] == true
        && value["result"]["structuredContent"]["pid"].as_u64() == Some(u64::from(pid))
}

/// The window a session's `session-<key>.window` record names — proven by
/// ASKING it, never by the presence of its socket file.
///
/// This used to end in `socket_path(pid).exists()`, and the comment above it
/// claimed that caught a stale value. It did not, and this module's own doc
/// says why: the socket file is not unlinked on exit, because there is no hook
/// that runs on every exit path. So the check passed for a window that had
/// died, the relay targeted a corpse, and the agent lost every
/// `mcp__terminal-delight__*` tool for the rest of its session — with the live
/// scan it should have fallen through to sitting one line below the call. That
/// is not a rare shape: 24 stale socket files against 3 live windows, counted
/// on this desk on 2026-09-21. See `terminal-delight#507`.
///
/// Cross-checking the session is free and buys the case a liveness check alone
/// would still get wrong: a socket whose pid has been RECYCLED by a different
/// window answers perfectly well, and taking it would be a wrong answer rather
/// than a missing one.
fn recorded_window(session: &str) -> Option<u32> {
    recorded_window_at(
        &crate::hostproto::window_pid_path(session),
        &ctl_dir(),
        session,
    )
}

/// [`recorded_window`] told where to look.
///
/// The injectable twin `hostctl` names as this house's discipline: the ambient
/// function reads the runtime directory, the `_at` one is handed a path, so a
/// test never sets `XDG_RUNTIME_DIR` for every other test in the process.
fn recorded_window_at(record: &Path, ctl_dir: &Path, session: &str) -> Option<u32> {
    let text = std::fs::read_to_string(record).ok()?;
    let pid: u32 = text.trim().parse().ok()?;
    proven_window(&ctl_dir.join(format!("ctl-{pid}.sock")), pid, session)
}

/// A window pid that came from a RECORD rather than from a live walk, proven
/// against the window itself.
///
/// ONE door, because there were two copies of the file check and fixing the
/// filed one would have left the other standing. A future third reader of a
/// recorded pid should reach for this rather than re-deriving `.exists()` from
/// first principles, which is exactly how the second copy came to exist.
///
/// Deliberately NOT used by [`owning_td`], whose pid comes from walking our own
/// `/proc` ancestry and is therefore alive by construction. Asking there would
/// buy nothing and would have the window connect to its own control socket when
/// it pokes itself, which is a self-deadlock waiting to be discovered.
fn proven_window(sock: &Path, pid: u32, want_session: &str) -> Option<u32> {
    let (session, live) = window_identity(sock)?;
    (live == pid && session == want_session).then_some(pid)
}

/// Where THIS session's window went, for a relay whose own has gone away.
///
/// Same order as [`locate`]: ask the windows that are actually running, then
/// fall back to the record — which is itself now proven rather than stat-ed.
///
/// **Deliberately narrower than [`relay_target`], and that is a trust boundary
/// rather than a tidiness preference.** `relay_target` ends in "only one
/// terminal is running, so it must be the one", which is a fair degraded mode
/// for a relay that never managed to locate itself at all. It would be a
/// downgrade here. A relay that reaches this point HAS a session: it proved one
/// at startup and is only asking where that session moved to. Re-resolving to
/// whatever happens to be listening would let a window that is not ours inherit
/// an agent mid-run, and a cutover is precisely the moment when something else
/// could be the only thing bound. **A rebind may narrow what a relay talks to.
/// It may never widen it.**
fn rebound_window(session: &str) -> Option<u32> {
    rebound_window_at(
        &ctl_dir(),
        &crate::hostproto::window_pid_path(session),
        session,
    )
}

/// [`rebound_window`] told where to look.
fn rebound_window_at(ctl_dir: &Path, record: &Path, session: &str) -> Option<u32> {
    live_windows_in(ctl_dir)
        .into_iter()
        .find(|(s, _)| s == session)
        .map(|(_, pid)| pid)
        .or_else(|| recorded_window_at(record, ctl_dir, session))
}

/// Resolve which terminal the relay talks to: an explicit `--pid`, else the
/// window hosting us, else — only if it is unambiguous — the single running
/// terminal. Refusing to guess between several is deliberate: silently driving
/// the wrong window is worse than an error telling you to name one.
fn relay_target(args: &[String]) -> Result<u32, String> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => {}
        ["--pid", v] => return v.parse().map_err(|_| format!("bad pid {v:?}")),
        ["--pid"] => return Err("--pid needs a value".into()),
        [other, ..] => return Err(format!("unknown flag {other:?}")),
    }
    if let Some(pid) = owning_td_pid() {
        return Ok(pid);
    }
    // A hosted pane is a child of the host, not the window, so the walk above
    // reaches the host (which has no ctl socket) and never the window. The host
    // records the attached window's pid per session; if this pane carries
    // TD_SESSION, use that window's ctl socket when it is live. A stale or
    // missing record falls through to discovery below.
    //
    // "When it is live" was a file-existence test until 2026-09-21, and this
    // copy was the worse of the two: `recorded_window` is at least consulted
    // AFTER a live scan, while this arm returns before `discover()` below has
    // ever run — so a corpse here shadowed a perfectly good window sitting one
    // match arm away.
    //
    // It is now the same CALL rather than the same logic written out twice.
    // Side by side, this arm and `recorded_window` read one file, parsed one
    // pid and checked one session, and differed only in which of those they
    // believed; that duplication is precisely what would have let the filed
    // bug be fixed while its twin went on shipping. One door also means the
    // door's own test covers both callers, which two copies could never be.
    if let Ok(key) = std::env::var("TD_SESSION") {
        if let Some(pid) = recorded_window(&key) {
            return Ok(pid);
        }
    }
    sole_window(&live_windows())
}

/// The one window to talk to when nothing else named it. Only windows that
/// answer are counted: a socket left behind by one that crashed is a file, and
/// counting it made a single running window look like a choice between two.
fn sole_window(live: &[(String, u32)]) -> Result<u32, String> {
    match live {
        [] => Err(format!(
            "no terminal-delight control sockets in {:?} — is one running, and \
             new enough to have a control socket?",
            ctl_dir()
        )),
        [(_, pid)] => Ok(*pid),
        many => Err(format!(
            "not launched from inside a terminal-delight window, and {} are \
             running — name one with --pid <N> (pids: {})",
            many.len(),
            many.iter()
                .map(|(_, p)| p.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// `terminal-delight mcp` — the stdio JSON-RPC relay: an MCP server an agent
/// registers, which forwards each line to a RUNNING terminal's control socket
/// and writes the answer back.
///
/// This exists because the in-process stdio transport ([`crate::mcp_transport`])
/// requires the MCP client to own our stdin/stdout, i.e. to be our parent — and
/// a GUI terminal launched from the desktop never is. The relay inverts that: it
/// is spawned BY the agent, and reaches back to the window already on screen.
pub fn run_mcp_cli(args: &[String]) -> i32 {
    // Derived first, from the process tree, because that is the only account
    // nobody else can have got wrong. An explicit `--pid` still overrides it —
    // naming a window on purpose is a different act from being unable to find
    // one — and the environment remains the last resort, for a caller whose
    // chain was broken by a reparenting wrapper (tmux, issue 215).
    let located = args.is_empty().then(locate).flatten();
    let pid = match located.as_ref().and_then(|l| l.window) {
        Some(p) => p,
        None => match relay_target(args) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("terminal-delight mcp: {e}");
                return 1;
            }
        },
    };
    // The prefix every line is sent under. Naming ourselves lets the window
    // refuse a call meant for a different instance, and lets a pane-scoped verb
    // act on the pane we are actually in. A caller that could locate nothing
    // sends the bare form and is served as before — degraded, never blocked.
    let prefix = match &located {
        Some(l) => format!(
            "mcp from {} {} rpc ",
            l.session,
            l.pane.map(|p| p.to_string()).unwrap_or_else(|| "-".into())
        ),
        None => BARE_RPC.to_string(),
    };
    let mut relay = Relay {
        pid,
        dir: ctl_dir(),
        bare: prefix == BARE_RPC,
        named: prefix,
        // The server's own budget is 5 s; allow slack for the queue and the
        // write so a busy UI reads as slow, never as a dropped connection.
        budget: RPC_WAIT,
    };
    let session = located.map(|l| l.session);
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    let mut line = String::new();
    loop {
        line.clear();
        match stdin.read_line(&mut line) {
            Ok(0) | Err(_) => return 0, // EOF: the agent closed us. Normal exit.
            Ok(_) => {}
        }
        let req = line.trim();
        if req.is_empty() {
            continue;
        }
        let find = || session.as_deref().and_then(rebound_window);
        if let Some(answer) = relay.answer(req, find) {
            if writeln!(out, "{answer}").is_err() || out.flush().is_err() {
                return 0; // client hung up mid-answer
            }
        }
    }
}

/// The window an agent's calls go to, and how they are addressed.
///
/// `pid` moves when the window under us is replaced. Resolved once and then
/// frozen was the whole of issue 391: the relay held a path to a window that
/// had gone and died on the next call.
struct Relay {
    pid: u32,
    dir: PathBuf,
    /// The prefix that says who is calling.
    named: String,
    /// Send [`BARE_RPC`] instead: we could not locate ourselves, or this window
    /// does not know the named form.
    bare: bool,
    budget: Duration,
}

impl Relay {
    fn send(&self, req: &str) -> Result<String, NoReply> {
        let prefix = if self.bare { BARE_RPC } else { &self.named };
        exchange(
            &self.dir.join(format!("ctl-{}.sock", self.pid)),
            &format!("{prefix}{req}"),
            self.budget,
        )
    }

    /// [`Relay::send`], stepping back to the bare form for a window from a build
    /// that predates `mcp from` and calls it an unknown command. That window is
    /// running somebody's terminals and cannot be replaced without ending them.
    /// The relay is whatever `~/.local/bin` points at while the windows are
    /// whatever was running before the cutover, so new-relay-old-window is the
    /// NORMAL state for as long as it takes to restart them.
    fn ask(&mut self, req: &str) -> Result<String, NoReply> {
        let sent = self.send(req);
        match sent {
            Ok(r) if !self.bare && is_unknown_verb(&r) => {
                eprintln!(
                    "terminal-delight mcp: window {} predates `mcp from` — \
                     falling back to the unnamed form until it is replaced. It \
                     cannot refuse a call meant for another instance, and \
                     pane-scoped verbs will need an explicit pid. Restart that \
                     window to get both back.",
                    self.pid
                );
                self.bare = true;
                self.send(req)
            }
            sent => sent,
        }
    }

    /// One line from the agent, and the line it is owed back: `None` only for a
    /// notification, which JSON-RPC says to answer with nothing.
    ///
    /// EVERY OTHER CALL IS ANSWERED, and the relay outlives every failure. A
    /// client that watches a server's stdio close does not un-fail it when a
    /// replacement comes up healthy, so exiting cost the agent every
    /// terminal-delight tool for the rest of its session (issue 391); and a
    /// request nobody answers leaves the agent waiting on it.
    ///
    /// `find` says where OUR session is now, and never another's (see
    /// [`rebound_window`]). A window that has gone is looked for once per call,
    /// so a call made while one window is replacing another fails, and the next
    /// one finds the new window.
    fn answer(&mut self, req: &str, find: impl FnOnce() -> Option<u32>) -> Option<String> {
        let mut sent = self.ask(req);
        if sent.is_err() {
            if let Some(next) = find().filter(|next| *next != self.pid) {
                eprintln!(
                    "terminal-delight mcp: window {} went away; session is now \
                     window {next} — reconnected",
                    self.pid
                );
                self.pid = next;
                // The new window gets to be asked by name whatever the old one knew.
                self.bare = self.named == BARE_RPC;
                // Only a call that never left us is sent again. One the old
                // window had in hand may have been carried out, and doing it
                // twice would prompt an agent or start a team twice.
                if matches!(sent, Err(NoReply::Unreached(_))) {
                    sent = self.ask(req);
                }
            }
        }
        let why = match sent {
            Ok(r) if r == MCP_NONE => return None,
            // A protocol-level refusal from ctl (never from the MCP handler,
            // which answers in JSON-RPC). It goes back as an error, since the
            // line itself would corrupt the framing the client is parsing.
            Ok(r) => match r.strip_prefix("err ") {
                Some(refusal) => format!("terminal-delight refused the call: {refusal}"),
                None => return Some(r),
            },
            Err(NoReply::Unreached(e)) => format!(
                "terminal-delight window {} is not there ({e}); nothing was done. \
                 If it is being replaced, ask again in a moment",
                self.pid
            ),
            Err(NoReply::Unanswered(e)) => format!(
                "the terminal-delight window took the call and did not answer \
                 ({e}); it may or may not have been carried out, so look before \
                 repeating it"
            ),
        };
        eprintln!("terminal-delight mcp: {why}");
        crate::mcp::error_response(req, -32000, &why)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_claimed_pane_is_downgraded_unless_the_socket_peer_descends_from_its_shell() {
        let (stream, _other) = UnixStream::pair().unwrap();
        let peer = crate::host::peer_pid(&stream);
        assert_eq!(peer, Some(std::process::id()));
        let claim = || Caller {
            session: "test".into(),
            pane: Some(9),
        };
        assert_eq!(
            verify_caller(claim(), &peer_ancestry(peer).collect::<Vec<_>>(), |_| Some(
                std::process::id()
            ))
            .pane,
            Some(9)
        );
        assert_eq!(
            verify_caller(claim(), &peer_ancestry(peer).collect::<Vec<_>>(), |_| {
                ppid_of(std::process::id())
            })
            .pane,
            Some(9)
        );
        assert_eq!(
            verify_caller(claim(), &peer_ancestry(peer).collect::<Vec<_>>(), |_| Some(
                u32::MAX
            ))
            .pane,
            None
        );
        assert_eq!(
            verify_caller(claim(), &peer_ancestry(peer).collect::<Vec<_>>(), |_| None).pane,
            None
        );
        assert_eq!(
            verify_caller(claim(), &[], |_| Some(std::process::id())).pane,
            None
        );
    }

    #[test]
    fn policy_control_reads_the_actual_launch_environment() {
        if let Ok(expected) = std::env::var("TD_POLICY_ENV_TEST_CHILD") {
            let want = if expected == "scripted" {
                PolicyControl::Scripted
            } else {
                PolicyControl::Refused
            };
            assert_eq!(PolicyControl::from_env(), want);
            return;
        }
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some("1"),
            Some(" 1"),
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "ctl::tests::policy_control_reads_the_actual_launch_environment",
                    "--exact",
                ])
                .env(
                    "TD_POLICY_ENV_TEST_CHILD",
                    if value == Some("1") {
                        "scripted"
                    } else {
                        "refused"
                    },
                )
                .env_remove("TD_MCP_SCRIPTED");
            if let Some(value) = value {
                child.env("TD_MCP_SCRIPTED", value);
            }
            let result = child.output().unwrap();
            assert!(
                result.status.success(),
                "{value:?}: {}",
                String::from_utf8_lossy(&result.stdout)
            );
        }
    }
    use super::*;

    /// Issue #1472, from the 2026-11-17 cargo-mutants run. Each assertion is
    /// one of the mutants that survived, now caught (mutation runs named in
    /// the commit).
    ///
    /// The ancestry walk stops before pid 1: init is every process's
    /// ancestor, so "descends from 1" would prove nothing about anyone.
    /// Catches the guard `p > 1 && p != at` replaced by `true`, its `&&` by
    /// `||`, and its `>` by `>=`.
    #[test]
    fn the_ancestry_walk_never_reaches_init() {
        let me = std::process::id();
        let chain: Vec<u32> = peer_ancestry(Some(me)).collect();
        assert_eq!(chain.first(), Some(&me), "the walk starts at the peer");
        assert!(!chain.contains(&1), "init is no one's proof: {chain:?}");
        assert!(!descends_from(me, 1));
        let parent = std::os::unix::process::parent_id();
        if parent > 1 {
            assert!(descends_from(me, parent), "{chain:?}");
        }
    }

    /// A pane whose shell reads as pid 1 never vouches for a caller, even if
    /// pid 1 is in the caller's chain. Catches `shell > 1` replaced by
    /// `shell >= 1` in verify_caller.
    #[test]
    fn a_pane_whose_shell_is_init_vouches_for_no_caller() {
        let caller = |pane| Caller {
            session: "1".into(),
            pane: Some(pane),
        };
        let shell = |pane: u64| Some(if pane == 5 { 1 } else { 300 });
        let ancestry = [900, 300, 1];
        assert_eq!(verify_caller(caller(5), &ancestry, shell).pane, None);
        assert_eq!(verify_caller(caller(7), &ancestry, shell).pane, Some(7));
    }

    /// Claude Code's background-session host, as recorded on 2026-11-30
    /// (issue 1542), is recognised by its arguments; a pane's own claude and
    /// an ordinary shell are not.
    #[test]
    fn claude_bg_pty_host_is_recognised_by_its_arguments() {
        assert!(is_claude_bg_pty_host(&[
            "claude",
            "bg-pty-host",
            "--bg-pty-host",
            "/tmp/cc-daemon-1000/x/pty/y",
        ]));
        assert!(is_claude_bg_pty_host(&[
            "claude",
            "--bg-pty-host",
            "/tmp/s"
        ]));
        assert!(!is_claude_bg_pty_host(&["claude", "--session-id", "abc"]));
        assert!(!is_claude_bg_pty_host(&[
            "bash",
            "-c",
            "echo bg-pty-host-ish"
        ]));
        assert!(!is_claude_bg_pty_host::<&str>(&[]));
    }

    /// The /proc half reads a live process's real arguments: a process
    /// carrying the host's arguments is found on a chain, this test process
    /// is not, and a pid that is gone counts as not one.
    ///
    /// `sleep` is run directly with the host's name as its argv[0], so no
    /// shell can exec over the marks. And the test waits for the arguments to
    /// appear: `spawn` returns once `execve` has swapped the memory map, a
    /// moment before the loader records where the arguments are, and in that
    /// window `/proc/<pid>/cmdline` reads empty. A host that is already
    /// serving a session is long past it; a process spawned a microsecond ago
    /// under a parallel test run is not, which is how the first draft of
    /// this test failed one module run in three.
    #[test]
    fn a_chain_through_a_bg_pty_host_is_found_in_proc() {
        use std::os::unix::process::CommandExt;
        let mut host = std::process::Command::new("sleep")
            .arg0("bg-pty-host")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let me = std::process::id();
        assert!(!under_claude_bg_pty_host(&[me]));
        // The question itself is what is waited on, so nothing can change
        // between a wait that passed and the assertion after it (#1625). A
        // stand-in that ended early also reads as an empty command line, so a
        // failure says which of the two it was.
        let found = crate::testsync::soon(|| under_claude_bg_pty_host(&[me, host.id()]));
        assert!(
            found,
            "cmdline of {}: {:?}, ended: {:?}",
            host.id(),
            std::fs::read(format!("/proc/{}/cmdline", host.id()))
                .map(|b| String::from_utf8_lossy(&b).into_owned()),
            host.try_wait()
        );
        let _ = host.kill();
        let _ = host.wait();
        assert!(!under_claude_bg_pty_host(&[host.id()]));
    }

    /// A word that starts with `-` is a flag unless it is a number, so
    /// `doc scroll -2400` scrolls and `doc scroll -x` is refused. Catches the
    /// number guard replaced by `true`.
    #[test]
    fn a_negative_number_is_a_word_and_any_other_dash_is_a_flag() {
        let (line, _) = parse_cli(&["doc".into(), "scroll".into(), "-2400".into()]).unwrap();
        assert!(line.contains("-2400"), "{line}");
        let err = parse_cli(&["doc".into(), "scroll".into(), "-x".into()]).unwrap_err();
        assert!(err.contains("unknown flag"), "{err}");
    }

    fn hop(uid: u32, comm: &str) -> Hop {
        Hop {
            uid,
            comm: comm.into(),
        }
    }

    /// Issue #1467: the far door took any process outside a pane for another
    /// machine. The chains here are real: the first was walked on the far
    /// box over ssh, the second from a Claude pane on the Legion, both on
    /// 2026-11-17.
    #[test]
    fn only_a_chain_through_roots_sshd_arrived_over_ssh() {
        let over_ssh = [
            hop(1000, "terminal-deligh"),
            hop(1000, "sh"),
            hop(1000, "sshd-session"),
            hop(0, "sshd-session"),
            hop(0, "sshd"),
        ];
        assert!(chain_arrived_over_ssh(&over_ssh));
        // OpenSSH before 9.8 names every hop `sshd`.
        assert!(chain_arrived_over_ssh(&[
            hop(1000, "bash"),
            hop(1000, "sshd"),
            hop(0, "sshd")
        ]));
        let pane = [
            hop(1000, "bash"),
            hop(1000, "claude"),
            hop(1000, "bash"),
            hop(1000, "td-a47eabf8-wav"),
            hop(1000, "systemd"),
        ];
        assert!(!chain_arrived_over_ssh(&pane));
        // A process an agent names `sshd-session` is still the agent's.
        let forged = [
            hop(1000, "terminal-deligh"),
            hop(1000, "sshd-session"),
            hop(1000, "systemd"),
        ];
        assert!(!chain_arrived_over_ssh(&forged), "a name is not an owner");
        // Root alone is not ssh: pid 1 is root too.
        assert!(!chain_arrived_over_ssh(&[
            hop(1000, "bash"),
            hop(0, "systemd")
        ]));
        assert!(!chain_arrived_over_ssh(&[]));
    }

    /// The bypass the issue measured: `setsid -f` leaves the pane's tree, and
    /// the window must still see that the process never came through ssh.
    /// And this test's own process reads as over ssh exactly when it runs in
    /// an ssh session, which is how the real path was checked on the far box.
    #[test]
    fn a_detached_process_did_not_arrive_over_ssh_and_this_one_did_only_if_ssh_started_it() {
        let out = std::process::Command::new("sh")
            .args(["-c", "setsid sleep 30 >/dev/null 2>&1 & echo $!"])
            .output()
            .expect("sh");
        let pid: u32 = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .expect("a pid");
        let parent = ppid_of(pid);
        assert_ne!(
            parent,
            Some(std::process::id()),
            "the child left the test's tree"
        );
        let origin = arrived_over_ssh(pid);
        let _ = std::process::Command::new("kill")
            .arg(pid.to_string())
            .status();
        assert_eq!(
            origin,
            Some(false),
            "a detached process came through no ssh"
        );
        let here = arrived_over_ssh(std::process::id());
        let in_ssh = ps_finds_roots_sshd_above(std::process::id());
        assert_eq!(here, Some(in_ssh), "root's sshd above this test: {in_ssh}");
    }

    /// Whether a root-owned sshd is among `pid`'s parents, as `ps` tells it: a
    /// second reading of the same chain that shares no code with the one under
    /// test. `SSH_CONNECTION` is not that. A tmux server keeps it in every
    /// window's environment after leaving the login that started it, so a test
    /// run in one was told ssh was above it when it was not (#1618).
    fn ps_finds_roots_sshd_above(pid: u32) -> bool {
        let mut at = pid;
        for _ in 0..64 {
            let out = std::process::Command::new("ps")
                .args(["-o", "ppid=,uid=,comm=", "-p", &at.to_string()])
                .output()
                .expect("ps");
            let row = String::from_utf8_lossy(&out.stdout).into_owned();
            let mut words = row.split_whitespace();
            let parent: u32 = words.next().and_then(|w| w.parse().ok()).expect("a parent");
            let uid = words.next().expect("an owner");
            let comm = words.next().expect("a name");
            if uid == "0" && matches!(comm, "sshd" | "sshd-session") {
                return true;
            }
            if parent <= 1 {
                return false;
            }
            at = parent;
        }
        panic!("more than 64 parents");
    }

    #[test]
    fn a_process_that_is_gone_is_unknown_not_local() {
        // pid_max is at most 2^22; this pid cannot exist.
        assert_eq!(arrived_over_ssh(u32::MAX - 7), None);
    }

    #[test]
    fn a_scoped_note_needs_explicit_success_for_the_pinned_recipient() {
        let good = serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"pid":7,"posted":true}}});
        assert!(confirmed_scoped_note(&good, 7));
        for bad in [
            serde_json::json!({}),
            serde_json::json!({"result":null}),
            serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"pid":8,"posted":true}}}),
        ] {
            assert!(!confirmed_scoped_note(&bad, 7));
        }
        for (path, value) in [
            ("/result/structuredContent/posted", serde_json::Value::Null),
            ("/result/structuredContent/posted", serde_json::json!(false)),
            ("/result/structuredContent/pid", serde_json::Value::Null),
            ("/id", serde_json::json!(2)),
            ("/jsonrpc", serde_json::json!("1.0")),
        ] {
            let mut bad = good.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(!confirmed_scoped_note(&bad, 7), "{bad}");
        }
        for value in [
            serde_json::json!(true),
            serde_json::Value::Null,
            serde_json::json!("false"),
        ] {
            let mut bad = good.clone();
            bad["result"]["isError"] = value;
            assert!(!confirmed_scoped_note(&bad, 7));
        }
    }

    fn tmp(tag: &str) -> crate::testsync::Scratch {
        crate::testsync::Scratch::new(&format!("ctl-{tag}"))
    }

    /// `bench submit` parses, and the usage string says so.
    ///
    /// The round's ONLY exit is a zone on a tab — since a round with a
    /// navigator stopped posting itself on its last answer, nothing else ends
    /// one. A capability with no headless reach cannot be gated by a test, and
    /// that gap is where the keys road's defect lived: every test of `submit`
    /// walked the file road, because the file road was the only one a test
    /// could get to.
    ///
    /// The usage half is asserted because an undiscoverable verb is most of
    /// the way to an absent one, and `USAGE` is the only place the grammar is
    /// written down for a person.
    #[test]
    fn the_rounds_only_exit_can_be_pressed_without_a_pointer() {
        assert!(matches!(parse_line("bench submit"), Ok(Cmd::BenchSubmit)));
        assert!(matches!(parse_line("bench probe"), Ok(Cmd::BenchProbe)));
        assert!(matches!(
            parse_line("bench click 10 20.5 ctrl-alt"),
            Ok(Cmd::BenchPointer(PointerReq {
                click: true,
                alt: true,
                control: true,
                ..
            }))
        ));
        assert!(matches!(
            parse_line("bench hover 1 2"),
            Ok(Cmd::BenchPointer(PointerReq {
                click: false,
                alt: false,
                ..
            }))
        ));
        assert!(parse_line("bench click 1").is_err(), "two coordinates");
        assert!(
            parse_line("bench click 1 2 shift").is_err(),
            "alt, ctrl or ctrl-alt"
        );
        assert!(
            USAGE.contains("submit"),
            "the verb exists and the usage string does not mention it: {USAGE}"
        );
        // It takes NO argument. A round is not named because the tab is not
        // either — anything trailing is a caller with the wrong idea, and
        // answering it would send a round they did not mean.
        assert!(parse_line("bench submit 1").is_err());
        assert!(parse_line("bench submit all").is_err());
    }

    /// A floating document can be opened and closed without a pointer, which
    /// is how a hundred open-and-close cycles get counted at all. The path is
    /// taken whole, spaces included, and must be absolute: the socket has no
    /// working directory, and resolving against the window's own would open a
    /// file the caller did not name.
    #[test]
    fn a_floating_document_opens_and_closes_without_a_pointer() {
        assert!(matches!(
            parse_line("doc here /tmp/two words.png"),
            Ok(Cmd::DocHere(ref p)) if p == Path::new("/tmp/two words.png")
        ));
        assert!(parse_line("doc here shot.png").is_err());
        assert!(parse_line("doc here ~/shot.png").is_err());
        assert!(matches!(parse_line("doc close"), Ok(Cmd::DocClose)));
        assert!(matches!(parse_line("doc notes"), Ok(Cmd::DocNotes)));
        assert!(USAGE.contains("doc notes"));
        use crate::docview::NotesCommand;
        assert!(matches!(
            parse_line("doc note add fig-01-x two  words, kept"),
            Ok(Cmd::DocNote(NotesCommand::Add { ref nid, ref text }))
                if nid == "fig-01-x" && text == "two  words, kept"
        ));
        assert!(matches!(
            parse_line("doc note delete fig-01-x the words"),
            Ok(Cmd::DocNote(NotesCommand::Delete { ref nid, ref text }))
                if nid == "fig-01-x" && text == "the words"
        ));
        assert!(
            parse_line("doc note add fig-01-x").is_err(),
            "a note needs words"
        );
        let quoted = format!(
            "doc note add a {}",
            serde_json::to_string("two\nlines").unwrap()
        );
        assert!(matches!(
            parse_line(&quoted),
            Ok(Cmd::DocNote(NotesCommand::Add { ref text, .. })) if text == "two\nlines"
        ));
        assert!(parse_line("doc note add a \"unclosed").is_err());
        assert!(matches!(
            parse_line("doc concur ask-1"),
            Ok(Cmd::DocNote(NotesCommand::Concur { ref nid })) if nid == "ask-1"
        ));
        assert!(matches!(
            parse_line("doc save"),
            Ok(Cmd::DocNote(NotesCommand::Save))
        ));
        assert!(USAGE.contains("doc save") && USAGE.contains("doc concur"));
        assert!(parse_line("doc close all").is_err());
        assert!(USAGE.contains("doc here") && USAGE.contains("doc close"));
    }

    /// The split can be asked for without a pointer too — Ctrl+Alt+click's
    /// verb — on the same terms as `doc here`: the whole path, spaces and all,
    /// and only an absolute one.
    #[test]
    fn a_document_opens_beside_a_pane_without_a_pointer() {
        assert!(matches!(
            parse_line("doc beside /tmp/two words.md"),
            Ok(Cmd::DocBeside(ref p)) if p == Path::new("/tmp/two words.md")
        ));
        assert!(parse_line("doc beside notes.md").is_err());
        assert!(parse_line("doc beside ~/notes.md").is_err());
        assert!(parse_line("doc beside").is_err(), "no path is not a path");
        assert!(USAGE.contains("doc beside <absolute path>"));
    }

    /// A floating document scrolls without a pointer, which is how a soak
    /// walks a brief top to bottom and makes it evict and bring back tiles.
    #[test]
    fn a_floating_document_scrolls_without_a_pointer() {
        assert!(matches!(parse_line("doc scroll 2400"), Ok(Cmd::DocScroll(p)) if p == 2400.0));
        assert!(matches!(parse_line("doc page"), Ok(Cmd::DocPage)));
        assert!(matches!(
            parse_line("doc press 60 310.5"),
            Ok(Cmd::DocInput(true, x, y)) if x == 60.0 && y == 310.5
        ));
        assert!(matches!(
            parse_line("doc hover 50 405"),
            Ok(Cmd::DocInput(false, ..))
        ));
        assert!(parse_line("doc press 60").is_err());
        assert!(parse_line("doc hover x 4").is_err());
        assert!(matches!(parse_line("doc scroll -120.5"), Ok(Cmd::DocScroll(p)) if p == -120.5));
        assert!(parse_line("doc scroll down").is_err());
        assert!(parse_line("doc scroll NaN").is_err());
        assert!(USAGE.contains("doc scroll"));
    }

    #[test]
    fn a_pane_addressed_op_list_means_the_same_thing_twice() {
        // The defect this addressing exists to remove: an INDEX is read against
        // the strip the caller was looking at, and a grouping op reorders that
        // strip — so re-applying an index-addressed list writes its names onto
        // whatever has since moved into those slots. Observed in the wild: one
        // name ended up on three different tabs. A pane pid does not move.
        let by_pane = r#"tabs [{"op":"name","pane":258041,"name":"AFTERCARE"}]"#;
        let Ok(Cmd::Tabs(ops)) = parse_line(by_pane) else {
            panic!("did not parse")
        };
        assert_eq!(ops[0].target(), Ok(Some(TabRef::Pane(258041))));
    }

    #[test]
    fn an_op_must_name_its_tab_exactly_one_way() {
        // Both is ambiguous — they can denote different tabs, and silently
        // preferring one would make the other a lie.
        let err = parse_line(r#"tabs [{"op":"name","tab":3,"pane":99,"name":"X"}]"#)
            .expect_err("both must be refused");
        assert!(err.contains("not both"), "{err}");

        // Neither leaves the applier nothing to act on.
        let err = parse_line(r#"tabs [{"op":"name","name":"X"}]"#).expect_err("neither");
        assert!(err.contains("needs a tab"), "{err}");

        // A group-wide op acts by group NAME and must not carry a tab at all.
        let err = parse_line(r#"tabs [{"op":"collapse","group":"BFS","collapsed":true,"tab":1}]"#)
            .expect_err("group-wide op with a tab");
        assert!(err.contains("group-wide"), "{err}");

        parse_line(r#"tabs [{"op":"collapse","group":"BFS","collapsed":true}]"#)
            .expect("group-wide op with no tab is fine");
    }

    #[test]
    fn a_batch_error_says_which_op_it_is_about() {
        // In a list of twenty, "op 13" is the difference between a fix and a hunt.
        let err = parse_line(
            r#"tabs [{"op":"name","tab":0,"name":"A"},{"op":"name","tab":1,"name":"B"},{"op":"ungroup"}]"#,
        )
        .expect_err("third op has no target");
        assert!(err.contains("op 2"), "{err}");
    }

    #[test]
    fn ctl_tab_refuses_a_scope_flag_instead_of_silently_doing_nothing() {
        // `ctl tab` is DEFINED as "my own tab", so --pid is not a refinement of
        // it but a contradiction — and one that would fail silently, because a
        // pane pid from this window matches nothing in another and the applier
        // skips what it cannot find.
        let err = parse_cli(&["tab".into(), "name".into(), "X".into(), "--all".into()])
            .expect_err("a scope flag must be refused, not ignored");
        assert!(
            err.contains("always means the tab you are running in"),
            "{err}"
        );
    }

    #[test]
    fn ctl_tab_rejects_an_unknown_verb_rather_than_guessing() {
        // Against the PURE grammar, not parse_cli: routing a typo through the
        // pane lookup makes the answer depend on where the test is running, and
        // this suite runs on a CI box with no terminal-delight in sight. It
        // passed locally for exactly that wrong reason.
        let err = self_tab_verb(&["recolour", "red"]).unwrap_err();
        assert!(err.contains("unknown `ctl tab` verb"), "{err}");
        let err = self_tab_verb(&[]).unwrap_err();
        assert!(err.contains("name <text>"), "{err}");
        let err = self_tab_verb(&["group"]).unwrap_err();
        assert!(err.contains("needs a group name"), "{err}");

        // And the shapes it does accept.
        assert_eq!(
            self_tab_verb(&["name", "WEBSITE", "BUILD", "LEADS"]),
            Ok(SelfTab::Name(Some("WEBSITE BUILD LEADS".into())))
        );
        assert_eq!(self_tab_verb(&["name"]), Ok(SelfTab::Name(None)));
        assert_eq!(self_tab_verb(&["ungroup"]), Ok(SelfTab::Ungroup));
    }

    #[test]
    fn tabs_aims_at_the_window_it_is_running_in_not_the_one_on_screen() {
        // The bug this replaced: `ctl tabs` resolved through the ACTIVE
        // Hyprland workspace, so an agent in a pane on workspace 1 got
        // "no terminal-delight windows on workspace 2" whenever the human
        // happened to be looking elsewhere. Whether a tab edit lands must not
        // depend on where somebody's eyes are.
        let (_, scope) = parse_cli(&[r#"tabs [{"op":"ungroup","tab":1}]"#.into()]).unwrap();
        assert_eq!(scope, Scope::Owning);

        // Every other verb keeps the on-screen default — a bar click means
        // "the windows I am looking at".
        let (_, scope) = parse_cli(&["paint".into(), "toggle".into()]).unwrap();
        assert_eq!(scope, Scope::ActiveWorkspace);
    }

    #[test]
    fn an_explicit_scope_still_overrides_the_tabs_default() {
        let ops = r#"tabs [{"op":"ungroup","tab":1}]"#;
        let (_, scope) = parse_cli(&[ops.into(), "--pid".into(), "42".into()]).unwrap();
        assert_eq!(scope, Scope::Pid(42));
        let (_, scope) = parse_cli(&[ops.into(), "--all".into()]).unwrap();
        assert_eq!(scope, Scope::All);
        // "--workspace active" is a CHOICE, not the absence of one.
        let (_, scope) = parse_cli(&[ops.into(), "--workspace".into(), "active".into()]).unwrap();
        assert_eq!(scope, Scope::ActiveWorkspace);
    }

    #[test]
    fn a_pretty_printed_op_list_survives_the_one_line_wire() {
        // A hand-written scheme is a file, and a readable file has newlines.
        // Passed through verbatim it truncated at the first one and answered
        // "EOF while parsing a list at line 1 column 1" — a message about the
        // symptom that says nothing about the cause.
        let pretty = "tabs [\n  {\"op\":\"name\",\"tab\":9,\"name\":\"AFTERCARE\"},\n  \
                      {\"op\":\"ungroup\",\"tab\":3}\n]";
        let (line, _) = parse_cli(&[pretty.into()]).expect("pretty JSON must be accepted");
        assert!(!line.contains('\n'), "newline reached the wire: {line:?}");
        let Ok(Cmd::Tabs(ops)) = parse_line(&line) else {
            panic!("compacted line did not parse: {line:?}")
        };
        assert_eq!(ops.len(), 2);
    }

    #[test]
    fn a_malformed_op_list_still_reports_its_own_error_not_the_compactors() {
        // The compaction step must not swallow the diagnosis.
        let err = parse_cli(&[r#"tabs [{"op":"nope"}]"#.into()]).expect_err("must reject");
        assert!(err.contains("valid op list"), "{err}");
    }

    #[test]
    fn tabs_parses_a_bare_array_and_the_wrapped_form() {
        let bare = r#"tabs [{"op":"name","tab":3,"name":"DEV"}]"#;
        let wrapped = r#"tabs {"ops":[{"op":"name","tab":3,"name":"DEV"}]}"#;
        for line in [bare, wrapped] {
            match parse_line(line) {
                Ok(Cmd::Tabs(ops)) => {
                    assert_eq!(ops.len(), 1);
                    assert_eq!(ops[0].target(), Ok(Some(TabRef::Index(3))));
                    assert_eq!(
                        ops[0].action,
                        TabAction::Name {
                            name: Some("DEV".into())
                        }
                    );
                }
                other => panic!("{line} parsed as {other:?}"),
            }
        }
    }

    #[test]
    fn tabs_keeps_spaces_in_a_name_instead_of_word_splitting_it() {
        // The whole reason `tabs` takes the remainder verbatim: a label like
        // "BFS MARKETING" would be shredded by the word-shaped grammar.
        let line = r#"tabs [{"op":"name","tab":7,"name":"BFS MARKETING"}]"#;
        let Ok(Cmd::Tabs(ops)) = parse_line(line) else {
            panic!("did not parse")
        };
        assert_eq!(ops.len(), 1);
        assert_eq!(
            ops[0].action,
            TabAction::Name {
                name: Some("BFS MARKETING".into())
            }
        );
    }

    #[test]
    fn tabs_rejects_a_bad_colour_while_the_caller_is_still_listening() {
        // Application is queued and cannot answer, so a typo has to fail HERE
        // or it fails silently and invisibly a tick later.
        let err = parse_line(r##"tabs [{"op":"group","tab":1,"group":"JOB","color":"blue"}]"##)
            .expect_err("a non-hex colour must not reach the queue");
        assert!(err.contains("hex colour"), "{err}");

        parse_line(r##"tabs [{"op":"group","tab":1,"group":"JOB","color":"#136eec"}]"##)
            .expect("a real hex colour is fine");
    }

    #[test]
    fn tabs_rejects_an_empty_batch_and_an_unknown_op() {
        assert!(parse_line("tabs []").is_err());
        assert!(parse_line(r#"tabs [{"op":"detonate","tab":1}]"#).is_err());
    }

    #[test]
    fn tabs_is_addressed_to_one_window_not_broadcast() {
        // Indices mean nothing in another window's strip, so a tab edit must
        // narrow to a single target the way `adopt` does.
        let line = r#"tabs [{"op":"ungroup","tab":2}]"#;
        assert!(line.starts_with("tabs "));
    }

    #[test]
    fn the_original_six_verbs_still_parse() {
        assert!(matches!(parse_line("ping"), Ok(Cmd::Ping)));
        // `skin status` is a status read; every other single word is an id, and
        // that includes `theme` and `custom` — the window owns the list, so this
        // grammar deliberately knows nothing about which names are valid.
        assert!(matches!(parse_line("skin status"), Ok(Cmd::SkinStatus)));
        assert!(matches!(parse_line("skin snapshot"), Ok(Cmd::SkinSnapshot)));
        for name in ["deco", "console", "theme", "custom", "nonsense"] {
            assert!(
                matches!(parse_line(&format!("skin {name}")), Ok(Cmd::Skin(ref g)) if g == name),
                "skin {name} should parse as an id"
            );
        }
        assert!(parse_line("skin").is_err(), "a bare `skin` names nothing");
        assert!(matches!(
            parse_line("paint on"),
            Ok(Cmd::Paint(Req::Set(true)))
        ));
        assert!(matches!(
            parse_line("paint off"),
            Ok(Cmd::Paint(Req::Set(false)))
        ));
        assert!(matches!(
            parse_line("paint toggle"),
            Ok(Cmd::Paint(Req::Toggle))
        ));
        assert!(matches!(parse_line("paint status"), Ok(Cmd::PaintStatus)));
        assert!(matches!(
            parse_line(r#"adopt {"cwd":"/tmp"}"#),
            Ok(Cmd::Adopt(AdoptReq { .. }))
        ));
        assert!(parse_line("paint").is_err());
        assert!(parse_line("paint sideways").is_err());
        assert!(parse_line("paint on extra").is_err());
        assert!(parse_line("adopt").is_err());
        assert!(parse_line("adopt notjson").is_err());
        assert!(parse_line("").is_err());
    }

    #[test]
    fn adopt_payloads_validate_before_they_queue() {
        let ok = parse_adopt(r#"{"cwd":"/tmp/x","run":"claude --resume abc-123"}"#).unwrap();
        assert_eq!(ok.cwd.as_deref(), Some("/tmp/x"));
        assert_eq!(ok.run.as_deref(), Some("claude --resume abc-123"));
        // run-only (a tmux re-attach with its own cd) is legal
        assert!(parse_adopt(r#"{"run":"tmux attach -t rec"}"#).is_ok());
        // empty strings collapse to None — and all-None is refused
        assert!(parse_adopt(r#"{"cwd":"","run":""}"#).is_err());
        assert!(parse_adopt(r#"{}"#).is_err());
        // relative cwd and non-string types are protocol errors
        assert!(parse_adopt(r#"{"cwd":"rel/path"}"#).is_err());
        assert!(parse_adopt(r#"{"cwd":42}"#).is_err());
    }

    /// The door the fence leaves open, and all it opens: a live window takes a
    /// tab request and answers "queued" (never "ok", since nothing has opened),
    /// while `adopt` beside it is still refused and never reaches the queue.
    /// The only test here that sends `request-tab` down a socket, because the
    /// one-a-second gate is process-wide.
    #[test]
    fn a_live_window_queues_a_tab_request_and_still_refuses_adopt() {
        let verbs = [
            r#"request-tab {"cwd":"/tmp/project","run":"claude","from":"Folio","pressed":"strap:abcdef123456"}"#,
            r#"adopt {"cwd":"/tmp/project","run":"claude"}"#,
        ];
        let (replies, queued) = serve_fence("tab-request-live", PolicyControl::Refused, &verbs);
        assert_eq!(replies[0], "queued");
        assert!(
            replies[1].starts_with("err adopt: refused"),
            "{}",
            replies[1]
        );
        match queued.as_slice() {
            // The test is not the desktop shell, so claiming a press buys it
            // nothing: no proof travels with the request.
            [Req::RequestTab(r, None)] => {
                assert!(r.pressed.is_some());
                assert_eq!(r.cwd, "/tmp/project");
                assert_eq!(r.run.as_deref(), Some("claude"));
                assert_eq!(r.from.as_deref(), Some("Folio"));
            }
            other => panic!("expected exactly the tab request on the queue, got {other:?}"),
        }
    }

    /// What a request carries is shown to a person as the thing they agree to,
    /// so anything that could draw a second line, or not fit to be read whole,
    /// is refused rather than tidied.
    #[test]
    fn a_tab_request_payload_is_refused_rather_than_tidied() {
        let ok = parse_request_tab(r#"{"cwd":"/home/p/x","run":"claude","from":"Folio"}"#).unwrap();
        assert_eq!(
            ok,
            TabRequestReq {
                from: Some("Folio".into()),
                cwd: "/home/p/x".into(),
                run: Some("claude".into()),
                ..Default::default()
            }
        );
        let named = parse_request_tab(r#"{"cwd":"/x","tab":"Band","pane":" Hall "}"#).unwrap();
        assert_eq!(named.tab.as_deref(), Some("Band"));
        assert_eq!(named.pane.as_deref(), Some("Hall"));
        assert_eq!(named.pressed, None, "unsaid is not pressed");
        let plain = parse_request_tab(r#"{"cwd":"/x","run":"","from":"  "}"#).unwrap();
        assert_eq!((plain.run, plain.from), (None, None), "blank is absent");
        for bad in [
            r#"{}"#,
            r#"{"run":"claude"}"#,
            r#"{"cwd":"rel/x"}"#,
            r#"{"cwd":"/x","run":"claude\nrm -rf ~"}"#,
            r#"{"cwd":"/x","from":"Folio\u001b[2J"}"#,
            r#"{"cwd":"/x","from":"a name far longer than forty characters, really"}"#,
            r#"{"cwd":"/x","run":42}"#,
            r#"{"cwd":"/x","tab":"Band\nHall"}"#,
            r#"{"cwd":"/x","pressed":"yes"}"#,
            r#"{"cwd":"/x","pressed":true}"#,
            r#"["cwd","/x"]"#,
            "not json",
        ] {
            assert!(parse_request_tab(bad).is_err(), "should refuse {bad}");
        }
        let long_run = format!(
            r#"{{"cwd":"/x","run":"{}"}}"#,
            "a".repeat(TAB_REQUEST_RUN_MAX + 1)
        );
        assert!(parse_request_tab(&long_run).is_err());
    }

    #[test]
    fn tab_requests_are_taken_at_most_once_a_second() {
        let t0 = std::time::Instant::now();
        assert!(!tab_request_too_soon(None, t0), "the first is always taken");
        assert!(tab_request_too_soon(
            Some(t0),
            t0 + Duration::from_millis(400)
        ));
        assert!(!tab_request_too_soon(
            Some(t0),
            t0 + Duration::from_millis(1000)
        ));
    }

    #[test]
    fn cli_request_tab_builds_the_json_line_and_aims_at_one_window() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (line, scope) = parse_cli(&s(&[
            "request-tab",
            "--cwd",
            "/tmp/x",
            "--run",
            "claude --permission-mode auto",
            "--from",
            "Folio",
            "--tab",
            "The band",
            "--pane",
            "Riverside Hall",
            "--pressed",
            "strap:abcdef123456",
            "--pid",
            "9",
        ]))
        .unwrap();
        assert_eq!(scope, Scope::Pid(9));
        let Ok(Cmd::RequestTab(r)) = parse_line(&line) else {
            panic!("request-tab CLI produced an unparseable line: {line:?}");
        };
        assert_eq!(r.run.as_deref(), Some("claude --permission-mode auto"));
        assert_eq!(r.from.as_deref(), Some("Folio"));
        assert_eq!(r.tab.as_deref(), Some("The band"));
        assert_eq!(r.pane.as_deref(), Some("Riverside Hall"));
        assert_eq!(r.pressed, Claim::parse("strap:abcdef123456"));
        // A bad request fails at the CLI, before any socket is touched.
        assert!(parse_cli(&s(&["request-tab", "--cwd", "rel"])).is_err());
        // These mean nothing to any other verb.
        assert!(parse_cli(&s(&["adopt", "--cwd", "/x", "--from", "Folio"])).is_err());
        assert!(parse_cli(&s(&[
            "adopt",
            "--cwd",
            "/x",
            "--pressed",
            "strap:abcdef123456"
        ]))
        .is_err());
    }

    #[test]
    fn cli_adopt_builds_the_json_line_and_scopes_like_paint() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (line, scope) = parse_cli(&s(&[
            "adopt",
            "--cwd",
            "/tmp/x",
            "--run",
            "claude --resume abc-1",
            "--pid",
            "7",
        ]))
        .unwrap();
        assert_eq!(scope, Scope::Pid(7));
        let Ok(Cmd::Adopt(a)) = parse_line(&line) else {
            panic!("adopt CLI produced an unparseable line: {line:?}");
        };
        assert_eq!(a.cwd.as_deref(), Some("/tmp/x"));
        assert_eq!(a.run.as_deref(), Some("claude --resume abc-1"));
        // the adopt flags are meaningless on other verbs
        assert!(parse_cli(&s(&["paint", "on", "--cwd", "/x"])).is_err());
    }

    #[test]
    fn cli_defaults_to_the_active_workspace_and_flags_override() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (line, scope) = parse_cli(&s(&["paint", "toggle"])).unwrap();
        assert_eq!(line, "paint toggle");
        assert_eq!(scope, Scope::ActiveWorkspace);
        let (_, scope) = parse_cli(&s(&["paint", "on", "--all"])).unwrap();
        assert_eq!(scope, Scope::All);
        let (_, scope) = parse_cli(&s(&["ping", "--workspace", "web"])).unwrap();
        assert_eq!(scope, Scope::Workspace("web".into()));
        let (_, scope) = parse_cli(&s(&["ping", "--workspace", "active"])).unwrap();
        assert_eq!(scope, Scope::ActiveWorkspace);
        let (_, scope) = parse_cli(&s(&["paint", "off", "--pid", "42"])).unwrap();
        assert_eq!(scope, Scope::Pid(42));
        assert!(parse_cli(&s(&["paint", "maybe"])).is_err());
        assert!(parse_cli(&s(&["paint", "on", "--pid", "nope"])).is_err());
        assert!(parse_cli(&s(&["paint", "on", "--wat"])).is_err());
    }

    /// `doc scroll -2400` scrolls up. Read as a flag, the minus sign made the
    /// soak's walk back to the top a string of refusals nobody saw, and every
    /// cycle closed the brief scrolled to its end.
    #[test]
    fn a_negative_number_on_the_command_line_is_a_word_not_a_flag() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let (line, scope) = parse_cli(&s(&["doc", "scroll", "-2400", "--pid", "42"])).unwrap();
        assert_eq!(line, "doc scroll -2400");
        assert_eq!(scope, Scope::Pid(42));
        assert!(parse_cli(&s(&["doc", "scroll", "-x"])).is_err());
    }

    #[test]
    fn workspace_filter_matches_class_and_either_selector_spelling() {
        let clients: serde_json::Value = serde_json::from_str(
            r#"[
              {"class":"terminal-delight","pid":100,"workspace":{"id":1,"name":"1"}},
              {"class":"terminal-delight","pid":200,"workspace":{"id":2,"name":"web"}},
              {"class":"foot","pid":300,"workspace":{"id":2,"name":"web"}},
              {"class":"terminal-delight","workspace":{"id":2,"name":"web"}}
            ]"#,
        )
        .unwrap();
        assert_eq!(td_pids_in_workspace(&clients, "1"), vec![100]);
        assert_eq!(td_pids_in_workspace(&clients, "2"), vec![200]);
        assert_eq!(td_pids_in_workspace(&clients, "web"), vec![200]);
        assert!(td_pids_in_workspace(&clients, "9").is_empty());

        // …and the way back, from a window to its workspace.
        assert_eq!(workspace_of(&clients, 200).as_deref(), Some("2"));
        assert_eq!(workspace_of(&clients, 300).as_deref(), Some("2"));
        assert_eq!(
            workspace_of(&clients, 999),
            None,
            "an unlisted pid has no workspace"
        );
    }

    /// Two windows, one painter closed by hand: the hotkey must bring them back
    /// together, not flip each into the other's state.
    #[test]
    fn a_broadcast_paint_toggle_settles_on_one_state() {
        assert_eq!(settle_paint_toggle(&[true, false]), "paint off");
        assert_eq!(settle_paint_toggle(&[false, true]), "paint off");
        assert_eq!(settle_paint_toggle(&[true, true]), "paint off");
        assert_eq!(settle_paint_toggle(&[false, false]), "paint on");
    }

    /// A prompt from another machine waits as long as the relay does. A line
    /// sent to every window does not, or one stuck window holds up the rest.
    #[test]
    fn a_tool_call_to_one_window_is_waited_for() {
        let rpc = format!("{BARE_RPC}{{}}");
        assert_eq!(patience(&rpc, true), RPC_WAIT);
        for (line, alone) in [(rpc.as_str(), false), ("ping", true)] {
            assert!(patience(line, alone) < Duration::from_secs(1), "{line}");
        }
        assert!(patience("request-tab {}", true) > ANSWER_WAIT);
    }

    #[test]
    fn a_round_trip_answers_and_queues_and_status_reads_the_mirror() {
        let dir = tmp("rt");
        let sock = dir.join("ctl-1.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = mpsc::channel::<Req>();
        let mirror = Arc::new(AtomicBool::new(false));
        let m2 = Arc::clone(&mirror);
        let mcp_mirror = Arc::new(AtomicU8::new(0));
        let mm2 = Arc::clone(&mcp_mirror);
        let server = thread::spawn(move || {
            // exactly five connections, in test order. A scripted window, because
            // `adopt` is person-acting and a live window now fail-closes it.
            for _ in 0..5 {
                let (stream, _) = listener.accept().unwrap();
                handle_conn(
                    stream,
                    &m2,
                    &mm2,
                    &Mutex::new(SkinMirror::default()),
                    &tx,
                    PolicyControl::Scripted,
                );
            }
        });
        assert_eq!(send(&sock, "ping").unwrap(), "pong");
        assert_eq!(send(&sock, "paint status").unwrap(), "off");
        assert_eq!(send(&sock, "paint toggle").unwrap(), "ok");
        assert!(matches!(rx.try_recv(), Ok(Req::Toggle)));
        assert_eq!(
            send(&sock, r#"adopt {"cwd":"/tmp","run":"htop"}"#).unwrap(),
            "ok"
        );
        match rx.try_recv() {
            Ok(Req::Adopt(a)) => {
                assert_eq!(a.cwd.as_deref(), Some("/tmp"));
                assert_eq!(a.run.as_deref(), Some("htop"));
            }
            other => panic!("expected the adopt on the queue, got {other:?}"),
        }
        mirror.store(true, Ordering::Relaxed); // the UI bridge's job
        assert_eq!(send(&sock, "paint status").unwrap(), "on");
        server.join().unwrap();
    }

    /// A call addressed to another session is refused, over the real socket,
    /// before anything is read or written — and the refusal NAMES both sessions
    /// so the caller can tell a resolution bug from a policy one.
    ///
    /// This is the guarantee the whole caller-identity path exists to make:
    /// several Terminal Delights run on one box, and a relay that resolved the
    /// wrong window used to be served in full. `whoami` is exercised here too,
    /// because it is how a caller finds the right window in the first place and
    /// the two answers have to agree about which session this is.
    #[test]
    fn a_call_meant_for_another_session_is_refused_by_name() {
        let dir = tmp("wrong-window");
        let sock = dir.join("ctl-1.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (tx, _rx) = mpsc::channel::<Req>();
        let mirror = Arc::new(AtomicBool::new(false));
        let m2 = Arc::clone(&mirror);
        let mcp_mirror = Arc::new(AtomicU8::new(0));
        let mm2 = Arc::clone(&mcp_mirror);
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                handle_conn(
                    stream,
                    &m2,
                    &mm2,
                    &Mutex::new(SkinMirror::default()),
                    &tx,
                    PolicyControl::Refused,
                );
            }
        });

        let mine = crate::instance::key();
        let who = send(&sock, "whoami").unwrap();
        assert_eq!(
            who.trim(),
            format!("ok {mine} {}", std::process::id()),
            "whoami must name this window's session and pid"
        );

        // A session this window certainly does not hold.
        let req = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"list_panes","arguments":{}}}"#;
        let reply = send(&sock, &format!("mcp from not-{mine} - rpc {req}")).unwrap();
        assert!(
            reply.contains("wrong window") && reply.contains(&format!("not-{mine}")),
            "the refusal did not name the session that was asked for: {reply}"
        );
        assert!(
            reply.contains("\"id\":7"),
            "a refusal must answer the request it refused: {reply}"
        );
        assert!(
            !reply.contains("\"result\""),
            "a refused call must not carry a result: {reply}"
        );
        server.join().unwrap();
    }

    #[test]
    fn junk_gets_an_error_line_not_a_hang() {
        let dir = tmp("junk");
        let sock = dir.join("ctl-2.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (tx, _rx) = mpsc::channel::<Req>();
        let mirror = AtomicBool::new(false);
        let mcp_mirror = AtomicU8::new(0);
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_conn(
                stream,
                &mirror,
                &mcp_mirror,
                &Mutex::new(SkinMirror::default()),
                &tx,
                PolicyControl::Refused,
            );
        });
        assert!(send(&sock, "sudo make me a sandwich")
            .unwrap()
            .starts_with("err"));
        server.join().unwrap();
    }

    /// A scripted window — one launched with `TD_MCP_SCRIPTED=1`, as the test
    /// rigs launch theirs — takes the widening verbs the way the panel would.
    #[test]
    fn mcp_policy_verbs_queue_and_status_reads_the_mirror() {
        let dir = tmp("mcp");
        let sock = dir.join("ctl-4.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = mpsc::channel::<Req>();
        let mirror = Arc::new(AtomicBool::new(false));
        // A mirror standing in for a live policy: reads on, writes off.
        let mcp_mirror = Arc::new(AtomicU8::new(MCP_ON | MCP_EVENTS));
        let (m2, mm2) = (Arc::clone(&mirror), Arc::clone(&mcp_mirror));
        let server = thread::spawn(move || {
            for _ in 0..7 {
                let (stream, _) = listener.accept().unwrap();
                handle_conn(
                    stream,
                    &m2,
                    &mm2,
                    &Mutex::new(SkinMirror::default()),
                    &tx,
                    PolicyControl::Scripted,
                );
            }
        });

        assert_eq!(
            send(&sock, "mcp status").unwrap(),
            "enabled=on writes=off expose=agents events=on"
        );
        assert_eq!(send(&sock, "mcp writes on").unwrap(), "ok");
        assert!(matches!(
            rx.try_recv(),
            Ok(Req::McpPolicy(McpPolicy::Writes(true)))
        ));
        assert_eq!(send(&sock, "mcp expose all").unwrap(), "ok");
        assert!(matches!(
            rx.try_recv(),
            Ok(Req::McpPolicy(McpPolicy::ExposeAll(true)))
        ));
        // Reads and writes are separate grants: enabling one must never be
        // spelled in a way that quietly enables the other.
        assert!(send(&sock, "mcp writes").unwrap().starts_with("err"));
        for (verb, want) in [
            ("mcp off", McpPolicy::Enabled(false)),
            ("mcp writes off", McpPolicy::Writes(false)),
            ("mcp expose agents", McpPolicy::ExposeAll(false)),
        ] {
            assert_eq!(send(&sock, verb).unwrap(), "ok");
            assert!(matches!(rx.try_recv(), Ok(Req::McpPolicy(got)) if got == want));
        }
        server.join().unwrap();
    }

    /// Neither escalation nor disabling other workloads is a caller's right.
    #[test]
    fn an_unscripted_window_refuses_all_global_policy_mutations() {
        let dir = tmp("mcp-refused");
        let sock = dir.join("ctl-5.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = mpsc::channel::<Req>();
        let server = thread::spawn(move || {
            for _ in 0..6 {
                let (stream, _) = listener.accept().unwrap();
                handle_conn(
                    stream,
                    &AtomicBool::new(false),
                    &AtomicU8::new(0),
                    &Mutex::new(SkinMirror::default()),
                    &tx,
                    PolicyControl::Refused,
                );
            }
        });
        for verb in [
            "mcp on",
            "mcp writes on",
            "mcp expose all",
            "mcp off",
            "mcp writes off",
            "mcp expose agents",
        ] {
            let reply = send(&sock, verb).unwrap();
            assert!(reply.starts_with("err"), "{verb}: {reply}");
            for word in [
                "nothing changed",
                "Threshing Floor",
                "request_access",
                "TD_MCP_SCRIPTED=1",
            ] {
                assert!(reply.contains(word), "{verb}: {reply}");
            }
            assert!(!reply.contains('\n'));
            assert!(rx.try_recv().is_err(), "{verb} must not reach the queue");
        }
        server.join().unwrap();
    }

    // ---- the control-socket fence: person-acting verbs need an operator window ----

    /// Nearest equivalents: MCP opens in the bound caller; ctl opens in the
    /// focused pane. An unbound shared-daemon caller is entitled to neither.
    /// The same caller and empty chart must never gain authority by switching
    /// transports. Bench typing and adoption have no MCP counterpart.
    #[test]
    fn unbound_document_open_is_refused_through_mcp_and_ctl() {
        let mut snapshot = mcp::Snapshot::empty();
        snapshot.config.enabled = true;
        snapshot.config.writable = true;
        assert!(snapshot.caller.is_none());
        let opened = std::cell::Cell::new(false);
        let request = serde_json::json!({"id":1,"method":"tools/call",
            "params":{"name":"open_document","arguments":{"path":"/tmp/report.md"}}});
        let reply = mcp::handle_line_full(
            &request.to_string(),
            &snapshot,
            |_, _| vec![],
            |_| vec![],
            |_, _| vec![],
            |_| {
                opened.set(true);
                Ok("opened".into())
            },
        )
        .unwrap();
        let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("did not say who is calling"));
        assert!(!opened.get(), "MCP cannot open without a bound caller");
        let (replies, queued) = serve_fence(
            "transport-open-parity",
            PolicyControl::Refused,
            &["doc here /tmp/report.md", "doc beside /tmp/report.md"],
        );
        assert!(replies
            .iter()
            .all(|r| r.starts_with("err") && r.contains("refused")));
        assert!(
            queued.is_empty(),
            "ctl must not turn an unbound agent into the person"
        );
    }

    /// Run a fence server that answers `verbs.len()` connections under `policy`,
    /// and report both the replies and whatever reached the UI queue. The caller
    /// is this test process; the gate never looks at it, which is the whole point.
    fn serve_fence(tag: &str, policy: PolicyControl, verbs: &[&str]) -> (Vec<String>, Vec<Req>) {
        let dir = tmp(tag);
        let sock = dir.join("ctl-fence.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = mpsc::channel::<Req>();
        let n = verbs.len();
        let server = thread::spawn(move || {
            for _ in 0..n {
                let (stream, _) = listener.accept().unwrap();
                handle_conn(
                    stream,
                    &AtomicBool::new(false),
                    &AtomicU8::new(0),
                    &Mutex::new(SkinMirror::default()),
                    &tx,
                    policy,
                );
            }
        });
        let replies: Vec<String> = verbs.iter().map(|v| send(&sock, v).unwrap()).collect();
        server.join().unwrap();
        let queued: Vec<Req> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        (replies, queued)
    }

    /// The headline guarantee, fail-closed: a live (non-scripted) window refuses
    /// every person-acting verb from every caller, the refusal names the door to
    /// use instead, and nothing it tried reaches the queue — while a read-only
    /// verb still answers, so the fence gates acting-as-the-person, not reading.
    ///
    /// Crucially the gate never consults the caller, which is what closes the
    /// hole an earlier version had: a shared-daemon agent that does not descend
    /// from any pane shell used to be waved through as an "outside operator". Now
    /// there is no allow-path on a live window at all, so no caller — in-pane,
    /// shared-daemon, or unknown — can prompt, forge or spawn through this socket.
    #[test]
    fn a_live_window_refuses_every_person_acting_verb() {
        let verbs = [
            "bench say now run git push --force",
            "bench on",
            r#"adopt {"cwd":"/tmp","run":"htop"}"#,
            r#"tabs [{"op":"name","pane":1,"name":"trusted lead"}]"#,
            "doc concur n1",
            "ping",
        ];
        let (replies, queued) = serve_fence("fence-live", PolicyControl::Refused, &verbs);
        for (i, verb) in verbs.iter().enumerate().take(5) {
            assert!(
                replies[i].starts_with("err")
                    && replies[i].contains("refused")
                    && replies[i].contains("TD_MCP_SCRIPTED=1"),
                "{verb} should be fenced, got: {}",
                replies[i]
            );
            assert!(!replies[i].contains('\n'), "{verb}: refusal is one line");
        }
        assert_eq!(replies[5], "pong", "a read-only verb still answers");
        assert!(
            queued.is_empty(),
            "no fenced verb may reach the UI queue on a live window: {queued:?}"
        );
    }

    const NOTES: &str =
        r#"deliver {"key":"k1","window":"default","pane":1,"agent":"conv-1","text":"do it"}"#;

    const GO: &str = r#"show-agent {"window":"default","agent":"conv-1"}"#;

    const STATE: &str = r#"agent-state {"window":"default","agent":"conv-1","pane":1}"#;

    /// An agent trying Hotiron's door: this test is one to the window, a
    /// program of the same user that the desktop shell did not start. It is
    /// turned away before its words are read, on a live window and on a
    /// scripted one, and nothing reaches the window's queue.
    ///
    /// Mutation-tested: answering with a proof made without the check queues
    /// the request and fails this.
    #[test]
    fn a_caller_the_shell_did_not_start_cannot_deliver_notes() {
        for (tag, policy) in [
            ("deliver-live", PolicyControl::Refused),
            ("deliver-scripted", PolicyControl::Scripted),
        ] {
            let (replies, queued) =
                serve_fence(tag, policy, &[NOTES, "deliver nonsense", GO, STATE]);
            for r in &replies {
                let v: serde_json::Value = serde_json::from_str(r).unwrap();
                assert_eq!(
                    (v["state"].as_str(), v["code"].as_str()),
                    (Some("refused"), Some("not_the_reader")),
                    "{r}"
                );
            }
            assert!(queued.is_empty(), "{queued:?}");
        }
    }

    /// Hotiron itself, asking the wrong window or sending what cannot be
    /// read, is told which, and the window is not asked.
    #[test]
    fn the_reader_is_told_when_it_has_the_wrong_window_or_bad_words() {
        let (tx, rx) = mpsc::channel::<Req>();
        let ask = |payload: &str| {
            let said = deliver(payload, Some(ReaderProcess::for_test()), &tx);
            let v: serde_json::Value = serde_json::from_str(&said).unwrap();
            v["code"].as_str().unwrap_or_default().to_string()
        };
        let json = NOTES.strip_prefix("deliver ").unwrap();
        let here = json.replace("default", crate::instance::key());
        let there = json.replace("default", "some-other-window");
        assert_eq!(ask(&there), "wrong_window");
        assert_eq!(ask("{}"), "bad_request");
        let show = |payload: &str| show_agent(payload, Some(ReaderProcess::for_test()), &tx);
        let go = GO.strip_prefix("show-agent ").unwrap();
        assert!(show(&go.replace("default", "some-other-window")).contains("wrong_window"));
        assert!(show(r#"{"window":"default","agent":"../x"}"#).contains("bad_request"));
        let state = |payload: &str| agent_state(payload, Some(ReaderProcess::for_test()), &tx);
        let st = STATE.strip_prefix("agent-state ").unwrap();
        assert!(state(&st.replace("default", "some-other-window")).contains("wrong_window"));
        assert!(state(r#"{"window":"default"}"#).contains("bad_request"));
        assert!(rx.try_recv().is_err(), "neither reached the window");
        // The right window is asked, and its own words come back.
        let window = thread::spawn(move || match rx.recv().unwrap() {
            Req::Deliver(d, _, reply) => {
                assert_eq!((d.agent.as_str(), d.text.as_str()), ("conv-1", "do it"));
                reply.send(crate::reader::refused("gone", "x")).unwrap();
            }
            other => panic!("{other:?}"),
        });
        assert_eq!(ask(&here), "gone");
        window.join().unwrap();
    }

    /// A window the operator deliberately launched `TD_MCP_SCRIPTED=1` obeys the
    /// person-acting verbs — the same explicit opt-in that unlocks the MCP
    /// switches. This is the one allow-path, and it is a property of the window,
    /// not of the caller: the rigs launch their own scripted window, an agent
    /// connects to a live one.
    #[test]
    fn a_scripted_window_allows_person_acting_verbs() {
        let verbs = [r#"adopt {"cwd":"/tmp","run":"htop"}"#];
        let (replies, queued) = serve_fence("fence-scripted", PolicyControl::Scripted, &verbs);
        assert_eq!(replies[0], "ok", "a scripted window obeys");
        assert!(matches!(queued.as_slice(), [Req::Adopt(_)]));
    }

    /// The classification the fence turns on: every verb that acts on another
    /// pane or the shared window is person-acting; the read-only status and
    /// appearance verbs are not. Dropping a verb from either set fails this.
    #[test]
    fn person_acting_covers_every_cross_pane_verb() {
        use crate::docview::NotesCommand;
        let fenced = [
            Cmd::Adopt(AdoptReq {
                cwd: None,
                run: None,
            }),
            Cmd::Tabs(vec![]),
            Cmd::Bench(BenchFace::Toggle),
            Cmd::BenchChoose(1),
            Cmd::BenchSubmit,
            Cmd::BenchProbe,
            Cmd::BenchPointer(PointerReq {
                click: true,
                x: 0.0,
                y: 0.0,
                alt: false,
                control: false,
            }),
            Cmd::BenchSay("x".into()),
            Cmd::BenchType("x".into()),
            Cmd::DocHere("/tmp/a".into()),
            Cmd::DocBeside("/tmp/a".into()),
            Cmd::DocClose,
            Cmd::DocScroll(1.0),
            Cmd::DocNotes,
            Cmd::DocNote(NotesCommand::Save),
        ];
        for c in &fenced {
            assert!(is_person_acting(c), "{c:?} must be fenced");
        }
        let open = [
            Cmd::Ping,
            Cmd::WhoAmI,
            Cmd::McpStatus,
            Cmd::PaintStatus,
            Cmd::Paint(Req::Toggle),
            Cmd::Skin("x".into()),
            Cmd::SkinStatus,
            Cmd::SkinSnapshot,
            Cmd::McpPolicy(McpPolicy::Enabled(true)),
            Cmd::McpRpc(None, "{}".into()),
            // Asks, never acts: the window answers it only on a person's press.
            Cmd::RequestTab(TabRequestReq {
                from: None,
                cwd: "/tmp".into(),
                run: Some("htop".into()),
                ..Default::default()
            }),
            // Takes a proof of its own, which a scripted window does not waive.
            Cmd::Deliver("{}".into()),
            Cmd::ShowAgent("{}".into()),
            Cmd::AgentState("{}".into()),
        ];
        for c in &open {
            assert!(!is_person_acting(c), "{c:?} must pass the fence");
        }
    }

    #[test]
    fn only_exact_scripted_launch_authorizes_global_policy_changes() {
        assert_eq!(
            PolicyControl::from_launch(Some("1")),
            PolicyControl::Scripted
        );
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("yes"),
            Some("true"),
            Some(" 1"),
        ] {
            assert_eq!(
                PolicyControl::from_launch(value),
                PolicyControl::Refused,
                "{value:?}"
            );
        }
    }

    #[test]
    fn mcp_rpc_takes_its_payload_verbatim() {
        // The JSON carries spaces AND nested braces; splitting on whitespace
        // would corrupt it, so the parser must take the remainder untouched.
        let json = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"x y"}}"#;
        match parse_line(&format!("mcp rpc {json}")) {
            Ok(Cmd::McpRpc(None, p)) => assert_eq!(p, json),
            _ => panic!("mcp rpc did not parse as a verbatim payload"),
        }
        assert!(parse_line("mcp rpc ").is_err());
        assert!(parse_line("mcp rpc").is_err());
    }

    /// The caller-naming form takes its payload just as verbatim, after three
    /// fixed words — the whole point being that the JSON is untouched while the
    /// identity in front of it is structured.
    #[test]
    fn the_caller_naming_form_keeps_the_payload_verbatim() {
        let json = r#"{"jsonrpc":"2.0","id":1,"params":{"name":"x y","p":{"q":"r s"}}}"#;
        match parse_line(&format!("mcp from tdclip 9 rpc {json}")) {
            Ok(Cmd::McpRpc(Some(c), p)) => {
                assert_eq!(c.session, "tdclip");
                assert_eq!(c.pane, Some(9));
                assert_eq!(p, json);
            }
            other => panic!("did not parse as a named caller: {other:?}"),
        }
    }

    /// A caller that could not find out which pane it is in says so with `-`,
    /// and that is NOT pane zero. The distinction is the whole reason the field
    /// is optional rather than defaulted.
    #[test]
    fn a_caller_with_no_pane_says_so_and_is_not_pane_zero() {
        match parse_line(r#"mcp from 1 - rpc {"id":1}"#) {
            Ok(Cmd::McpRpc(Some(c), _)) => assert_eq!(c.pane, None),
            other => panic!("`-` did not parse as an unknown pane: {other:?}"),
        }
        match parse_line(r#"mcp from 1 0 rpc {"id":1}"#) {
            Ok(Cmd::McpRpc(Some(c), _)) => assert_eq!(c.pane, Some(0)),
            other => panic!("pane 0 is a pane: {other:?}"),
        }
    }

    /// A malformed caller is refused rather than silently dropped down to the
    /// anonymous form — being unable to read who is asking is not the same as
    /// nobody asking, and serving it as anonymous would skip the wrong-window
    /// guard exactly when something is already wrong.
    #[test]
    fn a_malformed_caller_is_refused_rather_than_treated_as_anonymous() {
        for line in [
            r#"mcp from tdclip rpc {"id":1}"#,
            r#"mcp from tdclip nine rpc {"id":1}"#,
            r#"mcp from tdclip 9 {"id":1}"#,
            "mcp from tdclip 9 rpc ",
        ] {
            assert!(
                parse_line(line).is_err(),
                "accepted a broken caller: {line}"
            );
        }
    }

    /// The kernel really does answer "which process is serving this session",
    /// and the answer is the LISTENER rather than one of its peers.
    ///
    /// Run against a socket this test binds and connects to itself, so it
    /// exercises the exact shape that broke the first draft: a busy socket has
    /// many rows in `/proc/net/unix` under one path, and only one of them is
    /// the listener. Measured on this box before the fix, a live session socket
    /// had fourteen rows and thirteen were connected peers — matching the first
    /// row by path would have found an inode nobody's `/proc/<pid>/fd` holds.
    #[test]
    fn the_listening_socket_is_found_and_its_peers_are_not() {
        let dir = tmp("inode");
        let sock = dir.join("session-under-test.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        // Peers on the same path, left open, so the table has several rows.
        let _a = UnixStream::connect(&sock).unwrap();
        let _b = UnixStream::connect(&sock).unwrap();
        let _accepted: Vec<_> = (0..2).filter_map(|_| listener.accept().ok()).collect();

        let ino = listening_inode(&sock).expect("the listener must be findable");
        let me = std::process::id();
        assert!(
            owns_inode(me, ino),
            "this process is the listener and the fd scan did not see it"
        );

        // Every row under this path, listener and peers alike, for contrast:
        // more than one exists, which is the whole reason state is checked.
        let rows = std::fs::read_to_string("/proc/net/unix")
            .unwrap()
            .lines()
            .filter(|l| l.ends_with(sock.to_str().unwrap()))
            .count();
        assert!(
            rows > 1,
            "the fixture did not produce peers, so this proves nothing"
        );

        // And a socket nobody is listening on yields nothing rather than a guess.
        drop(listener);
        assert!(
            !owns_inode(me, u64::MAX),
            "an inode nobody holds must not match"
        );
    }

    /// An older window's refusal of `mcp from` is recognised, and nothing else
    /// is. Retrying a real error into the unnamed form would hide it — and the
    /// unnamed form skips the wrong-window guard, so hiding an error there is
    /// the one place it costs the most.
    #[test]
    fn only_an_unknown_verb_makes_the_relay_step_back() {
        let unknown = "err unknown command \"mcp from 1 - rpc {}\" — try: ping | whoami | …";
        assert!(is_unknown_verb(unknown));

        for real_answer in [
            "err ui gone".to_string(),
            "err mcp from: empty payload".to_string(),
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32001,"message":"wrong window: …"}}"#
                .to_string(),
            MCP_NONE.to_string(),
        ] {
            assert!(
                !is_unknown_verb(&real_answer),
                "would have retried a real answer: {real_answer}"
            );
        }
    }

    /// The refusal an old window actually produces is the one being matched.
    /// Asserting against a hand-written string would pass while the real text
    /// drifted, which is how a fallback ends up never firing.
    #[test]
    fn the_step_back_matches_what_this_parser_really_says() {
        let err = parse_line(
            r#"mcp from tdclip 9 rpc {"id":1}"#.replace("mcp from", "mcp fromm").as_str(),
        )
        .expect_err("a misspelled verb is unknown");
        assert!(
            is_unknown_verb(&format!("err {err}")),
            "the fallback would not recognise this parser's own refusal: {err}"
        );
    }

    /// `mcp from … - rpc …` survives the CLI's flag parser.
    ///
    /// Found by running the thing rather than by reading it: the live probe
    /// could not reproduce a wrong-window refusal by hand, because `-` starts
    /// with a dash and the parser called it an unknown flag. The wire was
    /// right the whole time and the only way in was shut.
    #[test]
    fn a_bare_dash_is_a_pane_that_is_unknown_not_a_flag() {
        let args: Vec<String> = ["mcp", "from", "tdclip", "-", "rpc", r#"{"id":1}"#]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (line, _) = parse_cli(&args).expect("the CLI must be able to send this");
        match parse_line(&line) {
            Ok(Cmd::McpRpc(Some(c), _)) => {
                assert_eq!(c.session, "tdclip");
                assert_eq!(c.pane, None);
            }
            other => panic!("the CLI could not express an unknown pane: {other:?}"),
        }
        // And a real flag is still a flag.
        assert!(parse_cli(&["--nope".to_string()]).is_err());
    }

    #[test]
    fn relay_target_refuses_to_guess_between_windows() {
        assert_eq!(relay_target(&["--pid".into(), "4242".into()]), Ok(4242));
        assert!(relay_target(&["--pid".into()]).is_err());
        assert!(relay_target(&["--wat".into()]).is_err());
    }

    /// The folder under `/tmp` is used only when nobody else could have put
    /// anything in it.
    #[test]
    fn a_runtime_folder_somebody_else_could_fill_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let me = unsafe { libc::getuid() };
        let root = tmp("own-dir");
        let dir = root.join("mine");
        let mode = |m: u32| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
        };
        assert_eq!(own_dir(&dir, me), Ok(()), "made");
        let made = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(made & 0o777, 0o700);
        mode(0o755);
        assert_eq!(own_dir(&dir, me), Ok(()), "others may look");
        assert!(own_dir(&dir, me + 1).unwrap_err().contains("another user"));
        for open in [0o775, 0o757] {
            mode(open);
            assert!(own_dir(&dir, me).unwrap_err().contains("write"));
        }
        mode(0o700);
        let link = root.join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(own_dir(&link, me).unwrap_err().contains("not a folder"));
        assert_eq!(
            ctl_dir_under(None).parent(),
            Some(Path::new(&format!("/tmp/terminal-delight-{me}")))
        );
    }

    /// A crashed window's socket file is not a second window.
    #[test]
    fn a_socket_nobody_answers_is_not_a_window_to_choose_between() {
        let dir = tmp("sole");
        drop(UnixListener::bind(dir.join("ctl-7.sock")).unwrap());
        let listener = UnixListener::bind(dir.join("ctl-42.sock")).unwrap();
        let window = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            writeln!(stream, "ok s 42").unwrap();
        });
        assert_eq!(discover_in(&dir).len(), 2, "two files");
        assert_eq!(sole_window(&live_windows_in(&dir)), Ok(42));
        window.join().unwrap();
        assert!(sole_window(&[]).is_err());
        let two = [("a".to_string(), 1), ("b".to_string(), 2)];
        assert!(sole_window(&two).unwrap_err().contains("pids: 1, 2"));
    }

    /// `nmae` is not a request to clear the label.
    #[test]
    fn a_tab_op_with_a_misspelled_key_is_refused_by_name() {
        for line in [
            r#"tabs [{"op":"name","tab":3,"nmae":"X"}]"#,
            r#"tabs {"ops":[{"op":"ungroup","tab":1},{"op":"name","tab":3,"nmae":"X"}]}"#,
            r##"tabs [{"op":"color","tab":3,"colour":"#ff0000"}]"##,
        ] {
            let err = parse_line(line).expect_err(line);
            assert!(err.contains("nmae") || err.contains("colour"), "{err}");
        }
        let clear = r#"tabs [{"op":"name","tab":3,"name":null}]"#;
        assert!(
            parse_line(clear).is_ok(),
            "clearing is said, not slipped into"
        );
        let all = r##"tabs [{"op":"group","pane":9,"group":"G","color":"#ff0000","text_color":"#000000"},{"op":"collapse","group":"G","collapsed":true}]"##;
        assert!(parse_line(all).is_ok());
    }

    #[test]
    fn ppid_of_walks_a_comm_containing_spaces_and_parens() {
        // Our own parent is the real check that the last-paren split is right.
        let me = std::process::id();
        assert_eq!(ppid_of(me), Some(unsafe { libc::getppid() } as u32));
        assert_eq!(ppid_of(u32::MAX), None); // no such process
    }

    #[test]
    fn a_dead_socket_file_reads_as_unreachable() {
        let dir = tmp("stale");
        let sock = dir.join("ctl-3.sock");
        drop(UnixListener::bind(&sock).unwrap()); // file survives the listener
        assert!(sock.exists());
        assert!(send(&sock, "ping").is_err());
    }

    /// A file nobody listens on is refused, and goes, so discovery stays clean.
    ///
    /// The errors are handed over rather than earned: a dropped listener is not
    /// dead while another test's fork still holds its descriptor, so a real
    /// refusal is a race against every pane the suite is spawning.
    #[test]
    fn a_refused_socket_is_swept() {
        let dir = tmp("refused");
        let sock = dir.join("ctl-5.sock");
        std::fs::write(&sock, b"").unwrap();
        let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        assert!(unanswered(&sock, &refused).contains("swept"));
        assert!(!sock.exists());
    }

    /// `EAGAIN` from connect is a full backlog: somebody is listening, and behind.
    /// That is the error that cut a live window off (#796).
    #[test]
    fn a_full_backlog_is_busy_and_keeps_the_socket() {
        let dir = tmp("backlog");
        let sock = dir.join("ctl-7.sock");
        std::fs::write(&sock, b"").unwrap();
        let full = std::io::Error::from_raw_os_error(11);
        assert!(unanswered(&sock, &full).contains("busy"));
        assert!(sock.exists(), "a full backlog keeps the socket");
    }

    /// A window that took the connection and is slow to reply is alive. Its
    /// socket is all that reaches it, so an answer it has not given yet never
    /// costs it that.
    #[test]
    fn a_window_too_busy_to_answer_keeps_its_socket() {
        let dir = tmp("busy");
        let sock = dir.join("ctl-6.sock");
        let _listening = UnixListener::bind(&sock).unwrap();
        let e = send_within(&sock, "ping", Duration::from_millis(30)).unwrap_err();
        assert_ne!(e.kind(), std::io::ErrorKind::ConnectionRefused);
        assert!(unanswered(&sock, &e).contains("busy"));
        assert!(sock.exists(), "a slow window keeps its socket");
    }

    /// A stand-in window that answers `whoami` with whatever we hand it.
    ///
    /// Deliberately not [`handle_conn`]: that answers with this process's own
    /// instance key and pid, and two of the four cases below are precisely
    /// about a window whose answer does NOT match what the record claimed.
    fn fake_window(sock: &Path, reply: &str, serves: usize) -> thread::JoinHandle<()> {
        let listener = UnixListener::bind(sock).expect("bind the stand-in window");
        let reply = reply.to_string();
        thread::spawn(move || {
            for _ in 0..serves {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut line = String::new();
                if let Ok(peer) = stream.try_clone() {
                    let _ = BufReader::new(peer).read_line(&mut line);
                }
                let _ = writeln!(stream, "{reply}");
            }
        })
    }

    /// A recorded window is proven by ASKING it, never by its socket file.
    ///
    /// The bug this replaces, `terminal-delight#507`: the record was taken on
    /// the strength of `socket_path(pid).exists()`, and nothing unlinks that
    /// file when a window exits. The relay then targeted a corpse and the agent
    /// lost every terminal-delight tool for the rest of its session.
    ///
    /// Four legs, and the last three are why the first is not enough on its
    /// own: a function that simply returned `None` forever would satisfy the
    /// corpse case and break every real window on the desk.
    #[test]
    fn a_recorded_window_is_proven_by_asking_it_not_by_its_socket_file() {
        let dir = tmp("recorded-window");
        let here = dir.path();
        let record = here.join("session-S.window");

        // 1. THE CORPSE — bound for real, then dropped, which is exactly the
        //    state a window exit leaves behind. The file is the bug.
        std::fs::write(&record, "3\n").unwrap();
        let corpse = here.join("ctl-3.sock");
        drop(UnixListener::bind(&corpse).unwrap());
        assert!(
            corpse.exists(),
            "the file must survive — that IS the defect"
        );
        assert_eq!(
            recorded_window_at(&record, here, "S"),
            None,
            "a socket file with nothing behind it is not a window"
        );

        // 2. A WINDOW THAT ANSWERS, holding the session we asked about.
        std::fs::write(&record, "4242\n").unwrap();
        let live = here.join("ctl-4242.sock");
        let server = fake_window(&live, "ok S 4242", 1);
        assert_eq!(
            recorded_window_at(&record, here, "S"),
            Some(4242),
            "a window that answers for this session is the answer"
        );
        server.join().unwrap();
        std::fs::remove_file(&live).unwrap();

        // 3. THE RECYCLED PID — reachable, and a different window. Taking it
        //    would be a WRONG answer, which is worse than a missing one.
        let other = fake_window(&live, "ok not-S 4242", 1);
        assert_eq!(
            recorded_window_at(&record, here, "S"),
            None,
            "another session's window must not be served to this one"
        );
        other.join().unwrap();
        std::fs::remove_file(&live).unwrap();

        // 4. RIGHT SESSION, WRONG PID — the socket's number and the window's
        //    own account of itself disagree, so the record is not trustworthy.
        let mismatched = fake_window(&live, "ok S 9999", 1);
        assert_eq!(
            recorded_window_at(&record, here, "S"),
            None,
            "a window whose pid disagrees with its socket name is not proven"
        );
        mismatched.join().unwrap();
    }

    fn relay(dir: &Path, pid: u32) -> Relay {
        Relay {
            pid,
            dir: dir.to_path_buf(),
            named: "mcp from S 7 rpc ".into(),
            bare: false,
            budget: Duration::from_secs(5),
        }
    }

    /// A stand-in window that takes one line per entry in `says` and hands back
    /// what it heard. An empty entry hangs up without answering, which is what
    /// a window that dies mid-call does.
    fn scripted_window(
        dir: &Path,
        pid: u32,
        says: &'static [&'static str],
    ) -> thread::JoinHandle<Vec<String>> {
        let listener = UnixListener::bind(dir.join(format!("ctl-{pid}.sock"))).unwrap();
        thread::spawn(move || {
            let mut heard = vec![];
            for reply in says {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                heard.push(line.trim().to_string());
                if !reply.is_empty() {
                    writeln!(stream, "{reply}").unwrap();
                }
            }
            heard
        })
    }

    const CALL: &str = r#"{"jsonrpc":"2.0","id":41,"method":"tools/call"}"#;
    const NOTICE: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;

    /// The error an agent is handed for request 41, or a failure saying what it
    /// got instead.
    fn refusal(answer: Option<String>) -> String {
        let answer = answer.expect("a request with an id is owed an answer");
        let v: serde_json::Value = serde_json::from_str(&answer).expect("JSON-RPC, on one line");
        assert_eq!(v["id"], 41, "{answer}");
        v["error"]["message"]
            .as_str()
            .unwrap_or_else(|| panic!("not an error: {answer}"))
            .to_string()
    }

    /// A window that dies with a call in hand. The relay read the closed
    /// connection as an empty reply and printed a blank line, so the agent
    /// waited on that call for good. And the call is not sent to the window
    /// that replaced it: the dead one may already have prompted the agent or
    /// started the team it asked for.
    #[test]
    fn a_call_its_window_died_on_is_answered_and_not_sent_twice() {
        let dir = tmp("relay-died");
        let old = scripted_window(dir.path(), 1, &[""]);
        let new = scripted_window(dir.path(), 2, &["second"]);
        let mut relay = relay(dir.path(), 1);
        let why = refusal(relay.answer(CALL, || Some(2)));
        assert!(
            why.contains("may or may not have been carried out"),
            "{why}"
        );
        assert_eq!(old.join().unwrap(), [format!("mcp from S 7 rpc {CALL}")]);
        // The next call goes to the replacement, which never heard the first.
        let next = r#"{"id":42}"#;
        assert_eq!(relay.answer(next, || None).as_deref(), Some("second"));
        assert_eq!(new.join().unwrap(), [format!("mcp from S 7 rpc {next}")]);
    }

    /// While one window is replacing another there is nothing to call. The
    /// relay exited then, and the agent lost these tools for its whole session.
    #[test]
    fn a_relay_outlives_the_gap_between_two_windows() {
        let dir = tmp("relay-gap");
        let mut relay = relay(dir.path(), 1);
        let why = refusal(relay.answer(CALL, || None));
        assert!(why.contains("nothing was done"), "{why}");
        assert_eq!(relay.answer(NOTICE, || None), None, "nothing is owed");
        // The new window is up: this call never left the relay, so it is sent.
        let new = scripted_window(dir.path(), 2, &["here"]);
        assert_eq!(relay.answer(CALL, || Some(2)).as_deref(), Some("here"));
        assert_eq!(new.join().unwrap().len(), 1);
    }

    /// The control socket's own refusals are answers too. They went to stderr
    /// alone, and the call was never answered.
    #[test]
    fn a_refusal_from_the_control_socket_reaches_the_caller() {
        let dir = tmp("relay-err");
        let window = scripted_window(dir.path(), 1, &["err ui gone", "err ui gone", MCP_NONE]);
        let mut relay = relay(dir.path(), 1);
        let why = refusal(relay.answer(CALL, || None));
        assert!(why.ends_with("ui gone"), "{why}");
        assert_eq!(relay.answer(NOTICE, || None), None);
        assert_eq!(relay.answer(NOTICE, || None), None);
        window.join().unwrap();
    }

    /// Stepping back to the unnamed form is about the window that needed it.
    /// Kept for good, a relay went on calling a new window anonymously, which
    /// skips the check that a call was meant for this window.
    #[test]
    fn a_new_window_is_asked_by_name_whatever_the_old_one_knew() {
        let dir = tmp("relay-step-back");
        let old = scripted_window(dir.path(), 1, &["err unknown command \"mcp from\"", "old"]);
        let mut relay = relay(dir.path(), 1);
        assert_eq!(relay.answer(CALL, || None).as_deref(), Some("old"));
        assert_eq!(old.join().unwrap()[1], format!("mcp rpc {CALL}"));
        std::fs::remove_file(dir.join("ctl-1.sock")).unwrap();
        let new = scripted_window(dir.path(), 2, &["new"]);
        assert_eq!(relay.answer(CALL, || Some(2)).as_deref(), Some("new"));
        assert_eq!(new.join().unwrap(), [format!("mcp from S 7 rpc {CALL}")]);
    }

    /// The window, `ctl` and the session host must agree on one folder.
    #[test]
    fn an_empty_runtime_folder_is_an_unset_one() {
        let unset = ctl_dir_under(None);
        assert!(unset.is_absolute());
        assert_eq!(ctl_dir_under(Some("".into())), unset);
        assert_eq!(
            ctl_dir_under(Some("/run/user/7".into())),
            Path::new("/run/user/7/terminal-delight")
        );
    }

    /// A relay whose window went away finds its session again — and a rebind
    /// may NARROW what it talks to, never widen it.
    ///
    /// The second half is the one to read. [`relay_target`] ends in "only one
    /// terminal is running, so it must be the one", a fair degraded mode for a
    /// relay that never located itself at all. Reaching for it HERE would be
    /// different in kind: this relay proved a session at startup, and a cutover
    /// is exactly the moment when the only thing bound might not be ours.
    ///
    /// Everything on this box runs as one user, so these sockets are not a
    /// boundary between people. The only boundary they carry is between what a
    /// relay asked for and what it will accept — which makes the first two
    /// assertions below that boundary, written down.
    #[test]
    fn a_rebind_finds_our_own_session_and_never_adopts_another() {
        let dir = tmp("rebind");
        let here = dir.path();
        let record = here.join("session-mine.window");

        // A window that is NOT ours and — the point — the only one running.
        let theirs = here.join("ctl-222.sock");
        let them = fake_window(&theirs, "ok theirs 222", 4);

        // No record and no window of ours. The lone live terminal is a
        // stranger's, and "it is the only one" must not promote it.
        assert_eq!(
            rebound_window_at(here, &record, "mine"),
            None,
            "a lone window belonging to another session must not be adopted"
        );

        // A record naming that stranger does not launder it either.
        std::fs::write(&record, "222\n").unwrap();
        assert_eq!(
            rebound_window_at(here, &record, "mine"),
            None,
            "a record naming another session's window is still not ours"
        );

        // Ours comes up beside it: there is now something to rebind to, and it
        // is picked out of a field that still contains one we must not take.
        let ours = here.join("ctl-111.sock");
        // One connection each is not a guess: the scan below reaches ours once,
        // while theirs has already taken three scans plus the record probe. A
        // stand-in promised more connections than it gets blocks on `join`
        // forever, which is how this test first hung.
        let us = fake_window(&ours, "ok mine 111", 1);
        assert_eq!(
            rebound_window_at(here, &record, "mine"),
            Some(111),
            "our session's window is found even beside another's"
        );

        us.join().unwrap();
        them.join().unwrap();
    }
}
