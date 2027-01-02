//! Agent-wall HUD — the read-only "scoreboard" over a wall of agent panes.
//!
//! Coding agents print their own progress on the bottom line of their TUI —
//! e.g. Claude: `✷ Accomplishing… (13m 18s · ↓ 59.0k tokens · still thinking
//! with high effort)`. The hard part of watching many agents is knowing, at a
//! glance, *who is working, who is blocked on you, and how much they've spent*.
//! This module turns that already-on-screen line into a compact [`AgentStatus`]
//! the HUD renders.
//!
//! ## What must always hold
//!
//! An agent's own words share the screen with its program's status lines, and
//! often quote them: "the client now backs off at a rate limit", "do you want
//! to keep the old limits?", "the footer said esc to interrupt". So:
//!
//! 1. Words the agent wrote never decide its state. With its input box on
//!    screen, a question counts only below the box, an error only where the
//!    program prints one, and a running turn only where the program draws one.
//! 2. Where the screen cannot settle it, the answer is [`AgentState::Unknown`],
//!    never the likelier guess.
//! 3. A dialog waiting on the person is never read as rest or as a running
//!    turn, whatever is above it.
//!
//! `statusfuzz.rs` checks these on thousands of made-up screens.
//!
//! Pure logic on purpose — no gpui — so the parser is unit-tested. `pane.rs`
//! feeds it the live bottom rows (`agent_status`); `main.rs` paints it.

/// What an agent pane is doing right now, in priority order for the wall HUD.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AgentState {
    /// A turn is running (spinner / "esc to interrupt" / "still thinking").
    Working,
    /// Stopped, waiting on the human — a permission prompt or a question.
    Blocked,
    /// A rate-limit / API error is visible.
    Error,
    /// Turn finished with an unacknowledged "agent finished" alert.
    Finished,
    /// Agent at rest with nothing pending (or a plain shell).
    ///
    /// **The parser can now claim this, and the reason it once could not is
    /// worth keeping.** From rows alone a resting agent and a screen this code
    /// cannot read were the same picture — there were positive tests for
    /// working, errored and blocked and none at all for at-rest, so rest was
    /// only ever the absence of evidence. [`is_resting`] gives it evidence of
    /// its own: the idle furniture an agent CLI prints at its prompt. Recognised
    /// rest is a finding; unrecognised anything is still [`AgentState::Unknown`],
    /// and the two must never merge again.
    #[default]
    Idle,
    /// Frozen by Terminal Delight while idle, its memory pushed out (see
    /// `agentrest`). Never parsed from a screen: the window sets it, and a
    /// latched bell cannot turn it into [`AgentState::Finished`].
    Resting,
    /// The agent was ended while idle and its conversation kept; a key in the
    /// pane brings it back. The pane's foreground is a shell by then, which is
    /// why the window, not the screen, says so.
    Asleep,
    /// The pane is an agent and its screen matched no rule here.
    ///
    /// This used to be `Idle`, and that conflation is the defect this variant
    /// exists to end: an attention surface built on it would answer "nothing
    /// needs you" for a pane it simply could not read. Unknown is shown, is
    /// never counted as wanting a human, and is never decorated as activity.
    Unknown,
}

impl AgentState {
    /// A single-glyph badge for the scoreboard.
    pub fn badge(self) -> &'static str {
        match self {
            AgentState::Working => "\u{25b6}",  // ▶
            AgentState::Blocked => "\u{23f8}",  // ⏸
            AgentState::Error => "\u{2715}",    // ✕
            AgentState::Finished => "\u{2713}", // ✓
            AgentState::Idle => "\u{00b7}",     // ·
            AgentState::Resting => "\u{263e}",  // ☾
            AgentState::Asleep => "z",
            AgentState::Unknown => "?",
        }
    }

    /// Glyphs supported by the chrome font, shared by the counter and pool.
    pub fn rail_badge(self) -> &'static str {
        match self {
            Self::Working => "\u{25b6}",
            Self::Blocked => "\u{2016}",
            Self::Error => "\u{2715}",
            Self::Finished => "\u{2713}",
            Self::Idle => "\u{25cb}",
            Self::Resting => "\u{f0594}",
            Self::Asleep => "\u{f04b2}",
            Self::Unknown => "?",
        }
    }

    /// The state's name. English always: it is part of an element id
    /// (`mcps-working` in main.rs) and is what agents read; [`Self::label_in`]
    /// is the same word for a person.
    pub fn label(self) -> &'static str {
        match self {
            AgentState::Working => "working",
            AgentState::Blocked => "blocked",
            AgentState::Error => "error",
            AgentState::Finished => "done",
            AgentState::Idle => "idle",
            AgentState::Resting => "resting",
            AgentState::Asleep => "asleep",
            AgentState::Unknown => "unknown",
        }
    }

    /// [`Self::label`] as a person reads it, in `l`.
    pub fn label_in(self, l: crate::lang::Lang) -> &'static str {
        let t = &l.strings().parts;
        match self {
            AgentState::Working => t.hud_state_working,
            AgentState::Blocked => t.hud_state_blocked,
            AgentState::Error => t.hud_state_error,
            AgentState::Finished => t.hud_state_done,
            AgentState::Idle => t.hud_state_idle,
            AgentState::Resting => t.hud_state_resting,
            AgentState::Asleep => t.hud_state_asleep,
            AgentState::Unknown => t.hud_state_unknown,
        }
    }

    /// True for the states a human should look at first (the whole point of the
    /// HUD): an agent waiting on you, or one that has errored.
    ///
    /// `Unknown` is deliberately not one of them. "We could not tell" is not a
    /// yes, and a count that treats it as one turns every parser gap into an
    /// alarm. It is shown with its own mark instead, which is the honest shape:
    /// visible, and not counted.
    pub fn needs_you(self) -> bool {
        matches!(self, AgentState::Blocked | AgentState::Error)
    }

    /// Nothing is happening that a person should be shown as movement.
    ///
    /// Both resting and unreadable panes are quiet: a glow or a live badge on a
    /// screen nobody could parse is the interface asserting activity it has not
    /// observed.
    pub fn is_quiet(self) -> bool {
        matches!(self, AgentState::Idle | AgentState::Unknown)
    }
}

/// Fold in the one thing the rows cannot show: whether a finish bell is
/// unacknowledged.
///
/// The bell is a pane's own state, so the parser never sees it and the caller
/// has to apply it. It promotes only a QUIET state, because a bell says a turn
/// ended and says nothing about a screen that is currently working, blocked or
/// errored — those are live and outrank a stale finish.
///
/// **Why this is a function and not two lines at the call site.** It was two
/// lines at the call site, comparing against `Idle`, and adding [`AgentState::Unknown`]
/// made that comparison unreachable: the parser stopped returning `Idle`, so a
/// finished agent whose screen carried nothing matchable reported `Unknown` and
/// the done state quietly went to zero. Nothing failed — no test covered the
/// pairing, because the bell lives on the pane and the parser is pure. Here, it
/// is testable.
pub fn with_bell(state: AgentState, bell: bool) -> AgentState {
    if bell && state.is_quiet() {
        AgentState::Finished
    } else {
        state
    }
}

/// One agent pane's live status, parsed from its bottom-of-screen line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentStatus {
    pub state: AgentState,
    /// The gerund the agent shows, e.g. "Accomplishing".
    pub gerund: Option<String>,
    /// Elapsed time on the current turn, kept as the agent's own string
    /// ("13m 18s") — we only display it.
    pub elapsed: Option<String>,
    /// Tokens reported for the current turn (normalised to a count).
    pub turn_tokens: Option<u64>,
    /// What the agent says it is doing this instant — the `● Calling lean-ctx,
    /// terminal-delight 3 times…` line Claude Code prints above its spinner
    /// while a tool call is in flight. The bullet and the ellipsis stripped;
    /// absent when no such line is on screen.
    pub doing: Option<String>,
}

impl AgentStatus {
    /// Is a turn actively running? (drives the live timer + token accrual)
    pub fn working(&self) -> bool {
        self.state == AgentState::Working
    }
}

/// The spinner frames an agent CLI cycles through at the head of its status
/// line. Claude's set, observed live: `·` `✢` `✳` `✶` `✷` `✻` `✽`.
const SPINNER_FRAMES: [char; 7] = ['\u{b7}', '✢', '✳', '✶', '✷', '✻', '✽'];

