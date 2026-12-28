//! The tombstone manifest: agents that once had a session on disk but are no
//! longer in any live pane — and the command to resurrect each.
//!
//! Read-only discovery: it scans the agents' own transcript stores
//! (`~/.claude/projects/<slug>/<id>.jsonl`, `~/.codex/sessions/**/rollout-*.jsonl`)
//! and subtracts the session ids of the currently-open panes. The only side
//! effect of the whole feature is spawning a fresh pane that *resumes* a dead
//! conversation — the same restore path the app already uses; it never writes to
//! a live PTY. std-only, like [`crate::session`], so the scan stays testable.

use crate::session;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AgentKind {
    Claude,
    Codex,
}

impl AgentKind {
    pub fn label(self) -> &'static str {
        match self {
            AgentKind::Claude => "CLAUDE",
            AgentKind::Codex => "CODEX",
        }
    }
}

/// One recoverable (dead) agent: a transcript with no matching live pane.
#[derive(Clone, Debug)]
pub struct DeadAgent {
    pub kind: AgentKind,
    pub session_id: String,
    pub cwd: Option<String>,
    /// the command to type into a fresh shell to resume it.
    pub resume_cmd: String,
    /// first user task / summary line from the transcript, if recoverable.
    pub summary: Option<String>,
    /// pre-formatted "how long ago" for the manifest.
    pub age: String,
    pub bytes: u64,
}

/// Scan the agents' on-disk session stores for transcripts whose session id is
/// NOT in `live` (the resume ids of the currently-open panes). Newest first,
/// capped at `limit`. `home` is the user's home dir.
///
/// Two passes on purpose: a cheap metadata pass over *every* transcript (there
/// can be thousands), then transcript-head reads for only the `limit` newest —
/// so a big history never makes opening the manifest slow.
pub fn scan_dead(live: &HashSet<String>, home: &Path, limit: usize) -> Vec<DeadAgent> {
    // (kind, session_id, path, mtime, bytes) — metadata only, no content reads.
    let mut cand: Vec<(AgentKind, String, PathBuf, SystemTime, u64)> = Vec::new();

    // Claude: ~/.claude/projects/<slug>/<id>.jsonl  (the file stem IS the id)
    if let Ok(dirs) = std::fs::read_dir(home.join(".claude/projects")) {
        for d in dirs.flatten() {
            let dir = d.path();
            if !dir.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for f in files.flatten() {
                let fp = f.path();
                if fp.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(id) = fp.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                    continue;
                };
                if !session::safe_resume_id(&id) || live.contains(&id) {
                    continue;
                }
                let (mtime, bytes) = meta(&fp);
                cand.push((AgentKind::Claude, id, fp, mtime, bytes));
            }
        }
    }

    // Codex: ~/.codex/sessions/**/rollout-<ts>-<uuid>.jsonl
    let mut rollouts: Vec<PathBuf> = Vec::new();
    session::collect_jsonl(&home.join(".codex/sessions"), &mut rollouts, 4);
    for fp in rollouts {
        let Some(id) = session::rollout_uuid(&fp) else {
            continue;
        };
        if !session::safe_resume_id(&id) || live.contains(&id) {
            continue;
        }
        let (mtime, bytes) = meta(&fp);
        cand.push((AgentKind::Codex, id, fp, mtime, bytes));
    }

    cand.sort_by_key(|c| std::cmp::Reverse(c.3)); // newest first
    cand.truncate(limit);

    let now = SystemTime::now();
    cand.into_iter()
        .map(|(kind, id, path, mtime, bytes)| {
            let head = read_head(&path, 16 * 1024);
            let cwd = json_str(&head, "cwd");
            let summary = json_str(&head, "summary")
                .or_else(|| json_str(&head, "content"))
                .or_else(|| json_str(&head, "text"))
                .map(|s| clip(&s, 96));
            let resume_cmd = match kind {
                AgentKind::Claude => format!("claude --resume {id}"),
                AgentKind::Codex => format!("codex resume {id}"),
            };
            DeadAgent {
                kind,
                session_id: id,
                cwd,
                resume_cmd,
                summary,
                age: fmt_age(now, mtime),
                bytes,
            }
        })
        .collect()
}

/// What the recovery screen shows, once it has been looked for.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub dead: Vec<DeadAgent>,
    /// Whether a plugin offers to harvest one of them.
    pub can_harvest: bool,
}

