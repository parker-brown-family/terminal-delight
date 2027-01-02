//! Sleeping agents across restores, in random orders, with the host refusing
//! panes and windows and hosts dying at every step.
//!
//! The decisions are the real ones: `plan_restore` says what each saved leaf
//! becomes, `sleeper_in` and `restored_leaf` what the store is told of it, and
//! `Store::refiled` what is on disk afterwards. What is simulated is the world
//! around them: a host that numbers its panes from 1 and may say no, a session
//! file, and a window that can die between any two writes.
//!
//! The promises, for an agent the rest store says is asleep:
//!
//! 1. no restore runs its resume line;
//! 2. after a restore its pane shows it asleep, so a key can wake it.
//!
//! And for one a person has woken, once the store has been told: a restore
//! starts it again or finds it running, and never leaves it asleep.
//!
//! And for every agent: it runs in one pane at most, and its leaf is bound only
//! to a pane that was started for it. A host can outlive a window that died
//! after giving panes new numbers and before writing them down (issue 1697), so
//! each file says which host's numbers it holds.

use std::collections::{BTreeMap, HashMap};

use crate::agentrest::Asleep;
use crate::agentrest_io::Store;
use crate::fuzz::Rng;
use crate::hostproto::{PaneGeom, PaneId, PaneInfo, WireMode};
use crate::{plan_restore, refile, restored_leaf, sleeper_in, LeafPlan, SavedNode, SavedTab};

const CONVERSATIONS: usize = 4;

fn id(agent: usize) -> String {
    format!("00000000-0000-4000-8000-00000000000{agent}")
}

fn folder(agent: usize) -> String {
    format!("/work/{agent}")
}

fn line(agent: usize) -> String {
    format!("claude --resume {}", id(agent))
}

fn sleep_of(agent: usize) -> Asleep {
    Asleep {
        since_ms: 1,
        session: id(agent),
        wake_file: "/wake.sh".into(),
        model: None,
        program: Some("CLAUDE".into()),
    }
}

/// One pane of the open window.
#[derive(Clone, Debug)]
struct Shown {
    pane: Option<u64>,
    running: bool,
    asleep: bool,
}

#[derive(Default)]
struct World {
    /// The host's panes. A host that restarts has none and counts from 1.
    live: Vec<PaneInfo>,
    last: u64,
    /// Which host this is, and whose numbers the layout holds.
    run: u32,
    layout_host: Option<String>,
    /// Who each pane was started for.
    owner: HashMap<u64, usize>,
    /// The two files: pane number by agent, and the rest store.
    layout: Vec<Option<u64>>,
    store: Store,
    /// The window, if one is open.
    window: Option<Vec<Shown>>,
    /// What is true of each agent, and whether the store has been told.
    asleep: Vec<bool>,
    told: Vec<bool>,
    trace: Vec<String>,
}

impl World {
    fn spawn(&mut self, agent: usize, running: bool) -> u64 {
        self.last += 1;
        self.owner.insert(self.last, agent);
        self.live.push(PaneInfo {
            pane: PaneId(self.last),
            shell_pid: 1000 + self.last as u32,
            cwd: Some(folder(agent)),
            resume: running.then(|| line(agent)),
            mode: Some(if running {
                WireMode::Claude
            } else {
                WireMode::Shell
            }),
            attached: false,
            ended: false,
            geom: PaneGeom::default(),
        });
        self.last
    }

    fn host_dies(&mut self) {
        self.live.clear();
        self.last = 0;
        self.run += 1;
        self.owner.clear();
        self.window = None;
    }

    fn host(&self) -> String {
        format!("run-{}", self.run)
    }

    /// What `Workspace::rest_store` reads off the panes.
    fn tell_the_store(&mut self) {
        let Some(window) = &self.window else { return };
        let mut store = Store {
            host: Some(self.host()),
            ..Default::default()
        };
        for (agent, shown) in window.iter().enumerate().filter(|(_, s)| s.asleep) {
            match shown.pane {
                Some(pane) => store.asleep.insert(pane.to_string(), sleep_of(agent)),
                None => store.unhosted.insert(id(agent), sleep_of(agent)),
            };
        }
        self.store = store;
        self.told.fill(true);
    }

