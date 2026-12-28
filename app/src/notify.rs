//! Agent-finished system notifications, omarchy-shaped.
//!
//! When an agent pane rings while you are NOT looking at it, TD posts a desktop
//! notification — `tab → pane` as the title, a recap of the agent's last words
//! as the body — through `notify-send`, which omarchy's Quickshell daemon
//! renders (its capabilities include `actions`). Clicking the notification
//! invokes the `default` action; `notify-send` then prints the action name and
//! exits, the workspace sees it and ZIPS there: focuses this TD window via the
//! Hyprland socket, activates the tab, focuses the pane.
//!
//! The recap comes from the agent's own transcript (Claude Code's JSONL — the
//! last assistant message), because the grid under the status line is a poor
//! summary of a finished turn. Panes without a resolvable transcript fall back
//! to their last non-empty rows.
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use futures::channel::oneshot;

/// Max bytes of transcript tail to scan for the last assistant message. Turns
/// are appended, so the last assistant entry lives at the end; 256KB spans even
/// a verbose multi-block reply.
const TAIL: u64 = 256 * 1024;

/// The last assistant utterance in a Claude Code transcript, recap-trimmed.
pub fn recap_from_transcript(path: &Path) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    // A mid-line seek can open on a torn line; the line iterator just yields a
    // JSON fragment that fails to parse, which is the behaviour we want anyway.
    // It can open inside a letter too, which must cost that line and no more.
    last_assistant_text(&String::from_utf8_lossy(&buf)).map(|t| trim_recap(&t, 220))
}

/// The text of the LAST assistant message in a chunk of Claude Code JSONL.
/// Concatenates the entry's `text` content blocks (tool_use blocks carry no
/// prose); skips entries of any other type. Pure, so the parse is testable.
pub fn last_assistant_text(jsonl: &str) -> Option<String> {
    for line in jsonl.lines().rev() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["type"].as_str() != Some("assistant") {
            continue;
        }
        let mut out = String::new();
        if let Some(blocks) = v["message"]["content"].as_array() {
            for b in blocks {
                if b["type"].as_str() == Some("text") {
                    if let Some(t) = b["text"].as_str() {
                        if !out.is_empty() {
                            out.push(' ');
                        }
                        out.push_str(t);
                    }
                }
            }
        }
        if !out.trim().is_empty() {
            return Some(out);
        }
        // an assistant entry that was pure tool_use: keep walking back
    }
    None
}

/// Squash a recap for a one-line-ish notification body: collapse all
/// whitespace, drop markdown heading/emphasis clutter, cap at `max` chars on a
/// char boundary with an ellipsis.
pub fn trim_recap(s: &str, max: usize) -> String {
    let mut flat = String::with_capacity(s.len().min(max * 2));
    let mut last_ws = true;
    for ch in s.chars() {
        let ch = if ch.is_whitespace() { ' ' } else { ch };
        if ch == ' ' {
            if last_ws {
                continue;
            }
            last_ws = true;
        } else {
            last_ws = false;
        }
        if !matches!(ch, '#' | '*' | '`') {
            flat.push(ch);
        }
    }
    let flat = flat.trim();
    if flat.chars().count() <= max {
        return flat.to_string();
    }
    let cut: String = flat.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

/// What a click on the notification does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Click {
    /// Nothing: it is only told.
    Nothing,
    /// The window comes forward with the pane it is about. `-A default=…` makes
    /// the daemon offer a default action; when the user clicks, notify-send
    /// prints `default` on stdout and exits — that is the click-to-zip signal.
    /// Until then, or until the notification goes, notify-send waits.
    Jumps,
}

/// The `notify-send` argv (after the program name). Pure for tests; the caller
/// appends nothing.
pub fn notify_args(title: &str, body: &str, click: Click) -> Vec<String> {
    let mut args: Vec<String> = ["-a", "Terminal Delight", "-i", "utilities-terminal"]
        .map(String::from)
        .into();
    args.extend(["-t".into(), "12000".into()]);
    if click == Click::Jumps {
        let jump = crate::lang::current().strings().parts.notify_action_jump;
        args.extend(["-A".into(), format!("default={jump}")]);
    }
    args.extend(["--".into(), title.into(), body.into()]);
    args
}