/// Look for the agents that can be brought back: every conversation on disk
/// that no process on this machine has open. `live` is what this window knows
/// to be running or asleep in its own panes; the rest is asked of the machine,
/// because an agent at work in another window is not dead, and bringing it
/// back would put two of it on one conversation. Reads a thousand files or
/// more, so never on the window's thread.
pub fn look(mut live: HashSet<String>, home: &Path) -> Found {
    live.extend(crate::agentrest_io::open_conversations(home));
    Found {
        dead: scan_dead(&live, home, 80),
        can_harvest: crate::plugins::discover(home)
            .iter()
            .any(|m| m.action_for("graveyard").is_some()),
    }
}

/// Made-up agents for a photograph (`TD_GRAVEYARD_DEMO`), never anybody's.
pub fn demo() -> Found {
    let made = |kind, sid: &str, cwd: &str, summary: &str, age: &str, kb: u64| DeadAgent {
        kind,
        session_id: sid.into(),
        cwd: Some(cwd.into()),
        resume_cmd: String::new(),
        summary: Some(summary.into()),
        age: age.into(),
        bytes: kb * 1024,
    };
    Found {
        dead: vec![
            made(
                AgentKind::Claude,
                "a1b2c3d4",
                "~/aurora/web",
                "Wire up the onboarding flow and its tests",
                "4d ago",
                226,
            ),
            made(
                AgentKind::Codex,
                "e5f6a7b8",
                "~/aurora/api",
                "Refactor the billing service into modules",
                "2d ago",
                512,
            ),
            made(
                AgentKind::Claude,
                "c9d0e1f2",
                "~/borealis/ml",
                "Tune the ranking model hyperparameters",
                "6h ago",
                98,
            ),
        ],
        can_harvest: true,
    }
}

fn meta(p: &Path) -> (SystemTime, u64) {
    std::fs::metadata(p)
        .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()))
        .unwrap_or((SystemTime::UNIX_EPOCH, 0))
}

fn read_head(p: &Path, max: usize) -> String {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(p) else {
        return String::new();
    };
    let mut buf = vec![0u8; max];
    let n = f.read(&mut buf).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// First plain-string value of `"key":"..."` in `s` (minimal escape handling).
/// Returns None when the key is absent or its value isn't a JSON string (e.g.
/// `"content":[…]`), so an object/array value never gets mis-parsed.
///
/// Whitespace around the colon is allowed. It used to be a literal
/// `"key":"` match, which is the shape a compact writer emits and NOT the shape
/// any pretty-printer does — so a perfectly valid ledger entry written as
/// `{"session_id": "…"}` parsed as *no session id at all*, silently, and the
/// reader fell through to its forensic rungs as though the file were not there.
/// Found by writing one by hand.
pub(crate) fn json_str(s: &str, key: &str) -> Option<String> {
    let at = s.find(&format!("\"{key}\""))? + key.len() + 2;
    let value = s
        .get(at..)?
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    let mut out = String::new();
    let mut it = value.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                if let Some(n) = it.next() {
                    out.push(match n {
                        'n' | 't' | 'r' => ' ',
                        '"' => '"',
                        '\\' => '\\',
                        '/' => '/',
                        o => o,
                    });
                }
            }
            '"' => return Some(out),
            _ => out.push(c),
        }
    }
    Some(out)
}

/// Collapse whitespace and clip to `n` chars with an ellipsis.
fn clip(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > n {
        format!("{}\u{2026}", s.chars().take(n - 1).collect::<String>())
    } else {
        s
    }
}

/// How long ago a transcript was last written, as the dashboard row says it.
/// Only ever drawn, so it is written in the reader's language at the scan; a
/// language switch shows on the next scan.
fn fmt_age(now: SystemTime, then: SystemTime) -> String {
    fmt_age_in(crate::lang::current(), now, then)
}