    fn save_the_layout(&mut self) {
        if let Some(window) = &self.window {
            self.layout = window.iter().map(|s| s.pane).collect();
            self.layout_host = Some(self.host());
        }
    }

    fn saved(&self) -> Vec<SavedTab> {
        let leaf = |(agent, pane): (usize, &Option<u64>)| SavedTab {
            hotkey: None,
            side: None,
            level: None,
            name: None,
            color: None,
            text_color: None,
            group: None,
            project: None,
            node: SavedNode::Leaf {
                off_limits: false,
                agents: None,
                seat: None,
                team: false,
                mark: None,
                appearance: Default::default(),
                cwd: Some(folder(agent)),
                resume: Some(line(agent)),
                name: None,
                logo: None,
                note: None,
                pane_id: *pane,
                document: None,
            },
        };
        self.layout.iter().enumerate().map(leaf).collect()
    }

    /// A window opens on the session. `dies` is how many of its two writes it
    /// makes before it is killed, and the host goes with it or carries on.
    fn restore(&mut self, rng: &mut Rng, dies: Option<usize>) -> Result<(), String> {
        let mut rest = self.store.clone();
        let (file, now) = (self.layout_host.clone(), self.host());
        let runs = (file.as_deref(), Some(now.as_str()));
        let plan = plan_restore(&self.saved(), &self.live, &mut rest, runs, |_| true);
        let live: HashMap<u64, PaneInfo> =
            self.live.iter().map(|p| (p.pane.0, p.clone())).collect();
        let by_pane: BTreeMap<String, Asleep> = rest.asleep.clone();
        let (mut window, mut fresh) = (vec![], vec![]);
        for (agent, step) in plan.tabs.into_iter().flatten().enumerate() {
            let saved_pane = self.layout[agent];
            let sleeper = sleeper_in(&step, &live, &by_pane);
            let (asleep, told) = (self.asleep[agent], self.told[agent]);
            if asleep && matches!(step, LeafPlan::Respawn { .. }) {
                return Err(format!("agent {agent} was asleep and was started"));
            }
            if asleep && sleeper.is_none() {
                return Err(format!("agent {agent} is asleep and nothing says so"));
            }
            if !asleep && told && sleeper.is_some() {
                return Err(format!("agent {agent} was woken and is left asleep"));
            }
            let refused = rng.below(3) == 0;
            let (now, stands_for) = match &step {
                LeafPlan::Bind { pane } => {
                    if self.owner.get(&pane.0) != Some(&agent) {
                        return Err(format!("agent {agent}'s tab is bound to {step:?}"));
                    }
                    // An awake agent whose running pane is refused is a
                    // different bug with its own issue.
                    let refused = refused && sleeper.is_some();
                    ((!refused).then_some(pane.0), None)
                }
                LeafPlan::Respawn { .. } | LeafPlan::Asleep { .. } => {
                    let running = sleeper.is_none();
                    (
                        (!refused).then(|| self.spawn(agent, running)),
                        Some(saved_pane),
                    )
                }
                LeafPlan::Duplicate { .. } => {
                    return Err(format!("agent {agent} is in the layout once"))
                }
            };
            self.trace.push(format!("{agent}: {step:?} got {now:?}"));
            window.push(Shown {
                pane: now,
                running: sleeper.is_none(),
                asleep: now.is_none() && sleeper.is_some(),
            });
            // A window that finds it asleep believes it, woken or not.
            self.asleep[agent] = sleeper.is_some();
            fresh.extend(restored_leaf(stands_for, saved_pane, now, sleeper));
        }
        for agent in 0..CONVERSATIONS {
            let name = Some(line(agent));
            let runs = |p: &&PaneInfo| p.resume == name && p.mode == Some(WireMode::Claude);
            if self.live.iter().filter(runs).count() > 1 {
                return Err(format!("agent {agent} runs twice"));
            }
        }
        let host_too = rng.below(2) == 0;
        if dies != Some(0) {
            self.store = refile(&rest, fresh, runs);
        }
        if dies.is_some() {
            if host_too {
                self.host_dies();
            }
            return Ok(());
        }
        // `restore_rest_store`, by the numbers the panes have now.
        for shown in window.iter_mut().filter(|s| !s.running) {
            shown.asleep |= shown
                .pane
                .is_some_and(|p| self.store.asleep.contains_key(&p.to_string()));
        }
        self.window = Some(window.clone());
        self.save_the_layout();
        match window.iter().position(|s| !s.running && !s.asleep) {
            Some(agent) => Err(format!(
                "agent {agent} is asleep and its pane cannot wake it"
            )),
            None => Ok(()),
        }
    }

