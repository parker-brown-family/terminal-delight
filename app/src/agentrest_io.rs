//! The background half of one rest-and-sleep tick, for one pane.
//!
//! The window gathers what only it knows — focus, the person's last touch, the
//! screen — into a [`Job`] on the main thread; this runs on the background
//! executor, where reading `/proc`, talking to systemd and waiting for a
//! process to stop cannot hold up a frame; the [`Outcome`] goes back to the
//! main thread to be applied. Everything this touches comes from the pane's own
//! shell pid or its own group: nothing is found by name.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::agentrest::{self, Agent, Asleep, Look, Refusal, Thresholds};
use crate::panegroup::{self, Gate, PaneGroup, Usage};

/// Where a pane stands as the tick starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Awake,
    Resting {
        rested: Duration,
    },
    Asleep,
    /// A person asked for sleep now: the clocks are skipped, the refusals not.
    SleepNow,
}

/// One pane, as the main thread saw it.
pub struct Job {
    pub pane: u64,
    pub shell: i32,
    pub session: String,
    pub gate: Arc<Gate>,
    pub group: Option<PaneGroup>,
    pub agent: Option<Agent>,
    pub stage: Stage,
    /// Everything [`Look`] holds that the window knows; the rest is filled here.
    pub look: Look,
    pub cpu_prev: Option<(Instant, u64)>,
    /// How far the last tick had read its conversation for scheduled jobs.
    pub jobs_read: Option<JobsRead>,
    pub thresholds: Thresholds,
    pub rest_on: bool,
    pub sleep_on: bool,
    /// [`Gate::epoch`] when the window looked: its writes and its resizes.
    pub epoch: u64,
    /// An agent the sleep signalled earlier that had not gone yet: its pid,
    /// its start time, and the sleep it becomes.
    pub stopping: Option<(i32, Option<u64>, Asleep)>,
}

/// What the tick did to one pane.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Nothing,
    /// Frozen. `before` is what its processes held in RAM just before, so the
    /// window can say how much has gone out since — at once, and as the
    /// kernel goes on draining a group that no longer touches its pages.
    Rested {
        before: Option<u64>,
    },
    /// It was resting and is not any more (something thawed it).
    Woke,
    /// A previous window left it frozen; this window's gate holds it now.
    FoundResting,
    Slept(Asleep),
    /// Signalled by the sleep and not gone by its deadline: the pane keeps
    /// the sleep it will become, and the next look asks again.
    Stopping {
        pid: i32,
        start: Option<u64>,
        asleep: Asleep,
    },
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub pane: u64,
    pub group: Result<PaneGroup, String>,
    pub usage: Usage,
    pub cpu: Option<(Instant, u64)>,
    /// How far this tick read its conversation for scheduled jobs, `None` when
    /// it did not read it.
    pub jobs_read: Option<JobsRead>,
    pub act: Act,
    pub refusal: Option<Refusal>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Run one pane's tick.
pub fn run(mut job: Job) -> Outcome {
    let group = match job.group.clone() {
        Some(g) if g.dir.exists() => Ok(g),
        _ => panegroup::adopt(&job.session, job.pane, job.shell).map_err(|e| format!("{e:?}")),
    };
    let mut out = Outcome {
        pane: job.pane,
        group: group.clone(),
        usage: Usage::default(),
        cpu: None,
        jobs_read: None,
        act: Act::Nothing,
        refusal: None,
    };
    // An agent the sleep already signalled: asleep once it has gone, and
    // nothing else is decided for this pane until then. Read by the process's
    // own identity, so a pane whose group cannot be read right now still
    // reaches its answer and its give-up.
    if let Some((pid, start, asleep)) = job.stopping.take() {
        let ended = pid_ended(pid, start);
        // A new agent under the shell, started by a person in the moment
        // between; the old one, unreaped, is not it.
        let replaced =
            ended && crate::vitals::agent_under(job.shell as u32).is_some_and(|p| p as i32 != pid);
        out.act = match agentrest::stop_look(ended, replaced, Duration::ZERO) {
            agentrest::StopLook::Asleep => Act::Slept(asleep),
            agentrest::StopLook::Replaced => Act::Woke,
            agentrest::StopLook::Stopping | agentrest::StopLook::GaveUp => {
                Act::Stopping { pid, start, asleep }
            }
        };
        if let Ok(g) = &group {
            out.usage = panegroup::usage(g);
        }
        return out;
    }
    let Ok(group) = group else {
        out.refusal = Some(Refusal::Unknown("memory group"));
        return out;
    };
    out.usage = panegroup::usage(&group);
    let now = Instant::now();
    out.cpu = out.usage.cpu_usec.map(|u| (now, u));
    job.look.cpu_share = match (job.cpu_prev, out.cpu) {
        (Some(prev), Some(cur)) => agentrest::cpu_share(prev, cur),
        _ => None,
    };

    // A previous window's rest, found frozen: take it over rather than fight it.
    let frozen = panegroup::frozen(&group);
    match job.stage {
        Stage::Awake if frozen == Some(true) => {
            if job.gate.adopt_frozen(&group) {
                out.act = Act::FoundResting;
            }
            return out;
        }
        Stage::Resting { .. } if frozen != Some(true) || !job.gate.holds() => {
            out.act = Act::Woke;
            return out;
        }
        Stage::Asleep => return out,
        _ => {}
    }
    if job.stage == Stage::SleepNow {
        job.look.focused = false;
        job.look.since_touch = Some(Duration::MAX);
        job.look.since_output = job
            .look
            .since_output
            .map(|d| d.max(job.thresholds.rest_after));
        job.look.enabled = true;
    }

    let agent_pid = crate::vitals::agent_under(job.shell as u32).map(|p| p as i32);
    let report = match (job.agent, agent_pid) {
        (Some(Agent::Claude), Some(pid)) => agentrest::self_report(pid),
        _ => None,
    };
    if let Some(r) = &report {
        job.look.said_idle_for = r.idle_for(now_ms());
    }
    // A turn it scheduled for itself, from its conversation. Asked only of a
    // Claude idle long enough to rest, since the first look at a conversation
    // reads all of it; `may_rest` refuses a busier one before it gets here.
    let settled = job
        .look
        .said_idle_for
        .is_some_and(|d| d >= job.thresholds.rest_after);
    if job.agent == Some(Agent::Claude) && settled {
        let home = crate::session::home_dir();
        let cwd = agent_pid.and_then(|pid| agent_cwd(pid, job.shell));
        let session = report.as_ref().and_then(|r| r.session_id.as_deref());
        job.look.wakeup_pending = match (cwd, session) {
            (Some(cwd), Some(session)) => {
                match conversation_tail(&home, &cwd, session, agentrest::WAKEUP_TAIL) {
                    // No file: no turn has run, so nothing is scheduled.
                    Ok(None) => Some(false),
                    Ok(Some(tail)) if agentrest::wakeup_pending(&tail, now_ms()) => Some(true),
                    Ok(Some(_)) => {
                        out.jobs_read = read_jobs(job.jobs_read.take(), &home, &cwd, session).ok();
                        out.jobs_read.as_ref().map(|r| r.jobs.pending(now_ms()))
                    }
                    Err(_) => None,
                }
            }
            _ => None,
        };
    }
    let census = agent_pid.map(|agent| {
        let listening = panegroup::listening_inodes();
        let procs: Vec<_> = panegroup::procs(&group)
            .into_iter()
            .filter_map(|pid| panegroup::proc_info(pid, &listening))
            .collect();
        (
            agentrest::foreign(&procs, job.shell, agent),
            agentrest::helpers(&procs, job.shell, agent) > 0,
        )
    });
    job.look.owns_helpers = census.as_ref().map(|(_, owns)| *owns);
    job.look.foreign = census.map(|(foreign, _)| foreign);
    job.look.enabled = job.rest_on;

    match job.stage {
        Stage::Awake => match agentrest::may_rest(&job.look, &job.thresholds) {
            Ok(()) => {
                if !job.gate.freeze_if_quiet(&group, job.epoch) {
                    out.refusal = Some(Refusal::Touched);
                } else if !agentrest::said_the_same(
                    report.as_ref(),
                    match (job.agent, agent_pid) {
                        (Some(Agent::Claude), Some(pid)) => agentrest::self_report(pid),
                        _ => None,
                    }
                    .as_ref(),
                ) {
                    // The look is out of date: the agent moved between it and
                    // the freeze (a timer fired, a turn began). Frozen, it can
                    // write nothing more, so this reading is final.
                    job.gate.release();
                    out.refusal = Some(Refusal::MovedSinceTheLook);
                } else {
                    let before = out.usage.resident;
                    let _ = panegroup::reclaim_paced(&group);
                    out.act = Act::Rested { before };
                    out.usage = panegroup::usage(&group);
                }
            }
            Err(r) => out.refusal = Some(r),
        },
        Stage::Resting { .. } | Stage::SleepNow => {
            let rested = match job.stage {
                Stage::Resting { rested } => rested,
                _ => Duration::MAX,
            };
            if !job.sleep_on && job.stage != Stage::SleepNow {
                out.refusal = Some(Refusal::Off);
                return out;
            }
            let home = crate::session::home_dir();
            // The conversation the agent is in, by its own word: Claude's
            // registry, or the rollout a Codex holds open.
            let session = match job.agent {
                Some(Agent::Codex) => {
                    agent_pid.and_then(|pid| crate::session::codex_held_session(pid as u32, &home))
                }
                _ => report.as_ref().and_then(|r| r.session_id.clone()),
            };
            let (Some(pid), Some(session)) = (agent_pid, session) else {
                out.refusal = Some(Refusal::NoConversation);
                return out;
            };
            let argv = read_argv(pid);
            let wake = wake_line(job.agent, &argv, &session);
            if let Err(r) = agentrest::may_sleep(&job.look, rested, &job.thresholds, &wake) {
                out.refusal = Some(r);
                return out;
            }
            // A Codex's held rollout is its saved conversation; a Claude may
            // report an id it has not written down yet. The agent's own folder
            // is where it filed the conversation, and where the wake goes
            // back to; the shell's stands in only when the agent's is unread.
            let cwd = agent_cwd(pid, job.shell);
            if job.agent != Some(Agent::Codex)
                && !cwd
                    .as_deref()
                    .is_some_and(|cwd| conversation_saved(&home, cwd, &session))
            {
                out.refusal = Some(Refusal::NoConversation);
                return out;
            }
            match sleep(
                &job.gate,
                &group,
                pid,
                &session,
                &wake.unwrap_or_default(),
                cwd.as_deref(),
                &argv,
                job.epoch,
            ) {
                Ok(Ended::Gone(asleep)) => {
                    out.act = Act::Slept(asleep);
                    // The state now describes the surviving shell; the usage
                    // sampled before termination described the agent as well.
                    out.usage = panegroup::usage(&group);
                }
                Ok(Ended::Stopping(asleep, start)) => {
                    out.act = Act::Stopping { pid, start, asleep }
                }
                Err(r) => out.refusal = Some(r),
            }
        }
        Stage::Asleep => {}
    }
    out
}

