//! Hotiron's door: the notes a person wrote on a page, typed into the
//! conversation of the agent that made it, when they send their notes in
//! the reader.
//!
//! Hotiron is a program of its own, so notes are sent from outside this
//! window. The control socket is open to every program this user runs, and
//! agents are such programs, so a `deliver` line proves nothing about who sent
//! it. Two things have to hold, and neither is in the line:
//!
//! 1. **A person switched the door on** in this window ([`McpConfig::reader`],
//!    off by default, in Settings beside the Threshing Floor). No verb, socket
//!    line or file an agent is handed turns it on.
//! 2. **The desktop shell started the caller as Hotiron**
//!    ([`crate::desktop_press::ReaderProcess`]). The window reads who is on the
//!    other end of the connection from the kernel, finds the Omarchy shell as
//!    its parent, and asks that shell whether Hotiron's own plugin started
//!    that very process.
//!
//! What the window does not see is the person sending them. It knows the words came
//! from the real Hotiron, and Hotiron is what promises that only a
//! press sends. `docs/security/terminal-input.md` says what that leaves open.
//!
//! Past those two, this is an ordinary prompt: the same
//! [`crate::prompt::PromptBook`], typed by the same tick, under the same
//! proofs. This file is the rules and the wire, and none of the window.
//!
//! [`McpConfig::reader`]: crate::mcp::McpConfig::reader

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::prompt::{PromptStage, Sent, KEY_MAX_CHARS};
use crate::threshing_floor::{AgentAccess, AskId, Party, Refusal, PROMPT_MAX_CHARS};

/// The reader's sender id in the prompt book. Its own bit, apart from another
/// machine's (bit 62) and keep warm's (bit 61), so no pane can be taken for it.
pub const SENDER: u64 = 1 << 60;

pub fn is_sender(id: u64) -> bool {
    id == SENDER
}

/// How long a person's notes wait for the agent to come to rest. An agent's
/// prompt gives up after ten minutes because its sender is there to send it
/// again. A person has closed the page and gone, and an agent can work for
/// hours.
pub const WAIT_MS: u64 = 12 * 60 * 60 * 1000;

/// How many of a person's sends may wait for one agent at a time.
pub const MAX_WAITING: usize = 8;

/// How often the window looks again at which conversation a pane holds, while
/// notes wait for it, and how old that look may be when they are typed.
/// As long as a worker must have been at rest, so the look that is believed
/// began after the rest did.
pub const LOOK_MS: u64 = 2_000;
pub const FRESH_MS: u64 = crate::prompt::SETTLE_MS;

/// One `deliver` line. Sending the same `key` again types nothing and reads
/// how the first one stands.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Delivery {
    /// The sender's own name for this send.
    pub key: String,
    /// `TD_SESSION` from the agent's environment: the window it lives in.
    pub window: String,
    /// `TD_PANE_ID` from the agent's environment. The conversation decides
    /// where the words go; this says why when it is nowhere.
    #[serde(default)]
    pub pane: Option<u64>,
    /// The agent's conversation id.
    pub agent: String,
    /// The person's words.
    pub text: String,
}

/// Read a `deliver` payload. The key and the conversation are checked here,
/// before either names anything.
pub fn parse(payload: &str) -> Result<Delivery, String> {
    let d: Delivery = serde_json::from_str(payload).map_err(|e| e.to_string())?;
    match crate::prompt::key_of(Some(&d.key)) {
        Ok(Some(k)) if k == d.key => {}
        _ => {
            return Err(format!(
                "key must be one line of 1 to {KEY_MAX_CHARS} characters"
            ))
        }
    }
    if !crate::benchstore::safe_segment(&d.agent) {
        return Err("agent must be a conversation id".into());
    }
    Ok(d)
}

/// One `show-agent` line: a person pressed to go to the agent in Hotiron.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Show {
    /// `TD_SESSION` from the agent's environment: the window it lives in.
    pub window: String,
    /// The agent's conversation id.
    pub agent: String,
}

