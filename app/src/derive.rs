//! Surfaces the agent did not have to send.
//!
//! The declared half of this protocol assumes an agent will call a verb. The
//! first night of real use said otherwise, in the plainest possible way: an
//! agent wrote a page, printed a `Deliverable:` line and a Links table, asked
//! a multiple-choice question — and the bench beside it stayed empty, because
//! none of that was a surface.
//!
//! So this module reads what the agent already produced and makes the
//! surfaces itself. Nothing here needs cooperation, a protocol, an MCP
//! connection or a briefing. It works on a Codex pane, on a Claude pane
//! somebody opened by hand, and on a conversation that started before this
//! feature existed.
//!
//! ```text
//!   the agent's own JSONL transcript
//!            │
//!            ├── AskUserQuestion with no result yet   →  question  (waiting)
//!            ├── AskUserQuestion with a result        →  question  (answered)
//!            ├── a ```td fenced block in its prose    →  whatever it declares
//!            └── a "Deliverable:" line in its prose   →  artifact
//! ```
//!
//! # The fence had to be read here, and was not
//!
//! The protocol has always advertised three transports — the MCP verb, a file
//! drop, and a `td` fenced block — and the launch briefing offers all three to
//! every agent it starts. Only two of them worked. `surfacefeed::fenced_blocks`
//! had exactly one caller, the `terminal-delight surface` CLI, which reads
//! *piped* prose; nothing watched an agent that simply printed a fence into its
//! own terminal, which is the obvious reading of "print it in your reply".
//!
//! Found the first time a briefed agent was asked anything, on 2026-09-18: it
//! wrote two flawless TDSP 0.3 responses, printed both as fenced blocks, and the
//! bench beside it said `No responses yet`. The agent did everything right and
//! the window dropped it on the floor. A transport named in the catalogue that
//! silently does nothing is worse than one that was never offered.
//!
//! # Read the transcript, never the screen
//!
//! [`crate::mcp_tail`] already walks each agent's JSONL for the tab face, and
//! that is the source used here too. Scraping the rendered grid would mean
//! recovering structure from a drawing that threw it away — and a TUI menu
//! repaints, wraps and scrolls, so the same question would arrive three times
//! in three shapes.
//!
//! # Derived surfaces are re-derived, not accumulated
//!
//! Every sweep produces the same posts for the same transcript, with the same
//! stable ids, so presenting them is idempotent. That is the whole reason ids
//! are derived from the tool-use id and the href rather than from a clock:
//! a retry updates one row instead of stacking twenty.

use std::path::Path;

use serde_json::Value;

use crate::surface::{
    Answered, Artifact, Choice_, Kind, Op, Post, Question, Source, Surface, SurfaceId, Weight,
};

/// Everything derivable from one transcript, oldest first.
///
/// `now_ms` stamps arrival, as it does for a declared surface: the agent's own
/// clock is one more thing that can be wrong, and ordering a bench by it would
/// let a bad clock jump the queue.
pub fn from_transcript(path: &Path, now_ms: u64) -> Derived {
    let Some(body) = crate::mcp_tail::read_tail_public(path) else {
        return Derived::default();
    };
    walk(&body, now_ms)
}

/// Everything one transcript yields.
///
/// Two outputs rather than one, because they are answered by different
/// authorities. A surface is this module's to draw. A round's LIFECYCLE is
/// [`crate::channel`]'s — it is the only reader told that an ask is a ROUND of
/// several questions, and the only one that can therefore settle all of them
/// together. So what the transcript contributes is the NEWS that a round
/// ended, and the channel decides what that does to the cards.
#[derive(Default)]
pub struct Derived {
    pub posts: Vec<Post>,
    /// Endings for `AskUserQuestion` rounds whose result has arrived.
    ///
    /// The one the hook structurally cannot report is the refusal: a rejected
    /// tool never runs, so `PostToolUse` never fires and the journal simply
    /// stops. See [`crate::channel::Ending::Cancelled`].
    pub endings: Vec<crate::channel::Inbound>,
}

