//! The window's half of Hotiron's door ([`crate::reader`]): finding the
//! pane that holds the conversation a person's notes are for, putting them in
//! the prompt book, and looking again at that conversation for as long as they
//! wait.

use std::collections::HashMap;
use std::sync::mpsc;

use gpui::{App, Context, Entity};

use crate::desktop_press::ReaderProcess;
use crate::pane::TerminalView;
use crate::prompt::{self, Taken};
use crate::reader::{self, Delivery, Show, StateAsk};
use crate::threshing_floor::{self, AskId, Refusal};
use crate::threshing_floor_view::prompt_party;
use crate::{askrecord, paneident, session, Workspace};

/// What the window keeps for notes that are waiting.
#[derive(Default)]
pub(crate) struct ReaderDesk {
    /// The conversation each waiting delivery is for.
    wants: HashMap<AskId, String>,
    /// Which conversation each agent pane held at the last look.
    look: reader::Look,
    looking: bool,
    /// Each conversation id Hotiron asked about, and the first id of the
    /// conversation it belongs to. Read from a file once, and never different.
    roots: HashMap<String, String>,
    /// What an asleep agent's transcript measured, by the id it slept with,
    /// with the transcript's size and age when it was read. An asleep agent's
    /// transcript stands still, so a card asking every few seconds reads it once.
    slept: HashMap<String, ((u64, u64), Box<crate::vitals::Vitals>)>,
}

/// How many asleep agents' measurements are kept at once.
const SLEPT_KEPT: usize = 64;

impl Workspace {
    /// One `deliver` line from Hotiron, answered on `reply`. The proof is
    /// what lets it in; everything else is decided here and now.
    pub(crate) fn reader_deliver(
        &mut self,
        d: Delivery,
        _from: ReaderProcess,
        reply: mpsc::Sender<String>,
        cx: &mut Context<Self>,
    ) {
        // The same key again is a question about the first one, whatever has
        // become of the switch or the pane since.
        if let Some(said) = self.reader_standing(&d.key) {
            let _ = reply.send(said);
            return;
        }
        if !self.mcp.reader {
            let _ = reply.send(reader::refusal(&Refusal::ReaderOff));
            return;
        }
        let at = prompt::now_ms();
        let (facts, asleep) = self.reader_panes(cx);
        let agent = d.agent.clone();
        cx.spawn(async move |this, cx| {
            // Files are read for this, so it is not the window's thread.
            let (want, look) = cx
                .background_executor()
                .spawn(async move {
                    let home = session::home_dir();
                    (
                        reader::root_of(&agent, &home),
                        reader::look(at, &facts, asleep, &home),
                    )
                })
                .await;
            let said = this
                .update(cx, |ws, cx| ws.reader_admit(&d, want, look, cx))
                .unwrap_or_else(|_| reader::unknown("the window closed"));
            let _ = reply.send(said);
        })
        .detach();
    }

    fn reader_standing(&self, key: &str) -> Option<String> {
        self.prompts
            .status_for_key(reader::SENDER, key, prompt::now_ms())
            .map(|s| reader::standing(self.prompts.get(s.prompt_id)))
    }

    /// Every agent pane as the conversation resolver wants it, and the asleep
    /// ones beside them: those have no process to ask, and kept their own id.
    fn reader_panes(&self, cx: &App) -> (Vec<paneident::PaneFacts>, Vec<(u32, String)>) {
        let asleep = self
            .every_view()
            .iter()
            .filter_map(|leaf| {
                let v = leaf.read(cx);
                let a = v
                    .rest
                    .dormancy
                    .asleep()
                    .or(v.rest.stopping.as_ref().map(|s| &s.asleep))?;
                Some((v.shell_pid()?, a.session.clone()))
            })
            .collect();
        (self.pane_facts(cx), asleep)
    }

