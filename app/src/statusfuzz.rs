//! Made-up agent screens whose true state is known, by the thousand.
//!
//! Each screen is real furniture (a spinner, a footer, an input box, a dialog,
//! an error, transcribed from live panes or from Codex's own pictures of
//! itself) under a history of ordinary prose, tables, code and tool output that
//! quotes that same furniture. The rules in [`crate::hud`]'s header must hold
//! on every one:
//!
//! - the reading is the true state or unknown, never a different state;
//! - where the history only *mentions* status lines in its sentences, the
//!   reading is the true state, so "unknown" can't be the answer to everything;
//! - a prompt is typed only into an agent at rest, and a steer only into one
//!   that is working.
//!
//! What no reader of text can settle is left out: a reply whose whole first
//! line is letter for letter the program's own error or status row.

use crate::fuzz::Rng;
use crate::hud::{parse_status_line, turn_is_running, AgentState};
use crate::prompt::Seen;

/// Status lines and questions, as an agent quotes them mid-sentence.
const QUOTES: &[&str] = &[
    "API Error: 529 overloaded_error",
    "rate limit reached",
    "usage limit reached",
    "rate_limit_error",
    "overloaded_error",
    "429 Too Many Requests",
    "Request timed out",
    "Credit balance is too low",
    "You've hit your session limit",
    "Do you want to proceed?",
    "do you want to keep the old limits?",
    "Would you like to review it first? (y/n)",
    "waiting for your notes",
    "approve this",
    "Press Enter to continue",
    "esc to interrupt",
    "still thinking",
    "(12s \u{b7} 3k tokens \u{b7} esc to interrupt)",
    "\u{273b} Forming\u{2026} (6m 34s \u{b7} \u{2193} 50.0k tokens)",
    "\u{273b} Thinking\u{2026} (esc to interrupt)",
    "\u{2022} Working (1h 34m 57s \u{2022} esc to interrupt)",
    "\u{273b} Cogitated for 4m 2s \u{b7} done 3:10 PM",
    "? for shortcuts",
    "auto mode on (shift+tab to cycle)",
    "Ask Codex to do anything",
    "\u{276f} 1. Yes",
    "enter to select",
    "esc to cancel",
];

const PLAIN: &[&str] = &[
    "the client now backs off and tries again",
    "I moved the check to one place",
    "the numbers match the recorded reply",
    "both tests fail on the old rule",
    "nothing else calls it",
    "the page reads the same at every width",
];

const LEADS: &[&str] = &[
    "It now handles",
    "The old row said",
    "So a line such as",
    "The needle was",
    "I also looked for",
    "One reply held",
];

fn pick<'a>(r: &mut Rng, from: &[&'a str]) -> &'a str {
    from[r.below(from.len())]
}

fn cut(row: &str, width: usize) -> String {
    row.chars().take(width).collect()
}

/// Wrap `text` at words, the first row behind `first` and the rest behind two
/// spaces, as both programs print a reply.
fn reply(first: &str, text: &str, width: usize) -> Vec<String> {
    let mut rows = vec![first.to_string()];
    let mut empty = true;
    for w in text.split(' ') {
        let row = rows.last().expect("never empty");
        if !empty && row.chars().count() + 1 + w.chars().count() > width {
            rows.push(format!("  {w}"));
        } else {
            let gap = if empty { "" } else { " " };
            rows.last_mut()
                .expect("never empty")
                .push_str(&format!("{gap}{w}"));
        }
        empty = false;
    }
    rows.iter().map(|r| cut(r, width)).collect()
}

