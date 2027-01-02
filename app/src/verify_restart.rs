//! A session restarted in random orders, with everything in it real: a session
//! host that is a process of its own and is killed, windows drawn without a
//! display, their sockets and files, shells, and a stand-in `claude` that says
//! when it starts. What is random is the order, where a window dies between its
//! two writes, and which of the host's answers are lost.
//!
//! The promises are the model's (`verify/restart`):
//!
//! 1. an agent runs at most once, and an awake one with a tab runs;
//! 2. a tab shows the terminal that was started for it, and no other's sleep;
//! 3. the session file never gives a tab another tab's conversation or folder;
//! 4. a sleeping agent is started by a person and by nothing else;
//! 5. a restart ends no terminal but one the person closed.
//!
//! Each order runs in a process of its own with a home, a config folder and a
//! runtime folder of its own, so no session of the person running this is ever
//! looked at, and a `set_var` is never needed.
//!
//! `TD_RESTART_SEEDS=100..140` runs those orders instead of the suite's few.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{px, size, Entity, VisualTestContext};

use crate::agentrest::{Asleep, Dormancy};
use crate::fuzz::Rng;
use crate::pane::TerminalView;
use crate::{agentrest_io, hostctl, hostproto, instance, session, skin, theme, tree};
use crate::{SavedNode, StateFile, Workspace};

const AGENTS: usize = 3;
const SHELLS: usize = 2;
const STEPS: usize = 14;
const ROOT: &str = "TD_RESTART_ROOT";

fn conversation(agent: usize) -> String {
    format!("00000000-0000-4000-8000-00000000000{agent}")
}

/// What the host's side of a socket does wrong, once.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    /// An agent's spawn is done and its answer comes after the window gave up on it.
    SpawnAnswerLate,
    /// The same, and nothing the window asks next is answered either.
    HostSilent,
    /// No pane's bytes come for three seconds.
    StreamRefused,
    /// For a minute, every "you have that pane" comes too late.
    AttachAnswerLate,
    /// From the first pane a window takes, nothing is answered for a minute.
    SilentOnAttach,
}

/// The panes' bytes going through the door.
#[derive(Default)]
struct Streams {
    open: Vec<UnixStream>,
    refused_until: Option<Instant>,
    attach_late_until: Option<Instant>,
}

type Screens = Arc<Mutex<Streams>>;

/// A door in front of the host's own, which does what it is told to go wrong.
fn faulty_door(front: &Path, back: &Path) -> (Arc<Mutex<Option<Fault>>>, Screens) {
    let fault: Arc<Mutex<Option<Fault>>> = Arc::default();
    let screens = Screens::default();
    let listener = UnixListener::bind(front).expect("the door");
    let (armed, back) = (fault.clone(), back.to_path_buf());
    // Nothing is answered before this, on any connection.
    let silent: Arc<Mutex<Instant>> = Arc::new(Mutex::new(Instant::now()));
    let shown = screens.clone();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let (armed, back, silent) = (armed.clone(), back.clone(), silent.clone());
            let shown = shown.clone();
            std::thread::spawn(move || through_the_door(client, &back, &armed, silent, &shown));
        }
    });
    (fault, screens)
}

fn through_the_door(
    client: UnixStream,
    back: &Path,
    armed: &Mutex<Option<Fault>>,
    silent: Arc<Mutex<Instant>>,
    screens: &Screens,
) -> Option<()> {
    let mut from_client = BufReader::new(client.try_clone().ok()?);
    let mut line = String::new();
    from_client.read_line(&mut line).ok()?;
    let is = |fault: Fault| {
        let mut armed = armed.lock().unwrap();
        (*armed == Some(fault)).then(|| *armed = None).is_some()
    };
    if line.starts_with("stream ") {
        let mut screens = screens.lock().unwrap();
        if is(Fault::StreamRefused) {
            screens.refused_until = Some(Instant::now() + Duration::from_secs(3));
        }
        if screens.refused_until.is_some_and(|t| Instant::now() < t) {
            return client.shutdown(std::net::Shutdown::Both).ok();
        }
        screens.open.push(client.try_clone().ok()?);
    }
    let mut host = UnixStream::connect(back).ok()?;
    let late: Arc<Mutex<Instant>> = Arc::new(Mutex::new(Instant::now()));
    let (mut to_client, from_host, gate) = (
        client,
        host.try_clone().ok()?,
        (late.clone(), silent.clone()),
    );
    let bytes = line.starts_with("stream ");
    std::thread::spawn(move || {
        if bytes {
            let _ = std::io::copy(&mut &from_host, &mut to_client);
        } else {
            for answer in BufReader::new(from_host).lines().map_while(Result::ok) {
                let until = (*gate.0.lock().unwrap()).max(*gate.1.lock().unwrap());
                std::thread::sleep(until.saturating_duration_since(Instant::now()));
                if writeln!(to_client, "{answer}").is_err() {
                    break;
                }
            }
        }
        let _ = to_client.shutdown(std::net::Shutdown::Both);
    });
    host.write_all(line.as_bytes()).ok()?;
    if bytes {
        let _ = std::io::copy(&mut from_client, &mut host);
    } else {
        for asked in from_client.lines().map_while(Result::ok) {
            if asked.contains("\"attach-pane\"") {
                if is(Fault::SilentOnAttach) {
                    *silent.lock().unwrap() = Instant::now() + Duration::from_secs(60);
                }
                let mut screens = screens.lock().unwrap();
                let now = Instant::now();
                if is(Fault::AttachAnswerLate) {
                    screens.attach_late_until = Some(now + Duration::from_secs(60));
                }
                if screens.attach_late_until.is_some_and(|t| now < t) {
                    *late.lock().unwrap() = now + Duration::from_millis(5_300);
                }
            }
            if asked.contains("\"spawn-pane\"")
                && (asked.contains("claude") || asked.contains("wake-"))
            {
                let after = |ms| Instant::now() + Duration::from_millis(ms);
                if is(Fault::SpawnAnswerLate) {
                    *late.lock().unwrap() = after(5_300);
                } else if is(Fault::HostSilent) {
                    *silent.lock().unwrap() = after(30_000);
                }
            }
            writeln!(host, "{asked}").ok()?;
        }
    }
    host.shutdown(std::net::Shutdown::Both).ok()
}

