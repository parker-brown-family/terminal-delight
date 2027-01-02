//! Prompts: one agent's words typed into another agent's own conversation as
//! its next turn, along a line a person drew at `prompt` in the Threshing
//! Floor. An ask reads a worker; a prompt gives it work.
//!
//! This file is the timing and the rules, and none of the terminal: it holds
//! every prompt from its send to its end and decides, from what the window
//! observes of the worker on each tick, what happens next — wait, wake it,
//! paste, press Enter, or report a stage. The window does the typing
//! (`Workspace::prompt_tick`), so every write this feature makes is one of
//! the [`Act`]s below, and every one of them is decided here, where a test
//! can hold it.
//!
//! Three rules carry the safety, and each is stated where it is enforced:
//!
//! - **Typed only at a recognised rest.** A paste goes in only while the
//!   worker's screen shows its own idle prompt, nothing a person typed is in
//!   the last [`QUIET_MS`], and its prompt has asked for bracketed paste. A
//!   permission prompt, a dialog, an error or a screen nobody can read is
//!   never typed into ([`Seen`]).
//! - **Enter only on proof the paste landed.** After the paste, Enter waits
//!   until a row that changed on the worker's screen shows this prompt's own
//!   number or the program's paste placeholder ([`shows_paste`]). No proof in
//!   [`SHOW_PASTE_MS`], no Enter: the prompt fails and says where its text may
//!   be sitting. Enter is pressed once and never again.
//! - **One at a time per worker.** Prompts to one worker go in send order, the
//!   next only after the last has ended, so two senders never interleave.
//!   A prompt's wait for rest stands still while the worker takes a turn for
//!   a prompt ahead of it, so a long turn never spends the next sender's wait
//!   ([`Sent::waiting_from`]).
//!
//! A **steer** ([`Sent::steer`]) bends the first and third rules and no other.
//! It may be typed while the worker is working, because a working Claude Code
//! or Codex takes a message entered mid-turn and hands it to the model at its
//! next tool call, the way a person steers a busy agent; and it is not held
//! behind the worker's queue. It never shares the keyboard: nothing is pasted
//! while another prompt to the same worker sits pasted and not yet entered.
//! Parker, 2026-11-19: "coordinator can prompt while a worker is working"
//! (#1515).

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::threshing_floor::{AskId, Refusal, SeatId};

// The clocks below are slow on purpose. A coordinator's workers run in the
// background while their person is away, so a prompt that waits costs
// seconds and a prompt typed on a misread costs the hand-off. Parker,
// 2026-10-27: "slower and safer is basically better ... SPEED is NOT the
// priority at all."

/// How long a prompt waits for its worker to come to rest before it fails.
pub const WAIT_FOR_REST_MS: u64 = 10 * 60 * 1000;
/// A key a person pressed in the worker's pane holds a prompt back this long:
/// they may have a line half-typed, and a paste would join it.
pub const QUIET_MS: u64 = 60_000;
/// The pause between the paste and Enter, so a program that takes its paste
/// on the next frame has drawn it before it is looked for.
pub const ENTER_AFTER_MS: u64 = 1_000;
/// How long the paste has to show on the worker's screen before Enter is
/// given up.
pub const SHOW_PASTE_MS: u64 = 4_000;
/// After Enter, how long the worker has to be seen working.
pub const TAKE_UP_MS: u64 = 2 * 60 * 1000;
/// How long a worker must read at rest, look after look, with no turn
/// beginning, before it is typed into or its prompt is called finished. Two
/// seconds held through a streamed story in rig run 5; five leaves room for
/// a slower stream.
pub const SETTLE_MS: u64 = 5_000;
/// A worker back at rest, never seen working, has its transcript looked at
/// this long after Enter, and as often after that.
pub const PROBE_AFTER_MS: u64 = 3_000;
/// An error that stays on the worker's screen this long after Enter ends the
/// prompt.
pub const ERROR_ENDS_MS: u64 = 60_000;
/// A worker that took the prompt and whose screen then reads as nothing at all
/// (not working, not blocked, not at rest) for this long ends the prompt, with
/// its outcome unknown. Without a bound the stage stayed "working, worker
/// unknown" for good, and the line could not carry another prompt (#1465).
pub const UNREADABLE_ENDS_MS: u64 = 15 * 60_000;
/// A woken worker that is still asleep or resting this long after the wake is
/// woken again.
pub const REWAKE_MS: u64 = 60_000;
/// How long a woken agent's fresh pane may run a plain shell, while that
/// shell starts the agent again, before the prompt calls the worker gone.
pub const WAKE_GRACE_MS: u64 = 90_000;
/// How many ended prompts the book keeps for `prompt_status`, and for how
/// long.
pub const KEEP_ENDED: usize = 64;
pub const KEEP_ENDED_MS: u64 = 60 * 60 * 1000;
/// How many rows from the bottom of the worker's screen the paste is looked
/// for in.
pub const LOOK_ROWS: usize = 16;
/// The longest key a sender may name a prompt by.
pub const KEY_MAX_CHARS: usize = 64;

/// What the window sees of a worker on one tick, from its own screen and its
/// own clocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// At its own prompt, at rest: the idle furniture is on screen.
    Ready,
    /// A turn is running.
    Working,
    /// Waiting on a person: a permission prompt, a question, a dialog.
    Blocked,
    /// A rate limit or an API error is on screen.
    Errored,
    /// Resting (frozen) or asleep (ended, conversation kept): must be woken.
    Dormant,
    /// An agent whose screen matched no rule.
    Unreadable,
    /// The pane is gone, or is no longer an agent.
    Gone,
}

/// One tick's look at a worker.
#[derive(Clone, Debug, PartialEq)]
pub struct Worker {
    pub seen: Seen,
    /// The screen shows, beyond doubt, a turn running now
    /// ([`crate::hud::turn_is_running`]). [`Seen::Working`] is looser: an old
    /// status row satisfies it, which is safe for everything but typing. Only a
    /// steer types into a running turn, and only on this.
    pub running: bool,
    /// The worker's state in the person's words, for `prompt_status`.
    pub label: String,
    /// Whether the program at the worker's prompt has asked for bracketed
    /// paste. Without it every newline would be an Enter, so nothing is typed.
    pub takes_paste: bool,
    /// A picker the workbench's dial raised is on screen.
    pub picker: bool,
    /// When a person last pressed a key in this pane, in ms since the epoch.
    pub person_key_ms: Option<u64>,
    /// When the pane's own scan last saw a turn begin.
    pub turn_began_ms: Option<u64>,
    /// The bottom [`LOOK_ROWS`] rows of its screen, as text.
    pub rows: Vec<String>,
    /// Whether a line a person drew still lets this sender prompt this pane,
    /// checked again on every tick: an erased line stops a prompt that has not
    /// been typed.
    pub allowed: Result<(), Refusal>,
    /// Something about this worker is not known just now, in the words to say
    /// so, and nothing is typed until it is: neither the paste nor the Enter.
    pub unsure: Option<&'static str>,
    /// The worker's shell pid as the window found it: a woken worker has a
    /// new one, and the prompt follows it.
    pub pid: Option<u32>,
}

impl Seen {
    /// What a live agent's screen says to a prompt, given the state the reader
    /// made of it. A question to the person outranks a turn and rest alike:
    /// the reader decides those two without knowing every dialog, and typing on
    /// its word alone could answer one.
    pub fn of_screen(state: crate::hud::AgentState, rows: &[String]) -> Self {
        use crate::hud::AgentState;
        match state {
            AgentState::Error => Self::Errored,
            AgentState::Resting | AgentState::Asleep => Self::Dormant,
            _ if crate::hud::asks_the_person(rows) => Self::Blocked,
            AgentState::Idle => Self::Ready,
            AgentState::Working => Self::Working,
            AgentState::Blocked => Self::Blocked,
            AgentState::Finished | AgentState::Unknown => Self::Unreadable,
        }
    }
}

impl Worker {
    /// A worker the window could not find.
    pub fn gone() -> Self {
        Self {
            seen: Seen::Gone,
            running: false,
            label: "gone".to_string(),
            takes_paste: false,
            picker: false,
            person_key_ms: None,
            turn_began_ms: None,
            rows: Vec::new(),
            allowed: Err(Refusal::Gone),
            unsure: None,
            pid: None,
        }
    }
}

/// How far a prompt has got, on the wire as `stage` with what each stage
/// carries beside it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum PromptStage {
    /// Not typed: the worker is not at rest. `worker` is what it is doing.
    Waiting { worker: String },
    /// Pasted at the worker's prompt; Enter not yet pressed.
    Typing,
    /// Enter pressed; the worker has not yet been seen working.
    Delivered,
    /// The worker took it. `worker` is what it is doing now.
    Working { worker: String },
    /// The worker came back to rest. `reply` is its last message when its
    /// conversation is proven its own; `None` otherwise, with the reason.
    Finished {
        reply: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reply_unknown: Option<String>,
    },
    /// Ended without the worker finishing it.
    Failed { why: String },
    /// The key is known, but the detailed prompt record has been pruned or
    /// was lost when the window reopened. Its outcome is no longer known here.
    Expired,
}

impl PromptStage {
    pub fn is_open(&self) -> bool {
        !matches!(
            self,
            Self::Finished { .. } | Self::Failed { .. } | Self::Expired
        )
    }

    /// Typed into the worker: past the point where it can be withdrawn.
    pub fn is_typed(&self) -> bool {
        !matches!(self, Self::Waiting { .. })
    }

    /// The record's word for the stage.
    pub fn word(&self) -> &'static str {
        match self {
            Self::Waiting { .. } => "waiting",
            Self::Typing => "typing",
            Self::Delivered => "delivered",
            Self::Working { .. } => "working",
            Self::Finished { .. } => "finished",
            Self::Failed { .. } => "failed",
            Self::Expired => "expired",
        }
    }
}

/// What `prompt_agent` and `prompt_status` hand back.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PromptStatus {
    pub prompt_id: AskId,
    /// The sender's own key, when it named one and the detail remains. An
    /// expired receipt keeps only its fingerprint, never the key's text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The worker's shell pid, as `list_panes` names it.
    pub pid: u32,
    /// Milliseconds since the prompt was sent.
    pub age_ms: u64,
    #[serde(flatten)]
    pub stage: PromptStage,
}

/// One prompt, held by the window from its send to its end.
#[derive(Clone, Debug, PartialEq)]
pub struct Sent {
    pub id: AskId,
    pub sender_pane: u64,
    pub from: Option<SeatId>,
    pub to: Option<SeatId>,
    pub target_pid: u32,
    pub key: Option<String>,
    /// The words pasted: the provenance header and the brief, cleaned.
    pub text: String,
    pub brief_len: usize,
    pub brief_sha256: String,
    pub sent_ms: u64,
    /// Where its wait for rest is counted from: its send, moved on while the
    /// worker is taking a turn for a prompt ahead of it, so it reaches the
    /// head of its worker's queue with its whole wait still to run (#1576).
    pub waiting_from: u64,
    /// Typed into the turn the worker is in, not after it (see the module's
    /// rules). The sender asked for it with `prompt_agent`'s `steer`.
    pub steer: bool,
    pub stage: PromptStage,
    /// When it was last woken, while asleep or resting.
    pub woke_ms: Option<u64>,
    /// The window restarted an asleep worker from its saved conversation for
    /// this prompt, so the worker is told what it lost (see [`paste_text`]).
    pub restarted: bool,
    pub pasted_ms: Option<u64>,
    /// Pasted into a running turn, not at rest: its Enter needs that turn, or
    /// rest, on the screen still.
    pub mid_turn: bool,
    /// The bottom rows of the worker's screen just before the paste.
    pub before: Vec<String>,
    pub entered_ms: Option<u64>,
    pub errored_ms: Option<u64>,
    /// When the current unbroken run of unreadable looks began, after Enter.
    pub unreadable_ms: Option<u64>,
    /// The reply is being read off the window's thread.
    pub reading_reply: bool,
    /// When the current unbroken run of at-rest looks began.
    pub ready_since: Option<u64>,
    /// That read is a probe ([`Act::Probe`]), and when the last one went.
    pub probing: bool,
    pub probed_ms: Option<u64>,
    pub ended_ms: Option<u64>,
    /// The worker was seen taking it. Kept past the end, where a failure alone
    /// cannot say whether the words had reached anyone.
    pub taken: bool,
}

impl Sent {
    pub fn status(&self, now_ms: u64) -> PromptStatus {
        PromptStatus {
            prompt_id: self.id,
            key: self.key.clone(),
            pid: self.target_pid,
            age_ms: now_ms.saturating_sub(self.sent_ms),
            stage: self.stage.clone(),
        }
    }
}

/// What the window must do for a prompt, decided by [`PromptBook::tick`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    /// Wake the resting or asleep worker.
    Wake(AskId),
    /// Paste the prompt's text, bracketed, at the worker's prompt.
    Paste(AskId),
    /// Press Enter once in the worker's pane.
    Enter(AskId),
    /// Read the worker's last message off the window's thread, and hand it to
    /// [`PromptBook::replied`].
    ReadReply(AskId),
    /// The same read, once, for a worker back at rest that was never seen
    /// taking the prompt: a reply found finishes it, anything else changes
    /// nothing.
    Probe(AskId),
    /// The prompt reached a new stage: append it to the record.
    Record(AskId),
}

/// What a new prompt carries in.
#[derive(Clone, Debug, PartialEq)]
pub struct NewPrompt {
    pub id: AskId,
    pub sender_pane: u64,
    pub from: Option<SeatId>,
    pub to: Option<SeatId>,
    pub target_pid: u32,
    pub key: Option<String>,
    pub text: String,
    pub brief_len: usize,
    pub brief_sha256: String,
    pub now_ms: u64,
    /// A steer: typed into the worker's running turn ([`Sent::steer`]).
    pub steer: bool,
}

/// A minimal, durable record that a sender used one key. It carries no brief,
/// reply, or key text. The first receipt wins if a caller retries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyReceipt {
    pub prompt_id: AskId,
    pub sender_pane: u64,
    pub key_sha256: String,
    pub pid: u32,
    pub sent_ms: u64,
}

impl KeyReceipt {
    fn status(&self, now_ms: u64, key: Option<String>) -> PromptStatus {
        PromptStatus {
            prompt_id: self.prompt_id,
            key,
            pid: self.pid,
            age_ms: now_ms.saturating_sub(self.sent_ms),
            stage: PromptStage::Expired,
        }
    }
}

fn key_sha256(key: &str) -> String {
    Sha256::digest(key.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The key ledger is independent of the short-lived prompt details.
pub fn key_path_for(session: &str) -> PathBuf {
    crate::askrecord::path_for(session).with_file_name("prompt-keys.jsonl")
}

/// Persist the receipt before a newly accepted keyed prompt can be delivered.
pub fn append_key(path: &Path, receipt: &KeyReceipt) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("key path has no parent"))?;
    let mut created_dirs = Vec::new();
    let mut cursor = dir;
    while !cursor.exists() {
        created_dirs.push(cursor.to_path_buf());
        cursor = cursor
            .parent()
            .ok_or_else(|| io::Error::other("key path has no root"))?;
    }
    std::fs::create_dir_all(dir)?;
    let new_file = !path.exists();
    let mut line = serde_json::to_vec(receipt).map_err(io::Error::other)?;
    line.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(&line)?;
    file.sync_data()?;
    // A synced new file can still disappear on power loss if its directory
    // entry was never synced. This runs only for the first receipt in a file.
    if new_file {
        std::fs::File::open(dir)?.sync_all()?;
    }
    for created in created_dirs {
        std::fs::File::open(created.parent().expect("created path has a parent"))?.sync_all()?;
    }
    Ok(())
}

/// Every prompt the window holds, open and recently ended, in send order.
/// Key receipts outlive the detail limit so a late retry cannot become work.
#[derive(Default, Debug)]
pub struct PromptBook {
    sent: VecDeque<Sent>,
    keys: HashMap<(u64, String), KeyReceipt>,
    key_store_unavailable: bool,
}

