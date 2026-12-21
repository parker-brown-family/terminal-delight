//! Keep warm in the window: the cache reading handed down to each pane's
//! header, the tick that asks [`crate::keepwarm::step`] what each kept-warm
//! pane needs, and the ping, which goes into the same prompt book an agent's
//! `prompt_agent` does and is typed by the same `prompt_tick`.

use gpui::{App, Context, Window};

use crate::keepwarm::{self, PingSeen, Step, Stop};
use crate::prompt::{self, PromptStage};
use crate::threshing_floor::AskId;
use crate::{askrecord, Workspace};

/// How often kept-warm panes are looked at. The ping has a four-minute
/// window ([`keepwarm::LEAD_MS`] down to [`keepwarm::LAST_CHANCE_MS`]), so a
/// quarter of a minute is plenty and costs nothing: no I/O, only the readings
/// the vitals sweep already made.
pub(crate) const TICK_SECS: u64 = 15;

impl Workspace {
    /// Give each Claude pane the cache reading its header chip draws, from the
    /// vitals the window already reads. Called on every vitals pass, changed
    /// or not, because the chip counts down against the clock and an idle
    /// pane has no other reason to draw again; a pane is drawn again only when
    /// its chip's words changed, which is at most once a minute.
    pub(crate) fn hand_down_cache(&mut self, cx: &mut Context<Self>) {
        let now = prompt::now_ms();
        for leaf in self.every_view() {
            let reading = {
                let v = leaf.read(cx);
                if !v.runs_claude() && v.cache.is_none() {
                    continue;
                }
                v.shell_pid()
                    .and_then(|pid| self.agent_vitals.get(&pid))
                    .map(|vit| vit.cache.clone())
            };
            leaf.update(cx, |v, cx| {
                let before = v.cache_chip(now);
                v.cache = reading;
                if v.cache_chip(now) != before {
                    cx.notify();
                }
            });
        }
    }

    /// Whether any pane is being kept warm: the keep-warm clock runs while so.
    pub(crate) fn any_kept_warm(&self, cx: &App) -> bool {
        self.every_view()
            .iter()
            .any(|v| v.read(cx).keep_warm.is_some())
    }

    /// A person switched keep warm on, off, or to a new length: keep it with
    /// the rest store, so a window restart keeps it too.
    pub(crate) fn keep_warm_changed(&mut self, cx: &mut Context<Self>) {
        self.save_rest_store_now(cx);
        cx.notify();
    }

    fn save_rest_store_now(&mut self, cx: &mut Context<Self>) {
        let store = self.rest_store(cx);
        if store != self.rest_store_saved {
            crate::agentrest_io::save_store(crate::instance::key(), &store);
            self.rest_store_saved = store;
        }
    }

    /// The last ping of a kept-warm pane, as the prompt book has it.
    fn ping_seen(&self, ping: Option<u64>) -> PingSeen {
        let Some(id) = ping else {
            return PingSeen::None;
        };
        let Some(s) = self.prompts.get(AskId(id)) else {
            return PingSeen::Lost;
        };
        match &s.stage {
            PromptStage::Waiting { worker } => PingSeen::Waiting {
                worker: worker.clone(),
            },
            PromptStage::Failed { why } => PingSeen::Ended {
                entered_ms: s.entered_ms,
                failed: Some(why.clone()),
            },
            PromptStage::Finished { .. } | PromptStage::Expired => PingSeen::Ended {
                entered_ms: s.entered_ms,
                failed: None,
            },
            PromptStage::Typing | PromptStage::Delivered | PromptStage::Working { .. } => {
                PingSeen::Typed
            }
        }
    }