/// A tab as the person knows it.
#[derive(Clone, Debug)]
struct Mine {
    name: String,
    dir: PathBuf,
    agent: Option<usize>,
    closed: bool,
}

struct Window {
    ws: Entity<Workspace>,
    cx: &'static mut VisualTestContext,
    hosted: bool,
    /// The two files as they were before this window opened, until it has done
    /// anything else.
    before: Option<(Option<String>, Option<String>)>,
}

struct Rig {
    root: PathBuf,
    rng: Rng,
    host: Option<Child>,
    window: Option<Window>,
    fault: Arc<Mutex<Option<Fault>>>,
    screens: Screens,
    tabs: Vec<Mine>,
    asleep: [bool; AGENTS],
    /// How long the last window took to open.
    opening: Duration,
    /// Starts of each agent that a person or an open tab accounts for.
    trace: Vec<String>,
}

fn soon(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| Some(s.rsplit_once(')')?.1.trim_start().starts_with('Z')))
        == Some(false)
}

fn under(mut pid: u32, shell: u32) -> bool {
    while pid > 1 {
        if pid == shell {
            return true;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse().ok());
        pid = parent.unwrap_or(0);
    }
    false
}

impl Rig {
    fn new(root: PathBuf, seed: u64) -> Self {
        let mut tabs = vec![];
        for n in 0..AGENTS + SHELLS {
            let dir = root.join(format!("work/t{n}"));
            std::fs::create_dir_all(&dir).unwrap();
            tabs.push(Mine {
                name: format!("T{n}"),
                dir,
                agent: (n < AGENTS).then_some(n),
                closed: false,
            });
        }
        // The file an older window wrote, with no host's numbers in it. Shells
        // first, so agents and shells trade numbers when the order changes.
        let mut body = String::from("active = 0\n");
        for tab in tabs.iter().rev() {
            body += &format!(
                "\n[[tabs]]\nname = \"{}\"\n[tabs.node.Leaf]\ncwd = \"{}\"\n",
                tab.name,
                tab.dir.display()
            );
            if let Some(agent) = tab.agent {
                body += &format!("resume = \"claude --resume {}\"\n", conversation(agent));
            }
        }
        let file = instance::state_path();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
        let back = hostproto::host_socket_path(instance::key());
        std::fs::create_dir_all(back.parent().unwrap()).unwrap();
        let (fault, screens) = faulty_door(&root.join("run/door.sock"), &back);
        Rig {
            root,
            rng: Rng::new(seed),
            host: None,
            window: None,
            fault,
            screens,
            tabs,
            asleep: [false; AGENTS],
            opening: Duration::ZERO,
            trace: vec![],
        }
    }

    fn say(&mut self, what: impl Into<String>) {
        let what = what.into();
        eprintln!("restart: {what}");
        self.trace.push(what);
    }