/// What [`PromptBook::send`] did with a prompt.
#[derive(Clone, Debug, PartialEq)]
pub enum Taken {
    /// A new prompt, waiting for its worker.
    New(PromptStatus),
    /// The sender's key named an earlier prompt: that one, untouched.
    Again(PromptStatus),
}

impl PromptBook {
    /// Recover key receipts after a window reopens. A malformed ledger is an
    /// error, not an empty ledger: treating it as empty would enable repeats.
    pub fn restore(path: &Path) -> io::Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let mut book = Self::default();
        for line in text.lines() {
            let receipt: KeyReceipt = serde_json::from_str(line).map_err(io::Error::other)?;
            if receipt.key_sha256.len() != 64
                || !receipt.key_sha256.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bad prompt key receipt",
                ));
            }
            let name = (receipt.sender_pane, receipt.key_sha256.clone());
            if book.keys.insert(name, receipt).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "duplicate prompt key receipt",
                ));
            }
        }
        Ok(book)
    }

    /// Fail keyed admission closed when the previous receipts could not be
    /// recovered. Unkeyed requests keep their existing behavior.
    pub fn unavailable() -> Self {
        Self {
            key_store_unavailable: true,
            ..Self::default()
        }
    }

    pub fn latest_receipt_id(&self) -> u64 {
        self.keys.values().map(|r| r.prompt_id.0).max().unwrap_or(0)
    }

    /// A sender may read its own prompt after details have expired. Only the
    /// id, target, and age remain; the outcome is explicitly unknown.
    pub fn status_of_sender(
        &self,
        id: AskId,
        sender_pane: u64,
        now_ms: u64,
    ) -> Option<PromptStatus> {
        self.of_sender(id, sender_pane)
            .map(|s| s.status(now_ms))
            .or_else(|| {
                self.keys
                    .values()
                    .find(|r| r.prompt_id == id && r.sender_pane == sender_pane)
                    .map(|r| r.status(now_ms, None))
            })
    }

    /// A retry is answered before target lookup and permission checks: the
    /// original target may have gone, but the same key cannot mean new work.
    pub fn status_for_key(&self, sender_pane: u64, key: &str, now_ms: u64) -> Option<PromptStatus> {
        self.sent
            .iter()
            .find(|s| s.sender_pane == sender_pane && s.key.as_deref() == Some(key))
            .map(|s| s.status(now_ms))
            .or_else(|| {
                self.keys
                    .get(&(sender_pane, key_sha256(key).to_string()))
                    .map(|r| r.status(now_ms, Some(key.to_string())))
            })
    }

    /// The newly accepted receipt to write before delivery.
    fn key_receipt(&self, id: AskId) -> Option<KeyReceipt> {
        let s = self.get(id)?;
        Some(KeyReceipt {
            prompt_id: s.id,
            sender_pane: s.sender_pane,
            key_sha256: key_sha256(s.key.as_deref()?),
            pid: s.target_pid,
            sent_ms: s.sent_ms,
        })
    }

    /// Undo an admission whose durable receipt could not be written. No tick
    /// or terminal write has run yet, so no worker could have received it.
    fn retract_new(&mut self, id: AskId) {
        if let Some(i) = self
            .sent
            .iter()
            .position(|s| s.id == id && matches!(s.stage, PromptStage::Waiting { .. }))
        {
            let s = self.sent.remove(i).expect("position came from the book");
            if let Some(key) = s.key {
                self.keys.remove(&(s.sender_pane, key_sha256(&key)));
            }
        }
    }

    pub fn get(&self, id: AskId) -> Option<&Sent> {
        self.sent.iter().find(|s| s.id == id)
    }

    fn get_mut(&mut self, id: AskId) -> Option<&mut Sent> {
        self.sent.iter_mut().find(|s| s.id == id)
    }

    /// A prompt the sender may read: only its own.
    pub fn of_sender(&self, id: AskId, sender_pane: u64) -> Option<&Sent> {
        self.get(id).filter(|s| s.sender_pane == sender_pane)
    }

    /// Every prompt still open.
    pub fn open(&self) -> impl Iterator<Item = &Sent> {
        self.sent.iter().filter(|s| s.stage.is_open())
    }

    /// Take a prompt the rules allowed. A key this sender used before names
    /// that prompt, which is returned as it is, so a retried call never types
    /// twice. One prompt in flight from a sender to a worker: a second while
    /// the first is open is refused. A steer is the exception, because the
    /// turn it steers is usually the sender's own open prompt: it is refused
    /// only while the sender's last steer to that worker is not yet typed.
    pub fn send(&mut self, p: NewPrompt) -> Result<Taken, Refusal> {
        if let Some(key) = &p.key {
            if let Some(status) = self.status_for_key(p.sender_pane, key, p.now_ms) {
                return Ok(Taken::Again(status));
            }
            if self.key_store_unavailable {
                return Err(Refusal::PromptKeyStoreUnavailable);
            }
        }
        // A person reads several pages and sends each: theirs queue, up to the
        // reader's own limit.
        if !crate::reader::is_sender(p.sender_pane)
            && self.open().any(|s| {
                s.sender_pane == p.sender_pane
                    && s.target_pid == p.target_pid
                    && (!p.steer || (s.steer && !s.stage.is_typed()))
            })
        {
            return Err(Refusal::PromptBusy);
        }
        let s = Sent {
            id: p.id,
            sender_pane: p.sender_pane,
            from: p.from,
            to: p.to,
            target_pid: p.target_pid,
            key: p.key,
            text: p.text,
            brief_len: p.brief_len,
            brief_sha256: p.brief_sha256,
            sent_ms: p.now_ms,
            waiting_from: p.now_ms,
            steer: p.steer,
            stage: PromptStage::Waiting {
                worker: String::new(),
            },
            woke_ms: None,
            restarted: false,
            pasted_ms: None,
            mid_turn: false,
            before: Vec::new(),
            entered_ms: None,
            errored_ms: None,
            unreadable_ms: None,
            reading_reply: false,
            ready_since: None,
            probing: false,
            probed_ms: None,
            ended_ms: None,
            taken: false,
        };
        let status = s.status(p.now_ms);
        if let Some(key) = &s.key {
            let receipt = KeyReceipt {
                prompt_id: s.id,
                sender_pane: s.sender_pane,
                key_sha256: key_sha256(key),
                pid: s.target_pid,
                sent_ms: s.sent_ms,
            };
            self.keys
                .insert((s.sender_pane, receipt.key_sha256.clone()), receipt);
        }
        self.sent.push_back(s);
        Ok(Taken::New(status))
    }

    /// The production admission path. A keyed prompt is not returned to the
    /// window's tick until its receipt is durable; a write failure retracts it.
    pub fn send_durable(&mut self, p: NewPrompt, path: &Path) -> Result<Taken, Refusal> {
        let taken = self.send(p)?;
        if let Taken::New(status) = &taken {
            if let Some(receipt) = self.key_receipt(status.prompt_id) {
                if let Err(e) = append_key(path, &receipt) {
                    eprintln!("[threshing-floor] prompt key receipt could not be written: {e}");
                    self.retract_new(status.prompt_id);
                    // The write may have left a complete line without durable
                    // confirmation. Do not append another use of any key in
                    // this process until the ledger has been inspected anew.
                    self.key_store_unavailable = true;
                    return Err(Refusal::PromptKeyStoreUnavailable);
                }
            }
        }
        Ok(taken)
    }

    /// The window could not do what an [`Act`] asked — the pane went between
    /// the decision and the write.
    pub fn fail(&mut self, id: AskId, why: &str, now_ms: u64) -> bool {
        match self.get_mut(id) {
            Some(s) if s.stage.is_open() => {
                end(s, failed(why), now_ms);
                true
            }
            _ => false,
        }
    }

    /// The wake asked for prompt `id` found nothing to wake yet (the worker
    /// is still going to sleep): ask again on the next look.
    pub fn wake_not_taken(&mut self, id: AskId) {
        if let Some(s) = self.get_mut(id) {
            s.woke_ms = None;
        }
    }

    /// The window restarted the asleep worker for prompt `id`.
    pub fn restarted(&mut self, id: AskId) {
        if let Some(s) = self.get_mut(id) {
            s.restarted = true;
        }
    }

    /// The worker's last message, read after it came back to rest. `Err` says
    /// why it is not known.
    pub fn replied(&mut self, id: AskId, reply: Result<String, String>, now_ms: u64) -> bool {
        let Some(s) = self.get_mut(id) else {
            return false;
        };
        if !s.reading_reply || !s.stage.is_open() {
            return false;
        }
        s.reading_reply = false;
        // A probe proves a turn only by finding the reply; anything else
        // leaves the prompt where it was, still waiting to be seen working.
        if std::mem::take(&mut s.probing) && reply.is_err() {
            return false;
        }
        let stage = match reply {
            Ok(text) => PromptStage::Finished {
                reply: Some(text),
                reply_unknown: None,
            },
            Err(why) => PromptStage::Finished {
                reply: None,
                reply_unknown: Some(why),
            },
        };
        end(s, stage, now_ms);
        true
    }

    /// A sender's pane closed: what it sent and has not been typed is dropped
    /// with it. A prompt already typed stays to the end, for the record.
    pub fn sender_gone(&mut self, sender_pane: u64, now_ms: u64) -> Vec<AskId> {
        let mut ended = Vec::new();
        for s in self.sent.iter_mut() {
            if s.sender_pane == sender_pane && s.stage.is_open() && !s.stage.is_typed() {
                end(s, failed("the pane that sent it closed"), now_ms);
                ended.push(s.id);
            }
        }
        ended
    }

    /// One look at every worker with an open prompt. `look` is asked once per
    /// worker for its head prompt, so a worker's queue moves one prompt at a
    /// time, and once more for one steer behind the head; the answer is what
    /// the window must do, in order. A prompt not yet typed is not looked at
    /// while another prompt to its worker is pasted and waiting for Enter, so
    /// two pastes never share the worker's prompt.
    pub fn tick(&mut self, now_ms: u64, mut look: impl FnMut(&Sent) -> Worker) -> Vec<Act> {
        let mut acts = Vec::new();
        // Each worker looked at, and whether its head prompt has been typed.
        let mut seen_workers: Vec<(u32, bool)> = Vec::new();
        let mut steered: Vec<u32> = Vec::new();
        let mut typing: Vec<(u32, AskId)> = self
            .sent
            .iter()
            .filter(|s| s.stage == PromptStage::Typing)
            .map(|s| (s.target_pid, s.id))
            .collect();
        for i in 0..self.sent.len() {
            let pid = self.sent[i].target_pid;
            if !self.sent[i].stage.is_open() {
                continue;
            }
            let id = self.sent[i].id;
            // Whether a prompt ahead of it was looked at, and if so whether
            // that prompt has been typed.
            let ahead = seen_workers
                .iter()
                .find(|(p, _)| *p == pid)
                .map(|&(_, typed)| typed);
            let head = ahead.is_none();
            let keyboard_taken = typing.iter().any(|&(p, other)| p == pid && other != id);
            let untyped = !self.sent[i].stage.is_typed();
            // One steer not yet typed is looked at per worker per look; one
            // already typed is followed to its end like any other, and holds
            // no later steer back.
            let steer_now = !head && self.sent[i].steer && (!untyped || !steered.contains(&pid));
            if steer_now && untyped {
                steered.push(pid);
            }
            if (!head && !steer_now) || (untyped && keyboard_taken) {
                // Behind another prompt, or kept off a prompt another paste is
                // using, it is not looked at. While the worker is taking the
                // head prompt's turn its wait stands still, however long the
                // turn runs (#1576); while that prompt is itself still waiting
                // for rest, its wait runs out too: a person's notes can hold the
                // head for hours.
                if head {
                    seen_workers.push((pid, false));
                }
                let head_typed = ahead == Some(true);
                let s = &mut self.sent[i];
                if !matches!(s.stage, PromptStage::Waiting { .. }) {
                    continue;
                }
                if head_typed {
                    s.waiting_from = now_ms;
                } else if overdue(s, now_ms) {
                    end(
                        s,
                        failed("another prompt was still ahead of it when its wait ran out"),
                        now_ms,
                    );
                    acts.push(Act::Record(s.id));
                }
                continue;
            }
            let w = look(&self.sent[i]);
            let s = &mut self.sent[i];
            let before = s.stage.word();
            step(s, &w, now_ms, &mut acts, !head);
            if s.stage.word() != before {
                acts.push(Act::Record(s.id));
            }
            // A head that ended on this look is not a turn under way: one that
            // gave up waiting for rest leaves those behind it their own clocks.
            if head {
                seen_workers.push((pid, s.stage.is_open() && s.stage.is_typed()));
            }
            if s.stage == PromptStage::Typing {
                typing.push((pid, s.id));
            }
        }
        self.prune(now_ms);
        acts
    }

    fn prune(&mut self, now_ms: u64) {
        self.sent.retain(|s| {
            s.ended_ms
                .is_none_or(|t| now_ms.saturating_sub(t) < KEEP_ENDED_MS)
        });
        let mut ended = self.sent.iter().filter(|s| !s.stage.is_open()).count();
        while ended > KEEP_ENDED {
            let Some(i) = self.sent.iter().position(|s| !s.stage.is_open()) else {
                break;
            };
            self.sent.remove(i);
            ended -= 1;
        }
    }
}

fn failed(why: &str) -> PromptStage {
    PromptStage::Failed {
        why: why.to_string(),
    }
}

fn end(s: &mut Sent, stage: PromptStage, now_ms: u64) {
    s.stage = stage;
    s.ended_ms = Some(now_ms);
    s.reading_reply = false;
    s.probing = false;
}

/// Whether a prompt has waited as long as its sender's kind waits.
fn overdue(s: &Sent, now: u64) -> bool {
    let most = if crate::reader::is_sender(s.sender_pane) {
        crate::reader::WAIT_MS
    } else {
        WAIT_FOR_REST_MS
    };
    now.saturating_sub(s.waiting_from) > most
}