fn read_argv(pid: i32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| {
            b.split(|c| *c == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Where wake scripts are kept.
/// The words a sleeper wakes through, from the launch line it ran: a Codex's
/// own resume line, or a Claude's read back through the skill bridge, whose
/// words in that line name a folder that will not outlive the agent.
fn wake_line(agent: Option<Agent>, argv: &[String], session: &str) -> Result<Vec<String>, String> {
    match agent {
        Some(Agent::Codex) => {
            agentrest::codex_wake_argv(&crate::skills::codex_wake_launch_line(argv), session)
        }
        _ => crate::skills::wake_launch_line(argv)
            .and_then(|line| agentrest::wake_argv(&line, session)),
    }
}

pub fn wake_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("terminal-delight/wake")
}

/// The script a sleeper wakes through: its launch line, word for word, run
/// from the folder it was working in.
///
/// Claude files a conversation under the folder it started in, and `--resume`
/// looks only there, so a wake from anywhere else answers "No conversation
/// found"; the script goes back to `cwd` first. And when the program the line
/// names is gone by the time it wakes (a skills launcher removed since, an
/// install moved), it starts the same name from `PATH` and says so, rather
/// than failing with "No such file".
pub fn wake_script(argv: &[String], cwd: Option<&Path>) -> String {
    let (program, rest) = argv
        .split_first()
        .map_or(("", &[][..]), |(p, r)| (p.as_str(), r));
    let name = Path::new(program)
        .file_name()
        .map_or_else(|| program.to_owned(), |n| n.to_string_lossy().into_owned());
    let rest: Vec<String> = rest.iter().map(|w| agentrest::shell_quote(w)).collect();
    let cd = cwd.and_then(Path::to_str).map_or_else(String::new, |cwd| {
        format!(
            "# The folder it was working in, where its conversation is filed.\n\
             cd -- {} || {{ echo 'terminal-delight: cannot wake: the folder it worked in is gone' >&2; exit 1; }}\n",
            agentrest::shell_quote(cwd)
        )
    });
    let name = agentrest::shell_quote(&name);
    format!(
        "# Written by Terminal Delight when this agent went to sleep.\n\
         # Its own launch line, naming the conversation it resumes.\n\
         #\n\
         # First, up to three seconds for the window to give this pane its own\n\
         # memory group, so the agent is born in it and every page it touches is\n\
         # charged where rest can reach it.\n\
         for _ in $(seq 60); do read -r cg < /proc/self/cgroup; case $cg in *td-pane-*) break ;; esac; sleep 0.05; done\n\
         {cd}\
         # Tell the agent's session-start hook it woke: its pane and pid are new.\n\
         export {woke}=1\n\
         # The program it slept with, or the same name from PATH if that is gone.\n\
         p={program}\n\
         if [ ! -x \"$p\" ]; then\n  \
           p=$(type -P {name}) || {{ echo 'terminal-delight: cannot wake: '{name}' is not installed' >&2; exit 127; }}\n  \
           echo \"terminal-delight: the program it slept with is gone; waking with $p\" >&2\n\
         fi\n\
         exec \"$p\" {rest}\n",
        woke = crate::briefhook::WOKE_ENV,
        program = agentrest::shell_quote(program),
        rest = rest.join(" "),
    )
}

/// Repair, in place, a wake script that would no longer start, just before it
/// runs; the reason when it changed one.
///
/// Two kinds come back from before the fixes they need. A line a window older
/// than the wake-through-the-bridge fix wrote names the bridge's folder for
/// that launch, and that folder may be gone ([`crate::skills::rebridge_lost`]).
/// And a script from before [`wake_script`] learned to fall back has nothing
/// to start when its program has been removed. Either is rewritten in today's
/// form. A script this build cannot read is left exactly as it is.
pub fn heal_wake_script(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().rev().find(|l| l.starts_with("exec "))?;
    // Today's form already falls back, and names no bridge folder.
    if line.starts_with("exec \"$p\"") {
        return None;
    }
    let words = shell_words(line.strip_prefix("exec ")?)?;
    let (reason, words) = match crate::skills::rebridge_lost(&words) {
        Some(woke) => (
            "its skills folder was pruned; it wakes through the bridge",
            woke,
        ),
        None if words
            .first()
            .is_some_and(|p| p.starts_with('/') && !Path::new(p).exists()) =>
        {
            ("the program it slept with is gone", words)
        }
        None => return None,
    };
    std::fs::write(path, wake_script(&words, None)).ok()?;
    Some(format!("repaired {}: {reason}", path.display()))
}

/// The words of a line [`agentrest::shell_quote`] wrote: bare words and
/// single-quoted ones, with `'\''` for a quote inside. Anything else a shell
/// would expand is refused, so a line this cannot read exactly is never
/// rewritten from a guess.
fn shell_words(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' if started => {
                words.push(std::mem::take(&mut word));
                started = false;
            }
            ' ' => {}
            '\'' => {
                started = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                started = true;
                word.push(chars.next()?);
            }
            '"' | '$' | '`' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')' | '*' | '?'
            | '~' | '#' | '{' | '}' | '[' | ']' => return None,
            c => {
                started = true;
                word.push(c);
            }
        }
    }
    if started {
        words.push(word);
    }
    Some(words)
}

