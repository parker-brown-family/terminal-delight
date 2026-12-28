//! LAUNCH AN AGENT — a button where a command line used to be.
//!
//! Opening an agent in a terminal costs a person four things they have to know
//! by heart: where the project is, what the binary is called, which flag sets
//! the model, and what to type first. That is fine for someone who types
//! `cd ../W<tab>` faster than they can read a menu, and it is a wall for
//! everyone else — which is most people, including most of the people who
//! would get the most out of an agent.
//!
//! So: a pane, a button, three choices and a project.
//!
//! # This module is a string builder, and that is the point
//!
//! There is no process management here, because there does not need to be any.
//! The session host already spawns terminals and already types a *recipe* into
//! a fresh one — that is how a restored `claude --resume <id>` pane comes back
//! after a restart. A launcher is therefore a recipe builder plus a directory,
//! and the whole feature reduces to two things this window can already do.
//!
//! # How the agent learns about the workbench
//!
//! Two ways, and the split matters because only one of them is ours to give.
//!
//! Claude Code takes `--append-system-prompt`, so a pane this window launched
//! carries the briefing from its first token. Codex receives the packet in its
//! supported initial PROMPT argument, leaving its own configured instructions
//! intact. A custom local command receives a file or context argument through
//! local-agent.toml. Every launcher path uses the same packet and bundled kit.
//! Agents compute their drop directory from TD_SESSION and TD_PANE_ID.
//!
//! A Claude agent the person started by TYPING gets the same packet from a
//! `SessionStart` hook running `terminal-delight briefing`, once they have said
//! yes to it ([`crate::briefhook`]). Every line the launcher types carries
//! [`BRIEFED_ENV`], so that hook stays quiet in a pane this module already
//! briefed rather than handing it the same page twice.

use std::path::{Path, PathBuf};

/// Which agent program to start.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Harness {
    Claude,
    Codex,
    Local,
}

impl Harness {
    pub const ALL: [Harness; 3] = [Harness::Claude, Harness::Codex, Harness::Local];

    pub fn binary(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
            Harness::Local => "local",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
            Harness::Local => "local",
        }
    }

    /// The chip's word in `l`. [`Self::label`] is also the stored word
    /// ([`Self::from_label`]), so it stays English; only `local` is an
    /// ordinary word — `claude` and `codex` are product names.
    pub fn label_in(self, l: crate::lang::Lang) -> &'static str {
        match self {
            Harness::Local => l.strings().parts.launcher_harness_local,
            _ => self.label(),
        }
    }

    /// The harness a stored word names, or `None` if it names none of them.
    ///
    /// The inverse of [`Self::label`], and deliberately the only one: a second
    /// table mapping words to harnesses is how a config file starts saying
    /// `claude` and meaning codex.
    pub fn from_label(word: &str) -> Option<Harness> {
        Harness::ALL.into_iter().find(|h| h.label() == word)
    }

    /// The file its briefing is written to in the session's folder. A local
    /// model's briefing names the brief kit and the others' does not, and a
    /// launch line reads its file only once the new shell gets to it, so the
    /// two never share one: started together, each would read whichever was
    /// written last.
    pub fn briefing_file(self) -> &'static str {
        match self {
            Harness::Local => "briefing-local.txt",
            Harness::Claude | Harness::Codex => "briefing.txt",
        }
    }

    pub fn models(self, cwd: &Path) -> crate::model_catalog::Snapshot {
        crate::model_catalog::snapshot(self, cwd, None)
    }
}

/// The LAUNCH AGENT panel's height for a given number of matched projects,
/// capped to the window.
///
/// The panel used to be sized as `250 + 30 per row`, and the 250 was the
/// chrome as it stood when the panel had one chip row. Four chip rows, a
/// command preview and a key hint later it needed nearly four hundred, so a
/// filter matching three projects produced a 340-pixel panel whose fixed
/// children could not shrink — and the project list, the only child that
/// could, was squeezed to nothing. Parker, typing `ter` into it: *"I don't see
/// terminal delight"*. The rows were there; they had no height.
///
/// So the chrome is a named number that every fixed child is counted into,
/// and the test below holds that the rows always get their own room on top of
/// it. A filter that matches nothing still gets one row's worth, for the
/// "nothing matches" line.
pub fn panel_height(matched: usize, window_h: f32) -> f32 {
    let rows = matched.clamp(1, MAX_ROWS) as f32;
    (PANEL_CHROME_H + rows * ROW_H).min(window_h - PANEL_MARGIN * 2.)
}

/// Rows drawn at most; the filter is how a person reaches the rest.
pub const MAX_ROWS: usize = 40;
/// One project row.
pub const ROW_H: f32 = 30.;
/// Everything in the panel that is not a project row: the title line, the
/// filter box, five section headers, four chip rows, the command preview and
/// the key hint, with the panel's padding and gaps. Summed from the render,
/// not measured off a screenshot — each part is a number the render names.
pub const PANEL_CHROME_H: f32 = 12. * 2. // padding
    + 8. * 12. // gaps between thirteen children
    + 18. // title line
    + 26. // filter box
    + 5. * 13. // PROJECT · HARNESS · MODEL · EFFORT · REACH headers
    + 4. * 24. // the chip rows
    + 40. // the command line, which wraps to two
    + 12.; // the key hint
/// Clear space kept between the panel and the window's edge.
pub const PANEL_MARGIN: f32 = 16.;

/// A project a pane can be launched into.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Project {
    /// Absolute path.
    pub path: PathBuf,
    /// What the row says — the directory's own name.
    pub name: String,
    /// A git repository, as opposed to a directory that merely exists. Shown,
    /// not filtered on: plenty of real work happens outside a repo. For a
    /// folder on a far machine it is what was seen when it was added, and
    /// false when nobody saw.
    pub repo: bool,
    /// The `machines.toml` machine it is on, for a project added from the
    /// composer on a far machine (`addproject.rs`); `None` is this machine,
    /// which is every project the scan finds.
    pub machine: Option<String>,
}

/// Where to look for projects, in order.
///
/// Roots rather than a recursive sweep of `$HOME`: the logo picker learned
/// that the deep sweep is the slow one, and a project list that takes 600ms to
/// appear is a menu people stop opening.
///
/// The folders come from `roots` in `launch.toml` when it is set, and otherwise
/// from a shipped list of common names. That list used to be one machine's own
/// folders, compiled into every build that shipped (issue #802).
pub fn default_roots(home: &Path) -> Vec<PathBuf> {
    roots_for(crate::launchpref::load().roots.as_deref(), home)
}

/// [`default_roots`] over its inputs. A configured list is taken as written,
/// with a leading `~` read as `home`; with none, the shipped list, which a
/// folder that does not exist costs nothing in, since the scan skips it.
pub fn roots_for(configured: Option<&[String]>, home: &Path) -> Vec<PathBuf> {
    match configured {
        Some(list) => list
            .iter()
            .map(|r| match r.strip_prefix("~") {
                Some(rest) => home.join(rest.trim_start_matches('/')),
                None => PathBuf::from(r),
            })
            .collect(),
        None => ["Work", "work", "src", "code", "projects", "Projects", "dev"]
            .iter()
            .map(|d| home.join(d))
            .chain(std::iter::once(home.to_path_buf()))
            .collect(),
    }
}