/// Tell the desktop, and wait for nothing.
pub fn tell(title: &str, body: &str) {
    let _ = crate::session::spawn_and_reap(
        Command::new("notify-send")
            .args(notify_args(title, body, Click::Nothing))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
}

/// The notifications whose click is still being waited for, oldest first.
///
/// How long one waits is the desktop's decision. Some close a notification after
/// a few seconds and some keep it until a person dismisses it, so there is one
/// more for every turn that ends while they are away. Each costs a process and a
/// thread of its own; past `room` the oldest is let go, and stays on screen as a
/// notification that does nothing when clicked.
pub struct Waiting {
    room: usize,
    open: Mutex<VecDeque<Arc<Mutex<Child>>>>,
}

/// This window's.
pub static WAITING: Waiting = Waiting::new(32);

impl Waiting {
    const fn new(room: usize) -> Self {
        Self {
            room,
            open: Mutex::new(VecDeque::new()),
        }
    }

    /// Run a `notify-send` that offers an action and say whether it was clicked.
    /// `None` means it could not be shown. The caller waits without holding one
    /// of the window's few worker threads.
    pub fn ask(&'static self, cmd: &mut Command) -> Option<oneshot::Receiver<bool>> {
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut said = child.stdout.take()?;
        let child = Arc::new(Mutex::new(child));
        let old = {
            let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
            open.push_back(child.clone());
            (open.len() > self.room).then(|| open.pop_front()).flatten()
        };
        if let Some(old) = old {
            let _ = old.lock().unwrap_or_else(|e| e.into_inner()).kill();
        }
        let (clicked, answer) = oneshot::channel();
        let _ = std::thread::Builder::new()
            .name("td-notice".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                // Its output ends when it does, so the process is not locked
                // while it is waited for and can still be let go.
                let mut out = String::new();
                let _ = said.read_to_string(&mut out);
                let _ = child.lock().unwrap_or_else(|e| e.into_inner()).wait();
                self.open
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|c| !Arc::ptr_eq(c, &child));
                let _ = clicked.send(out.contains("default"));
            });
        Some(answer)
    }
}

/// The notification title: `tab → pane`, Parker's juggling format — which tab
/// group to look at, then which pane inside it.
pub fn notify_title(tab: &str, pane: &str) -> String {
    format!("{tab} → {pane}")
}