/// One prompt's move on one tick. `behind` is a steer looked at past the head
/// of its worker's queue: it may only be typed into a turn that is running,
/// the one it was sent to steer. At rest or asleep it waits for its place, so
/// it never starts a turn of its own while the prompt ahead of it is still
/// having its reply read, and never wakes a worker the head is waking.
fn step(s: &mut Sent, w: &Worker, now: u64, acts: &mut Vec<Act>, behind: bool) {
    // A probe that never answers must not hold the prompt open: past the
    // take-up limit it is dropped, and a late answer changes nothing.
    let past_take_up = s
        .entered_ms
        .is_some_and(|e| now.saturating_sub(e) > TAKE_UP_MS);
    if s.probing && past_take_up {
        s.probing = false;
        s.reading_reply = false;
    }
    if s.reading_reply {
        return;
    }
    if let Some(pid) = w.pid {
        s.target_pid = pid;
    }
    // At rest is a run of looks, not one: a streaming agent's screen can read
    // at rest between two chunks (rig run 4, Claude Code writing a story). The
    // run restarts on any look that is not at rest, and on any turn the
    // pane's own scan saw begin inside it, even one that began and ended
    // between two looks.
    if w.seen == Seen::Ready {
        let since = s.ready_since.get_or_insert(now);
        if w.turn_began_ms.is_some_and(|t| t >= *since) {
            *since = now;
        }
    } else {
        s.ready_since = None;
    }
    let settled = s
        .ready_since
        .is_some_and(|t| now.saturating_sub(t) >= SETTLE_MS);
    if w.seen == Seen::Gone {
        let why = if s.stage.is_typed() {
            "the worker's pane closed, or stopped being an agent, before it finished"
        } else {
            "the worker's pane closed, or stopped being an agent, before it was typed"
        };
        end(s, failed(why), now);
        return;
    }
    match s.stage.clone() {
        PromptStage::Waiting { .. } => {
            // A line erased, a pane made read-only or off-limits, MCP off:
            // nothing typed yet, so nothing will be.
            if let Err(r) = &w.allowed {
                end(s, failed(r.why()), now);
                return;
            }
            if overdue(s, now) {
                let long = if crate::reader::is_sender(s.sender_pane) {
                    "twelve hours"
                } else {
                    "ten minutes"
                };
                let why = format!(
                    "the worker did not come to rest at its prompt within {long} (it was {})",
                    w.label
                );
                end(s, failed(&why), now);
                return;
            }
            let quiet = w
                .person_key_ms
                .is_none_or(|t| now.saturating_sub(t) >= QUIET_MS);
            // A steer is typed into a running turn as well as at rest; every
            // other rule of typing holds for it.
            let at_prompt = if behind {
                s.steer && w.seen == Seen::Working
            } else {
                w.seen == Seen::Ready || (s.steer && w.seen == Seen::Working)
            };
            let worker = match w.seen {
                Seen::Ready | Seen::Dormant if behind => {
                    format!("{}; a prompt ahead of it goes first", w.label)
                }
                _ if at_prompt && w.picker => "showing a picker for its person".to_string(),
                _ if at_prompt && !quiet => "being typed in by its person".to_string(),
                _ if at_prompt && !w.takes_paste => {
                    "at a prompt that does not take a paste".to_string()
                }
                Seen::Ready if !settled => "coming to rest".to_string(),
                _ if at_prompt && w.unsure.is_some() => w.unsure.unwrap_or_default().to_string(),
                Seen::Working if at_prompt && !w.running => {
                    format!(
                        "{}, but its screen does not show a running turn clearly",
                        w.label
                    )
                }
                _ if at_prompt => {
                    s.before = w.rows.clone();
                    s.pasted_ms = Some(now);
                    s.mid_turn = w.seen == Seen::Working;
                    s.stage = PromptStage::Typing;
                    acts.push(Act::Paste(s.id));
                    return;
                }
                Seen::Dormant => {
                    if s.woke_ms.is_none_or(|t| now.saturating_sub(t) >= REWAKE_MS) {
                        s.woke_ms = Some(now);
                        acts.push(Act::Wake(s.id));
                    }
                    format!("{}; waking it", w.label)
                }
                // Its state can still be called working: see `Seen::of_screen`.
                Seen::Blocked => "showing a question for its person".to_string(),
                _ => w.label.clone(),
            };
            s.stage = PromptStage::Waiting { worker };
        }
        PromptStage::Typing => {
            let since = now.saturating_sub(s.pasted_ms.unwrap_or(now));
            if since < ENTER_AFTER_MS {
                return;
            }
            // The line is read again before Enter, not only before the paste:
            // a line erased in the second between them means no Enter, so no
            // turn is ever sent along a line that is gone (cross-provider
            // review, 2026-10-27).
            if let Err(r) = &w.allowed {
                end(
                    s,
                    failed(&format!(
                        "pasted, not sent: {} before Enter. The words may be sitting at its prompt.",
                        r.why()
                    )),
                    now,
                );
                return;
            }
            let hold = match w.seen {
                // A steer was pasted into a running turn on purpose.
                Seen::Working if s.steer => None,
                Seen::Working => Some("it started working on something else before Enter"),
                Seen::Blocked => Some("a prompt for its person came up before Enter"),
                Seen::Errored => Some("an error came up on its screen before Enter"),
                Seen::Dormant => Some("it went to rest before Enter"),
                Seen::Ready | Seen::Unreadable | Seen::Gone => None,
            };
            let typed_over = w
                .person_key_ms
                .is_some_and(|t| t >= s.pasted_ms.unwrap_or(now));
            let hold = hold.or(typed_over.then_some("its person typed in the pane before Enter"));
            if let Some(why) = hold {
                end(
                    s,
                    failed(&format!(
                        "pasted, not sent: {why}. The words may be sitting at its prompt; the next prompt to this pane is pasted after them, and Enter sends both."
                    )),
                    now,
                );
                return;
            }
            // A steer into a turn is entered on the same proof it was pasted on:
            // a screen that has stopped giving it is waited for, not trusted.
            let unclear = match w.seen {
                Seen::Working => s.steer && !w.running,
                Seen::Unreadable => s.mid_turn,
                _ => false,
            }
            .then_some("its screen no longer shows a running turn clearly");
            if let Some(what) = w.unsure.or(unclear) {
                if since >= SHOW_PASTE_MS {
                    end(
                        s,
                        failed(&format!(
                            "pasted, not sent: {what}. The words may be sitting at its prompt."
                        )),
                        now,
                    );
                }
                return;
            }
            if shows_paste(&s.before, &w.rows, s.id) {
                s.entered_ms = Some(now);
                s.stage = PromptStage::Delivered;
                acts.push(Act::Enter(s.id));
            } else if since >= SHOW_PASTE_MS {
                end(
                    s,
                    failed(
                        "pasted, not sent: the words never showed at the worker's prompt, so Enter \
                         was not pressed. They may be sitting at its prompt; the next prompt to \
                         this pane is pasted after them, and Enter sends both.",
                    ),
                    now,
                );
            }
        }
        PromptStage::Delivered | PromptStage::Working { .. } => {
            let entered = s.entered_ms.unwrap_or(now);
            // Taken: seen working on a look, or a turn the pane's own scan saw
            // begin after Enter — one that began and ended between two looks.
            let worked = matches!(s.stage, PromptStage::Working { .. })
                || w.turn_began_ms.is_some_and(|t| t >= entered);
            // Not the stage: an error on screen reads as `Working` there, and it
            // can come up before a turn has begun.
            s.taken |= w.seen == Seen::Working || w.turn_began_ms.is_some_and(|t| t >= entered);
            if w.seen == Seen::Errored {
                let since = *s.errored_ms.get_or_insert(now);
                if now.saturating_sub(since) >= ERROR_ENDS_MS {
                    end(
                        s,
                        failed("an error stayed on the worker's screen for a minute (a rate limit or an API error); it may not have finished"),
                        now,
                    );
                    return;
                }
            } else {
                s.errored_ms = None;
            }
            if w.seen == Seen::Unreadable && worked {
                let since = *s.unreadable_ms.get_or_insert(now);
                if now.saturating_sub(since) >= UNREADABLE_ENDS_MS {
                    end(
                        s,
                        failed("the worker took the prompt, then its screen could not be read for fifteen minutes; its outcome is unknown. Read it with pane_events or look at the pane"),
                        now,
                    );
                    return;
                }
            } else {
                s.unreadable_ms = None;
            }
            match w.seen {
                Seen::Working | Seen::Blocked | Seen::Errored => {
                    s.stage = PromptStage::Working {
                        worker: w.label.clone(),
                    };
                }
                Seen::Ready if worked && settled => {
                    s.reading_reply = true;
                    acts.push(Act::ReadReply(s.id));
                }
                Seen::Ready if worked => {
                    s.stage = PromptStage::Working {
                        worker: "coming to rest".to_string(),
                    };
                }
                Seen::Dormant if worked => {
                    end(
                        s,
                        failed(
                            "the worker was put to rest or ended before it came back to its prompt",
                        ),
                        now,
                    );
                }
                // At rest and never seen taking it: its own transcript can
                // still show the turn happened, so look there now and then.
                Seen::Ready
                    if !worked
                        && settled
                        && now.saturating_sub(entered) >= PROBE_AFTER_MS
                        && s.probed_ms
                            .is_none_or(|t| now.saturating_sub(t) >= PROBE_AFTER_MS)
                        && now.saturating_sub(entered) <= TAKE_UP_MS =>
                {
                    s.probed_ms = Some(now);
                    s.reading_reply = true;
                    s.probing = true;
                    acts.push(Act::Probe(s.id));
                }
                _ if !worked && now.saturating_sub(entered) > TAKE_UP_MS => {
                    end(
                        s,
                        failed("Enter was pressed, but the worker was never seen working on it; look at the pane"),
                        now,
                    );
                }
                _ if worked => {
                    s.stage = PromptStage::Working {
                        worker: w.label.clone(),
                    };
                }
                _ => {}
            }
        }
        PromptStage::Finished { .. } | PromptStage::Failed { .. } | PromptStage::Expired => {}
    }
}

/// Whether the paste shows on the worker's screen: some row near the bottom
/// that was not there before the paste carries this prompt's own number, or
/// one more of the placeholders the program draws in place of a long paste
/// than the screen held before. A number in an unchanged row is an earlier
/// prompt in its history and proves nothing. A placeholder is counted rather
/// than looked for in a changed row, because an earlier prompt's unsent paste
/// can sit in the composer and change shape (rewrap, a cursor) without this
/// paste having landed; only a new one is this paste. A count that cannot
/// grow, because the screen scrolled one away, means no Enter: the safe side.
pub fn shows_paste(before: &[String], after: &[String], id: AskId) -> bool {
    let tag = tag(id);
    let placeholders = |rows: &[String]| -> usize {
        rows.iter()
            .map(|row| {
                PLACEHOLDERS
                    .iter()
                    .map(|p| row.matches(p).count())
                    .sum::<usize>()
            })
            .sum()
    };
    after
        .iter()
        .filter(|row| !before.contains(row))
        .any(|row| row.contains(&tag))
        || placeholders(after) > placeholders(before)
}

/// How the agent programs draw a paste too long to show: Claude Code's
/// `[Pasted text #1 +40 lines]`, Codex's `[Pasted Content 1204 chars]`.
const PLACEHOLDERS: [&str; 2] = ["[Pasted text", "[Pasted Content"];

/// The prompt's number as its header writes it, the string looked for on the
/// worker's screen and in its transcript. It ends at the comma, so prompt 17
/// is never found inside prompt 171.
pub fn tag(id: AskId) -> String {
    format!("Threshing Floor prompt {},", id.0)
}

/// The words as they are pasted: every control character but newline and tab
/// taken out, so nothing in a brief can close the paste's bracket or press a
/// key, and line endings made newlines. Trailing whitespace goes: Enter is
/// the window's to press.
pub fn clean(text: &str) -> String {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    let kept: String = unified
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect();
    kept.trim_end().to_string()
}

/// A name for the header, one line and short: a title is another program's
/// words.
fn one_line(name: &str, max: usize) -> String {
    let flat: String = clean(name)
        .chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .collect();
    let flat = flat.trim();
    if flat.chars().count() <= max {
        flat.to_string()
    } else {
        let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}\u{2026}")
    }
}

/// The line the worker reads first: that this turn came from another agent,
/// which one, by what right, and what happens to its answer. `returns` is
/// whether the worker's last message will be handed back — only when its
/// conversation is proven its own.
pub fn header(id: AskId, sender: &str, sender_pid: Option<u32>, returns: bool) -> String {
    let who = match sender_pid {
        Some(pid) => format!("{} (pid {pid})", one_line(sender, 80)),
        None => one_line(sender, 80),
    };
    let back = if returns {
        "Your last message this turn is returned to the sender."
    } else {
        "The sender is told when you finish."
    };
    format!(
        "[{} from {who}: a person drew a prompt line from that agent to you. {back}]",
        tag(id)
    )
}

/// The header for a prompt along a line no person drew: from a coordinator
/// to an agent its `start_team` started.
///
/// [`header`] says "a person drew a prompt line", and here that would be
/// false. What is true is said instead: the sender started this agent, and a
/// person switched on the setting that let it.
pub fn header_team(id: AskId, sender: &str, sender_pid: Option<u32>, returns: bool) -> String {
    let who = match sender_pid {
        Some(pid) => format!("{} (pid {pid})", one_line(sender, 80)),
        None => one_line(sender, 80),
    };
    let back = if returns {
        "Your last message this turn is returned to the sender."
    } else {
        "The sender is told when you finish."
    };
    format!(
        "[{} from {who}: your coordinator, the agent that started you. A person switched on \
         High trust agentic in this window, which lets it prompt the agents it starts. {back}]",
        tag(id)
    )
}

/// The header for a prompt that came from an agent on another machine.
///
/// It says a different thing from [`header`], because a different thing is
/// true: no person drew a line on this machine. A person on the sending
/// machine drew one there, and a person here told this machine to take
/// prompts from that one. The worker is told both, and where the sender is.
pub fn header_far(id: AskId, sender: &str, returns: bool) -> String {
    let back = if returns {
        "Your last message this turn is returned to the sender."
    } else {
        "The sender is told when you finish."
    };
    format!(
        "[{} from {}: an agent on another machine. A person there drew a prompt line from it \
         to you, and this machine is set to take prompts from that one. {back}]",
        tag(id),
        one_line(sender, 120)
    )
}

/// The header, a blank line, and the brief.
pub fn compose(header: &str, brief: &str) -> String {
    format!("{header}\n\n{brief}")
}

/// The line a worker restarted from sleep reads under the header. A woken
/// agent is a new process holding the old conversation: it would otherwise
/// take a background job it started, or a permission its person granted for
/// that session, to be still there. Parker, 2026-10-27: "a sleepy worker is
/// different than a resting worker".
pub const WOKEN_NOTE: &str = "[You were asleep, and Terminal Delight restarted you from your \
     saved conversation for this prompt. Anything that lived only in your old process is gone: \
     background shells, permissions granted for that session only, and running loops.]";

/// The line under a steer's header: it arrived while the worker was working,
/// and is meant for the turn it is in, not for after it.
pub const STEER_NOTE: &str = "[Sent as a steer while you were working: take it into account in \
     the work you are doing now, rather than after it.]";

/// The words pasted for `s`: its text, with [`WOKEN_NOTE`] under the header
/// when the window restarted the worker for it. The header stays the first
/// line, so the prompt's number is where it is looked for.
pub fn paste_text(s: &Sent) -> String {
    if !s.restarted {
        return s.text.clone();
    }
    match s.text.split_once('\n') {
        Some((header, rest)) => format!("{header}\n{WOKEN_NOTE}\n{rest}"),
        None => format!("{}\n{WOKEN_NOTE}", s.text),
    }
}

/// A sender's key, checked: short, one line.
pub fn key_of(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(k) if k.chars().count() > KEY_MAX_CHARS => Err("`key` is longer than 64 characters"),
        Some(k) if k.chars().any(char::is_control) => Err("`key` must be one line of text"),
        Some(k) => Ok(Some(k.to_string())),
    }
}

static WINDOW_STARTED_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

/// When this window process started its prompt book, in [`now_ms`]'s clock.
/// Set once, when the first workspace is built; read by `prompt_status` to
/// tell an earlier window's prompt from one never sent.
pub fn window_started_ms() -> u64 {
    *WINDOW_STARTED_MS.get_or_init(now_ms)
}

/// Milliseconds since the epoch, the clock every stage is stamped in.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The two things a prompt ever types, and nothing else can be named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keys<'a> {
    /// The prompt's words, as one bracketed paste.
    Paste(&'a str),
    /// One carriage return.
    Enter,
}

/// The bytes of a prompt's paste, or `None` when nothing may be written: a
/// prompt that has not asked for bracketed paste (every newline would be an
/// Enter there), or no words left once they are cleaned. Cleaned again here,
/// whatever the caller did, so the bracket can only be closed by its own
/// closer.
pub fn paste(text: &str, bracketed: bool) -> Option<Vec<u8>> {
    if !bracketed {
        return None;
    }
    let clean = clean(text);
    if clean.is_empty() {
        return None;
    }
    Some([b"\x1b[200~", clean.as_bytes(), b"\x1b[201~"].concat())
}

/// How much of a transcript's end is read for a reply. A turn that ran many
/// tools writes a lot after the prompt; past this, the prompt is not found and
/// the reply is said to be unknown rather than guessed.
pub const REPLY_TAIL: u64 = 8 * 1024 * 1024;

/// The worker's last message after this prompt, from a chunk of its own
/// transcript, Claude Code's or Codex's. The prompt's number must be in a
/// line before the message: that is what proves the file is the conversation
/// that took this prompt, and that the message answers it rather than an
/// earlier turn.
pub fn last_reply(jsonl: &str, id: AskId) -> Result<String, &'static str> {
    let tag = tag(id);
    let mut lines: Vec<&str> = jsonl.lines().collect();
    // The prompt's own turn, not any line that repeats it: Claude Code writes
    // a `last-prompt` entry carrying the prompt's words after the reply, and
    // anchoring there found "no message after" a prompt it had answered.
    let Some(at) = lines.iter().rposition(|l| {
        l.contains(&tag)
            && serde_json::from_str::<serde_json::Value>(l).is_ok_and(|v| is_user_turn(&v))
    }) else {
        return Err(NOT_SHOWN);
    };
    lines.drain(..=at);
    for line in lines.iter().rev() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(text) = reply_text(&v) {
            return Ok(text);
        }
    }
    Err(NOTHING_AFTER)
}