    /// Every start of `agent`, by pid, oldest first.
    fn starts(&self, agent: usize) -> Vec<u32> {
        let log = std::fs::read_to_string(self.root.join("started")).unwrap_or_default();
        log.lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(id, _)| *id == conversation(agent))
            .filter_map(|(_, pid)| pid.parse().ok())
            .collect()
    }

    fn running(&self, agent: usize) -> Vec<u32> {
        let mut pids = self.starts(agent);
        pids.retain(|p| alive(*p));
        pids
    }

    fn start_host(&mut self) {
        let exe = std::env::current_exe().unwrap();
        let child = Command::new(exe)
            .args(["--ignored", "--exact", "verify_restart::a_host_of_its_own"])
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(self.root.join("host.log")).unwrap())
            .spawn()
            .unwrap();
        self.host = Some(child);
        let socket = hostproto::host_socket_path(instance::key());
        assert!(
            soon(Duration::from_secs(20), || {
                hostctl::probe_at(&socket, hostctl::PROBE_BUDGET).is_live()
            }),
            "the host never answered"
        );
        self.say("a host starts");
    }

    fn files(&self) -> (Option<String>, Option<String>) {
        let read = |p: PathBuf| std::fs::read_to_string(p).ok();
        (
            read(instance::state_path()),
            read(agentrest_io::store_path(instance::key())),
        )
    }

    fn open(&mut self, cx: &mut gpui::TestAppContext, hosted: bool) {
        let before = self.files();
        let reached = hosted.then(|| {
            if self.host.is_none() {
                self.start_host();
            }
            let door = self.root.join("run/door.sock");
            let link = hostctl::HostLink::attach_at(&door);
            hostctl::reach(link, &door, || false).expect("the host answers")
        });
        let fault = *self.fault.lock().unwrap();
        self.say(format!("a window opens, hosted {hosted}, fault {fault:?}"));
        let began = Instant::now();
        let window = cx.open_window(size(px(1200.), px(800.)), |w, cx| {
            Workspace::build(false, false, None, reached, w, cx)
        });
        self.opening = began.elapsed();
        let ws = window.root(cx).unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        self.window = Some(Window {
            ws,
            cx,
            hosted,
            before: Some(before),
        });
        *self.fault.lock().unwrap() = None;
        self.settle();
        if !hosted {
            // It may still have died before this.
            let before = self.window.as_mut().and_then(|w| w.before.take());
            self.save();
            if let Some(w) = &mut self.window {
                w.before = before;
            }
        }
    }

    /// Let the window's clocks come round, and its panes and the host catch up.
    fn settle(&mut self) {
        let awake: Vec<usize> = (0..AGENTS).filter(|a| !self.asleep[*a]).collect();
        for _ in 0..3 {
            let Some(w) = &mut self.window else { return };
            w.cx.executor().advance_clock(Duration::from_millis(2_100));
            w.cx.run_until_parked();
        }
        let up = soon(Duration::from_secs(12), || {
            if let Some(w) = &mut self.window {
                w.cx.executor().advance_clock(Duration::from_millis(100));
                w.cx.run_until_parked();
            }
            awake.iter().all(|a| self.running(*a).len() == 1)
        });
        // Long enough for a second agent to have said it started.
        std::thread::sleep(Duration::from_millis(150));
        let counts: Vec<usize> = (0..AGENTS).map(|a| self.running(a).len()).collect();
        assert!(
            up,
            "runs of each agent: {counts:?}, asleep {:?}",
            self.asleep
        );
    }

    fn save(&mut self) {
        let Some(w) = &mut self.window else { return };
        w.before = None;
        w.cx.update(|_, cx| {
            w.ws.update(cx, |ws, cx| {
                ws.save(cx);
                assert!(ws.let_saves_land(), "the save never landed");
            })
        });
        // And the host's own look at it.
        std::thread::sleep(Duration::from_millis(200));
    }

    /// The pane of each tab of the window, by the tab's name.
    fn panes(&mut self) -> Vec<(Option<String>, Entity<TerminalView>)> {
        let Some(w) = &mut self.window else {
            return vec![];
        };
        w.ws.read_with(w.cx, |ws, _| {
            let mut out = vec![];
            for tab in &ws.tabs {
                let mut leaves = vec![];
                tab.root.leaves(&mut leaves);
                out.extend(leaves.into_iter().map(|l| (tab.name.clone(), l.clone())));
            }
            out
        })
    }

    fn check(&mut self) {
        for agent in 0..AGENTS {
            let runs = self.running(agent);
            assert!(runs.len() <= 1, "agent {agent} runs as {runs:?}");
            assert!(
                !self.asleep[agent] || runs.is_empty(),
                "agent {agent} is asleep, and {runs:?} started"
            );
        }
        let panes = self.panes();
        if self.window.is_none() {
            return;
        }
        for mine in self.tabs.clone().iter().filter(|t| !t.closed) {
            let here: Vec<_> = panes
                .iter()
                .filter(|(name, _)| name.as_ref() == Some(&mine.name))
                .collect();
            assert_eq!(here.len(), 1, "{} has one tab", mine.name);
            let w = self.window.as_mut().unwrap();
            let (shell, sleeping, number) = here[0].1.read_with(w.cx, |v, _| {
                let asleep = v.rest.dormancy.asleep().map(|a| a.session.clone());
                (v.shell_pid(), asleep, v.pane_id())
            });
            let shell = shell.expect("a shell");
            assert!(alive(shell), "{}'s shell was ended", mine.name);
            let cwd = std::fs::read_link(format!("/proc/{shell}/cwd")).unwrap();
            assert_eq!(cwd, mine.dir, "{} shows another tab's terminal", mine.name);
            let want = mine.agent.filter(|a| self.asleep[*a]).map(conversation);
            assert_eq!(sleeping, want, "{}'s sleep, pane {number:?}", mine.name);
            if let Some(agent) = mine.agent.filter(|a| !self.asleep[*a]) {
                let pid = self.running(agent)[0];
                // A stand-in says so, and shows no number.
                assert!(
                    under(pid, shell) || number.is_none(),
                    "{} does not show its agent",
                    mine.name
                );
            }
        }
    }

    /// The session file, once a save and the host's look at it have landed.
    fn check_file(&mut self) {
        let text = std::fs::read_to_string(instance::state_path()).unwrap();
        let state: StateFile = toml::from_str(&text).expect("the file reads");
        for tab in &state.tabs {
            let SavedNode::Leaf { cwd, resume, .. } = &tab.node else {
                continue;
            };
            let Some(mine) = self
                .tabs
                .iter()
                .find(|t| Some(&t.name) == tab.name.as_ref())
            else {
                continue;
            };
            assert_eq!(cwd.as_deref(), mine.dir.to_str(), "{}'s folder", mine.name);
            assert_eq!(
                resume.as_deref().and_then(session::resume_session_id),
                mine.agent.map(conversation),
                "{}'s conversation in the file, which says {resume:?}",
                mine.name
            );
        }
    }

    /// The window goes. One that has only just opened may have died before it
    /// wrote either file, or between the two.
    fn window_dies(&mut self, cx: &mut gpui::TestAppContext) {
        let wrote = self.rng.below(3);
        self.window_dies_having_written(wrote, cx);
    }

    fn window_dies_having_written(&mut self, wrote: usize, cx: &mut gpui::TestAppContext) {
        let Some(w) = self.window.take() else { return };
        let wrote = if w.before.is_some() { wrote } else { 2 };
        self.say(format!("the window dies, {wrote} of its two files written"));
        w.cx.update(|window, cx| {
            w.ws.update(cx, |ws, _| ws.let_saves_land());
            // A process that ends closes its own terminals, and no others.
            for view in w.ws.read(cx).every_view() {
                view.read(cx).close_owned_terminal();
            }
            window.remove_window();
        });
        drop(w.ws);
        cx.run_until_parked();
        if let Some((layout, store)) = w.before {
            let put = |path: PathBuf, text: Option<String>| match text {
                Some(text) => std::fs::write(path, text).unwrap(),
                None => drop(std::fs::remove_file(path)),
            };
            if wrote < 2 {
                put(instance::state_path(), layout);
            }
            if wrote < 1 {
                put(agentrest_io::store_path(instance::key()), store);
            }
        }
        if !w.hosted {
            let gone = soon(Duration::from_secs(8), || {
                (0..AGENTS).all(|a| self.running(a).is_empty())
            });
            assert!(gone, "a window's own agents outlived it");
        }
        // The host's look at what is on disk now.
        std::thread::sleep(Duration::from_millis(200));
    }

    fn host_dies(&mut self, cx: &mut gpui::TestAppContext) {
        let Some(mut host) = self.host.take() else {
            return;
        };
        let kindly = self.rng.below(3) == 0;
        self.end_the_host(&mut host, kindly, cx);
    }

    fn end_the_host(&mut self, host: &mut Child, kindly: bool, cx: &mut gpui::TestAppContext) {
        self.say(format!("the host ends, asked to {kindly}"));
        if kindly {
            let socket = hostproto::host_socket_path(instance::key());
            let _ = hostctl::close_at(&socket, Duration::from_secs(10), &|_| true);
        }
        let _ = host.kill();
        let _ = host.wait();
        // Its window has nothing behind it, saves nothing more, and is closed.
        if let Some(w) = &mut self.window {
            w.before = None;
        }
        self.window_dies(cx);
        // What the window ran itself goes with the window.
        let gone = soon(Duration::from_secs(8), || {
            (0..AGENTS).all(|a| self.running(a).is_empty())
        });
        assert!(gone, "agents outlived their host");
    }

    /// The two files as a build from before the marks would have left them. Only
    /// with no host running: a live one has marked its layout.
    fn take_the_marks_off(&mut self) {
        assert!(self.host.is_none());
        self.say("the files are an older build's");
        for path in [
            instance::state_path(),
            agentrest_io::store_path(instance::key()),
        ] {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let mut body: toml::Table = text.parse().unwrap();
            body.remove("host");
            std::fs::write(path, toml::to_string(&body).unwrap()).unwrap();
        }
    }

    fn sleep(&mut self, agent: usize) {
        let Some(at) = self.pane_of(agent) else {
            return;
        };
        if at
            .read_with(self.window.as_mut().unwrap().cx, |v, _| v.pane_id())
            .is_none()
        {
            return; // the window only sleeps an agent its host holds
        }
        self.say(format!("agent {agent} is put to sleep"));
        let wake_file = self.root.join(format!("wake-{agent}.sh"));
        let line = format!("exec claude --resume {}\n", conversation(agent));
        std::fs::write(&wake_file, line).unwrap();
        for pid in self.running(agent) {
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
        let socket = hostproto::host_socket_path(instance::key());
        let seen = soon(Duration::from_secs(8), || {
            let live = hostctl::HostLink::attach_at(&socket).and_then(|l| l.list_panes());
            let an_agent = |p: &hostproto::PaneInfo| {
                session::resume_session_id(p.resume.as_deref().unwrap_or_default())
                    == Some(conversation(agent))
                    && p.mode
                        .as_ref()
                        .is_some_and(|m| crate::pane::PaneMode::from_wire(m).is_agent())
            };
            self.running(agent).is_empty() && live.is_ok_and(|l| !l.iter().any(an_agent))
        });
        assert!(seen, "the host never saw agent {agent} go");
        self.asleep[agent] = true;
        let asleep = Asleep {
            since_ms: 1,
            session: conversation(agent),
            wake_file,
            model: None,
            program: Some("CLAUDE".into()),
        };
        let w = self.window.as_mut().unwrap();
        w.before = None;
        w.cx.update(|_, cx| {
            at.update(cx, |v, _| {
                v.rest.gate.set_blocked(true);
                v.rest.dormancy = Dormancy::Asleep(asleep);
            });
            let store = w.ws.read(cx).rest_store(cx);
            agentrest_io::save_store(instance::key(), &store);
        });
    }

    fn pane_of(&mut self, agent: usize) -> Option<Entity<TerminalView>> {
        let name = format!("T{agent}");
        let found = self
            .panes()
            .into_iter()
            .find(|(n, _)| *n == Some(name.clone()));
        found.map(|(_, pane)| pane)
    }

    /// A key in the sleeping tab, and another where the first was lost.
    fn wake(&mut self, agent: usize) {
        let fault = *self.fault.lock().unwrap();
        self.say(format!("a key wakes agent {agent}, fault {fault:?}"));
        self.asleep[agent] = false;
        for _ in 0..2 {
            let Some(at) = self.pane_of(agent) else {
                return;
            };
            let w = self.window.as_mut().unwrap();
            w.before = None;
            w.cx.update(|window, cx| {
                w.ws.update(cx, |ws, cx| ws.wake_sleeper_as(&at, false, window, cx))
            });
        }
        *self.fault.lock().unwrap() = None;
        self.settle();
        let w = self.window.as_mut().unwrap();
        // The window's next rest tick.
        w.cx.update(|_, cx| {
            let store = w.ws.read(cx).rest_store(cx);
            agentrest_io::save_store(instance::key(), &store);
        });
    }

    fn close_a_shell(&mut self) {
        let open: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.agent.is_none() && !t.closed)
            .map(|t| t.name.clone())
            .collect();
        if open.is_empty() {
            return;
        }
        let name = open[self.rng.below(open.len())].clone();
        self.say(format!("the person closes {name}"));
        let w = self.window.as_mut().unwrap();
        w.before = None;
        w.cx.update(|window, cx| {
            w.ws.update(cx, |ws, cx| {
                let at = ws.tabs.iter().position(|t| t.name.as_ref() == Some(&name));
                ws.close_tab(at.expect("its tab"), window, cx);
            })
        });
        self.tabs
            .iter_mut()
            .find(|t| t.name == name)
            .expect("it is the person's")
            .closed = true;
    }

    /// Every pane's bytes stop, and the window takes the panes again.
    fn cut_the_screens(&mut self) {
        self.say("the screens are cut");
        let mut before = self.panes();
        let w = self.window.as_mut().unwrap();
        before.retain(|(_, v)| v.read_with(w.cx, |v, _| v.pane_id().is_some()));
        let before: Vec<_> = before.iter().map(|(_, v)| v.entity_id()).collect();
        for open in self.screens.lock().unwrap().open.drain(..) {
            let _ = open.shutdown(std::net::Shutdown::Both);
        }
        let again = soon(Duration::from_secs(20), || {
            let w = self.window.as_mut().unwrap();
            w.cx.executor().advance_clock(Duration::from_millis(500));
            w.cx.run_until_parked();
            let now = self.panes();
            now.iter().all(|(_, v)| !before.contains(&v.entity_id()))
        });
        assert!(again, "the window never took its panes again");
    }

    fn move_a_tab(&mut self, from: usize, to: usize) {
        self.say(format!("the person moves tab {from} to {to}"));
        let w = self.window.as_mut().unwrap();
        w.before = None;
        w.cx.update(|_, cx| {
            w.ws.update(cx, |ws, _| {
                let last = ws.tabs.len() - 1;
                let tab = ws.tabs.remove(from.min(last));
                ws.tabs.insert(to.min(last), tab);
            })
        });
    }

    fn open_a_shell(&mut self) {
        let n = self.tabs.len();
        let dir = self.root.join(format!("work/t{n}"));
        std::fs::create_dir_all(&dir).unwrap();
        let name = format!("T{n}");
        self.say(format!("the person opens {name}"));
        let w = self.window.as_mut().unwrap();
        w.before = None;
        let restore = session::PaneRestore {
            cwd: dir.to_str().map(str::to_string),
            ..Default::default()
        };
        w.cx.update(|window, cx| {
            w.ws.update(cx, |ws, cx| {
                let seat = crate::Seat::Branch(tree::Place::default());
                ws.open_tab(restore, seat, window, cx);
                let at = ws.active;
                ws.tabs[at].name = Some(name.clone());
            })
        });
        self.tabs.push(Mine {
            name,
            dir,
            agent: None,
            closed: false,
        });
    }

    /// The cases the issues describe, one each, by name.
    fn script(&mut self, name: &str, cx: &mut gpui::TestAppContext) {
        let opens = |rig: &mut Rig, fault: Option<Fault>, cx: &mut gpui::TestAppContext| {
            *rig.fault.lock().unwrap() = fault;
            rig.open(cx, true);
            rig.check();
        };
        if matches!(name, "late" | "silent" | "attach-late" | "lost-key") {
            // An agent that is up long before it says so, as a real one is. So
            // nothing but the host can say that it was started.
            std::fs::write(self.root.join("slow"), "").unwrap();
        }
        match name {
            "swapped" | "swapped-unmarked" => {
                opens(self, None, cx);
                self.sleep(0);
                // The tabs are no longer in the order of their numbers.
                self.move_a_tab(0, 3);
                self.move_a_tab(1, 4);
                if name == "swapped-unmarked" {
                    // The sleeper's old number is a plain shell's next time.
                    self.move_a_tab(2, 4);
                }
                self.save();
                self.host_dies(cx);
                if name == "swapped-unmarked" {
                    self.take_the_marks_off();
                }
                // It starts everything again, under numbers it never writes.
                for wrote in [0, 1, 0] {
                    opens(self, None, cx);
                    self.window_dies_having_written(wrote, cx);
                }
                opens(self, None, cx);
                let open = self.tabs.iter().filter(|t| !t.closed).count();
                assert_eq!(self.panes().len(), open, "a tab too many");
            }
            "closed" | "closed-unmarked" => {
                opens(self, None, cx);
                self.close_a_shell();
                self.save();
                self.host_dies(cx);
                if name == "closed-unmarked" {
                    self.take_the_marks_off();
                }
                opens(self, None, cx);
                self.save();
                self.settle();
            }
            "late" => {
                opens(self, Some(Fault::SpawnAnswerLate), cx);
                let panes = self.panes();
                let w = self.window.as_mut().unwrap();
                let found = |(_, v): &(_, Entity<TerminalView>)| {
                    v.read_with(w.cx, |v, _| v.pane_id().is_some())
                };
                assert!(panes.iter().all(found), "the host's pane was not found");
            }
            "silent" => {
                opens(self, Some(Fault::HostSilent), cx);
                let stood_in = self.panes();
                let w = self.window.as_mut().unwrap();
                let none = |(_, v): &(_, Entity<TerminalView>)| {
                    v.read_with(w.cx, |v, _| v.pane_id().is_none())
                };
                assert!(stood_in.iter().any(none), "the host was not silent");
                self.save();
                self.check_file();
                self.window_dies(cx);
                opens(self, None, cx);
                let open = self.tabs.iter().filter(|t| !t.closed).count();
                assert_eq!(self.panes().len(), open, "a tab too many");
            }
            "refused" | "attach-late" => {
                opens(self, None, cx);
                self.save();
                self.window_dies(cx);
                let fault = match name {
                    "refused" => Fault::StreamRefused,
                    _ => Fault::AttachAnswerLate,
                };
                opens(self, Some(fault), cx);
            }
            "silent-reopening" => {
                opens(self, None, cx);
                self.sleep(0);
                self.save();
                self.window_dies(cx);
                opens(self, Some(Fault::SilentOnAttach), cx);
                // One attach, three listings and the news feed, each five seconds,
                // however many tabs there are.
                let took = self.opening;
                assert!(took > Duration::from_secs(15), "not silent: {took:?}");
                assert!(took < Duration::from_secs(35), "waited again: {took:?}");
                let back = soon(Duration::from_secs(70), || {
                    let w = self.window.as_mut().unwrap();
                    w.cx.executor().advance_clock(Duration::from_millis(2_100));
                    w.cx.run_until_parked();
                    let panes = self.panes();
                    let w = self.window.as_mut().unwrap();
                    panes
                        .iter()
                        .all(|(_, v)| v.read_with(w.cx, |v, _| !v.superseded()))
                });
                assert!(back, "the panes were not taken once it spoke");
                assert!(self
                    .window
                    .as_ref()
                    .is_some_and(|w| { w.ws.read_with(w.cx, |ws, _| ws.unheard.is_empty()) }));
            }
            "silent-then-gone" => {
                opens(self, None, cx);
                self.save();
                self.window_dies(cx);
                opens(self, Some(Fault::SilentOnAttach), cx);
                let mut host = self.host.take().unwrap();
                let _ = host.kill();
                let _ = host.wait();
                let over = soon(Duration::from_secs(20), || {
                    let w = self.window.as_mut().unwrap();
                    w.cx.executor().advance_clock(Duration::from_millis(2_100));
                    w.cx.run_until_parked();
                    let waiting = w.ws.read_with(w.cx, |ws, _| ws.unheard.len());
                    let panes = self.panes();
                    let w = self.window.as_mut().unwrap();
                    let held =
                        |(_, v): &(_, Entity<TerminalView>)| v.read_with(w.cx, |v, _| !v.exited);
                    waiting == 0 && !panes.iter().any(held)
                });
                assert!(over, "a dead host's panes were kept");
                return;
            }
            "cut" => {
                opens(self, None, cx);
                self.sleep(0);
                self.cut_the_screens();
            }
            "lost-key" => {
                opens(self, None, cx);
                self.sleep(0);
                self.check();
                *self.fault.lock().unwrap() = Some(Fault::SpawnAnswerLate);
                self.wake(0);
            }
            "no-host" => {
                opens(self, None, cx);
                self.sleep(0);
                self.sleep(1);
                self.save();
                self.host_dies(cx);
                self.open(cx, false);
                self.check();
                self.wake(0);
                self.check();
                self.window_dies(cx);
                opens(self, None, cx);
            }
            _ => panic!("no such case: {name}"),
        }
        self.check();
        self.save();
        self.check_file();
    }

    fn step(&mut self, cx: &mut gpui::TestAppContext) {
        if self.window.is_none() {
            let hosted = self.host.is_some() || self.rng.below(5) > 0;
            let fault = match self.rng.below(13) {
                12 => Some(Fault::SilentOnAttach),
                0 => Some(Fault::SpawnAnswerLate),
                1 => Some(Fault::HostSilent),
                2 => Some(Fault::AttachAnswerLate),
                3 | 4 => Some(Fault::StreamRefused),
                _ => None,
            };
            *self.fault.lock().unwrap() = fault.filter(|_| hosted);
            self.open(cx, hosted);
            if self.rng.below(2) == 0 {
                self.save();
                self.check_file();
            }
            return;
        }
        let hosted = self.window.as_ref().is_some_and(|w| w.hosted);
        let agent = self.rng.below(AGENTS);
        match self.rng.below(15) {
            12 | 13 => {
                let (from, to) = (self.rng.below(6), self.rng.below(6));
                self.move_a_tab(from, to);
            }
            0..=2 => self.window_dies(cx),
            3..=5 if hosted => {
                self.host_dies(cx);
                if self.rng.below(4) == 0 {
                    self.take_the_marks_off();
                }
            }
            3..=5 => self.window_dies(cx),
            14 if hosted => self.cut_the_screens(),
            6 if hosted => self.close_a_shell(),
            7 if hosted => self.open_a_shell(),
            _ if self.asleep[agent] => {
                if hosted && self.rng.below(4) == 0 {
                    *self.fault.lock().unwrap() = Some(Fault::SpawnAnswerLate);
                }
                self.wake(agent);
            }
            _ if hosted && !self.running(agent).is_empty() => self.sleep(agent),
            _ => {}
        }
        if self.window.as_ref().is_some_and(|w| w.before.is_none()) {
            self.save();
            self.check_file();
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(mut host) = self.host.take() {
            let _ = host.kill();
            let _ = host.wait();
        }
        for agent in 0..AGENTS {
            for pid in self.running(agent) {
                unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            }
        }
    }
}