/// Read a `show-agent` payload.
pub fn parse_show(payload: &str) -> Result<Show, String> {
    let s: Show = serde_json::from_str(payload).map_err(|e| e.to_string())?;
    if !crate::benchstore::safe_segment(&s.agent) {
        return Err("agent must be a conversation id".into());
    }
    Ok(s)
}

/// The pane is in front in its window. `raised` is whether the desktop said it
/// brought the window forward too; `false` is "it did not say so".
pub fn shown(raised: bool) -> String {
    json!({ "state": "shown", "raised": raised }).to_string()
}

/// One `agent-state` line: Hotiron asking what the agent that made a page is
/// doing now, for that page's card. It reads, and changes nothing.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct StateAsk {
    /// `TD_SESSION` from the agent's environment: the window it lives in.
    pub window: String,
    /// The agent's conversation id.
    pub agent: String,
    /// `TD_PANE_ID` from the agent's environment, when the page kept it. It
    /// tells an agent whose conversation cannot be told from one that is gone.
    #[serde(default)]
    pub pane: Option<u64>,
}

/// Read an `agent-state` payload.
pub fn parse_state(payload: &str) -> Result<StateAsk, String> {
    let s: StateAsk = serde_json::from_str(payload).map_err(|e| e.to_string())?;
    if !crate::benchstore::safe_segment(&s.agent) {
        return Err("agent must be a conversation id".into());
    }
    Ok(s)
}

/// What the window can say about one agent. A field it could not read is
/// null, never a zero or a guess: an agent whose model nobody measured has no
/// model here, not a default one.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Seen {
    /// `working`, `blocked` (waiting on its person), `error`, `done`, `idle`,
    /// `resting`, `asleep`, `unknown` (its screen or its conversation could not
    /// be read), or `gone` (no pane in this window holds it).
    pub state: &'static str,
    /// When that state began, in Unix milliseconds. Known for `asleep` (the
    /// sleep record), `resting` (this window froze it) and `working` (the
    /// agent's own turn timer); null otherwise.
    pub since_ms: Option<u64>,
    /// When the conversation began: its transcript's first timestamp.
    pub started_ms: Option<u64>,
    /// When it last called its model: the transcript's newest call.
    pub last_call_ms: Option<u64>,
    /// `CLAUDE` or `CODEX`.
    pub program: Option<String>,
    /// The model as the transcript names it, short (`OPUS 5.5`), or the one
    /// its launch line named when only that is known.
    pub model: Option<String>,
    /// The effort the transcript names (`HIGH`, `MAX`).
    pub effort: Option<String>,
    /// The tokens its context holds now.
    pub tokens: Option<u64>,
    /// The tool in flight, only while it is working.
    pub tool: Option<String>,
}

/// What [`state_of`] is made from: plain facts the window read off one pane.
#[derive(Default)]
pub struct Facts<'a> {
    pub now_ms: u64,
    pub status: Option<crate::hud::AgentState>,
    /// The agent's own turn timer as its screen shows it (`13m 18s`).
    pub turn: Option<&'a str>,
    /// How long ago this window froze it, when it is resting.
    pub resting_for_ms: Option<u64>,
    /// When it fell asleep, when it is asleep.
    pub asleep_since_ms: Option<u64>,
    pub program: Option<String>,
    /// The model its launch line named, kept by the sleep record.
    pub launch_model: Option<String>,
    pub tool: Option<String>,
    pub vitals: Option<&'a crate::vitals::Vitals>,
}