/// The agent's own folder, where Claude files its conversation and where a
/// wake goes back to; the shell's stands in only when the agent's is unread.
fn agent_cwd(pid: i32, shell: i32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd"))
        .or_else(|_| std::fs::read_link(format!("/proc/{shell}/cwd")))
        .ok()
}

/// Where Claude files conversation `session` of an agent working in `cwd`.
fn conversation_file(home: &Path, cwd: &Path, session: &str) -> std::io::Result<PathBuf> {
    let Some(cwd) = cwd.to_str() else {
        return Err(std::io::Error::other("folder is not UTF-8"));
    };
    Ok(home
        .join(".claude/projects")
        .join(crate::session::claude_slug(cwd))
        .join(format!("{session}.jsonl")))
}

/// How far a conversation has been read for the jobs its Claude scheduled,
/// kept with the pane so each look reads only what was written since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobsRead {
    file: PathBuf,
    /// Bytes read, always up to the end of a line.
    upto: u64,
    jobs: agentrest::ScheduledJobs,
}

/// Read what a conversation has gained since `last`: all of it the first time,
/// or when the pane is in another conversation, or the file is shorter than
/// what was read of it.
fn read_jobs(
    last: Option<JobsRead>,
    home: &Path,
    cwd: &Path,
    session: &str,
) -> std::io::Result<JobsRead> {
    use std::io::{BufRead, Seek, SeekFrom};
    let file = conversation_file(home, cwd, session)?;
    let f = std::fs::File::open(&file)?;
    let len = f.metadata()?.len();
    let mut read = last
        .filter(|l| l.file == file && l.upto <= len)
        .unwrap_or(JobsRead {
            file,
            upto: 0,
            jobs: Default::default(),
        });
    let mut f = std::io::BufReader::with_capacity(1 << 20, f);
    f.seek(SeekFrom::Start(read.upto))?;
    let mut line = Vec::new();
    // A last line still being written waits for its end.
    while f.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
        read.jobs.read_line(&String::from_utf8_lossy(&line));
        read.upto += line.len() as u64;
        line.clear();
    }
    Ok(read)
}

/// The last `bytes` of a Claude conversation file, whole lines only.
/// `Ok(None)` when there is no such file: no turn has run in it yet.
pub fn conversation_tail(
    home: &Path,
    cwd: &Path,
    session: &str,
    bytes: u64,
) -> std::io::Result<Option<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let file = conversation_file(home, cwd, session)?;
    let mut f = match std::fs::File::open(&file) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = f.metadata()?.len();
    let from = len.saturating_sub(bytes);
    f.seek(SeekFrom::Start(from))?;
    let mut raw = Vec::with_capacity((len - from) as usize);
    f.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    // Read from the middle of the file, the first line is a piece of one.
    let whole = if from > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    Ok(Some(whole.to_owned()))
}

/// Has Claude Code saved conversation `session` where a wake started in `cwd`
/// will look for it: `~/.claude/projects/<cwd slug>/<session>.jsonl`, not empty.
///
/// Claude reports a session id from the moment it starts, but writes the
/// conversation down only once something is said in it. A Claude started and
/// never spoken to, or one `/clear`ed into a fresh id, reports an id that
/// `--resume` cannot open, and ending it leaves a wake line that answers "No
/// conversation found with session ID" — the job-search pane on 2026-10-27.
/// Read from the pane shell's cwd because that is where the wake runs. The id
/// has already passed `safe_resume_id`, so it cannot climb out of the folder.
/// A slug Claude shortens (a path over 200 characters) is not found, and the
/// pane stays awake: that costs memory, where the other mistake costs the pane.
pub fn conversation_saved(home: &std::path::Path, cwd: &std::path::Path, session: &str) -> bool {
    conversation_file(home, cwd, session)
        .and_then(std::fs::metadata)
        .is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// The model word in a launch line, for the sleep card: Claude's `--model`, or
/// Codex's `--model` / `-m`.
/// The harness a launch line runs, as the Floor names it: the first word
/// whose file name is `claude…` or `codex…`. A node wrapper's own path is
/// passed over, since the script it runs is the program.
fn program_of(argv: &[String]) -> Option<String> {
    argv.iter().find_map(|a| {
        let name = std::path::Path::new(a).file_name()?.to_str()?;
        if name.starts_with("claude") {
            Some("CLAUDE".to_string())
        } else if name.starts_with("codex") {
            Some("CODEX".to_string())
        } else {
            None
        }
    })
}

fn model_of(argv: &[String]) -> Option<String> {
    argv.iter()
        .enumerate()
        .find_map(|(i, w)| match w.split_once('=') {
            Some(("--model", v)) => Some(v.to_owned()),
            _ if w == "--model" || w == "-m" => argv.get(i + 1).cloned(),
            _ => None,
        })
}

/// What the sleep did to an agent it signalled.
#[derive(Debug)]
enum Ended {
    /// Gone within the deadline.
    Gone(Asleep),
    /// Signalled, and still going at the deadline, with its start time. The
    /// window looks again on each sweep (`Job::stopping`) and gives up after
    /// [`agentrest::STOP_GIVE_UP`].
    Stopping(Asleep, Option<u64>),
}

/// How long the sleep waits, in the sweep, for the agent it signalled. Every
/// other pane's look waits with it, so it stays short; an agent slower than
/// this is followed up on later sweeps instead.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// A process's state letter and start time from `/proc/<pid>/stat`. The
/// fields are counted after the parenthesised name, which may itself hold
/// spaces and parentheses: the state is field 3, the start time field 22.
fn stat_of(stat: &str) -> Option<(String, Option<u64>)> {
    let (_, rest) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let state = fields.first()?.to_string();
    Some((state, fields.get(19).and_then(|f| f.parse().ok())))
}

pub(crate) fn start_of(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat_of(&stat).and_then(|(_, start)| start)
}

/// Whether the process `pid`, started at `start`, has ended: no `/proc`
/// entry, a zombie waiting to be reaped, or that pid now naming a process
/// that started at another time. A `/proc` read that fails for any reason
/// but absence is not an ending: unknown is not gone, and a pane marked
/// asleep over a running agent would put two writers on one conversation.
fn pid_ended(pid: i32, start: Option<u64>) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(stat) => match stat_of(&stat) {
            Some((state, now)) => {
                state == "Z" || state == "X" || matches!((start, now), (Some(a), Some(b)) if a != b)
            }
            None => false,
        },
    }
}

