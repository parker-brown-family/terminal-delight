//! Keep warm: Terminal Delight pings a Claude agent five minutes before its
//! prompt cache would expire, for the hours a person chose, so a conversation
//! they mean to come back to is still cached when they do.
//!
//! Parker, 2026-12-04: *"I'll be coming back to that in five hours after a
//! bunch of stuff runs, or maybe overnight after an overnight run happens, and
//! I would like to ask the agent questions about it."* A cold return writes the
//! whole conversation into the cache again (`crate::cacheclock`); a ping reads
//! it, which costs a fortieth as much per token, and restarts the hour.
//!
//! **This types into a live agent on a timer**, which is what the removed
//! cache keepalive did (`docs/security/terminal-input.md`, "What was removed,
//! and why"). It is back because Parker asked for it — *"it's security concern
//! … But it's something that I'm willing to do because this is for our own
//! purposes"* — and it is not the old mechanism. The ping is a prompt in the
//! window's [`crate::prompt::PromptBook`], typed by the same path an agent's
//! `prompt_agent` uses: only at a recognised rest held for seconds, never into
//! a dialog or a permission prompt, never while the person typed in the last
//! minute, Enter only once the paste shows on screen, and only through
//! `TerminalView::type_prompt`, which refuses a pane marked read-only or
//! off-limits. What differs is who asked: a person, on this pane, by mouse,
//! for at most a day ([`HOURS`]). No MCP verb and no socket line sets it.
//!
//! This file is the policy and none of the terminal: [`step`] decides, from the
//! pane's cache reading and the state of its last ping, whether to wait, ping,
//! take a proof, or stop — and every stop carries its reason, because a
//! keep-warm that quietly stopped is a cold wake nobody expected.

use crate::cacheclock::{self, Life, Reading, State};

/// The lengths offered, in hours, counted from the click.
pub const HOURS: [u64; 5] = [2, 4, 8, 16, 24];

/// How long before the cache would go cold the ping is sent. Parker: *"ping
/// the relevant thread five minutes before the chat goes cold"*.
pub const LEAD_MS: u64 = 5 * 60 * 1000;

/// A ping still waiting this close to the cold moment is given up: typed any
/// later, its call could land on a cold cache, and a ping on a cold cache pays
/// the full rewrite now and every ping after it, where doing nothing pays that
/// rewrite once, when the person returns.
pub const LAST_CHANCE_MS: u64 = 60 * 1000;

/// How long after its Enter a finished ping may go without its call showing
/// in the transcript before keep-warm stops for want of proof. The window
/// reads transcripts once a minute; three passes is plenty.
pub const PROOF_WAIT_MS: u64 = 3 * 60 * 1000;

/// Keep-warm's sender id in the prompt book: Terminal Delight itself, for the
/// pane it is keeping warm. Its own bit, apart from another machine's
/// (`far_floor_view::FAR_SENDER_BASE`, bit 62), so no seat, no line and no
/// pane id can ever be mistaken for it.
pub const SENDER_BASE: u64 = 1 << 61;

pub fn sender(pane: u64) -> u64 {
    SENDER_BASE | (pane & (SENDER_BASE - 1))
}

pub fn is_sender(id: u64) -> bool {
    id & SENDER_BASE != 0 && !crate::far_floor_view::is_far_sender(id)
}

/// The pane `sender` keeps warm.
pub fn pane_of(id: u64) -> u64 {
    id & (SENDER_BASE - 1)
}

/// One pane's keep-warm, as the rest store keeps it across a window restart.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeepWarm {
    /// When the person switched it on, in Unix milliseconds.
    pub started_ms: u64,
    /// When it ends on its own.
    pub until_ms: u64,
    pub hours: u64,
    /// Pings whose call was seen reading the cache warm.
    #[serde(default)]
    pub proved: u32,
    /// When the last proved ping's call was made.
    #[serde(default)]
    pub last_proved_ms: Option<u64>,
    /// The ping in flight, if any: its prompt number in the book. Not kept
    /// across a restart, because the book's prompts are not.
    #[serde(skip)]
    pub ping: Option<u64>,
}

impl KeepWarm {
    pub fn new(now_ms: u64, hours: u64) -> Self {
        Self {
            started_ms: now_ms,
            until_ms: now_ms + hours * 3_600_000,
            hours,
            proved: 0,
            last_proved_ms: None,
            ping: None,
        }
    }

    pub fn left_ms(&self, now_ms: u64) -> u64 {
        self.until_ms.saturating_sub(now_ms)
    }
}