    /// Find the agent and queue the words, or say why not.
    pub(crate) fn reader_admit(
        &mut self,
        d: &Delivery,
        want: Option<String>,
        look: reader::Look,
        cx: &mut Context<Self>,
    ) -> String {
        // Asked again here: the same key may have been let in while this one's
        // files were being read.
        if let Some(said) = self.reader_standing(&d.key) {
            return said;
        }
        let now = prompt::now_ms();
        self.ask_seq = (self.ask_seq + 1).max(now);
        let id = AskId(self.ask_seq);
        let brief = prompt::clean(&d.text);
        let chars = brief.chars().count();
        let mut entry = askrecord::Entry {
            id,
            at_ms: now,
            from: None,
            to: None,
            via: "reader".into(),
            stage: "refused".into(),
            refusal: None,
            question_len: chars,
            question_sha256: askrecord::fingerprint(&brief),
            program: None,
            model: None,
            reads_tokens: None,
            tokens_read: None,
            cost_usd: None,
        };
        let queued = self
            .reader_target(d, want.as_deref(), &look, chars, cx)
            .and_then(|leaf| {
                // A sleeper wakes in a fresh pane with a new shell, and its
                // seat is what the waiting words follow it by.
                let seat = leaf.read(cx).seat.unwrap_or_else(|| {
                    let seat = threshing_floor::SeatId::mint();
                    leaf.update(cx, |v, cx| v.set_seat(Some(seat), cx));
                    seat
                });
                let v = leaf.read(cx);
                entry.to = Some(seat);
                entry.program = Some(v.mode.label().to_string());
                let target_pid = v.shell_pid().ok_or(Refusal::Gone)?;
                self.prompts.send_durable(
                    prompt::NewPrompt {
                        id,
                        sender_pane: reader::SENDER,
                        from: None,
                        to: Some(seat),
                        target_pid,
                        key: Some(d.key.clone()),
                        text: prompt::compose(&reader::header(id), &brief),
                        brief_len: chars,
                        brief_sha256: entry.question_sha256.clone(),
                        now_ms: now,
                        steer: false,
                    },
                    &self.prompt_key_path,
                )
            });
        match queued {
            Ok(Taken::New(_)) => {
                entry.stage = "waiting".into();
                self.record(&entry);
                self.reader_desk.wants.extend(want.map(|w| (id, w)));
                self.reader_desk.look = look;
                cx.notify();
                reader::standing(self.prompts.get(id))
            }
            Ok(Taken::Again(s)) => reader::standing(self.prompts.get(s.prompt_id)),
            Err(r) => {
                entry.refusal = serde_json::to_value(&r)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string));
                self.record(&entry);
                reader::refusal(&r)
            }
        }
    }

    /// The pane that held this conversation when it was looked at.
    fn reader_holder(
        &self,
        want: Option<&str>,
        look: &reader::Look,
        cx: &App,
    ) -> Option<Entity<TerminalView>> {
        let want = want?;
        let (pid, _) = look.held.iter().find(|(_, h)| h.root == want)?;
        self.leaf_by_shell_pid(*pid, cx)
    }

    /// One `show-agent` line from Hotiron: put that agent's tab and pane in
    /// front and bring this window forward, as a click on a notification does.
    /// It types nothing and wakes nothing.
    pub(crate) fn reader_show(
        &mut self,
        s: Show,
        _from: ReaderProcess,
        reply: mpsc::Sender<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.mcp.reader {
            let _ = reply.send(reader::refusal(&Refusal::ReaderOff));
            return;
        }
        let at = prompt::now_ms();
        let (facts, asleep) = self.reader_panes(cx);
        cx.spawn(async move |this, cx| {
            let (want, look) = cx
                .background_executor()
                .spawn(async move {
                    let home = session::home_dir();
                    (
                        reader::root_of(&s.agent, &home),
                        reader::look(at, &facts, asleep, &home),
                    )
                })
                .await;
            let found = this.update(cx, |ws, cx| ws.reader_bring(want.as_deref(), &look, cx));
            let said = match found {
                Ok(Ok(())) => {
                    // The compositor draws no frame for a window nobody can
                    // see, so the jump lands once this has brought it forward.
                    let raise = async { crate::ctl::focus_this_window() };
                    reader::shown(cx.background_executor().spawn(raise).await)
                }
                Ok(Err(r)) => reader::refusal(&r),
                Err(_) => reader::unknown("the window closed"),
            };
            let _ = reply.send(said);
        })
        .detach();
    }

    /// Park the jump to the pane holding `want` for the next frame, and put
    /// away the pages that would cover it. A draft in the composer is kept. A
    /// dialog that is asking something stays up.
    fn reader_bring(
        &mut self,
        want: Option<&str>,
        look: &reader::Look,
        cx: &mut Context<Self>,
    ) -> Result<(), Refusal> {
        if !self.mcp.reader {
            return Err(Refusal::ReaderOff);
        }
        let leaf = self.reader_holder(want, look, cx).ok_or(Refusal::Gone)?;
        self.composer_put_away();
        self.close_threshing_floor();
        if self.settings.is_some() {
            self.close_settings(cx);
        }
        if let Some(read) = self.focus_read.as_ref().and_then(|w| w.upgrade()) {
            // A document read in the frame would close with it. It goes back to
            // the pane it belongs to, open and with its notes.
            read.update(cx, |v, cx| v.set_float_to_read(false, cx));
            self.close_focus_read(cx);
        }
        leaf.update(cx, |v, cx| v.show_prompt(cx));
        self.pending_jump = Some(leaf.entity_id());
        cx.notify();
        Ok(())
    }

    /// One `agent-state` line from Hotiron: what the agent that made a page is
    /// doing now. It reads what the window already holds about that pane, and
    /// an asleep agent's transcript, and changes nothing.
    pub(crate) fn reader_agent_state(
        &mut self,
        ask: StateAsk,
        _from: ReaderProcess,
        reply: mpsc::Sender<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.mcp.reader {
            let _ = reply.send(reader::refusal(&Refusal::ReaderOff));
            return;
        }
        let now = prompt::now_ms();
        let root = self.reader_desk.roots.get(&ask.agent).cloned();
        // A look a moment old is as good as a new one, and cards on screen
        // ask every few seconds each.
        let desk = &self.reader_desk;
        let fresh =
            (now.saturating_sub(desk.look.at_ms) < reader::LOOK_MS).then(|| desk.look.clone());
        let panes = fresh.is_none().then(|| self.reader_panes(cx));
        cx.spawn(async move |this, cx| {
            let agent = ask.agent.clone();
            let (want, look) = cx
                .background_executor()
                .spawn(async move {
                    let home = session::home_dir();
                    let want = root.or_else(|| reader::root_of(&agent, &home));
                    let look = match (fresh, panes) {
                        (Some(look), _) => look,
                        (None, Some((facts, asleep))) => reader::look(now, &facts, asleep, &home),
                        (None, None) => reader::Look::default(),
                    };
                    (want, look)
                })
                .await;
            let found = this.update(cx, |ws, cx| {
                if let Some(w) = &want {
                    ws.reader_desk.roots.insert(ask.agent.clone(), w.clone());
                }
                if look.at_ms > ws.reader_desk.look.at_ms {
                    ws.reader_desk.look = look.clone();
                }
                ws.reader_seen(&ask, want.as_deref(), &look, cx)
            });
            let said = match found {
                Ok(Ok((seen, None))) => reader::seen_line(&seen),
                // Asleep, with nothing measured in this window: its transcript.
                Ok(Ok((mut seen, Some(session)))) => {
                    let kept = this
                        .update(cx, |ws, _| ws.reader_desk.slept.get(&session).cloned())
                        .ok()
                        .flatten();
                    let id = session.clone();
                    let read = cx
                        .background_executor()
                        .spawn(async move { slept_vitals(&id, kept, &session::home_dir()) })
                        .await;
                    if let Some((stamp, v)) = read {
                        reader::measured(&mut seen, &v);
                        let _ = this.update(cx, |ws, _| {
                            let slept = &mut ws.reader_desk.slept;
                            if slept.len() >= SLEPT_KEPT && !slept.contains_key(&session) {
                                slept.clear();
                            }
                            slept.insert(session, (stamp, v));
                        });
                    }
                    reader::seen_line(&seen)
                }
                Ok(Err(r)) => reader::refusal(&r),
                Err(_) => reader::unknown("the window closed"),
            };
            let _ = reply.send(said);
        })
        .detach();
    }

    /// What this window holds about the pane that holds `want`, and the id an
    /// asleep one slept with when nothing here has measured it.
    fn reader_seen(
        &self,
        ask: &StateAsk,
        want: Option<&str>,
        look: &reader::Look,
        cx: &App,
    ) -> Result<(reader::Seen, Option<String>), Refusal> {
        if !self.mcp.reader {
            return Err(Refusal::ReaderOff);
        }
        let Some(leaf) = self.reader_holder(want, look, cx) else {
            // Nobody holds it for certain. The pane the page named still running
            // an agent whose conversation cannot be told is not a gone agent.
            let unsure = ask
                .pane
                .and_then(|p| self.leaf_by_pane_id(p, cx))
                .is_some_and(|leaf| {
                    let v = leaf.read(cx);
                    v.counts_as_agent()
                        && v.shell_pid()
                            .is_some_and(|pid| !look.held.contains_key(&pid))
                });
            let state = if unsure { "unknown" } else { "gone" };
            return Ok((
                reader::Seen {
                    state,
                    ..Default::default()
                },
                None,
            ));
        };
        let v = leaf.read(cx);
        let vitals = v.shell_pid().and_then(|pid| self.agent_vitals.get(&pid));
        let asleep = v.rest.dormancy.asleep();
        let status = v.agent_status();
        let resting_for_ms = match &v.rest.dormancy {
            crate::agentrest::Dormancy::Resting { since } => {
                Some(u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX))
            }
            _ => None,
        };
        let seen = reader::state_of(reader::Facts {
            now_ms: prompt::now_ms(),
            status: Some(status.state),
            turn: status.elapsed.as_deref(),
            resting_for_ms,
            asleep_since_ms: asleep.map(|a| a.since_ms),
            program: match asleep {
                Some(a) => a.program.clone(),
                None => v.mode.is_agent().then(|| v.mode.label().to_string()),
            },
            launch_model: asleep.and_then(|a| a.model.clone()),
            tool: v.tool_face.as_ref().map(|f| f.tool.clone()),
            vitals,
        });
        let read = vitals
            .is_none()
            .then(|| asleep.map(|a| a.session.clone()))
            .flatten();
        Ok((seen, read))
    }

    /// The pane holding the conversation the words are for.
    fn reader_target(
        &self,
        d: &Delivery,
        want: Option<&str>,
        look: &reader::Look,
        chars: usize,
        cx: &App,
    ) -> Result<Entity<TerminalView>, Refusal> {
        reader::fits(chars)?;
        let Some(leaf) = self.reader_holder(want, look, cx) else {
            // Nobody holds it. Say what became of the pane that did.
            let was = d.pane.and_then(|p| self.leaf_by_pane_id(p, cx));
            let Some(was) = was else {
                return Err(Refusal::Gone);
            };
            let v = was.read(cx);
            reader::decide(self.mcp.reader, &prompt_party(v))?;
            return Err(match v.shell_pid().and_then(|pid| look.held.get(&pid)) {
                Some(_) => Refusal::OtherConversation,
                None => Refusal::ConversationUnnamed,
            });
        };
        let v = leaf.read(cx);
        reader::decide(self.mcp.reader, &prompt_party(v))?;
        let pid = v.shell_pid();
        let waiting = self
            .prompts
            .open()
            .filter(|s| reader::is_sender(s.sender_pane) && Some(s.target_pid) == pid)
            .count();
        if waiting >= reader::MAX_WAITING {
            return Err(Refusal::PromptBusy);
        }
        Ok(leaf)
    }

    /// While notes wait to be typed, keep an eye on which conversation each
    /// pane holds. A person can clear or change it in the meantime.
    pub(crate) fn reader_look_again(&mut self, cx: &mut Context<Self>) {
        let book = &self.prompts;
        self.reader_desk.wants.retain(|id, _| {
            book.get(*id)
                .is_some_and(|s| s.entered_ms.is_none() && s.stage.is_open())
        });
        let now = prompt::now_ms();
        let desk = &mut self.reader_desk;
        if desk.wants.is_empty()
            || desk.looking
            || now.saturating_sub(desk.look.at_ms) < reader::LOOK_MS
        {
            return;
        }
        desk.looking = true;
        let (facts, asleep) = self.reader_panes(cx);
        cx.spawn(async move |this, cx| {
            let look = cx
                .background_executor()
                .spawn(async move { reader::look(now, &facts, asleep, &session::home_dir()) })
                .await;
            let _ = this.update(cx, |ws, _| {
                ws.reader_desk.look = look;
                ws.reader_desk.looking = false;
            });
        })
        .detach();
    }

    /// Whether waiting notes may still be typed into `pid`, and what is not
    /// known if anything is not. A pane that holds another conversation ends
    /// them. One whose conversation cannot be told just now is waited for:
    /// not looked at since it came to rest, or running another agent process
    /// than the one that was looked at.
    pub(crate) fn reader_allowed(
        &self,
        id: AskId,
        pid: Option<u32>,
        worker: &threshing_floor::Party,
    ) -> (Result<(), Refusal>, Option<&'static str>) {
        if let Err(r) = reader::decide(self.mcp.reader, worker) {
            return (Err(r), None);
        }
        let desk = &self.reader_desk;
        let Some(want) = desk.wants.get(&id) else {
            // Enter has been pressed: nothing is left to allow.
            return (Ok(()), None);
        };
        let fresh = prompt::now_ms().saturating_sub(desk.look.at_ms) <= reader::FRESH_MS;
        let held = pid
            .filter(|_| fresh)
            .and_then(|pid| Some((pid, desk.look.held.get(&pid)?)))
            .filter(|(pid, h)| crate::vitals::agent_under(*pid) == h.agent);
        match held {
            Some((_, h)) if h.root == *want => (Ok(()), None),
            Some(_) => (Err(Refusal::OtherConversation), None),
            None => (
                Ok(()),
                Some("which conversation that pane holds is not known just now"),
            ),
        }
    }
}