fn sentence(r: &mut Rng) -> String {
    match r.below(4) {
        0 => format!("{}.", pick(r, PLAIN)),
        1 => format!("{} {} twice.", pick(r, LEADS), pick(r, QUOTES)),
        2 => format!(
            "{} \"{}\", and {}.",
            pick(r, LEADS),
            pick(r, QUOTES),
            pick(r, PLAIN)
        ),
        _ => format!(
            "{}; {} {}.",
            pick(r, PLAIN),
            pick(r, LEADS),
            pick(r, QUOTES)
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Who {
    Claude,
    Codex,
}

struct Screen {
    who: Who,
    truth: AgentState,
    /// Unknown is a fair answer: the history holds a status line on a row of
    /// its own, or the last reply's opening has scrolled off the top.
    doubtful: bool,
    /// How many of the rows are history. The rest are what makes `truth` true.
    past: usize,
    rows: Vec<String>,
}

/// What came before: turns of prose, tools and tables, ending in a reply.
/// Also says which row that last reply opens on.
fn history(r: &mut Rng, who: Who, width: usize, doubtful: &mut bool) -> (Vec<String>, usize) {
    let (bullet, sent, result) = match who {
        Who::Claude => ("\u{25cf} ", "\u{276f} ", "  \u{23bf}  "),
        Who::Codex => ("\u{2022} ", "\u{203a} ", "  \u{2514} "),
    };
    let mut rows = vec![];
    for _ in 0..r.below(4) {
        match r.below(6) {
            0 => rows.extend(reply(sent, &format!("fix this: {}", sentence(r)), width)),
            1 => {
                // A tool whose output is a status line, whole.
                rows.push(cut(&format!("{bullet}Ran tail -1 agent.log"), width));
                rows.push(cut(&format!("{result}{}", pick(r, QUOTES)), width));
                *doubtful = true;
            }
            2 => {
                // A code block in a reply, a status line to a row.
                rows.extend(reply(bullet, &sentence(r), width));
                rows.push(String::new());
                rows.push(cut(&format!("    {}", pick(r, QUOTES)), width));
                *doubtful = true;
            }
            3 => {
                rows.extend(reply(bullet, &sentence(r), width));
                rows.push(String::new());
                for _ in 0..2 {
                    let cell = format!("  \u{2502} {} \u{2502} retried \u{2502}", pick(r, QUOTES));
                    rows.push(cut(&cell, width));
                }
                *doubtful = true;
            }
            _ => rows.extend(reply(bullet, &sentence(r), width)),
        }
        rows.push(String::new());
    }
    let words: Vec<String> = (0..=r.below(3)).map(|_| sentence(r)).collect();
    // The reply opens in its own words: see the header.
    let opening = format!("{}. {}", pick(r, PLAIN), words.join(" "));
    let opens = rows.len();
    rows.extend(reply(bullet, &opening, width));
    if r.below(3) == 0 {
        rows.push(String::new());
        rows.extend(reply("  ", &format!("Then {}", sentence(r)), width));
    }
    rows.push(String::new());
    (rows, opens)
}

fn claude_box(r: &mut Rng, width: usize) -> Vec<String> {
    let rule = "\u{2500}".repeat(width);
    let words = [
        "\u{276f}",
        "\u{276f} yes, put them all behind the pause",
        "\u{276f} do you want to keep waiting for your notes?",
        "\u{276f} handle the API Error: 529 next",
    ];
    vec![rule.clone(), cut(pick(r, &words), width), rule]
}

fn claude(
    r: &mut Rng,
    truth: AgentState,
    width: usize,
    rows: &mut Vec<String>,
    doubtful: &mut bool,
) {
    let rule = "\u{2500}".repeat(width);
    let frame = pick(
        r,
        &[
            "\u{b7}", "\u{2722}", "*", "\u{2736}", "\u{273b}", "\u{273d}", "\u{2733}",
        ],
    );
    let mode = pick(
        r,
        &["auto mode on", "plan mode on", "bypass permissions on"],
    );
    match truth {
        AgentState::Idle => {
            if r.below(5) != 0 {
                rows.push(cut("\u{273b} Brewed for 2m 31s \u{b7} done 2:00 PM", width));
                match r.below(4) {
                    0 => rows.push(cut("  \u{23bf}  Skills restored (render-models)", width)),
                    1 => rows.push(cut(
                        "          new task? /clear to save 128.6k tokens",
                        width,
                    )),
                    2 => rows.push(cut(
                        "\u{2237} Compacted while idle, before the prompt cache expired",
                        width,
                    )),
                    _ => {}
                }
                rows.push(String::new());
            }
            rows.extend(claude_box(r, width));
            let footer = if r.below(4) == 0 {
                "  ? for shortcuts".to_string()
            } else {
                format!("  \u{23f5}\u{23f5} {mode} (shift+tab to cycle) \u{b7} \u{2190} 8 agents")
            };
            rows.push(cut(&footer, width));
        }
        AgentState::Working => {
            let doing = pick(
                r,
                &[
                    "Forming\u{2026} (4s \u{b7} thinking)",
                    "Dilly-dallying\u{2026} (8m 29s \u{b7} \u{2193} 22.9k tokens \u{b7} thinking with high effort)",
                    "Reading the collector's reply\u{2026} (1m 2s \u{b7} \u{2193} 3k tokens)",
                    "Skedaddling\u{2026} (running PostToolUse hooks\u{2026} 2/3 \u{b7} 1m 40s)",
                    "Saut\u{e9}ing\u{2026} (12s)",
                    "Thinking\u{2026} (esc to interrupt)",
                ],
            );
            let line = format!("{frame} {doing}");
            rows.push(if line.chars().count() <= width {
                line
            } else {
                format!("{}\u{2026}", cut(&line, width - 1))
            });
            if r.below(12) == 0 {
                *doubtful = true;
                rows.push(String::new());
                rows.push(cut("\u{276f} and then the docs", width));
            }
            if r.below(2) == 0 {
                rows.push(cut(
                    "  \u{23bf}  Tip: Use /btw to ask a side question",
                    width,
                ));
            }
            rows.push(String::new());
            rows.extend(claude_box(r, width));
            rows.push(cut(
                &format!("  \u{23f5}\u{23f5} {mode} (shift+tab to cycle) \u{b7} esc to interrupt"),
                width,
            ));
        }
        AgentState::Blocked => {
            if r.below(3) == 0 {
                // The turn that stopped to ask, its spinner not yet cleared.
                rows.push(cut(&format!("{frame} Forming\u{2026} (12s)"), width));
            }
            rows.push(rule);
            let dialog: &[&str] = match r.below(4) {
                0 => &[
                    " Bash command",
                    "   git push origin main",
                    " Do you want to proceed?",
                    " \u{276f} 1. Yes",
                    "   2. No",
                ],
                1 => &[
                    " Quick safety check",
                    " \u{276f} No, exit",
                    "   Yes, I trust this folder",
                    " Enter to confirm \u{b7} Esc to cancel",
                ],
                2 => &[
                    "What do you actually do?",
                    "  1. Cast it into the fire",
                    "\u{276f} 2. Claim it",
                    "Enter to select",
                ],
                _ => &[
                    " Would you like to proceed?",
                    "   1. Yes, and auto-accept edits",
                    " \u{276f} 2. Yes, and ask about each",
                ],
            };
            rows.extend(dialog.iter().map(|d| cut(d, width)));
        }
        _ => {
            let wall = pick(
                r,
                &[
                    "  \u{23bf}  API Error: 529 overloaded_error",
                    "\u{25cf} API Error: Connection lost mid-response. The response above may be incomplete.",
                    "\u{25cf} Login expired \u{b7} Please run /login",
                    "  \u{23bf}  You've hit your session limit \u{b7} resets 3pm",
                ],
            );
            // `reply` adds no space after the first row's mark.
            let (mark, said) = wall.split_at(wall.find(char::is_alphabetic).unwrap_or(0));
            rows.extend(reply(mark, said, width));
            rows.push(String::new());
            rows.extend(claude_box(r, width));
            rows.push(cut(
                &format!("  \u{23f5}\u{23f5} {mode} (shift+tab to cycle)"),
                width,
            ));
        }
    }
}

fn codex(
    r: &mut Rng,
    truth: AgentState,
    width: usize,
    rows: &mut Vec<String>,
    doubtful: &mut bool,
) {
    let composer = |r: &mut Rng| {
        let hint = [
            "\u{203a} Ask Codex to do anything",
            "\u{203a} Find and fix a bug in @filename",
            "\u{203a} do you want to see the API Error: 529 row?",
        ];
        vec![
            cut(pick(r, &hint), width),
            String::new(),
            cut("  gpt-6.2-astra high \u{b7} ~/Work/terminal-delight", width),
        ]
    };
    match truth {
        AgentState::Idle => {
            if r.below(2) == 0 {
                rows.push(cut("  Worked for 2h 23m 54s \u{2022} 4:14 PM", width));
                rows.push(String::new());
            }
            rows.extend(composer(r));
        }
        AgentState::Working => {
            let doing = pick(
                r,
                &[
                    "\u{2022} Working (0s \u{2022} esc to interrupt)",
                    "\u{25e6} Working (1h 04m 07s \u{2022} esc to interrupt) \u{b7} 1 background terminal running",
                    "\u{2022} Mapping it (1m 04s \u{2022} esc to interrupt)",
                    "\u{2022} Booting MCP server: lean-ctx (3s \u{2022} esc to interrupt)",
                    "\u{2022} Starting MCP servers (1/3): gmail, easel (3s \u{2022} esc to interrupt)",
                    "\u{2022} Inspecting how hud.rs reads the rows a narrow pane cuts (1m 04s \u{2022} esc to interrupt)",
                    "\u{2022} Undoing the last change (3s)",
                ],
            );
            let odd = r.below(12) == 0;
            let doing = if odd {
                pick(
                    r,
                    &[
                        "\u{2022} Fixing the \"esc\" hint. Then the docs (1m 04s \u{2022} esc to interrupt)",
                        "\u{2022} inspecting it (3s \u{2022} esc to interrupt)",
                    ],
                )
            } else {
                doing
            };
            let noted = format!("{doing} \u{b7} 1 background terminal running");
            let bare = doing.ends_with("(3s)");
            let doing = if r.below(4) == 0 && !doing.contains("running") {
                noted.as_str()
            } else {
                doing
            };
            // Codex ends a row it cut with a `\u{2026}`, and then it may not say.
            let fits = doing.chars().count() <= width;
            *doubtful |= !fits || odd || bare;
            rows.push(if fits {
                doing.to_string()
            } else {
                format!("{}\u{2026}", cut(doing, width - 1))
            });
            rows.push(String::new());
            if r.below(12) == 0 {
                *doubtful = true;
                rows.push(cut("\u{2022} Queued follow-up inputs", width));
                rows.push(cut("  \u{21b3} and then the docs", width));
                rows.push(String::new());
            }
            rows.extend(composer(r));
        }
        AgentState::Blocked => {
            if r.below(3) == 0 {
                // Codex can ask while it goes on working.
                rows.push("\u{2022} Working (12s \u{2022} esc".into());
                rows.push(String::new());
            }
            let dialog: &[&str] = match r.below(3) {
                0 => &[
                    "  Would you like to run the following command?",
                    "",
                    "  $ git push origin main",
                    "",
                    "\u{203a} 1. Yes, proceed (y)",
                    "  2. No, and tell Codex what to do differently (esc)",
                    "",
                    "  Press enter to confirm or esc to cancel",
                ],
                1 => &[
                    "  1. Yes (y)",
                    "\u{203a} 2. No (default) (n)",
                    "",
                    "  enter select \u{b7} esc back",
                ],
                // The panel that answers a question Codex asked while it went on
                // working, with the footer that used to make it read as rest.
                _ => &[
                    "  Which one first?",
                    "",
                    "  \u{203a} 2. The second one",
                    "",
                    "  enter submit   \u{2303}] skip",
                    "  gpt-6.2-astra high \u{b7} ~/Work",
                ],
            };
            rows.extend(dialog.iter().map(|d| cut(d, width)));
        }
        _ => {
            let wall = pick(
                r,
                &[
                    "\u{25a0} You've hit your usage limit.",
                    "\u{25a0} rate limit exceeded: Please try again in 10s.",
                    "\u{25a0} Selected model is at capacity. Please try a different model.",
                ],
            );
            let (mark, said) = wall.split_at(wall.find(char::is_alphabetic).unwrap_or(0));
            rows.extend(reply(mark, said, width));
            rows.push(String::new());
            rows.extend(composer(r));
        }
    }
}

fn screen(r: &mut Rng) -> Screen {
    let width = 24 + r.below(136);
    let who = if r.below(2) == 0 {
        Who::Claude
    } else {
        Who::Codex
    };
    let truth = [
        AgentState::Idle,
        AgentState::Working,
        AgentState::Blocked,
        AgentState::Error,
    ][r.below(4)];
    // Under forty columns a dialog's own words can be cut away.
    let mut doubtful = width < 40;
    let (mut rows, opens) = history(r, who, width, &mut doubtful);
    let above = rows.len();
    match who {
        Who::Claude => claude(r, truth, width, &mut rows, &mut doubtful),
        Who::Codex => codex(r, truth, width, &mut rows, &mut doubtful),
    }
    // A short pane shows the bottom of this, its furniture whole.
    let gone = r.below(above + 1);
    doubtful |= gone > opens;
    rows.drain(..gone);
    if r.below(2) == 0 {
        // The grid hands over whole rows, blanks included.
        for row in &mut rows {
            let pad = width.saturating_sub(row.chars().count());
            row.push_str(&" ".repeat(pad));
        }
    }
    Screen {
        who,
        truth,
        doubtful,
        past: above - gone,
        rows,
    }
}

/// The first rule the reading of this screen breaks, if any.
fn broken(s: &Screen) -> Option<String> {
    let state = parse_status_line(&s.rows).state;
    let seen = Seen::of_screen(state, &s.rows);
    if state != s.truth && (state != AgentState::Unknown || !s.doubtful) {
        return Some(format!("{:?} {:?} read as {state:?}", s.who, s.truth));
    }
    if seen == Seen::Ready && s.truth != AgentState::Idle {
        return Some(format!("{:?} {:?} would be typed into", s.who, s.truth));
    }
    if turn_is_running(&s.rows) && s.truth != AgentState::Working {
        return Some(format!("{:?} {:?} would be steered", s.who, s.truth));
    }
    None
}

/// Drop rows of history while the same rule still breaks, so a failure prints
/// the few that matter.
fn shrink(mut s: Screen, why: &str) -> Screen {
    let mut i = 0;
    while i < s.past {
        let row = s.rows.remove(i);
        s.past -= 1;
        if broken(&s).as_deref() != Some(why) {
            s.rows.insert(i, row);
            s.past += 1;
            i += 1;
        }
    }
    s
}

/// Read screens until `max` of them or the end of `budget`: how many, and how
/// many of those read as unknown.
fn run(seed: u64, budget: std::time::Duration, max: u64) -> (u64, u64) {
    let mut r = Rng::new(seed);
    let start = std::time::Instant::now();
    let (mut cases, mut unknown) = (0, 0);
    while cases < max && start.elapsed() < budget {
        let s = screen(&mut r);
        if let Some(why) = broken(&s) {
            let s = shrink(s, &why);
            panic!("seed {seed}, screen {cases}: {why}\n{}", s.rows.join("\n"));
        }
        cases += 1;
        unknown += u64::from(parse_status_line(&s.rows).state == AgentState::Unknown);
    }
    (cases, unknown)
}

/// The short pass every suite runs, the same screens each time.
#[test]
fn an_agents_words_never_decide_its_state() {
    let (cases, unknown) = run(1, std::time::Duration::from_secs(60), 10_000);
    assert_eq!(cases, 10_000);
    // Honest is not the same as useless: nearly all of these it can read.
    assert!(unknown * 20 < cases, "{unknown} of {cases} read as unknown");
}

/// The long pass. The scheduled deep-verification workflow runs it beside
/// `fuzz::deep`, whose `TD_FUZZ_SECS` and `TD_FUZZ_SEED` it takes.
#[test]
#[ignore]
fn deep() {
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse().ok());
    let seed = env("TD_FUZZ_SEED").unwrap_or(7);
    let secs = std::time::Duration::from_secs(env("TD_FUZZ_SECS").unwrap_or(60));
    let (cases, unknown) = run(seed, secs, u64::MAX);
    eprintln!("statusfuzz: {cases} screens, seed {seed}, {unknown} unknown, no failure");
}