/// Read one transcript body whole: surfaces, and the endings beside them.
pub fn walk(body: &str, now_ms: u64) -> Derived {
    let mut asked: Vec<Asked> = Vec::new();
    let mut deliverables: Vec<(String, String)> = Vec::new();
    let mut fenced: Vec<Post> = Vec::new();

    for line in body.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue; // a partial line at the head of a tail read
        };
        for block in content_blocks(&v) {
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    if block.get("name").and_then(Value::as_str) == Some("AskUserQuestion") {
                        if let Some(a) = parse_ask(block) {
                            asked.push(a);
                        }
                    }
                }
                Some("tool_result") => {
                    // The result closes whichever question it names. Matched by
                    // id rather than by position, because a turn can hold
                    // several tool calls and they do not come back in order.
                    let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
                        continue;
                    };
                    if let Some(a) = asked.iter_mut().find(|a| a.id == id) {
                        a.answer = answered_with(block, &a.options);
                    }
                }
                // Assistant prose only. The convention lives in AGENTS.md,
                // which is in every system prompt, so the words appear in the
                // transcript far more often than an actual deliverable does.
                Some("text") if v.get("type").and_then(Value::as_str) == Some("assistant") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        deliverables.extend(deliverable_lines(text));
                        // Lenient, exactly as the file transport is: nobody is
                        // there to be told, and a payload that cannot be typed
                        // becomes an `unclassified` carrying the reason rather
                        // than vanishing. An agent that misspells a kind should
                        // SEE that it misspelled a kind.
                        for doc in crate::surfacefeed::fenced_blocks(text) {
                            let mut post = crate::surface::parse_lenient(&doc, now_ms, "fenced");
                            if let Some(s) = post.surface.as_mut() {
                                s.origin = crate::surface::Origin::Derived;
                            }
                            // Later wins: a document re-presented under the same
                            // id later in the session is an update, and taking
                            // the first would pin the bench to a stale version.
                            fenced.retain(|p: &Post| p.id != post.id);
                            fenced.push(post);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut out: Vec<Post> = Vec::new();
    let mut endings: Vec<crate::channel::Inbound> = Vec::new();
    for a in asked {
        // A round that has an answer in the transcript is a round that ENDED,
        // and the channel wants telling however it ended — its own record may
        // never arrive (a refusal) or may have been missed (a window opened
        // mid-session). Emitted before the post, because the post is only this
        // reader's view of question one and the ending settles all of them.
        match a.answer {
            Answered::Waiting => {}
            Answered::Cancelled => endings.push(crate::channel::Inbound::Cancelled {
                tool_use_id: a.id.clone(),
            }),
            _ => endings.push(crate::channel::Inbound::Answered {
                tool_use_id: a.id.clone(),
                // Deliberately not this reader's parse of the answer. It sees
                // only the FIRST question of a round, so a map built here
                // would answer question one and silently leave the rest
                // unanswered on a round it had just declared over.
                answers: None,
            }),
        }
        out.push(a.into_post(now_ms));
    }
    // Every fence, not just the newest. This shelf is a FEED — the whole point
    // of the overview is that a person can read back what the agent said — and
    // the bench's own cap drops the oldest when there are too many. That is the
    // opposite of the deliverable rule below, where six declarations of the
    // same report are five superseded rows.
    out.extend(fenced);
    // Only the most recent deliverable. An agent that has declared six over a
    // long session has superseded five of them, and a bench full of the same
    // report at six ages is a worse answer than one row that is current.
    if let Some((label, href)) = deliverables.pop() {
        out.push(deliverable_post(&label, &href, now_ms));
    }
    Derived {
        posts: out,
        endings,
    }
}

// ---------------------------------------------------------------------------
// the live question, which the transcript does not have
// ---------------------------------------------------------------------------

/// A question found in the transcript, and whether it has been answered.
struct Asked {
    id: String,
    question: String,
    options: Vec<Choice_>,
    answer: Answered,
}

impl Asked {
    fn into_post(self, now_ms: u64) -> Post {
        // The id the CHANNEL would give question one of this round. These
        // are the same question seen by two readers, so they are one card —
        // and when the channel is carrying the round, the pane drops this copy
        // in favour of the fuller one (see `TerminalView::present`).
        let id = crate::channel::question_surface_id(&self.id, 0);
        let title = self
            .question
            .chars()
            .take(crate::surface::TITLE_MAX_CHARS)
            .collect::<String>();
        let waiting = matches!(self.answer, Answered::Waiting);
        let kind = Kind::Question(Question {
            question: self.question,
            options: self.options,
            recommend: None,
            answer: self.answer,
            // Where the agent's own menu is sitting. Claude Code opens a
            // picker on its first option, and the bench answers by driving
            // that menu — so a question we merely observed carries the cursor
            // and a question somebody declared does not.
            cursor: waiting.then_some(0),
            round: None,
            submit: None,
            submit_kind: None,
        });
        let mut actions = kind.default_actions();
        actions.push(crate::surface::Action::AskAgent);
        Post {
            op: Op::Present,
            pane: None,
            surface: Some(Surface {
                id: id.clone(),
                title,
                kind,
                weight: Weight::default(),
                actions,
                source: None,
                arrived_ms: now_ms,
                origin: crate::surface::Origin::Derived,
            }),
            id,
        }
    }
}