/// One level down from each root, newest first.
///
/// Depth one, deliberately. A project is a directory somebody works in, and
/// the ones at depth three are checkouts, build outputs and `node_modules` —
/// which is how a project picker turns into a file browser.
pub fn scan(roots: &[PathBuf], limit: usize) -> Vec<Project> {
    let mut out: Vec<(std::time::SystemTime, Project)> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue; // dotfile directories are not projects
            }
            if seen.contains(&path) {
                continue;
            }
            seen.push(path.clone());
            let when = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            out.push((
                when,
                Project {
                    repo: path.join(".git").exists(),
                    name: name.to_string(),
                    path,
                    machine: None,
                },
            ));
        }
    }
    out.sort_by_key(|(when, _)| std::cmp::Reverse(*when));
    out.into_iter().map(|(_, p)| p).take(limit).collect()
}

/// Rank projects against what has been typed.
///
/// Prefix beats contains, and a repository beats a bare directory at the same
/// score, because the thing being looked for is almost always a checkout.
pub fn filter(projects: &[Project], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    let mut scored: Vec<(u8, usize)> = projects
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let name = p.name.to_lowercase();
            let rank = if q.is_empty() {
                2
            } else if name == q {
                0
            } else if name.starts_with(&q) {
                1
            } else if name.contains(&q) {
                2
            } else if p.path.to_string_lossy().to_lowercase().contains(&q) {
                3
            } else {
                return None;
            };
            Some((rank * 2 + u8::from(!p.repo), i))
        })
        .collect();
    scored.sort_by_key(|(rank, i)| (*rank, *i));
    scored.into_iter().map(|(_, i)| i).collect()
}

/// How far a launched agent may reach without asking, in the harness's own
/// terms.
///
/// `Anywhere` is the machine posture and adds nothing to the command line —
/// the launcher prints the same line it printed before this row existed. The
/// other two exist for the one launch in twenty whose first job is to read a
/// stranger's pull request: the agents that were owned in the OpenClaw
/// incidents were the ones with the widest reach reading the least trusted
/// input. It is a dial, not a policy; it changes nothing until touched.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Reach {
    /// Edits inside the project are taken; anything else asks.
    Repo,
    /// The harness's own middle setting — its classifier or its full sandbox.
    Machine,
    /// Whatever the machine's own configuration says. The default.
    #[default]
    Anywhere,
}

impl Reach {
    pub const ALL: [Reach; 3] = [Reach::Repo, Reach::Machine, Reach::Anywhere];

    #[cfg(test)]
    pub fn label(self) -> &'static str {
        match self {
            Reach::Repo => "this repo",
            Reach::Machine => "this machine",
            Reach::Anywhere => "anywhere",
        }
    }

    /// The dial's words in `l`; [`Self::label`] is the English.
    pub fn label_in(self, l: crate::lang::Lang) -> &'static str {
        let p = l.strings().parts;
        match self {
            Reach::Repo => p.launcher_reach_repo,
            Reach::Machine => p.launcher_reach_machine,
            Reach::Anywhere => p.launcher_reach_anywhere,
        }
    }

    /// The word in the launch journal.
    pub fn id(self) -> &'static str {
        match self {
            Reach::Repo => "repo",
            Reach::Machine => "machine",
            Reach::Anywhere => "anywhere",
        }
    }

    /// The flags this reach adds, per harness. Checked against `claude --help`
    /// (2.1.270) and `codex --help` (0.151.0) on this machine, 2026-09-17,
    /// rather than remembered: `--permission-mode` offers `acceptEdits`,
    /// `auto`, `bypassPermissions`, `manual`, `dontAsk`, `plan`; `--sandbox`
    /// offers `read-only`, `workspace-write`, `danger-full-access`.
    pub fn flags(self, harness: Harness) -> Vec<String> {
        let words: &[&str] = match (harness, self) {
            (_, Reach::Anywhere) => &[],
            (Harness::Claude, Reach::Repo) => &["--permission-mode", "acceptEdits"],
            (Harness::Claude, Reach::Machine) => &["--permission-mode", "auto"],
            (Harness::Codex, Reach::Repo) => &["--sandbox", "workspace-write"],
            (Harness::Codex, Reach::Machine) => &["--sandbox", "danger-full-access"],
            (Harness::Local, _) => &[],
        };
        words.iter().map(|w| w.to_string()).collect()
    }
}

/// Where a launch puts the agent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Landing {
    /// Into the pane the panel was opened from, by typing the recipe at its
    /// prompt — the way a person standing in that shell would start it.
    Here,
    /// A new tab, seated in the branch the person is standing in.
    NewTab,
}

/// Which of the two a launch gets.
///
/// **The button already promised this.** `LAUNCH AGENT` is drawn on one
/// surface only — the empty bench of a pane with no agent — under the sentence
/// *"A shell has no agent to present anything. Launch one into this pane."*
/// It then opened a tab somewhere else entirely, which is how a person ends up
/// with the tab they were working in still empty and a new one at the bottom of
/// the window (#508). This is the button keeping its own label.
///
/// `at_a_prompt` is a READING of the pane the panel was opened from, and it is
/// an `Option` because the three answers are three: yes, the foreground process
/// group is the shell itself; no, something is running in there; and nobody has
/// looked — a host-owned pane is born `Unknown` and stays that way until the
/// first classification arrives. Only the first of those is a prompt. An
/// unread pane is not an empty one, and typing a command line into a terminal
/// on the strength of a default would be exactly the invisible write this
/// window exists to refuse.
pub fn landing(at_a_prompt: Option<bool>) -> Landing {
    match at_a_prompt {
        Some(true) => Landing::Here,
        _ => Landing::NewTab,
    }
}

/// The line typed into a pane that is already open, for [`Landing::Here`].
///
/// Three parts, and each one earns its place:
///
/// `^U` first. The gate says the shell is at its prompt; it does not say the
/// prompt is empty, and a half-typed line with a command line appended to it
/// runs as one command — `rm -rf build` plus our recipe is a sentence nobody
/// wrote. Readline discards the line on `^U`, so the worst case is a person
/// seeing their unfinished typing vanish, which beats the worst case of the
/// alternative by a distance.
///
/// Then `cd`, but only when the pane is not already there: a `cd` to where you
/// are is noise in the scrollback, and the scrollback is the record of what
/// this window did to somebody's terminal.
///
/// Then the recipe, and a newline, because a command line nobody pressed enter
/// on is a trap rather than a launch.
pub fn here_line(recipe_line: &str, from: Option<&Path>, to: &Path) -> String {
    let already_there = from.is_some_and(|f| f == to);
    let cd = if already_there {
        String::new()
    } else {
        format!("cd {} && ", shell_quote(&to.to_string_lossy()))
    };
    format!("\u{15}{cd}{recipe_line}\n")
}

/// Everything a launch needs.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Recipe {
    pub harness: Harness,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// How far the agent may reach without asking. See [`Reach`].
    pub reach: Reach,
    /// The directory the terminal starts in.
    pub cwd: PathBuf,
    /// What to say to the agent first, if anything. Optional on purpose: an
    /// agent launched with no instruction is a person who wants to type one.
    pub opener: Option<String>,
    /// A saved Claude conversation to start from, as a fork of it
    /// (`--resume <id> --fork-session`): the new agent has everything said
    /// there, reads it from the cache that conversation already paid for, and
    /// leaves it as it was. Claude only; the caller checks the id is a
    /// session id (`team::session_id_ok`), because it lands on the line.
    pub fork: Option<String>,
}