/// SIGTERM to `pid`, then up to `wait` for it to end. Whether it did, and
/// the start time it was signalled at.
fn signal_and_wait(pid: i32, wait: Duration) -> Result<(bool, Option<u64>), Refusal> {
    let start = start_of(pid);
    // SAFETY: plain kill(2) on a pid the caller read from this pane's group.
    if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        return Err(Refusal::Unknown("agent process"));
    }
    let deadline = Instant::now() + wait;
    while !pid_ended(pid, start) {
        if Instant::now() > deadline {
            return Ok((false, start));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok((true, start))
}

/// End the agent and keep its conversation: write the wake script, thaw, send
/// SIGTERM to the agent alone, and wait a moment for it to go. An agent still
/// going at the deadline is followed up on later sweeps ([`Ended::Stopping`]),
/// and never killed harder: SIGKILL could cut a transcript write.
#[allow(clippy::too_many_arguments)]
fn sleep(
    gate: &Gate,
    group: &PaneGroup,
    pid: i32,
    session: &str,
    wake: &[String],
    cwd: Option<&Path>,
    argv: &[String],
    epoch: u64,
) -> Result<Ended, Refusal> {
    let dir = wake_dir();
    std::fs::create_dir_all(&dir).map_err(|e| Refusal::LaunchLine(e.to_string()))?;
    let wake_file = dir.join(format!("{session}.sh"));
    std::fs::write(&wake_file, wake_script(wake, cwd))
        .map_err(|e| Refusal::LaunchLine(e.to_string()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&wake_file, std::fs::Permissions::from_mode(0o600));
    }
    // Thaw, then make sure nobody typed in the moment between the look and now.
    gate.release();
    if gate.epoch() != epoch {
        return Err(Refusal::Touched);
    }
    // The pid is the pane's own agent, read from the pane's own shell a moment
    // ago; check it is still the same program before signalling it.
    if !panegroup::procs(group).contains(&pid) {
        return Err(Refusal::Unknown("agent process"));
    }
    let signalled = Instant::now();
    let (gone, start) = signal_and_wait(pid, STOP_WAIT)?;
    eprintln!(
        "terminal-delight: sleep signalled pane agent pid {pid}; {} after {} ms",
        if gone { "it ended" } else { "still going" },
        signalled.elapsed().as_millis()
    );
    let asleep = Asleep {
        since_ms: now_ms(),
        session: session.to_owned(),
        wake_file,
        model: model_of(argv),
        program: program_of(argv),
    };
    Ok(if gone {
        Ended::Gone(asleep)
    } else {
        Ended::Stopping(asleep, start)
    })
}

/// A live process that has conversation `session` open: a Claude Code by its
/// own registry, or a Codex holding that conversation's rollout. Waking a
/// sleeper while one exists would put two writers on one conversation — what a
/// probe did to pane 111 on 2026-10-26.
pub fn conversation_holder(session: &str) -> Option<i32> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    claudes_running(&home)
        .find_map(|(pid, id)| (id == session).then_some(pid))
        .or_else(|| {
            codex_rollouts_open(&home).find_map(|(pid, path)| {
                crate::session::is_codex_rollout_of(&path, &home, session).then_some(pid)
            })
        })
}

/// Every conversation a live process on this machine has open, whichever
/// window or terminal it is in. One pass over `/proc`, so ask from a thread
/// that can wait.
pub fn open_conversations(home: &std::path::Path) -> std::collections::HashSet<String> {
    let codex =
        codex_rollouts_open(home).filter_map(|(_, path)| crate::session::rollout_uuid(&path));
    claudes_running(home)
        .map(|(_, id)| id)
        .chain(codex)
        .collect()
}

/// The Claude Codes running now, each with its conversation, by the file each
/// keeps about itself.
fn claudes_running(home: &std::path::Path) -> impl Iterator<Item = (i32, String)> {
    let files = std::fs::read_dir(home.join(".claude/sessions"));
    files.into_iter().flatten().flatten().filter_map(|entry| {
        let name = entry.file_name();
        let pid: i32 = name.to_str()?.strip_suffix(".json")?.parse().ok()?;
        let text = std::fs::read_to_string(entry.path()).ok()?;
        let report = agentrest::parse_self_report(&text, pid)?;
        let id = report.session_id?;
        (!pid_ended(pid, report.started)).then_some((pid, id))
    })
}

/// The Codex rollouts live processes hold open. Read from `/proc`: a scan,
/// for a person's key or press and not for any tick.
fn codex_rollouts_open(home: &std::path::Path) -> impl Iterator<Item = (i32, std::path::PathBuf)> {
    let root = home.join(".codex/sessions");
    let processes = std::fs::read_dir("/proc");
    processes
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(move |entry| {
            let pid: Option<i32> = entry.file_name().to_str().and_then(|n| n.parse().ok());
            let fds = pid.and_then(|_| std::fs::read_dir(entry.path().join("fd")).ok());
            let root = root.clone();
            let held = fds.into_iter().flatten().flatten().filter_map(move |fd| {
                let path = std::fs::read_link(fd.path()).ok()?;
                path.starts_with(&root).then_some((pid?, path))
            });
            held.collect::<Vec<_>>()
        })
}

/// What must outlive a window: which panes are asleep (and how they wake),
/// which the person pinned awake, and the wakes of the last day. Keyed by the
/// host's pane id, because a sleep means something only while that pane's
/// shell is alive, and a window of an older build that does not know this
/// file just shows the shell.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Store {
    /// The run of the session host whose pane numbers these records use
    /// (`hostctl::run_of`). `None` from an older build, and from a window with
    /// no host, whose records use none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default)]
    pub asleep: std::collections::BTreeMap<String, Asleep>,
    /// Sleepers whose pane has no host number, by conversation: the session
    /// host refused the pane while a window was restoring, so its shell is the
    /// window's own (issue 1656). The saved leaf finds its record here by the
    /// conversation its resume line names.
    #[serde(default)]
    pub unhosted: std::collections::BTreeMap<String, Asleep>,
    #[serde(default)]
    pub keep_awake: std::collections::BTreeSet<u64>,
    /// Keep warm, by pane: what a person chose and until when (`keepwarm.rs`).
    /// Kept so a window swap does not end it; a window of an older build
    /// ignores the table, and so does nothing to the pane.
    #[serde(default)]
    pub keep_warm: std::collections::BTreeMap<String, crate::keepwarm::KeepWarm>,
    /// Wakes, oldest first: an agent's old shell pid and the one it woke
    /// behind. Kept so a window swap does not forget them, and an MCP caller
    /// holding an old pid is still told where the agent went; read by a person
    /// too, when something has gone wrong and they want to know what moved.
    #[serde(default)]
    pub woke: Vec<WakeRecord>,
}