/// A turn the person, or a prompt, typed: Claude Code's `user` entry whose
/// content is words rather than a tool's result, its `queued_command`
/// attachment for words entered mid-turn, or Codex's `response_item` message
/// from the user.
fn is_user_turn(v: &serde_json::Value) -> bool {
    match v["type"].as_str() {
        Some("user") => match &v["message"]["content"] {
            serde_json::Value::String(_) => true,
            serde_json::Value::Array(blocks) => blocks.iter().any(|b| b["type"] == "text"),
            _ => false,
        },
        Some("response_item") => {
            v["payload"]["type"] == "message" && v["payload"]["role"] == "user"
        }
        // A message entered while Claude Code was working (a steer): it
        // reaches the model at the next tool call and is written as an
        // attachment, not as a turn of its own.
        Some("attachment") => v["attachment"]["type"] == "queued_command",
        _ => false,
    }
}

/// An assistant message's words: Claude Code's `assistant` entry with `text`
/// blocks, or Codex's `response_item` message from the assistant with
/// `output_text` blocks. Tool calls carry no words and are passed over.
fn reply_text(v: &serde_json::Value) -> Option<String> {
    let blocks = match v["type"].as_str()? {
        "assistant" => v["message"]["content"].as_array()?,
        "response_item"
            if v["payload"]["type"].as_str() == Some("message")
                && v["payload"]["role"].as_str() == Some("assistant") =>
        {
            v["payload"]["content"].as_array()?
        }
        _ => return None,
    };
    let words: Vec<&str> = blocks
        .iter()
        .filter(|b| matches!(b["type"].as_str(), Some("text" | "output_text")))
        .filter_map(|b| b["text"].as_str())
        .collect();
    let text = words.join("\n");
    (!text.trim().is_empty()).then(|| text.trim().to_string())
}

/// How many times a reply is looked for, [`REPLY_RETRY_MS`] apart, while the
/// program may still be writing it.
pub const REPLY_TRIES: u32 = 10;
pub const REPLY_RETRY_MS: u64 = 500;

/// What a reply is unknown for when the worker's pane names no conversation.
pub const NO_CONVERSATION: &str = "its pane names no conversation that could be read";

/// Whether a reply that was not found may yet be: the transcript has not
/// caught up with the screen. A file that cannot be opened, or a pane with no
/// conversation, will not change in a few seconds.
pub fn worth_another_look(why: &str) -> bool {
    why == NOT_SHOWN || why == NOTHING_AFTER
}

const NOT_SHOWN: &str = "its conversation does not show this prompt";
const NOTHING_AFTER: &str = "it wrote no message after this prompt";