/// An agent's state from what the window holds about its pane.
pub fn state_of(f: Facts) -> Seen {
    use crate::hud::AgentState;
    let Some(status) = f.status else {
        return Seen {
            state: "unknown",
            ..Default::default()
        };
    };
    let since_ms = match status {
        AgentState::Asleep => f.asleep_since_ms.filter(|t| *t > 0),
        AgentState::Resting => f.resting_for_ms.map(|d| f.now_ms.saturating_sub(d)),
        AgentState::Working => f
            .turn
            .and_then(turn_secs)
            .map(|s| f.now_ms.saturating_sub(s.saturating_mul(1000))),
        _ => None,
    };
    let mut seen = Seen {
        state: status.label(),
        since_ms,
        program: f.program,
        model: f.launch_model,
        tool: f.tool.filter(|_| status == AgentState::Working),
        ..Default::default()
    };
    if let Some(v) = f.vitals {
        measured(&mut seen, v);
    }
    seen
}

/// Fill in what a transcript measured. The transcript's model wins over the
/// launch line's: it is the one that answered.
pub fn measured(seen: &mut Seen, v: &crate::vitals::Vitals) {
    seen.started_ms = v
        .started_ms
        .and_then(|t| u64::try_from(t).ok())
        .filter(|t| *t > 0);
    seen.last_call_ms = v.cache.last().map(|c| c.at_ms).filter(|t| *t > 0);
    seen.tokens = v.tokens;
    seen.effort = v.effort.clone();
    if v.model.is_some() {
        seen.model = v.model.clone();
    }
}

/// The seconds an agent's turn timer shows: `1h 2m 3s`, `13m 18s`, `45s`. A
/// timer in any other shape is not read, so nothing is made up from it.
pub fn turn_secs(timer: &str) -> Option<u64> {
    let mut total = 0u64;
    let mut any = false;
    for part in timer.split_whitespace() {
        let unit = part.chars().last()?;
        let n: u64 = part[..part.len() - unit.len_utf8()].parse().ok()?;
        total += n * match unit {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        any = true;
    }
    any.then_some(total)
}

/// The answer to `agent-state`: one line, the agent's state under `agent`.
pub fn seen_line(seen: &Seen) -> String {
    json!({ "state": "read", "agent": seen }).to_string()
}

/// Whether a person's notes may go to this worker, as things stand now. Asked
/// when they arrive and again on every look until Enter.
pub fn decide(on: bool, worker: &Party) -> Result<(), Refusal> {
    if !on {
        return Err(Refusal::ReaderOff);
    }
    if worker.access.is_off_limits() {
        return Err(Refusal::OffLimits);
    }
    if !worker.is_agent {
        return Err(Refusal::NotAnAgent);
    }
    if worker.access == AgentAccess::ReadOnly {
        return Err(Refusal::ReadOnly);
    }
    Ok(())
}

/// Whether the words are a length the book takes, once cleaned.
pub fn fits(chars: usize) -> Result<(), Refusal> {
    if chars == 0 || chars > PROMPT_MAX_CHARS {
        return Err(Refusal::BadBrief);
    }
    Ok(())
}

/// The conversation `session` belongs to, by its first id: a compaction gives
/// the same conversation a new id, and `/clear` starts another one.
pub fn root_of(session: &str, home: &Path) -> Option<String> {
    crate::benchstore::key_for_session(session, home).map(|k| k.root)
}

/// The conversation a pane held at one look, and the agent process that held
/// it. A pane whose agent has been replaced since has not been looked at.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub root: String,
    pub agent: Option<u32>,
}

/// One look at which conversation each agent pane holds, by shell pid. Only
/// bindings the evidence supports: a pane whose conversation is a guess is not
/// in it.
#[derive(Clone, Debug, Default)]
pub struct Look {
    /// When the panes were read, before any file was.
    pub at_ms: u64,
    pub held: HashMap<u32, Held>,
}

pub fn look(
    at_ms: u64,
    panes: &[crate::paneident::PaneFacts],
    asleep: Vec<(u32, String)>,
    home: &Path,
) -> Look {
    // The processes first: one replaced while the files are read is then found
    // out when the look is used.
    let agents: HashMap<u32, u32> = panes
        .iter()
        .filter_map(|p| Some((p.shell_pid, crate::vitals::agent_under(p.shell_pid)?)))
        .collect();
    let held = crate::paneident::resolve(panes, home)
        .into_iter()
        .filter(|(_, b)| b.is_certain())
        .map(|(pid, b)| (pid, b.session_id))
        .chain(asleep)
        .filter_map(|(pid, session)| {
            let root = root_of(&session, home)?;
            let agent = agents.get(&pid).copied();
            Some((pid, Held { root, agent }))
        })
        .collect();
    Look { at_ms, held }
}