/// One pane a restore put in a saved leaf's place without the terminal that
/// leaf had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    /// The saved pane it stands in for, if any.
    pub was: Option<u64>,
    /// The number the host gave it. `None` when the host refused it and its
    /// shell is the window's own.
    pub now: Option<u64>,
    /// Its agent's sleep, when the restore left it asleep.
    pub asleep: Option<Asleep>,
}

impl Store {
    /// The same records under the numbers a restore just gave out.
    ///
    /// **A sleep this is told of is in the store it returns**, under the pane's
    /// number if it has one and under its conversation if it has none. Losing
    /// it would leave an agent nothing offers to wake.
    ///
    /// `fresh` is every pane that restore started. A new host counts from 1, so
    /// an old number can be another pane's new one; what was filed under either
    /// is cleared before anything is filed again. Which of them sleep is the
    /// restore's to say, never read off an old number here. A pane that was not
    /// started fresh keeps its number and its records.
    ///
    /// `another_host` is that the pins here were filed under another host's
    /// numbers. None of those is a pane now, so only what a fresh pane stands
    /// in for is kept; the sleeps are already this host's ([`Store`] as
    /// `plan_restore` leaves it).
    pub fn refiled(&self, fresh: &[Restored], another_host: bool) -> Store {
        let mut next = self.clone();
        // Only a pane of the window that has just opened can be without a
        // number, and this restore has named every one of those.
        next.unhosted.clear();
        if another_host {
            next.keep_warm.clear();
            next.keep_awake.clear();
        }
        let was = fresh.iter().filter_map(|r| r.was.filter(|_| !another_host));
        for pane in was.chain(fresh.iter().filter_map(|r| r.now)) {
            next.asleep.remove(&pane.to_string());
            next.keep_warm.remove(&pane.to_string());
            next.keep_awake.remove(&pane);
        }
        for Restored { was, now, asleep } in fresh {
            let Some(now) = now else {
                if let Some(asleep) = asleep {
                    next.unhosted.insert(asleep.session.clone(), asleep.clone());
                }
                continue;
            };
            if let Some(asleep) = asleep {
                next.asleep.insert(now.to_string(), asleep.clone());
            }
            let Some(was) = was else { continue };
            if let Some(warm) = self.keep_warm.get(&was.to_string()) {
                next.keep_warm.insert(now.to_string(), warm.clone());
            }
            if self.keep_awake.contains(was) {
                next.keep_awake.insert(*now);
            }
        }
        next
    }

    /// The sleep of a saved leaf: the one filed under its pane's number if that
    /// is its conversation's, else the one filed for its conversation anywhere.
    ///
    /// The second look is for a leaf whose number says nothing. A host refused
    /// its pane, so it has none; or the window died between writing these
    /// records under new numbers and writing the layout that names them, so it
    /// still has an old one. `conversation` is `None` when the leaf's line names
    /// none, and then the number is all there is to go by.
    pub fn sleep_of(&self, pane: Option<u64>, conversation: Option<&str>) -> Option<&Asleep> {
        pane.and_then(|pane| self.asleep.get(&pane.to_string()))
            .filter(|a| conversation.is_none_or(|c| c == a.session))
            .or_else(|| {
                let conversation = conversation?;
                self.unhosted
                    .values()
                    .chain(self.asleep.values())
                    .find(|a| a.session == conversation)
            })
    }
}

/// One wake, as the store keeps it. Only a wake whose new pid is known is
/// written; a record with no destination would explain nothing.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WakeRecord {
    pub from_pid: u32,
    pub to_pid: u32,
    /// The conversation the agent resumed.
    pub agent: String,
    /// When it woke, in Unix milliseconds.
    pub at_ms: u64,
}

pub fn store_path(session: &str) -> PathBuf {
    let key: String = session
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    wake_dir()
        .parent()
        .map(|p| p.join(format!("rest-{key}.toml")))
        .unwrap_or_else(|| PathBuf::from(format!("rest-{key}.toml")))
}