/// Is this row an agent's LIVE SPINNER — the `✻ Forming… (6m 34s · ↓ 50.0k
/// tokens)` line a CLI repaints for as long as a turn is running?
///
/// **This is the needle that survives a narrow pane, and that is why it exists.**
/// Every other working marker we had lived on the footer Claude Code prints
/// last, and that footer is RESPONSIVE: at a tiled width it truncates to
/// `⏵⏵ auto mode on (shift+tab to  ·` — before the `· esc to interrupt ·` that
/// the whole detector rested on. Measured across one window on 2026-09-17: the
/// wide panes carried the phrase, the narrow ones carried nothing, and a pane
/// visibly mid-turn read as idle in every surface downstream (no robot on its
/// tab or its tree row, no tool face, no finish bell, and `needs_input` free to
/// fire while the agent was still talking). The spinner line is the same fact
/// printed at the top of the same block, it is short, and it is never elided.
///
/// The shape is deliberately tight, because a loose needle matched against
/// PAYLOAD is how this file earned three false-positive bugs in one day (#238,
/// #239, #240). All of these must hold:
///
/// * the first non-blank character is a spinner frame — anchored, not `contains`;
/// * what follows is trailed by `…`, or is one bare gerund (`…ing`), which is
///   what separates `· Puzzling… (5m 58s)` from a prose bullet `· Update (2m
///   ago)`;
/// * the parentheses after it hold an ELAPSED TIME.
///
/// Codex is untouched here: it does not print this line, and its panes keep the
/// `esc to interrupt` needle they already matched.
pub fn is_live_spinner(row: &str) -> bool {
    let t = row.trim_start();
    if is_running_spinner(t) {
        return true;
    }
    // The older build's line, one bare gerund and no ellipsis.
    let mut chars = t.chars();
    if !chars.next().is_some_and(|c| SPINNER_FRAMES.contains(&c)) {
        return false;
    }
    let rest = chars.as_str().trim_start();
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if !(3..=24).contains(&word.len()) || !word.ends_with("ing") {
        return false;
    }
    let Some(inner) = rest[word.len()..].trim_start().strip_prefix('(') else {
        return false;
    };
    // The first `·`-separated field of the group. Claude puts the clock first
    // and everything else (tokens, "thinking", effort) after it, so this is the
    // one field whose meaning is fixed.
    let first = inner
        .split(')')
        .next()
        .unwrap_or("")
        .split('\u{b7}')
        .next()
        .unwrap_or("");
    is_time(&first.to_ascii_lowercase())
}

/// What a screen says about the agent's turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// The program is drawing a turn in flight.
    Running,
    /// No turn is in flight: nothing says so, or the turn's own ending, or a
    /// dialog, is below whatever did.
    Stopped,
    /// A row that reads like a turn in flight is there with something newer
    /// under it. It may be an old row, a quotation, or a live turn with a
    /// queued message below it, and the screen does not say which.
    Unsure,
}

/// Is a turn running on this screen?
///
/// One ranking, consulted by both readers of it: [`parse_status_line`] for the
/// rail, and `TerminalView::agent_is_thinking` for the badge, the reels and the
/// finish bell. They used to hold separate copies of the needle list, and two
/// rankings of one pane can disagree about whether the person is the
/// bottleneck.
///
/// A row counts for where it is drawn and how it begins, not for the words in
/// it. Claude Code says a turn is running in the footer under its box, or on
/// the spinner line just above it. Codex says it on the status row just above
/// its composer. The same words further up are the agent's prose or a tool's
/// output, and used to read as working for as long as they stayed on screen.
pub fn turn_on_screen(rows: &[String]) -> Turn {
    let Some((top, below)) = input_box_at(rows) else {
        return turn_without_a_box(rows);
    };
    if rows[below..].iter().any(|r| asks_outright(r)) {
        return Turn::Stopped;
    }
    let claude = rows[top].trim_start().starts_with('\u{2500}');
    if claude && rows[below..].iter().any(|r| says_interrupt(r)) {
        return Turn::Running;
    }
    let above = &rows[..top];
    match last_at_the_edge(above) {
        Some(r) if is_program_turn_row(r) => Turn::Running,
        Some(r) if is_done_line(r) => Turn::Stopped,
        // A spinner line a narrow pane cut short, before its clock or before
        // its `…`. Only the program draws a frame at the left edge.
        Some(r) if r.starts_with(is_spinner_frame) => {
            if r.contains('\u{2026}') {
                Turn::Running
            } else {
                Turn::Unsure
            }
        }
        // Codex cuts its status row with a `…` where the pane ends, which can be
        // before the clock, and in some turns leaves out the interrupt hint. And
        // it lists queued messages only while there is a turn for them to wait on.
        Some(_) if !claude && may_be_codex_status(above) => Turn::Unsure,
        // Only a row at the left edge, where the program draws its own, leaves
        // a doubt. An indented one is inside a reply or a tool's output.
        _ if above
            .iter()
            .any(|r| is_program_turn_row(r) || is_cut_spinner(r)) =>
        {
            Turn::Unsure
        }
        _ => Turn::Stopped,
    }
}

/// [`turn_on_screen`] where no input box is up: a pane too short to show it, a
/// dialog in its place, or a screen caught half drawn.
fn turn_without_a_box(rows: &[String]) -> Turn {
    let Some(at) = rows
        .iter()
        .rposition(|r| is_program_turn_row(r) || (says_interrupt(r) && begins_like_a_footer(r)))
    else {
        // The words are somewhere, in a row that no program draws.
        return if rows.iter().any(|r| crate::screenread::row_is_working(r)) {
            Turn::Unsure
        } else {
            Turn::Stopped
        };
    };
    let newer = &rows[at + 1..];
    if newer.iter().any(|r| asks_outright(r)) {
        return Turn::Stopped;
    }
    match last_at_the_edge(newer) {
        Some(r) if is_done_line(r) => Turn::Stopped,
        Some(r) if opens_an_agents_row(r) => Turn::Unsure,
        _ => Turn::Running,
    }
}

/// The last thing the program drew at the left edge. Its tips, to-do rows and
/// tool results are indented; a new message, a finished turn's line and a
/// person's words are not. Claude Code's `∷ Compacted while idle` notice is
/// looked past, because it prints under the line that ends a turn.
fn last_at_the_edge(rows: &[String]) -> Option<&str> {
    rows.iter()
        .rev()
        .map(String::as_str)
        .find(|r| r.starts_with(|c: char| !c.is_whitespace() && c != '\u{2237}'))
}

/// Does this row open something the agent said or did? `●` and `⏺` in Claude
/// Code, `•` in Codex.
fn opens_an_agents_row(row: &str) -> bool {
    row.starts_with(['\u{25cf}', '\u{23fa}', '\u{2022}'])
}

/// A row the program draws at the left edge while a turn runs, in either agent.
fn is_program_turn_row(row: &str) -> bool {
    !row.starts_with(char::is_whitespace)
        && (is_live_spinner(row) || crate::screenread::codex_working_row(row))
}

/// A spinner line a narrow pane cut before its clock: a frame at the left edge
/// and a `…`. A finished turn's line has none.
fn is_cut_spinner(row: &str) -> bool {
    row.starts_with(is_spinner_frame) && row.contains('\u{2026}')
}

/// The last row above Codex's composer, where it could be a turn in flight and
/// does not say so outright. A row with a wrapped line under it is a reply: what
/// Codex hangs under its status row opens with a `└`.
fn may_be_codex_status(above: &[String]) -> bool {
    let Some(at) = above
        .iter()
        .rposition(|r| r.starts_with(|c: char| !c.is_whitespace()))
    else {
        return false;
    };
    let queue = [
        "\u{2022} Queued follow-up",
        "\u{2022} Messages to be submitted",
    ];
    let t = above[at].trim_end();
    if queue.iter().any(|q| t.starts_with(q)) {
        return true;
    }
    let under = above.get(at + 1).map_or("", |r| r.trim());
    if !(under.is_empty() || under.starts_with('\u{2514}')) {
        return false;
    }
    // A person can turn the bullet off. Their own words open with a `›`.
    if t.starts_with('\u{203a}') {
        return false;
    }
    // `… (3s • esc to interrupt) · 1 background terminal running`
    let cut = t.ends_with('\u{2026}');
    let t = t
        .split_once(") \u{b7} ")
        .map_or(t, |(row, _note)| &t[..=row.len()]);
    let bare_clock = t
        .strip_suffix(')')
        .and_then(|r| r.rsplit_once(" ("))
        .is_some_and(|(_, c)| {
            c.split(' ').all(|p| {
                let n = p.trim_end_matches(['h', 'm', 's']);
                n.len() + 1 == p.len() && n.chars().all(|c| c.is_ascii_digit())
            })
        });
    cut || bare_clock || t.ends_with(" \u{2022} esc to interrupt)")
}

fn says_interrupt(row: &str) -> bool {
    row.to_ascii_lowercase().contains("esc to interrupt")
}

/// `  ⏵⏵ auto mode on …`, `  ⏸ plan mode on …`, or the bare hint at the left
/// edge. Indented, the bare hint is a reply that wrapped there.
fn begins_like_a_footer(row: &str) -> bool {
    row.trim_start().starts_with(['\u{23f5}', '\u{23f8}'])
        || row
            .trim_start_matches('(')
            .to_ascii_lowercase()
            .starts_with("esc to interrupt")
}

/// The line Claude Code prints when a turn has ended, at the left edge:
/// `✻ Brewed for 2h 38m 30s · done 4:29 PM`, and before that build without the
/// clock. Nothing in it is bracketed, which is what a live spinner is.
fn is_done_line(row: &str) -> bool {
    let mut chars = row.chars();
    if !chars.next().is_some_and(is_spinner_frame) {
        return false;
    }
    let Some((word, spent)) = chars.as_str().trim_start().split_once(" for ") else {
        return false;
    };
    !word.is_empty()
        && word.chars().all(|c| c.is_alphabetic() || c == '-')
        && spent.starts_with(|c: char| c.is_ascii_digit())
        && is_time(spent.split('\u{b7}').next().unwrap_or(""))
}