    /// One look at every kept-warm pane, and what each needs, done.
    pub(crate) fn keep_warm_tick(&mut self, cx: &mut Context<Self>) {
        let now = prompt::now_ms();
        let mut changed = false;
        for leaf in self.every_view() {
            let (kw, reading, facts) = {
                let v = leaf.read(cx);
                let Some(kw) = v.keep_warm.clone() else {
                    continue;
                };
                (kw, v.cache.clone().unwrap_or_default(), v.warm_facts())
            };
            let seen = self.ping_seen(kw.ping);
            match keepwarm::step(&kw, &reading, &seen, facts, now) {
                Step::Wait => {}
                Step::Ping => {
                    if let Some(id) = self.send_keep_warm_ping(&leaf, &kw, now, cx) {
                        leaf.update(cx, |v, _| {
                            if let Some(k) = v.keep_warm.as_mut() {
                                k.ping = Some(id);
                            }
                        });
                    }
                }
                Step::Proved { at_ms } => {
                    leaf.update(cx, |v, cx| {
                        if let Some(k) = v.keep_warm.as_mut() {
                            k.proved += 1;
                            k.last_proved_ms = Some(at_ms);
                            k.ping = None;
                        }
                        cx.notify();
                    });
                    changed = true;
                }
                Step::Clear => {
                    leaf.update(cx, |v, _| {
                        if let Some(k) = v.keep_warm.as_mut() {
                            k.ping = None;
                        }
                    });
                }
                Step::Stop { why, withdraw } => {
                    if withdraw {
                        if let Some(id) = kw.ping.map(AskId) {
                            if self
                                .prompts
                                .fail(id, "keep warm stopped before it was typed", now)
                            {
                                self.record_prompt(id);
                            }
                        }
                    }
                    let note = stop_words(&why);
                    eprintln!("terminal-delight: keep warm {note}");
                    leaf.update(cx, |v, cx| {
                        v.keep_warm = None;
                        v.keep_warm_note = Some(note);
                        cx.notify();
                    });
                    changed = true;
                }
            }
        }
        if changed {
            self.save_rest_store_now(cx);
        }
    }

    /// Put one ping into the prompt book for `leaf`, to be typed by
    /// `prompt_tick` on the book's word. `None` when the book refuses, which
    /// it does while another prompt from the same sender is open.
    fn send_keep_warm_ping(
        &mut self,
        leaf: &gpui::Entity<crate::pane::TerminalView>,
        kw: &keepwarm::KeepWarm,
        now: u64,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let (pane, pid, seat, program) = {
            let v = leaf.read(cx);
            (
                v.pane_id()?,
                v.shell_pid()?,
                v.seat,
                v.mode.label().to_string(),
            )
        };
        self.ask_seq = (self.ask_seq + 1).max(now);
        let id = AskId(self.ask_seq);
        let text = prompt::clean(&keepwarm::ping_text(
            id.0,
            kw.proved + 1,
            &keepwarm::hm(kw.started_ms),
            kw.hours,
        ));
        let len = text.chars().count();
        let sha = askrecord::fingerprint(&text);
        let taken = self.prompts.send(prompt::NewPrompt {
            id,
            sender_pane: keepwarm::sender(pane),
            from: None,
            to: seat,
            target_pid: pid,
            key: None,
            text,
            brief_len: len,
            brief_sha256: sha.clone(),
            now_ms: now,
            steer: false,
        });
        match taken {
            Ok(prompt::Taken::New(_)) => {
                self.record(&askrecord::Entry {
                    id,
                    at_ms: now,
                    from: None,
                    to: seat,
                    via: "keep-warm".into(),
                    stage: "waiting".into(),
                    refusal: None,
                    question_len: len,
                    question_sha256: sha,
                    program: Some(program),
                    model: None,
                    reads_tokens: None,
                    tokens_read: None,
                    cost_usd: None,
                });
                // `prompt_tick` runs while the book has an open prompt; the
                // next render arms it.
                cx.notify();
                Some(id.0)
            }
            _ => None,
        }
    }

    /// Arm the keep-warm clock if a pane is kept warm and it is not running.
    pub(crate) fn arm_keep_warm_timer(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.keep_warm_timer || !self.any_kept_warm(cx) {
            return;
        }
        self.keep_warm_timer = true;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(TICK_SECS))
                .await;
            if this
                .update(cx, |ws, cx| {
                    ws.keep_warm_tick(cx);
                    ws.keep_warm_timer = ws.any_kept_warm(cx);
                    ws.keep_warm_timer
                })
                .ok()
                != Some(true)
            {
                break;
            }
        })
        .detach();
    }
}

/// Why keep warm stopped, in the person's language, for the menu.
pub(crate) fn stop_words(why: &Stop) -> String {
    let w = crate::lang::current().strings().warm;
    match why {
        Stop::Expired { hours } => w.stop_expired.replace("{hours}", &hours.to_string()),
        Stop::WentCold { at_ms } => w.stop_cold.replace(
            "{time}",
            &at_ms.map_or_else(|| "--:--".to_string(), keepwarm::hm),
        ),
        Stop::Missed { cold_ms, why } => w
            .stop_missed
            .replace("{time}", &keepwarm::hm(*cold_ms))
            .replace("{why}", if why.is_empty() { "?" } else { why }),
        Stop::Failed { why } => w.stop_failed.replace("{why}", why),
        Stop::FiveMinutes => w.stop_five.to_string(),
        Stop::Closed => w.stop_closed.to_string(),
        Stop::Gone => w.stop_gone.to_string(),
        Stop::NoProof => w.stop_no_proof.to_string(),
    }
}
