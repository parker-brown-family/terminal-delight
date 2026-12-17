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

use serde::Deserialize;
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
