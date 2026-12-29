//! Read-only transcript tailer for the MCP event feed.
//!
//! An agent pane already points at its own conversation transcript on disk (the
//! claude/codex JSONL that `session` is lifted from). This module reads the tail
//! of that file and pulls out the *structured* tool calls — the reliable event
//! source the design picked over scraping the rendered screen.
//!
//! Everything here is std + serde_json, no gpui and no PTY, so it is pure I/O
//! and unit-tested against fixture transcripts. It only ever *reads*.

use crate::mcp::ToolEvent;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

/// Cap each read to the final chunk of a transcript — a long conversation can
/// be many MB, but the recent tool calls are always at the end.
const TAIL_BYTES: u64 = 256 * 1024;

/// How far back a read goes to find one whole line.
const TAIL_MOST: u64 = 64 * TAIL_BYTES;

// `transcript_for(mode, cwd, session, home)` used to live here — one pane in,
// one transcript out. Deleted with the fallback it fronted: a pane's
// conversation is not a fact about that pane alone, because two panes may not
// hold one, and asking one at a time is what let them (#564).
//
// [`crate::paneident::certain`] is the way to ask now: the whole window in, the
// evidenced bindings out, and silence for the panes it cannot place.

/// The last `limit` structured tool-call events from a transcript JSONL, oldest
/// first. Tolerant: an unparseable or irrelevant line is skipped, never fatal;
/// a missing file yields an empty vec.
pub fn tail_tool_events(path: &Path, limit: usize) -> Vec<ToolEvent> {
    let body = read_tail(path).unwrap_or_default();
    let mut events: Vec<ToolEvent> = body.lines().flat_map(parse_line).collect();
    let n = events.len();
    if n > limit {
        events.drain(0..n - limit);
    }
    events
}

/// The tail of a transcript, for a second reader.
///
/// [`crate::derive`] wants exactly the bytes this module already knows how to
/// read — same cap, same partial-line handling — and a second copy of that
/// logic is how the two would come to disagree about where a line starts.
pub fn read_tail_public(path: &Path) -> Option<String> {
    read_tail(path).ok()
}