/// Parse the visible bottom rows of an agent pane into an [`AgentStatus`].
///
/// `rows` is the live screen, top-to-bottom. We do not assume a fixed format:
/// we look for the richest status row and pull whatever is present, degrading
/// gracefully (a bare "esc to interrupt" still reads as Working, just without
/// metrics). `Finished` is *not* decided here — the caller layers it on from
/// the pane's unacknowledged bell.
pub fn parse_status_line(rows: &[String]) -> AgentStatus {
    use crate::screenread::{wall, Wall};
    let turn = turn_on_screen(rows);
    let state = if turn == Turn::Running {
        AgentState::Working
    } else {
        let wall = wall(rows);
        let live = &rows[asking_from(rows)..];
        if wall == Wall::Hit {
            AgentState::Error
        } else if live.iter().any(|r| asks_outright(r)) {
            AgentState::Blocked
        } else if turn == Turn::Unsure
            || wall == Wall::Unsure
            || live
                .iter()
                .any(|r| is_blocked_prompt(&r.to_ascii_lowercase()))
        {
            // Something on the screen says otherwise and does not prove it. Not
            // rest: a prompt would be typed on that word.
            AgentState::Unknown
        } else if is_resting(rows) {
            // The agent's own idle furniture is on screen. It is not working, it
            // has not errored and it is not asking — it is sitting at its
            // prompt, which is a thing we can recognise rather than a thing we
            // failed to.
            AgentState::Idle
        } else {
            // Nothing matched. That is not the same as an agent at rest, and
            // saying so was the bug: a queue built on this reported "nothing
            // needs you" for a pane whose screen it could not read. The caller
            // knows whether this pane is even an agent; this function only
            // knows what it failed to recognise.
            AgentState::Unknown
        }
    };
    let mut st = AgentStatus {
        state,
        ..Default::default()
    };
    // The numbers belong to a turn that is running. Read off any other screen
    // they are an old turn's, or words in a reply.
    if turn == Turn::Running {
        read_the_turn(rows, &mut st);
    }
    st
}

/// The running turn's word, clock, tokens and current tool call.
fn read_the_turn(rows: &[String], st: &mut AgentStatus) {
    // The richest status row: the live spinner line, then one carrying a
    // "(… tokens …)" group, and only then the footer. The lowest of each,
    // because a quotation of one is above the real one. The spinner carries no
    // token count for the first seconds of a turn (`✢ Effecting… (30s ·
    // thinking more with max effort)`), and falling straight to the footer put
    // its mode indicator on the bench as the agent's word: a first turn
    // headlined **auto mode on**.
    let lowest = |f: &dyn Fn(&str) -> bool| rows.iter().rev().find(|r| f(r));
    let status_row = lowest(&is_program_turn_row)
        .or_else(|| {
            lowest(&|r| {
                crate::screenread::row_is_working(r) && r.to_ascii_lowercase().contains("tokens")
            })
        })
        .map(|r| (r.as_str(), true))
        .or_else(|| lowest(&says_interrupt).map(|r| (r.as_str(), false)));

    // `spoken`: the row is the agent's own status line, so the words before
    // its `(` are its gerund. The footer's are a mode name and never are.
    if let Some((rowtext, spoken)) = status_row {
        if let Some(open) = rowtext.find('(') {
            // gerund = the words before the '(' minus the spinner glyph + ellipsis
            let head = rowtext[..open].trim();
            let g = head
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .trim_end_matches(['\u{2026}', '.', ' '])
                .trim();
            if spoken && !g.is_empty() && g.chars().count() <= 24 {
                st.gerund = Some(g.to_string());
            }
            let inner = rowtext[open + 1..].split(')').next().unwrap_or("");
            for field in inner.split(['\u{00b7}', '\u{2022}']) {
                let f = field.trim();
                let fl = f.to_ascii_lowercase();
                if fl.contains("tokens") {
                    st.turn_tokens = parse_tokens(f);
                } else if is_time(&fl) {
                    st.elapsed = Some(f.to_string());
                }
            }
        } else if rowtext.to_ascii_lowercase().contains("tokens") {
            st.turn_tokens = parse_tokens(rowtext);
        }
    }

    // The in-flight tool line, if one is up. The LAST such row wins, because
    // the one nearest the spinner is the current call and the ones above it
    // are history that has not scrolled off yet.
    st.doing = rows.iter().rev().find_map(|r| doing_line(r));
}

/// Is the agent at its prompt with nothing going on? Asked last, after a turn,
/// an error and a question have each been ruled out.
fn is_resting(rows: &[String]) -> bool {
    if codex_composer_at(rows).is_some() {
        return true;
    }
    let Some((top, below)) = input_box_at(rows) else {
        // No box to look under. A footer is the last thing on a screen, so
        // only the last rows can be one.
        let last: Vec<&String> = rows
            .iter()
            .rev()
            .filter(|r| !r.trim().is_empty())
            .take(FOOTER_ROWS)
            .collect();
        return last.iter().any(|r| is_rest_furniture(r)) || ends_on_a_finished_turn(rows);
    };
    has_empty_claude_composer(rows)
        || rows[below..].iter().any(|r| is_rest_furniture(r))
        || last_at_the_edge(&rows[..top]).is_some_and(is_done_line)
}

/// How many rows a footer can take: Codex wraps its own onto three.
const FOOTER_ROWS: usize = 3;

/// The text of an in-flight tool line — `● Calling lean-ctx 2 times…` — with
/// its bullet and ellipsis removed, or `None` for any other row.
///
/// Anchored and shaped like [`is_live_spinner`], for the same reason: a
/// bullet followed by a capitalised verb and a trailing `…` is the shape
/// Claude Code prints while a call runs, and a finished call's row (`⏺
/// Bash(ls)`) has no ellipsis, so it does not match — which is what keeps the
/// card from naming a tool the agent already put down.
pub fn doing_line(row: &str) -> Option<String> {
    let t = row.trim_start();
    let rest = t
        .strip_prefix('\u{25cf}')
        .or_else(|| t.strip_prefix('\u{23fa}'))?
        .trim();
    let body = rest.strip_suffix('\u{2026}')?.trim_end();
    let first = body.chars().next()?;
    if !first.is_ascii_uppercase() || body.chars().count() > 96 {
        return None;
    }
    Some(body.to_string())
}

/// Is this the furniture an agent CLI shows while it sits at its prompt doing
/// nothing?
///
/// **The missing positive test.** The parser had one for working, one for
/// errored and one for blocked, and nothing for at-rest — so a resting agent
/// matched none of them and fell to [`AgentState::Unknown`]. That was correct in
/// the narrow sense (nothing was recognised) and useless in practice: on a fleet
/// of two dozen mostly-idle panes the rail's unreadable lane held almost all of
/// them, which is not a report about anything.
///
/// **Safe by ordering, which is why it can be a heuristic at all.** This is
/// consulted LAST, after working, error and blocked have each had their say. A
/// marker that fires wrongly can therefore only turn an Unknown into a rest — it
/// can never hide a prompt, a wall or a live turn, because those are decided
/// before control reaches here. The failure mode of a bad needle is a pane that
/// stops being listed as unreadable, not a pane that stops asking for you.
///
/// Anything unrecognised still falls through to Unknown. Adding a needle can
/// only shrink that set, and the collapsed "N panes could not be read" line is
/// what keeps the remainder visible instead of silently absorbed.
///
/// It is read from how the row begins. Claude Code's reply about its own
/// footer ("the hint says ? for shortcuts") is not the footer.
fn is_rest_furniture(row: &str) -> bool {
    const NEEDLES: [&str; 8] = [
        "? for shortcuts",
        // Codex's empty composer. A narrow Codex pane drops `? for shortcuts`
        // from its footer and keeps this, and while it works the `Working (…
        // esc to interrupt)` row above wins first (2026-11-17: two tiled GPT
        // agents never came to rest, so the Floor could not prompt them).
        "ask codex to do anything",
        // The truncated form first, because it is the one a tiled pane leaves.
        // `shift+tab to cycle` is the same footer at a width that fits, and a
        // narrow column cuts it to `auto mode on (shift+tab to` — which is how
        // eight resting panes came to sit in the rail's unreadable lane.
        "auto mode on",
        "shift+tab to cycle",
        "auto-accept edits on",
        "plan mode on",
        "bypassing permissions",
        "send with enter",
    ];
    let t = row.trim_start();
    // `⏵⏵ auto mode on`, `⏸ plan mode on`, `› Ask Codex to do anything`.
    let marked = t.trim_start_matches(['\u{23f5}', '\u{23f8}', '\u{203a}']);
    let l = marked.trim_start().to_ascii_lowercase();
    NEEDLES.iter().any(|n| l.starts_with(n))
        || (marked.len() < t.len() && l.contains("(shift+tab to"))
}

/// A Claude Code pane too short to show its footer still says how its last
/// turn ended: `✻ Brewed for 2h 38m 30s · done 4:29 PM`. When that line is the
/// last thing on the screen, the turn is over and nothing has come after it,
/// so the agent is at its prompt. Only the last non-blank row counts: the same
/// line further up is history under whatever came next, and working, errors
/// and questions are all decided before this is asked. Claude Code's own
/// "Update available" notice can print under it, so that one row is looked
/// past (seen 2026-11-17, right after the window was swapped).
fn ends_on_a_finished_turn(rows: &[String]) -> bool {
    let Some(last) = rows.iter().rev().map(|r| r.trim()).find(|r| {
        !r.is_empty()
            && !r.to_ascii_lowercase().starts_with("update available")
            && !is_input_box_furniture(r)
    }) else {
        return false;
    };
    is_done_line(last) && last.contains("\u{00b7} done ")
}