/// What the pane is, as far as keep-warm cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// A Claude Code agent is running in it.
    pub claude: bool,
    pub asleep: bool,
    /// The person has left it open to agents' writes; `type_prompt` refuses
    /// otherwise, so keep-warm could never land.
    pub takes_writes: bool,
}

/// Why keep-warm cannot start on a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    NotClaude,
    Asleep,
    Closed,
    Unmeasured,
    FiveMinutes,
}

/// May a person switch keep-warm on here? A pane that is cold now may: it is
/// armed, and pings start once the next message has warmed it ([`step`]).
pub fn may_start(facts: Facts, reading: &Reading) -> Result<(), Refusal> {
    if !facts.claude {
        return Err(Refusal::NotClaude);
    }
    if facts.asleep {
        return Err(Refusal::Asleep);
    }
    if !facts.takes_writes {
        return Err(Refusal::Closed);
    }
    match reading.life {
        Some(Life::FiveMinutes) => Err(Refusal::FiveMinutes),
        None => Err(Refusal::Unmeasured),
        Some(Life::Hour) => {
            if reading.last().is_none() {
                Err(Refusal::Unmeasured)
            } else {
                Ok(())
            }
        }
    }
}

/// The ping in flight, as the book sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PingSeen {
    /// No ping in flight.
    None,
    /// In the book, not yet typed: `worker` is what the agent is doing.
    Waiting { worker: String },
    /// Typed; the book is waiting for Enter or the reply.
    Typed,
    /// Ended. `entered_ms` is when Enter was pressed, if it was; `failed` the
    /// book's reason when it did not finish.
    Ended {
        entered_ms: Option<u64>,
        failed: Option<String>,
    },
    /// The book no longer knows it (a window restart).
    Lost,
}

/// Why keep-warm stopped on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// The chosen hours ran out.
    Expired { hours: u64 },
    /// A ping's call wrote the conversation again: the cache was already cold.
    WentCold { at_ms: Option<u64> },
    /// A ping could not be typed before the cold moment; `why` is what the
    /// agent was doing.
    Missed { cold_ms: u64, why: String },
    /// A ping was typed but did not finish.
    Failed { why: String },
    /// The cache dropped to five minutes: pings would be every four.
    FiveMinutes,
    /// A person closed the pane to agents' writes.
    Closed,
    /// The agent left, or the pane is no longer Claude.
    Gone,
    /// The ping's call never appeared in the transcript.
    NoProof,
}

/// What the window does for one pane on one keep-warm tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Wait,
    /// Send a ping now.
    Ping,
    /// The last ping's call read the cache warm, at this time: count it and
    /// clear the ping.
    Proved {
        at_ms: u64,
    },
    /// A ping that ended without anything to prove: clear it and carry on.
    Clear,
    /// Stop keeping warm. `withdraw` says the ping still waiting in the book
    /// must be failed first, so it is never typed after the stop.
    Stop {
        why: Stop,
        withdraw: bool,
    },
}

/// One tick's decision for one pane.
pub fn step(kw: &KeepWarm, reading: &Reading, ping: &PingSeen, facts: Facts, now_ms: u64) -> Step {
    let waiting = matches!(ping, PingSeen::Waiting { .. });
    let stop = |why| Step::Stop {
        why,
        withdraw: waiting,
    };
    if !facts.claude || facts.asleep {
        return stop(Stop::Gone);
    }
    if !facts.takes_writes {
        return stop(Stop::Closed);
    }
    if now_ms >= kw.until_ms {
        return stop(Stop::Expired { hours: kw.hours });
    }
    if reading.life == Some(Life::FiveMinutes) {
        return stop(Stop::FiveMinutes);
    }
    let cold_at = reading.cold_at_ms();
    match ping {
        PingSeen::Waiting { worker } => match cold_at {
            Some(cold) if now_ms + LAST_CHANCE_MS >= cold => stop(Stop::Missed {
                cold_ms: cold,
                why: worker.clone(),
            }),
            _ => Step::Wait,
        },
        PingSeen::Typed => Step::Wait,
        PingSeen::Lost => Step::Clear,
        PingSeen::Ended {
            entered_ms: None,
            failed: Some(why),
        } => match cold_at {
            // Failed before it was typed: that is a miss, if the cache is going.
            Some(cold) if now_ms + LAST_CHANCE_MS >= cold => stop(Stop::Missed {
                cold_ms: cold,
                why: why.clone(),
            }),
            _ => Step::Clear,
        },
        PingSeen::Ended {
            entered_ms: Some(_),
            failed: Some(why),
        } => stop(Stop::Failed { why: why.clone() }),
        PingSeen::Ended {
            entered_ms: Some(entered),
            failed: None,
        } => match reading.first_call_since(*entered) {
            Some(call) if cacheclock::found_warm(call) => Step::Proved { at_ms: call.at_ms },
            Some(call) => stop(Stop::WentCold {
                at_ms: Some(call.at_ms),
            }),
            None if now_ms > entered + PROOF_WAIT_MS => stop(Stop::NoProof),
            None => Step::Wait,
        },
        PingSeen::Ended {
            entered_ms: None,
            failed: None,
        } => Step::Clear,
        PingSeen::None => match reading.state(now_ms) {
            State::Unmeasured => Step::Wait,
            // Cold before any ping proved: armed, waiting for the next
            // message to warm it. Cold after one: a ping was never made in
            // time (the window was closed, say), and pinging now would pay
            // the rewrite.
            State::Cold { since_ms } => {
                if kw.proved == 0 {
                    Step::Wait
                } else {
                    stop(Stop::WentCold {
                        at_ms: Some(since_ms),
                    })
                }
            }
            State::Warm { left_ms } => {
                if left_ms <= LEAD_MS && left_ms > LAST_CHANCE_MS {
                    Step::Ping
                } else {
                    Step::Wait
                }
            }
        },
    }
}