fn parse_ask(block: &Value) -> Option<Asked> {
    let id = block.get("id").and_then(Value::as_str)?.to_string();
    // Claude Code sends `questions: [{question, header, options: [{label,
    // description}], multiSelect}]`. Only the first is taken: the bench
    // answers by driving a menu, and a multi-question prompt is several menus
    // in sequence, which is a thing to get right rather than guess at.
    let q = block
        .pointer("/input/questions")
        .and_then(Value::as_array)
        .and_then(|a| a.first())?;
    let question = q.get("question").and_then(Value::as_str)?.to_string();
    let options: Vec<Choice_> = q
        .get("options")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|o| {
                    Some(Choice_ {
                        checked: None,
                        label: match o {
                            Value::String(s) => s.clone(),
                            other => other.get("label").and_then(Value::as_str)?.to_string(),
                        },
                        what_happens: o
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (!options.is_empty()).then_some(Asked {
        id,
        question,
        options,
        answer: Answered::Waiting,
    })
}

/// How a result answered, as precisely as it can be read.
///
/// Claude Code writes the answer back in one shape:
///
/// ```text
/// The user answered: "<the question>"="<what they said>". Read the answers…
/// ```
///
/// So the words are there, and they are worth having: the first question this
/// ever derived from a live transcript was answered *"All good - just
/// diagnostics for now"*, which is none of the options and is the only part
/// of the surface worth reading. Three outcomes, in order of how much is
/// known — an option, the words, or the honest nothing.
fn answered_with(block: &Value, options: &[Choice_]) -> Answered {
    // An `AskUserQuestion` that ERRORED did not run: the person refused it at
    // the permission prompt, or interrupted the turn holding it. There is no
    // answer and there never will be one, which is a different fact from an
    // answer this build cannot read — and drawn as the latter, the card went
    // on offering chips that could no longer reach anyone.
    //
    // The FLAG is the signal, never the prose beside it. The prose is English
    // the harness is free to reword ("The user doesn't want to proceed with
    // this tool use…", read off a live transcript on 2026-09-21); `is_error`
    // is structure.
    if block.get("is_error").and_then(Value::as_bool) == Some(true) {
        return Answered::Cancelled;
    }
    let Some(text) = result_text(block) else {
        return Answered::ChoseUnknown;
    };
    // The quoted half is the answer and nothing else, so it is an option only
    // when it IS one. Looked for inside, `Yes` was found in "Yes, delete it"
    // and in "Yes, but not the tests", and the card said something the person
    // had not: an option nobody picked, or half of what they typed.
    if let Some(words) = quoted_answer(&text) {
        return match options.iter().position(|o| o.label == words) {
            Some(i) => Answered::Chose(i),
            None if words.trim().is_empty() => Answered::ChoseUnknown,
            None => Answered::Typed(words),
        };
    }
    // Prose around the answer: the longest option it names, for the same
    // reason one label can sit inside another.
    options
        .iter()
        .enumerate()
        .filter(|(_, o)| !o.label.is_empty() && text.contains(&o.label))
        .max_by_key(|(i, o)| (o.label.len(), std::cmp::Reverse(*i)))
        .map_or(Answered::ChoseUnknown, |(i, _)| Answered::Chose(i))
}

/// The `="…"` half of an answer line, if it is shaped like one.
fn quoted_answer(text: &str) -> Option<String> {
    let at = text.find("\"=\"")?;
    let rest = &text[at + 3..];
    // What they typed may hold quotes of its own, so the answer ends at the
    // first quote with the harness's own words after it, or with nothing.
    let closes = |i: &usize| {
        let after = &rest[i + 1..];
        after.trim().is_empty()
            || [".", ", \"", " user notes:", " selected "]
                .iter()
                .any(|next| after.starts_with(next))
    };
    let mut quotes = rest.match_indices('"').map(|(i, _)| i);
    let first = quotes.clone().next()?;
    let end = quotes.find(closes).unwrap_or(first);
    Some(rest[..end].to_string())
}

fn result_text(block: &Value) -> Option<String> {
    match block.get("content") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(a)) => Some(
            a.iter()
                .filter_map(|c| c.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    }
}

/// Every `Deliverable:` line in a piece of assistant prose, as `(label, href)`.
///
/// The house convention, already mandatory in `AGENTS.md` and already written
/// by every agent on this machine:
///
/// ```text
/// Deliverable: The Workbench — file:///home/parker/Work/reports/x.html
/// ```
///
/// The em dash is what the rule specifies and a hyphen is what gets typed, so
/// both split it. A line with no URL is not a deliverable, however it is
/// punctuated.
fn deliverable_lines(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches("**").trim_start_matches("- ");
        let Some(rest) = line
            .strip_prefix("Deliverable:")
            .or_else(|| line.strip_prefix("**Deliverable:**"))
        else {
            continue;
        };
        // `**Deliverable:**` loses its opening stars above and its closing
        // ones here. Markdown emphasis is how the rule is written in
        // AGENTS.md, so the bold form is the common one rather than the edge
        // case.
        let rest = rest.trim_start_matches("**").trim();
        let Some(at) = find_href(rest) else { continue };
        let href = rest[at..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(['.', ',', ')'])
            .to_string();
        let label = rest[..at]
            .trim()
            .trim_end_matches(['—', '-', '–', ':'])
            .trim()
            .to_string();
        let label = if label.is_empty() {
            href.rsplit('/').next().unwrap_or(&href).to_string()
        } else {
            label
        };
        out.push((label, href));
    }
    out
}

/// Turn whatever the agent wrote into a name a person would give the thing.
///
/// A derived surface's title is the first and often the only thing anybody
/// reads about it, and it arrives from two untidy places: a label an agent
/// typed, or a filename. Both carry machine debris — a content hash, an ISO
/// date, an extension, a session id — and the bench was showing it. Parker, on
/// an artifact called *Bench Paste 15868dd2*: *"artifact names are UNHELPFUL!
/// ... These artifacts should be a HUMAN READABLE VERY SHORT NAME!"*
///
/// So the debris is removed here rather than asked for in a prompt. An
/// instruction in `AGENTS.md` telling agents to write short titles is worth
/// having and is not a mechanism: it is advisory, unversioned, and silently
/// absent for every agent that has not read it, whereas every derived title in
/// this window passes through this function.
///
/// Conservative on purpose — it drops tokens that cannot be words and touches
/// nothing else. A real title stays exactly as written.
pub fn human_title(raw: &str) -> String {
    let base = raw.trim();
    // A bare path or URL becomes its filename first; a label is already a
    // label and keeps its spaces.
    let base = if base.contains(' ') {
        base.to_string()
    } else {
        // A path or URL names itself with its LAST segment that is a word.
        // `…/artifact/DhG556CDbtwZHQ3RPbsqR6` is named by the collection it
        // sits in, because the id is the one part of it that says nothing —
        // which is the same rule a person uses reading the URL aloud.
        base.rsplit('/')
            .map(strip_extension)
            .find(|seg| !seg.is_empty() && !seg.split(['-', '_', '.']).all(is_debris))
            .unwrap_or_else(|| base.to_string())
    };
    let words: Vec<String> = base
        .split(['-', '_', ' ', '.'])
        .map(str::trim)
        .filter(|w| !w.is_empty() && !is_debris(w))
        .map(|w| w.to_string())
        .collect();
    if words.is_empty() {
        // Everything was debris. The raw string, clipped, beats an empty
        // heading — a card with no title is a card nobody can refer to.
        return raw.chars().take(48).collect();
    }
    // Six words is the length of a name somebody says out loud. Past that it
    // is a sentence, and a sentence belongs in the summary underneath.
    let mut out = words.iter().take(6).cloned().collect::<Vec<_>>().join(" ");
    if words.len() > 6 {
        out.push('\u{2026}');
    }
    let mut c = out.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => out,
    }
}

/// A token that cannot be a word: a hash, an id, a date, a bare number.
///
/// The digit is what makes this safe. `deadbeef` is hex and is also a word
/// somebody might legitimately title something, so hex alone would eat real
/// titles; hex WITH a digit in it, six characters or more, is a checksum every
/// time. `2026` and `08` go because a date is metadata the bench already has.
fn is_debris(w: &str) -> bool {
    let lower = w.to_ascii_lowercase();
    if lower.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let hexish = lower.len() >= 6
        && lower.chars().all(|c| c.is_ascii_hexdigit())
        && lower.chars().any(|c| c.is_ascii_digit());
    // A long unbroken run of letters and digits with no vowel is an id, not a
    // word: `DhG556CDbtwZHQ3RPbsqR6`, which is what a published artifact's
    // own URL ends in.
    let idish = w.len() >= 12
        && w.chars().all(|c| c.is_ascii_alphanumeric())
        && w.chars().any(|c| c.is_ascii_digit())
        && !lower.chars().any(|c| "aeiou".contains(c));
    hexish || idish
}

fn strip_extension(s: &str) -> String {
    match s.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && ext.len() <= 5
                && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            stem.to_string()
        }
        _ => s.to_string(),
    }
}