fn fmt_age_in(l: crate::lang::Lang, now: SystemTime, then: SystemTime) -> String {
    let t = &l.strings().parts;
    let secs = now.duration_since(then).map(|d| d.as_secs()).unwrap_or(0);
    let (template, name, n) = if secs < 90 {
        (t.recover_age_s, "secs", secs)
    } else if secs < 5400 {
        (t.recover_age_m, "mins", secs / 60)
    } else if secs < 172_800 {
        (t.recover_age_h, "hours", secs / 3600)
    } else {
        (t.recover_age_d, "days", secs / 86_400)
    };
    crate::lang::fill(template, &[(name, &n.to_string())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_str_pulls_plain_values_only() {
        let line =
            r#"{"cwd":"/home/x/proj","type":"user","content":"refactor the parser","arr":[1,2]}"#;
        assert_eq!(json_str(line, "cwd").as_deref(), Some("/home/x/proj"));
        assert_eq!(
            json_str(line, "content").as_deref(),
            Some("refactor the parser")
        );
        // a non-string value is not mis-parsed as a string
        assert_eq!(json_str(line, "arr"), None);
        assert_eq!(json_str(line, "missing"), None);
    }

    /// A pretty-printed entry is still JSON, and the ledger reader is the caller
    /// that made this matter: a hand-written `{"session_id": "…"}` parsed as an
    /// absent id, so a pane that HAD named its session fell through to the
    /// forensic rungs — and looked, from the outside, exactly like a pane that
    /// had said nothing at all.
    #[test]
    fn a_space_after_the_colon_is_still_a_value() {
        assert_eq!(
            json_str(r#"{"session_id": "abc-123", "pid": 42}"#, "session_id").as_deref(),
            Some("abc-123")
        );
        assert_eq!(
            json_str("{\n  \"cwd\" : \"/home/x\"\n}", "cwd").as_deref(),
            Some("/home/x")
        );
        // Still not a string value, however it is spaced.
        assert_eq!(json_str(r#"{"arr" : [1,2]}"#, "arr"), None);
        assert_eq!(json_str(r#"{"n": 7}"#, "n"), None);
    }

    #[test]
    fn json_str_unescapes_minimally() {
        let line = r#"{"cwd":"/a/b","content":"line one\nline two \"quoted\""}"#;
        assert_eq!(
            json_str(line, "content").as_deref(),
            Some("line one line two \"quoted\"")
        );
    }

    #[test]
    fn clip_collapses_and_truncates() {
        assert_eq!(clip("  a   b\tc ", 10), "a b c");
        assert_eq!(clip("abcdefghij", 5), "abcd\u{2026}");
    }

    #[test]
    fn fmt_age_buckets() {
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let ago = |s: u64| fmt_age(now, now - std::time::Duration::from_secs(s));
        assert_eq!(ago(30), "30s ago");
        assert_eq!(ago(600), "10m ago");
        assert_eq!(ago(7200), "2h ago");
        assert_eq!(ago(200_000), "2d ago");
    }

    #[test]
    fn scan_finds_dead_skips_live() {
        let tmp = std::env::temp_dir().join(format!("td-recover-{}", std::process::id()));
        let proj = tmp.join(".claude/projects").join("-home-x-proj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("aaaadead-1111-2222-3333-444455556666.jsonl"),
            r#"{"cwd":"/home/x/proj","content":"the dead task"}"#,
        )
        .unwrap();
        std::fs::write(
            proj.join("bbbblive-1111-2222-3333-444455556666.jsonl"),
            r#"{"cwd":"/home/x/proj","content":"the live task"}"#,
        )
        .unwrap();

        let mut live = HashSet::new();
        live.insert("bbbblive-1111-2222-3333-444455556666".to_string());

        // One more is at work in another window: this test stands in for it.
        let said = tmp.join(".claude/sessions");
        std::fs::create_dir_all(&said).unwrap();
        let (me, id) = (std::process::id(), "ccccelse-1111-2222-3333-444455556666");
        std::fs::write(
            said.join(format!("{me}.json")),
            format!(r#"{{"pid":{me},"sessionId":"{id}"}}"#),
        )
        .unwrap();
        std::fs::write(proj.join(format!("{id}.jsonl")), "{}").unwrap();

        let dead = look(live, &tmp).dead;
        assert_eq!(dead.len(), 1, "only the dead session is listed");
        let a = &dead[0];
        assert_eq!(a.kind, AgentKind::Claude);
        assert_eq!(a.session_id, "aaaadead-1111-2222-3333-444455556666");
        assert_eq!(a.cwd.as_deref(), Some("/home/x/proj"));
        assert_eq!(a.summary.as_deref(), Some("the dead task"));
        assert_eq!(
            a.resume_cmd,
            "claude --resume aaaadead-1111-2222-3333-444455556666"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }
}