/// The host of [`one_order_of_restarts`], in a process it can kill.
#[test]
#[ignore = "started by the test below, in a session of its own"]
fn a_host_of_its_own() {
    if std::env::var_os(ROOT).is_some() {
        crate::host::serve_for_a_test(instance::key(), "/bin/sh");
    }
}

/// One order, in the private session its parent made for it.
#[gpui::test]
#[ignore = "started by the test below, in a session of its own"]
fn one_order_of_restarts(cx: &mut gpui::TestAppContext) {
    let Some(root) = std::env::var_os(ROOT).map(PathBuf::from) else {
        return;
    };
    assert!(instance::state_path().starts_with(&root), "not private");
    let order = std::env::var("TD_RESTART_ORDER").unwrap();
    let seed = order.parse::<u64>();
    cx.executor().allow_parking();
    cx.update(|cx| {
        theme::init_embedded(cx, theme::house_outer());
        skin::init_embedded(cx);
    });
    let mut rig = Rig::new(root, seed.clone().unwrap_or(1));
    match seed {
        Ok(_) => {
            for _ in 0..STEPS {
                rig.step(cx);
                rig.check();
            }
        }
        Err(_) => rig.script(&order, cx),
    }
    rig.window_dies(cx);
}

const CLAUDE: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do [ "$1" = --resume ] && id=$2; shift; done
mkdir -p "$HOME/.claude/sessions"
start=$(cut -d' ' -f22 "/proc/$$/stat")
echo "$id $$" >> "$TD_RESTART_ROOT/started"
[ -e "$TD_RESTART_ROOT/slow" ] && sleep 40
printf '{"pid":%d,"sessionId":"%s","procStart":"%s"}' $$ "$id" "$start" > "$HOME/.claude/sessions/$$.json"
while read -r _; do :; done
"#;