/// The first line of the turn. It carries the prompt's number, which is how
/// the paste is found on the screen, and says whose words follow.
pub fn header(id: AskId) -> String {
    format!(
        "[{} from Hotiron, the page reader: these are your person's own notes on a page this \
         conversation handed them. They let Hotiron deliver here. Answer them as you would a \
         message they typed to you.]",
        crate::prompt::tag(id)
    )
}

fn line(state: &str, code: Option<&str>, why: &str) -> String {
    let mut v = json!({ "state": state });
    if let Some(code) = code {
        v["code"] = json!(code);
    }
    if !why.is_empty() {
        v["why"] = json!(why);
    }
    v.to_string()
}

/// A refusal the socket or the window made before anything was queued.
pub fn refused(code: &str, why: &str) -> String {
    line("refused", Some(code), why)
}

/// The window did not say in time. Nothing is known, so nothing is claimed.
pub fn unknown(why: &str) -> String {
    line("unknown", None, why)
}

/// A refusal by the Floor's rules, in words for the person whose notes they
/// are rather than for an agent.
pub fn refusal(r: &Refusal) -> String {
    let code = serde_json::to_value(r)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let why = match r {
        Refusal::Gone => "that agent is no longer in this window",
        Refusal::ConversationUnnamed => {
            "Terminal Delight cannot tell which conversation that pane holds"
        }
        Refusal::OffLimits | Refusal::ReadOnly => {
            "you marked that pane so that nothing but you types in it"
        }
        Refusal::PromptBusy => "eight sends are already waiting for that agent",
        Refusal::BadBrief => "the notes are empty or longer than 32,000 characters",
        other => other.why(),
    };
    refused(&code, why)
}

/// How a delivery stands, from the book's own record of it. `None` is a key
/// whose record is gone: it ended over an hour ago, or an earlier window held
/// it.
pub fn standing(sent: Option<&Sent>) -> String {
    let Some(s) = sent else {
        return unknown(
            "this window no longer has that delivery. It may have been typed or may not; look at the agent",
        );
    };
    match &s.stage {
        PromptStage::Waiting { worker } if worker.is_empty() => line("waiting", None, "queued"),
        PromptStage::Waiting { worker } => line("waiting", None, worker),
        PromptStage::Typing => line("waiting", None, "being typed"),
        // Seen at work on them, or its answer was read. What goes wrong after
        // that is the agent's.
        _ if s.taken => line("delivered", None, ""),
        PromptStage::Delivered => line("waiting", None, "sent; the agent has not started on it"),
        PromptStage::Finished { reply: Some(_), .. } => line("delivered", None, ""),
        PromptStage::Finished { .. } => {
            unknown("it was sent, and the agent was never seen working on it; look at the agent")
        }
        PromptStage::Working { worker } => line("waiting", None, worker),
        PromptStage::Failed { why } if s.entered_ms.is_some() => unknown(why),
        PromptStage::Failed { why } if s.pasted_ms.is_some() => {
            line("refused", Some("left_at_prompt"), why)
        }
        PromptStage::Failed { why } => line("refused", Some("not_typed"), why),
        PromptStage::Expired => standing(None),
    }
}