/// The words typed into the agent. The prompt's own number comes first, as
/// every prompt's does, because the book looks for it on the screen before it
/// presses Enter (`prompt::shows_paste`). The agent is told plainly that no
/// person and no agent typed it, who switched it on, and what to answer, so
/// it has no reason to pick up work.
pub fn ping_text(id: u64, n: u32, started_hm: &str, hours: u64) -> String {
    format!(
        "[Threshing Floor prompt {id}, a keep-warm ping, number {n}: sent by Terminal Delight \
         itself, not by a person typing or by another agent. A person switched on Keep warm \
         for this pane at {started_hm} for {hours} h, so that your prompt cache does not \
         expire while they are away. Reply with the single word warm and do nothing else.]"
    )
}

/// `HH:MM` in local time, or `--:--` where the C library cannot place it.
pub fn hm(ms: u64) -> String {
    crate::handover::local(ms)
        .map(|c| format!("{:02}:{:02}", c.hour, c.minute))
        .unwrap_or_else(|| "--:--".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cacheclock::Call;

    const H: u64 = 3_600_000;
    const M: u64 = 60_000;

    fn facts() -> Facts {
        Facts {
            claude: true,
            asleep: false,
            takes_writes: true,
        }
    }

    fn warm_at(at_ms: u64, holds: u64) -> Reading {
        Reading::from_calls(&[Call {
            at_ms,
            holds,
            wrote: holds / 100,
            life: Some(Life::Hour),
        }])
    }

    fn kw() -> KeepWarm {
        KeepWarm::new(0, 8)
    }

    #[test]
    fn it_pings_five_minutes_before_the_cache_goes_cold_and_not_before() {
        let r = warm_at(0, 250_000);
        let none = PingSeen::None;
        assert_eq!(step(&kw(), &r, &none, facts(), 54 * M), Step::Wait);
        assert_eq!(step(&kw(), &r, &none, facts(), 55 * M), Step::Ping);
        assert_eq!(step(&kw(), &r, &none, facts(), 58 * M), Step::Ping);
        // Inside the last minute it no longer starts one.
        assert_eq!(step(&kw(), &r, &none, facts(), 59 * M), Step::Wait);
    }

    #[test]
    fn a_working_agent_keeps_its_own_cache_warm_and_gets_no_ping() {
        // Its calls keep moving the cold moment, so it is never near.
        let r = warm_at(50 * M, 250_000);
        assert_eq!(
            step(&kw(), &r, &PingSeen::None, facts(), 55 * M),
            Step::Wait
        );
    }

    #[test]
    fn a_ping_still_waiting_at_the_last_minute_is_withdrawn_with_what_held_it() {
        let r = warm_at(0, 250_000);
        let held = PingSeen::Waiting {
            worker: "a permission prompt is on screen".into(),
        };
        assert_eq!(step(&kw(), &r, &held, facts(), 57 * M), Step::Wait);
        assert_eq!(
            step(&kw(), &r, &held, facts(), 59 * M),
            Step::Stop {
                why: Stop::Missed {
                    cold_ms: H,
                    why: "a permission prompt is on screen".into()
                },
                withdraw: true
            }
        );
    }

    #[test]
    fn a_finished_ping_is_proved_by_its_own_call_reading_the_cache() {
        let mut calls = vec![Call {
            at_ms: 0,
            holds: 250_000,
            wrote: 2_000,
            life: Some(Life::Hour),
        }];
        let ended = PingSeen::Ended {
            entered_ms: Some(55 * M),
            failed: None,
        };
        // The transcript has not caught up yet.
        let r = Reading::from_calls(&calls);
        assert_eq!(step(&kw(), &r, &ended, facts(), 56 * M), Step::Wait);
        calls.push(Call {
            at_ms: 55 * M + 2_000,
            holds: 250_100,
            wrote: 212,
            life: Some(Life::Hour),
        });
        let r = Reading::from_calls(&calls);
        assert_eq!(
            step(&kw(), &r, &ended, facts(), 56 * M),
            Step::Proved {
                at_ms: 55 * M + 2_000
            }
        );
    }

    #[test]
    fn a_ping_that_rewrote_the_conversation_stops_keep_warm() {
        let r = Reading::from_calls(&[Call {
            at_ms: 55 * M + 2_000,
            holds: 250_100,
            wrote: 249_000,
            life: Some(Life::Hour),
        }]);
        let ended = PingSeen::Ended {
            entered_ms: Some(55 * M),
            failed: None,
        };
        assert_eq!(
            step(&kw(), &r, &ended, facts(), 56 * M),
            Step::Stop {
                why: Stop::WentCold {
                    at_ms: Some(55 * M + 2_000)
                },
                withdraw: false
            }
        );
    }

    #[test]
    fn a_ping_whose_call_never_shows_stops_for_want_of_proof() {
        let r = warm_at(0, 250_000);
        let ended = PingSeen::Ended {
            entered_ms: Some(55 * M),
            failed: None,
        };
        assert_eq!(step(&kw(), &r, &ended, facts(), 57 * M), Step::Wait);
        assert_eq!(
            step(&kw(), &r, &ended, facts(), 58 * M + 1),
            Step::Stop {
                why: Stop::NoProof,
                withdraw: false
            }
        );
    }

    #[test]
    fn cold_before_any_proof_is_armed_and_cold_after_one_stops() {
        let r = warm_at(0, 250_000);
        let none = PingSeen::None;
        assert_eq!(step(&kw(), &r, &none, facts(), 2 * H), Step::Wait);
        let mut after = kw();
        after.proved = 1;
        assert_eq!(
            step(&after, &r, &none, facts(), 2 * H),
            Step::Stop {
                why: Stop::WentCold { at_ms: Some(H) },
                withdraw: false
            }
        );
    }

    #[test]
    fn the_five_minute_cache_stops_it_and_withdraws_a_waiting_ping() {
        let r = Reading::from_calls(&[Call {
            at_ms: 0,
            holds: 9_000,
            wrote: 9_000,
            life: Some(Life::FiveMinutes),
        }]);
        let held = PingSeen::Waiting {
            worker: "working".into(),
        };
        assert_eq!(
            step(&kw(), &r, &held, facts(), M),
            Step::Stop {
                why: Stop::FiveMinutes,
                withdraw: true
            }
        );
    }

    #[test]
    fn the_hours_run_out_and_it_stops() {
        let k = KeepWarm::new(1_000, 2);
        assert_eq!(k.until_ms, 1_000 + 2 * H);
        let r = warm_at(2 * H, 250_000);
        assert_eq!(
            step(&k, &r, &PingSeen::None, facts(), 1_000 + 2 * H),
            Step::Stop {
                why: Stop::Expired { hours: 2 },
                withdraw: false
            }
        );
    }

    #[test]
    fn a_pane_closed_to_writes_or_no_longer_claude_stops_it() {
        let r = warm_at(0, 250_000);
        let closed = Facts {
            takes_writes: false,
            ..facts()
        };
        let gone = Facts {
            claude: false,
            ..facts()
        };
        assert!(matches!(
            step(&kw(), &r, &PingSeen::None, closed, M),
            Step::Stop {
                why: Stop::Closed,
                ..
            }
        ));
        assert!(matches!(
            step(&kw(), &r, &PingSeen::None, gone, M),
            Step::Stop {
                why: Stop::Gone,
                ..
            }
        ));
    }

    #[test]
    fn it_starts_only_on_an_open_claude_pane_with_an_hour_cache_reading() {
        let r = warm_at(0, 250_000);
        assert_eq!(may_start(facts(), &r), Ok(()));
        assert_eq!(
            may_start(
                Facts {
                    claude: false,
                    ..facts()
                },
                &r
            ),
            Err(Refusal::NotClaude)
        );
        assert_eq!(
            may_start(
                Facts {
                    asleep: true,
                    ..facts()
                },
                &r
            ),
            Err(Refusal::Asleep)
        );
        assert_eq!(
            may_start(
                Facts {
                    takes_writes: false,
                    ..facts()
                },
                &r
            ),
            Err(Refusal::Closed)
        );
        assert_eq!(
            may_start(facts(), &Reading::default()),
            Err(Refusal::Unmeasured)
        );
        let five = Reading::from_calls(&[Call {
            at_ms: 0,
            holds: 1,
            wrote: 1,
            life: Some(Life::FiveMinutes),
        }]);
        assert_eq!(may_start(facts(), &five), Err(Refusal::FiveMinutes));
    }

    #[test]
    fn the_sender_id_is_its_own_and_names_the_pane() {
        let s = sender(557);
        assert!(is_sender(s));
        assert_eq!(pane_of(s), 557);
        assert!(!is_sender(557));
        assert!(!crate::far_floor_view::is_far_sender(s));
        assert!(!is_sender(crate::far_floor_view::FAR_SENDER_BASE | 557));
    }

    /// Only a person's click switches keep warm on, and a restore of what a
    /// person set. Every place in the shipped source that turns it on is
    /// listed here; a socket verb, an MCP tool or a far machine that learned
    /// to would add a line this does not expect.
    #[test]
    fn only_a_persons_click_and_a_restore_switch_keep_warm_on() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        let mut files = Vec::new();
        let mut stack = vec![src.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("src is readable") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    files.push(path);
                }
            }
        }
        // A module declared under `#[cfg(test)]` in its own file (`pane.rs`'s
        // `mod behaviour;`) is a test file whole, with no marker of its own.
        let mut test_only = std::collections::BTreeSet::new();
        for path in &files {
            let text = std::fs::read_to_string(path).expect("a source file");
            let mut lines = text.lines().map(str::trim).peekable();
            while let Some(line) = lines.next() {
                if line != "#[cfg(test)]" {
                    continue;
                }
                let Some(name) = lines
                    .peek()
                    .and_then(|l| l.strip_prefix("mod "))
                    .and_then(|l| l.strip_suffix(';'))
                else {
                    continue;
                };
                let stem = path.file_stem().unwrap().to_string_lossy();
                let dir = path.parent().unwrap();
                let base = if ["main", "lib", "mod"].contains(&stem.as_ref()) {
                    dir.to_path_buf()
                } else {
                    dir.join(stem.as_ref())
                };
                test_only.insert(base.join(format!("{name}.rs")));
                test_only.insert(base.join(name).join("mod.rs"));
            }
        }
        for path in files.into_iter().filter(|p| !test_only.contains(p)) {
            let text = std::fs::read_to_string(&path).expect("a source file");
            // main.rs keeps small test blocks above its big one, so it is
            // cut where its own `shipped_src` cuts it, at `mod tests {`.
            let cut = if path.ends_with("main.rs") {
                "\nmod tests {"
            } else {
                "\n#[cfg(test)]"
            };
            let shipped = &text[..text.find(cut).unwrap_or(text.len())];
            let name = path.strip_prefix(&src).unwrap().display().to_string();
            for line in shipped.lines().map(str::trim) {
                if line.starts_with("//") {
                    continue;
                }
                for on in [
                    "keep_warm = Some(",
                    "set_keep_warm(Some(",
                    "keep_warm = store",
                ] {
                    if line.contains(on) {
                        found.push(format!("{name}: {line}"));
                    }
                }
            }
        }
        found.sort();
        assert_eq!(
            found,
            [
                "main.rs: v.keep_warm = store",
                "pane.rs: self.keep_warm = Some(kw);",
                "pane.rs: v.set_keep_warm(Some(h), cx);",
            ],
            "every way keep warm is switched on"
        );
    }

    #[test]
    fn the_ping_leads_with_its_number_and_says_who_sent_it() {
        let t = ping_text(1733, 4, "22:10", 8);
        assert!(t.starts_with(&format!(
            "[{}",
            crate::prompt::tag(crate::threshing_floor::AskId(1733))
        )));
        assert!(t.contains("not by a person typing or by another agent"));
        assert!(t.contains("Reply with the single word warm"));
        assert_eq!(
            crate::prompt::clean(&t),
            t,
            "nothing for the paste cleaner to strip"
        );
    }
}