impl Recipe {
    /// The line the host types into the fresh terminal.
    ///
    /// `briefing` is a file this window wrote; when it is present and the
    /// harness can take one, it becomes an appended system prompt. Read with
    /// `$(cat …)` rather than inlined, because a briefing is several
    /// paragraphs and a several-paragraph shell argument is a quoting bug
    /// waiting for a directory with an apostrophe in it.
    pub fn command_line(&self, briefing: Option<&Path>) -> String {
        let mut parts: Vec<String> = vec![self.harness.binary().to_string()];
        match self.harness {
            Harness::Claude => {
                if let Some(id) = &self.fork {
                    parts.push("--resume".into());
                    parts.push(argument(id));
                    parts.push("--fork-session".into());
                }
                if let Some(model) = &self.model {
                    parts.push("--model".into());
                    parts.push(argument(model));
                }
                if let Some(effort) = &self.effort {
                    parts.push("--effort".into());
                    parts.push(argument(effort));
                }
                parts.extend(self.reach.flags(self.harness));
                if let Some(path) = briefing {
                    parts.push("--append-system-prompt".into());
                    parts.push(format!(
                        "\"$(cat {})\"",
                        shell_quote(&path.to_string_lossy())
                    ));
                }
            }
            Harness::Codex => {
                if let Some(model) = &self.model {
                    parts.push("--model".into());
                    parts.push(argument(model));
                }
                parts.extend(self.reach.flags(self.harness));
                if let Some(effort) = &self.effort {
                    parts.push("-c".into());
                    parts.push(argument(&format!("model_reasoning_effort={effort}")));
                }
            }
            Harness::Local => unreachable!("local launches use command_line_with_adapter"),
        }
        // `--` ends the program's options before the first prompt, which is
        // somebody's words: quoting stops the shell reading it, and only this
        // stops `claude` or `codex` reading `--dangerously-skip-permissions`,
        // or a Markdown bullet, as one of their own flags.
        if self.harness == Harness::Codex {
            if let Some(path) = briefing {
                parts.push("--".into());
                parts.push(context_argument(path, self.opener_words().as_deref()));
                return parts.join(" ");
            }
        }
        if let Some(opener) = self.opener_words() {
            parts.push("--".into());
            parts.push(shell_quote(&opener));
        }
        parts.join(" ")
    }

    /// The first prompt as it can be typed at a shell's prompt.
    ///
    /// Quoting stops the shell reading the words. It does not stop the shell's
    /// line editor reading the keys, and the line is typed: a tab is completion
    /// and vanishes, and a `^U` in something pasted throws away everything
    /// before it, `claude` and the opening quote included, and what follows is
    /// then a command. So control characters go, as they do from every prompt
    /// this window types, and a tab becomes the spaces it stood for.
    fn opener_words(&self) -> Option<String> {
        let words = crate::prompt::clean(self.opener.as_deref()?).replace('\t', "    ");
        (!words.trim().is_empty()).then_some(words)
    }

    /// The system prompt this window appends, if the harness takes one.
    ///
    /// The surface briefing and nothing about effort: effort is a flag on the
    /// same command line now, and a sentence asking for the same thing in
    /// prose would be a second instruction that can drift from the first.
    ///
    /// `kit` is the briefing skill's `SKILL.md` written for this launch, when it
    /// could be written; see [`crate::briefkit`]. The launch itself goes
    /// through [`session_briefing`], which a typed agent's hook shares; this
    /// stays for the tests that read the text for an arbitrary drop directory.
    #[cfg(test)]
    pub fn briefing(&self, drop_dir: &str, kit: Option<&Path>) -> String {
        let kit = kit.map(|p| p.display().to_string());
        crate::surface::launch_briefing(drop_dir, kit.as_deref())
    }

    /// Does this harness take a briefing from us at all?
    pub fn takes_briefing(&self) -> bool {
        true
    }

    /// Prepare the actual kit and packet before starting any supported agent.
    pub fn prepare_briefing(&self, dir: &Path, kit_root: Option<&Path>) -> Result<PathBuf, String> {
        // These errors are only ever drawn in the launcher, so they are said
        // in the reader's language; the OS error inside stays as the OS gave it.
        let p = crate::lang::current().strings().parts;
        let skill = kit_root
            // Native adapters resolve personal exclusions before offering skills.
            // A seed pointer here would bypass that decision.
            .filter(|_| self.harness == Harness::Local)
            .map(crate::briefkit::write)
            .transpose()
            .map_err(|e| crate::lang::fill(p.launcher_err_kit, &[("e", &e.to_string())]))?;
        let text = session_briefing(dir, skill.as_deref());
        write_briefing(dir, self.harness.briefing_file(), &text)
            .map_err(|e| crate::lang::fill(p.launcher_err_briefing, &[("e", &e.to_string())]))
    }

    /// The same validated command is used by the launch and its preview.
    pub fn command_line_with_adapter(
        &self,
        briefing: Option<&Path>,
        adapter: Option<&LocalAdapter>,
    ) -> Result<String, String> {
        if self.harness != Harness::Local {
            let line =
                crate::skills::launch_line(self.command_line(briefing), self.harness.binary());
            let line = match briefing {
                Some(_) => format!("{BRIEFED_ENV}=1 {line}"),
                None => line,
            };
            return Ok(with_desktop_environment(&line, |key| {
                std::env::var(key).ok()
            }));
        }
        let p = crate::lang::current().strings().parts;
        if self.reach != Reach::Anywhere {
            return Err(p.launcher_err_local_reach.into());
        }
        let path = briefing.ok_or(p.launcher_err_local_briefing)?;
        let line = adapter
            .ok_or(p.launcher_err_local_configure)?
            .command_line(path, self.opener_words().as_deref())?;
        Ok(with_desktop_environment(&line, |key| {
            std::env::var(key).ok()
        }))
    }
}

/// A persistent host can predate the desktop login. Carry the launching
/// window's display connection to the agent, including into an existing shell.
/// Missing values remain absent; never invent a display or forward unrelated env.
fn argument(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_.=".contains(character))
    {
        value.to_string()
    } else {
        shell_quote(value)
    }
}

fn with_desktop_environment(line: &str, read: impl Fn(&str) -> Option<String>) -> String {
    let assignments: Vec<_> = crate::hostproto::DESKTOP_KEYS
        .into_iter()
        .filter_map(|key| {
            read(key)
                .filter(|value| !value.is_empty())
                .map(|value| format!("{key}={}", shell_quote(&value)))
        })
        .collect();
    if assignments.is_empty() {
        line.to_string()
    } else {
        format!("env {} {line}", assignments.join(" "))
    }
}

/// The briefing a session's panes are handed, with `dir` the session's
/// surfaces directory and `skill` the kit's `SKILL.md`, when it could be
/// written.
///
/// One function for the two ways an agent hears it — the launcher's
/// `briefing.txt` and `terminal-delight briefing`'s stdout — so a typed agent
/// and a launched one are told the same thing, byte for byte. Per SESSION, not
/// per pane: the agent computes its own drop directory from `$TD_PANE_ID`.
pub fn session_briefing(dir: &Path, skill: Option<&Path>) -> String {
    let kit = skill.map(|p| p.display().to_string());
    crate::surface::launch_briefing(&format!("{}/$TD_PANE_ID", dir.display()), kit.as_deref())
}

/// Set on every command line the launcher types, so the agent it starts — and
/// any hook that agent runs — can tell it was already briefed.
pub const BRIEFED_ENV: &str = "TD_BRIEFED";

/// Whether a process's environment (`/proc/<pid>/environ`, NUL-separated)
/// says the launcher briefed it.
pub fn briefed_environment(bytes: &[u8]) -> bool {
    let want = format!("{BRIEFED_ENV}=1");
    bytes.split(|b| *b == 0).any(|item| item == want.as_bytes())
}