    fn step(&mut self, rng: &mut Rng) -> Result<(), String> {
        let agent = rng.below(CONVERSATIONS);
        let refused = rng.below(3) == 0;
        let Some(mut window) = self.window.clone() else {
            if rng.below(3) == 0 {
                self.trace.push("the host dies".into());
                self.host_dies();
            }
            let dies = [Some(0), Some(1), None, None][rng.below(4)];
            self.trace
                .push(format!("a window opens, dying at {dies:?}"));
            return self.restore(rng, dies);
        };
        let shown = &mut window[agent];
        match rng.below(6) {
            // The sweep ends a rested agent and writes the store in one tick.
            0 | 1 if shown.running && shown.pane.is_some() => {
                self.trace.push(format!("{agent} falls asleep"));
                (shown.running, shown.asleep) = (false, true);
                self.asleep[agent] = true;
                for pane in self
                    .live
                    .iter_mut()
                    .filter(|p| Some(p.pane.0) == shown.pane)
                {
                    pane.mode = Some(WireMode::Shell);
                }
                self.window = Some(window);
                self.tell_the_store();
            }
            2 if shown.asleep => {
                self.trace
                    .push(format!("{agent} is woken, refused: {refused}"));
                if !refused {
                    self.live.retain(|p| Some(p.pane.0) != shown.pane);
                    *shown = Shown {
                        pane: Some(self.spawn(agent, true)),
                        running: true,
                        asleep: false,
                    };
                    (self.asleep[agent], self.told[agent]) = (false, false);
                    self.window = Some(window);
                    self.save_the_layout();
                }
            }
            3 => {
                self.trace.push("a tick, and a save".into());
                self.tell_the_store();
                self.save_the_layout();
            }
            4 => {
                self.trace.push("the window dies".into());
                self.window = None;
            }
            5 => {
                self.trace.push("the host dies".into());
                self.host_dies();
            }
            _ => {}
        }
        Ok(())
    }
}

/// Twenty thousand sessions of forty events each.
#[test]
fn a_sleeping_agent_is_never_started_or_lost_whatever_refuses_or_dies() {
    let (mut restores, mut slept) = (0u32, 0u32);
    for seed in 1..=5_000 {
        let mut rng = Rng::new(seed);
        let mut world = World {
            layout: vec![None; CONVERSATIONS],
            asleep: vec![false; CONVERSATIONS],
            told: vec![true; CONVERSATIONS],
            ..Default::default()
        };
        for _ in 0..40 {
            if let Err(broken) = world.step(&mut rng) {
                panic!("seed {seed}: {broken}\n{}", world.trace.join("\n"));
            }
        }
        restores += world.trace.iter().filter(|t| t.contains("opens")).count() as u32;
        slept += world
            .trace
            .iter()
            .filter(|t| t.contains("Asleep {"))
            .count() as u32;
    }
    assert!(
        restores > 12_000 && slept > 5_000,
        "the runs must reach what they are about: {restores} restores, {slept} sleepers restored"
    );
}