fn run_order(order: &str) -> Result<(), String> {
    let dir = crate::testsync::Scratch::new(&format!("restart-{order}"));
    let root = std::fs::canonicalize(dir.path()).unwrap();
    for sub in ["home", "config", "state", "data", "run", "bin"] {
        std::fs::create_dir_all(root.join(sub)).unwrap();
    }
    crate::testsync::write_program(&root.join("bin/claude"), CLAUDE);
    let path = std::env::var("PATH").unwrap_or_default();
    let said = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "--nocapture"])
        .arg("verify_restart::one_order_of_restarts")
        .env_clear()
        .env("PATH", format!("{}:{path}", root.join("bin").display()))
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("TMPDIR", root.join("run"))
        .env("SHELL", "/bin/sh")
        .env("TERM", "xterm-256color")
        .env(ROOT, &root)
        .env("TD_RESTART_ORDER", order)
        .current_dir(&root)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&said.stderr);
    if said.status.success() && text.contains("restart: ") {
        return Ok(());
    }
    Err(format!("order {order}:\n{text}"))
}

/// Issue 1697: a new host counts from 1, and windows that die before they write
/// leave panes whose numbers no file holds.
#[test]
fn a_host_restart_gives_no_tab_another_tabs_terminal() {
    run_order("swapped").unwrap_or_else(|why| panic!("{why}"));
}