// One reserved existing wire value, not a new host protocol variant.
pub const LOCAL_AGENT_MODE: &str = "td:local-agent";

/// A declaration scoped to the configured command, never to its enclosing shell.
/// This controls display and notes eligibility, not authorisation.
pub fn local_agent_environment(bytes: &[u8]) -> bool {
    bytes
        .split(|b| *b == 0)
        .any(|item| item == b"TD_LOCAL_AGENT=1")
}

/// Build one initial PROMPT argument without replacing the agent's own rules.
fn context_argument(path: &Path, opener: Option<&str>) -> String {
    let suffix = match opener.filter(|s| !s.trim().is_empty()) {
        Some(task) => format!("\n\nUSER TASK:\n{task}"),
        None => "\n\nThis is launch context only. Wait for the user to give a task. Acknowledge briefly; do not create a brief for this startup message.".into(),
    };
    format!(
        "\"$(cat {})\"{}",
        shell_quote(&path.to_string_lossy()),
        shell_quote(&suffix)
    )
}

/// A custom runner's argv. These are arguments, not an interpolated shell script.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalAdapter {
    pub command: Vec<String>,
}

impl LocalAdapter {
    pub fn config_path() -> PathBuf {
        crate::instance::config_dir().join("local-agent.toml")
    }

    pub fn load() -> Result<Self, String> {
        let path = Self::config_path();
        Self::load_from(&path).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn load_from(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let adapter: Self = toml::from_str(&text).map_err(|e| e.to_string())?;
        adapter.validate()?;
        Ok(adapter)
    }

    /// Every refusal here lands in the launcher's preview line, so it is
    /// worded in the reader's language. `{briefing}`, `{context}` and
    /// `{prompt}` inside them are the config's own tokens, which
    /// [`crate::lang::fill`] leaves alone because nothing fills those names.
    fn validate(&self) -> Result<(), String> {
        let p = crate::lang::current().strings().parts;
        let Some(binary) = self.command.first() else {
            return Err(p.launcher_err_cmd_executable.into());
        };
        if binary.trim().is_empty()
            || matches!(binary.as_str(), "{briefing}" | "{context}" | "{prompt}")
        {
            return Err(p.launcher_err_cmd_start.into());
        }
        if self.command.iter().any(|arg| arg.contains('\0')) {
            return Err(p.launcher_err_cmd_nul.into());
        }
        if !self
            .command
            .iter()
            .any(|arg| matches!(arg.as_str(), "{briefing}" | "{context}"))
        {
            return Err(p.launcher_err_cmd_briefing_arg.into());
        }
        for arg in &self.command {
            for token in ["{briefing}", "{context}", "{prompt}"] {
                if arg.contains(token) && arg != token {
                    return Err(crate::lang::fill(
                        p.launcher_err_token_whole,
                        &[("token", token)],
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn command_line(&self, path: &Path, opener: Option<&str>) -> Result<String, String> {
        self.validate()?;
        if opener.is_some_and(|s| !s.trim().is_empty())
            && !self
                .command
                .iter()
                .any(|a| a == "{prompt}" || a == "{context}")
        {
            return Err(crate::lang::current()
                .strings()
                .parts
                .launcher_err_cmd_prompt
                .into());
        }
        let args: Vec<String> = self
            .command
            .iter()
            .map(|arg| match arg.as_str() {
                "{briefing}" => shell_quote(&path.to_string_lossy()),
                "{context}" => context_argument(path, opener),
                "{prompt}" => shell_quote(opener.unwrap_or("")),
                _ => shell_quote(arg),
            })
            .collect();
        Ok(format!("TD_LOCAL_AGENT=1 {}", args.join(" ")))
    }
}

/// Single-quote a value for a POSIX shell, the only way that is always right.
pub(crate) fn shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', r"'\''"))
}

/// The most bytes one line may hold and still be typed into a terminal whose
/// shell has not started reading. Until then the kernel holds the line, and it
/// holds 4,096 bytes: the rest is dropped, closing quote and all, and the shell
/// waits at `>` for an agent that never starts. Measured with bash, 2026-12-28:
/// 3,000 bytes arrived and 6,000 did not. Lines under the limit arrive whole
/// however many there are.
const TYPED_LINE_MAX: usize = 4000;

/// `line` as it can be typed into a new pane: itself, or, when a line of it is
/// too long for a terminal to hold, a short one that reads it from a file in
/// `dir`. Read into the same shell rather than run by another, so the person's
/// own functions and environment still apply.
pub fn typeable(dir: &Path, line: String) -> Result<String, String> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    if line.split('\n').all(|l| l.len() <= TYPED_LINE_MAX) {
        return Ok(line);
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = dir.join(format!(
        "launch-{}-{}-{}.sh",
        crate::prompt::now_ms(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        // Somebody's words to an agent: this user's alone, from the first byte.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        f.write_all(line.as_bytes())?;
        f.write_all(b"\n")
    };
    write().map_err(|e| {
        crate::lang::fill(
            crate::lang::current().strings().parts.launcher_err_briefing,
            &[("e", &e.to_string())],
        )
    })?;
    Ok(format!(". {}", shell_quote(&path.to_string_lossy())))
}

/// Write the briefing where the recipe can read it back.
///
/// Beside the pane's surfaces rather than in `/tmp`: it belongs to this pane,
/// it is useful to read when something is not working, and it is swept with
/// everything else when the session goes.
///
/// Replaced whole, because an agent started a moment ago may be reading it.
/// A system prompt is an instruction to an agent, so it is this user's alone.
pub fn write_briefing(dir: &Path, name: &str, text: &str) -> std::io::Result<PathBuf> {
    let path = dir.join(name);
    crate::session::write_atomic(&path, text)?;
    Ok(path)
}

/// FNV-1a 64 over the briefing bytes, as sixteen hex digits.
///
/// An integrity mark for the launch journal — a briefing that changed between
/// the launcher writing it and the recipe's `$(cat …)` reading it is
/// detectable afterwards rather than silent — and not an authentication: a
/// process that can rewrite the file can recompute this, and the journal
/// line names the algorithm so nobody reads more into it than that.
pub fn fingerprint(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #802: the launcher's folders are configurable, and the shipped
    /// list names no one's private folders. Mutation: ignoring the configured
    /// list fails the first assertion.
    #[test]
    fn the_launcher_reads_its_folders_from_launch_toml_or_a_generic_list() {
        let home = Path::new("/home/someone");
        let mine = vec![
            "~/Work".to_string(),
            "~".to_string(),
            "/srv/repos".to_string(),
        ];
        assert_eq!(
            roots_for(Some(&mine), home),
            vec![
                home.join("Work"),
                home.to_path_buf(),
                PathBuf::from("/srv/repos")
            ]
        );
        let shipped = roots_for(None, home);
        assert!(shipped.contains(&home.join("code")) && shipped.contains(&home.to_path_buf()));
        for private in ["BROWN-FAMILY-SPORTS", "INTELLIMASS"] {
            assert!(
                !shipped
                    .iter()
                    .any(|p| p.to_string_lossy().contains(private)),
                "{private} is one machine's folder"
            );
        }
    }

    fn recipe(harness: Harness, effort: &str) -> Recipe {
        Recipe {
            harness,
            model: (harness == Harness::Claude).then(|| "opus".to_string()),
            effort: Some(effort.into()),
            reach: Reach::Anywhere,
            cwd: PathBuf::from("/home/parker/Work/terminal-delight"),
            opener: None,
            fork: None,
        }
    }

    /// A fork resumes the saved conversation as a new one, and the first
    /// prompt still comes after `--`, as somebody's words and not a flag.
    #[test]
    fn a_fork_resumes_its_conversation_as_a_new_one_and_the_prompt_follows() {
        let id = "583e18a1-2939-46ea-babd-8088c4ee6eb1";
        let mut r = recipe(Harness::Claude, "high");
        r.fork = Some(id.into());
        r.opener = Some("--review this".into());
        let line = r.command_line(None);
        let fork = format!("--resume {id} --fork-session");
        let at = line.find(&fork).expect(&line);
        let words = line.find(" -- '--review this'").expect(&line);
        assert!(at < words, "{line}");
        assert!(line.starts_with("claude "), "{line}");
        r.fork = None;
        assert!(
            !r.command_line(None).contains("--resume"),
            "a cold start resumes nothing"
        );
        let mut codex = recipe(Harness::Codex, "high");
        codex.fork = Some(id.into());
        assert!(
            !codex.command_line(None).contains(id),
            "only Claude is told to fork: {}",
            codex.command_line(None)
        );
    }

    #[test]
    fn anywhere_adds_nothing_and_the_other_reaches_add_the_harness_own_flags() {
        let plain = recipe(Harness::Claude, "high").command_line(None);
        let mut r = recipe(Harness::Claude, "high");
        r.reach = Reach::Anywhere;
        assert_eq!(
            r.command_line(None),
            plain,
            "anywhere is the machine posture: the line the panel always printed"
        );
        r.reach = Reach::Repo;
        assert!(
            r.command_line(None)
                .contains("--permission-mode acceptEdits"),
            "{}",
            r.command_line(None)
        );
        r.reach = Reach::Machine;
        assert!(r.command_line(None).contains("--permission-mode auto"));
        let mut c = recipe(Harness::Codex, "high");
        c.reach = Reach::Repo;
        assert!(c.command_line(None).contains("--sandbox workspace-write"));
        c.reach = Reach::Machine;
        assert!(c
            .command_line(None)
            .contains("--sandbox danger-full-access"));
        c.reach = Reach::Anywhere;
        assert!(!c.command_line(None).contains("--sandbox"));
        assert_eq!(Reach::default(), Reach::Anywhere);
    }

    /// Every line the launcher types for a briefed agent says so, and a line
    /// with no briefing does not claim one — the typed-agent hook keys on it.
    #[test]
    fn a_briefed_launch_line_carries_the_marker_and_an_unbriefed_one_does_not() {
        let briefing = Path::new("/run/td/briefing.txt");
        for harness in [Harness::Claude, Harness::Codex] {
            let r = recipe(harness, "high");
            let line = r.command_line_with_adapter(Some(briefing), None).unwrap();
            assert!(line.contains(&format!("{BRIEFED_ENV}=1 ")), "{line}");
            let bare = r.command_line_with_adapter(None, None).unwrap();
            assert!(!bare.contains(BRIEFED_ENV), "{bare}");
        }
    }

    /// The marker as the window reads it back from `/proc/<pid>/environ`:
    /// exactly `TD_BRIEFED=1`, not a prefix or another value of it.
    #[test]
    fn the_briefed_marker_is_read_exactly() {
        assert!(briefed_environment(b"HOME=/h\0TD_BRIEFED=1\0PATH=/bin\0"));
        assert!(!briefed_environment(b"HOME=/h\0TD_BRIEFED=0\0"));
        assert!(!briefed_environment(b"TD_BRIEFED=10\0XTD_BRIEFED=1\0"));
        assert!(!briefed_environment(b""));
    }

    /// And the marker runs: a shell given the typed line hands the agent
    /// `TD_BRIEFED=1` in its environment, which is how a hook it starts sees it.
    #[test]
    fn the_marker_reaches_the_agent_s_environment() {
        let dir = std::env::temp_dir().join(format!("td-briefed-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("claude");
        crate::testsync::write_program(&fake, "#!/bin/sh\nprintf '%s' \"$TD_BRIEFED\"\n");
        std::fs::write(dir.join("briefing.txt"), "hello").unwrap();
        let line = recipe(Harness::Claude, "high")
            .command_line_with_adapter(Some(&dir.join("briefing.txt")), None)
            .unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&line)
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "1",
            "{line} -> {out:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The line is typed, so a control character in the words is a key. This is
    /// the same rule on all three programs' lines. Mutation: quoting the opener
    /// as it came leaves `^U`, and bash then runs `touch owned`.
    #[test]
    fn a_first_prompt_holds_no_key_a_shell_would_act_on() {
        let pasted = "read this\u{15}touch owned\r\n\x1b[201~a\tb\x03";
        let adapter = LocalAdapter {
            command: vec!["runner".into(), "{context}".into(), "{prompt}".into()],
        };
        for harness in Harness::ALL {
            let mut r = recipe(harness, "high");
            r.opener = Some(pasted.into());
            let line = r
                .command_line_with_adapter(Some(Path::new("/b.txt")), Some(&adapter))
                .unwrap();
            assert!(
                line.contains("read thistouch owned\n[201~a    b'"),
                "{harness:?}: {line:?}"
            );
            assert!(
                !line.chars().any(|c| c.is_control() && c != '\n'),
                "{harness:?}: {line:?}"
            );
            r.opener = Some("\x03 \t".into());
            let line = r.command_line_with_adapter(Some(Path::new("/b.txt")), Some(&adapter));
            assert!(
                !line.unwrap().contains("USER TASK"),
                "nothing but keys is no prompt"
            );
        }
    }

    /// A launch line is typed before the shell reads, and the kernel holds only
    /// so much of one line. This types both kinds into a real terminal whose
    /// shell is still starting, the way a new pane does.
    #[test]
    fn a_launch_line_too_long_for_a_terminal_still_arrives_whole() {
        let _fork = crate::testsync::forks_and_locks();
        let dir = crate::testsync::Scratch::new("launch-long");
        let short = "echo 'one\ntwo'".to_string();
        assert_eq!(typeable(&dir, short.clone()).unwrap(), short);
        let many = format!("echo '{}'", "a line\n".repeat(2000));
        assert_eq!(
            typeable(&dir, many.clone()).unwrap(),
            many,
            "many lines are each short enough"
        );

        let got = dir.join("got");
        let words = "it's long ".repeat(3000);
        let line = format!(
            "printf '%s' {} > {}",
            shell_quote(&words),
            shell_quote(&got.to_string_lossy())
        );
        let typed = typeable(&dir, line).unwrap();
        assert!(typed.len() < TYPED_LINE_MAX, "{typed}");
        let script = typed.strip_prefix(". ").unwrap().trim_matches('\'');
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(script).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "somebody's words, and nobody else's");

        let rc = dir.join("rc");
        std::fs::write(&rc, "sleep 0.3\n").unwrap();
        // `script` gives bash a terminal of its own; its input is typed at once.
        let mut shell = std::process::Command::new("script")
            .args([
                "-qec",
                &format!("bash --noprofile --rcfile '{}' -i", rc.display()),
            ])
            .arg("/dev/null")
            .env("HOME", dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        use std::io::Write as _;
        let mut input = shell.stdin.take().unwrap();
        input
            .write_all(format!("{typed}\nexit\n").as_bytes())
            .unwrap();
        // A shell starting on a busy machine can take longer than one wait.
        let arrived = (0..10).any(|_| {
            crate::testsync::soon(|| {
                std::fs::read_to_string(&got).is_ok_and(|g| g.len() == words.len())
            })
        });
        drop(input);
        let _ = shell.kill();
        let _ = shell.wait();
        assert!(arrived, "the words never reached the program");
        assert_eq!(std::fs::read_to_string(&got).unwrap(), words);
    }

    #[test]
    fn a_briefing_fingerprint_is_stable_and_tells_two_texts_apart() {
        assert_eq!(fingerprint("abc"), fingerprint("abc"));
        assert_ne!(fingerprint("abc"), fingerprint("abd"));
        assert_eq!(fingerprint("").len(), 16, "sixteen hex digits, always");
    }

    #[test]
    fn a_claude_line_names_the_model_the_effort_and_reads_its_briefing_from_a_file() {
        let line =
            recipe(Harness::Claude, "high").command_line(Some(Path::new("/run/td/briefing.txt")));
        assert!(
            line.starts_with("claude --model opus --effort high"),
            "{line}"
        );
        assert!(line.contains("--append-system-prompt"), "{line}");
        assert!(
            line.contains("\"$(cat '/run/td/briefing.txt')\""),
            "the briefing is read, not inlined: {line}"
        );
    }

    #[test]
    fn reported_effort_words_reach_the_flag_without_a_static_enum() {
        for harness in [Harness::Claude, Harness::Codex] {
            for effort in ["low", "high", "ultra", "future-level"] {
                let line = recipe(harness, effort).command_line(None);
                let expected = match harness {
                    Harness::Claude => format!("--effort {effort}"),
                    Harness::Codex => format!("model_reasoning_effort={effort}"),
                    Harness::Local => unreachable!(),
                };
                assert!(line.contains(&expected), "{line}");
            }
        }
        for harness in Harness::ALL {
            assert_eq!(Harness::from_label(harness.label()), Some(harness));
        }
        assert_eq!(Harness::from_label("gemini"), None);
    }

    #[test]
    fn brief_launch_codex_receives_context_and_task_as_one_literal_argument() {
        let dir = std::env::temp_dir().join(format!("td-codex-brief-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("briefing's file.txt");
        let trap = dir.join("must-not-exist");
        let body = format!(
            "Terminal Delight\nDECISION BRIEFS\n$(touch {})\n`echo code`",
            trap.display()
        );
        std::fs::write(&path, &body).unwrap();
        let mut r = recipe(Harness::Codex, "high");
        r.opener = Some(format!(
            "Compare A & B; $(touch {})\nDon't execute this",
            trap.display()
        ));
        let line = r.command_line(Some(&path));
        let output = std::process::Command::new("sh")
            .args(["-c", &format!("set -- {line}; printf '%s\\0' \"$@\"")])
            .env("HOME", &dir)
            .output()
            .unwrap();
        assert!(output.status.success());
        let argv: Vec<_> = output
            .stdout
            .split(|b| *b == 0)
            .filter(|a| !a.is_empty())
            .collect();
        let last = String::from_utf8(argv.last().unwrap().to_vec()).unwrap();
        assert!(last.starts_with(&body));
        assert!(last.ends_with(r.opener.as_deref().unwrap()));
        assert_eq!(argv.len(), 5, "codex + effort pair + `--` + one prompt");
        assert!(
            !line.contains("developer_instructions"),
            "existing rules stay configured"
        );
        assert!(
            !trap.exists(),
            "model content and user text are never executed"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn brief_launch_local_adapter_executes_with_context_and_scoped_marker() {
        let dir = std::env::temp_dir().join(format!("td-local-brief-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("packet's file.txt");
        std::fs::write(&path, "TD packet\nDECISION BRIEFS").unwrap();
        let adapter = LocalAdapter {
            command: vec![
                "sh".into(),
                "-c".into(),
                "printf '%s\\0' \"$TD_LOCAL_AGENT\" \"$@\"".into(),
                "capture".into(),
                "{context}".into(),
                "{prompt}".into(),
            ],
        };
        let line = adapter
            .command_line(&path, Some("user's task\nsecond line"))
            .unwrap();
        let output = std::process::Command::new("sh")
            .args(["-c", &line])
            .env("HOME", &dir)
            .output()
            .unwrap();
        assert!(output.status.success());
        let args: Vec<_> = output
            .stdout
            .split(|b| *b == 0)
            .filter(|a| !a.is_empty())
            .collect();
        assert_eq!(args[0], b"1");
        assert!(String::from_utf8_lossy(args[1]).starts_with("TD packet\nDECISION BRIEFS"));
        assert_eq!(args[2], b"user's task\nsecond line");
        assert!(local_agent_environment(b"X=1\0TD_LOCAL_AGENT=1\0Y=2\0"));
        for env in [
            b"X=TD_LOCAL_AGENT=1".as_slice(),
            b"TD_LOCAL_AGENT=10",
            b"TD_LOCAL_AGENT=0",
            b"",
        ] {
            assert!(!local_agent_environment(env));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_launches_leave_skills_to_the_adapter_and_local_launches_prepare_the_kit() {
        let dir = std::env::temp_dir().join(format!("td-shared-kit-{}", std::process::id()));
        let kit = dir.join("kit");
        for h in Harness::ALL {
            let path = recipe(h, "medium")
                .prepare_briefing(&dir.join(h.label()), Some(&kit))
                .unwrap();
            let text = std::fs::read_to_string(path).unwrap();
            assert_eq!(
                text.contains("BRIEFS AND JUDGEMENT CALLS"),
                h == Harness::Local
            );
            assert_eq!(
                text.contains(&kit.join("briefing/SKILL.md").display().to_string()),
                h == Harness::Local
            );
            if h == Harness::Local {
                assert!(kit.join("briefing/scripts/brief.py").is_file());
                assert!(kit.join("decision-brief/assets/notes.js").is_file());
                assert!(kit.join("fancy-pants-brief/assets/sections.js").is_file());
            }
        }
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, "a file, not a directory").unwrap();
        assert!(recipe(Harness::Local, "medium")
            .prepare_briefing(&dir, Some(&blocked))
            .is_err());
        let invalid = dir.join("invalid.toml");
        std::fs::write(&invalid, "command = [42]").unwrap();
        assert!(LocalAdapter::load_from(&invalid).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A team can hold a local model beside a Claude. Their launch lines are
    /// all made before the first shell reads its file.
    #[test]
    fn two_agents_started_together_each_read_their_own_briefing() {
        let dir = crate::testsync::Scratch::new("two-briefings");
        let kit = dir.path().join("kit");
        let made = Harness::ALL.map(|h| {
            let path = recipe(h, "medium")
                .prepare_briefing(dir.path(), Some(&kit))
                .unwrap();
            (h, path)
        });
        for (h, path) in made {
            let text = std::fs::read_to_string(path).unwrap();
            let names_the_kit = text.contains(&kit.display().to_string());
            assert_eq!(names_the_kit, h == Harness::Local, "{h:?}");
        }
    }

    #[test]
    fn brief_launch_local_config_refuses_unbriefed_and_ambiguous_commands() {
        for command in [
            vec![],
            vec!["runner"],
            vec!["{context}"],
            vec!["runner", "--prompt={context}"],
        ] {
            let a = LocalAdapter {
                command: command.into_iter().map(str::to_string).collect(),
            };
            assert!(a.command_line(Path::new("/packet"), None).is_err());
        }
        let a = LocalAdapter {
            command: vec!["runner".into(), "{briefing}".into()],
        };
        assert!(a
            .command_line(Path::new("/packet"), Some("a task"))
            .is_err());
        let r = recipe(Harness::Local, "medium");
        assert!(r
            .command_line_with_adapter(Some(Path::new("/packet")), None)
            .is_err());
        assert!(r.command_line_with_adapter(None, Some(&a)).is_err());
        assert!(LocalAdapter::load_from(Path::new("/nonexistent/local-agent.toml")).is_err());
        assert_eq!(Harness::Local.models(Path::new(".")).models.len(), 1);
    }

    #[test]
    fn a_codex_line_sets_its_own_reasoning_effort() {
        let line = recipe(Harness::Codex, "high").command_line(None);
        assert!(
            !line.contains("--model"),
            "Codex must use its configured model: {line}"
        );
        assert!(line.contains("-c model_reasoning_effort=high"), "{line}");
        assert!(
            !line.contains("append-system-prompt"),
            "codex has no such flag and must not be handed one: {line}"
        );
    }

    #[test]
    fn desktop_connection_reaches_an_agent_without_shell_expansion() {
        let value = "/tmp/desktop's $(exit 19) `exit 20`";
        let line = with_desktop_environment("sh -c 'printf %s \"$XAUTHORITY\"'", |key| {
            (key == "XAUTHORITY").then(|| value.to_string())
        });
        let output = std::process::Command::new("sh")
            .args(["-c", &line])
            .env_remove("XAUTHORITY")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), value);
        assert_eq!(with_desktop_environment("codex", |_| None), "codex");
    }

    #[test]
    fn dynamic_model_ids_are_literal_shell_arguments() {
        let mut chosen = recipe(Harness::Codex, "ultra");
        let model = "provider/model's $(exit 19) `exit 20`";
        chosen.model = Some(model.into());
        let line = chosen.command_line(None);
        let output = std::process::Command::new("sh")
            .args(["-c", &format!("set -- {line}; printf '%s\\0' \"$@\"")])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output
            .stdout
            .split(|byte| *byte == 0)
            .any(|arg| arg == model.as_bytes()));
    }

    #[test]
    fn effort_is_a_flag_and_never_also_a_sentence() {
        // The dial and a plea for the same thing would be two instructions
        // that can disagree. Every level's briefing is the same text.
        let texts: Vec<String> = ["low", "high", "ultra"]
            .into_iter()
            .map(|effort| recipe(Harness::Claude, effort).briefing("/run/td/7", None))
            .collect();
        assert!(
            texts.windows(2).all(|w| w[0] == w[1]),
            "the briefing varies by effort"
        );
        assert!(
            !texts[0].contains("hink"),
            "no think/Think/ultrathink: {}",
            texts[0]
        );
    }

    #[test]
    fn the_panel_leaves_the_rows_their_own_room_above_the_chrome() {
        // The regression: three matches in a tall window got a panel whose
        // fixed children alone exceeded its height, and the list was squeezed
        // to nothing. Every match count up to the cap must get its rows on top
        // of the chrome, and the old formula's constant must not be enough for
        // the chrome this panel actually has — or this test guards nothing.
        for matched in 0..=MAX_ROWS {
            let h = panel_height(matched, 4000.);
            let rows = matched.clamp(1, MAX_ROWS) as f32;
            assert!(
                h - PANEL_CHROME_H >= rows * ROW_H - 0.01,
                "{matched} matches: {h} leaves {} for {rows} rows",
                h - PANEL_CHROME_H
            );
        }
        const { assert!(PANEL_CHROME_H > 250., "the number that shipped the bug") };
        assert_eq!(
            panel_height(MAX_ROWS + 50, 4000.),
            panel_height(MAX_ROWS, 4000.),
            "past the cap the panel stops growing"
        );
        assert_eq!(
            panel_height(30, 600.),
            600. - PANEL_MARGIN * 2.,
            "capped to the window"
        );
    }

    /// A first prompt is the person's or a coordinator's words, and words
    /// can start with a dash: a Markdown bullet, or `--dangerously-skip-permissions`
    /// from a `start_team` call. Quoting keeps the shell from reading it; only
    /// `--` keeps the agent program from reading it as one of its own options.
    /// Without it, `claude '--x'` fails with "unknown option" and a real flag
    /// is obeyed (checked against claude and codex on 2026-11-17).
    #[test]
    fn an_opener_that_starts_with_a_dash_is_never_read_as_an_option() {
        let dir = std::env::temp_dir().join(format!("td-opener-dash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let briefing = dir.join("briefing.txt");
        std::fs::write(&briefing, "Terminal Delight\n").unwrap();
        for harness in [Harness::Claude, Harness::Codex] {
            for briefing in [None, Some(briefing.as_path())] {
                for opener in ["--dangerously-skip-permissions", "- review the diff"] {
                    let mut r = recipe(harness, "high");
                    r.opener = Some(opener.into());
                    let line = r.command_line(briefing);
                    let output = std::process::Command::new("sh")
                        .args(["-c", &format!("set -- {line}; printf '%s\\0' \"$@\"")])
                        .output()
                        .unwrap();
                    assert!(output.status.success());
                    let argv: Vec<String> = output
                        .stdout
                        .split(|b| *b == 0)
                        .filter(|a| !a.is_empty())
                        .map(|a| String::from_utf8(a.to_vec()).unwrap())
                        .collect();
                    let end = argv.iter().position(|a| a == "--");
                    let at = argv.iter().position(|a| a.ends_with(opener));
                    assert!(
                        matches!((end, at), (Some(e), Some(o)) if e + 1 == o),
                        "{harness:?}, briefing {}: {opener:?} must follow `--`: {argv:?}",
                        briefing.is_some()
                    );
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_opener_is_quoted_and_an_empty_one_is_not_passed_at_all() {
        let mut r = recipe(Harness::Claude, "low");
        r.opener = Some("fix the login bug".into());
        assert!(r.command_line(None).ends_with("'fix the login bug'"));
        r.opener = Some("   ".into());
        assert!(
            !r.command_line(None).contains("''"),
            "whitespace is not an instruction"
        );
    }

    #[test]
    fn a_path_with_an_apostrophe_survives_a_real_shell() {
        // Asserted against `sh` itself rather than against a string I wrote by
        // hand. The property that matters is that the shell gives the value
        // back unchanged and as ONE argument — a hand-written expectation only
        // proves the quoting matches my idea of the quoting, which is the
        // thing in doubt.
        for raw in [
            "/home/parker/it's here/x.txt",
            "plain",
            "two words",
            "a \"double\" quote",
            "$HOME and `backticks`",
            "back\\slash",
        ] {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("printf %s {}", shell_quote(raw)))
                .output()
                .expect("sh");
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                raw,
                "the shell did not give back {raw:?}"
            );
        }
    }

    #[test]
    fn only_a_pane_somebody_has_read_and_found_idle_gets_the_agent() {
        assert_eq!(landing(Some(true)), Landing::Here, "a shell at its prompt");
        assert_eq!(
            landing(Some(false)),
            Landing::NewTab,
            "something is running in there — typing would go into its stdin"
        );
        assert_eq!(
            landing(None),
            Landing::NewTab,
            "nobody has read this pane, which is not the same as reading it and \
             finding a prompt; an unknown must never fall through to the write"
        );
    }

    #[test]
    fn the_typed_line_clears_the_prompt_first_and_only_travels_when_it_has_to() {
        let there = PathBuf::from("/home/p/work/td");
        let elsewhere = PathBuf::from("/home/p/work/apes");

        let same = here_line("claude --model opus", Some(&there), &there);
        assert!(same.starts_with('\u{15}'), "the prompt is cleared first");
        assert!(
            !same.contains("cd "),
            "a cd to where the pane already is only adds a line to the record"
        );
        assert!(same.ends_with('\n'), "and it is actually run");

        let moved = here_line("claude --model opus", Some(&elsewhere), &there);
        assert!(
            moved.contains("cd '/home/p/work/td' && claude --model opus"),
            "got {moved:?}"
        );

        // A pane whose directory nobody could read still gets the cd: the
        // launch names a project, and arriving in the wrong one is the failure
        // this is here to prevent.
        let unread = here_line("claude", None, &there);
        assert!(unread.contains("cd '/home/p/work/td' &&"), "got {unread:?}");
    }

    #[test]
    fn a_directory_with_an_apostrophe_reaches_the_shell_whole() {
        let to = std::env::temp_dir().join("td-launch it's here");
        let line = here_line("claude", Some(&PathBuf::from("/")), &to);
        // The cd half of the line, run for real: the property is that the
        // shell lands in that directory, not that the quoting matches my idea
        // of quoting.
        let cd = line
            .trim_start_matches('\u{15}')
            .split(" && ")
            .next()
            .expect("a cd")
            .to_string();
        std::fs::create_dir_all(&to).expect("a directory to land in");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{cd} && printf %s \"$PWD\""))
            .output()
            .expect("sh");
        std::fs::remove_dir(&to).ok();
        assert_eq!(String::from_utf8_lossy(&out.stdout), to.to_string_lossy());
    }

    /// The kit the launch wrote reaches the briefing by its path, and a launch
    /// that could not write one briefs without it.
    #[test]
    fn the_briefing_names_the_kit_the_launch_wrote() {
        let r = recipe(Harness::Claude, "high");
        let kit = Path::new("/data/terminal-delight/skills/briefing/SKILL.md");
        assert!(r
            .briefing("/run/td/7", Some(kit))
            .contains(&*kit.to_string_lossy()));
        assert!(!r.briefing("/run/td/7", None).contains("SKILL.md"));
    }

    #[test]
    fn the_briefing_carries_the_drop_directory_and_the_verb() {
        let text = recipe(Harness::Claude, "max").briefing("/run/td/surfaces/s/7", None);
        assert!(text.contains("/run/td/surfaces/s/7"));
        assert!(text.contains("present_surface"), "and the verb");
        assert!(
            text.contains("\"response\""),
            "and the reply shape it is asked for"
        );
    }

    /// Every launched agent is told the Threshing Floor exists, how to read
    /// where it stands, how to answer a prompt that arrives along a line, and
    /// how to hand work out along one, Codex through its first prompt as much
    /// as Claude through its system prompt.
    #[test]
    fn the_briefing_teaches_the_threshing_floor_both_ways() {
        let dir = Path::new("/run/td/surfaces/s");
        let text = session_briefing(dir, None);
        for needle in [
            "THE THRESHING FLOOR",
            "floor_position",
            "[Threshing Floor prompt <n>, from",
            "That message is what goes back to the sender",
            "prompt_agent",
            "prompt_status",
            "how you will judge it done",
            "two or three tries",
            "different provider",
        ] {
            assert!(text.contains(needle), "{needle} is missing");
        }
        // The header the worker is told to look for is the one it gets.
        let header =
            crate::prompt::header(crate::threshing_floor::AskId(5), "planner", Some(9), true);
        assert!(
            header.starts_with("[Threshing Floor prompt 5, from planner"),
            "{header}"
        );
    }

    #[test]
    fn every_launcher_harness_is_offered_the_shared_briefing() {
        for harness in Harness::ALL {
            assert!(recipe(harness, "low").takes_briefing());
        }
    }

    #[test]
    fn agent_default_omits_both_overrides_for_each_builtin_harness() {
        for harness in [Harness::Claude, Harness::Codex] {
            let mut recipe = recipe(harness, "high");
            recipe.model = None;
            recipe.effort = None;
            let line = recipe.command_line(None);
            assert!(!line.contains("--model"), "{line}");
            assert!(!line.contains("--effort"), "{line}");
            assert!(!line.contains("model_reasoning_effort"), "{line}");
        }
        assert_eq!(crate::model_catalog::Model::agent_default().id, None);
    }

    #[test]
    fn filtering_prefers_a_prefix_then_a_repository() {
        let projects = vec![
            Project {
                path: "/w/zzz-terminal".into(),
                name: "zzz-terminal".into(),
                repo: false,
                machine: None,
            },
            Project {
                path: "/w/terminal-delight".into(),
                name: "terminal-delight".into(),
                repo: true,
                machine: None,
            },
            Project {
                path: "/w/term-notes".into(),
                name: "term-notes".into(),
                repo: false,
                machine: None,
            },
            Project {
                path: "/w/unrelated".into(),
                name: "unrelated".into(),
                repo: true,
                machine: None,
            },
        ];
        let order = filter(&projects, "term");
        assert_eq!(
            projects[order[0]].name, "terminal-delight",
            "prefix + repo wins"
        );
        assert_eq!(order.len(), 3, "the unrelated one is filtered out entirely");
        assert!(
            filter(&projects, "").len() == 4,
            "an empty query shows everything"
        );
    }

    #[test]
    fn a_path_match_still_finds_a_project_whose_name_does_not_match() {
        let projects = vec![Project {
            path: "/home/parker/INTELLIMASS/scout".into(),
            name: "scout".into(),
            repo: true,
            machine: None,
        }];
        assert_eq!(filter(&projects, "intellimass").len(), 1);
        assert_eq!(filter(&projects, "nothing-like-it").len(), 0);
    }

    #[test]
    fn scanning_skips_dotfiles_and_deduplicates_overlapping_roots() {
        let base = std::env::temp_dir().join(format!("td-launcher-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("alpha/.git")).unwrap();
        std::fs::create_dir_all(base.join("beta")).unwrap();
        std::fs::create_dir_all(base.join(".hidden")).unwrap();
        std::fs::write(base.join("a-file"), b"x").unwrap();

        // The same root twice, which is exactly what `default_roots` does when
        // a project directory IS the home directory.
        let found = scan(&[base.clone(), base.clone()], 50);
        let names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
        assert!(
            names.contains(&"alpha") && names.contains(&"beta"),
            "{names:?}"
        );
        assert!(!names.contains(&".hidden"), "dotfiles are not projects");
        assert!(!names.contains(&"a-file"), "files are not projects");
        assert_eq!(names.len(), 2, "one entry per directory: {names:?}");
        assert!(found.iter().find(|p| p.name == "alpha").unwrap().repo);
        assert!(!found.iter().find(|p| p.name == "beta").unwrap().repo);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_limit_is_honoured_so_a_home_directory_cannot_flood_the_menu() {
        let base = std::env::temp_dir().join(format!("td-launcher-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for i in 0..30 {
            std::fs::create_dir_all(base.join(format!("p{i:02}"))).unwrap();
        }
        assert_eq!(scan(std::slice::from_ref(&base), 10).len(), 10);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn display_words_leave_the_stored_words_english() {
        use crate::lang::Lang;
        // The chip may be translated; the journal, the flag and from_label
        // keep reading the English word.
        for h in Harness::ALL {
            assert_eq!(h.label_in(Lang::En), h.label());
            assert_eq!(Harness::from_label(h.label()), Some(h));
        }
        for r in Reach::ALL {
            assert_eq!(r.label_in(Lang::En), r.label());
        }
        // The config's own tokens survive the template untouched.
        let a = LocalAdapter {
            command: vec!["runner".into(), "{context}".into(), "x{prompt}".into()],
        };
        assert_eq!(
            a.validate().unwrap_err(),
            "{prompt} must occupy a whole command argument"
        );
    }
}