/// A row that is only part of Claude Code's input box: a rule of `─`, or the
/// bare `❯` of an empty box. Looked past when finding a pane's last real row,
/// because a short pane can show the done line, then just the box's furniture
/// (seen 2026-11-17 at 22:58 on a five-row pane, with the `❯` not even drawn).
fn is_input_box_furniture(row: &str) -> bool {
    let t = row.trim();
    t == "\u{276f}" || (!t.is_empty() && t.chars().all(|c| c == '\u{2500}'))
}

/// Claude Code's input box with nothing typed in it: a row that is only `❯`,
/// directly under a rule of `─`. It is on screen whenever a turn has ended,
/// however short the pane, and a working spinner above it is decided before
/// this is asked; a question's words above it are history ([`asking_from`]). Seen 2026-11-17 on a six-row tiled pane whose
/// footer and done line were both unreadable as rest.
fn has_empty_claude_composer(rows: &[String]) -> bool {
    empty_claude_composer_at(rows).is_some()
}

/// The row of the lowest empty Claude Code input box's `❯`, if one is up.
fn empty_claude_composer_at(rows: &[String]) -> Option<usize> {
    rows.windows(2)
        .rposition(|w| {
            let rule = w[0].trim();
            !rule.is_empty() && rule.chars().all(|c| c == '\u{2500}') && w[1].trim() == "\u{276f}"
        })
        .map(|i| i + 1)
}

/// The first row a question to the person can be on. Claude Code draws its
/// input box only while nothing is asking: a permission prompt, a question or
/// a plan to approve takes the box's place. So the words of a question above
/// the box are the agent's own prose, scrolled up into history. A writer that
/// ended its turn with "I'm waiting for your findings or the request to
/// commit" read as blocked, and its director's prompt waited ten minutes and
/// failed (#1527).
///
/// The box need not be empty. At rest Claude Code fills it with a grey guess
/// at the person's next words, which reads here as text like any other. Two
/// agents whose last message said the wait "for your notes" had been stopped
/// read as blocked over such a guess (2026-12-30), and notes sent to them
/// would have waited up to twelve hours.
///
/// Codex is the same: an approval is drawn in place of its composer, never
/// beside it (`BottomPane::renderable_for_views` in Codex 0.177, and its own
/// `status_widget_and_approval_modal` picture), so words above the composer
/// are history there too (#1601).
fn asking_from(rows: &[String]) -> usize {
    input_box_at(rows).map_or(0, |(_, below)| below)
}

/// The agent's own input box, whichever agent it is: its first row and the
/// first row under it. The lowest on screen, since an older one can still be
/// showing above a dialog.
fn input_box_at(rows: &[String]) -> Option<(usize, usize)> {
    [
        claude_box_at(rows).map(|(top, end)| (top, end + 1)),
        empty_claude_composer_at(rows).map(|i| (i - 1, i + 1)),
        codex_composer_at(rows).map(|i| (i, i + 1)),
    ]
    .into_iter()
    .flatten()
    .max_by_key(|&(_, below)| below)
}

/// Claude Code's input box, words in it or not: a rule of `─`, a `❯` row that
/// is not a menu's numbered option, and the closing rule under it. The first
/// and last rows of the lowest one on screen. Claude Code draws it only while
/// nothing is asking the person (see [`asking_from`]), so a box is evidence
/// that no dialog has taken its place.
fn claude_box_at(rows: &[String]) -> Option<(usize, usize)> {
    let rule = |r: &String| {
        let t = r.trim();
        t.chars().count() >= 4 && t.chars().all(|c| c == '\u{2500}')
    };
    let top = rows.windows(2).rposition(|w| {
        rule(&w[0]) && w[1].starts_with('\u{276f}') && !cursor_on_an_option(&w[1])
    })?;
    let end = rows.iter().skip(top + 2).position(rule)?;
    Some((top, top + 2 + end))
}

/// The row of Codex's composer: the lowest `› ` row that is not a menu's
/// numbered option and has Codex's own footer under it (its model and folder,
/// `← for agents`, or `context left`). Read by structure rather than by the
/// placeholder's words, because Codex rotates its placeholder and a narrow pane
/// cuts it short (`› Ask Codex to do any`, 2026-11-17 22:58). Words pasted into
/// it can push the footer down, so the rows between are not counted.
fn codex_composer_at(rows: &[String]) -> Option<usize> {
    let at = rows
        .iter()
        .rposition(|r| r.starts_with("\u{203a} ") && !cursor_on_an_option(r))?;
    rows[at + 1..]
        .iter()
        .any(|f| {
            let l = f.to_ascii_lowercase();
            l.contains("gpt-") || l.contains("\u{2190} for agents") || l.contains("context left")
        })
        .then_some(at)
}

/// A menu's cursor sitting on one of its numbered options, `❯ 2. No` in Claude
/// Code and `› 1. Yes, proceed` in Codex. Any number, not only the first: a
/// person can move the cursor and walk away.
fn cursor_on_an_option(row: &str) -> bool {
    let t = row.trim_start();
    let Some(rest) = t
        .strip_prefix('\u{276f}')
        .or_else(|| t.strip_prefix('\u{203a}'))
    else {
        return false;
    };
    let rest = rest.trim_start();
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && rest[digits..].starts_with('.')
}

/// Is something on this screen asking the person? Read apart from the state,
/// because [`parse_status_line`] decides working first and rest without
/// knowing every picker, and a prompt typed on either word alone could land in
/// a permission question (pull request 1643).
///
/// Every sign the readers know is counted: the questions [`is_blocked_prompt`]
/// looks for, the pickers `screenread::row_wants_human` does, and a cursor on
/// any numbered option. Where the agent's own input box is on screen, only
/// what is drawn under it counts; the same words above it are the agent's
/// prose, or another screen quoted. With no box, any sign anywhere counts.
pub fn asks_the_person(rows: &[String]) -> bool {
    rows[asking_from(rows)..]
        .iter()
        .any(|r| is_blocked_prompt(&r.to_ascii_lowercase()) || asks_outright(r))
}

/// A row that is a question to the person, rather than one with a question's
/// words somewhere in it: a picker's own furniture, a cursor on a numbered
/// option, or a question's words where the row begins. [`asks_the_person`],
/// which guards typing, counts the looser ones as well.
fn asks_outright(row: &str) -> bool {
    let l = row
        .trim_matches(|c: char| c.is_whitespace() || ('\u{2500}'..='\u{257f}').contains(&c))
        .to_ascii_lowercase();
    crate::screenread::row_wants_human(row)
        || cursor_on_an_option(row)
        || QUESTIONS.iter().any(|q| l.starts_with(q))
        || l.ends_with("(y/n)")
}

/// Does this screen show, beyond doubt, a turn that is running NOW? For the one
/// caller that types into a running turn, a steer. [`turn_on_screen`] also
/// says yes where no input box is up, which is no place to type.
///
/// Three things must hold together, and a screen that shows less is not proof:
/// nothing is asking; the agent's own input box is up; and the running turn is
/// said where the program says it. For Claude Code that is `esc to interrupt`
/// in the footer under the box, or the spinner line above it with nothing newer
/// between (layout read off a live pane, 2026-12-21). For Codex it is the
/// `• Working (` row, the last thing above its composer.
pub fn turn_is_running(rows: &[String]) -> bool {
    input_box_at(rows).is_some() && !asks_the_person(rows) && turn_on_screen(rows) == Turn::Running
}

/// The spinner line of a turn in flight: a frame, what the agent is doing
/// ending in `…`, then a bracket with an elapsed time in any of its fields, or
/// with `esc to interrupt` before there is a time to show. The
/// clock is not always first: `✢ Skedaddling… (running PostToolUse hooks… 2/3 ·
/// 1m 40s · ↓ 8.6k tokens)`, off a live pane on 2026-12-21. Nor is it always one
/// plain word: `✢ Dilly-dallying… (8m 29s · …)` and a `*` frame were both on
/// live panes on 2027-01-02, and neither was known.
fn is_running_spinner(row: &str) -> bool {
    let mut chars = row.chars();
    if !chars.next().is_some_and(is_spinner_frame) {
        return false;
    }
    let Some((doing, inner)) = chars.as_str().trim_start().split_once("\u{2026} (") else {
        return false;
    };
    doing.chars().count() >= 3
        && doing.chars().count() <= 80
        && doing.starts_with(char::is_alphabetic)
        && !doing.contains(['(', '\u{2026}'])
        && inner
            .split(')')
            .next()
            .unwrap_or("")
            .split('\u{b7}')
            .map(str::to_ascii_lowercase)
            .any(|f| is_time(&f) || f.trim() == "esc to interrupt")
}

/// [`SPINNER_FRAMES`] and the plain `*` Claude Code also cycles through. That
/// one is a Markdown bullet as well, so it counts only on a row whose `…` or
/// ` for 2m` says the rest.
fn is_spinner_frame(c: char) -> bool {
    c == '*' || SPINNER_FRAMES.contains(&c)
}

/// The rows below the last thing the person sent, or every row when nothing
/// they sent is on screen. The input box is not part of what was sent.
pub fn newest_turn(rows: &[String]) -> &[String] {
    let sent = |r: &String| {
        crate::screenread::is_human_input_line(r)
            && !cursor_on_an_option(r)
            && r.trim_start().chars().skip(1).any(|c| !c.is_whitespace())
    };
    let input_box = claude_box_at(rows)
        .map(|(top, _)| top)
        .or_else(|| codex_composer_at(rows))
        .unwrap_or(rows.len());
    let from = rows[..input_box]
        .iter()
        .rposition(sent)
        .map_or(0, |i| i + 1);
    &rows[from..]
}