/// The same at the first host restart after an update, when neither file says
/// whose numbers it holds.
#[test]
fn a_host_restart_over_an_older_builds_files_swaps_nothing() {
    for case in ["swapped-unmarked", "closed-unmarked"] {
        run_order(case).unwrap_or_else(|why| panic!("{why}"));
    }
}

/// The tabs kept for a host that was only silent go if it turns out to be dead.
#[test]
fn a_silent_host_that_is_gone_keeps_no_tabs() {
    run_order("silent-then-gone").unwrap_or_else(|why| panic!("{why}"));
}

/// A silent host is waited for once, and its panes come back when it speaks.
#[test]
fn a_silent_host_holds_a_reopening_window_once() {
    run_order("silent-reopening").unwrap_or_else(|why| panic!("{why}"));
}

/// The number of a closed tab is another tab's under a new host.
#[test]
fn a_tab_closed_before_a_host_restart_ends_no_terminal_after_it() {
    run_order("closed").unwrap_or_else(|why| panic!("{why}"));
}

/// Issue 1696, the answer that came too late.
#[test]
fn an_agent_whose_start_was_answered_late_is_not_started_again() {
    run_order("late").unwrap_or_else(|why| panic!("{why}"));
}

/// Issue 1696, where the host cannot be asked either.
#[test]
fn an_agent_the_host_will_not_speak_of_is_not_started_again() {
    run_order("silent").unwrap_or_else(|why| panic!("{why}"));
}