fn find_href(s: &str) -> Option<usize> {
    ["file:///", "https://", "http://", "/"]
        .iter()
        .filter_map(|p| s.find(p))
        .min()
}

/// The id every artifact read off a `Deliverable:` line carries in front of
/// its hash.
const DELIVERABLE_ID: &str = "deliv-";

/// Whether `surface` is an artifact this module read off a `Deliverable:` line
/// in the agent's prose: the printed line, read out of the transcript rather
/// than off the screen. A `td` fence is derived too, but that is a card the
/// agent wrote, and it does not carry this id.
pub fn is_deliverable_line(surface: &Surface) -> bool {
    surface.origin == crate::surface::Origin::Derived && surface.id.0.starts_with(DELIVERABLE_ID)
}

fn deliverable_post(label: &str, href: &str, now_ms: u64) -> Post {
    // `file://` is stripped to a path: the desktop handler takes either, and a
    // path is what the rest of this window means by a file.
    let target = href.strip_prefix("file://").unwrap_or(href).to_string();
    let id = SurfaceId(format!("{DELIVERABLE_ID}{}", short_hash(&target)));
    // The card's two lines of provenance are for the person reading it, so
    // they are written in the reader's language — the one active when the
    // card was derived, since the card is stored as it was made.
    let t = &crate::lang::current().strings().parts;
    let kind = Kind::Artifact(Artifact {
        mime: mime_of(&target),
        summary: Some(t.derive_deliverable_summary.into()),
        href: target.clone(),
        notes: Vec::new(),
    });
    let actions = kind.default_actions();
    Post {
        op: Op::Present,
        pane: None,
        surface: Some(Surface {
            id: id.clone(),
            title: human_title(label),
            kind,
            weight: Weight::default(),
            actions,
            source: Some(Source {
                files: vec![target],
                command: None,
                reference: Some(t.derive_deliverable_reference.into()),
            }),
            arrived_ms: now_ms,
            origin: crate::surface::Origin::Derived,
        }),
        id,
    }
}

fn mime_of(path: &str) -> Option<String> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    Some(
        match ext.as_str() {
            "html" | "htm" => "text/html",
            "md" => "text/markdown",
            "pdf" => "application/pdf",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "svg" => "image/svg+xml",
            "json" => "application/json",
            _ => return None,
        }
        .to_string(),
    )
}