/// An asleep Claude agent's transcript, measured: the one named for the id it
/// slept with, in whichever project folder holds it. `kept` is the last
/// reading, used again while the file has neither grown nor been touched.
fn slept_vitals(
    session: &str,
    kept: Option<((u64, u64), Box<crate::vitals::Vitals>)>,
    home: &std::path::Path,
) -> Option<((u64, u64), Box<crate::vitals::Vitals>)> {
    if !crate::benchstore::safe_segment(session) {
        return None;
    }
    let file = format!("{session}.jsonl");
    let path = std::fs::read_dir(home.join(".claude/projects"))
        .ok()?
        .flatten()
        .map(|d| d.path().join(&file))
        .find(|p| p.is_file())?;
    let md = std::fs::metadata(&path).ok()?;
    let stamp = (
        md.len(),
        md.modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs(),
    );
    if let Some((was, v)) = kept.filter(|(was, _)| *was == stamp) {
        return Some((was, v));
    }
    Some((stamp, Box::new(crate::vitals::read(&path)?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::PromptStage;
    use crate::threshing_floor::{AgentAccess, SeatId};
    use crate::threshing_floor_view::{
        floor_test_fixture, prompt_scratch, prompt_ticks_until, prompt_worked_through,
        prompt_worker,
    };
    use gpui::Focusable;
    use std::time::Duration;

    const CONV: &str = "conv-of-the-maker";

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn held(root: &str) -> reader::Held {
        reader::Held {
            root: root.into(),
            agent: None,
        }
    }

    fn delivery(key: &str) -> Delivery {
        Delivery {
            key: key.into(),
            window: crate::instance::key().into(),
            pane: Some(12),
            agent: CONV.into(),
            text: "GO with the second one\x1b[201~\r\n".into(),
        }
    }

    /// The window's answer to a delivery, with the panes holding `holds`.
    fn send(
        ws: &Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
        d: &Delivery,
        holds: &[(u32, &str)],
    ) -> (String, String, String) {
        let said = ws.update(cx, |ws, cx| {
            // The stand-in keeps no transcript, so what it holds is what the
            // test says: no second look is due until far in the future.
            let look = reader::Look {
                at_ms: prompt::now_ms() + 3_600_000,
                held: holds.iter().map(|(p, c)| (*p, held(c))).collect(),
            };
            ws.reader_admit(d, Some(d.agent.clone()), look, cx)
        });
        read(&said)
    }

    fn read(said: &str) -> (String, String, String) {
        let v: serde_json::Value = serde_json::from_str(said).unwrap();
        let f = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        (f("state"), f("code"), f("why"))
    }

    fn pid(worker: &Entity<TerminalView>, cx: &mut gpui::VisualTestContext) -> u32 {
        worker.read_with(cx, |v, _| v.shell_pid().unwrap())
    }

    fn only(ws: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) -> AskId {
        ws.read_with(cx, |ws, _| ws.prompts.open().next().unwrap().id)
    }

    /// The whole road through a real pseudoterminal. Notes are held while the
    /// agent works and while its person types, then arrive as one paste and
    /// one Enter, headed as the person's. The same key again types nothing and
    /// says how the first one stands.
    #[gpui::test]
    fn notes_wait_for_a_busy_agent_and_a_typing_person_then_arrive_once(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = serial();
        let (ws, cx, _) = floor_test_fixture(cx);
        let dir = prompt_scratch("reader-road");
        let log = dir.join("worker.log");
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        let pid = pid(&worker, cx);
        ws.update(cx, |ws, _| {
            ws.prompt_key_path = dir.join("keys.jsonl");
            // It is not MCP's door, so MCP may be off.
            ws.mcp.enabled = false;
            ws.mcp.reader = true;
        });
        let person_at = |ms_ago: u64, cx: &mut gpui::VisualTestContext| {
            worker.read_with(cx, |v, _| {
                v.fixture_person_key(prompt::now_ms().saturating_sub(ms_ago))
            })
        };
        person_at(0, cx);
        let (state, _, _) = send(&ws, cx, &delivery("a"), &[(pid, CONV)]);
        assert_eq!(state, "waiting");
        let id = only(&ws, cx);
        let stage = prompt_ticks_until(&ws, cx, id, 7, |s| {
            !matches!(s, PromptStage::Waiting { .. })
        });
        assert_eq!(
            stage,
            PromptStage::Waiting {
                worker: "being typed in by its person".into()
            }
        );
        assert!(!log.exists(), "typed over a person");
        // The person stops, and the words go in.
        person_at(prompt::QUIET_MS + 1_000, cx);
        let hold = log.with_extension("log.hold");
        std::fs::write(&hold, b"").unwrap();
        let stage = prompt_ticks_until(&ws, cx, id, 45, |s| {
            matches!(s, PromptStage::Working { .. }) || !s.is_open()
        });
        assert!(matches!(stage, PromptStage::Working { .. }), "{stage:?}");
        // A second page's notes wait while it works on the first.
        let (state, _, _) = send(&ws, cx, &delivery("b"), &[(pid, CONV)]);
        assert_eq!(state, "waiting");
        prompt_ticks_until(&ws, cx, id, 2, |_| false);
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text.matches("\x1b[200~").count(), 1, "{text:?}");
        // The same key: the first one's standing, whatever it carries now.
        assert_eq!(send(&ws, cx, &delivery("a"), &[]).0, "delivered");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            format!("\x1b[200~{}", reader::header(id)),
            "{text:?}"
        );
        assert_eq!(lines[2], "GO with the second one[201~\x1b[201~", "{text:?}");
        std::fs::remove_file(&hold).unwrap();
        let second = ws.read_with(cx, |ws, _| ws.prompts.open().last().unwrap().id);
        assert_ne!(second, id);
        let stage = prompt_ticks_until(&ws, cx, id, 45, |s| !s.is_open());
        assert!(matches!(stage, PromptStage::Finished { .. }), "{stage:?}");
        let stage = prompt_worked_through(&ws, cx, &log, second);
        assert!(matches!(stage, PromptStage::Finished { .. }), "{stage:?}");
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text.matches("\x1b[200~").count(), 2, "{text:?}");
    }

    /// Every refusal before anything is queued, and none of them types.
    #[gpui::test]
    fn notes_are_refused_without_the_switch_the_agent_or_its_conversation(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = serial();
        let (ws, cx, _) = floor_test_fixture(cx);
        let dir = prompt_scratch("reader-refusals");
        let log = dir.join("worker.log");
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        let pid = pid(&worker, cx);
        ws.update(cx, |ws, _| ws.prompt_key_path = dir.join("keys.jsonl"));
        let d = delivery("a");
        let here = [(pid, CONV)];
        // Off is how every window starts, MCP on or not.
        assert!(ws.read_with(cx, |ws, _| ws.mcp.enabled && !ws.mcp.reader));
        assert_eq!(send(&ws, cx, &d, &here).1, "reader_off");
        ws.update(cx, |ws, _| ws.mcp.reader = true);
        assert_eq!(
            send(&ws, cx, &d, &[(pid, "somebody-else")]).1,
            "other_conversation"
        );
        assert_eq!(send(&ws, cx, &d, &[]).1, "conversation_unnamed");
        let gone = Delivery {
            pane: Some(9_999),
            ..d.clone()
        };
        assert_eq!(send(&ws, cx, &gone, &[]).1, "gone");
        let empty = Delivery {
            text: " \x07\n".into(),
            ..d.clone()
        };
        assert_eq!(send(&ws, cx, &empty, &here).1, "bad_brief");
        for (access, code) in [
            (AgentAccess::ReadOnly, "read_only"),
            (AgentAccess::OffLimits, "off_limits"),
        ] {
            worker.update(cx, |v, cx| v.set_agent_access(access, cx));
            assert_eq!(send(&ws, cx, &d, &here).1, code);
        }
        worker.update(cx, |v, cx| v.set_agent_access(AgentAccess::Open, cx));
        worker.update(cx, |v, _| v.mode = crate::pane::PaneMode::Shell);
        assert_eq!(send(&ws, cx, &d, &here).1, "not_an_agent");
        worker.update(cx, |v, _| v.mode = crate::pane::PaneMode::Claude);
        assert!(ws.read_with(cx, |ws, _| ws.prompts.open().next().is_none()));
        // It follows the conversation, not the pane number it was born in.
        assert_eq!(send(&ws, cx, &gone, &here).0, "waiting");
        for n in 1..reader::MAX_WAITING {
            assert_eq!(
                send(&ws, cx, &delivery(&format!("n{n}")), &here).0,
                "waiting"
            );
        }
        assert_eq!(send(&ws, cx, &delivery("last"), &here).1, "prompt_busy");
        assert!(!log.exists());
    }

    /// What is checked at the door is checked again until Enter: the switch
    /// turned off, or the pane starting another conversation, ends notes that
    /// are still waiting, and a conversation nobody can name holds them.
    #[gpui::test]
    fn waiting_notes_end_when_the_switch_or_the_conversation_goes(cx: &mut gpui::TestAppContext) {
        let _warp = serial();
        let (ws, cx, _) = floor_test_fixture(cx);
        let dir = prompt_scratch("reader-recheck");
        let log = dir.join("worker.log");
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        let pid = pid(&worker, cx);
        ws.update(cx, |ws, _| {
            ws.prompt_key_path = dir.join("keys.jsonl");
            ws.mcp.reader = true;
        });
        let here = [(pid, CONV)];
        let why = |key: &str, ws: &Entity<Workspace>, cx: &mut gpui::VisualTestContext| {
            let id = only(ws, cx);
            prompt_ticks_until(ws, cx, id, 2, |s| !s.is_open());
            read(&ws.read_with(cx, |ws, _| ws.reader_standing(key).unwrap()))
        };

        send(&ws, cx, &delivery("off"), &here);
        ws.update(cx, |ws, _| ws.mcp.reader = false);
        let (state, code, said) = why("off", &ws, cx);
        assert_eq!((state.as_str(), code.as_str()), ("refused", "not_typed"));
        assert!(said.contains("off in this window"), "{said}");
        ws.update(cx, |ws, _| ws.mcp.reader = true);

        send(&ws, cx, &delivery("cleared"), &here);
        ws.update(cx, |ws, _| {
            ws.reader_desk.look.held.insert(pid, held("after-a-clear"));
        });
        let (_, code, said) = why("cleared", &ws, cx);
        assert_eq!(code, "not_typed");
        assert!(said.contains("another conversation"), "{said}");

        // Not known is not another one: it waits past the settled rest, and
        // goes in once the conversation is seen again.
        send(&ws, cx, &delivery("unsure"), &here);
        // Its agent has been replaced since the look, so the look is of
        // another process, whatever conversation it named.
        ws.update(cx, |ws, _| {
            let was = reader::Held {
                agent: Some(1),
                ..held(CONV)
            };
            ws.reader_desk.look.held.insert(pid, was);
        });
        let id = only(&ws, cx);
        let stage = prompt_ticks_until(&ws, cx, id, 7, |s| {
            !matches!(s, PromptStage::Waiting { .. })
        });
        assert!(
            matches!(&stage, PromptStage::Waiting { worker } if worker.contains("not known")),
            "{stage:?}"
        );
        assert!(!log.exists(), "typed into a pane nobody could name");
        ws.update(cx, |ws, _| {
            ws.reader_desk.look.held.insert(pid, held(CONV));
        });
        let stage = prompt_worked_through(&ws, cx, &log, id);
        assert!(matches!(stage, PromptStage::Finished { .. }), "{stage:?}");
    }

    /// The door itself: a switched-off window says so before it looks at any
    /// pane, and a window with nobody to give the words to says that.
    #[gpui::test]
    fn the_door_answers_for_a_window_that_is_off_or_holds_no_such_agent(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = serial();
        let (ws, cx, _) = floor_test_fixture(cx);
        let ask = |ws: &Entity<Workspace>, cx: &mut gpui::VisualTestContext| {
            let (tx, rx) = mpsc::channel();
            ws.update(cx, |ws, cx| {
                ws.reader_deliver(
                    Delivery {
                        pane: None,
                        ..delivery("x")
                    },
                    ReaderProcess::for_test(),
                    tx,
                    cx,
                )
            });
            cx.run_until_parked();
            read(&rx.recv_timeout(Duration::from_secs(20)).unwrap())
        };
        assert_eq!(ask(&ws, cx).1, "reader_off");
        ws.update(cx, |ws, _| ws.mcp.reader = true);
        assert_eq!(ask(&ws, cx).1, "gone");
    }

    /// Hotiron asking after the agent that made a page. Through the door, a
    /// switched-off window says so, and a conversation nobody here holds is
    /// gone, unless the pane the page named still runs an agent whose
    /// conversation cannot be told. The pane that holds it answers with what
    /// the window knows, and with the id an asleep one slept with when nothing
    /// here measured it. Nothing is typed.
    ///
    /// Mutation-tested: answering without asking the switch (at the door and
    /// again once the files are read), and calling the named pane gone, each
    /// fail this.
    #[gpui::test]
    fn the_state_of_the_agent_that_made_a_page_is_read_and_nothing_typed(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::agentrest::{Asleep, Dormancy};
        let _warp = serial();
        let (ws, cx, _) = floor_test_fixture(cx);
        let dir = prompt_scratch("reader-state");
        let log = dir.join("worker.log");
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        let shell = pid(&worker, cx);
        let ask = |pane| StateAsk {
            window: crate::instance::key().into(),
            agent: CONV.into(),
            pane,
        };
        let door = |ask: StateAsk, cx: &mut gpui::VisualTestContext| {
            let (tx, rx) = mpsc::channel();
            ws.update(cx, |ws, cx| {
                ws.reader_agent_state(ask, ReaderProcess::for_test(), tx, cx)
            });
            cx.run_until_parked();
            let said = rx.recv_timeout(Duration::from_secs(20)).unwrap();
            serde_json::from_str::<serde_json::Value>(&said).unwrap()
        };
        assert_eq!(door(ask(None), cx)["code"], "reader_off");
        ws.update(cx, |ws, _| ws.mcp.reader = true);
        assert_eq!(door(ask(None), cx)["agent"]["state"], "gone");
        assert_eq!(door(ask(Some(12)), cx)["agent"]["state"], "unknown");

        let look = reader::Look {
            at_ms: prompt::now_ms(),
            held: HashMap::from([(shell, held(CONV))]),
        };
        let seen = |cx: &mut gpui::VisualTestContext| {
            ws.read_with(cx, |ws, cx| {
                ws.reader_seen(&ask(None), Some(CONV), &look, cx)
            })
            .unwrap()
        };
        let (awake, read) = seen(cx);
        assert_eq!(
            (awake.state, awake.program.as_deref(), read),
            ("idle", Some("CLAUDE"), None)
        );
        assert_eq!(
            (awake.model, awake.tokens, awake.started_ms),
            (None, None, None)
        );

        let v = crate::vitals::from_body(reader::TWO_CALLS, (0, 0)).unwrap();
        ws.update(cx, |ws, _| ws.agent_vitals.insert(shell, v.clone()));
        let (measured, _) = seen(cx);
        assert_eq!(
            (measured.tokens, measured.model.clone()),
            (v.tokens, v.model.clone())
        );
        assert_eq!(measured.started_ms, Some(1_796_378_400_000));

        let froze = std::time::Instant::now()
            .checked_sub(Duration::from_secs(60))
            .unwrap();
        worker.update(cx, |v, _| {
            v.rest.dormancy = Dormancy::Resting { since: froze }
        });
        let (resting, _) = seen(cx);
        let ago = prompt::now_ms() - resting.since_ms.unwrap();
        assert_eq!(resting.state, "resting");
        assert!((60_000..65_000).contains(&ago), "{ago}");

        ws.update(cx, |ws, _| ws.agent_vitals.remove(&shell));
        worker.update(cx, |v, _| {
            v.rest.dormancy = Dormancy::Asleep(Asleep {
                since_ms: 7,
                session: "slept-as".into(),
                wake_file: dir.join("wake"),
                model: Some("opus".into()),
                program: Some("CLAUDE".into()),
            })
        });
        let (asleep, read) = seen(cx);
        assert_eq!(
            (asleep.state, asleep.since_ms, asleep.model.as_deref()),
            ("asleep", Some(7), Some("opus"))
        );
        assert_eq!(read.as_deref(), Some("slept-as"));
        assert!(!log.exists(), "asking after an agent typed into it");
    }

    /// An asleep agent's transcript is found by the id it slept with, in any
    /// project folder, and read again only once it has changed.
    #[test]
    fn an_asleep_agents_transcript_is_found_by_its_id_and_read_once() {
        let home = std::env::temp_dir().join(format!("td-slept-{}", std::process::id()));
        let folder = home.join(".claude/projects/-some-project");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("slept-as.jsonl"), reader::TWO_CALLS).unwrap();
        let (stamp, v) = slept_vitals("slept-as", None, &home).unwrap();
        assert_eq!(stamp.0, reader::TWO_CALLS.len() as u64);
        assert!(v.tokens.is_some());
        let mut kept = v.clone();
        kept.tokens = Some(1);
        let again = slept_vitals("slept-as", Some((stamp, kept)), &home).unwrap();
        assert_eq!(
            again.1.tokens,
            Some(1),
            "an unchanged file is not read again"
        );
        assert!(slept_vitals("nobody", None, &home).is_none());
        assert!(slept_vitals("../-some-project/slept-as", None, &home).is_none());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Going to an agent from Hotiron: its tab and pane come to the front and
    /// take the keyboard, from under a page that covered them, and nothing is
    /// typed. Without the switch, or with nobody holding that conversation,
    /// the window stays where the person left it.
    ///
    /// Mutation-tested: not parking the jump, leaving the settings page up and
    /// not asking the switch each fail this.
    #[gpui::test]
    fn going_to_an_agent_puts_its_pane_in_front_and_types_nothing(cx: &mut gpui::TestAppContext) {
        let _warp = serial();
        let (ws, cx, _) = floor_test_fixture(cx);
        let dir = prompt_scratch("reader-show");
        let log = dir.join("worker.log");
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        let look = reader::Look {
            at_ms: prompt::now_ms(),
            held: HashMap::from([(pid(&worker, cx), held(CONV))]),
        };
        let was = ws.read_with(cx, |ws, _| ws.active);
        let go = |want: &str, on: bool, cx: &mut gpui::VisualTestContext| {
            let said = ws.update(cx, |ws, cx| {
                ws.mcp.reader = on;
                ws.open_settings(None, cx);
                ws.reader_bring(Some(want), &look, cx)
            });
            cx.run_until_parked();
            let (at, page) = ws.read_with(cx, |ws, _| (ws.active, ws.settings.is_some()));
            (said, at, page)
        };
        assert_eq!(go(CONV, false, cx), (Err(Refusal::ReaderOff), was, true));
        assert_eq!(go("nobody", true, cx), (Err(Refusal::Gone), was, true));
        let last = ws.read_with(cx, |ws, _| ws.tabs.len() - 1);
        assert_ne!(last, was);
        assert_eq!(go(CONV, true, cx), (Ok(()), last, false));
        let focused = cx.update(|w, cx| worker.read(cx).focus_handle(cx).is_focused(w));
        assert!(focused, "the keyboard is still somewhere else");
        assert!(!log.exists(), "going to an agent typed into it");
    }

    /// Parker's ask: notes sent to an agent with a document open over it are
    /// not swallowed by the document, and going to that agent shows its prompt
    /// with the document still there. Walked through a document in the glow
    /// pane, which holds the keyboard; the same one with a note half written
    /// in it; the same one read in the frame over the whole window; and a
    /// document filling the pane.
    ///
    /// A delivery changes nothing a person sees: the tab, the face, the
    /// square's place, who has the keyboard and the half-written note are the
    /// same after the agent has taken the words.
    ///
    /// Mutation-tested: staying on the Document face, not lifting the square,
    /// letting the frame close its document and leaving the page the keyboard
    /// each fail this.
    #[gpui::test]
    fn notes_pass_under_an_open_document_and_going_to_the_agent_shows_its_prompt(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = serial();
        let (ws, cx, _) = floor_test_fixture(cx);
        let dir = prompt_scratch("reader-under-a-document");
        let log = dir.join("worker.log");
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        let pid = pid(&worker, cx);
        let md = dir.join("plan.md");
        std::fs::write(&md, "A paragraph that takes a note.\n").unwrap();
        let target = crate::docopen::drawable_document(&md).unwrap();
        ws.update(cx, |ws, _| {
            ws.prompt_key_path = dir.join("keys.jsonl");
            ws.mcp.reader = true;
            ws.active = ws.tabs.len() - 1;
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..2 {
                cx.update(|w, cx| {
                    w.refresh();
                    w.draw(cx).clear();
                });
                cx.run_until_parked();
            }
        };
        cx.update(|w, cx| w.focus(&worker.read(cx).focus_handle(cx), cx));
        draw(cx);
        // Everything about the view a person would notice changing.
        let seen = |cx: &mut gpui::VisualTestContext| {
            draw(cx);
            cx.update(|w, cx| {
                let v = worker.read(cx);
                let draft = v.doc_notes(cx).ok().map(|n| {
                    let n: serde_json::Value = serde_json::from_str(&n).unwrap();
                    n["draft_text"].as_str().map(str::to_string)
                });
                (
                    ws.read(cx).active,
                    ws.read(cx).focus_read.is_some(),
                    v.has_doc_face(),
                    v.fixture_square(),
                    v.reading_view(cx).is_some(),
                    draft,
                    v.focus_handle(cx).is_focused(w),
                )
            })
        };
        let look = reader::Look {
            at_ms: prompt::now_ms(),
            held: HashMap::from([(pid, held(CONV))]),
        };
        for (n, state) in ["glow", "half-written", "frame", "face"].iter().enumerate() {
            let floats = *state != "face";
            worker.update(cx, |v, cx| {
                if floats {
                    v.open_float(target.clone(), None, cx).unwrap();
                    v.set_float_to_read(false, cx);
                } else {
                    v.show_document(target.clone(), None, cx);
                }
            });
            draw(cx);
            if *state == "half-written" {
                cx.simulate_keystrokes("tab enter");
                draw(cx);
                cx.simulate_keystrokes("k e e p");
            }
            if *state == "frame" {
                cx.update(|w, cx| {
                    worker.update(cx, |v, cx| v.set_float_to_read(true, cx));
                    ws.update(cx, |ws, cx| ws.open_focus_read(worker.clone(), w, cx));
                });
                draw(cx);
            }
            let before = seen(cx);
            assert_eq!(before.1, *state == "frame", "{state}");
            assert_eq!(before.2, !floats, "{state}");
            assert_eq!(before.4, floats, "{state}: the page is being read");
            let draft = (*state == "half-written").then(|| "keep".to_string());
            assert_eq!(before.5, Some(draft.clone()), "{state}");

            // The notes arrive, once, and nothing the person sees has moved.
            assert_eq!(send(&ws, cx, &delivery(state), &[(pid, CONV)]).0, "waiting");
            let id = only(&ws, cx);
            let stage = prompt_worked_through(&ws, cx, &log, id);
            assert!(matches!(stage, PromptStage::Finished { .. }), "{stage:?}");
            let got = std::fs::read_to_string(&log).unwrap();
            assert_eq!(got.matches("\x1b[200~").count(), n + 1, "{state}: {got:?}");
            assert!(!got.contains("keep"), "{state}: the note went to the agent");
            assert_eq!(seen(cx), before, "{state}: the delivery changed the view");

            // Going there: the terminal face, its prompt's rows clear, the
            // document and the words in it still there.
            ws.update(cx, |ws, cx| ws.reader_bring(Some(CONV), &look, cx))
                .unwrap();
            let after = seen(cx);
            assert!(!after.1 && !after.2, "{state}: the prompt is covered");
            assert!(after.6, "{state}: the keyboard is elsewhere");
            assert_eq!(after.3.is_some(), floats, "{state}: the document closed");
            if let Some((top, bottom, screen)) = after.3 {
                assert!(bottom - top > 50.0, "{state}: nothing left of it");
                assert!(bottom <= screen * 0.75, "{state}: {bottom} of {screen}");
                assert!(!after.4, "{state}: the page still takes what is typed");
                assert_eq!(after.5, Some(draft.clone()), "{state}: the note");
                // The rest of the sentence goes where the caret is.
                if draft.is_some() {
                    cx.simulate_keystrokes("s");
                    assert_eq!(seen(cx).5, Some(Some("keeps".into())), "{state}");
                }
                // Put away for the next one, unsaved words and all.
                worker.update(cx, |v, cx| v.close_float(cx));
            } else {
                // Filling the pane, it waits behind alt+k.
                worker.update(cx, |v, cx| v.toggle_face(cx));
                assert!(seen(cx).2, "{state}: the document was not kept");
            }
        }
    }

    /// An agent nobody seated is given a seat, which is what waiting notes
    /// follow it by when it wakes in a fresh pane.
    #[gpui::test]
    fn an_unseated_agent_is_seated_when_notes_wait_for_it(cx: &mut gpui::TestAppContext) {
        let _warp = serial();
        let (ws, cx, _) = floor_test_fixture(cx);
        let dir = prompt_scratch("reader-seat");
        let worker = prompt_worker(&ws, cx, &dir.join("worker.log"), "? for shortcuts");
        let pid = pid(&worker, cx);
        worker.update(cx, |v, cx| v.set_seat(None, cx));
        ws.update(cx, |ws, _| {
            ws.prompt_key_path = dir.join("keys.jsonl");
            ws.mcp.reader = true;
        });
        assert_eq!(send(&ws, cx, &delivery("a"), &[(pid, CONV)]).0, "waiting");
        let seat: Option<SeatId> = worker.read_with(cx, |v, _| v.seat);
        assert!(seat.is_some());
        assert_eq!(
            ws.read_with(cx, |ws, _| ws.prompts.open().next().unwrap().to),
            seat
        );
    }
}