/// Read only the final `TAIL_BYTES` of the file, dropping the leading partial
/// line if we seeked into the middle of one. When one line is longer than
/// that (a picture an agent read, a large file it printed), nothing whole is
/// left, so the read reaches further back, up to `TAIL_MOST`.
fn read_tail(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut want = TAIL_BYTES;
    loop {
        let start = len.saturating_sub(want);
        f.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        if start == 0 {
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
        let whole = buf.iter().position(|&b| b == b'\n').map(|nl| nl + 1);
        match whole {
            Some(at) if at < buf.len() => {
                return Ok(String::from_utf8_lossy(&buf[at..]).into_owned());
            }
            _ if want < TAIL_MOST => want *= 4,
            _ => return Ok(String::new()),
        }
    }
}

/// Parse one JSONL line into zero or more tool events. Handles both the Claude
/// Code shape (assistant turn carrying `tool_use` content blocks) and the Codex
/// rollout shape (a `function_call` response item, nested or flat).
fn parse_line(line: &str) -> Vec<ToolEvent> {
    let line = line.trim();
    if line.is_empty() {
        return vec![];
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return vec![];
    };
    let ts = v
        .get("timestamp")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    // Claude Code: assistant turn, one event per tool_use content block.
    if v.get("type").and_then(Value::as_str) == Some("assistant") {
        if let Some(content) = v.pointer("/message/content").and_then(Value::as_array) {
            let evs: Vec<ToolEvent> = content
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                .map(|b| ToolEvent {
                    ts: ts.clone(),
                    tool: b
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                        .to_string(),
                    summary: summarize(b.get("input").unwrap_or(&Value::Null)),
                })
                .collect();
            if !evs.is_empty() {
                return evs;
            }
        }
    }

    // Codex: a tool call, either under `payload` or at the top level.
    //
    // TWO SHAPES, and the second one is why this ever missed. Codex wrote
    // `function_call` with a JSON-string `arguments`; current Codex writes
    // `custom_tool_call` with a raw-string `input` (the sandboxed script it is
    // about to run, not JSON at all). Matching only the older name meant every
    // Codex pane reported no tool activity whatsoever — silently, because an
    // empty event list is also what a fresh transcript looks like.
    let is_call = |t: Option<&str>| matches!(t, Some("function_call") | Some("custom_tool_call"));
    let call = v
        .pointer("/payload")
        .filter(|p| is_call(p.get("type").and_then(Value::as_str)))
        .or_else(|| is_call(v.get("type").and_then(Value::as_str)).then_some(&v));
    if let Some(call) = call {
        let tool = call
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string();
        let summary = match (call.get("arguments"), call.get("input")) {
            // `function_call` stores arguments as a JSON *string* — parse for a gist.
            (Some(Value::String(s)), _) => {
                summarize(&serde_json::from_str(s).unwrap_or(Value::Null))
            }
            (Some(other), _) => summarize(other),
            // `custom_tool_call` stores the raw script; the first line is the gist.
            (None, Some(Value::String(s))) => clip(s.lines().next().unwrap_or("")),
            (None, Some(other)) => summarize(other),
            (None, None) => String::new(),
        };
        return vec![ToolEvent { ts, tool, summary }];
    }
    vec![]
}

/// A short, single-line gist of a tool's input — prefer the human-meaningful
/// key (the command run, the file touched, the pattern searched), else the
/// compact JSON. Always whitespace-collapsed and length-bounded.
pub(crate) fn summarize(input: &Value) -> String {
    clip(&subject(input))
}

/// What a tool's input names, whole: the human-meaningful key [`summarize`]
/// prefers, else the compact JSON — as written, newlines and all, for a reader
/// that shows a call in full.
pub(crate) fn subject(input: &Value) -> String {
    match input {
        Value::Object(m) => {
            for k in [
                "command",
                "file_path",
                "path",
                "pattern",
                "query",
                "url",
                "description",
            ] {
                if let Some(s) = m.get(k).and_then(Value::as_str) {
                    return s.to_string();
                }
            }
            // Codex `shell` passes command as an argv array.
            if let Some(arr) = m.get("command").and_then(Value::as_array) {
                return arr
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            serde_json::to_string(input).unwrap_or_default()
        }
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Collapse whitespace to single spaces and cap at 120 chars (so one event is
/// one readable line, never a multi-line scrollback dump).
fn clip(s: &str) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 120 {
        one.chars().take(117).collect::<String>() + "…"
    } else {
        one
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One picture an agent read is a line of several megabytes. The calls
    /// before it are still the newest ones there are.
    #[test]
    fn a_last_line_longer_than_one_read_does_not_hide_the_calls_before_it() {
        let dir = crate::testsync::Scratch::new("long-line");
        let path = dir.join("t.jsonl");
        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{}}]}}"#;
        let long = "x".repeat(TAIL_BYTES as usize * 3);
        for end in ["", "\n"] {
            let body = format!("{call}\n{{\"type\":\"user\",\"data\":\"{long}\"}}{end}");
            std::fs::write(&path, body).unwrap();
            let names: Vec<_> = tail_tool_events(&path, 5)
                .into_iter()
                .map(|e| e.tool)
                .collect();
            assert_eq!(names, ["Read"], "ending {end:?}");
        }
    }

    fn write_tmp(name: &str, body: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("td-tail-{}-{name}", std::process::id()));
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn claude_assistant_line_yields_one_event_per_tool_use() {
        let line = r#"{"type":"assistant","timestamp":"2026-06-18T10:00:00Z","message":{"role":"assistant","content":[{"type":"text","text":"hi"},{"type":"tool_use","name":"Bash","input":{"command":"ls -la /tmp"}},{"type":"tool_use","name":"Edit","input":{"file_path":"src/main.rs"}}]}}"#;
        let p = write_tmp("claude.jsonl", &format!("{line}\n"));
        let evs = tail_tool_events(&p, 10);
        std::fs::remove_file(&p).ok();
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].tool, "Bash");
        assert_eq!(evs[0].summary, "ls -la /tmp");
        assert_eq!(evs[0].ts, "2026-06-18T10:00:00Z");
        assert_eq!(evs[1].tool, "Edit");
        assert_eq!(evs[1].summary, "src/main.rs");
    }

    #[test]
    fn user_and_text_only_lines_are_ignored() {
        let body = concat!(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"thinking"}]}}"#,
            "\n",
        );
        let p = write_tmp("noise.jsonl", body);
        let evs = tail_tool_events(&p, 10);
        std::fs::remove_file(&p).ok();
        assert!(evs.is_empty(), "no tool_use blocks ⇒ no events");
    }

    #[test]
    fn codex_function_call_payload_is_parsed() {
        let line = r#"{"timestamp":"2026-06-18T11:00:00Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"git\",\"status\"]}"}}"#;
        let p = write_tmp("codex.jsonl", &format!("{line}\n"));
        let evs = tail_tool_events(&p, 10);
        std::fs::remove_file(&p).ok();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].tool, "shell");
        assert_eq!(evs[0].summary, "git status");
    }

    /// The shape current Codex actually writes, copied from a real rollout on
    /// this machine: `custom_tool_call`, with the script in `input` as a raw
    /// string rather than JSON `arguments`. Matching only `function_call` made
    /// every Codex pane look like it had never called a tool (issue #255).
    #[test]
    fn codex_custom_tool_call_payload_is_parsed() {
        let line = r#"{"timestamp":"2026-08-31T14:47:51.992Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"call_7yby","name":"exec","input":"const r = await tools.web__run({q:\"kelowna\"});\ntext(r)\n"}}"#;
        let p = write_tmp("codex-custom.jsonl", &format!("{line}\n"));
        let evs = tail_tool_events(&p, 10);
        std::fs::remove_file(&p).ok();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].tool, "exec");
        assert_eq!(
            evs[0].summary, "const r = await tools.web__run({q:\"kelowna\"});",
            "the gist is the first line of the script, not the whole thing"
        );
    }

    #[test]
    fn unparseable_lines_are_skipped_not_fatal() {
        let body = concat!(
            "not json\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"a.txt"}}]}}"#,
            "\n",
            "{ broken\n",
        );
        let p = write_tmp("mixed.jsonl", body);
        let evs = tail_tool_events(&p, 10);
        std::fs::remove_file(&p).ok();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].tool, "Read");
    }

    #[test]
    fn limit_keeps_only_the_most_recent() {
        let mut body = String::new();
        for i in 0..5 {
            body.push_str(&format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"Bash","input":{{"command":"echo {i}"}}}}]}}}}"#
            ));
            body.push('\n');
        }
        let p = write_tmp("many.jsonl", &body);
        let evs = tail_tool_events(&p, 2);
        std::fs::remove_file(&p).ok();
        assert_eq!(evs.len(), 2, "truncated to the last 2");
        assert_eq!(evs[0].summary, "echo 3");
        assert_eq!(evs[1].summary, "echo 4");
    }

    #[test]
    fn long_command_is_clipped_to_one_line() {
        let long = "x ".repeat(200);
        let line = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"Bash","input":{{"command":"{long}"}}}}]}}}}"#
        );
        let p = write_tmp("long.jsonl", &format!("{line}\n"));
        let evs = tail_tool_events(&p, 10);
        std::fs::remove_file(&p).ok();
        assert_eq!(evs.len(), 1);
        assert!(evs[0].summary.chars().count() <= 120);
        assert!(!evs[0].summary.contains('\n'));
    }

    #[test]
    fn missing_file_is_empty_not_an_error() {
        let evs = tail_tool_events(Path::new("/no/such/transcript.jsonl"), 10);
        assert!(evs.is_empty());
    }

    /// `transcript_for_only_resolves_agents_with_a_cwd` lived here. Its subject
    /// is gone; the same two refusals are asserted against the resolver that
    /// replaced it, in `paneident`.
    #[test]
    fn a_shell_and_a_cwdless_pane_still_resolve_to_nothing() {
        let home = Path::new("/nonexistent");
        let facts = vec![
            crate::paneident::PaneFacts {
                shell_pid: 1,
                mode: "SHELL".into(),
                cwd: Some("/tmp".into()),
                resume: None,
            },
            crate::paneident::PaneFacts {
                shell_pid: 2,
                mode: "CLAUDE".into(),
                cwd: None,
                resume: None,
            },
        ];
        assert!(crate::paneident::certain(&facts, home).is_empty());
    }
}