pub fn load_store(session: &str) -> Store {
    std::fs::read_to_string(store_path(session))
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_store(session: &str, store: &Store) {
    if let Ok(body) = toml::to_string(store) {
        let path = store_path(session);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = crate::session::write_atomic(&path, &body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A conversation is open while the process that said so runs: this test,
    /// here. A report left behind by one that was killed does not count, not
    /// even when its pid is another process's now.
    #[test]
    fn a_conversation_is_open_while_the_process_that_said_so_runs() {
        const RUNS: &str = "aaaa1111-1111-2222-3333-444455556666";
        const KILLED: &str = "bbbb2222-1111-2222-3333-444455556666";
        const REUSED: &str = "cccc3333-1111-2222-3333-444455556666";
        const CODEX: &str = "dddd4444-1111-7222-8333-444455556666";
        const SHUT: &str = "eeee5555-1111-7222-8333-444455556666";
        let dir = crate::testsync::Scratch::new("open-conversations");
        let home = dir.path().to_path_buf();
        let said = home.join(".claude/sessions");
        std::fs::create_dir_all(&said).unwrap();
        let me = std::process::id() as i32;
        let start = start_of(me).unwrap();
        let report = |pid: i32, id: &str, start: u64| {
            let text = format!(r#"{{"pid":{pid},"sessionId":"{id}","procStart":"{start}"}}"#);
            std::fs::write(said.join(format!("{pid}.json")), text).unwrap();
        };
        report(me, REUSED, start + 1);
        report(i32::MAX, KILLED, start);
        let days = home.join(".codex/sessions/2026/12/28");
        std::fs::create_dir_all(&days).unwrap();
        let rollout = |id: &str| days.join(format!("rollout-2026-12-28T08-04-22-{id}.jsonl"));
        std::fs::write(rollout(SHUT), "{}").unwrap();
        assert!(open_conversations(&home).is_empty());
        let held = std::fs::File::create(rollout(CODEX)).unwrap();
        report(me, RUNS, start);
        let open = open_conversations(&home);
        drop(held);
        let want = [RUNS, CODEX].map(String::from);
        assert_eq!(open, want.into_iter().collect());
    }

    /// The wakes ride the rest store's own file and come back whole, and a
    /// file an older window wrote, with no wakes in it, still loads.
    #[test]
    fn the_store_keeps_its_wakes_and_reads_an_older_file() {
        let store = Store {
            woke: vec![WakeRecord {
                from_pid: 200,
                to_pid: 300,
                agent: "conv".into(),
                at_ms: 7,
            }],
            ..Default::default()
        };
        let back: Store = toml::from_str(&toml::to_string(&store).unwrap()).unwrap();
        assert_eq!(back, store);
        let older: Store = toml::from_str("keep_awake = [4]\n").unwrap();
        assert!(older.woke.is_empty());
        assert!(older.keep_awake.contains(&4));
    }

    /// An agent slower to go than the sleep's wait is not "did not stop": it
    /// is followed up, and once it has gone, even as a zombie its parent has
    /// not reaped yet, it reads as ended, so the pane is recorded asleep. Here
    /// a real process stands in for a slow agent: it takes SIGTERM, lingers a
    /// second and a half, and exits.
    ///
    /// Mutation-tested: `pid_ended` that ignores a zombie, or a sleep that
    /// returns early as gone, fails this.
    #[test]
    fn an_agent_slower_than_the_wait_is_still_seen_to_end() {
        let mut child = std::process::Command::new("sh")
            .args([
                "-c",
                "trap 'sleep 1.5; exit 0' TERM; while :; do sleep 0.05; done",
            ])
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        // Let the shell install its trap before it is signalled.
        std::thread::sleep(Duration::from_millis(300));
        let (gone, start) = signal_and_wait(pid, Duration::from_millis(200)).unwrap();
        assert!(!gone);
        assert!(start.is_some(), "its start time was read");
        assert!(!pid_ended(pid, start), "still running inside its trap");
        // The same pid with another start time is another process.
        assert!(
            pid_ended(pid, start.map(|s| s + 1)),
            "a reused pid is not the agent"
        );
        let t = Instant::now();
        while !pid_ended(pid, start) {
            assert!(t.elapsed() < Duration::from_secs(10), "never seen to end");
            std::thread::sleep(Duration::from_millis(25));
        }
        // Ended while still unreaped: a zombie is gone for the sleep's purposes.
        assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());
        child.wait().unwrap();
        assert!(pid_ended(pid, start));
    }

    /// The state and start time are read after the name's last parenthesis,
    /// so a program that names itself with spaces and parentheses cannot shift
    /// them; and a line that cannot be read is not an ending.
    #[test]
    fn a_stat_line_is_read_past_a_hostile_name() {
        let line = "4242 (evil) Z 1 2 3) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10";
        assert_eq!(stat_of(line), Some(("S".to_string(), Some(987654))));
        assert_eq!(stat_of("garbage"), None);
    }

    #[test]
    fn a_launch_line_names_its_harness_and_an_old_record_reads_as_unknown() {
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            program_of(&argv(&["/usr/bin/node", "/opt/claude/cli.js"])),
            None
        );
        assert_eq!(
            program_of(&argv(&["/home/p/.local/bin/claude", "--model", "opus"])).as_deref(),
            Some("CLAUDE")
        );
        assert_eq!(
            program_of(&argv(&["codex", "resume", "x"])).as_deref(),
            Some("CODEX")
        );
        assert_eq!(program_of(&argv(&["bash"])), None);
        // A sleep written before the harness was kept reads as unknown, not Claude.
        let old: Asleep =
            toml::from_str("since_ms = 1\nsession = \"s\"\nwake_file = \"/w.sh\"\n").unwrap();
        assert_eq!(old.program, None);
    }

    #[test]
    fn the_store_round_trips_and_an_empty_one_reads_as_nothing_asleep() {
        let mut store = Store::default();
        store.asleep.insert(
            "12".into(),
            Asleep {
                since_ms: 1,
                session: "abc".into(),
                wake_file: PathBuf::from("/w/abc.sh"),
                model: Some("opus".into()),
                program: Some("CODEX".into()),
            },
        );
        store.keep_awake.insert(4);
        let back: Store = toml::from_str(&toml::to_string(&store).unwrap()).unwrap();
        assert_eq!(back, store);
        let empty: Store = toml::from_str("").unwrap();
        assert!(empty.asleep.is_empty() && empty.keep_awake.is_empty());
    }

    /// A new host counts its panes from 1, so old and new numbers overlap: here
    /// pane 2's new number is 1 and pane 3's is 2. Each record follows its own
    /// pane, a record of a pane no longer in the layout does not land on the
    /// pane that took its number, and a pane that kept its terminal keeps its
    /// record (issue 1653).
    #[test]
    fn records_follow_their_panes_to_a_new_hosts_numbers() {
        let asleep = |session: &str| Asleep {
            since_ms: 1,
            session: session.into(),
            wake_file: PathBuf::from("/w.sh"),
            model: None,
            program: None,
        };
        let mut store = Store::default();
        for (pane, session) in [(1, "closed"), (2, "two"), (3, "three"), (40, "bound")] {
            store.asleep.insert(pane.to_string(), asleep(session));
        }
        store.keep_awake.insert(9);
        let started = |was: Option<u64>, now| Restored {
            was,
            now: Some(now),
            asleep: was.and_then(|was| store.sleep_of(Some(was), None).cloned()),
        };
        let fresh = [
            started(Some(2), 1),
            started(Some(3), 2),
            started(Some(9), 3),
            started(None, 4),
        ];
        let next = store.refiled(&fresh, false);
        let filed: Vec<(&str, &str)> = next
            .asleep
            .iter()
            .map(|(pane, a)| (pane.as_str(), a.session.as_str()))
            .collect();
        assert_eq!(filed, [("1", "two"), ("2", "three"), ("40", "bound")]);
        assert_eq!(next.keep_awake.iter().copied().collect::<Vec<_>>(), [3]);
        assert_eq!(store.refiled(&[], false), store);
    }

    fn s(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn the_wake_script_execs_the_launch_line_word_for_word() {
        let script = wake_script(
            &s(&[
                "/home/p/.local/bin/claude",
                "--append-system-prompt",
                "it's $x",
                "--resume",
                "abc-1",
            ]),
            Some(Path::new("/home/p/it's here")),
        );
        assert!(
            script.contains("\np=/home/p/.local/bin/claude\n"),
            "{script}"
        );
        assert!(
            script.contains("\ncd -- '/home/p/it'\\''s here' || "),
            "{script}"
        );
        assert!(
            script.ends_with("exec \"$p\" --append-system-prompt 'it'\\''s $x' --resume abc-1\n"),
            "{script}"
        );
    }

    /// The script as builds before the folder and the fallback wrote it.
    fn old_script(line: &[String]) -> String {
        let words: Vec<String> = line.iter().map(|w| agentrest::shell_quote(w)).collect();
        format!(
            "# Written by Terminal Delight when this agent went to sleep.\n\
             for _ in $(seq 60); do read -r cg < /proc/self/cgroup; case $cg in *td-pane-*) break ;; esac; sleep 0.05; done\n\
             export TD_WOKE=1\n\
             exec {}\n",
            words.join(" ")
        )
    }

    /// Run a wake script the way the window does, with `PATH` as given, and
    /// read back what the stand-in agent saw: its folder, then its words.
    fn run_wake(script: &Path, path: &str, log: &Path) -> (i32, String, Option<Vec<String>>) {
        let _ = std::fs::remove_file(log);
        let out = std::process::Command::new("/bin/bash")
            .arg(script)
            .current_dir("/")
            .env("PATH", path)
            .env("LOG", log)
            .output()
            .unwrap();
        let seen = std::fs::read_to_string(log)
            .ok()
            .map(|t| t.lines().map(str::to_owned).collect());
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            seen,
        )
    }

    /// A wake goes back to the folder the agent worked in, wherever the pane's
    /// shell has wandered, and still starts when the program it slept with has
    /// gone; it refuses, saying why, when neither can be done.
    #[test]
    fn a_wake_runs_in_its_own_folder_and_survives_its_program_going() {
        let dir = std::env::temp_dir().join(format!("td-wake-script-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (bin, work) = (dir.join("bin"), dir.join("it's work"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let agent = bin.join("claude");
        crate::testsync::write_program(
            &agent,
            "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$@\" > \"$LOG\"\n",
        );
        let (script, log) = (dir.join("wake.sh"), dir.join("seen"));
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let words = ["--model", "it's $HOME `x`", "--resume", "abc-1"];
        let expect: Vec<String> = std::iter::once(work.to_string_lossy().into_owned())
            .chain(words.iter().map(|w| w.to_string()))
            .collect();
        let line = |program: &str| {
            std::iter::once(program.to_owned())
                .chain(words.iter().map(|w| w.to_string()))
                .collect::<Vec<_>>()
        };

        std::fs::write(
            &script,
            wake_script(&line(&agent.to_string_lossy()), Some(&work)),
        )
        .unwrap();
        let (code, err, seen) = run_wake(&script, "/usr/bin:/bin", &log);
        assert_eq!((code, seen.as_ref()), (0, Some(&expect)), "{err}");

        let gone = dir.join("removed-launcher/bin/claude");
        std::fs::write(
            &script,
            wake_script(&line(&gone.to_string_lossy()), Some(&work)),
        )
        .unwrap();
        let (code, err, seen) = run_wake(&script, &path, &log);
        assert_eq!((code, seen.as_ref()), (0, Some(&expect)), "{err}");
        assert!(err.contains("the program it slept with is gone"), "{err}");

        // A folder of its own: this machine may have a real agent in /usr/bin.
        let none = dir.join("no-agents");
        std::fs::create_dir_all(&none).unwrap();
        let (code, err, seen) = run_wake(&script, &none.to_string_lossy(), &log);
        assert_eq!((code, seen), (127, None));
        assert!(
            err.contains("cannot wake: claude is not installed"),
            "{err}"
        );

        let elsewhere = dir.join("moved");
        std::fs::write(
            &script,
            wake_script(&line(&agent.to_string_lossy()), Some(&elsewhere)),
        )
        .unwrap();
        let (code, err, seen) = run_wake(&script, &path, &log);
        assert_eq!((code, seen), (1, None));
        assert!(err.contains("the folder it worked in is gone"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The broken wake Parker hit on 2026-11-07, after the fix had shipped: a
    /// window from before it wrote the line, and the folder it named was
    /// pruned while the agent slept. The window repairs it as it wakes.
    #[test]
    fn an_old_wake_script_is_repaired_just_before_it_runs() {
        let sid = "7f4a8d2f-d20f-4115-9a66-de8dc2ae1fb3";
        let dir = std::env::temp_dir().join(format!("td-wake-heal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let runs = dir.join("terminal-delight/skill-receipts/runs");
        let run = runs.join("2232830-99tvn9kn");
        let run_text = run.to_string_lossy().into_owned();
        let settings = format!("{run_text}/settings.json");
        let real = "/bin/sh";
        let bridged = s(&[
            real,
            "--add-dir",
            &run_text,
            "--settings",
            &settings,
            "--model",
            "opus",
            "--resume",
            sid,
        ]);
        std::fs::create_dir_all(&run).unwrap();
        let script = dir.join(format!("{sid}.sh"));

        // Its folder is still there: the line starts as written, untouched.
        std::fs::write(&script, old_script(&bridged)).unwrap();
        assert_eq!(heal_wake_script(&script), None);
        assert_eq!(
            std::fs::read_to_string(&script).unwrap(),
            old_script(&bridged)
        );

        // Pruned: it goes back through the bridge, the folder forgotten.
        std::fs::remove_dir_all(&run).unwrap();
        let note = heal_wake_script(&script).expect("repaired");
        assert!(note.contains("wakes through the bridge"), "{note}");
        let healed = std::fs::read_to_string(&script).unwrap();
        assert!(!healed.contains(&run_text), "{healed}");
        let program = healed.lines().find_map(|l| l.strip_prefix("p=")).unwrap();
        assert!(
            program.contains("/skill-manager/") && program.ends_with("/bin/claude"),
            "{healed}"
        );
        assert!(
            healed.ends_with(&format!("exec \"$p\" --model opus --resume {sid}\n")),
            "{healed}"
        );
        assert_eq!(
            heal_wake_script(&script),
            None,
            "a repaired script is today's form"
        );

        // A Codex the bridge started, the same way, through its own shim.
        let socket = format!("unix://{}/codex.sock", runs.join("41-codexrun").display());
        let codex = s(&[
            "/usr/bin/codex",
            "--remote",
            &socket,
            "--model",
            "o3",
            "resume",
            sid,
        ]);
        std::fs::write(&script, old_script(&codex)).unwrap();
        assert!(heal_wake_script(&script).is_some());
        let healed = std::fs::read_to_string(&script).unwrap();
        assert!(!healed.contains("codex.sock"), "{healed}");
        let program = healed.lines().find_map(|l| l.strip_prefix("p=")).unwrap();
        assert!(program.ends_with("/bin/codex"), "{healed}");
        assert!(
            healed.ends_with(&format!("exec \"$p\" --model o3 resume {sid}\n")),
            "{healed}"
        );

        // An old script whose program is gone gains the fallback, words kept.
        let gone = s(&["/nowhere/bin/claude", "--model", "it's", "--resume", sid]);
        std::fs::write(&script, old_script(&gone)).unwrap();
        assert!(heal_wake_script(&script)
            .unwrap()
            .contains("program it slept with is gone"));
        let healed = std::fs::read_to_string(&script).unwrap();
        assert!(healed.contains("\np=/nowhere/bin/claude\n"), "{healed}");
        assert!(healed.ends_with(&format!("exec \"$p\" --model 'it'\\''s' --resume {sid}\n")));

        // A line this build cannot read exactly is never rewritten.
        let odd = "exec /nowhere/claude --resume $SID\n";
        std::fs::write(&script, odd).unwrap();
        assert_eq!(heal_wake_script(&script), None);
        assert_eq!(std::fs::read_to_string(&script).unwrap(), odd);
        // Nor is a plain one that still starts.
        let fine = s(&[real, "--resume", sid]);
        std::fs::write(&script, old_script(&fine)).unwrap();
        assert_eq!(heal_wake_script(&script), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shell_words_reads_back_exactly_what_shell_quote_wrote() {
        let words = s(&[
            "/a/b",
            "it's",
            "$HOME",
            "`x`",
            "a b",
            "",
            "{\"k\":\"v\"}",
            "-_./=:@%+,",
        ]);
        let line: Vec<String> = words.iter().map(|w| agentrest::shell_quote(w)).collect();
        assert_eq!(shell_words(&line.join(" ")), Some(words));
        assert_eq!(shell_words("a $b"), None);
        assert_eq!(shell_words("'open"), None);
    }

    /// The sleep path itself reads a bridged Claude's line back through the
    /// bridge, and leaves a Codex's and an unbridged Claude's to their own rules.
    #[test]
    fn sleep_wakes_a_claude_the_bridge_started_through_the_bridge() {
        let sid = "f5ae3d94-e006-45e5-9ec4-93b1934624c2";
        let state = std::env::temp_dir().join(format!("td-rest-bridged-{}", std::process::id()));
        let run = state.join("terminal-delight/skill-receipts/runs/790289-omeil8k1");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("settings.json"), "{}").unwrap();
        let run_text = run.to_string_lossy().into_owned();
        let settings = format!("{run_text}/settings.json");
        let bridged = s(&[
            "/home/p/.local/bin/claude",
            "--add-dir",
            &run_text,
            "--settings",
            &settings,
            "--model",
            "opus",
        ]);
        for agent in [Some(Agent::Claude), None] {
            let wake = wake_line(agent, &bridged, sid).unwrap();
            assert!(
                wake[0].contains("/skill-manager/") && wake[0].ends_with("/bin/claude"),
                "{wake:?}"
            );
            assert_eq!(&wake[1..], ["--model", "opus", "--resume", sid]);
            assert!(!wake.iter().any(|w| w.contains(&run_text)), "{wake:?}");
        }
        std::fs::remove_dir_all(&state).unwrap();

        let plain = s(&["/home/p/.local/bin/claude", "--model", "opus"]);
        assert_eq!(
            wake_line(Some(Agent::Claude), &plain, sid).unwrap(),
            agentrest::wake_argv(&plain, sid).unwrap()
        );
        let codex = s(&["codex", "--model", "o3"]);
        assert_eq!(
            wake_line(Some(Agent::Codex), &codex, sid),
            agentrest::codex_wake_argv(&codex, sid)
        );

        // A Codex the bridge started wakes through the bridge, not its socket.
        let socket = "unix:///s/terminal-delight/skill-receipts/runs/88-ab/codex.sock";
        let bridged = s(&["/usr/bin/codex", "--remote", socket, "--model", "o3"]);
        let wake = wake_line(Some(Agent::Codex), &bridged, sid).unwrap();
        assert!(
            wake[0].contains("/skill-manager/") && wake[0].ends_with("/bin/codex"),
            "{wake:?}"
        );
        assert_eq!(&wake[1..], ["--model", "o3", "resume", sid]);
    }

    /// The end of a conversation is read in whole lines: a read that starts
    /// mid-file drops the piece of a line it starts in, and a wakeup called
    /// last in a long conversation is still found. No file reads as none.
    #[test]
    fn the_end_of_a_conversation_is_read_in_whole_lines_and_finds_the_last_wakeup() {
        let home = std::env::temp_dir().join(format!("td-rest-tail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let cwd = std::path::Path::new("/home/p/loop-on-ci");
        let here = home
            .join(".claude/projects")
            .join(crate::session::claude_slug("/home/p/loop-on-ci"));
        std::fs::create_dir_all(&here).unwrap();
        let id = "4b2c4f7e-9b1d-4a52-8f7a-0c1d2e3f4a5b";
        assert_eq!(conversation_tail(&home, cwd, id, 1024).unwrap(), None);

        let filler = format!("{{\"type\":\"user\",\"text\":\"{}\"}}\n", "x".repeat(200));
        let call = "{\"type\":\"assistant\",\"timestamp\":\"2026-11-10T18:00:00Z\",\
                    \"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t\",\
                    \"name\":\"ScheduleWakeup\",\"input\":{\"delaySeconds\":1200}}]}}\n";
        std::fs::write(here.join(format!("{id}.jsonl")), filler.repeat(50) + call).unwrap();
        let tail = conversation_tail(&home, cwd, id, 1024).unwrap().unwrap();
        assert!(tail.len() < 1024 && tail.ends_with(call));
        assert!(
            tail.lines()
                .all(|l| serde_json::from_str::<serde_json::Value>(l).is_ok()),
            "every line whole"
        );
        let called = crate::flyout::rfc3339_ms("2026-11-10T18:00:00Z").unwrap() as u64;
        assert!(agentrest::wakeup_pending(&tail, called + 600_000));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A job is found however far back it was made, each look reads on from the
    /// last, and a line caught half written is read once it is whole.
    #[test]
    fn a_conversation_is_read_on_from_where_the_last_look_stopped() {
        use std::io::Write;
        let home = std::env::temp_dir().join(format!("td-rest-jobs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let cwd = std::path::Path::new("/home/p/nightly");
        let id = "4b2c4f7e-9b1d-4a52-8f7a-0c1d2e3f4a5b";
        let file = conversation_file(&home, cwd, id).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let made = "{\"type\":\"user\",\"timestamp\":\"2026-12-04T18:11:06Z\",\
                    \"toolUseResult\":{\"id\":\"ddebd4ee\",\"recurring\":true,\
                    \"nextFireAt\":1796413620000,\"maxAgeMs\":2592000000}}\n";
        let filler = format!("{{\"type\":\"user\",\"text\":\"{}\"}}\n", "x".repeat(200));
        std::fs::write(&file, made.to_owned() + &filler.repeat(2_000)).unwrap();
        let now = 1_796_500_000_000;

        let tail = conversation_tail(&home, cwd, id, agentrest::WAKEUP_TAIL);
        assert!(
            !tail.unwrap().unwrap().contains("ddebd4ee"),
            "past the tail"
        );
        let first = read_jobs(None, &home, cwd, id).unwrap();
        assert!(first.jobs.pending(now));
        assert_eq!(first.upto, std::fs::metadata(&file).unwrap().len());

        // Cancelled, in a line written in two halves.
        let gone = "{\"type\":\"user\",\"toolUseResult\":{\"id\":\"ddebd4ee\"}}\n";
        let append = |text: &str| {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&file)
                .unwrap();
            f.write_all(text.as_bytes()).unwrap();
        };
        append(&gone[..30]);
        let half = read_jobs(Some(first.clone()), &home, cwd, id).unwrap();
        assert_eq!(half, first, "half a line says nothing yet");
        append(&gone[30..]);
        let whole = read_jobs(Some(half), &home, cwd, id).unwrap();
        assert!(!whole.jobs.pending(now));
        assert_eq!(whole.upto, first.upto + gone.len() as u64);

        // Another conversation, or this one cut short, is read from its start.
        std::fs::write(&file, made).unwrap();
        assert!(read_jobs(Some(whole), &home, cwd, id)
            .unwrap()
            .jobs
            .pending(now));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn only_a_conversation_claude_has_saved_where_the_wake_looks_may_sleep() {
        let home = std::env::temp_dir().join(format!("td-rest-saved-{}", std::process::id()));
        let cwd = std::path::Path::new("/home/p/job-search-aug-2026");
        let projects = home.join(".claude/projects");
        let here = projects.join(crate::session::claude_slug("/home/p/job-search-aug-2026"));
        std::fs::create_dir_all(&here).unwrap();
        let id = "c159b064-501c-4a50-b539-f4a64b4d6601";

        // Started, never spoken to: Claude has an id and no file for it.
        assert!(!conversation_saved(&home, cwd, id));
        std::fs::write(here.join(format!("{id}.jsonl")), "").unwrap();
        assert!(
            !conversation_saved(&home, cwd, id),
            "an empty file holds no conversation"
        );
        std::fs::write(here.join(format!("{id}.jsonl")), "{\"type\":\"user\"}\n").unwrap();
        assert!(conversation_saved(&home, cwd, id));
        // Saved, but under another directory: a wake from this one cannot open it.
        assert!(!conversation_saved(
            &home,
            std::path::Path::new("/home/p/elsewhere"),
            id
        ));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_model_is_read_from_either_spelling() {
        assert_eq!(
            model_of(&s(&["claude", "--model", "opus"])).as_deref(),
            Some("opus")
        );
        assert_eq!(
            model_of(&s(&["claude", "--model=opus"])).as_deref(),
            Some("opus")
        );
        assert_eq!(model_of(&s(&["claude"])), None);
    }
}