/// Two model calls as Claude Code writes them, for the tests here and in
/// [`crate::reader_view`].
#[cfg(test)]
pub(crate) const TWO_CALLS: &str = concat!(
    r#"{"type":"assistant","timestamp":"2026-12-04T10:00:00.000Z","message":{"model":"claude-opus-5-5","usage":{"input_tokens":2,"cache_creation_input_tokens":90000,"cache_read_input_tokens":10000,"output_tokens":40},"content":[{"type":"text","text":"a"}]}}"#,
    "\n",
    r#"{"type":"assistant","timestamp":"2026-12-04T10:20:00.000Z","message":{"model":"claude-opus-5-5","usage":{"input_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":100500,"output_tokens":4},"content":[{"type":"text","text":"b"}]}}"#,
    "\n",
);

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str =
        r#"{"key":"p7-3","window":"1","pane":42,"agent":"f79b4a77-cfae","text":"Yes.\nShip it."}"#;

    #[test]
    fn a_delivery_names_its_key_its_window_and_one_conversation() {
        let d = parse(GOOD).unwrap();
        assert_eq!(
            (d.key.as_str(), d.window.as_str(), d.pane),
            ("p7-3", "1", Some(42))
        );
        assert_eq!(d.text, "Yes.\nShip it.");
        // The pane only explains a refusal, so it may be left out, and a field
        // a later Hotiron adds is not an error here.
        let d = parse(r#"{"key":"k","window":"1","agent":"a-1","text":"t","page":"/x"}"#).unwrap();
        assert_eq!(d.pane, None);
        for bad in [
            "",
            "yes",
            r#"{"window":"1","agent":"a","text":"t"}"#,
            r#"{"key":"","window":"1","agent":"a","text":"t"}"#,
            r#"{"key":" k","window":"1","agent":"a","text":"t"}"#,
            r#"{"key":"k","agent":"a","text":"t"}"#,
            r#"{"key":"k","window":"1","text":"t"}"#,
            r#"{"key":"k","window":"1","agent":"","text":"t"}"#,
            r#"{"key":"k","window":"1","agent":"../../etc","text":"t"}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_state_question_names_a_window_and_one_conversation() {
        let s = parse_state(r#"{"window":"1","agent":"f79b4a77-cfae","pane":4}"#).unwrap();
        assert_eq!(
            (s.window.as_str(), s.agent.as_str(), s.pane),
            ("1", "f79b4a77-cfae", Some(4))
        );
        assert_eq!(
            parse_state(r#"{"window":"1","agent":"a","more":1}"#)
                .unwrap()
                .pane,
            None
        );
        for bad in [
            "",
            r#"{"agent":"a"}"#,
            r#"{"window":"1"}"#,
            r#"{"window":"1","agent":""}"#,
            r#"{"window":"1","agent":"../x"}"#,
        ] {
            assert!(parse_state(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_turn_timer_is_read_in_its_own_shape_or_not_at_all() {
        assert_eq!(turn_secs("45s"), Some(45));
        assert_eq!(turn_secs("13m 18s"), Some(13 * 60 + 18));
        assert_eq!(turn_secs("1h 2m 3s"), Some(3723));
        for bad in ["", " ", "3", "3 min", "m", "1h2m", "-1s", "1d"] {
            assert_eq!(turn_secs(bad), None, "{bad:?}");
        }
    }

    /// Each state says when it began only where the window knows: a sleep
    /// record, its own freeze, or the agent's turn timer. The tool rides only a
    /// working agent. What the transcript measured comes from the transcript.
    ///
    /// Mutation-tested: reporting the tool in every state, or dating `idle`
    /// from the last call, fails this.
    #[test]
    fn an_agent_state_says_since_when_only_where_the_window_knows() {
        use crate::hud::AgentState;
        let now = 1_796_400_000_000;
        let at = |status, f: Facts| {
            state_of(Facts {
                now_ms: now,
                status: Some(status),
                tool: Some("Bash".into()),
                ..f
            })
        };
        let working = at(
            AgentState::Working,
            Facts {
                turn: Some("3m 0s"),
                ..Default::default()
            },
        );
        assert_eq!(
            (working.state, working.since_ms, working.tool.as_deref()),
            ("working", Some(now - 180_000), Some("Bash"))
        );
        let resting = at(
            AgentState::Resting,
            Facts {
                resting_for_ms: Some(60_000),
                ..Default::default()
            },
        );
        assert_eq!(
            (resting.state, resting.since_ms, resting.tool),
            ("resting", Some(now - 60_000), None)
        );
        let asleep = at(
            AgentState::Asleep,
            Facts {
                asleep_since_ms: Some(5),
                launch_model: Some("opus".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            (asleep.state, asleep.since_ms, asleep.model.as_deref()),
            ("asleep", Some(5), Some("opus"))
        );
        // An idle agent's last call is when it last called its model, which is
        // not when it came to rest: it stays the last call, not the since.
        let v = crate::vitals::from_body(super::TWO_CALLS, (0, 0)).unwrap();
        for (status, word) in [
            (AgentState::Idle, "idle"),
            (AgentState::Finished, "done"),
            (AgentState::Blocked, "blocked"),
            (AgentState::Unknown, "unknown"),
        ] {
            let s = at(
                status,
                Facts {
                    vitals: Some(&v),
                    ..Default::default()
                },
            );
            assert_eq!((s.state, s.since_ms, s.tool), (word, None, None));
            assert_eq!(s.last_call_ms, Some(1_796_379_600_000));
        }
        // A working agent whose timer is not on screen has no since.
        assert_eq!(at(AgentState::Working, Facts::default()).since_ms, None);
        assert_eq!(state_of(Facts::default()).state, "unknown");

        let s = at(
            AgentState::Asleep,
            Facts {
                launch_model: Some("opus".into()),
                vitals: Some(&v),
                ..Default::default()
            },
        );
        // 2026-12-04T10:00:00Z and 10:20:00Z.
        assert_eq!(
            (s.started_ms, s.last_call_ms),
            (Some(1_796_378_400_000), Some(1_796_379_600_000))
        );
        assert_eq!(s.tokens, v.tokens);
        assert!(s.tokens.is_some_and(|t| t > 100_000), "{s:?}");
        assert_eq!(s.model, v.model, "the transcript's model wins");
    }

    /// Unknown stays unknown on the wire: every field is there, as null, and
    /// none is a zero.
    #[test]
    fn what_was_not_measured_is_null_on_the_wire() {
        let line = seen_line(&Seen {
            state: "gone",
            ..Default::default()
        });
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["state"], "read");
        assert_eq!(v["agent"]["state"], "gone");
        for k in [
            "since_ms",
            "started_ms",
            "last_call_ms",
            "program",
            "model",
            "effort",
            "tokens",
            "tool",
        ] {
            assert!(
                v["agent"].get(k).is_some_and(serde_json::Value::is_null),
                "{k}: {line}"
            );
        }
        assert!(!line.contains(":0"), "{line}");
        assert_eq!(line.lines().count(), 1);
    }

    #[test]
    fn only_a_switched_on_window_and_an_open_agent_pane_take_notes() {
        let party = |is_agent, access| Party {
            seat: None,
            is_agent,
            access,
        };
        let agent = party(true, AgentAccess::Open);
        assert_eq!(decide(true, &agent), Ok(()));
        assert_eq!(decide(false, &agent), Err(Refusal::ReaderOff));
        assert_eq!(
            decide(true, &party(false, AgentAccess::Open)),
            Err(Refusal::NotAnAgent)
        );
        assert_eq!(
            decide(true, &party(true, AgentAccess::ReadOnly)),
            Err(Refusal::ReadOnly)
        );
        assert_eq!(
            decide(true, &party(true, AgentAccess::OffLimits)),
            Err(Refusal::OffLimits)
        );
        assert_eq!(fits(0), Err(Refusal::BadBrief));
        assert_eq!(fits(PROMPT_MAX_CHARS), Ok(()));
        assert_eq!(fits(PROMPT_MAX_CHARS + 1), Err(Refusal::BadBrief));
    }

    /// Every answer is one line of JSON, and a refusal carries its code.
    #[test]
    fn a_refusal_is_one_line_with_a_code_and_a_reason() {
        for (r, code) in [
            (Refusal::ReaderOff, "reader_off"),
            (Refusal::Gone, "gone"),
            (Refusal::OtherConversation, "other_conversation"),
            (Refusal::ConversationUnnamed, "conversation_unnamed"),
            (Refusal::NotAnAgent, "not_an_agent"),
            (Refusal::ReadOnly, "read_only"),
            (Refusal::OffLimits, "off_limits"),
            (Refusal::PromptBusy, "prompt_busy"),
            (Refusal::BadBrief, "bad_brief"),
        ] {
            let text = refusal(&r);
            assert!(!text.contains('\n'), "{text}");
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["state"], "refused");
            assert_eq!(v["code"], code);
            assert!(v["why"].as_str().is_some_and(|w| !w.is_empty()), "{text}");
        }
    }

    /// The bits that tell the book's senders apart never overlap.
    #[test]
    fn the_reader_is_nobody_elses_sender() {
        assert!(is_sender(SENDER));
        assert!(!crate::keepwarm::is_sender(SENDER));
        assert!(!crate::far_floor_view::is_far_sender(SENDER));
        for other in [
            0,
            42,
            crate::keepwarm::sender(42),
            crate::far_floor_view::far_sender_pane("box"),
        ] {
            assert!(!is_sender(other), "{other}");
        }
    }

    /// The turn says whose words it carries, and its first line holds the
    /// number the paste is proven by.
    #[test]
    fn the_header_names_hotiron_and_the_person_and_holds_the_number() {
        let h = header(AskId(17));
        assert!(
            h.starts_with(&format!("[{}", crate::prompt::tag(AskId(17)))),
            "{h}"
        );
        assert!(
            h.contains("Hotiron") && h.contains("your person's own notes"),
            "{h}"
        );
        assert_eq!(h.lines().count(), 1);
    }

    /// The switch is turned by a person's press in Settings and by nothing
    /// else. The socket and the MCP server may not so much as name it, a
    /// scripted window's included.
    ///
    /// Mutation-tested: `ws.mcp.reader = true` written into `ctl.rs` fails it.
    #[test]
    fn only_the_settings_switch_lets_the_reader_in() {
        let shipped = |s: &'static str| {
            s[..s.find("\nmod tests {").unwrap_or(s.len())]
                .lines()
                .map(str::trim)
                .filter(|l| !l.starts_with("//"))
                .filter(|l| l.contains("mcp.reader"))
                .collect::<Vec<_>>()
        };
        assert_eq!(shipped(include_str!("ctl.rs")), Vec::<&str>::new());
        assert_eq!(shipped(include_str!("mcp.rs")), Vec::<&str>::new());
        for (file, source) in [
            ("main.rs", include_str!("main.rs")),
            ("reader_view.rs", include_str!("reader_view.rs")),
            (
                "threshing_floor_view.rs",
                include_str!("threshing_floor_view.rs"),
            ),
        ] {
            for l in shipped(source) {
                assert!(!l.contains("mcp.reader ="), "{file} sets the switch: {l}");
            }
        }
        assert_eq!(
            shipped(include_str!("settings_view.rs")),
            ["self.mcp.reader,", "ws.mcp.reader = !ws.mcp.reader;"]
        );
    }

    #[test]
    fn the_switch_is_off_until_turned_on_and_an_older_file_reads_as_off() {
        use crate::mcp::McpConfig;
        assert!(!McpConfig::default().reader);
        assert!(!toml::to_string(&McpConfig::default())
            .unwrap()
            .contains("reader"));
        let on = McpConfig {
            reader: true,
            ..McpConfig::default()
        };
        let text = toml::to_string(&on).unwrap();
        assert!(toml::from_str::<McpConfig>(&text).unwrap().reader);
        assert!(
            !toml::from_str::<McpConfig>("enabled = true")
                .unwrap()
                .reader
        );
    }
}