/// Issue 1696, a running pane whose bytes cannot be had.
#[test]
fn a_running_agent_whose_screen_is_refused_is_not_started_again() {
    run_order("refused").unwrap_or_else(|why| panic!("{why}"));
}

/// Issue 1696, the same where the host is slow to say the window has it.
#[test]
fn a_running_agent_whose_pane_is_attached_late_is_not_started_again() {
    run_order("attach-late").unwrap_or_else(|why| panic!("{why}"));
}

/// The window takes a pane again when its bytes stop. It is as asleep as it was.
#[test]
fn a_sleeping_agents_pane_taken_again_is_still_asleep() {
    run_order("cut").unwrap_or_else(|why| panic!("{why}"));
}

#[test]
fn a_second_key_after_a_lost_answer_wakes_nothing_twice() {
    run_order("lost-key").unwrap_or_else(|why| panic!("{why}"));
}

/// Issue 1698.
#[test]
fn a_window_with_no_host_leaves_sleeping_agents_asleep() {
    run_order("no-host").unwrap_or_else(|why| panic!("{why}"));
}

/// Mutation-tested: see `verify/restart/SKILL.md` for the rules taken out and
/// the orders that caught each.
#[test]
fn any_order_of_restarts_keeps_every_agent_in_its_tab_and_running_once() {
    let wanted = std::env::var("TD_RESTART_SEEDS").unwrap_or_else(|_| "1..4".into());
    let (from, to) = wanted.split_once("..").expect("FROM..TO");
    let (from, to): (u64, u64) = (from.parse().unwrap(), to.parse().unwrap());
    let next = Mutex::new(from);
    let failed = Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let seed = {
                    let mut next = next.lock().unwrap();
                    *next += 1;
                    *next - 1
                };
                if seed >= to {
                    break;
                }
                if let Err(why) = run_order(&seed.to_string()) {
                    eprintln!("{why}\n");
                    failed.lock().unwrap().push(seed);
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "orders {failed:?} broke a promise");
}