/// Content blocks of a transcript line, whichever shape it is in.
pub(crate) fn content_blocks(v: &Value) -> Vec<&Value> {
    v.pointer("/message/content")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

pub(crate) fn short_hash(s: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    format!("{hash:012x}")
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The posts alone — the seam most of these tests use.
    ///
    /// In here rather than beside [`walk`] behind a `#[cfg(test)]`: a
    /// file-scope one of those moves the cut point of every source scan that
    /// slices at the first `#[cfg(test)]`, and a gate that silently starts
    /// reading half a file is worse than no gate.
    fn from_jsonl(body: &str, now_ms: u64) -> Vec<Post> {
        walk(body, now_ms).posts
    }

    /// A refused tool, in the shape Claude Code actually writes it.
    ///
    /// Transcribed from this box's own transcript on 2026-09-21, the round
    /// Parker killed: the result block carries `is_error` and a sentence of
    /// English. The FLAG is what is read here — the sentence is prose the
    /// harness is free to reword, and a reader that keyed on it would go quiet
    /// the day it did.
    #[test]
    fn a_refused_tool_reads_as_cancelled_and_ends_the_round() {
        let id = "toolu_01HgeFHK4WgnGAiXRiKY6vkm";
        let body = format!(
            "{}\n{}",
            assistant(json!([ask_block(id)])),
            user(json!([{
                "type": "tool_result",
                "tool_use_id": id,
                "is_error": true,
                "content": "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP what you are doing and wait for the user to tell you how to proceed."
            }]))
        );
        let read = walk(&body, NOW);

        let Kind::Question(q) = &read.posts[0].surface.as_ref().unwrap().kind else {
            panic!("a question")
        };
        assert_eq!(
            q.answer,
            Answered::Cancelled,
            "refused is not answered-and-we-cannot-read-how: one has an answer, this has none"
        );
        assert_eq!(
            read.endings,
            vec![crate::channel::Inbound::Cancelled {
                tool_use_id: id.into()
            }],
            "the channel owns a round's lifecycle, so the transcript's job is to tell it"
        );
    }

    /// An ordinary answer still ends the round, as a backstop for a pane whose
    /// hook never wrote one — a window opened mid-session, an adapter not
    /// installed.
    #[test]
    fn an_answered_tool_ends_the_round_without_guessing_at_the_answers() {
        let id = "toolu_01ANSWERED";
        let body = format!(
            "{}\n{}",
            assistant(json!([ask_block(id)])),
            user(json!([{
                "type": "tool_result", "tool_use_id": id,
                "content": "The user answered: \"What should the placeholder page actually hold?\"=\"Session status page\"."
            }]))
        );
        let read = walk(&body, NOW);
        assert_eq!(
            read.endings,
            vec![crate::channel::Inbound::Answered {
                tool_use_id: id.into(),
                // Never this reader's parse: it sees only question ONE of a
                // round, so a map built here would answer the first and leave
                // the rest silently unanswered on a round it just ended.
                answers: None,
            }]
        );
    }

    /// One question, two readers, one id.
    ///
    /// The channel mints `ask-hook-<key>-<i>` from the hook's record and this
    /// module used to mint `ask-<last twelve characters>` from the very same
    /// tool-use id. Both were stable and sensible alone, and together they put
    /// one question on the bench as two cards. The pane drops this module's
    /// copy by asking the channel whether it owns that id — which under two
    /// spellings it never did.
    #[test]
    fn a_channel_carrying_the_round_owns_the_card_the_transcript_derives() {
        let id = "toolu_01HgeFHK4WgnGAiXRiKY6vkm";
        let posts = from_jsonl(&assistant(json!([ask_block(id)])), NOW);
        let mut st = crate::channel::State::new();
        st.take(
            crate::channel::Inbound::parse(&json!({
                "type": "question", "tool_use_id": id,
                "questions": [{"question": "What should the placeholder page actually hold?",
                               "options": ["Session status page", "Drawn decision brief"]}]
            }))
            .unwrap(),
            NOW,
        );
        assert!(
            st.owns(&posts[0].id).is_some(),
            "the channel must recognise the transcript's card as its own: {}",
            posts[0].id.as_str()
        );
    }

    #[test]
    fn a_title_a_person_would_give_it() {
        // The specimen: what the bench actually showed.
        assert_eq!(human_title("Bench Paste 15868dd2"), "Bench Paste");
        // A filename, with everything a filename carries.
        assert_eq!(
            human_title("/tmp/x/2026-09-17-workbench-brief.html"),
            "Workbench brief"
        );
        // A published artifact's URL ends in an id, not a word.
        assert_eq!(
            human_title("https://claude.ai/artifact/DhG556CDbtwZHQ3RPbsqR6"),
            "Artifact"
        );
        // A real title is left alone. This is the case worth protecting: a
        // cleaner that improves nine titles and mangles the tenth is not an
        // improvement.
        assert_eq!(
            human_title("Why the agent describes meaning"),
            "Why the agent describes meaning"
        );
        // Words that merely LOOK like hex survive, because they have no digit.
        assert_eq!(
            human_title("decade-facade-effaced"),
            "Decade facade effaced"
        );
        // Long ones are cut on a word and say they were cut.
        let long = human_title("one two three four five six seven eight");
        assert!(long.starts_with("One two three four five six"), "{long}");
        assert!(long.ends_with('\u{2026}'), "{long}");
        // And a name made of nothing but debris keeps the raw string rather
        // than becoming an untitled card.
        assert_eq!(human_title("15868dd2"), "15868dd2");
    }

    #[test]
    fn a_derived_deliverable_carries_the_tidied_title() {
        // Through the real path, not just the helper: the tidy has to be
        // wired in, and asserting the function alone would pass either way.
        let post = deliverable_post("Bench Paste 15868dd2", "file:///tmp/pastes/15868dd2.png", 0);
        assert_eq!(
            post.surface.expect("a surface").title,
            "Bench Paste",
            "the hash must not reach the rail"
        );
    }
    use serde_json::json;

    const NOW: u64 = 1_758_000_000_000;

    fn assistant(blocks: Value) -> String {
        json!({ "type": "assistant", "message": { "content": blocks } }).to_string()
    }

    fn user(blocks: Value) -> String {
        json!({ "type": "user", "message": { "content": blocks } }).to_string()
    }

    fn ask_block(id: &str) -> Value {
        json!({
            "type": "tool_use", "id": id, "name": "AskUserQuestion",
            "input": { "questions": [{
                "question": "What should the placeholder page actually hold?",
                "header": "Page content",
                "options": [
                    { "label": "Session status page", "description": "What landed, what's left." },
                    { "label": "Drawn decision brief", "description": "SVG figures, annotatable." },
                    { "label": "Delete it", "description": "It was a misfire." }
                ]
            }]}
        })
    }

    #[test]
    fn a_pending_question_becomes_a_waiting_surface() {
        let posts = from_jsonl(&assistant(json!([ask_block("toolu_01ABCDEF")])), NOW);
        assert_eq!(posts.len(), 1);
        let s = posts[0].surface.as_ref().unwrap();
        assert_eq!(s.kind.id(), "question");
        assert!(s.title.starts_with("What should the placeholder"));
        match &s.kind {
            Kind::Question(q) => {
                assert_eq!(q.options.len(), 3);
                assert_eq!(q.options[0].label, "Session status page");
                assert_eq!(
                    q.options[1].what_happens.as_deref(),
                    Some("SVG figures, annotatable.")
                );
                assert_eq!(q.answer, Answered::Waiting);
                assert_eq!(
                    q.cursor,
                    Some(0),
                    "a menu we can drive knows where it starts"
                );
            }
            other => panic!("{}", other.id()),
        }
        assert_eq!(s.subtitle(), "3 options · waiting on you");
    }

    #[test]
    fn a_result_naming_an_option_closes_the_question_with_that_option() {
        let body = format!(
            "{}\n{}",
            assistant(json!([ask_block("toolu_1")])),
            user(json!([{
                "type": "tool_result", "tool_use_id": "toolu_1",
                "content": [{ "type": "text", "text": "Drawn decision brief" }]
            }]))
        );
        let posts = from_jsonl(&body, NOW);
        assert_eq!(posts.len(), 1, "the question is updated, not duplicated");
        match &posts[0].surface.as_ref().unwrap().kind {
            Kind::Question(q) => {
                assert_eq!(q.answer, Answered::Chose(1));
                assert_eq!(q.cursor, None, "an answered menu is not ours to drive");
            }
            other => panic!("{}", other.id()),
        }
    }

    #[test]
    fn a_free_text_answer_keeps_the_words() {
        // The real shape, from the first question this ever derived off a live
        // transcript. The answer was none of the options and was the only
        // interesting thing on the surface.
        let body = format!(
            "{}\n{}",
            assistant(json!([ask_block("toolu_free")])),
            user(json!([{
                "type": "tool_result", "tool_use_id": "toolu_free",
                "content": "The user answered: \"What should the placeholder page actually hold?\"=\"All good - just diagnostics for now\". Read the answers carefully."
            }]))
        );
        let s = from_jsonl(&body, NOW)[0].surface.clone().unwrap();
        match &s.kind {
            Kind::Question(q) => assert_eq!(
                q.answer,
                Answered::Typed("All good - just diagnostics for now".into())
            ),
            other => panic!("{}", other.id()),
        }
        assert_eq!(
            s.subtitle(),
            "answered · All good - just diagnostics for now"
        );
    }

    #[test]
    fn an_answer_line_naming_an_option_still_resolves_to_that_option() {
        let body = format!(
            "{}\n{}",
            assistant(json!([ask_block("toolu_opt")])),
            user(json!([{
                "type": "tool_result", "tool_use_id": "toolu_opt",
                "content": "The user answered: \"Page content\"=\"Drawn decision brief\"."
            }]))
        );
        match &from_jsonl(&body, NOW)[0].surface.as_ref().unwrap().kind {
            Kind::Question(q) => assert_eq!(q.answer, Answered::Chose(1)),
            other => panic!("{}", other.id()),
        }
    }

    /// One label can sit inside another, or inside what a person typed.
    /// Mutation: looking for a label anywhere in the answer fails here.
    #[test]
    fn an_answer_is_the_option_it_is_and_not_one_it_contains() {
        let options: Vec<Choice_> = ["Yes", "Yes, delete it"]
            .iter()
            .map(|l| Choice_ {
                checked: None,
                label: l.to_string(),
                what_happens: None,
            })
            .collect();
        let quoted =
            |a: &str| json!({ "content": format!("The user answered: \"Remove it?\"=\"{a}\".") });
        // Words with quotes of their own are kept whole.
        for said in [
            r#"call it "legacy" instead"#,
            r#""none of these""#,
            r#"the "old" one, not the "new" one"#,
        ] {
            assert_eq!(
                answered_with(&quoted(said), &options),
                Answered::Typed(said.to_string())
            );
        }
        assert_eq!(
            answered_with(&quoted("Yes, delete it"), &options),
            Answered::Chose(1)
        );
        assert_eq!(answered_with(&quoted("Yes"), &options), Answered::Chose(0));
        assert_eq!(
            answered_with(&quoted("Yes, but not the tests"), &options),
            Answered::Typed("Yes, but not the tests".into())
        );
        assert_eq!(
            answered_with(&quoted(" "), &options),
            Answered::ChoseUnknown
        );
        assert_eq!(
            answered_with(&json!({ "content": "They chose Yes, delete it" }), &options),
            Answered::Chose(1),
            "the longest option the prose names"
        );
    }

    #[test]
    fn a_result_naming_nothing_is_answered_unknown_rather_than_option_zero() {
        // A person can reply in prose. Recording that as "they chose the first
        // option" would invent a decision nobody made.
        let body = format!(
            "{}\n{}",
            assistant(json!([ask_block("toolu_2")])),
            user(json!([{
                "type": "tool_result", "tool_use_id": "toolu_2",
                "content": [{ "type": "text", "text": "actually do something else entirely" }]
            }]))
        );
        match &from_jsonl(&body, NOW)[0].surface.as_ref().unwrap().kind {
            Kind::Question(q) => assert_eq!(q.answer, Answered::ChoseUnknown),
            other => panic!("{}", other.id()),
        }
    }

    #[test]
    fn a_result_for_a_different_call_leaves_the_question_waiting() {
        let body = format!(
            "{}\n{}",
            assistant(json!([ask_block("toolu_3")])),
            user(
                json!([{ "type": "tool_result", "tool_use_id": "toolu_OTHER",
                          "content": "ok" }])
            )
        );
        match &from_jsonl(&body, NOW)[0].surface.as_ref().unwrap().kind {
            Kind::Question(q) => assert_eq!(q.answer, Answered::Waiting),
            other => panic!("{}", other.id()),
        }
    }

    #[test]
    fn the_same_transcript_derives_the_same_ids_every_time() {
        // Idempotence is the whole reason derived ids come from the tool-use id
        // rather than from a clock: this runs once a second, forever.
        let body = assistant(json!([ask_block("toolu_stable")]));
        let a = from_jsonl(&body, NOW);
        let b = from_jsonl(&body, NOW + 60_000);
        assert_eq!(a[0].id, b[0].id);
        assert!(a[0].id.as_str().starts_with("ask-"));
    }

    #[test]
    fn a_deliverable_line_becomes_an_artifact() {
        let body = assistant(json!([{
            "type": "text",
            "text": "Here is the thing.\n\nDeliverable: The Workbench — file:///home/parker/Work/reports/x.html\n\nmore prose"
        }]));
        let posts = from_jsonl(&body, NOW);
        assert_eq!(posts.len(), 1);
        let s = posts[0].surface.as_ref().unwrap();
        assert_eq!(s.title, "The Workbench");
        match &s.kind {
            Kind::Artifact(a) => {
                assert_eq!(
                    a.href, "/home/parker/Work/reports/x.html",
                    "file:// is stripped"
                );
                assert_eq!(a.mime.as_deref(), Some("text/html"));
            }
            other => panic!("{}", other.id()),
        }
        assert!(s.actions.contains(&crate::surface::Action::Open));
    }

    #[test]
    fn a_bold_deliverable_with_a_hyphen_also_counts() {
        let body = assistant(json!([{
            "type": "text",
            "text": "**Deliverable:** Quick page - /home/parker/Work/reports/quick.html"
        }]));
        let s = from_jsonl(&body, NOW)[0].surface.clone().unwrap();
        assert_eq!(s.title, "Quick page");
        match s.kind {
            Kind::Artifact(a) => assert_eq!(a.href, "/home/parker/Work/reports/quick.html"),
            other => panic!("{}", other.id()),
        }
    }

    #[test]
    fn only_the_most_recent_deliverable_is_kept() {
        let body = format!(
            "{}\n{}",
            assistant(json!([{ "type": "text", "text": "Deliverable: Old — /tmp/a.html" }])),
            assistant(json!([{ "type": "text", "text": "Deliverable: New — /tmp/b.html" }]))
        );
        let posts = from_jsonl(&body, NOW);
        assert_eq!(posts.len(), 1, "five superseded reports are not five rows");
        assert_eq!(posts[0].surface.as_ref().unwrap().title, "New");
    }

    /// The handover list files a `Deliverable:` line as `said` and an artifact
    /// the agent wrote as `presented`. Both arrive here as derived, so the line
    /// is told apart by its id: a fenced artifact is the agent's own card.
    #[test]
    fn a_deliverable_line_is_told_apart_from_an_artifact_the_agent_fenced() {
        let fence = "```td\n{\"td\":\"0.4\",\"kind\":\"artifact\",\"id\":\"plan\",\
                     \"title\":\"Plan\",\"model\":{\"href\":\"/tmp/plan.html\"}}\n```";
        let body = format!(
            "{}\n{}",
            assistant(json!([{ "type": "text", "text": fence }])),
            assistant(json!([{ "type": "text", "text": "Deliverable: Report — /tmp/r.html" }]))
        );
        let posts = from_jsonl(&body, NOW);
        let line = |id: &str| {
            let post = posts.iter().find(|p| p.id.as_str() == id);
            is_deliverable_line(post.and_then(|p| p.surface.as_ref()).expect(id))
        };
        assert!(!line("plan"), "the agent's own card");
        let printed = posts
            .iter()
            .find(|p| p.id.as_str().starts_with(DELIVERABLE_ID))
            .expect("the line's post");
        assert!(line(printed.id.as_str()), "the printed line");
        // The same id dropped as a file is somebody's card, whatever it is called.
        let mut dropped = printed.surface.clone().expect("a surface");
        dropped.origin = crate::surface::Origin::FileDrop;
        assert!(
            !is_deliverable_line(&dropped),
            "only the window derives one"
        );
    }

    #[test]
    fn a_deliverable_line_with_no_target_is_not_one() {
        let body = assistant(json!([{ "type": "text", "text": "Deliverable: a feeling" }]));
        assert!(from_jsonl(&body, NOW).is_empty());
    }

    #[test]
    fn a_users_own_message_quoting_the_rule_is_not_a_deliverable() {
        // The convention lives in AGENTS.md, which is in every system prompt —
        // so the words "Deliverable:" appear in the transcript far more often
        // than an actual deliverable does. Only assistant prose counts.
        let body = user(json!([{ "type": "text",
            "text": "remember: Deliverable: <label> — file:///path" }]));
        assert!(from_jsonl(&body, NOW).is_empty());
    }

    #[test]
    fn junk_lines_and_partial_json_are_skipped_not_fatal() {
        let body = format!(
            "not json at all\n{{\"type\":\"assis\n{}\n",
            assistant(json!([ask_block("toolu_9")]))
        );
        assert_eq!(from_jsonl(&body, NOW).len(), 1);
    }

    #[test]
    fn an_empty_transcript_derives_nothing() {
        assert!(from_jsonl("", NOW).is_empty());
        assert!(from_jsonl("\n\n", NOW).is_empty());
    }

    #[test]
    fn a_question_with_no_options_is_not_answerable_and_is_skipped() {
        let block = json!({
            "type": "tool_use", "id": "t", "name": "AskUserQuestion",
            "input": { "questions": [{ "question": "open ended?", "options": [] }]}
        });
        assert!(from_jsonl(&assistant(json!([block])), NOW).is_empty());
    }

    #[test]
    fn a_question_and_a_deliverable_in_one_transcript_both_land() {
        let body = format!(
            "{}\n{}",
            assistant(json!([{ "type": "text", "text": "Deliverable: Page — /tmp/p.html" }])),
            assistant(json!([ask_block("toolu_both")]))
        );
        let kinds: Vec<&str> = from_jsonl(&body, NOW)
            .iter()
            .map(|p| p.surface.as_ref().unwrap().kind.id())
            .collect();
        assert!(
            kinds.contains(&"question") && kinds.contains(&"artifact"),
            "{kinds:?}"
        );
    }

    /// **The regression, taken off a live pane rather than imagined.**
    ///
    /// 2026-09-18, the first briefed agent ever asked anything: it answered in
    /// prose and printed a TDSP response as a fenced block, exactly as the
    /// briefing offers, and the bench beside it said `No responses yet`. The
    /// text below is that shape. A transport the catalogue advertises must
    /// actually carry something.
    #[test]
    fn a_td_fence_in_assistant_prose_becomes_a_surface() {
        let text = "Received. If you're testing the workbench feed, this turn should land \
                    as a response card.\n\n```td\n{\"td\":\"0.3\",\"kind\":\"response\",\
                    \"title\":\"Test acknowledged\",\"model\":{\"layman\":\"Got it.\",\
                    \"asks\":[\"which test did you mean?\"]}}\n```\n";
        let posts = from_jsonl(&assistant(json!([{ "type": "text", "text": text }])), NOW);
        assert_eq!(posts.len(), 1, "one fence, one surface");
        let s = posts[0].surface.as_ref().unwrap();
        assert_eq!(s.kind.id(), "response");
        assert_eq!(s.title, "Test acknowledged");
        assert_eq!(
            s.origin,
            crate::surface::Origin::Derived,
            "read from the agent's own record, not claimed by it"
        );
    }

    /// Several responses in one session are a FEED, so all of them land — and a
    /// document re-presented under the same id later is an update, so the later
    /// one wins rather than the first.
    #[test]
    fn every_fence_lands_and_a_repeated_id_takes_its_latest_version() {
        let fence = |id: &str, brief: &str| {
            format!(
                "```td\n{{\"td\":\"0.3\",\"kind\":\"response\",\"id\":\"{id}\",\
                 \"model\":{{\"layman\":\"{brief}\"}}}}\n```"
            )
        };
        let body = format!(
            "{}\n{}\n{}",
            assistant(json!([{ "type": "text", "text": fence("a", "first") }])),
            assistant(json!([{ "type": "text", "text": fence("b", "second") }])),
            assistant(json!([{ "type": "text", "text": fence("a", "first, revised") }]))
        );
        let posts = from_jsonl(&body, NOW);
        assert_eq!(posts.len(), 2, "two ids, whatever the repeat count");
        let a = posts
            .iter()
            .find(|p| p.id.as_str() == "a")
            .expect("id a")
            .surface
            .as_ref()
            .unwrap();
        assert_eq!(a.subtitle(), "first, revised", "the later version stands");
    }

    /// A fence the parser cannot type still lands, carrying the reason — the
    /// same promise the file transport makes. An agent that misspells a kind
    /// must be able to SEE that it misspelled a kind.
    #[test]
    fn a_fence_that_cannot_be_typed_lands_as_unclassified_rather_than_vanishing() {
        let text = "```td\n{\"td\":\"0.3\",\"kind\":\"hologram\",\"title\":\"?\"}\n```";
        let posts = from_jsonl(&assistant(json!([{ "type": "text", "text": text }])), NOW);
        assert_eq!(posts.len(), 1);
        let s = posts[0].surface.as_ref().unwrap();
        assert_eq!(s.kind.id(), "unclassified");
        assert!(s.subtitle().contains("hologram"), "{}", s.subtitle());
    }

    /// Prose that merely TALKS about the protocol is not a surface. The words
    /// appear in every transcript on this machine, because the convention is in
    /// the system prompt — that is exactly why `deliverable_lines` is anchored,
    /// and the fence reader needs the same discipline.
    #[test]
    fn prose_about_fences_is_not_a_fence() {
        for text in [
            "Write it inside a fenced td block and it will land on the bench.",
            "```json\n{\"td\":\"0.3\",\"kind\":\"response\"}\n```",
            "```tdx\n{\"td\":\"0.3\",\"kind\":\"response\"}\n```",
            "```td\n{\"td\":\"0.3\",\"kind\":\"response\",\"model\":{\"layman\":\"unclosed\"}}",
        ] {
            assert!(
                from_jsonl(&assistant(json!([{ "type": "text", "text": text }])), NOW).is_empty(),
                "matched prose: {text}"
            );
        }
    }

    /// A fence in a USER turn is content, not the agent speaking. Parker pastes
    /// protocol examples into agents constantly; every one of them would
    /// otherwise become a card on the bench of whoever he pasted it to.
    #[test]
    fn a_fence_the_user_typed_is_not_the_agent_presenting() {
        let text =
            "```td\n{\"td\":\"0.3\",\"kind\":\"response\",\"model\":{\"layman\":\"x\"}}\n```";
        let line = serde_json::to_string(&json!({
            "type": "user",
            "message": { "content": [{ "type": "text", "text": text }] }
        }))
        .unwrap();
        assert!(from_jsonl(&line, NOW).is_empty());
    }
}