/// [`last_reply`] from the end of the transcript at `path`.
pub fn read_reply(path: &std::path::Path, id: AskId) -> Result<String, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)
        .map_err(|e| format!("its conversation could not be opened: {e}"))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    f.seek(SeekFrom::Start(len.saturating_sub(REPLY_TAIL)))
        .map_err(|e| format!("its conversation could not be read: {e}"))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)
        .map_err(|e| format!("its conversation could not be read: {e}"))?;
    last_reply(&String::from_utf8_lossy(&buf), id).map_err(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_800_000_000_000;

    fn new(id: u64, sender: u64, pid: u32, key: Option<&str>) -> NewPrompt {
        NewPrompt {
            id: AskId(id),
            sender_pane: sender,
            from: Some(SeatId(1)),
            to: Some(SeatId(2)),
            target_pid: pid,
            key: key.map(str::to_string),
            text: compose(
                &header(AskId(id), "planner", Some(10), true),
                "do the thing",
            ),
            brief_len: 12,
            brief_sha256: "x".into(),
            now_ms: T0,
            steer: false,
        }
    }

    fn steer(id: u64, sender: u64, pid: u32) -> NewPrompt {
        NewPrompt {
            steer: true,
            ..new(id, sender, pid, None)
        }
    }

    fn notes(id: u64, pid: u32) -> NewPrompt {
        NewPrompt {
            key: Some(format!("send-{id}")),
            text: compose(&crate::reader::header(AskId(id)), "yes"),
            ..new(id, crate::reader::SENDER, pid, None)
        }
    }

    /// A person's notes outwait a long turn, several sends queue, and an
    /// agent's prompt behind them still gives up at its own ten minutes.
    ///
    /// Mutation-tested: giving the reader an agent's ten minutes, dropping
    /// its exemption from one at a time, and dropping the look at prompts
    /// behind the head each fail this.
    #[test]
    fn a_persons_notes_wait_out_a_long_turn_and_hold_nobody_behind_them_open() {
        let mut b = PromptBook::default();
        assert!(matches!(b.send(notes(1, 500)), Ok(Taken::New(_))));
        assert!(matches!(b.send(notes(2, 500)), Ok(Taken::New(_))));
        b.send(new(3, 10, 500, None)).unwrap();
        let acts = b.tick(T0 + WAIT_FOR_REST_MS + 1, |_| worker(Seen::Working));
        assert!(b.get(AskId(1)).unwrap().stage.is_open());
        assert!(b.get(AskId(2)).unwrap().stage.is_open());
        assert!(matches!(
            b.get(AskId(3)).unwrap().stage,
            PromptStage::Failed { .. }
        ));
        assert!(acts.contains(&Act::Record(AskId(3))));
        assert!(!acts.iter().any(|a| matches!(a, Act::Paste(_))));
        b.tick(T0 + crate::reader::WAIT_MS + 1, |_| worker(Seen::Working));
        for id in [1, 2] {
            assert!(matches!(
                b.get(AskId(id)).unwrap().stage,
                PromptStage::Failed { .. }
            ));
        }
        assert!(crate::reader::standing(b.get(AskId(1))).contains("twelve hours"));
    }

    /// While something about the worker is not known, neither the paste nor the
    /// Enter goes, and a paste left without its Enter says so. An error that
    /// comes up straight after Enter is not the agent taking the words.
    ///
    /// Mutation-tested: dropping the hold at either step, and counting the
    /// `Working` stage as taken, each fail this.
    #[test]
    fn notes_are_held_while_the_conversation_is_unknown_and_an_error_is_not_delivery() {
        let unsure = || Worker {
            unsure: Some("not known"),
            ..worker(Seen::Ready)
        };
        let mut b = PromptBook::default();
        b.send(notes(1, 500)).unwrap();
        b.tick(T0, |_| unsure());
        assert!(b.tick(T0 + SETTLE_MS, |_| unsure()).is_empty());
        assert!(crate::reader::standing(b.get(AskId(1))).contains("not known"));
        // Known again: pasted. Unknown again before Enter: no Enter, though
        // the paste is there to see.
        let t = T0 + SETTLE_MS + 1;
        assert!(b
            .tick(t, |_| worker(Seen::Ready))
            .contains(&Act::Paste(AskId(1))));
        let shown = tag(AskId(1));
        let landed = |w: Worker| with_rows(w, &[&shown, "? for shortcuts"]);
        assert!(b.tick(t + ENTER_AFTER_MS, |_| landed(unsure())).is_empty());
        let mut lost = b;
        let mut b = PromptBook::default();
        lost.tick(t + SHOW_PASTE_MS, |_| landed(unsure()));
        assert!(crate::reader::standing(lost.get(AskId(1))).contains("left_at_prompt"));

        b.send(notes(2, 500)).unwrap();
        b.tick(T0, |_| worker(Seen::Ready));
        b.tick(T0 + SETTLE_MS, |_| worker(Seen::Ready));
        let t = T0 + SETTLE_MS + ENTER_AFTER_MS;
        let shown = tag(AskId(2));
        let acts = b.tick(t, |_| {
            with_rows(worker(Seen::Ready), &[&shown, "? for shortcuts"])
        });
        assert!(acts.contains(&Act::Enter(AskId(2))));
        for later in [1, 1_000, ERROR_ENDS_MS + 2] {
            b.tick(t + later, |_| worker(Seen::Errored));
            assert!(!crate::reader::standing(b.get(AskId(2))).contains("delivered"));
        }
        assert!(!b.get(AskId(2)).unwrap().stage.is_open());
        assert!(crate::reader::standing(b.get(AskId(2))).contains("unknown"));
    }

    /// What Hotiron is told at each stage: delivered only once the agent
    /// was seen taking the words, and unknown where nobody can say.
    #[test]
    fn the_reader_is_told_delivered_only_when_the_agent_took_it() {
        let state = |s: &Sent| {
            let v: serde_json::Value =
                serde_json::from_str(&crate::reader::standing(Some(s))).unwrap();
            (
                v["state"].as_str().unwrap().to_string(),
                v["code"].as_str().unwrap_or_default().to_string(),
            )
        };
        let mut b = PromptBook::default();
        b.send(notes(1, 500)).unwrap();
        let s = b.get(AskId(1)).unwrap().clone();
        let at = |stage, f: &dyn Fn(&mut Sent)| {
            let mut s = Sent { stage, ..s.clone() };
            f(&mut s);
            state(&s)
        };
        let says = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(state(&s), says("waiting", ""));
        assert_eq!(at(PromptStage::Typing, &|_| ()), says("waiting", ""));
        assert_eq!(at(PromptStage::Delivered, &|_| ()), says("waiting", ""));
        // An error on screen reads as working too. Only a turn seen is one.
        let working = PromptStage::Working { worker: "x".into() };
        assert_eq!(at(working.clone(), &|_| ()), says("waiting", ""));
        assert_eq!(at(working, &|s| s.taken = true), says("delivered", ""));
        let finished = |reply: Option<&str>| PromptStage::Finished {
            reply: reply.map(str::to_string),
            reply_unknown: None,
        };
        assert_eq!(at(finished(Some("ok")), &|_| ()), says("delivered", ""));
        assert_eq!(at(finished(None), &|_| ()), says("unknown", ""));
        let pasted = |s: &mut Sent| s.pasted_ms = Some(T0);
        let entered = |s: &mut Sent| (s.pasted_ms, s.entered_ms) = (Some(T0), Some(T0));
        let taken = |s: &mut Sent| (s.entered_ms, s.taken) = (Some(T0), true);
        assert_eq!(at(failed("w"), &|_| ()), says("refused", "not_typed"));
        assert_eq!(at(failed("w"), &pasted), says("refused", "left_at_prompt"));
        assert_eq!(at(failed("w"), &entered), says("unknown", ""));
        assert_eq!(at(failed("w"), &taken), says("delivered", ""));
        assert_eq!(at(PromptStage::Expired, &|_| ()), says("unknown", ""));
        assert!(crate::reader::standing(None).contains("unknown"));
    }

    /// The first look after the pause before Enter.
    const E: u64 = ENTER_AFTER_MS + 200;

    fn worker(seen: Seen) -> Worker {
        Worker {
            seen,
            running: seen == Seen::Working,
            label: format!("{seen:?}").to_lowercase(),
            takes_paste: true,
            picker: false,
            person_key_ms: None,
            turn_began_ms: None,
            rows: vec!["\u{2500}".repeat(20), "> ".into(), "? for shortcuts".into()],
            allowed: Ok(()),
            unsure: None,
            pid: None,
        }
    }

    fn with_rows(mut w: Worker, rows: &[&str]) -> Worker {
        w.rows = rows.iter().map(|r| r.to_string()).collect();
        w
    }

    fn stage(book: &PromptBook, id: u64) -> PromptStage {
        book.get(AskId(id)).unwrap().stage.clone()
    }

    /// Paste at rest, Enter once the paste shows, working, back at rest, the
    /// reply read: the whole road, one act at a time.
    #[test]
    fn a_prompt_goes_paste_enter_working_finished() {
        let mut b = PromptBook::default();
        assert!(matches!(b.send(new(7, 1, 500, None)), Ok(Taken::New(_))));
        // One look at rest is not rest: the first starts the run.
        assert_eq!(b.tick(T0 + 10, |_| worker(Seen::Ready)), vec![]);
        assert_eq!(
            stage(&b, 7),
            PromptStage::Waiting {
                worker: "coming to rest".into()
            }
        );
        let acts = b.tick(T0 + 10 + SETTLE_MS, |_| worker(Seen::Ready));
        assert_eq!(acts, vec![Act::Paste(AskId(7)), Act::Record(AskId(7))]);
        assert_eq!(stage(&b, 7), PromptStage::Typing);
        let t = T0 + 10 + SETTLE_MS;
        // Too soon to look for the paste.
        assert_eq!(b.tick(t + 100, |_| worker(Seen::Ready)), vec![]);
        let pasted = with_rows(
            worker(Seen::Unreadable),
            &["> [Threshing Floor prompt 7, from planner"],
        );
        let acts = b.tick(t + E, |_| pasted.clone());
        assert_eq!(acts, vec![Act::Enter(AskId(7)), Act::Record(AskId(7))]);
        let acts = b.tick(t + E + 1_000, |_| worker(Seen::Working));
        assert_eq!(acts, vec![Act::Record(AskId(7))]);
        assert!(matches!(stage(&b, 7), PromptStage::Working { .. }));
        // Back at rest: settled first, then read, so a pause in a streaming
        // turn is never taken for its end.
        assert_eq!(b.tick(t + 9_000, |_| worker(Seen::Ready)), vec![]);
        assert_eq!(b.tick(t + 9_500, |_| worker(Seen::Working)), vec![]);
        assert_eq!(b.tick(t + 10_000, |_| worker(Seen::Ready)), vec![]);
        let acts = b.tick(t + 10_000 + SETTLE_MS, |_| worker(Seen::Ready));
        assert_eq!(acts, vec![Act::ReadReply(AskId(7))]);
        // While the reply is read the prompt is still open, and nothing moves.
        assert_eq!(
            b.tick(t + 10_000 + SETTLE_MS + 500, |_| worker(Seen::Gone)),
            vec![]
        );
        assert!(b.replied(AskId(7), Ok("done".into()), t + 10_000 + SETTLE_MS + 600));
        assert_eq!(
            stage(&b, 7),
            PromptStage::Finished {
                reply: Some("done".into()),
                reply_unknown: None
            }
        );
    }

    /// #1576, the issue's own reproducer: two senders prompt one worker at
    /// once, and the first sender's turn runs past ten minutes. The second
    /// prompt is typed once the worker settles, because its wait for rest
    /// stood still while the worker took the turn ahead of it. Once it is at
    /// the head its ten minutes run as before.
    ///
    /// Mutation-tested: counting the wait from the send again (the old
    /// `sent_ms`) fails this where prompt 2 should be pasted; treating a head
    /// that ended on its look as a turn under way fails the notes test above.
    #[test]
    fn a_long_turn_ahead_does_not_spend_the_next_senders_wait() {
        // Drive prompt 1 to Working, then keep it working past ten minutes.
        let run_first = |b: &mut PromptBook| -> u64 {
            b.send(new(1, 1, 500, None)).unwrap();
            b.send(new(2, 2, 500, None)).unwrap();
            b.tick(T0 + 10, |_| worker(Seen::Ready));
            let t = T0 + 10 + SETTLE_MS;
            assert!(b
                .tick(t, |_| worker(Seen::Ready))
                .contains(&Act::Paste(AskId(1))));
            let pasted = with_rows(
                worker(Seen::Unreadable),
                &["> [Threshing Floor prompt 1, from planner"],
            );
            assert!(b
                .tick(t + E, |_| pasted.clone())
                .contains(&Act::Enter(AskId(1))));
            let mut now = t + E;
            while now < T0 + WAIT_FOR_REST_MS + 60_000 {
                now += 30_000;
                b.tick(now, |_| worker(Seen::Working));
                assert!(
                    stage(b, 2).is_open(),
                    "prompt 2 failed behind a turn at {now}"
                );
            }
            assert!(matches!(stage(b, 1), PromptStage::Working { .. }));
            // Back at rest: prompt 1 is read and finished.
            b.tick(now + 1_000, |_| worker(Seen::Ready));
            let acts = b.tick(now + 1_000 + SETTLE_MS, |_| worker(Seen::Ready));
            assert_eq!(acts, vec![Act::ReadReply(AskId(1))]);
            assert!(b.replied(AskId(1), Ok("done".into()), now + 1_000 + SETTLE_MS));
            now + 1_000 + SETTLE_MS
        };

        let mut b = PromptBook::default();
        let done = run_first(&mut b);
        assert!(matches!(stage(&b, 2), PromptStage::Waiting { .. }));
        b.tick(done + 100, |_| worker(Seen::Ready));
        let acts = b.tick(done + 100 + SETTLE_MS, |_| worker(Seen::Ready));
        assert!(acts.contains(&Act::Paste(AskId(2))), "{:?}", stage(&b, 2));
        assert_eq!(stage(&b, 2), PromptStage::Typing);

        // At the head, a worker that never rests still costs it ten minutes,
        // counted from when the turn ahead ended, not before.
        let mut b = PromptBook::default();
        let done = run_first(&mut b);
        b.tick(done + WAIT_FOR_REST_MS - 1_000, |_| worker(Seen::Working));
        assert!(stage(&b, 2).is_open());
        b.tick(done + WAIT_FOR_REST_MS + 1_000, |_| worker(Seen::Working));
        match stage(&b, 2) {
            PromptStage::Failed { why } => assert!(why.contains("ten minutes"), "{why}"),
            other => panic!("still {other:?}"),
        }
    }

    /// Nothing is typed into a worker that is not at its own prompt at rest.
    #[test]
    fn nothing_is_typed_unless_the_worker_is_at_rest() {
        for seen in [
            Seen::Working,
            Seen::Blocked,
            Seen::Errored,
            Seen::Unreadable,
        ] {
            let mut b = PromptBook::default();
            b.send(new(1, 1, 500, None)).unwrap();
            let acts = b.tick(T0 + 10, |_| worker(seen));
            assert!(
                !acts
                    .iter()
                    .any(|a| matches!(a, Act::Paste(_) | Act::Enter(_))),
                "{seen:?} was typed into: {acts:?}"
            );
            assert!(
                matches!(stage(&b, 1), PromptStage::Waiting { .. }),
                "{seen:?}"
            );
        }
    }

    /// At rest is not enough: a picker, a person mid-line, or a prompt that
    /// never asked for bracketed paste each hold it back.
    #[test]
    #[allow(clippy::type_complexity)]
    fn rest_with_a_person_or_a_picker_or_no_paste_waits() {
        let cases: [(&str, fn(&mut Worker)); 3] = [
            ("picker", |w| w.picker = true),
            ("typing", |w| w.person_key_ms = Some(T0 + 5)),
            ("no paste", |w| w.takes_paste = false),
        ];
        for (name, tweak) in cases {
            let mut b = PromptBook::default();
            b.send(new(1, 1, 500, None)).unwrap();
            let mut w = worker(Seen::Ready);
            tweak(&mut w);
            b.tick(T0 + 10 - SETTLE_MS, |_| worker(Seen::Ready));
            let acts = b.tick(T0 + 10, |_| w.clone());
            assert!(
                acts.iter().all(|a| !matches!(a, Act::Paste(_))),
                "{name}: {acts:?}"
            );
        }
        // The person's key ages out after the quiet period.
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        let mut w = worker(Seen::Ready);
        w.person_key_ms = Some(T0);
        b.tick(T0 + QUIET_MS - SETTLE_MS, |_| w.clone());
        assert!(!b
            .tick(T0 + QUIET_MS - 1, |_| w.clone())
            .contains(&Act::Paste(AskId(1))));
        assert!(b
            .tick(T0 + QUIET_MS, |_| w.clone())
            .contains(&Act::Paste(AskId(1))));
    }

    /// No proof the paste landed, no Enter: the prompt fails and says where
    /// its words may be.
    #[test]
    fn enter_waits_for_proof_and_gives_up_without_it() {
        let mut b = PromptBook::default();
        b.send(new(3, 1, 500, None)).unwrap();
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        // The screen did not change: no Enter yet, then none ever.
        let acts = b.tick(T0 + 1_000, |_| worker(Seen::Ready));
        assert!(acts.is_empty(), "{acts:?}");
        let acts = b.tick(T0 + SHOW_PASTE_MS, |_| worker(Seen::Ready));
        assert_eq!(acts, vec![Act::Record(AskId(3))]);
        let PromptStage::Failed { why } = stage(&b, 3) else {
            panic!("not failed");
        };
        assert!(why.contains("Enter was not pressed"), "{why}");
    }

    /// A tag already in the worker's history (an unchanged row) is an earlier
    /// prompt and proves nothing; the same tag on a new row, or a placeholder
    /// on a new row, does.
    #[test]
    fn only_a_changed_row_proves_the_paste() {
        let before = vec![
            "[Threshing Floor prompt 9, from x".to_string(),
            "> ".to_string(),
        ];
        assert!(!shows_paste(&before, &before, AskId(9)));
        let after = vec![
            before[0].clone(),
            "> [Threshing Floor prompt 9, from x".into(),
        ];
        assert!(shows_paste(&before, &after, AskId(9)));
        let after = vec![before[0].clone(), "> [Pasted text #1 +40 lines]".into()];
        assert!(shows_paste(&before, &after, AskId(9)));
        let after = vec![
            before[0].clone(),
            "\u{203a} [Pasted Content 1204 chars]".into(),
        ];
        assert!(shows_paste(&before, &after, AskId(9)));
        // Another prompt's number is not this one's.
        let after = vec![
            before[0].clone(),
            "> [Threshing Floor prompt 8, from x".into(),
        ];
        assert!(!shows_paste(&before, &after, AskId(9)));
        // An earlier prompt's unsent paste changing shape is not this paste;
        // a second placeholder beside it is.
        let before = vec!["> [Pasted text #1 +40 lines]".to_string()];
        let reshaped = vec!["> [Pasted text #1 +40 lines]\u{2588}".to_string()];
        assert!(!shows_paste(&before, &reshaped, AskId(9)));
        let joined = vec!["> [Pasted text #1 +40 lines][Pasted text #2 +12 lines]".to_string()];
        assert!(shows_paste(&before, &joined, AskId(9)));
    }

    /// Something that comes up between the paste and Enter stops Enter: a
    /// dialog is never answered by it.
    #[test]
    fn a_dialog_between_paste_and_enter_stops_enter() {
        for seen in [Seen::Blocked, Seen::Working, Seen::Errored, Seen::Dormant] {
            let mut b = PromptBook::default();
            b.send(new(4, 1, 500, None)).unwrap();
            b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
            b.tick(T0, |_| worker(Seen::Ready));
            let pasted = with_rows(worker(seen), &["> [Threshing Floor prompt 4, from x"]);
            let acts = b.tick(T0 + E, |_| pasted.clone());
            assert!(!acts.contains(&Act::Enter(AskId(4))), "{seen:?}");
            assert_eq!(stage(&b, 4).word(), "failed", "{seen:?}");
        }
        // A person's key after the paste stops it too.
        let mut b = PromptBook::default();
        b.send(new(4, 1, 500, None)).unwrap();
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        let mut w = with_rows(
            worker(Seen::Ready),
            &["> [Threshing Floor prompt 4, from x"],
        );
        w.person_key_ms = Some(T0 + 200);
        assert!(!b
            .tick(T0 + E, |_| w.clone())
            .contains(&Act::Enter(AskId(4))));
    }

    /// Words a failed prompt left at the worker's prompt do not hold the
    /// worker: the next prompt is pasted after them once the worker settles,
    /// and Enter sends both. Parker, 2026-10-27: "pasting the next prompt on
    /// top feels fine to me."
    #[test]
    fn a_paste_left_unsent_is_followed_by_the_next_prompt() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        let blocked = with_rows(worker(Seen::Blocked), &["> [Threshing Floor prompt 1, x"]);
        b.tick(T0 + ENTER_AFTER_MS + 200, |_| blocked.clone());
        let PromptStage::Failed { why } = stage(&b, 1) else {
            panic!("not failed");
        };
        assert!(why.contains("pasted after them"), "{why}");
        b.send(new(2, 2, 500, None)).unwrap();
        let t = T0 + 10_000;
        b.tick(t, |_| worker(Seen::Ready));
        assert!(!b
            .tick(t + SETTLE_MS - 1, |_| worker(Seen::Ready))
            .contains(&Act::Paste(AskId(2))));
        assert!(b
            .tick(t + SETTLE_MS, |_| worker(Seen::Ready))
            .contains(&Act::Paste(AskId(2))));
    }

    /// Enter is pressed once. Whatever the worker shows after, no second Enter
    /// — and the probes it gets meanwhile, never answered here, do not hold
    /// it open past the take-up limit.
    #[test]
    fn enter_is_pressed_once() {
        let mut b = PromptBook::default();
        b.send(new(5, 1, 500, None)).unwrap();
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        let pasted = with_rows(
            worker(Seen::Ready),
            &["> [Threshing Floor prompt 5, from x"],
        );
        let mut enters = 0;
        for t in (600..TAKE_UP_MS + 5_000).step_by(1_000) {
            enters += b
                .tick(T0 + t, |_| pasted.clone())
                .iter()
                .filter(|a| matches!(a, Act::Enter(_)))
                .count();
        }
        assert_eq!(enters, 1);
        let PromptStage::Failed { why } = stage(&b, 5) else {
            panic!("not failed");
        };
        assert!(why.contains("never seen working"), "{why}");
    }

    /// A turn the pane's own scan saw begin after Enter counts, even if no
    /// look caught it working; and a worker back at rest that was never seen
    /// working is finished by its transcript, or by nothing else.
    #[test]
    fn a_turn_between_looks_is_still_seen() {
        let entered = |b: &mut PromptBook| {
            b.send(new(1, 1, 500, None)).unwrap();
            b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
            b.tick(T0, |_| worker(Seen::Ready));
            b.tick(T0 + E, |_| {
                with_rows(worker(Seen::Ready), &["> [Threshing Floor prompt 1, f"])
            });
        };
        let mut b = PromptBook::default();
        entered(&mut b);
        let mut w = worker(Seen::Ready);
        w.turn_began_ms = Some(T0 + E + 100);
        // Taken, but a turn that began in the last SETTLE_MS is not over.
        assert_eq!(
            b.tick(T0 + E + 1_400, |_| w.clone()),
            vec![Act::Record(AskId(1))]
        );
        assert_eq!(
            stage(&b, 1),
            PromptStage::Working {
                worker: "coming to rest".into()
            }
        );
        assert!(b.tick(T0 + E + 2_100, |_| w.clone()).is_empty());
        assert_eq!(
            b.tick(T0 + E + 2_100 + SETTLE_MS, |_| w.clone()),
            vec![Act::ReadReply(AskId(1))]
        );
        // A turn that began before Enter is somebody else's.
        let mut b = PromptBook::default();
        entered(&mut b);
        w.turn_began_ms = Some(T0 - SETTLE_MS - 3_000);
        assert!(b.tick(T0 + E + 1_400, |_| w.clone()).is_empty());
        // The probe: after PROBE_AFTER_MS at rest, once per PROBE_AFTER_MS.
        let at = T0 + E + PROBE_AFTER_MS;
        assert_eq!(b.tick(at, |_| w.clone()), vec![Act::Probe(AskId(1))]);
        assert!(
            b.tick(at + 500, |_| w.clone()).is_empty(),
            "one probe at a time"
        );
        // Not found: nothing changes, and the next probe waits its turn.
        assert!(!b.replied(AskId(1), Err(NOTHING_AFTER.into()), at + 600));
        assert_eq!(stage(&b, 1), PromptStage::Delivered);
        assert!(b.tick(at + 1_000, |_| w.clone()).is_empty());
        assert_eq!(
            b.tick(at + PROBE_AFTER_MS, |_| w.clone()),
            vec![Act::Probe(AskId(1))]
        );
        // Found: finished, with the reply.
        assert!(b.replied(AskId(1), Ok("done".into()), at + PROBE_AFTER_MS + 100));
        assert_eq!(
            stage(&b, 1),
            PromptStage::Finished {
                reply: Some("done".into()),
                reply_unknown: None
            }
        );
    }

    /// A resting or asleep worker is woken, once a minute at most, and typed
    /// into when it is back at rest.
    #[test]
    fn a_dormant_worker_is_woken_then_typed() {
        let mut b = PromptBook::default();
        b.send(new(6, 1, 500, None)).unwrap();
        assert!(b
            .tick(T0, |_| worker(Seen::Dormant))
            .contains(&Act::Wake(AskId(6))));
        assert!(!b
            .tick(T0 + 1_000, |_| worker(Seen::Dormant))
            .contains(&Act::Wake(AskId(6))));
        assert!(b
            .tick(T0 + REWAKE_MS, |_| worker(Seen::Dormant))
            .contains(&Act::Wake(AskId(6))));
        b.tick(T0 + REWAKE_MS + 5_000, |_| worker(Seen::Ready));
        assert!(b
            .tick(T0 + REWAKE_MS + 5_000 + SETTLE_MS, |_| worker(Seen::Ready))
            .contains(&Act::Paste(AskId(6))));
    }

    /// Ten minutes without rest ends the prompt, naming what the worker was
    /// doing.
    #[test]
    fn waiting_ends_after_ten_minutes() {
        let mut b = PromptBook::default();
        b.send(new(8, 1, 500, None)).unwrap();
        b.tick(T0 + WAIT_FOR_REST_MS, |_| worker(Seen::Working));
        assert_eq!(stage(&b, 8).word(), "waiting");
        b.tick(T0 + WAIT_FOR_REST_MS + 1, |_| worker(Seen::Working));
        let PromptStage::Failed { why } = stage(&b, 8) else {
            panic!("not failed");
        };
        assert!(
            why.contains("ten minutes") && why.contains("working"),
            "{why}"
        );
    }

    /// A line erased, or the pane made read-only, stops a prompt not yet
    /// sent, and that includes the second between the paste and Enter: no
    /// Enter is pressed along a line that is gone. Once Enter is pressed the
    /// worker has the turn, and it runs to its end.
    ///
    /// Mutation-tested: dropping the recheck before Enter fails this.
    #[test]
    fn a_revoked_line_stops_only_what_is_not_typed() {
        let mut b = PromptBook::default();
        b.send(new(9, 1, 500, None)).unwrap();
        let mut w = worker(Seen::Working);
        w.allowed = Err(Refusal::NoPromptLine);
        b.tick(T0 + 10, |_| w.clone());
        assert_eq!(stage(&b, 9).word(), "failed");

        let mut b = PromptBook::default();
        b.send(new(9, 1, 500, None)).unwrap();
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        let mut w = with_rows(
            worker(Seen::Ready),
            &["> [Threshing Floor prompt 9, from x"],
        );
        w.allowed = Err(Refusal::NoPromptLine);
        assert!(!b
            .tick(T0 + E, |_| w.clone())
            .contains(&Act::Enter(AskId(9))));
        let PromptStage::Failed { why } = stage(&b, 9) else {
            panic!("not failed");
        };
        assert!(why.starts_with("pasted, not sent"), "{why}");

        // Erased after Enter: the turn is the worker's, and it finishes.
        let mut b = PromptBook::default();
        b.send(new(9, 1, 500, None)).unwrap();
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        let pasted = with_rows(
            worker(Seen::Ready),
            &["> [Threshing Floor prompt 9, from x"],
        );
        assert!(b
            .tick(T0 + E, |_| pasted.clone())
            .contains(&Act::Enter(AskId(9))));
        let mut w = worker(Seen::Working);
        w.allowed = Err(Refusal::NoPromptLine);
        b.tick(T0 + E + 1_000, |_| w.clone());
        assert!(stage(&b, 9).is_open(), "{:?}", stage(&b, 9));
    }

    /// The same key from the same sender names the first prompt; another
    /// sender's same key is its own.
    #[test]
    fn a_key_makes_a_retry_safe() {
        let mut b = PromptBook::default();
        assert!(matches!(
            b.send(new(1, 1, 500, Some("k"))),
            Ok(Taken::New(_))
        ));
        let again = b.send(new(2, 1, 500, Some("k"))).unwrap();
        assert!(matches!(again, Taken::Again(s) if s.prompt_id == AskId(1)));
        assert!(b.get(AskId(2)).is_none());
        // Ended, the key still names it.
        b.fail(AskId(1), "x", T0);
        assert!(matches!(
            b.send(new(3, 1, 500, Some("k"))),
            Ok(Taken::Again(_))
        ));
        assert!(matches!(
            b.send(new(4, 2, 501, Some("k"))),
            Ok(Taken::New(_))
        ));
    }

    /// The model check found that detail pruning turned an old key into new
    /// work. The receipt outlives both the hour and the 64-detail cap.
    #[test]
    fn a_pruned_key_returns_expired_and_a_new_key_starts_work() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, Some("job-a"))).unwrap();
        b.fail(AskId(1), "finished", T0 + 1);
        let mut other = new(6, 2, 501, Some("other-work"));
        other.now_ms = T0 + KEEP_ENDED_MS + 1;
        b.send(other).unwrap();
        b.tick(T0 + KEEP_ENDED_MS + 2, |_| worker(Seen::Ready));
        assert!(b.get(AskId(1)).is_none());

        let mut retry = new(2, 1, 999, Some("job-a"));
        retry.now_ms = T0 + KEEP_ENDED_MS + 3;
        let Taken::Again(status) = b.send(retry).unwrap() else {
            panic!("the old key became new work");
        };
        assert_eq!(status.prompt_id, AskId(1));
        assert_eq!(status.pid, 500, "the receipt names the original worker");
        assert_eq!(status.stage, PromptStage::Expired);
        assert!(b.get(AskId(2)).is_none());
        assert_eq!(
            b.status_of_sender(AskId(1), 1, T0 + KEEP_ENDED_MS + 3)
                .unwrap()
                .stage,
            PromptStage::Expired
        );
        assert!(b.status_of_sender(AskId(1), 2, T0).is_none());

        assert!(matches!(
            b.send(new(3, 1, 500, Some("job-b"))),
            Ok(Taken::New(_))
        ));
        assert!(matches!(
            b.send(new(4, 2, 500, Some("job-a"))),
            Ok(Taken::New(_))
        ));
    }

    /// Replay the model's exact bug path through paste, Enter, work, reply,
    /// another open prompt, and the retention clock. The pre-fix code returned
    /// New for the last call.
    #[test]
    fn statechart_replay_a_late_retry_cannot_type_a_second_turn() {
        let mut book = PromptBook::default();
        assert!(matches!(
            book.send(new(1, 1, 500, Some("job-a"))),
            Ok(Taken::New(_))
        ));
        book.tick(T0 + 10, |_| worker(Seen::Ready));
        let pasted_at = T0 + 10 + SETTLE_MS;
        assert!(book
            .tick(pasted_at, |_| worker(Seen::Ready))
            .contains(&Act::Paste(AskId(1))));
        assert!(book
            .tick(pasted_at + E, |_| {
                with_rows(
                    worker(Seen::Ready),
                    &["> [Threshing Floor prompt 1, from planner"],
                )
            })
            .contains(&Act::Enter(AskId(1))));
        book.tick(pasted_at + E + 1_000, |_| worker(Seen::Working));
        let ready_at = pasted_at + E + 10_000;
        book.tick(ready_at, |_| worker(Seen::Ready));
        assert!(book
            .tick(ready_at + SETTLE_MS, |_| worker(Seen::Ready))
            .contains(&Act::ReadReply(AskId(1))));
        let finished_at = ready_at + SETTLE_MS;
        assert!(book.replied(AskId(1), Ok("done".into()), finished_at));

        let mut other = new(2, 2, 501, Some("job-b"));
        other.now_ms = finished_at + KEEP_ENDED_MS + 1;
        assert!(matches!(book.send(other), Ok(Taken::New(_))));
        book.tick(finished_at + KEEP_ENDED_MS + 2, |_| worker(Seen::Working));
        assert!(book.get(AskId(1)).is_none());

        let mut retry = new(3, 1, 500, Some("job-a"));
        retry.now_ms = finished_at + KEEP_ENDED_MS + 3;
        assert!(matches!(
            book.send(retry),
            Ok(Taken::Again(PromptStatus {
                prompt_id: AskId(1),
                stage: PromptStage::Expired,
                ..
            }))
        ));
        assert!(book.get(AskId(3)).is_none());
    }

    fn key_test_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "td-prompt-keys-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ))
    }

    #[test]
    fn a_receipt_survives_reopen_without_keeping_the_key_or_brief() {
        let root = key_test_path("reopen");
        let path = root.join("nested").join("prompt-keys.jsonl");
        let mut before = PromptBook::default();
        assert!(matches!(
            before.send_durable(new(7, 1, 500, Some("private-job-a")), &path),
            Ok(Taken::New(_))
        ));
        let stored = std::fs::read_to_string(&path).unwrap();
        assert!(!stored.contains("private-job-a"));
        assert!(!stored.contains("do the thing"));
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(
                &std::fs::metadata(&path).unwrap().permissions()
            ) & 0o777,
            0o600
        );
        let mut after = PromptBook::restore(&path).unwrap();
        assert_eq!(after.latest_receipt_id(), 7);
        assert!(matches!(
            after.send(new(8, 1, 500, Some("private-job-a"))),
            Ok(Taken::Again(PromptStatus {
                stage: PromptStage::Expired,
                prompt_id: AskId(7),
                ..
            }))
        ));
        assert!(after.get(AskId(8)).is_none());
        assert!(matches!(
            after.send_durable(new(9, 1, 500, Some("new-work")), &path),
            Ok(Taken::New(_))
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unwritable_or_corrupt_key_store_never_admits_keyed_work() {
        let path = key_test_path("unwritable");
        std::fs::create_dir(&path).unwrap();
        let mut book = PromptBook::default();
        assert_eq!(
            book.send_durable(new(1, 1, 500, Some("job-a")), &path),
            Err(Refusal::PromptKeyStoreUnavailable)
        );
        assert!(book.get(AskId(1)).is_none());
        assert!(book.status_for_key(1, "job-a", T0).is_none());
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(
            book.send_durable(new(2, 1, 500, Some("new-job")), &path),
            Err(Refusal::PromptKeyStoreUnavailable),
            "a failed write must not be retried against uncertain storage"
        );

        std::fs::write(&path, b"{torn receipt\n").unwrap();
        assert!(PromptBook::restore(&path).is_err());
        let mut unavailable = PromptBook::unavailable();
        assert_eq!(
            unavailable.send(new(2, 1, 500, Some("job-a"))),
            Err(Refusal::PromptKeyStoreUnavailable)
        );
        assert!(matches!(
            unavailable.send(new(3, 1, 500, None)),
            Ok(Taken::New(_))
        ));
        std::fs::remove_file(path).unwrap();
    }

    /// One in flight from a sender to a worker; another worker is fine.
    #[test]
    fn one_prompt_in_flight_per_sender_and_worker() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        assert_eq!(b.send(new(2, 1, 500, None)), Err(Refusal::PromptBusy));
        assert!(b.send(new(3, 1, 501, None)).is_ok());
        b.fail(AskId(1), "x", T0);
        assert!(b.send(new(4, 1, 500, None)).is_ok());
    }

    /// A steer reaches a worker in the middle of a turn: pasted on the first
    /// look at a working worker, entered once the paste shows, and finished
    /// with its reply when the worker comes to rest (#1515).
    #[test]
    fn a_steer_is_typed_into_a_working_worker() {
        let mut b = PromptBook::default();
        b.send(steer(7, 1, 500)).unwrap();
        let acts = b.tick(T0 + 10, |_| worker(Seen::Working));
        assert_eq!(acts, vec![Act::Paste(AskId(7)), Act::Record(AskId(7))]);
        // Still working when the paste shows: that is not a reason to hold Enter.
        let pasted = with_rows(
            worker(Seen::Working),
            &["> [Threshing Floor prompt 7, from planner"],
        );
        let acts = b.tick(T0 + 10 + E, |_| pasted.clone());
        assert_eq!(acts, vec![Act::Enter(AskId(7)), Act::Record(AskId(7))]);
        b.tick(T0 + 10 + E + 1_000, |_| worker(Seen::Working));
        assert!(matches!(stage(&b, 7), PromptStage::Working { .. }));
        let t = T0 + 10 + E + 2_000;
        assert_eq!(b.tick(t, |_| worker(Seen::Ready)), vec![]);
        assert_eq!(
            b.tick(t + SETTLE_MS, |_| worker(Seen::Ready)),
            vec![Act::ReadReply(AskId(7))]
        );
    }

    /// Steering bends when a prompt may be typed, and nothing else: a person
    /// typing, a picker, a prompt without bracketed paste, a worker unsure,
    /// a dialog, an error or a screen nobody can read each hold it back.
    #[test]
    #[allow(clippy::type_complexity)]
    fn a_steer_is_never_typed_over_a_person_or_a_dialog() {
        let cases: [(&str, Seen, fn(&mut Worker)); 7] = [
            ("person typing", Seen::Working, |w| {
                w.person_key_ms = Some(T0 + 5)
            }),
            ("picker", Seen::Working, |w| w.picker = true),
            ("no bracketed paste", Seen::Working, |w| {
                w.takes_paste = false
            }),
            ("unsure", Seen::Working, |w| w.unsure = Some("not sure")),
            ("dialog", Seen::Blocked, |_| {}),
            ("error", Seen::Errored, |_| {}),
            ("unreadable", Seen::Unreadable, |_| {}),
        ];
        for (name, seen, change) in cases {
            let mut b = PromptBook::default();
            b.send(steer(1, 1, 500)).unwrap();
            let mut w = worker(seen);
            change(&mut w);
            for t in [T0 + 10, T0 + 10 + SETTLE_MS] {
                let acts = b.tick(t, |_| w.clone());
                assert!(!acts.contains(&Act::Paste(AskId(1))), "{name}: {acts:?}");
            }
            assert!(
                matches!(stage(&b, 1), PromptStage::Waiting { .. }),
                "{name}"
            );
        }
    }

    /// A worker read off a real screen by the real parsers, the way the
    /// window reads one, so a screen that fools a parser fools the test too.
    fn on_screen(rows: &[&str]) -> Worker {
        let rows: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        let state = crate::hud::parse_status_line(&rows).state;
        let seen = Seen::of_screen(state, &rows);
        Worker {
            running: crate::hud::turn_is_running(&rows),
            rows,
            ..worker(seen)
        }
    }

    const RULE: &str = "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}";
    /// A subagent that finished: its row stays on screen (pull request 1643).
    const DONE_ROW: &str = "  \u{23bf}  Done (15 tool uses \u{b7} 72.1k tokens \u{b7} 1m 20s)";
    const SPINNER: &str = "\u{2722} Skedaddling\u{2026} (running PostToolUse hooks\u{2026} 2/3 \u{b7} 1m 40s \u{b7} \u{2193} 8.6k tokens)";
    const WORKING_FOOTER: &str =
        "  \u{23f5}\u{23f5} auto mode on \u{b7} 1 shell \u{b7} esc to interrupt \u{b7} \u{2190} 8 agents \u{b7} \u{2193} to manage";
    const REST_FOOTER: &str =
        "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle) \u{b7} \u{2190} 8 agents";
    const CODEX_WORKING: &str = "\u{2022} Working (1h 34m 57s \u{2022} esc to interrupt)";
    const CODEX_FOOTER: &str = "  GPT-6.2-Astra high \u{b7} ~/Work/terminal-delight";

    /// Every question to the person the screen readers know, as drawn.
    fn dialogs() -> Vec<(&'static str, Vec<&'static str>)> {
        vec![
            (
                "permission",
                vec![
                    RULE,
                    " Bash command",
                    "   git push origin main",
                    " Do you want to proceed?",
                    " \u{276f} 1. Yes",
                    "   2. No",
                ],
            ),
            (
                "edit, boxed",
                vec![
                    "\u{2502} Do you want to make this edit to pane.rs?        \u{2502}",
                    "\u{2502}   1. Yes                                          \u{2502}",
                    "\u{2502} \u{276f} 2. No                                           \u{2502}",
                ],
            ),
            (
                "folder trust",
                vec![
                    RULE,
                    " Quick safety check: Is this a project you created or one you trust?",
                    " \u{276f} No, exit",
                    "   Yes, I trust this folder",
                    " Enter to confirm \u{b7} Esc to cancel",
                ],
            ),
            (
                "older folder trust",
                vec!["  Do you trust the files in this folder?"],
            ),
            (
                "plan",
                vec![
                    " Would you like to proceed?",
                    "   1. Yes, and auto-accept edits",
                    " \u{276f} 2. Yes, and manually approve edits",
                ],
            ),
            (
                "question picker",
                vec![
                    "\u{25a1} The Ring",
                    "What do you actually do?",
                    "  1. Cast it into the fire",
                    "\u{276f} 2. Claim it",
                    "Enter to select \u{b7} \u{2191}/\u{2193} to navigate \u{b7} Esc to cancel",
                ],
            ),
            // A rule, a `\u{276f}` row and a rule: the shape of the input box.
            (
                "cursor between two rules",
                vec![
                    "  1. Cast it into the fire",
                    RULE,
                    "\u{276f} 6. Chat about this",
                    RULE,
                ],
            ),
            (
                "review step",
                vec![
                    "Review your answers",
                    "Ready to submit your answers?",
                    "  ) 1. Submit answers",
                    "    2. Cancel",
                ],
            ),
            (
                "dial confirmation, no footer",
                vec![
                    "Change effort level?",
                    "  1. Yes, switch to xhigh",
                    "\u{276f} 2. No, go back",
                ],
            ),
            ("yes or no", vec!["Overwrite the file? (y/n)"]),
            ("continue", vec!["Press Enter to continue"]),
            ("approve", vec!["Approve this command to go on"]),
            ("waiting", vec!["Waiting for your answer"]),
            (
                "Codex approval",
                vec![
                    "  Would you like to run the following command?",
                    "  $ git push origin main",
                    "\u{203a} 1. Yes, proceed (y)",
                    "  2. No, and tell Codex what to do differently (esc)",
                    "  Press enter to confirm or esc to cancel",
                ],
            ),
            (
                "Codex approval, cursor moved",
                vec!["  1. Yes, proceed (y)", "\u{203a} 2. No"],
            ),
        ]
    }

    /// The merger's screen on pull request 1643, row for row: a permission
    /// prompt under a finished subagent's token count, read by the real parser.
    /// The old row made it read as working, and the steer was pasted into it.
    #[test]
    fn a_steer_is_not_pasted_into_a_dialog_under_an_old_token_count() {
        let rows: Vec<String> = [
            "\u{23bf}  Done (15 tool uses \u{b7} 72.1k tokens \u{b7} 1m 20s)",
            "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}",
            " Bash command",
            "   git push origin main",
            " Do you want to proceed?",
            " \u{276f} 1. Yes",
            "   2. No",
        ]
        .iter()
        .map(|r| r.to_string())
        .collect();
        let seen = match crate::hud::parse_status_line(&rows).state {
            crate::hud::AgentState::Working => Seen::Working,
            crate::hud::AgentState::Blocked => Seen::Blocked,
            other => panic!("{other:?}"),
        };
        let mut b = PromptBook::default();
        b.send(steer(1, 1, 500)).unwrap();
        let shown: Vec<&str> = rows.iter().map(|s| s.as_str()).collect();
        let acts = b.tick(T0 + 10, |_| with_rows(worker(seen), &shown));
        assert!(
            !acts.contains(&Act::Paste(AskId(1))),
            "pasted into a permission prompt read as {seen:?}: {acts:?}"
        );
    }

    /// Every dialog the readers know, under every old row that has passed for a
    /// running turn or for rest, a whole old input box among them. No prompt is
    /// pasted, a steer or an ordinary one, however long the dialog stays.
    #[test]
    fn nothing_is_typed_into_any_dialog_whatever_old_rows_are_above_it() {
        let old: [(&str, Vec<&str>); 9] = [
            ("nothing", vec![]),
            ("finished subagent", vec![DONE_ROW]),
            ("spinner", vec![SPINNER]),
            (
                "quoted status",
                vec!["\u{23fa} The old needle was (12s \u{b7} 3k tokens \u{b7} esc to interrupt)."],
            ),
            ("Codex working row", vec![CODEX_WORKING]),
            (
                "working input box",
                vec![SPINNER, RULE, "\u{276f} ", RULE, WORKING_FOOTER],
            ),
            (
                "resting input box",
                vec![RULE, "\u{276f} ", RULE, REST_FOOTER],
            ),
            ("rest marker", vec!["? for shortcuts"]),
            (
                "Codex composer",
                vec![
                    CODEX_WORKING,
                    "\u{203a} Ask Codex to do anything",
                    CODEX_FOOTER,
                ],
            ),
        ];
        for (above, old) in &old {
            for (dialog, rows) in dialogs() {
                let screen: Vec<&str> = old.iter().copied().chain(rows).collect();
                let w = on_screen(&screen);
                let case = format!("{dialog} under {above}");
                assert_eq!(w.seen, Seen::Blocked, "{case}");
                assert!(!w.running, "{case}");
                for prompt in [steer(1, 1, 500), new(1, 1, 500, None)] {
                    let mut b = PromptBook::default();
                    b.send(prompt).unwrap();
                    for t in [10, 10 + SETTLE_MS, 10 + 3 * SETTLE_MS] {
                        let acts = b.tick(T0 + t, |_| w.clone());
                        assert!(!acts.contains(&Act::Paste(AskId(1))), "{case}: {acts:?}");
                    }
                    assert_eq!(
                        stage(&b, 1),
                        PromptStage::Waiting {
                            worker: "showing a question for its person".into()
                        },
                        "{case}"
                    );
                }
            }
        }
    }

    /// Screens with no dialog where an old row or a quoted one reads like a turn.
    /// A steer is never typed on that. What happens instead is the screen's own
    /// answer: it waits where the turn is unproven or the screen can't be read,
    /// and an agent that is plainly at rest takes it like any prompt.
    #[test]
    fn a_steer_waits_while_the_screen_does_not_prove_a_running_turn() {
        let resting_box = [RULE, "\u{276f} ", RULE, REST_FOOTER];
        let with_box = |above: &[&'static str]| -> Vec<&'static str> {
            above.iter().copied().chain(resting_box).collect()
        };
        let codex = |above: &[&'static str]| -> Vec<&'static str> {
            let composer = ["\u{203a} Ask Codex to do anything", CODEX_FOOTER];
            above.iter().copied().chain(composer).collect()
        };
        let waits = [
            ("no input box", vec![SPINNER], Seen::Working),
            (
                "only a footer's words",
                vec!["esc to interrupt"],
                Seen::Working,
            ),
            (
                "a newer message under the spinner",
                with_box(&[SPINNER, "", "\u{23fa} That is finished."]),
                Seen::Unreadable,
            ),
            (
                "Codex, a newer row under the working one",
                codex(&[CODEX_WORKING, "\u{2022} Ran cargo test --locked"]),
                Seen::Unreadable,
            ),
        ];
        for (name, screen, seen) in waits {
            let w = on_screen(&screen);
            assert_eq!((w.seen, w.running), (seen, false), "{name}");
            let mut b = PromptBook::default();
            b.send(steer(1, 1, 500)).unwrap();
            for t in [10, 10 + SETTLE_MS] {
                let acts = b.tick(T0 + t, |_| w.clone());
                assert!(!acts.contains(&Act::Paste(AskId(1))), "{name}: {acts:?}");
            }
            let PromptStage::Waiting { worker } = stage(&b, 1) else {
                panic!("{name}: {:?}", stage(&b, 1));
            };
            if seen == Seen::Working {
                assert!(worker.contains("does not show"), "{name}: {worker}");
            }
        }
        // A status line in a reply or a tool's output, and a finished
        // subagent's row, are not a turn: these agents are at their prompt, so
        // nothing waits for the row to scroll away.
        for (name, screen) in [
            (
                "quoted in prose",
                with_box(&["\u{23fa} It printed (12s \u{b7} 3k tokens \u{b7} esc to interrupt)."]),
            ),
            (
                "quoted in a tool result",
                with_box(&[
                    "  \u{23bf}  \u{273b} Forming\u{2026} (6m 34s \u{b7} \u{2193} 50.0k tokens)",
                ]),
            ),
            (
                "Codex, quoted in prose",
                codex(&["\u{2022} The row ends in esc to interrupt)."]),
            ),
            ("a finished subagent", with_box(&[DONE_ROW])),
        ] {
            let w = on_screen(&screen);
            assert_eq!((w.seen, w.running), (Seen::Ready, false), "{name}");
        }
    }

    /// The screens a steer IS for: pasted at once, and entered once the words
    /// show. The first is a live pane's own rows, 2026-12-21.
    #[test]
    fn a_steer_is_typed_on_a_screen_that_shows_a_running_turn() {
        let shown = "[Threshing Floor prompt 1, from x]";
        let claude = format!("\u{276f} {shown}");
        let codex = format!("\u{203a} {shown}");
        let narrow = "  \u{23f5}\u{23f5} auto mode on (shift+tab to  \u{b7}";
        let cases = [
            (
                "Claude Code",
                vec![SPINNER, "", "", RULE, "\u{276f}", RULE, "", WORKING_FOOTER],
                4,
                claude.as_str(),
            ),
            (
                "Claude Code, spinner scrolled off",
                vec![
                    DONE_ROW,
                    "\u{23fa} Do you want to know why?",
                    RULE,
                    "\u{276f}",
                    RULE,
                    WORKING_FOOTER,
                ],
                3,
                claude.as_str(),
            ),
            (
                "Claude Code, narrow, with its to-do list",
                vec![
                    "\u{273d} Bootstrapping\u{2026} (30s \u{b7} thinking)",
                    "  \u{23bf}  \u{25fb} Read the diff",
                    RULE,
                    "\u{276f}",
                    RULE,
                    narrow,
                ],
                3,
                claude.as_str(),
            ),
            (
                "Codex",
                vec![
                    CODEX_WORKING,
                    "",
                    "\u{203a} Ask Codex to do anything",
                    CODEX_FOOTER,
                ],
                2,
                codex.as_str(),
            ),
            (
                "Codex, narrow",
                vec![
                    "\u{2022} Working (3m 2s \u{2022} esc to inte",
                    "\u{203a} Ask Codex to do any",
                    "  GPT-6.2-Astra high \u{b7} ~/Work/",
                ],
                1,
                codex.as_str(),
            ),
        ];
        for (name, screen, input, typed) in cases {
            let w = on_screen(&screen);
            assert_eq!((w.seen, w.running), (Seen::Working, true), "{name}");
            let mut b = PromptBook::default();
            b.send(steer(1, 1, 500)).unwrap();
            let acts = b.tick(T0 + 10, |_| w.clone());
            assert!(acts.contains(&Act::Paste(AskId(1))), "{name}: {acts:?}");
            let mut after = screen.clone();
            after[input] = typed;
            let acts = b.tick(T0 + 10 + ENTER_AFTER_MS, |_| on_screen(&after));
            assert!(acts.contains(&Act::Enter(AskId(1))), "{name}: {acts:?}");
        }
    }

    /// The second between the paste and Enter: a dialog that comes up in it
    /// ends the steer unsent, and a screen that stops proving the turn is
    /// waited for, then given up on. Enter is pressed in neither.
    #[test]
    fn a_steer_is_not_entered_once_the_screen_stops_showing_its_turn() {
        let running = [SPINNER, RULE, "\u{276f}", RULE, WORKING_FOOTER];
        let words = "\u{276f} [Threshing Floor prompt 1, from x]";
        let pasted = || {
            let mut b = PromptBook::default();
            b.send(steer(1, 1, 500)).unwrap();
            let acts = b.tick(T0, |_| on_screen(&running));
            assert!(acts.contains(&Act::Paste(AskId(1))), "{acts:?}");
            b
        };
        for (dialog, rows) in dialogs() {
            let mut b = pasted();
            // The words showing is not enough: a question can have a text field.
            let screen: Vec<&str> = [SPINNER, words].into_iter().chain(rows).collect();
            let acts = b.tick(T0 + ENTER_AFTER_MS, |_| on_screen(&screen));
            assert!(!acts.contains(&Act::Enter(AskId(1))), "{dialog}: {acts:?}");
            assert!(
                matches!(stage(&b, 1), PromptStage::Failed { .. }),
                "{dialog}: {:?}",
                stage(&b, 1)
            );
        }
        for unclear in [vec![SPINNER, words], vec!["something else", words]] {
            let mut b = pasted();
            let acts = b.tick(T0 + ENTER_AFTER_MS, |_| on_screen(&unclear));
            assert_eq!((acts, stage(&b, 1)), (vec![], PromptStage::Typing));
            // Clear again, and it goes in.
            let mut again = b.get(AskId(1)).unwrap().clone();
            let mut acts = vec![];
            let clear = on_screen(&[SPINNER, RULE, words, RULE, WORKING_FOOTER]);
            step(
                &mut again,
                &clear,
                T0 + ENTER_AFTER_MS + 100,
                &mut acts,
                false,
            );
            assert_eq!(acts, vec![Act::Enter(AskId(1))]);
            // Never clear, and it is given up on.
            let acts = b.tick(T0 + SHOW_PASTE_MS, |_| on_screen(&unclear));
            assert!(!acts.contains(&Act::Enter(AskId(1))), "{acts:?}");
            let PromptStage::Failed { why } = stage(&b, 1) else {
                panic!("{:?}", stage(&b, 1));
            };
            assert!(why.contains("no longer shows a running turn"), "{why}");
        }
    }

    /// A plain prompt still waits for the turn to end, beside a steer that
    /// does not.
    #[test]
    fn only_a_steer_is_typed_into_a_running_turn() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.send(steer(2, 1, 501)).unwrap();
        let acts = b.tick(T0 + 10, |_| worker(Seen::Working));
        assert_eq!(acts, vec![Act::Paste(AskId(2)), Act::Record(AskId(2))]);
        assert!(matches!(stage(&b, 1), PromptStage::Waiting { .. }));
    }

    /// The turn a coordinator steers is usually its own open prompt, so a
    /// steer is taken beside it. A second steer waits until the first is
    /// typed; a plain prompt is still one at a time.
    #[test]
    fn a_steer_is_taken_beside_the_senders_open_prompt() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        assert!(b.send(steer(2, 1, 500)).is_ok());
        assert_eq!(b.send(steer(3, 1, 500)), Err(Refusal::PromptBusy));
        assert_eq!(b.send(new(4, 1, 500, None)), Err(Refusal::PromptBusy));
        // Another sender's steer is its own.
        assert!(b.send(steer(5, 2, 500)).is_ok());
        // Once the first steer is typed, the next may follow it.
        b.tick(T0 + 10, |_| worker(Seen::Working));
        assert_eq!(stage(&b, 2), PromptStage::Typing);
        assert!(b.send(steer(6, 1, 500)).is_ok());
    }

    /// A steer does not wait behind the worker's queue, but two pastes never
    /// share its prompt: while one sits pasted and not yet entered, no other
    /// prompt to that worker is typed, the head of the queue included.
    #[test]
    fn a_steer_overtakes_the_queue_but_never_shares_the_keyboard() {
        let mut b = PromptBook::default();
        // The turn being steered, then another sender's prompt queued behind it.
        b.send(new(1, 1, 500, None)).unwrap();
        b.send(new(2, 2, 500, None)).unwrap();
        b.send(steer(3, 1, 500)).unwrap();
        b.send(steer(4, 3, 500)).unwrap();
        let mut looked = Vec::new();
        let acts = b.tick(T0 + 10, |s| {
            looked.push(s.id);
            worker(Seen::Working)
        });
        // The head, then the first steer only.
        assert_eq!(looked, vec![AskId(1), AskId(3)]);
        assert_eq!(acts, vec![Act::Paste(AskId(3)), Act::Record(AskId(3))]);
        // The turn ends while the steer is pasted: the head, not yet typed, is
        // not even looked at, so it cannot paste on top of it; nor is the
        // second steer.
        let mut looked = Vec::new();
        b.tick(T0 + 10 + 500, |s| {
            looked.push(s.id);
            worker(Seen::Ready)
        });
        assert_eq!(looked, vec![AskId(3)]);

        // The other way round, in one look: the head pastes at rest, and the
        // steer behind it waits its turn at the keyboard.
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.send(steer(2, 2, 500)).unwrap();
        assert_eq!(b.tick(T0 + 10, |_| worker(Seen::Ready)), vec![]);
        let acts = b.tick(T0 + 10 + SETTLE_MS, |_| worker(Seen::Ready));
        assert_eq!(acts, vec![Act::Paste(AskId(1)), Act::Record(AskId(1))]);
        assert!(matches!(stage(&b, 2), PromptStage::Waiting { .. }));
    }

    /// A steer already entered is followed to its end, and does not hold the
    /// next steer back: that one is typed into the same running turn.
    /// (Cross-provider review, 2026-12-21: it starved and failed at ten
    /// minutes.)
    #[test]
    fn a_typed_steer_does_not_hold_the_next_one_back() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.send(steer(2, 1, 500)).unwrap();
        b.tick(T0 + 10, |_| worker(Seen::Working));
        let pasted = with_rows(
            worker(Seen::Working),
            &["> [Threshing Floor prompt 2, from planner"],
        );
        b.tick(T0 + 10 + E, |_| pasted.clone());
        assert_eq!(stage(&b, 2), PromptStage::Delivered);
        b.send(steer(3, 1, 500)).unwrap();
        let mut looked = Vec::new();
        let acts = b.tick(T0 + 10 + E + 1_000, |s| {
            looked.push(s.id);
            worker(Seen::Working)
        });
        assert_eq!(looked, vec![AskId(1), AskId(2), AskId(3)]);
        assert!(acts.contains(&Act::Paste(AskId(3))), "{acts:?}");
    }

    /// A steer behind the head is for the running turn only. When the worker
    /// rests, it waits its place: it does not start a turn while the head's
    /// reply is being read (that turn's answer would be read as the head's),
    /// and an asleep worker is woken once, by the head.
    #[test]
    fn a_steer_behind_the_queue_waits_while_the_worker_rests() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.tick(T0 + 10, |_| worker(Seen::Ready));
        b.tick(T0 + 10 + SETTLE_MS, |_| worker(Seen::Ready));
        let pasted = with_rows(
            worker(Seen::Ready),
            &["> [Threshing Floor prompt 1, from planner"],
        );
        let t = T0 + 10 + SETTLE_MS + E;
        b.tick(t, |_| pasted.clone());
        b.tick(t + 1_000, |_| worker(Seen::Working));
        b.send(steer(2, 2, 500)).unwrap();
        // The turn ends; the steer arrived too late for it.
        b.tick(t + 2_000, |_| worker(Seen::Ready));
        let acts = b.tick(t + 2_000 + SETTLE_MS, |_| worker(Seen::Ready));
        assert_eq!(acts, vec![Act::ReadReply(AskId(1))]);
        assert!(matches!(stage(&b, 2), PromptStage::Waiting { .. }));
        // Once the head has its reply, the steer is the head and goes in at rest.
        b.replied(AskId(1), Ok("done".into()), t + 2_000 + SETTLE_MS + 100);
        let mut acts = b.tick(t + 3_000 + SETTLE_MS, |_| worker(Seen::Ready));
        acts.extend(b.tick(t + 3_000 + 2 * SETTLE_MS, |_| worker(Seen::Ready)));
        assert!(acts.contains(&Act::Paste(AskId(2))), "{acts:?}");

        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.send(steer(2, 2, 500)).unwrap();
        let acts = b.tick(T0 + 10, |_| worker(Seen::Dormant));
        let wakes: Vec<_> = acts.iter().filter(|a| matches!(a, Act::Wake(_))).collect();
        assert_eq!(wakes, vec![&Act::Wake(AskId(1))]);
    }

    /// Claude Code writes words entered mid-turn as a `queued_command`
    /// attachment, not a user turn. That is where a steer's number is found,
    /// so its reply can be handed back.
    #[test]
    fn a_steers_reply_is_found_after_its_queued_command() {
        let jsonl = [
            r#"{"type":"user","message":{"content":"[Threshing Floor prompt 1, from planner] build it"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"starting"}]}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"[Threshing Floor prompt 2, from planner] stop and do X"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"did X"}]}}"#,
        ]
        .join("\n");
        assert_eq!(last_reply(&jsonl, AskId(2)), Ok("did X".to_string()));
        let other = r#"{"type":"attachment","attachment":{"type":"file","prompt":"[Threshing Floor prompt 2, from planner]"}}"#;
        assert!(last_reply(other, AskId(2)).is_err());
    }

    /// Two senders to one worker go in send order: the second is not looked
    /// at, so not typed, until the first has ended.
    #[test]
    fn a_worker_takes_its_prompts_one_at_a_time() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.send(new(2, 2, 500, None)).unwrap();
        let mut looked = Vec::new();
        let acts = b.tick(T0, |s| {
            looked.push(s.id);
            worker(Seen::Ready)
        });
        assert_eq!(looked, vec![AskId(1)]);
        assert!(!acts.contains(&Act::Paste(AskId(2))));
        b.fail(AskId(1), "x", T0);
        assert!(!b
            .tick(T0 + 10, |_| worker(Seen::Ready))
            .contains(&Act::Paste(AskId(2))));
        assert!(b
            .tick(T0 + 10 + SETTLE_MS, |_| worker(Seen::Ready))
            .contains(&Act::Paste(AskId(2))));
    }

    /// A worker that leaves while working ends the prompt; one that comes to
    /// rest after working has its reply read, never twice.
    #[test]
    fn gone_or_dormant_while_working_fails() {
        let typed = |b: &mut PromptBook| {
            b.send(new(1, 1, 500, None)).unwrap();
            b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
            b.tick(T0, |_| worker(Seen::Ready));
            b.tick(T0 + E, |_| {
                with_rows(worker(Seen::Ready), &["> [Threshing Floor prompt 1, f"])
            });
            b.tick(T0 + E + 1_000, |_| worker(Seen::Working));
        };
        let mut b = PromptBook::default();
        typed(&mut b);
        b.tick(T0 + E + 1_400, |_| worker(Seen::Gone));
        assert_eq!(stage(&b, 1).word(), "failed");
        let mut b = PromptBook::default();
        typed(&mut b);
        b.tick(T0 + E + 1_400, |_| worker(Seen::Dormant));
        assert_eq!(stage(&b, 1).word(), "failed");
        let mut b = PromptBook::default();
        typed(&mut b);
        assert_eq!(b.tick(T0 + E + 1_400, |_| worker(Seen::Ready)), vec![]);
        assert_eq!(
            b.tick(T0 + E + 1_400 + SETTLE_MS, |_| worker(Seen::Ready)),
            vec![Act::ReadReply(AskId(1))]
        );
        assert_eq!(
            b.tick(T0 + E + 1_400 + SETTLE_MS + 500, |_| worker(Seen::Ready)),
            vec![]
        );
        assert!(b.replied(
            AskId(1),
            Err("not proven".into()),
            T0 + E + 1_400 + SETTLE_MS + 600
        ));
        assert!(!b.replied(
            AskId(1),
            Ok("late".into()),
            T0 + E + 1_400 + SETTLE_MS + 700
        ));
    }

    /// An error that clears is weather; one that stays a minute ends it.
    #[test]
    fn an_error_that_stays_ends_the_prompt() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        b.tick(T0 + E, |_| {
            with_rows(worker(Seen::Ready), &["> [Threshing Floor prompt 1, f"])
        });
        b.tick(T0 + E + 400, |_| worker(Seen::Errored));
        b.tick(T0 + 30_000, |_| worker(Seen::Working));
        b.tick(T0 + 40_000, |_| worker(Seen::Errored));
        b.tick(T0 + 40_000 + ERROR_ENDS_MS - 1, |_| worker(Seen::Errored));
        assert!(stage(&b, 1).is_open());
        b.tick(T0 + 40_000 + ERROR_ENDS_MS, |_| worker(Seen::Errored));
        assert_eq!(stage(&b, 1).word(), "failed");
    }

    /// Issue #1465: a worker that took the prompt and then reads as nothing
    /// for fifteen minutes ends it, freeing the line; one readable look in the
    /// run starts the clock again. Mutation: removing the bound leaves the
    /// prompt open for good.
    #[test]
    fn a_worker_unreadable_for_fifteen_minutes_ends_the_prompt() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        b.tick(T0 + E, |_| {
            with_rows(worker(Seen::Ready), &["> [Threshing Floor prompt 1, f"])
        });
        b.tick(T0 + E + 400, |_| worker(Seen::Working));
        b.tick(T0 + 60_000, |_| worker(Seen::Unreadable));
        b.tick(T0 + 120_000, |_| worker(Seen::Working));
        b.tick(T0 + 180_000, |_| worker(Seen::Unreadable));
        b.tick(T0 + 180_000 + UNREADABLE_ENDS_MS - 1, |_| {
            worker(Seen::Unreadable)
        });
        assert!(stage(&b, 1).is_open(), "a working look restarted the clock");
        b.tick(T0 + 180_000 + UNREADABLE_ENDS_MS, |_| {
            worker(Seen::Unreadable)
        });
        assert_eq!(stage(&b, 1).word(), "failed");
    }

    /// The fifteen-minute ending frees the line while the worker may still be
    /// in the first prompt's turn: its screen is unreadable, not at rest. The
    /// next prompt to that worker is still typed only on a settled Ready look,
    /// never on the Working or Unreadable looks that follow the ending.
    /// verify/flows/PromptAcross.tla models the same ending. Its ten-minute wait
    /// stands still while the first prompt's turn runs (#1576), an unreadable
    /// one included, so the window's steady looks are played here: one jump of
    /// fifteen minutes would spend it. Mutation: a waiting prompt that types on
    /// `Seen::Unreadable` fails it at the first Unreadable look after the ending.
    #[test]
    fn after_an_unreadable_prompt_ends_the_next_still_waits_for_rest() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        // From another sender: one sender cannot queue a second prompt to a
        // worker (`Refusal::PromptBusy`), so a queue is two senders.
        assert!(matches!(b.send(new(2, 2, 500, None)), Ok(Taken::New(_))));
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        b.tick(T0 + E, |_| {
            with_rows(worker(Seen::Ready), &["> [Threshing Floor prompt 1, f"])
        });
        b.tick(T0 + E + 400, |_| worker(Seen::Working));
        let ended = T0 + 60_000 + UNREADABLE_ENDS_MS;
        for now in (T0 + 60_000..=ended).step_by(30_000) {
            assert!(stage(&b, 1).is_open(), "ended early, at {now}");
            b.tick(now, |_| worker(Seen::Unreadable));
        }
        assert_eq!(stage(&b, 1).word(), "failed");
        assert_eq!(stage(&b, 2).word(), "waiting", "{:?}", stage(&b, 2));
        // Still busy, or still unreadable: the second prompt is not typed.
        let mut t = ended;
        for seen in [
            Seen::Working,
            Seen::Unreadable,
            Seen::Working,
            Seen::Unreadable,
        ] {
            for _ in 0..3 {
                t += SETTLE_MS;
                b.tick(t, |_| worker(seen));
                assert_eq!(
                    stage(&b, 2).word(),
                    "waiting",
                    "typed into (or given up on) a worker reading {seen:?}: {:?}",
                    stage(&b, 2)
                );
            }
        }
        // At rest, and settled there: now it goes.
        let mut typed = false;
        for _ in 0..4 {
            t += SETTLE_MS;
            b.tick(t, |_| worker(Seen::Ready));
            typed |= stage(&b, 2).word() == "typing";
        }
        assert!(typed, "never typed at rest: {:?}", stage(&b, 2));
    }

    /// A worker restarted from sleep for a prompt is told what it lost, under    /// A worker restarted from sleep for a prompt is told what it lost, under
    /// the header, which stays the first line; a worker only thawed from rest
    /// is the same process and is told nothing.
    #[test]
    fn a_worker_restarted_from_sleep_is_told_its_old_process_is_gone() {
        let mut b = PromptBook::default();
        b.send(new(3, 1, 500, None)).unwrap();
        let plain = paste_text(b.get(AskId(3)).unwrap());
        assert!(!plain.contains("You were asleep"), "{plain}");
        b.restarted(AskId(3));
        let woken = paste_text(b.get(AskId(3)).unwrap());
        let mut lines = woken.lines();
        assert!(lines.next().unwrap().contains(&tag(AskId(3))), "{woken}");
        assert_eq!(lines.next().unwrap(), WOKEN_NOTE);
        assert!(woken.ends_with(&plain[plain.find('\n').unwrap() + 1..]));
        assert_eq!(clean(&woken), woken, "the note is clean as it stands");
    }

    /// A brief cannot carry a key: every control character but newline and
    /// tab goes, the paste bracket's closer included, and line endings unify.
    #[test]
    fn clean_takes_out_every_key() {
        let raw = "a\x1b[201~b\r\nc\rd\te\x07\x03\x7f\u{9b}f\n\n  ";
        let c = clean(raw);
        assert_eq!(c, "a[201~b\nc\nd\tef");
        assert!(!c
            .chars()
            .any(|ch| ch.is_control() && ch != '\n' && ch != '\t'));
    }

    /// The header is one line, names the sender and says by what right, and
    /// a title cannot break it onto two lines or run it long.
    #[test]
    fn the_header_is_one_line_and_names_the_right() {
        let h = header(AskId(42), "evil\nline\x1b[2J", Some(9), false);
        assert!(!h.contains('\n') && !h.contains('\x1b'), "{h}");
        assert!(
            h.starts_with("[Threshing Floor prompt 42, from evil line[2J (pid 9)"),
            "{h}"
        );
        assert!(h.contains("a person drew a prompt line"));
        assert!(h.contains("told when you finish"));
        assert!(header(AskId(1), "p", None, true).contains("returned to the sender"));
        let long = header(AskId(1), &"x".repeat(500), None, true);
        assert!(long.chars().count() < 260, "{}", long.chars().count());
    }

    #[test]
    fn a_key_is_short_and_one_line() {
        assert_eq!(key_of(None), Ok(None));
        assert_eq!(key_of(Some("  ")), Ok(None));
        assert_eq!(key_of(Some(" job-1 ")), Ok(Some("job-1".into())));
        assert!(key_of(Some(&"k".repeat(65))).is_err());
        assert!(key_of(Some("a\nb")).is_err());
    }

    /// Ended prompts are kept for status, but not forever and not without
    /// bound.
    #[test]
    fn ended_prompts_are_pruned() {
        let mut b = PromptBook::default();
        for i in 0..(KEEP_ENDED as u64 + 10) {
            b.send(new(i + 1, i + 1, 500, None)).unwrap();
            b.fail(AskId(i + 1), "x", T0);
        }
        b.tick(T0 - SETTLE_MS, |_| worker(Seen::Ready));
        b.tick(T0, |_| worker(Seen::Ready));
        assert_eq!(b.sent.len(), KEEP_ENDED);
        b.tick(T0 + KEEP_ENDED_MS, |_| worker(Seen::Ready));
        assert!(b.sent.is_empty());
    }

    /// A sender closing drops what it has not had typed, and only that.
    #[test]
    fn a_sender_closing_drops_its_untyped_prompts() {
        let mut b = PromptBook::default();
        b.send(new(1, 1, 500, None)).unwrap();
        b.send(new(2, 1, 501, None)).unwrap();
        b.tick(T0 - SETTLE_MS, |s| {
            if s.target_pid == 501 {
                worker(Seen::Ready)
            } else {
                worker(Seen::Working)
            }
        });
        b.tick(T0, |s| {
            if s.target_pid == 501 {
                worker(Seen::Ready)
            } else {
                worker(Seen::Working)
            }
        });
        assert_eq!(b.sender_gone(1, T0 + 10), vec![AskId(1)]);
        assert_eq!(stage(&b, 2), PromptStage::Typing);
    }

    /// The paste is bracketed, cleaned again, and never written to a prompt
    /// that did not ask for bracketing.
    #[test]
    fn the_paste_is_bracketed_and_cannot_close_early() {
        assert_eq!(paste("hi", false), None);
        assert_eq!(paste("\x1b\x07  ", true), None);
        let out = paste("a\x1b[201~\rb\n", true).unwrap();
        assert_eq!(out, b"\x1b[200~a[201~\nb\x1b[201~".to_vec());
        let inner = &out[6..out.len() - 6];
        assert!(
            !inner.contains(&0x1b) && !inner.contains(&b'\r'),
            "{inner:?}"
        );
    }

    /// The reply is the last assistant message after the prompt's own line,
    /// in either program's transcript; without the prompt's number in the
    /// file, or with nothing said after it, it is unknown.
    #[test]
    fn the_reply_is_read_after_the_prompt_only() {
        let id = AskId(17);
        let claude = [
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"before"}]}}"#,
            r#"{"type":"user","message":{"content":"[Threshing Floor prompt 17, from p"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"first"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done, 3 files"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result"}]}}"#,
        ]
        .join("\n");
        assert_eq!(last_reply(&claude, id), Ok("done, 3 files".into()));
        // Claude Code's bookkeeping repeats the prompt after the reply; the
        // reply is still the reply (measured in rig run 3).
        let booked = format!(
            "{claude}\n{}",
            r#"{"type":"last-prompt","lastPrompt":"[Threshing Floor prompt 17, from p…","leafUuid":"x"}"#
        );
        assert_eq!(last_reply(&booked, id), Ok("done, 3 files".into()));
        // A tool's result that happens to quote the number is not the turn.
        let quoted = format!(
            "{claude}\n{}",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"Threshing Floor prompt 17,"}]}}"#
        );
        assert_eq!(last_reply(&quoted, id), Ok("done, 3 files".into()));
        let codex = [
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"[Threshing Floor prompt 17, from p"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"all green"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count"}}"#,
        ]
        .join("\n");
        assert_eq!(last_reply(&codex, id), Ok("all green".into()));
        // Another prompt's number is not this one, even one it is a prefix of.
        assert!(last_reply(&claude.replace("prompt 17,", "prompt 171,"), id).is_err());
        assert_eq!(
            last_reply(&claude.replace("prompt 17", "prompt 18"), id),
            Err("its conversation does not show this prompt")
        );
        let silent = r#"{"type":"user","message":{"content":"[Threshing Floor prompt 17, x"}}"#;
        assert_eq!(
            last_reply(silent, id),
            Err("it wrote no message after this prompt")
        );
        // A message before the prompt is never its reply.
        let only_before = [claude.lines().next().unwrap(), silent].join("\n");
        assert!(last_reply(&only_before, id).is_err());
    }

    /// Only a reply the transcript may not have caught up with is looked for
    /// again.
    #[test]
    fn only_a_reply_still_being_written_is_looked_for_again() {
        assert!(worth_another_look(NOT_SHOWN) && worth_another_look(NOTHING_AFTER));
        assert!(!worth_another_look(NO_CONVERSATION));
        assert!(!worth_another_look(
            "its conversation could not be opened: x"
        ));
    }

    /// `prompt 17` is not found inside `prompt 171`: the tag ends at a comma.
    #[test]
    fn a_tag_is_not_a_prefix_of_another() {
        let h = header(AskId(171), "p", None, true);
        assert!(!h.contains(&tag(AskId(17))), "{h}");
        assert!(h.contains(&tag(AskId(171))), "{h}");
        let rows = |r: &str| vec![r.to_string()];
        assert!(!shows_paste(&[], &rows(&h), AskId(17)));
        assert!(shows_paste(&[], &rows(&h), AskId(171)));
    }
}