/// Flavour the title with WHY the agent stopped, matching the tab glyphs:
/// ❓ it needs a human (a prompt is up — outranks everything: the turn is not
/// over, it's yours), ❌ it hit a wall (error banner at ring time), ✅ a clean
/// finish. The glyph leads so the toast is scannable from across the room.
pub fn flavor_title(base: &str, needs_input: bool, blocked: bool) -> String {
    let t = &crate::lang::current().strings().parts;
    if needs_input {
        crate::lang::fill(t.notify_title_your_move, &[("base", base)])
    } else if blocked {
        crate::lang::fill(t.notify_title_blocked, &[("base", base)])
    } else {
        format!("✅ {base}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"type":"user","message":{"content":[{"type":"text","text":"do the thing"}]}}
{"type":"assistant","message":{"content":[{"type":"text","text":"Working on it."}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{}}]}}
{"type":"assistant","message":{"content":[{"type":"text","text":"Done — merged #223"},{"type":"text","text":"and deployed."}]}}
{"type":"user","message":{"content":[{"type":"text","text":"ty"}]}}"#;

    /// The recap is the LAST assistant prose — not the first, not the user's
    /// message, and a trailing pure-tool_use assistant entry doesn't blank it.
    #[test]
    fn recap_takes_the_last_assistant_prose() {
        let t = last_assistant_text(SAMPLE).unwrap();
        assert_eq!(t, "Done — merged #223 and deployed.");
        // a torn first line (mid-seek) parses as garbage and is skipped
        let torn = format!("ge\":{{\"content\":[]}}}}\n{SAMPLE}");
        assert_eq!(last_assistant_text(&torn).unwrap(), t);
        assert_eq!(last_assistant_text("{\"type\":\"user\"}"), None);
    }

    #[test]
    fn recap_trim_flattens_and_caps() {
        let s = "## Big\n\n*win*:  the   `thing`\nshipped";
        assert_eq!(trim_recap(s, 220), "Big win: the thing shipped");
        let long = "x".repeat(300);
        let t = trim_recap(&long, 220);
        assert_eq!(t.chars().count(), 221); // 220 + ellipsis
        assert!(t.ends_with('…'));
    }

    /// The argv shape notify-send needs: an action named `default` (that is the
    /// name mako/Quickshell invoke on a plain click), title and body last,
    /// behind a `--` so a title starting with `-` can't read as a flag.
    #[test]
    fn notify_args_carry_the_default_action() {
        let a = notify_args("TD → CLAUDE", "done", Click::Jumps);
        let i = a.iter().position(|s| s == "-A").unwrap();
        assert_eq!(a[i + 1], "default=Jump to pane");
        assert_eq!(&a[a.len() - 3..], ["--", "TD → CLAUDE", "done"]);
        assert_eq!(notify_title("RESEARCH", "CLAUDE"), "RESEARCH → CLAUDE");
        // One that is only told offers no button that would do nothing.
        let told = notify_args("Layout saving again", "", Click::Nothing);
        assert!(!told.iter().any(|s| s == "-A" || s.contains("default=")));
        assert_eq!(&told[told.len() - 2..], ["Layout saving again", ""]);
    }

    /// A click is told apart from a notification that went by itself, and ones
    /// that nobody answers are let go, oldest first, once there are too many.
    #[test]
    fn unanswered_notifications_are_let_go_past_the_room_for_them() {
        static FEW: Waiting = Waiting::new(2);
        let dir = crate::testsync::Scratch::new("notices");
        let sh = dir.join("sh");
        crate::testsync::copy_program(Path::new("/bin/sh"), &sh);
        let run = |script: &str| {
            let _fork = crate::testsync::forks_and_locks();
            FEW.ask(Command::new(&sh).args(["-c", script]))
                .expect("shown")
        };
        // Bounded, so a notification nobody lets go fails instead of hanging.
        let answers = |mut asked: oneshot::Receiver<bool>, want: bool| {
            crate::testsync::soon(|| asked.try_recv() == Ok(Some(want)))
        };
        assert!(answers(run("echo default"), true), "clicked");
        assert!(answers(run("exit 0"), false), "gone by itself");
        assert!(
            FEW.open.lock().unwrap().is_empty(),
            "both are finished with"
        );

        let never = dir.join("never");
        let c = std::ffi::CString::new(never.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let unanswered = format!("read x < '{}'", never.display());
        let first = run(&unanswered);
        let (mut second, mut third) = (run(&unanswered), run(&unanswered));
        let let_go = answers(first, false);
        let waiting = (second.try_recv(), third.try_recv());
        let kept: Vec<_> = FEW.open.lock().unwrap().iter().cloned().collect();
        for c in &kept {
            let _ = c.lock().unwrap().kill();
        }
        assert!(let_go, "the oldest is let go");
        assert_eq!(waiting, (Ok(None), Ok(None)), "the others still wait");
        assert_eq!(kept.len(), 2, "and only they are kept");
        assert!(answers(second, false) && answers(third, false));
    }

    /// The part of a long transcript that is read can begin inside a letter.
    #[test]
    fn a_recap_survives_a_tail_that_begins_inside_a_letter() {
        let dir = crate::testsync::Scratch::new("recap-tail");
        let last = "\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Done.\"}]}}\n";
        for pad in 0..3 {
            let file = dir.join(format!("{pad}.jsonl"));
            let long = "語".repeat(TAIL as usize / 3 + 10);
            std::fs::write(&file, format!("{long}{}{last}", "x".repeat(pad))).unwrap();
            assert_eq!(
                recap_from_transcript(&file).as_deref(),
                Some("Done."),
                "{pad}"
            );
        }
    }

    /// The stop-reason flavour mirrors the tab glyphs, and needs-input outranks
    /// blocked: a prompt IS the wall, and answering it is the fix.
    #[test]
    fn stop_reason_flavours_the_title() {
        assert_eq!(flavor_title("A → B", false, false), "✅ A → B");
        assert_eq!(flavor_title("A → B", false, true), "❌ A → B — blocked");
        assert_eq!(flavor_title("A → B", true, false), "❓ A → B — your move");
        assert_eq!(flavor_title("A → B", true, true), "❓ A → B — your move");
    }
}