/// How a question to the person begins, or the line under one that says which
/// key answers it. A narrow pane cuts that line before its `Esc to cancel`.
const QUESTIONS: [&str; 7] = [
    "do you want to",
    "would you like to",
    "press enter to continue",
    "press enter to confirm",
    "enter to confirm",
    "waiting for your",
    "approve this",
];

/// Does a (lowercased) row hold a question's words anywhere? Loose: see
/// [`asks_outright`] for a row that is one.
fn is_blocked_prompt(l: &str) -> bool {
    QUESTIONS.iter().any(|n| l.contains(n))
        || l.contains("\u{276f} 1.") // a selected menu option
        || l.contains("(y/n)")
}

/// A field reads as a time if a digit is immediately followed by h/m/s.
fn is_time(s: &str) -> bool {
    let b = s.as_bytes();
    for i in 0..b.len() {
        if b[i].is_ascii_digit() {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j < b.len() && matches!(b[j], b'h' | b'm' | b's') {
                return true;
            }
        }
    }
    false
}

/// Pull a token count out of a "`↓ 59.0k tokens`"-style field. Handles k/M
/// suffixes, thousands commas, and decimals. No regex dependency.
pub fn parse_tokens(s: &str) -> Option<u64> {
    let low = s.to_ascii_lowercase();
    let idx = low.find("tokens")?;
    let prefix = s[..idx].trim_end();
    let run: String = prefix
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | 'k' | 'K' | 'm' | 'M'))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if run.is_empty() {
        return None;
    }
    let (num_part, mult): (&str, f64) = match run.chars().last() {
        Some('k' | 'K') => (&run[..run.len() - 1], 1_000.),
        Some('m' | 'M') => (&run[..run.len() - 1], 1_000_000.),
        _ => (run.as_str(), 1.),
    };
    let cleaned: String = num_part.chars().filter(|c| *c != ',').collect();
    let val: f64 = cleaned.parse().ok()?;
    if val < 0. {
        return None;
    }
    Some((val * mult).round() as u64)
}

/// Compact a token count for display: `840`, `59.0k`, `1.2M`.
/// A turn's token count for the agent wall: the number when it was read off
/// the agent's status line, a dash when it was not. `Δ0` would say the turn
/// used nothing, which nobody measured (issue #800).
pub fn fmt_turn_tokens(n: Option<u64>) -> String {
    n.map_or_else(|| "\u{2014}".to_string(), fmt_tokens)
}

/// The fleet's turn tokens: the sum of the counts that were read, and how many
/// agents' counts were not. Unknown turns stay out of the sum (issue #800).
pub fn fleet_turn_tokens(counts: impl IntoIterator<Item = Option<u64>>) -> (u64, usize) {
    counts
        .into_iter()
        .fold((0, 0), |(sum, unknown), c| match c {
            Some(n) => (sum + n, unknown),
            None => (sum, unknown + 1),
        })
}

pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #800: an unknown turn reads as a dash, never Δ0, and the fleet
    /// sum leaves unknown turns out and counts them. Mutation: mapping None to
    /// fmt_tokens(0), or adding unknown turns in as 0 with no count, fails here.
    #[test]
    fn an_unknown_turn_token_count_reads_as_unknown_not_zero() {
        assert_eq!(fmt_turn_tokens(None), "\u{2014}");
        assert_eq!(fmt_turn_tokens(Some(0)), "0");
        assert_eq!(fmt_turn_tokens(Some(1_500)), fmt_tokens(1_500));
        assert_eq!(fleet_turn_tokens([Some(10), None, Some(5), None]), (15, 2));
        assert_eq!(fleet_turn_tokens([None]), (0, 1));
        assert_eq!(fleet_turn_tokens(std::iter::empty()), (0, 0));
    }

    /// The state's name stays English for the element id and agents; the
    /// person's word comes from the language pack and is that same English
    /// word in English.
    #[test]
    fn a_state_label_stays_english_and_translates_for_a_person() {
        use crate::lang::Lang;
        for st in [
            AgentState::Working,
            AgentState::Blocked,
            AgentState::Error,
            AgentState::Finished,
            AgentState::Idle,
            AgentState::Resting,
            AgentState::Asleep,
            AgentState::Unknown,
        ] {
            assert_eq!(st.label_in(Lang::En), st.label());
            for l in Lang::ALL {
                assert!(!st.label_in(l).is_empty(), "{st:?} in {l:?}");
            }
        }
        assert_eq!(AgentState::Finished.label(), "done");
    }

    #[test]
    fn rest_and_sleep_are_neither_wanting_you_nor_promotable_by_a_bell() {
        for st in [AgentState::Resting, AgentState::Asleep] {
            assert!(!st.needs_you(), "{st:?} must not raise the counter's alarm");
            assert!(
                !st.is_quiet(),
                "{st:?} is quiet would let a bell make it Finished"
            );
            assert_eq!(with_bell(st, true), st);
        }
        // The control: a quiet state IS promoted.
        assert_eq!(with_bell(AgentState::Idle, true), AgentState::Finished);
    }

    fn rows(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_parkers_real_status_line() {
        // The exact format from the live wall (image #2).
        let r = rows(&[
            "  some agent output above",
            "\u{2737} Accomplishing\u{2026} (13m 18s \u{00b7} \u{2193} 59.0k tokens \u{00b7} still thinking with high effort)",
            "\u{276f} ",
        ]);
        let st = parse_status_line(&r);
        assert_eq!(st.state, AgentState::Working);
        assert_eq!(st.gerund.as_deref(), Some("Accomplishing"));
        assert_eq!(st.elapsed.as_deref(), Some("13m 18s"));
        assert_eq!(st.turn_tokens, Some(59_000));
    }

    #[test]
    fn stock_esc_to_interrupt_is_working() {
        let st = parse_status_line(&rows(&[
            "\u{273b} Cogitating (45s \u{00b7} 1,234 tokens \u{00b7} esc to interrupt)",
        ]));
        assert_eq!(st.state, AgentState::Working);
        assert_eq!(st.turn_tokens, Some(1_234));
        assert_eq!(st.elapsed.as_deref(), Some("45s"));
    }

    #[test]
    fn bare_interrupt_without_metrics_still_working() {
        let st = parse_status_line(&rows(&["(esc to interrupt)"]));
        assert_eq!(st.state, AgentState::Working);
        assert_eq!(st.turn_tokens, None);
    }

    /// **The regression, taken off the live wall rather than imagined.**
    ///
    /// Captured 2026-09-17 from pid 877618, a pane visibly mid-turn in a tiled
    /// column about 25 columns wide. Claude Code's footer is responsive: at this
    /// width it stops at `(shift+tab to` and the `· esc to interrupt ·` the whole
    /// detector rested on is simply not on screen. Every working needle we had
    /// missed, so a working agent reported idle — no robot on its tab or its
    /// tree row, no tool face, and no bell when it finished.
    ///
    /// The spinner line two rows up is what carries the fact at any width.
    #[test]
    fn a_narrow_pane_whose_footer_truncated_away_esc_to_interrupt_is_still_working() {
        let r = rows(&[
            "\u{25cf} Calling lean-ctx 2 times\u{2026}",
            "\u{273d} Bootstrapping\u{2026} (30s \u{00b7} thinking)",
            "  Update available! Run: mise upgr\u{2026}",
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to  \u{00b7}",
        ]);
        assert_eq!(parse_status_line(&r).state, AgentState::Working);
        assert_eq!(turn_on_screen(&r), Turn::Running);
        assert_eq!(
            parse_status_line(&r).doing.as_deref(),
            Some("Calling lean-ctx 2 times"),
            "the in-flight tool line, bullet and ellipsis stripped"
        );
    }

    /// Captured 2026-11-17 from two Codex panes tiled four to a tab. At rest the
    /// footer is cut to `← for agents    ⚠ 2 warnings · f2 to view`, without the
    /// `? for shortcuts` the detector knew, so a finished worker read Unknown
    /// and the Floor could not hand it its next order. Working, the same
    /// composer placeholder is on screen and the Working row must still win.
    ///
    /// Mutation-tested: dropping the composer needle fails the first assertion.
    #[test]
    fn a_narrow_codex_pane_at_rest_is_idle_and_working_still_wins() {
        let rest = rows(&[
            "  Worked for 2h 23m 54s \u{2022} 4:14 PM",
            "\u{203a} Ask Codex to do anything",
            "  GPT-6.2-Astra high \u{00b7} ~/Work/terminal-",
            "  delight \u{00b7} Improve Terminal Delight speed",
            "  \u{2190} for agents    \u{26a0} 2 warnings \u{00b7} f2 to view",
        ]);
        assert_eq!(parse_status_line(&rest).state, AgentState::Idle);
        let working = rows(&[
            "\u{2022} Working (1h 34m 57s \u{2022} esc to interrupt)",
            "\u{203a} Ask Codex to do anything",
            "  GPT-6.2-Astra high \u{00b7} ~/Work/terminal-",
            "  \u{2190} for agents    \u{26a0} 2 warnings \u{00b7} f2 to view",
        ]);
        assert_eq!(parse_status_line(&working).state, AgentState::Working);
    }

    /// Captured 2026-11-17 22:58, both from panes tiled narrower than before: a
    /// Codex composer cut to `› Ask Codex to do any`, and a five-row Claude pane
    /// showing its done line, then only its input box's rule. Both are at rest.
    ///
    /// Mutation-tested: dropping `codex_composer_at` fails the Codex
    /// assertion; not skipping furniture fails the Claude one.
    #[test]
    fn narrower_panes_at_rest_still_read_idle() {
        let codex = rows(&[
            "  Worked for 1h 2m 3s \u{2022} 8:20 PM",
            "\u{203a} Ask Codex to do any",
            "  GPT-6.2-Astra high \u{00b7} ~/Work/",
            "  \u{2190} for agents    \u{26a0} 2",
        ]);
        assert_eq!(parse_status_line(&codex).state, AgentState::Idle);
        let rotated = rows(&[
            "\u{203a} Find and fix a bug in @filename",
            "  gpt-6.2-astra high \u{00b7} ~",
        ]);
        assert_eq!(
            parse_status_line(&rotated).state,
            AgentState::Idle,
            "a rotated placeholder is still the composer"
        );
        let claude = rows(&[
            "",
            "\u{273b} Brewed for 1h 46m 38s \u{00b7} done 7:08 PM",
            "",
            "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}",
            "",
        ]);
        assert_eq!(parse_status_line(&claude).state, AgentState::Idle);
        let working = rows(&[
            "\u{2022} Working (3m 2s \u{2022} esc to inte",
            "\u{203a} Ask Codex to do any",
            "  GPT-6.2-Astra high \u{00b7} ~/Work/",
        ]);
        assert_eq!(parse_status_line(&working).state, AgentState::Working);
    }

    /// Issue #1479 (Claude's review of #1477): Codex keeps its empty composer on
    /// screen while it works, so a working row cut before `interrupt` by a
    /// narrow pane must still read Working, or the Floor types into a turn.
    ///
    /// Mutation-tested: removing `codex_working_row` makes the truncated row
    /// read Idle.
    #[test]
    fn a_codex_working_row_cut_before_interrupt_still_reads_working() {
        let cut = rows(&[
            "\u{2022} Working (1h 34m 57s \u{2022} esc to inte",
            "\u{203a} Ask Codex to do anything",
            "  GPT-6.2-Astra high \u{00b7} ~/Work/terminal-",
        ]);
        assert_eq!(parse_status_line(&cut).state, AgentState::Working);
        let shorter = rows(&["\u{2022} Working (12s", "\u{203a} Ask Codex to do anything"]);
        assert_eq!(parse_status_line(&shorter).state, AgentState::Working);
        let history = rows(&[
            "\u{2022} Ran cargo test --locked",
            "\u{2022} Explored",
            "\u{203a} Ask Codex to do anything",
        ]);
        assert_eq!(
            parse_status_line(&history).state,
            AgentState::Idle,
            "finished history bullets are not a working row"
        );
    }

    /// Captured 2026-11-17: a Claude Code pane so short that only its last
    /// turn's line was on screen. That line, last and alone, is rest; the same
    /// line with anything after it is not evidence of rest.
    ///
    /// Mutation-tested: reading every row instead of the last fails the second
    /// assertion.
    #[test]
    fn a_short_claude_pane_ending_on_its_done_line_is_idle_and_only_then() {
        let done = rows(&[
            "",
            "\u{273b} Brewed for 2h 38m 30s \u{00b7} done 4:29 PM",
            "",
            "",
        ]);
        assert_eq!(parse_status_line(&done).state, AgentState::Idle);
        let notice = rows(&[
            "",
            "\u{273b} Brewed for 2h 38m 30s \u{00b7} done 4:29 PM",
            "                                Update available \u{00b7} run mise upgrade claude",
            "",
        ]);
        assert_eq!(
            parse_status_line(&notice).state,
            AgentState::Idle,
            "Claude's update notice under the done line is looked past"
        );
        // The same pane a minute later: the empty input box under the notice.
        let composer = rows(&[
            "",
            "",
            "\u{273b} Brewed for 2h 38m 30s \u{00b7} done 4:29 PM",
            "                                Update available \u{00b7} run mise upgrade claude",
            "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}",
            "\u{276f}",
        ]);
        assert_eq!(
            parse_status_line(&composer).state,
            AgentState::Idle,
            "an empty input box under its rule is rest"
        );
        let typed = rows(&[
            "\u{2500}\u{2500}\u{2500}\u{2500}",
            "\u{276f} half a sentence",
        ]);
        assert_eq!(
            parse_status_line(&typed).state,
            AgentState::Unknown,
            "an input box with words in it is not evidence of rest"
        );
        let after = rows(&[
            "\u{273b} Brewed for 2h 38m 30s \u{00b7} done 4:29 PM",
            "\u{25cf} Something the screen shows that no rule reads",
        ]);
        assert_eq!(parse_status_line(&after).state, AgentState::Unknown);
    }

    /// The tool line is the LAST bulleted, unfinished row on screen, and a
    /// finished call — no ellipsis — is not one. Parker asked for the card to
    /// say "the current tool or w/e being used", and the current one is the
    /// one nearest the spinner.
    #[test]
    fn the_doing_line_is_the_current_call_and_never_a_finished_one() {
        let r = rows(&[
            "\u{25cf} Calling lean-ctx\u{2026}",
            "\u{23fa} Bash(cargo test)",
            "\u{25cf} Calling lean-ctx, terminal-delight 3 times\u{2026}",
            "\u{273b} Sauteing\u{2026} (3m 27s \u{00b7} \u{2193} 8.0k tokens)",
        ]);
        let st = parse_status_line(&r);
        assert_eq!(
            st.doing.as_deref(),
            Some("Calling lean-ctx, terminal-delight 3 times")
        );
        assert_eq!(st.elapsed.as_deref(), Some("3m 27s"));
        assert_eq!(st.turn_tokens, Some(8_000));
        assert_eq!(doing_line("\u{23fa} Bash(cargo test)"), None, "finished");
        assert_eq!(doing_line("\u{25cf} lowercase\u{2026}"), None, "not a verb");
        assert_eq!(
            doing_line("  \u{2022} Update available\u{2026}"),
            None,
            "a prose bullet"
        );
        assert_eq!(
            parse_status_line(&rows(&["\u{276f} "])).doing,
            None,
            "nothing in flight at the prompt"
        );
    }

    /// Codex puts the model's own headings and its own notices on its status
    /// row, and cuts the row where the pane ends. None of these is an agent at
    /// rest. A reply that ends by quoting the row is not a turn either.
    #[test]
    fn a_codex_status_row_is_never_an_agent_at_rest() {
        let says = |row: &str| {
            let r = [
                row,
                "",
                "\u{203a} Ask Codex to do anything",
                "",
                "  gpt-6.2-astra high \u{b7} ~/work",
            ];
            turn_on_screen(&r.map(String::from))
        };
        for row in [
            "\u{2022} Booting MCP server: lean-ctx (3s \u{2022} esc to interrupt)",
            "\u{2022} Starting MCP servers (1/3): gmail, easel (3s \u{2022} esc to interrupt)",
            "\u{2022} Inspecting hud.rs parsing (1m 04s \u{2022} esc to interrupt)",
        ] {
            assert_eq!(says(row), Turn::Running, "{row}");
        }
        for row in [
            "\u{2022} Undoing changes (3s)",
            "Undoing changes (3s)",
            "\u{2022} Undoing changes (3s) \u{b7} 1 background terminal running",
            "\u{2022} fixing it (3s \u{2022} esc to interrupt) \u{b7} 1 background terminal running",
            "\u{2022} Investigating rendering co\u{2026}",
            "\u{2022} Investigating rendering (1m\u{2026}",
            "\u{2022} fixing the \"esc\" hint (3s \u{2022} esc to interrupt)",
            "\u{2022} It is fixed. The row reads Working (3s \u{2022} esc to interrupt)",
        ] {
            assert_eq!(says(row), Turn::Unsure, "{row}");
        }
        assert_eq!(says("\u{2022} It is fixed (see above)."), Turn::Stopped);
        assert_eq!(says("\u{203a} and then the docs\u{2026}"), Turn::Stopped);
    }

    /// The same screen at a width that keeps the footer whole. Both halves of
    /// the fleet must answer the same thing — that they did not is the bug.
    #[test]
    fn a_wide_pane_carrying_both_the_spinner_and_the_footer_is_working() {
        let r = rows(&[
            "\u{00b7} Puzzling\u{2026} (5m 58s \u{00b7} \u{2193} 29.5k tokens)",
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle) \u{00b7} esc to interrupt \u{00b7} \u{2190} 2 agents",
        ]);
        assert_eq!(parse_status_line(&r).state, AgentState::Working);
    }

    /// The first seconds of a turn: the spinner has no token count yet, so the
    /// footer used to win the status-row search and its mode name became the
    /// bench's headline. Screen as Parker photographed it, 2026-09-25.
    #[test]
    fn a_first_turn_is_headlined_by_the_spinner_never_the_footer() {
        let r = rows(&[
            "\u{2722} Effecting\u{2026} (30s \u{00b7} thinking more with max effort)",
            "\u{276f} ",
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle) \u{00b7} esc to interrupt \u{00b7} \u{2190} 2 agents",
        ]);
        let st = parse_status_line(&r);
        assert_eq!(st.gerund.as_deref(), Some("Effecting"));
        assert_eq!(st.elapsed.as_deref(), Some("30s"));
        // With only the footer on screen there is no gerund at all — and
        // certainly not the mode's name.
        let footer_only = rows(&[
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle) \u{00b7} esc to interrupt",
        ]);
        assert_eq!(parse_status_line(&footer_only).gerund, None);
    }

    /// A NARROW pane that is genuinely at rest must not be dragged into Working
    /// by the new needle. Trading a false negative for a false positive here is
    /// not a fix: it is a bell that never rings, because the spell never ends.
    #[test]
    fn a_narrow_pane_at_rest_is_still_at_rest() {
        let r = rows(&[
            "\u{23bf}  \"done\"",
            "  Update available! Run: mise u\u{2026}",
            // The footer as a ~25-column column leaves it: `cycle)` is gone too.
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to",
        ]);
        assert_ne!(turn_on_screen(&r), Turn::Running);
        // Idle, not Unknown. The at-rest needle used to read `shift+tab to
        // cycle`, which the same truncation removes, so a resting narrow pane
        // was filed as a screen we could not read.
        assert_eq!(parse_status_line(&r).state, AgentState::Idle);
    }

    /// The needle is anchored and shaped, so ordinary payload does not trip it.
    ///
    /// Every row here is real text off the same wall on the same afternoon,
    /// except the last two, which are the shapes a loose version of this check
    /// would have swallowed: a prose bullet with a relative time in it, and a
    /// demo line that opens with a spinner frame and means nothing.
    #[test]
    fn ordinary_rows_are_not_a_live_spinner() {
        for row in [
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle) \u{00b7} \u{2190} 2 agents",
            "\u{25cf} Calling terminal-delight\u{2026}",
            "  Update available! Run: mise upgr\u{2026}",
            "  new task? /clear to save 336.\u{2026}",
            "  \u{23bf}  \"esc to interrupt\" was the old needle",
            "\u{00b7} Update (2m ago)",
            "\u{2733} Cooked for 5m 3s",
            "",
        ] {
            assert!(!is_live_spinner(row), "matched payload: {row:?}");
        }
    }

    /// Every spinner frame observed in the wild, with the two gerund spellings
    /// Claude actually prints (trailing `…`, and the bare word the older build
    /// used). One frame dropped from the set is one pane that stops reporting.
    #[test]
    fn every_spinner_frame_reads_as_working() {
        for frame in [
            '\u{b7}', '\u{2722}', '\u{2733}', '\u{2736}', '\u{2737}', '\u{273b}', '\u{273d}',
        ] {
            assert!(
                is_live_spinner(&format!(
                    "{frame} Forming\u{2026} (6m 34s \u{00b7} thinking)"
                )),
                "frame {frame:?} with an ellipsis"
            );
            assert!(
                is_live_spinner(&format!("{frame} Cogitating (45s \u{00b7} 1,234 tokens)")),
                "frame {frame:?} bare"
            );
        }
    }

    #[test]
    fn blocked_on_a_permission_prompt() {
        let st = parse_status_line(&rows(&[
            "Bash(rm -rf build)",
            "Do you want to proceed?",
            "\u{276f} 1. Yes",
            "  2. No",
        ]));
        assert_eq!(st.state, AgentState::Blocked);
    }

    /// The number alone proves nothing. A prompt's header prints its sender's
    /// pid on the worker's screen, so a pid holding 529 read as an overloaded
    /// API and the prompt was refused before Enter. The real message names itself.
    #[test]
    fn a_529_in_ordinary_text_is_not_an_api_error() {
        let idle = "? for shortcuts";
        for row in ["[from planner (pid 15294): a line]", "wrote 1529 lines"] {
            let st = parse_status_line(&rows(&[row, idle]));
            assert_eq!(st.state, AgentState::Idle, "{row}");
        }
        for row in ["API Error: 529", "529 overloaded, retrying"] {
            let st = parse_status_line(&rows(&[row, idle]));
            assert_eq!(st.state, AgentState::Error, "{row}");
        }
    }

    /// An agent at rest under a reply about rate limits is at rest. It was
    /// shown as failing, counted as needing its person, and a prompt sent to
    /// it failed.
    #[test]
    fn a_reply_about_rate_limits_leaves_the_agent_at_rest() {
        let idle = "? for shortcuts";
        let st = parse_status_line(&rows(&[
            "\u{276f} why did it stop?",
            "\u{25cf} The API answered with a rate limit, so the client now waits.",
            "  An overloaded server is retried the same way.",
            idle,
        ]));
        assert_eq!(st.state, AgentState::Idle);
        // An error the person has since sent a message past is over.
        let st = parse_status_line(&rows(&[
            "  \u{23bf}  API Error: 529 overloaded_error",
            "\u{276f} try again",
            "\u{25cf} Fixed.",
            idle,
        ]));
        assert_eq!(st.state, AgentState::Idle);
    }

    /// The writer's last screen from #1527, from its transcript: a summary
    /// whose last sentence holds a question's words, the done line, and the
    /// empty input box. That is an agent at rest, and the same words with the
    /// box gone, as a real dialog leaves the screen, still ask.
    ///
    /// Mutation-tested: looking for questions on every row again (the old
    /// parse) fails it at its first assertion.
    #[test]
    fn a_question_in_the_agents_own_prose_above_its_empty_box_is_not_blocked() {
        let rule = "\u{2500}".repeat(40);
        let finished = [
            "- **Unknown:** the 280 minimum is the plan's measurement.",
            "The ready signal is in place, and I'm waiting for your findings or the request to commit.",
            "## Links",
            "| Slice 1 report | file:///tmp/report-1.md |",
            "",
            "\u{273b} Cogitated for 4m 2s",
            "",
            rule.as_str(),
            "\u{276f} ",
            rule.as_str(),
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle)",
        ];
        assert_eq!(parse_status_line(&rows(&finished)).state, AgentState::Idle);
        for prose in [
            "Do you want to keep the old limits?",
            "Would you like to review it first? (y/n)",
            "Press Enter to continue reading the log.",
        ] {
            let mut screen = finished.to_vec();
            screen[1] = prose;
            assert_eq!(
                parse_status_line(&rows(&screen)).state,
                AgentState::Idle,
                "{prose:?} above the empty box is history"
            );
        }
        // A real dialog: the box is gone and the question is live.
        let dialog = [
            "I'm waiting for your findings.",
            rule.as_str(),
            " Bash command",
            "   git commit -m slice-1",
            " Do you want to proceed?",
            " \u{276f} 1. Yes",
            "   2. No",
        ];
        assert_eq!(parse_status_line(&rows(&dialog)).state, AgentState::Blocked);
        // An empty box further up, history under a dialog drawn after it,
        // does not hide that dialog.
        let mut stale = finished[..9].to_vec();
        stale.extend_from_slice(&dialog[1..]);
        assert_eq!(parse_status_line(&rows(&stale)).state, AgentState::Blocked);
    }

    /// The Stephanie agent's last screen on 2026-12-30: a reply that says a
    /// wait "for your notes" was stopped, and Claude Code's own grey guess at
    /// the next message in the box. That is an agent at rest, to the badge and
    /// to a prompt waiting to be typed. A dialog drawn below such a box, or in
    /// place of it, still asks.
    ///
    /// Mutation-tested: looking past an empty box only (the old rule) fails it
    /// at its first assertion.
    #[test]
    fn a_question_in_prose_above_a_suggested_prompt_is_not_blocked() {
        use crate::prompt::Seen;
        let rule = "\u{2500}".repeat(40);
        let finished = [
            "  This computer ran low on memory, so Claude Code stopped the background job that was waiting for your notes. I haven't",
            "  restarted it.",
            "",
            "\u{273b} Worked for 19s \u{b7} done 10:30 PM",
            "",
            rule.as_str(),
            "\u{276f} January 2, make the iPhone fix and open the pull request",
            rule.as_str(),
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle)",
        ];
        let read = |screen: &[&str]| {
            let screen = rows(screen);
            let state = parse_status_line(&screen).state;
            (state, Seen::of_screen(state, &screen))
        };
        assert_eq!(read(&finished), (AgentState::Idle, Seen::Ready));
        for prose in [
            "  Do you want to keep the 16 recordings?",
            "  Would you like to see it first? (y/n)",
        ] {
            let mut screen = finished.to_vec();
            screen[0] = prose;
            assert_eq!(read(&screen), (AgentState::Idle, Seen::Ready), "{prose:?}");
        }
        let dialog = [
            rule.as_str(),
            " Bash command",
            " Do you want to proceed?",
            " \u{276f} 1. Yes",
            "   2. No",
        ];
        let mut below = finished[..8].to_vec();
        below.extend_from_slice(&dialog);
        let mut instead = finished[..5].to_vec();
        instead.extend_from_slice(&dialog);
        for screen in [below, instead] {
            assert_eq!(read(&screen), (AgentState::Blocked, Seen::Blocked));
        }
    }

    /// Issue #1601: the same words in a Codex agent's last message. Codex draws
    /// an approval in place of its composer (its own
    /// `status_widget_and_approval_modal` picture is the second screen), so a
    /// question above a composer is history.
    #[test]
    fn a_question_in_a_codex_reply_above_its_composer_is_not_blocked() {
        for asked in [
            "\u{2022} Both limits are in place. Do you want to keep the old ones?",
            "\u{2022} The page is ready and I'm waiting for your review.",
            "  Would you like to see it first? (y/n)",
        ] {
            let st = parse_status_line(&rows(&[
                asked,
                "",
                "  Worked for 4m 12s \u{2022} 4:14 PM",
                "",
                "\u{203a} Ask Codex to do anything",
                "",
                "  gpt-6.2-astra high \u{b7} ~/Work/terminal-delight",
            ]));
            assert_eq!(st.state, AgentState::Idle, "{asked}");
        }
        let approval = parse_status_line(&rows(&[
            "\u{2022} I'll print it now.",
            "",
            "  Would you like to run the following command?",
            "",
            "  $ echo 'hello world'",
            "",
            "\u{203a} 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "",
            "  Press enter to confirm or esc to cancel",
        ]));
        assert_eq!(approval.state, AgentState::Blocked);
    }

    /// The panel Codex asks a question in, from its own
    /// `question_wrapped_selected_option` picture, over its model line. Its
    /// cursor passed for the composer and the agent read as at rest.
    #[test]
    fn a_codex_question_panel_is_asking_and_not_at_rest() {
        let st = parse_status_line(&rows(&[
            "  Which one first?",
            "",
            "  \u{203a} 2. A suggested answer that is",
            "       long enough to wrap",
            "",
            "  enter submit   \u{2303}] skip",
            "  gpt-6.2-astra high \u{b7} ~/Work",
        ]));
        assert_eq!(st.state, AgentState::Blocked);
    }

    /// Spinner lines off live panes on 2027-01-02, as they are before the first
    /// token count, when nothing else on a narrow pane says a turn is running:
    /// the plain `*` frame, and a word with a hyphen in it.
    #[test]
    fn every_spinner_line_on_a_live_pane_reads_as_working() {
        for line in [
            "* Caramelizing\u{2026} (3s \u{b7} thinking)",
            "\u{2722} Dilly-dallying\u{2026} (4s \u{b7} thinking with high effort)",
            "\u{273b} Saut\u{e9}ing\u{2026} (12s)",
        ] {
            let st = parse_status_line(&rows(&[
                line,
                "",
                "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}",
                "\u{276f}",
                "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}",
                "  \u{23f5}\u{23f5} auto mode on (shift+tab to",
            ]));
            assert_eq!(st.state, AgentState::Working, "{line}");
            assert!(st.elapsed.is_some(), "{line}");
        }
    }

    /// A reply that quotes a status line leaves its agent at rest, with no
    /// clock, tokens or tool of its own. A status line with something newer
    /// under it settles nothing, and the answer is that it is not known.
    #[test]
    fn a_quoted_status_line_is_not_a_turn_and_an_old_one_is_unknown() {
        let rule = "\u{2500}".repeat(20);
        let under = |above: &[&str]| {
            let mut screen = above.to_vec();
            screen.extend([rule.as_str(), "\u{276f}", rule.as_str()]);
            screen.push("  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle)");
            parse_status_line(&rows(&screen))
        };
        let quoted = under(&[
            "\u{25cf} The row was (12s \u{b7} 3k tokens \u{b7} esc to interrupt).",
            "\u{25cf} Reading it again\u{2026}",
        ]);
        let at_rest = AgentStatus {
            state: AgentState::Idle,
            ..Default::default()
        };
        assert_eq!(quoted, at_rest);
        let spinner = "\u{2722} Forming\u{2026} (6m 34s \u{b7} \u{2193} 50.0k tokens)";
        assert_eq!(under(&[spinner]).state, AgentState::Working);
        let old = ["\u{25cf} That is finished."];
        assert_eq!(under(&[spinner, old[0]]).state, AgentState::Unknown);
        // So is a reply that opens like an error and goes on.
        let perhaps = ["\u{25cf} Rate limit reached: the client", "  now waits."];
        assert_eq!(under(&perhaps).state, AgentState::Unknown);
        let over = "\u{273b} Worked for 6m 40s \u{b7} done 2:00 PM";
        assert_eq!(under(&[spinner, old[0], over]).state, AgentState::Idle);
    }

    /// Where no box is drawn a footer can still say an agent is at rest, but only
    /// at the end of the screen. Further up it is something the agent printed.
    #[test]
    fn a_footer_counts_only_at_the_end_of_a_screen_with_no_box() {
        let state = |rows: &[&str]| {
            let rows: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
            parse_status_line(&rows).state
        };
        let quoted = "  ? for shortcuts";
        let more = ["  one", "  two", "  three"];
        assert_eq!(
            state(&["\u{25cf} Read the footer", quoted]),
            AgentState::Idle
        );
        assert_eq!(
            state(&[
                "\u{25cf} Read the footer",
                quoted,
                more[0],
                more[1],
                more[2]
            ]),
            AgentState::Unknown
        );
    }

    #[test]
    fn error_when_rate_limited() {
        let st = parse_status_line(&rows(&["API Error: 529 overloaded, retrying"]));
        assert_eq!(st.state, AgentState::Error);
    }

    /// The test that used to assert the defect.
    ///
    /// It read `idle_when_nothing_matches` and passed a shell prompt, which is
    /// three different claims wearing one value: a shell, an agent at rest, and
    /// a screen this parser cannot read. The parser can only honestly make the
    /// third.
    #[test]
    fn unknown_when_nothing_matches() {
        let st = parse_status_line(&rows(&["pbrown@host:~/proj$ "]));
        assert_eq!(st.state, AgentState::Unknown);
        assert_eq!(st.turn_tokens, None);
    }

    /// An agent sitting at its own prompt is recognised as resting rather than
    /// falling through to unreadable. Without this the rail's unknown lane held
    /// almost every pane on a mostly-idle fleet, which is not a report.
    #[test]
    fn an_agent_at_its_own_prompt_is_resting_not_unreadable() {
        for footer in [
            "? for shortcuts",
            "\u{23f5}\u{23f5} auto-accept edits on (shift+tab to cycle)",
            "\u{23f8} plan mode on",
            "send with enter",
        ] {
            let st = parse_status_line(&rows(&["> ", footer]));
            assert_eq!(
                st.state,
                AgentState::Idle,
                "{footer:?} is an agent at rest, not a screen we failed to read"
            );
        }
    }

    /// **The ordering is what makes the rest test safe**, so it is asserted
    /// rather than left to the reader of the `if` chain. Every louder state is
    /// decided first, so a rest marker that fires wrongly can only turn an
    /// Unknown into a rest — it can never hide a live turn, a wall, or a
    /// question. Each case below carries the idle footer AND something louder,
    /// and the louder thing must win.
    #[test]
    fn a_rest_marker_never_outranks_a_turn_a_wall_or_a_question() {
        let idle = "? for shortcuts";
        let cases = [
            (
                vec![
                    "\u{2733} Refactoring\u{2026} (2m \u{b7} esc to interrupt)",
                    idle,
                ],
                AgentState::Working,
            ),
            (vec!["API Error: overloaded_error", idle], AgentState::Error),
            (vec!["Do you want to proceed?", idle], AgentState::Blocked),
        ];
        for (screen, want) in cases {
            assert_eq!(
                parse_status_line(&rows(&screen)).state,
                want,
                "the idle footer must not outrank {want:?}"
            );
        }
    }

    #[test]
    fn an_unreadable_screen_is_not_counted_as_wanting_you() {
        let st = parse_status_line(&rows(&["\u{2588}\u{2588} garbled \u{2588}\u{2588}"]));
        assert_eq!(st.state, AgentState::Unknown);
        assert!(!st.state.needs_you(), "we could not tell is not a yes");
        assert!(st.state.is_quiet(), "and it is not drawn as movement");
    }

    /// The three states the issue says must stop being one value.
    #[test]
    fn rest_unreadable_and_working_are_three_different_answers() {
        let working = parse_status_line(&rows(&[
            "\u{2733} Refactoring\u{2026} (2m \u{b7} esc to interrupt)",
        ]));
        let unreadable = parse_status_line(&rows(&["wat"]));
        assert_eq!(working.state, AgentState::Working);
        assert_eq!(unreadable.state, AgentState::Unknown);
        assert_ne!(
            unreadable.state,
            AgentState::Idle,
            "a screen we cannot read must never assert rest"
        );
        assert_eq!(AgentState::default(), AgentState::Idle);
    }

    #[test]
    fn a_bell_promotes_a_quiet_state_whatever_kind_of_quiet_it_is() {
        // The case the Unknown change broke: nothing matched, bell ringing.
        assert_eq!(
            with_bell(AgentState::Unknown, true),
            AgentState::Finished,
            "an unreadable screen with a finish bell is finished, not unknown"
        );
        assert_eq!(with_bell(AgentState::Idle, true), AgentState::Finished);
    }

    #[test]
    fn a_bell_never_overrides_something_live() {
        for live in [AgentState::Working, AgentState::Blocked, AgentState::Error] {
            assert_eq!(
                with_bell(live, true),
                live,
                "a stale finish must not mask what the screen says now"
            );
        }
    }

    #[test]
    fn no_bell_changes_nothing() {
        for st in [
            AgentState::Working,
            AgentState::Blocked,
            AgentState::Error,
            AgentState::Finished,
            AgentState::Idle,
            AgentState::Unknown,
        ] {
            assert_eq!(with_bell(st, false), st);
        }
    }

    #[test]
    fn token_suffixes_and_fmt() {
        assert_eq!(parse_tokens("\u{2193} 59.0k tokens"), Some(59_000));
        assert_eq!(parse_tokens("2.1M tokens"), Some(2_100_000));
        assert_eq!(parse_tokens("840 tokens"), Some(840));
        assert_eq!(parse_tokens("1,234,567 tokens"), Some(1_234_567));
        assert_eq!(parse_tokens("no number here tokens"), None);
        assert_eq!(fmt_tokens(840), "840");
        assert_eq!(fmt_tokens(59_000), "59.0k");
        assert_eq!(fmt_tokens(2_100_000), "2.1M");
    }
}
