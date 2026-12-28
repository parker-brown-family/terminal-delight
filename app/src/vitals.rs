//! Three bars per agent card, and the call they add up to: keep going, compact,
//! hand off, or stop.
//!
//! The wall already shows Σ session tokens, which rises whether a session is
//! healthy or dying and so decides nothing. What it cannot show is the drag: a
//! window grown to 550k tokens costs 550k tokens of re-read before the agent has
//! thought about anything, and will cost that again next turn, and the one after.
//!
//! ```text
//!   WINDOW     how full the context is. Exact, not estimated.
//!   FATIGUE    accumulated damage, independent of size.
//!   RELEVANCE  how much of what is loaded still serves the task.
//! ```
//!
//! The pair that earns the space is WINDOW against RELEVANCE, because the two
//! full-context failures need opposite treatment and look identical on a token
//! counter: full + ballast is a cheap compaction, full + load-bearing is a
//! hand-off, and compacting the second destroys detail still in use.
//!
//! **Whole-file parse, deliberately.** An earlier design read a bounded tail to
//! keep the cost down. Measured, that was solving nothing: the biggest transcript
//! on this machine (33MB) parses in ~250ms and the entire seventeen-agent fleet
//! in 560ms — on a background thread, only when a file has grown. The tail would
//! have truncated the churn/retread baselines and dropped compaction scars older
//! than the window, buying imprecision for time nobody was spending.
//!
//! Ported from `scripts/td-agent-vitals.mjs`, which stays as the reference
//! implementation and the differential oracle — see `vitals_oracle_tests`.

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

// ─── context limits ────────────────────────────────────────────────────────
//
// The `[1m]` suffix marks the 1M-token context, and the obvious place to read it
// is the wrong one: `.message.model` says plain `claude-opus-5` on every turn of
// a session demonstrably holding 550k. Only the `cost-state` record spells the
// variant out. Reading the message field alone reports such a session as 275%
// full, clamps it to 100%, and advises compacting an agent with 450k of headroom.
//
// Claude Code has since stopped writing that suffix, because the models from
// Opus 4.7 on have the 1M context without asking for it. Read as 200k, a session
// of one of them was drawn five times too full until the turn it passed 200k:
// on 2026-12-28 none of 500 recent transcripts had a suffix and 302 of 316 Opus
// 5.6 sessions had held more than 200k. Opus 4.6 has a 1M context in the API, but
// Claude Code gives it 200k: 29 of 29 of its sessions compacted by 174k.

const DEFAULT_LIMIT: u64 = 200_000;
const TIERS: [u64; 2] = [200_000, 1_000_000];

/// Claude Code compacts before the hard ceiling; this is what it aims at.
const AUTOCOMPACT_FLOOR: f64 = 0.92;

fn nominal_limit(id: &str) -> u64 {
    if id.contains("[1m]") {
        1_000_000
    } else if let Some(version) = claude_version(id) {
        if version >= (4, 7) {
            1_000_000
        } else {
            200_000
        }
    } else {
        0
    }
}

/// The version in a Claude model's id: `claude-opus-4-7` is 4.7 and
/// `claude-sonnet-4-20250514` is 4.0. An id with its version before the family,
/// as they were up to 3.5, reads as 0.0. `None` for a model that is not Claude.
fn claude_version(id: &str) -> Option<(u32, u32)> {
    let after = ["opus", "sonnet", "haiku", "fable", "mythos"]
        .iter()
        .find_map(|family| id.split_once(family))?
        .1;
    // One or two digits; a longer number is the day the model came out.
    let mut parts = after
        .split('-')
        .skip(1)
        .map_while(|p| p.parse::<u32>().ok().filter(|n| *n < 100));
    let major = parts.next().unwrap_or(0);
    Some((major, parts.next().unwrap_or(0)))
}

/// Three sources, least trusted last: the cost-state key, the message model, and
/// the transcript itself. The transcript outranks both — a window that HELD 550k
/// tokens is not a 200k window, whatever any id claims.
fn context_limit(cost_models: &[String], model: Option<&str>, peak: u64) -> u64 {
    // The cost record also names the models a session only used for errands, so
    // the session's own model is looked up in it first.
    let own = model.and_then(|m| {
        cost_models
            .iter()
            .filter(|k| k.starts_with(m))
            .map(|k| nominal_limit(k))
            .max()
            .or_else(|| Some(nominal_limit(m)))
    });
    let mut limit = own.filter(|n| *n > 0).unwrap_or_else(|| {
        let known = cost_models.iter().map(|k| nominal_limit(k)).max();
        known.unwrap_or(0)
    });
    if limit == 0 {
        limit = DEFAULT_LIMIT;
    }
    if peak > limit {
        limit = TIERS.iter().copied().find(|t| *t >= peak).unwrap_or(peak);
    }
    limit
}

// ─── the bar ───────────────────────────────────────────────────────────────

/// Which direction is bad. Drives the hue, never the length.
///
/// There is no `Neutral` variant, and there does not need to be: a stat that is
/// neither good nor bad renders white by carrying `charge: 0`, which is exactly
/// what WINDOW does below its calm threshold. Neutrality is a value, not a
/// category — which is also why a half-full context and a nearly-full one share
/// one tone and differ only in how far from white they have travelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Rising is worse — the bar reddens.
    Bad,
    /// Rising is better — the bar greens.
    Good,
}

/// The minimum a MEASURED bar ever draws, so a small reading still reads as a
/// bar rather than as a missing one. An unmeasured bar does not use it — see
/// [`Bar::fill`].
pub const MIN_FILL: f32 = 0.07;

/// What a stat with no measurement behind it captions itself.
///
/// An em dash, not `0%` and not `n/a`: it is the one glyph in the card that
/// cannot be mistaken for a quantity.
pub const UNKNOWN: &str = "—";

/// One stat, ready to draw.
#[derive(Debug, Clone)]
pub struct Bar {
    pub label: &'static str,
    /// 0..1 — how far the fill runs, or `None` when the stat was not measured.
    ///
    /// `MIN_FILL` below exists so a genuinely tiny reading still draws as a
    /// bar. It is the wrong answer for an absent one: an unmeasured stat
    /// floored to 7% looks like a session with an almost empty context, which
    /// is the single most reassuring thing this card can imply. Absence gets
    /// its own rendering, and the only way to guarantee that is to make the
    /// renderer unable to ask for a length that does not exist.
    pub fill: Option<f32>,
    pub tone: Tone,
    /// 0..1 — how saturated the far end of the gradient is. 0 is pure white.
    ///
    /// Separate from `fill` on purpose. A context window at 40% is FULLER than
    /// one at 7% but no more alarming, so WINDOW carries its charge on a delayed
    /// ramp while its fill tracks the honest number.
    pub charge: f32,
    /// The right-hand caption: "55%", "126.3k ballast".
    pub caption: String,
}

impl Bar {
    /// What the fill actually draws, floored so a measured bar is always
    /// visible. `None` when there is no reading to draw a length for — the
    /// caller renders the empty state rather than a length of zero.
    pub fn drawn(&self) -> Option<f32> {
        self.fill.map(|f| f.clamp(MIN_FILL, 1.0))
    }

    /// Was this stat measured at all?
    pub fn unknown(&self) -> bool {
        self.fill.is_none()
    }

    /// The bar's heading in `l`, for the card. [`Self::label`] stays English
    /// because it is what identifies the bar; a label this table does not
    /// know is drawn as it is.
    pub fn label_in(&self, l: crate::lang::Lang) -> &'static str {
        let p = l.strings().parts;
        match self.label {
            "CTX WINDOW" => p.vitals_bar_ctx_window,
            "FATIGUE" => p.vitals_bar_fatigue,
            "RELEVANCE" => p.vitals_bar_relevance,
            other => other,
        }
    }
}

/// Smooth 0→1 across `[lo, hi]`, flat outside it. WINDOW's charge rides this so
/// the bar stays white through the comfortable range and only reddens as the
/// ceiling comes into view.
fn smoothstep(lo: f32, hi: f32, v: f32) -> f32 {
    if hi <= lo {
        return if v >= hi { 1.0 } else { 0.0 };
    }
    let t = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Where WINDOW starts to matter, and where it is as loud as it gets.
const WINDOW_CALM: f32 = 0.60;
const WINDOW_ALARM: f32 = 0.98;

/// The same, for FATIGUE — and the calm band is deliberately wide.
///
/// Fatigue reads LOW on healthy sessions: measured across a live seventeen-agent
/// fleet the typical value was 14–25%, because the weighted mix only approaches
/// its ceiling when several signals go bad together. Ramping colour from zero
/// therefore painted every card faintly pink permanently, which is the
/// cry-wolf failure WINDOW already has a delayed ramp to avoid.
///
/// It aims at STOP (0.70) rather than at WATCH (0.45), because WATCH's own
/// sentence is "Nothing wrong yet" — a state whose text says nothing is wrong
/// should not be wearing a warning colour.
const FATIGUE_CALM: f32 = 0.55;
const FATIGUE_ALARM: f32 = 0.78;

/// RELEVANCE is the one bar that is bad at BOTH ends of nothing — it is good
/// when high and bad when low, so its hue diverges rather than ramping one way.
///
/// The thresholds are deliberately the same numbers [`verdict`] decides on: at
/// or above `RELEVANCE_GOOD` a full window is a hand-off rather than a
/// compaction, and at or below `RELEVANCE_BAD` the call is COMPACT. Sharing them
/// means the bar cannot look calm while the chip beside it says to act.
const RELEVANCE_GOOD: f32 = 0.65;
const RELEVANCE_BAD: f32 = 0.45;

/// Hue and saturation for a relevance reading: green as it approaches all,
/// red as it approaches none, white through the band where it is merely
/// unremarkable.
fn relevance_tone(v: f32) -> (Tone, f32) {
    if v >= RELEVANCE_GOOD {
        (Tone::Good, smoothstep(RELEVANCE_GOOD, 1.0, v))
    } else if v <= RELEVANCE_BAD {
        // Inverted: the closer to nothing, the hotter.
        (Tone::Bad, 1.0 - smoothstep(0.0, RELEVANCE_BAD, v))
    } else {
        (Tone::Good, 0.0) // neutral band — white, whatever the tone says
    }
}

// ─── the call ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Call {
    Run,
    Watch,
    Compact,
    HandOff,
    Stop,
    /// The transcript carried no context reading, so there is no call to make.
    ///
    /// A sixth variant rather than a default to RUN. RUN is a statement that
    /// the agent is fine, and it was being made about sessions nobody had
    /// measured — which is the most expensive place to be quietly reassuring.
    Unknown,
}

impl Call {
    pub fn label(self) -> &'static str {
        match self {
            Call::Run => "RUN",
            Call::Watch => "WATCH",
            Call::Compact => "COMPACT",
            Call::HandOff => "HAND OFF",
            Call::Stop => "STOP",
            Call::Unknown => "NO READING",
        }
    }

    /// The verdict chip in `l`. [`Self::label`] stays English: the `vitals`
    /// CLI emits it as the `call` field.
    pub fn label_in(self, l: crate::lang::Lang) -> &'static str {
        let p = l.strings().parts;
        match self {
            Call::Run => p.vitals_call_run,
            Call::Watch => p.vitals_call_watch,
            Call::Compact => p.vitals_call_compact,
            Call::HandOff => p.vitals_call_hand_off,
            Call::Stop => p.vitals_call_stop,
            Call::Unknown => p.vitals_call_unknown,
        }
    }

    /// Does this agent want a decision from a human?
    ///
    /// Only STOP and HAND OFF. COMPACT is a thing to do, not a thing to decide,
    /// and a wall that flags every healthy agent teaches you to read past the
    /// flags — which is the failure the whole surface exists to avoid.
    pub fn needs_you(self) -> bool {
        matches!(self, Call::Stop | Call::HandOff)
    }
}

// ─── the result ────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Vitals {
    pub window: Bar,
    pub fatigue: Bar,
    pub relevance: Bar,
    pub call: Call,
    /// One line of evidence for the call, for the tooltip and the CLI.
    pub why: String,
    pub model: Option<String>,
    /// The model's own id as the transcript names it (`claude-opus-5-5`,
    /// `gpt-6.1-sol`): what a read-only copy is started on, so it reads the
    /// worker's cache rather than writing a new one. [`Self::model`] is the
    /// short label drawn on the card.
    pub model_id: Option<String>,
    /// `HIGH`, `MAX` — verbatim from the transcript, never invented.
    pub effort: Option<String>,
    /// The current context, or `None` when nothing measured it. See
    /// [`WindowStat::tokens`].
    pub tokens: Option<u64>,
    /// Earliest real transcript timestamp, in Unix milliseconds.
    pub started_ms: Option<i64>,
    pub limit: u64,
    pub turns_left: Option<u64>,
    pub ballast: Option<u64>,
    /// Size and mtime of the transcript this was computed from — the cache key.
    pub stamp: (u64, u64),
    /// When the prompt cache goes cold, and what waking it writes again.
    pub cache: crate::cacheclock::Reading,
}

impl Vitals {
    /// The model and effort as one label, `OPUS 5.5 MAX`: what leads an agent
    /// pane's header. `None` when the transcript has not named the model; an
    /// effort it never named is left off rather than guessed.
    pub fn model_and_effort(&self) -> Option<String> {
        model_and_effort(self.model.as_deref(), self.effort.as_deref())
    }

    /// The single persistent label: `OPUS · MAX`.
    ///
    /// Replaces the old MODEL/EFFORT pair, which never once showed a model —
    /// `parse_model` read a `--model` flag nobody passes, fell through to the
    /// program name, and printed `MODEL CLAUDE` on every card in the fleet.
    pub fn chip(&self) -> Option<String> {
        let m = self.model.as_deref()?;
        Some(match self.effort.as_deref() {
            Some(e) if !e.is_empty() => format!("{m} \u{b7} {e}"),
            _ => m.to_string(),
        })
    }

    pub fn bars(&self) -> [&Bar; 3] {
        [&self.window, &self.fatigue, &self.relevance]
    }
}

/// See [`Vitals::model_and_effort`].
fn model_and_effort(model: Option<&str>, effort: Option<&str>) -> Option<String> {
    let model = model?;
    Some(match effort.map(str::trim).filter(|e| !e.is_empty()) {
        Some(effort) => format!("{model} {}", effort.to_uppercase()),
        None => model.to_string(),
    })
}

pub fn model_name(raw: &str) -> Option<String> {
    crate::model_catalog::compact_label(raw)
}

// ─── the turn model ────────────────────────────────────────────────────────

struct Turn {
    ts: i64,
    ctx: u64,
    created: u64,
    out: u64,
    /// The cache lifetime this call wrote under, for the cache clock.
    life: Option<crate::cacheclock::Life>,
}

struct CallRec {
    paths: Vec<String>,
    key: String,
    turn_index: usize,
    /// The assistant record's own timestamp. Distinct from its turn's: an
    /// assistant message carrying no `usage` block pushes no turn, so
    /// `turn_index` points at the PREVIOUS one, and using that to find the
    /// working set moved the focus boundary and shifted RELEVANCE by six points.
    ts: i64,
    /// Set once the matching tool_result lands.
    result: Option<usize>,
}

struct ResultRec {
    error: bool,
    chars: usize,
    tokens: u64,
}

struct Compaction {
    /// How full the window was when Claude Code compacted by itself. `None` for
    /// one a person asked for, and for a record that does not say.
    at: Option<u64>,
    /// The context left after it. `None` when the record carries no
    /// `compactMetadata`, which is not a compaction down to nothing.
    post: Option<u64>,
    /// `cumulativeDroppedTokens`: the session's RUNNING total of tokens
    /// compacted away, as of this compaction — not this compaction's share.
    /// `None` when the record does not say.
    dropped: Option<u64>,
    call_index: usize,
}

#[derive(Default)]
struct Transcript {
    turns: Vec<Turn>,
    calls: Vec<CallRec>,
    results: Vec<ResultRec>,
    compactions: Vec<Compaction>,
    prompt_ts: Vec<i64>,
    cost_models: Vec<String>,
    model: Option<String>,
    effort: Option<String>,
    started: Option<i64>,
    ended: Option<i64>,
}

/// Unix **milliseconds**. Seconds would be the obvious choice and it is wrong:
/// turns land under a second apart, and at second resolution their gap rounds to
/// zero, drops out of the latency sample, and shifts FATIGUE by a point or three
/// against the reference implementation. Caught by the oracle diff, not by any
/// unit test — both implementations were self-consistent.
fn parse_ts(v: Option<&str>) -> Option<i64> {
    // `2026-09-02T18:45:11.840Z` — fixed width, so field slicing beats a parser
    // dependency the crate does not have.
    let s = v?;
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let num = |a: usize, z: usize| -> Option<i64> { s.get(a..z)?.parse::<i64>().ok() };
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    // Days since the epoch, civil-calendar (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let millis = s
        .get(20..23)
        .filter(|f| f.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|f| f.parse::<i64>().ok())
        .unwrap_or(0);
    Some((days * 86_400 + h * 3_600 + mi * 60 + sec) * 1000 + millis)
}

/// Is this bare token a file rather than, say, a dotted module name? Without the
/// extension list `python3 -m http.server` contributes `http.server` as a path,
/// and one junk entry in the focus set scores unrelated work as on-topic.
fn looks_like_path(s: &str) -> bool {
    if s.contains('/') {
        return true;
    }
    let Some(dot) = s.rfind('.') else {
        return false;
    };
    if dot == 0 || dot + 1 >= s.len() {
        return false;
    }
    const EXTS: &[&str] = &[
        "rs", "ts", "tsx", "js", "mjs", "cjs", "jsx", "py", "rb", "go", "java", "c", "h", "cpp",
        "hpp", "sh", "bash", "zsh", "fish", "md", "mdx", "txt", "json", "jsonl", "toml", "yaml",
        "yml", "html", "css", "scss", "lock", "sql", "xml", "svg", "png", "webp", "conf", "ini",
        "service", "socket", "qml", "lua", "vim", "el", "nix",
    ];
    let ext = s[dot + 1..].to_ascii_lowercase();
    EXTS.contains(&ext.as_str())
}

fn normalise(raw: &str) -> Option<String> {
    let s = raw
        .trim()
        .trim_end_matches([')', ']', '}', ',', '.', ':', ';', '\'', '"', '`']);
    if s.is_empty() || s == "." || s == ".." {
        return None;
    }
    // `~/Work/x.rs` and `/home/parker/Work/x.rs` are ONE file, and a path's
    // identity is what supersession and the focus set are keyed on. Leaving the
    // tilde unexpanded split one file into two, and ~4.4k tokens that should
    // have read as superseded copies scored as live context instead.
    if let Some(rest) = s.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        return Some(format!("{home}/{rest}"));
    }
    let s = s.strip_prefix("./").unwrap_or(s);
    Some(s.to_string())
}

fn add_path(out: &mut Vec<String>, raw: &str) {
    if let Some(s) = normalise(raw) {
        if looks_like_path(&s) && !out.contains(&s) {
            out.push(s);
        }
    }
}

/// Paths out of a shell command as well as off a `file_path` argument. Half the
/// calls in a lean-ctx session are a command with the path buried in an
/// argument, so a `file_path` lookup alone sees nothing and scores the whole
/// session as unfocused.
///
/// A faithful port of the reference implementation's regex, and the details
/// matter: a run of path characters counts only where it FOLLOWS a delimiter or
/// starts the string. Splitting on a looser set instead lifted `bar/baz.rs` out
/// of `foo:bar/baz.rs` — a path the reference never sees — and every extra path
/// shifts supersession and the focus set with it.
fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@' | '+' | '-' | '/' | '~')
}

/// Cut a run of path characters down to the shape a path can actually have:
/// one optional root prefix, then non-empty segments joined by single slashes.
///
/// Two things fall out of this, both of which showed up as real disagreements.
/// A trailing slash is never part of the name — `app/src/` and `app/src` are one
/// directory, and treating them as two split a focus entry in half. And a path
/// cannot cross an empty segment, so the jq expression `.conclusion//.state`
/// yields `.conclusion` (no slash, no known extension → not a path at all)
/// rather than being swallowed whole as one.
fn path_shaped(tok: &str) -> String {
    let (prefix, rest) = if let Some(r) = tok.strip_prefix("~/") {
        ("~/", r)
    } else if let Some(r) = tok.strip_prefix("../") {
        ("../", r)
    } else if let Some(r) = tok.strip_prefix("./") {
        ("./", r)
    } else if let Some(r) = tok.strip_prefix('/') {
        ("/", r)
    } else {
        ("", tok)
    };
    let mut segs = Vec::new();
    for s in rest.split('/') {
        if s.is_empty() {
            break;
        }
        segs.push(s);
    }
    if segs.is_empty() {
        return String::new(); // a bare `/` names nothing
    }
    format!("{prefix}{}", segs.join("/"))
}

fn scan_paths(prose: &str, out: &mut Vec<String>) {
    let chars: Vec<char> = prose.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !is_path_char(chars[i]) {
            i += 1;
            continue;
        }
        let opens = i == 0
            || matches!(
                chars[i - 1],
                ' ' | '\t' | '\n' | '\r' | '"' | '\'' | '`' | '=' | '(' | ','
            );
        let start = i;
        while i < chars.len() && is_path_char(chars[i]) {
            i += 1;
        }
        if opens {
            let tok: String = chars[start..i].iter().collect();
            let shaped = path_shaped(&tok);
            if !shaped.is_empty() {
                add_path(out, &shaped);
            }
        }
    }
}

/// Two different things are wanted from a call. `paths` is what it TOUCHED, and
/// only a later call on the same path supersedes an earlier one. `key` is what
/// it WAS, so churn can tell `git status` run eight times from eight different
/// commands. Keying both on the tool name made every shell call in a session
/// supersede every other one and scored a healthy transcript at 8% relevant.
fn targets_of(name: &str, input: &Value) -> (Vec<String>, String) {
    let mut paths = Vec::new();
    for k in ["file_path", "path", "notebook_path", "filePath"] {
        if let Some(s) = input.get(k).and_then(Value::as_str) {
            add_path(&mut paths, s);
        }
    }
    if let Some(arr) = input.get("paths").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str() {
                add_path(&mut paths, s);
            }
        }
    }
    // Paths are scanned across every prose field a tool might carry.
    let mut prose = String::new();
    for k in ["command", "pattern", "query", "task", "description"] {
        if let Some(s) = input.get(k).and_then(Value::as_str) {
            prose.push(' ');
            prose.push_str(s);
        }
    }
    scan_paths(&prose, &mut paths);

    let key = if paths.is_empty() {
        // A call naming no path is identified by what it did — the command
        // itself, collapsed, so repetition is visible and variety is not.
        //
        // The signature reads the FIRST field present, and `description` is not
        // among them. Concatenating all five instead moved churn by a point and
        // relevance by six: a Bash call carries both `command` and
        // `description`, so the joined key changed whenever the description did,
        // splitting repeats of one command into separate keys.
        let sig = ["command", "pattern", "query", "task"]
            .iter()
            .find_map(|k| input.get(*k).and_then(Value::as_str))
            .unwrap_or("");
        let collapsed: String = sig.split_whitespace().collect::<Vec<_>>().join(" ");
        format!(
            "{name}::{}",
            collapsed.chars().take(120).collect::<String>()
        )
    } else {
        let mut sorted = paths.clone();
        sorted.sort();
        sorted.join("|")
    };
    (paths, key)
}

fn parent_dir(p: &str) -> Option<&str> {
    let d = p.rfind('/')?;
    let parent = &p[..d];
    (!parent.is_empty()).then_some(parent)
}

fn parse_transcript(body: &str) -> Transcript {
    let mut t = Transcript::default();
    let mut by_id: HashMap<String, usize> = HashMap::new();

    for line in body.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            // A transcript appended to while we read it hands us a torn line.
            // Skipping costs one turn of freshness; failing costs the reading.
            continue;
        };
        let ts = parse_ts(v.get("timestamp").and_then(Value::as_str));
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");

        // A `<synthetic>` assistant record is not the session doing anything.
        // Claude Code writes them for interrupts, API failures and session
        // bridging, and the bridge one is stamped when the BRIDGE happened —
        // which can be days after the last real turn. Counting its timestamp
        // put a session whose work ended on the 6th at 307.9 hours old and
        // pegged FATIGUE's age component at its maximum. It contributes no
        // time, the same way it contributes no turn below.
        let synthetic = kind == "assistant"
            && v.get("message")
                .and_then(|m| m.get("model"))
                .and_then(Value::as_str)
                == Some("<synthetic>");

        if let Some(n) = ts {
            if !synthetic {
                t.started = Some(t.started.map_or(n, |s: i64| s.min(n)));
                t.ended = Some(t.ended.map_or(n, |e: i64| e.max(n)));
            }
        }

        if kind == "cost-state" {
            if let Some(m) = v.get("modelUsage").and_then(Value::as_object) {
                t.cost_models = m.keys().cloned().collect();
            }
            continue;
        }

        if kind == "system" && v.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
        {
            let m = v.get("compactMetadata");
            let auto = m.and_then(|m| m.get("trigger")).and_then(Value::as_str) == Some("auto");
            t.compactions.push(Compaction {
                at: m
                    .filter(|_| auto)
                    .and_then(|m| m.get("preTokens"))
                    .and_then(Value::as_u64),
                post: m.and_then(|m| m.get("postTokens")).and_then(Value::as_u64),
                dropped: m
                    .and_then(|m| m.get("cumulativeDroppedTokens"))
                    .and_then(Value::as_u64),
                call_index: t.calls.len(),
            });
            continue;
        }

        if kind == "assistant" {
            let Some(msg) = v.get("message") else {
                continue;
            };
            if let Some(m) = msg.get("model").and_then(Value::as_str) {
                if m != "<synthetic>" {
                    t.model = Some(m.to_string());
                }
            }
            // Effort rides the RECORD, not the message — and it is the only
            // honest source: `hud::extract_effort` scrapes the status line and
            // knows only high/medium/low, so it cannot emit `max` at all.
            if let Some(e) = v.get("effort").and_then(Value::as_str) {
                if !e.is_empty() {
                    t.effort = Some(e.to_string());
                }
            }
            if let Some(u) = msg.get("usage") {
                let g = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                let ctx = g("input_tokens")
                    + g("cache_creation_input_tokens")
                    + g("cache_read_input_tokens");
                // A turn that re-sent nothing did not happen. Every real model
                // call re-sends the whole conversation, so a context of zero is
                // not a small prompt — it is a record with no measurement in
                // it, and `<synthetic>` is the only thing that writes one.
                //
                // Counted as a turn it is the newest one, so WINDOW reads it as
                // the current context: a session holding 165,815 tokens
                // reported 0% full and `~2144 turns of headroom`.
                //
                // 59 of 705 live transcripts carry one; 7 carry it last. The
                // other 52 hold it mid-transcript, where the damage is small
                // and worth stating precisely rather than dramatically: the
                // drop to zero is filtered out as a compaction and the jump
                // back is a single outlier, which is exactly what a median
                // absorbs. Replayed over those 52, three changed their growth
                // figure and two their headroom, all by under 15%, and all in
                // the optimistic direction.
                //
                // It bites when the tail is SHORT. The median only protects a
                // full twelve-turn tail; beside two real deltas it moves to
                // half the jump, which is the case the test pins.
                if ctx > 0 {
                    t.turns.push(Turn {
                        ts: ts.unwrap_or(0),
                        ctx,
                        created: g("cache_creation_input_tokens"),
                        out: g("output_tokens"),
                        life: crate::cacheclock::life_of(u),
                    });
                }
            }
            let turn_index = t.turns.len().saturating_sub(1);
            if let Some(content) = msg.get("content").and_then(Value::as_array) {
                for c in content {
                    if c.get("type").and_then(Value::as_str) != Some("tool_use") {
                        continue;
                    }
                    let name = c.get("name").and_then(Value::as_str).unwrap_or("");
                    let empty = Value::Null;
                    let (paths, key) = targets_of(name, c.get("input").unwrap_or(&empty));
                    if let Some(id) = c.get("id").and_then(Value::as_str) {
                        by_id.insert(id.to_string(), t.calls.len());
                    }
                    t.calls.push(CallRec {
                        paths,
                        key,
                        turn_index,
                        ts: ts.unwrap_or(0),
                        result: None,
                    });
                }
            }
            continue;
        }

        if kind == "user" {
            let Some(msg) = v.get("message") else {
                continue;
            };
            let is_summary = v.get("isCompactSummary").and_then(Value::as_bool) == Some(true);
            match msg.get("content") {
                Some(Value::String(_)) => {
                    if !is_summary {
                        if let Some(n) = ts {
                            t.prompt_ts.push(n);
                        }
                    }
                }
                Some(Value::Array(items)) => {
                    let tool_results: Vec<&Value> = items
                        .iter()
                        .filter(|c| c.get("type").and_then(Value::as_str) == Some("tool_result"))
                        .collect();
                    if tool_results.is_empty() {
                        let has_text = items
                            .iter()
                            .any(|c| c.get("type").and_then(Value::as_str) == Some("text"));
                        if has_text && !is_summary {
                            if let Some(n) = ts {
                                t.prompt_ts.push(n);
                            }
                        }
                        continue;
                    }
                    for tr in tool_results {
                        let body = match tr.get("content") {
                            Some(Value::String(s)) => s.len(),
                            Some(other) => other.to_string().len(),
                            None => 0,
                        };
                        let idx = t.results.len();
                        t.results.push(ResultRec {
                            error: tr.get("is_error").and_then(Value::as_bool) == Some(true),
                            chars: body,
                            tokens: 0,
                        });
                        if let Some(ci) = tr
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .and_then(|id| by_id.get(id))
                            .copied()
                        {
                            t.calls[ci].result = Some(idx);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    t
}

// ─── what each result cost ─────────────────────────────────────────────────
//
// Two traps, both of which produced numbers that could not be true and printed
// anyway.
//
// A turn can issue several tool calls at once and they share one cache write, so
// charging each the whole turn's creation counts it many times. The budget is
// split across the turn's results in proportion to their size.
//
// Worse, and not fixed by splitting: `cache_creation` covers everything new
// since the last write, and a tool result is not the only thing arriving between
// turns — a pasted message, hook output, injected reminders and a re-sent system
// block all land in the same number. Measured on a real session, eleven errored
// results totalling 3,800 characters were charged 197,400 tokens. The exact
// figure was exactly right about the turn and wildly wrong about the result.
//
// So the estimate leads and the measurement corroborates, used only where the two
// agree to within a factor of a couple.

const CHARS_PER_TOKEN: f64 = 4.0;

fn attribute_tokens(t: &mut Transcript) {
    let mut by_turn: HashMap<usize, Vec<usize>> = HashMap::new();
    for (ci, c) in t.calls.iter().enumerate() {
        if c.result.is_some() {
            by_turn.entry(c.turn_index).or_default().push(ci);
        }
    }

    for (ti, group) in by_turn {
        let chars: usize = group
            .iter()
            .map(|&ci| t.results[t.calls[ci].result.unwrap()].chars)
            .sum();
        let chars = chars.max(1);
        let estimate = chars as f64 / CHARS_PER_TOKEN;

        let mut budget = None;
        if let (Some(cur), Some(next)) = (t.turns.get(ti), t.turns.get(ti + 1)) {
            if next.created > 0 {
                let exact = next.created as f64 - cur.out as f64;
                // The corroboration band. Below it the cache did not capture
                // these results; above it the turn carried something else too.
                if exact > estimate * 0.4 && exact < estimate * 2.5 {
                    budget = Some(exact);
                }
            }
        }

        for &ci in &group {
            let ri = t.calls[ci].result.unwrap();
            let share = t.results[ri].chars as f64 / chars as f64;
            t.results[ri].tokens = match budget {
                Some(b) => (b * share).round().max(1.0) as u64,
                None => (t.results[ri].chars as f64 / CHARS_PER_TOKEN)
                    .ceil()
                    .max(1.0) as u64,
            };
        }
    }

    for r in t.results.iter_mut() {
        if r.tokens == 0 {
            r.tokens = (r.chars as f64 / CHARS_PER_TOKEN).ceil().max(1.0) as u64;
        }
    }
}

// ─── the three measures ────────────────────────────────────────────────────

fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = v.len() / 2;
    if v.len() % 2 == 1 {
        v[mid]
    } else {
        (v[mid - 1] + v[mid]) / 2.0
    }
}

struct WindowStat {
    /// The current context, or `None` when no turn in this transcript carried a
    /// usable measurement.
    ///
    /// Not `u64` with a zero default. Zero is a reading — it says the window is
    /// empty and there are tens of thousands of turns of headroom — and
    /// "nobody has measured this" is a different fact that the wall has to be
    /// able to draw. The whole of this module's absence handling hangs off this
    /// one field staying an `Option` all the way to the renderer.
    tokens: Option<u64>,
    limit: u64,
    fill: Option<f64>,
    growth: u64,
    turns_left: Option<u64>,
}

fn window_stat(t: &Transcript) -> WindowStat {
    let peak = t.turns.iter().map(|x| x.ctx).max().unwrap_or(0);
    let limit = context_limit(&t.cost_models, t.model.as_deref(), peak);
    let tokens = t.turns.last().map(|x| x.ctx);

    // Growth over the recent tail only. An early-session average is meaningless:
    // the first turns load a system prompt and a working set, which never
    // happens again. A negative delta is a compaction, not growth.
    let tail: Vec<&Turn> = t.turns.iter().rev().take(12).collect();
    let mut deltas: Vec<f64> = tail
        .windows(2)
        .filter_map(|w| {
            let d = w[0].ctx as i64 - w[1].ctx as i64;
            (d > 0).then_some(d as f64)
        })
        .collect();
    let growth = median(&mut deltas).round() as u64;

    // Headroom needs both halves: a rate AND a place to start from. Without a
    // current reading there is no answer, and the old arithmetic happily
    // divided the whole ceiling by the rate and promised 2,144 turns.
    // A session that has compacted by itself has shown where it does that, and
    // it is often far short of the limit: 435 of Opus 5.5's were half of them
    // under 370k of the 1M.
    let ceiling = t
        .compactions
        .iter()
        .rev()
        .find_map(|c| c.at)
        .unwrap_or((limit as f64 * AUTOCOMPACT_FLOOR) as u64);
    let turns_left = match (tokens, growth > 0) {
        (Some(tk), true) => Some(ceiling.saturating_sub(tk) / growth),
        _ => None,
    };

    WindowStat {
        tokens,
        limit,
        fill: tokens.and_then(|tk| (limit > 0).then(|| tk as f64 / limit as f64)),
        growth,
        turns_left,
    }
}

struct FatigueStat {
    score: f64,
    reason: String,
    /// scars, errors, churn, latency, retread, age — carried so the oracle diff
    /// can compare components rather than a single blended number.
    parts: [f64; 6],
}

/// Deliberately NOT a restatement of context size — the wall already has that
/// bar, and two bars that move together are one bar. Fatigue is the damage a long
/// session accumulates that a fresh one would not have.
fn fatigue_stat(t: &Transcript, limit: u64) -> FatigueStat {
    // Scars. A compaction trades detail for room, and the agent afterwards works
    // from its own summary. Two is a different animal from none.
    //
    // What was dropped is the NEWEST running total, never their sum: the field
    // is cumulative, and summing four of them once read 3.2M for a session
    // that had dropped 1.27M. A compaction whose record says nothing still
    // counts as a scar and adds nothing for its drop, so with no count at all
    // the bar is a lower bound and the reason below does not print a number.
    let dropped: Option<u64> = t.compactions.iter().filter_map(|c| c.dropped).max();
    let dropped_share = dropped.map_or(0.0, |d| d as f64 / limit.max(1) as f64);
    let scars = (t.compactions.len() as f64 * 0.34 + dropped_share * 0.25).clamp(0.0, 1.0);

    // Errors, as a TREND. The level is a property of the task — exploratory shell
    // work errors more than file editing, and neither is fatigue. Two errors that
    // both landed late is also not a trend, however dramatic the ratio: a session
    // with 2 errors in 81 calls read 100 for "errors climbing".
    let errs: Vec<f64> = t
        .results
        .iter()
        .map(|r| if r.error { 1.0 } else { 0.0 })
        .collect();
    let err_count = errs.iter().filter(|e| **e > 0.0).count();
    let cut = (errs.len() as f64 * 0.6) as usize;
    let mean = |s: &[f64]| {
        if s.is_empty() {
            0.0
        } else {
            s.iter().sum::<f64>() / s.len() as f64
        }
    };
    let errors = if errs.len() < 20 || err_count < 4 {
        0.0
    } else {
        (mean(&errs[cut..]) / mean(&errs[..cut]).max(0.03) - 1.0).clamp(0.0, 1.0)
    };
    let error_rate = mean(&errs);

    // Churn. The third time, not the second — doing a thing twice is how
    // iteration looks, and counting that pinned every working session at 100.
    let half = t.calls.len() / 2;
    let mut seen_keys: HashMap<&str, u32> = HashMap::new();
    let mut repeats = 0u32;
    for c in &t.calls[half..] {
        let n = seen_keys.entry(c.key.as_str()).or_insert(0);
        *n += 1;
        if *n > 2 {
            repeats += 1;
        }
    }
    let churn = if t.calls.len() > half {
        ((repeats as f64 / (t.calls.len() - half) as f64) * 1.2).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // Latency drift. Not raw duration — a long turn may be a big job. Time per
    // 1k output tokens, recent against early. Halved so the bar reads full at
    // three times slower: twice as long per token is a session that moved from
    // reading files to running builds, which is a change of work.
    let pairs: Vec<f64> = t
        .turns
        .windows(2)
        .filter_map(|w| {
            let dt = w[1].ts - w[0].ts;
            (dt > 0 && dt < 900_000 && w[1].out > 40)
                .then(|| (dt as f64 / w[1].out as f64) * 1000.0)
        })
        .collect();
    let latency = if pairs.len() < 12 {
        0.0
    } else {
        let c = (pairs.len() as f64 * 0.6) as usize;
        let early = median(&mut pairs[..c].to_vec());
        let recent = median(&mut pairs[c..].to_vec());
        if early <= 0.0 {
            0.0
        } else {
            ((recent / early - 1.0) / 2.0).clamp(0.0, 1.0)
        }
    };

    // Retread. Only a SUBSTANTIAL re-fetch counts: re-reading a file you are
    // editing is how editing works, and with lean-ctx a repeat read costs a diff.
    const RETREAD_FLOOR: u64 = 2000;
    let mut seen_paths: HashSet<&str> = HashSet::new();
    let (mut retread_tokens, mut total_tokens) = (0u64, 0u64);
    for (i, c) in t.calls.iter().enumerate() {
        if let Some(ri) = c.result {
            if i >= half {
                let tk = t.results[ri].tokens;
                total_tokens += tk;
                if tk > RETREAD_FLOOR
                    && !c.paths.is_empty()
                    && c.paths.iter().all(|p| seen_paths.contains(p.as_str()))
                {
                    retread_tokens += tk;
                }
            }
        }
        for p in &c.paths {
            seen_paths.insert(p.as_str());
        }
    }
    let retread = if total_tokens > 0 {
        ((retread_tokens as f64 / total_tokens as f64) * 1.5).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // Age. Weakest, and last for that reason — a clean six-hour session is not
    // tired. It is here because wall-clock does eventually count.
    let hours = match (t.started, t.ended) {
        (Some(a), Some(b)) if b > a => (b - a) as f64 / 3_600_000.0,
        _ => 0.0,
    };
    let age = (hours / 8.0).clamp(0.0, 1.0);

    let parts = [
        ("scars", scars, 0.28),
        ("errors", errors, 0.18),
        ("churn", churn, 0.18),
        ("latency", latency, 0.14),
        ("retread", retread, 0.12),
        ("age", age, 0.10),
    ];
    let score: f64 = parts.iter().map(|(_, v, w)| v * w).sum();

    let top = parts
        .iter()
        .max_by(|a, b| {
            (a.1 * a.2)
                .partial_cmp(&(b.1 * b.2))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(n, _, _)| *n)
        .unwrap_or("age");
    let reason = match top {
        "scars" => {
            let n = t.compactions.len();
            let what = format!("{n} compaction{}", if n == 1 { "" } else { "s" });
            match dropped {
                Some(d) => format!("{what}, {} dropped", fmt_tokens(d)),
                None => what,
            }
        }
        "errors" => format!(
            "tool errors climbing ({}% of calls)",
            (error_rate * 100.0).round()
        ),
        "churn" => "repeating calls it has already made".into(),
        "latency" => "turns slowing per token produced".into(),
        "retread" => "re-reading what it already had".into(),
        _ => format!("{hours:.1}h on the clock"),
    };

    FatigueStat {
        score,
        reason,
        parts: [scars, errors, churn, latency, retread, age],
    }
}

struct RelevanceStat {
    /// The share of the resident window still serving the task, or `None` when
    /// there was nothing resident to take a share OF.
    ///
    /// An empty numerator over an empty denominator used to come out as 1.0 —
    /// a full green bar reading 100%, which is the most reassuring thing this
    /// card can say and was being said about a window nobody had looked at.
    score: Option<f64>,
    /// `None` for the same reason: ballast is a share of a window, and both
    /// halves have to be known before it is a number.
    ballast: Option<u64>,
    /// live, stale, superseded, errored, summary, resident-call-count — carried
    /// so an oracle disagreement is localised to a bucket rather than guessed at.
    buckets: [f64; 6],
}

/// What fraction of the loaded context still serves the task in front of the
/// agent — that is, what a fresh agent picking it up would load again. A PROXY,
/// and named as one.
fn relevance_stat(t: &Transcript, win: &WindowStat) -> RelevanceStat {
    // The working set: what has been touched since the human last spoke. A prompt
    // is the cleanest topic boundary a transcript has.
    let last_prompt = t.prompt_ts.last().copied();
    let recent: Vec<&CallRec> = match last_prompt {
        Some(p) => {
            let from = t
                .calls
                .iter()
                .position(|c| c.ts >= p)
                .unwrap_or(t.calls.len());
            let v: Vec<&CallRec> = t.calls[from..].iter().collect();
            if v.len() < 12 {
                t.calls.iter().rev().take(12).rev().collect()
            } else {
                v
            }
        }
        None => t.calls.iter().rev().take(12).rev().collect(),
    };
    let mut focus: HashSet<&str> = HashSet::new();
    for c in &recent {
        for p in &c.paths {
            focus.insert(p.as_str());
            if let Some(d) = parent_dir(p) {
                focus.insert(d);
            }
        }
        if c.paths.is_empty() {
            focus.insert(c.key.as_str());
        }
    }

    // A FILE read again later is superseded by that later copy. This holds for
    // paths and nothing else: two shell commands are not two copies of one thing,
    // and treating them as such condemns most of a healthy session.
    let mut last_read_of: HashMap<&str, usize> = HashMap::new();
    for (i, c) in t.calls.iter().enumerate() {
        for p in &c.paths {
            last_read_of.insert(p.as_str(), i);
        }
    }

    let last_compact = t
        .compactions
        .last()
        .map(|c| c.call_index as isize)
        .unwrap_or(-1);
    // With no compaction there is no summary, and zero is true. A compaction
    // whose record carries no size leaves the summary out of both sides of
    // the share rather than inventing one.
    let summary = t.compactions.last().and_then(|c| c.post).unwrap_or(0);

    // Which results are still resident. A transcript is the whole history; the
    // window is its tail. Summing every result a 621-turn session ever loaded gave
    // 1.6M tokens of "context" inside a 456k window — a denominator over
    // everything that was ever true rather than over what is loaded now.
    // With no window reading there is no tail to walk back over, so the loop
    // below would stop at the first result and score the session on it. That is
    // how one 36-token result came to stand for a 100% relevant window.
    let Some(win_tokens) = win.tokens else {
        return RelevanceStat {
            score: None,
            ballast: None,
            buckets: [0.0; 6],
        };
    };

    let mut resident: Vec<usize> = Vec::new();
    let mut acc = summary;
    for i in (0..t.calls.len()).rev() {
        if (i as isize) < last_compact {
            break; // dropped at the boundary; the summary stands for it
        }
        let Some(ri) = t.calls[i].result else {
            continue;
        };
        resident.push(i);
        acc += t.results[ri].tokens;
        if acc >= win_tokens {
            break;
        }
    }

    const STALE_CREDIT: f64 = 0.35;
    let (mut live, mut stale) = (summary as f64, 0.0f64);
    let (mut sup, mut err) = (0.0f64, 0.0f64);
    let mut total = summary as f64;
    for &i in &resident {
        let c = &t.calls[i];
        let r = &t.results[c.result.unwrap()];
        let tk = r.tokens as f64;
        total += tk;
        let superseded = !c.paths.is_empty()
            && c.paths
                .iter()
                .all(|p| last_read_of.get(p.as_str()) != Some(&i));
        if r.error {
            err += tk;
            continue; // dead weight, counted in the denominator only
        }
        if superseded {
            sup += tk;
            continue;
        }
        let on_topic = c.paths.iter().any(|p| {
            focus.contains(p.as_str()) || parent_dir(p).is_some_and(|d| focus.contains(d))
        }) || (c.paths.is_empty() && focus.contains(c.key.as_str()));
        if on_topic {
            live += tk;
        } else {
            stale += tk;
        }
    }

    // Nothing resident is not "all of it is relevant". It is a window with no
    // tool results in it yet, which is the ordinary state of a session three
    // turns old and says nothing either way about what it is carrying.
    let score = (total > 0.0).then(|| (live + STALE_CREDIT * stale) / total);
    RelevanceStat {
        score: score.map(|s| s.clamp(0.0, 1.0)),
        // Tokens the window carries that a fresh agent on this task would not.
        ballast: score.map(|s| ((1.0 - s.clamp(0.0, 1.0)) * win_tokens as f64).round() as u64),
        buckets: [live, stale, sup, err, summary as f64, resident.len() as f64],
    }
}

// ─── the call ──────────────────────────────────────────────────────────────

fn verdict(win: &WindowStat, fat: &FatigueStat, rel: &RelevanceStat) -> (Call, String) {
    let pc = |x: f64| format!("{}%", (x * 100.0).round());

    // Fatigue first, and before the window is required: it stands on compactions,
    // error rate and churn, all of which survive a transcript with no readable
    // context.
    if fat.score >= 0.70 {
        return (
            Call::Stop,
            format!(
                "{}. A fresh session starts cleaner than this one continues.",
                fat.reason
            ),
        );
    }

    // Every branch below divides by the window. Without one there is no call to
    // make, and the honest answer is to say so — the alternative, which is what
    // this did, is to substitute zero and reach RUN with two thousand turns of
    // imaginary headroom.
    let Some(fill) = win.fill else {
        return (
            Call::Unknown,
            "no turn in this transcript carries a context reading — nothing measured to judge."
                .into(),
        );
    };

    // The relevance-dependent rungs. They are skipped whole when the window
    // holds no tool results yet, rather than run against a stand-in.
    if let (Some(r), Some(ballast)) = (rel.score, rel.ballast) {
        // The whole point of the pair: these two look identical on a token counter
        // and need opposite treatment.
        if fill >= 0.85 && r >= 0.65 {
            return (
                Call::HandOff,
                format!(
                "{} full and {} of it load-bearing — compaction throws away detail still in use.",
                pc(fill),
                pc(r)
            ),
            );
        }
        if fill >= 0.85 {
            return (
                Call::Compact,
                format!(
                    "{} full, {} of it ballast. Compaction is cheap here.",
                    pc(fill),
                    fmt_tokens(ballast)
                ),
            );
        }
        if fill >= 0.60 && r < 0.45 {
            return (
                Call::Compact,
                format!(
                    "only {} still serves the task — {} re-read every turn for nothing.",
                    pc(r),
                    fmt_tokens(ballast)
                ),
            );
        }
        // Ballast in absolute tokens, scaled to the window. A 1M context at 55% reads
        // comfortable and can still carry a quarter-million tokens paid for on every
        // turn; the ratio hides that, the count does not. A flat threshold judged a
        // 1M window by a 200k yardstick and fired on nearly every long session.
        let floor = (120_000f64).max(win.limit as f64 * 0.25) as u64;
        if ballast >= floor {
            return (
                Call::Compact,
                format!(
                    "{} of ballast re-read every turn — {} relevant at {} full.",
                    fmt_tokens(ballast),
                    pc(r),
                    pc(fill)
                ),
            );
        }
    } else if fill >= 0.85 {
        // A full window is worth saying even with nothing to say about what is
        // in it. Which of COMPACT and HAND OFF it wants is exactly the question
        // relevance answers, so this stops at WATCH rather than guessing.
        return (
            Call::Watch,
            format!("{} full, and nothing resident to judge it by.", pc(fill)),
        );
    }

    if win.turns_left.is_some_and(|n| n <= 10) {
        return (
            Call::Watch,
            format!(
                "about {} turns of headroom at {}/turn.",
                win.turns_left.unwrap(),
                fmt_tokens(win.growth)
            ),
        );
    }
    if fill >= 0.60 || fat.score >= 0.45 {
        return (
            Call::Watch,
            format!(
                "{} full, fatigue {}. Nothing wrong yet.",
                pc(fill),
                (fat.score * 100.0).round()
            ),
        );
    }
    let room = win
        .turns_left
        .map(|n| format!("~{n} turns of headroom"))
        .unwrap_or_else(|| "room to spare".into());
    match rel.score {
        Some(r) if r < 0.50 => (
            Call::Run,
            format!(
                "{} full with {room}. Only {} relevant, but there is room to carry it.",
                pc(fill),
                pc(r)
            ),
        ),
        Some(r) => (
            Call::Run,
            format!("{} full, {} relevant, {room}.", pc(fill), pc(r)),
        ),
        // Said plainly rather than dressed as a relevance of 100%.
        None => (
            Call::Run,
            format!(
                "{} full with {room}. Nothing resident to judge relevance on yet.",
                pc(fill)
            ),
        ),
    }
}

/// `1.2M`, `59.0k`, `412`. Re-exported from [`crate::hud`] rather than
/// reimplemented: the card puts these numbers beside Δ and Σ, which hud already
/// formats, and two copies of a formatter drift into two house styles.
use crate::hud::fmt_tokens;

// ─── the entry point ───────────────────────────────────────────────────────

/// Compute from a transcript's text. Split from the file read so the tests can
/// build a transcript with a known answer.
pub fn from_body(body: &str, stamp: (u64, u64)) -> Option<Vitals> {
    let mut t = parse_transcript(body);
    if t.turns.is_empty() {
        return None;
    }
    attribute_tokens(&mut t);

    let win = window_stat(&t);
    let fat = fatigue_stat(&t, win.limit);
    let rel = relevance_stat(&t, &win);
    let (call, why) = verdict(&win, &fat, &rel);

    // An unmeasured bar carries no charge and no tone: colour is a reading, and
    // there is nothing to read. It draws grey and captions itself `—`.
    let pct = |x: f64| format!("{}%", (x * 100.0).round());

    Some(Vitals {
        window: Bar {
            label: "CTX WINDOW",
            fill: win.fill.map(|f| f as f32),
            tone: Tone::Bad,
            // Neutral through the comfortable range: a half-full window is fine,
            // and a bar that reddens at 40% is crying wolf.
            charge: win
                .fill
                .map_or(0.0, |f| smoothstep(WINDOW_CALM, WINDOW_ALARM, f as f32)),
            caption: win.fill.map_or_else(|| UNKNOWN.to_string(), pct),
        },
        fatigue: Bar {
            label: "FATIGUE",
            // Always measured: every part of it counts events that are in the
            // transcript whether or not any turn reported its usage.
            fill: Some(fat.score as f32),
            tone: Tone::Bad,
            // Calm through the band a working session actually lives in, then
            // reddening as STOP comes into view. Fill still tells the truth —
            // a tired agent's bar is longer either way — but the colour is
            // reserved for the reading you would act on.
            charge: smoothstep(FATIGUE_CALM, FATIGUE_ALARM, fat.score as f32),
            caption: format!("{}%", (fat.score * 100.0).round()),
        },
        relevance: Bar {
            label: "RELEVANCE",
            fill: rel.score.map(|s| s as f32),
            // Diverging, not ramping: a window that has gone mostly ballast is
            // the loudest thing this card can say, and as a "high is good" stat
            // it draws SHORT — so without red it read as "nothing here" rather
            // than "act on this".
            tone: rel.score.map_or(Tone::Good, |s| relevance_tone(s as f32).0),
            charge: rel.score.map_or(0.0, |s| relevance_tone(s as f32).1),
            caption: rel.score.map_or_else(|| UNKNOWN.to_string(), pct),
        },
        call,
        why,
        model: t.model.as_deref().and_then(model_name),
        // The cost record names the 1M tier (`claude-opus-5-5[1m]`) where the
        // message does not, and a copy of a 700k context needs that tier.
        model_id: t.model.as_ref().map(|m| {
            t.cost_models
                .iter()
                .find(|k| k.starts_with(m.as_str()) && k.contains("[1m]"))
                .cloned()
                .unwrap_or_else(|| m.clone())
        }),
        effort: t.effort.as_deref().map(|e| e.to_uppercase()),
        tokens: win.tokens,
        started_ms: t.started,
        limit: win.limit,
        turns_left: win.turns_left,
        ballast: rel.ballast,
        stamp,
        cache: cache_reading(&t.turns),
    })
}

/// The cache clock's reading of a transcript's calls. A call with no time on
/// it cannot place the cold moment, so it is left out rather than dated 1970.
fn cache_reading(turns: &[Turn]) -> crate::cacheclock::Reading {
    let calls: Vec<crate::cacheclock::Call> = turns
        .iter()
        .filter_map(|t| {
            Some(crate::cacheclock::Call {
                at_ms: u64::try_from(t.ts).ok().filter(|ms| *ms > 0)?,
                holds: t.ctx,
                wrote: t.created,
                life: t.life,
            })
        })
        .collect();
    crate::cacheclock::Reading::from_calls(&calls)
}

/// Read and measure one transcript. `None` for a file that is missing, empty, or
/// has not yet produced an assistant turn — a live agent with nothing to measure
/// draws no bars rather than three empty ones.
pub fn read(path: &Path) -> Option<Vitals> {
    let md = std::fs::metadata(path).ok()?;
    let stamp = (
        md.len(),
        md.modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
    // The agent may be half way through writing a letter.
    let body = String::from_utf8_lossy(&std::fs::read(path).ok()?).into_owned();
    from_body(&body, stamp).or_else(|| from_codex(&body, stamp))
}

/// What a Codex rollout says about its size: the input of its last model call
/// (cached input included, because a copy reads it all the same), the context
/// window Codex reported beside it, and the model and effort of its last turn.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CodexWindow {
    pub tokens: u64,
    pub window: u64,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub started_ms: Option<i64>,
}

/// Read a Codex rollout's last `token_count` and `turn_context`. `None` until
/// Codex has reported both a size and a window: a rollout with no model call
/// yet has no size, which is not a size of zero.
pub(crate) fn codex_window(body: &str) -> Option<CodexWindow> {
    let mut last: Option<(u64, u64)> = None;
    let (mut model, mut effort) = (None, None);
    let mut started_ms = None;
    for line in body.lines() {
        if !line.contains("\"token_count\"")
            && !line.contains("\"turn_context\"")
            && !line.contains("\"timestamp\"")
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(ts) = parse_ts(v.get("timestamp").and_then(Value::as_str)) {
            started_ms = Some(started_ms.map_or(ts, |old: i64| old.min(ts)));
        }
        let Some(payload) = v.get("payload") else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("turn_context") => {
                model = payload
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                effort = payload
                    .get("effort")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            Some("event_msg")
                if payload.get("type").and_then(Value::as_str) == Some("token_count") =>
            {
                let info = payload.get("info");
                let tokens = info
                    .and_then(|i| i.pointer("/last_token_usage/input_tokens"))
                    .and_then(Value::as_u64);
                let window = info
                    .and_then(|i| i.get("model_context_window"))
                    .and_then(Value::as_u64);
                if let Some(pair) = tokens.zip(window) {
                    last = Some(pair);
                }
            }
            _ => {}
        }
    }
    let (tokens, window) = last?;
    Some(CodexWindow {
        tokens,
        window,
        model,
        effort,
        started_ms,
    })
}

/// A Codex pane's reading: its context and model, and nothing else. Fatigue
/// and relevance are read from Claude's transcript shape only, so for Codex
/// they are drawn unmeasured and the call is NO READING — never a guess that
/// the agent is fine.
fn from_codex(body: &str, stamp: (u64, u64)) -> Option<Vitals> {
    let c = codex_window(body)?;
    let fill = (c.window > 0).then(|| (c.tokens as f64 / c.window as f64).min(1.0));
    let unmeasured = |label: &'static str, tone: Tone| Bar {
        label,
        fill: None,
        tone,
        charge: 0.0,
        caption: UNKNOWN.to_string(),
    };
    Some(Vitals {
        window: Bar {
            label: "CTX WINDOW",
            fill: fill.map(|f| f as f32),
            tone: Tone::Bad,
            charge: fill.map_or(0.0, |f| smoothstep(WINDOW_CALM, WINDOW_ALARM, f as f32)),
            caption: fill.map_or_else(
                || UNKNOWN.to_string(),
                |f| format!("{}%", (f * 100.0).round()),
            ),
        },
        fatigue: unmeasured("FATIGUE", Tone::Bad),
        relevance: unmeasured("RELEVANCE", Tone::Good),
        call: Call::Unknown,
        why: "Codex: the context of its last model call; fatigue and relevance are read \
              from Claude transcripts only"
            .to_string(),
        model: c
            .model
            .as_deref()
            .and_then(model_name)
            .or_else(|| c.model.clone()),
        model_id: c.model,
        effort: c.effort.map(|e| e.to_uppercase()),
        tokens: Some(c.tokens),
        started_ms: c.started_ms,
        limit: c.window,
        turns_left: None,
        ballast: None,
        stamp,
        // Codex runs on another provider's cache, which this clock does not
        // read: unmeasured, never warm.
        cache: crate::cacheclock::Reading::default(),
    })
}

// ─── binding a pane to its OWN transcript ──────────────────────────────────
//
// `session::claude_transcript` answers per pane, and with no `--resume` to go on
// it falls through to `newest_jsonl` — newest by mtime, in that directory. Two
// bare `claude` panes sharing a cwd therefore get the SAME file, which is
// terminal-delight#272: observed twice in one snapshot, once putting a pane
// titled "Agent-playhouse logo terminal pane update" onto the transcript whose
// own `ai-title` reads "Sticky note pin notification".
//
// A wrong tool glyph is cosmetic. A wrong FATIGUE bar is a shutdown decision
// taken on another agent's evidence, so the wall resolves its fleet in one pass
// with each transcript claimable exactly once.
//
// mtime is also the wrong signal even for a single pane. Claude Code writes
// bookkeeping records back into transcripts a conversation has already left, so
// an abandoned session's file can be newer on disk than the live one's — the
// last RECORD is what says where an agent is speaking.

/// Seconds between a process starting and its first record. Measured at 3s and
/// 2s on the two addev agents; 90 is slack, not a guess at the real spread.
const BIRTH_TOLERANCE: i64 = 90;

/// A transcript that some pane might own.
#[derive(Debug, Clone)]
pub struct Cand {
    pub id: String,
    /// First record's timestamp — when the conversation began.
    pub began: Option<i64>,
    /// Last record's timestamp — when it was last spoken into.
    pub spoke: Option<i64>,
}

/// One agent pane, with the candidates from its own project directory.
#[derive(Debug, Clone)]
pub struct FleetPane {
    /// The agent process, not the pane's shell.
    pub pid: u32,
    /// A session id the agent itself named on its command line. The only
    /// source that outranks forensics.
    pub declared: Option<String>,
    pub started_at: Option<i64>,
    /// Indices into the candidate slice.
    pub cands: Vec<usize>,
}

/// How well evidenced a pane→transcript binding is.
///
/// The rung that produced a binding is part of the answer, not an implementation
/// detail: a reader that must never show one agent's work to another (a bench, a
/// tool glyph) has to be able to refuse the weak rung, and it can only refuse
/// what it can see. Ordered weakest-last so `>=` comparisons read the way they
/// sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bond {
    /// The agent named the session itself — a ledger entry it pushed, a
    /// descriptor it holds open, or `--resume <id>` on its own command line.
    /// Not a guess and not a match: a claim.
    Declared,
    /// The process started when the conversation opened, within
    /// [`BIRTH_TOLERANCE`]. A near-identification.
    Birth,
    /// Forced by elimination: the only transcript left in that directory, and
    /// the only pane left that could hold it.
    Sole,
    /// The last conversation spoken into, among those that began after the
    /// process did. Where an agent probably is, never where it provably is —
    /// and the rung that put one pane's deliverable on another pane's bench.
    Guess,
}

impl Bond {
    /// One word for a log line or the `bindings` verb.
    pub fn as_str(self) -> &'static str {
        match self {
            Bond::Declared => "declared",
            Bond::Birth => "birth",
            Bond::Sole => "sole",
            Bond::Guess => "guess",
        }
    }

    /// May a reader act on this binding when being wrong means attributing one
    /// agent's work to another?
    ///
    /// Everything but [`Bond::Guess`]. The three certain rungs each rest on
    /// something the pane itself did — said its id, started with the file, or
    /// was the last one standing.
    pub fn is_certain(self) -> bool {
        self != Bond::Guess
    }
}

/// [`assign_bonded`] with the evidence dropped — what every caller wanted until
/// one of them needed to refuse the weakest rung, and what the collision tests
/// from #272 are still written against.
///
/// Test-only: production code reads the bond, because production code is
/// deciding with it whether to attribute one agent's work to another.
#[cfg(test)]
pub fn assign(panes: &[FleetPane], cands: &[Cand]) -> HashMap<u32, usize> {
    assign_bonded(panes, cands)
        .into_iter()
        .map(|(pid, (ci, _))| (pid, ci))
        .collect()
}

/// [`assign`], keeping the rung each binding came from.
pub fn assign_bonded(panes: &[FleetPane], cands: &[Cand]) -> HashMap<u32, (usize, Bond)> {
    let mut out: HashMap<u32, (usize, Bond)> = HashMap::new();
    let mut claimed: HashSet<usize> = HashSet::new();

    // Declared wins outright. An agent naming its own session is not a guess.
    for p in panes {
        let Some(id) = p.declared.as_deref() else {
            continue;
        };
        if let Some(&ci) = p.cands.iter().find(|&&ci| cands[ci].id == id) {
            // Two panes naming ONE session both get it. Exclusivity is a rule
            // about inference — two panes may not be *guessed* onto one
            // conversation — and enforcing it here would take a transcript away
            // from a pane that said, correctly, that it was in it. Resuming the
            // same id twice really is two agents on one transcript; the host
            // refuses to spawn that, a person can still do it by hand, and the
            // honest answer then is that they are both there.
            claimed.insert(ci);
            out.insert(p.pid, (ci, Bond::Declared));
        }
    }

    // Birth. A bare `claude` opens its conversation as it starts, so the two
    // timestamps agree to within seconds — a near-identification. Assigned
    // globally tightest-first so the best-evidenced pair claims before a looser
    // one can take its transcript.
    //
    // Ranking by recency instead put two addev agents on each OTHER's
    // conversation: the transcript last spoken into was not the one that process
    // opened, and both cards would have drawn a neighbour's context.
    let mut pairs: Vec<(i64, u32, usize)> = Vec::new();
    for p in panes {
        if out.contains_key(&p.pid) {
            continue;
        }
        let Some(start) = p.started_at else { continue };
        for &ci in &p.cands {
            if let Some(began) = cands[ci].began {
                let d = (began - start).abs();
                if d <= BIRTH_TOLERANCE {
                    pairs.push((d, p.pid, ci));
                }
            }
        }
    }
    pairs.sort_by_key(|(d, pid, ci)| (*d, *pid, *ci));
    for (_, pid, ci) in pairs {
        if out.contains_key(&pid) || claimed.contains(&ci) {
            continue;
        }
        claimed.insert(ci);
        out.insert(pid, (ci, Bond::Birth));
    }

    // Elimination. One pane left unbound in a directory, one transcript left
    // free in it: nothing else can own either, so the pairing is forced rather
    // than preferred. This is the rung that keeps a single-agent directory —
    // the overwhelmingly common case — working exactly as it always did, while
    // the rung below it stops being trusted.
    let eligible_for = |p: &FleetPane, claimed: &HashSet<usize>| -> Vec<usize> {
        let free: Vec<usize> = p
            .cands
            .iter()
            .copied()
            .filter(|ci| !claimed.contains(ci) && cands[*ci].spoke.is_some())
            .collect();
        let floor = p.started_at.map(|s| s - BIRTH_TOLERANCE);
        let began_after: Vec<usize> = match floor {
            Some(f) => free
                .iter()
                .copied()
                .filter(|ci| cands[*ci].began.is_none_or(|b| b >= f))
                .collect(),
            None => free.clone(),
        };
        if began_after.is_empty() {
            free
        } else {
            began_after
        }
    };
    loop {
        // One round: every unbound pane's eligible set, and how many panes each
        // transcript is eligible FOR. Built once per round rather than per pair,
        // because a window with forty panes over a directory holding hundreds of
        // transcripts is a real shape and the pairwise form is cubic in it.
        let open: Vec<(u32, Vec<usize>)> = panes
            .iter()
            .filter(|p| !out.contains_key(&p.pid))
            .map(|p| (p.pid, eligible_for(p, &claimed)))
            .collect();
        let mut wanted_by: HashMap<usize, usize> = HashMap::new();
        for (_, elig) in &open {
            for ci in elig {
                *wanted_by.entry(*ci).or_default() += 1;
            }
        }
        // Forced means both ways round: this pane has one candidate left, and
        // that candidate has no other pane that could take it.
        let forced = open.iter().find_map(|(pid, elig)| match elig[..] {
            [only] if wanted_by.get(&only) == Some(&1) => Some((*pid, only)),
            _ => None,
        });
        // Taking one forced pairing can leave another pane with a single
        // candidate, so the round repeats until nothing more is forced.
        let Some((pid, ci)) = forced else { break };
        claimed.insert(ci);
        out.insert(pid, (ci, Bond::Sole));
    }

    // Recency. A /clear mints a new conversation while the process runs on, so
    // an agent's current transcript can begin hours after it started and match
    // no birth. Among what began after the process did, the one last spoken into
    // is where it is now.
    //
    // Everything that reaches here is a preference between several live
    // conversations, which is why it is bonded [`Bond::Guess`] and why a reader
    // that would attribute work to the wrong agent must decline it.
    //
    // By pid rather than in the order the window happened to hand its panes
    // over: when two panes want one transcript, SOMEBODY gets it, and which one
    // must not depend on tab order — a binding that flaps between sweeps is a
    // second bug wearing the first one's clothes.
    let mut rest: Vec<&FleetPane> = panes.iter().collect();
    rest.sort_by_key(|p| p.pid);
    for p in rest {
        if out.contains_key(&p.pid) {
            continue;
        }
        let pool = eligible_for(p, &claimed);
        if let Some(&pick) = pool
            .iter()
            .max_by_key(|ci| cands[**ci].spoke.unwrap_or(i64::MIN))
        {
            claimed.insert(pick);
            out.insert(p.pid, (pick, Bond::Guess));
        }
    }
    out
}

/// Memoised [`edges`] results, keyed by path and invalidated by size+mtime.
///
/// A transcript's first record never changes and its last only changes when the
/// file grows, so this is a pure function of file state — but it costs two
/// 256KB reads per candidate, and the fleet sweep runs `edges` over EVERY
/// transcript in each live pane's project directory. One of those directories
/// holds 47. Uncached that was tens of megabytes of reads on every tick, for
/// answers that were identical every time.
type EdgeCache = std::sync::Mutex<HashMap<std::path::PathBuf, ((u64, u64), Cand)>>;
static EDGE_CACHE: std::sync::OnceLock<EdgeCache> = std::sync::OnceLock::new();

/// Above this the cache is cleared rather than grown. 380 transcripts exist on
/// this machine today; a bound an order of magnitude clear of that keeps a
/// long-lived window from accumulating entries for files it will never see again.
const EDGE_CACHE_MAX: usize = 4096;

fn stamp_of(path: &Path) -> Option<(u64, u64)> {
    let md = std::fs::metadata(path).ok()?;
    Some((
        md.len(),
        md.modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
    ))
}

/// [`edges`], but reading the file only when it has changed since last time.
pub fn edges_cached(path: &Path) -> Cand {
    let Some(stamp) = stamp_of(path) else {
        return edges(path);
    };
    let cell = EDGE_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    // A poisoned lock means another thread panicked mid-update; the cache is
    // only ever an optimisation, so fall through to the real read.
    let Ok(map) = cell.lock() else {
        return edges(path);
    };
    if let Some((seen, cand)) = map.get(path) {
        if *seen == stamp {
            return cand.clone();
        }
    }
    drop(map);
    let cand = edges(path);
    if let Ok(mut map) = cell.lock() {
        if map.len() >= EDGE_CACHE_MAX {
            map.clear();
        }
        map.insert(path.to_path_buf(), (stamp, cand.clone()));
    }
    cand
}

/// First and last record timestamps, read from the two ends of the file rather
/// than by parsing all of it. Line one is routinely a `leafUuid` record with no
/// timestamp at all, so both ends scan for the first line that carries one.
pub fn edges(path: &Path) -> Cand {
    use std::io::{Read, Seek, SeekFrom};
    const EDGE: u64 = 256 * 1024;

    let id = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut cand = Cand {
        id,
        began: None,
        spoke: None,
    };

    let Ok(mut f) = std::fs::File::open(path) else {
        return cand;
    };
    let Ok(md) = f.metadata() else { return cand };
    let len = md.len();

    let mut head = vec![0u8; EDGE.min(len) as usize];
    if f.read_exact(&mut head).is_ok() {
        let s = String::from_utf8_lossy(&head);
        // Seconds here: these are compared against /proc process start times.
        cand.began = s
            .lines()
            .find_map(|l| parse_ts(line_ts(l).as_deref()))
            .map(|ms| ms / 1000);
    }

    let from = len.saturating_sub(EDGE);
    let mut tail = vec![0u8; (len - from) as usize];
    if f.seek(SeekFrom::Start(from)).is_ok() && f.read_exact(&mut tail).is_ok() {
        let s = String::from_utf8_lossy(&tail);
        // Seeking into the middle of a line leaves a fragment that is not JSON;
        // it is skipped like any other unparseable line.
        cand.spoke = s
            .lines()
            .rev()
            .find_map(|l| parse_ts(line_ts(l).as_deref()))
            .map(|ms| ms / 1000);
    }
    cand
}

fn line_ts(line: &str) -> Option<String> {
    let line = line.trim();
    if !line.starts_with('{') {
        return None;
    }
    serde_json::from_str::<Value>(line)
        .ok()?
        .get("timestamp")?
        .as_str()
        .map(str::to_string)
}

/// The agent process behind a pane, given the pane's shell pid.
///
/// **The one the terminal is attached to, before the one that happens to be
/// oldest.** A pane can hold more than one agent at a time: suspend a session
/// with ctrl+Z and start another, or background one that is wedged, and two
/// live `claude` processes sit under one shell. The child walk finds the FIRST,
/// which is the one left behind — so a pane would show the suspended agent's
/// conversation while its owner typed into the new one. Observed on this
/// machine: a pane whose foreground group was the live agent and whose bench,
/// wall and tool glyph all read the stopped one.
///
/// The kernel already knows which is which. `tpgid` on the shell's own stat line
/// is the foreground process group of its terminal — the process a keystroke
/// reaches — and that is the definition of "this pane's agent" every reader
/// wants. The child walk stays as the fallback for a pane whose foreground group
/// is something else entirely (a `git` command, a pager) with an agent still
/// running behind it.
pub fn agent_under(shell_pid: u32) -> Option<u32> {
    fn comm(pid: u32) -> String {
        std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .unwrap_or_default()
            .trim()
            .to_string()
    }
    fn kids(pid: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            return out;
        };
        for t in tasks.flatten() {
            if let Ok(s) = std::fs::read_to_string(t.path().join("children")) {
                out.extend(s.split_whitespace().filter_map(|k| k.parse::<u32>().ok()));
            }
        }
        out
    }
    fn walk(pid: u32, depth: u8) -> Option<u32> {
        if depth > 3 {
            return None;
        }
        let children = kids(pid);
        for k in &children {
            if is_agent(&comm(*k)) {
                return Some(*k);
            }
        }
        children.iter().find_map(|k| walk(*k, depth + 1))
    }
    let fg = crate::session::foreground_pid(shell_pid);
    pick_agent(fg.map(|p| (p, comm(p))), || walk(shell_pid, 0))
}

/// Is this the command name of an agent we resolve conversations for?
fn is_agent(comm: &str) -> bool {
    matches!(comm, "claude" | "codex")
}

/// Pure: the foreground process when it is an agent, otherwise whatever the
/// child walk finds.
///
/// Split out because the rule is the whole point and `/proc` is not testable:
/// "the process this terminal is attached to" beats "the first agent I can find
/// under this shell" whenever the two disagree, and they disagree exactly when a
/// person has left one agent suspended and started another.
pub(crate) fn pick_agent(
    fg: Option<(u32, String)>,
    walk: impl FnOnce() -> Option<u32>,
) -> Option<u32> {
    match fg {
        Some((pid, comm)) if is_agent(&comm) => Some(pid),
        _ => walk(),
    }
}

// ─── the fleet sweep ───────────────────────────────────────────────────────

/// What the wall knows about one agent pane before the sweep runs.
pub struct PaneReq {
    /// The pane's shell pid — the card's identity.
    pub shell_pid: u32,
    /// Mode label — `CLAUDE` / `CODEX`. Codex panes used to be looked for in
    /// the claude project directory, which is a directory they are never in.
    pub mode: String,
    pub cwd: Option<String>,
    /// The pane's resume command, if it carried one — a last resort for a pane
    /// whose agent process has gone.
    pub resume: Option<String>,
    /// The stamp of whatever vitals the wall already holds for this pane.
    pub known: Option<(u64, u64)>,
}

/// What to do with a pane's card after the sweep.
pub enum Update {
    /// The transcript has not changed; keep what is on screen.
    Keep,
    /// No transcript, or nothing measurable in it yet — draw no bars.
    Clear,
    Set(Box<Vitals>),
}

/// Measure every agent pane in one pass. Runs on the background executor: the
/// whole seventeen-agent fleet was measured at 560ms, and only transcripts that
/// have grown are re-read.
///
/// One pass rather than a per-pane lookup because the binding has to be mutually
/// exclusive — see [`assign`] and terminal-delight#272. The binding itself is
/// [`crate::paneident`]'s: the wall used to gather its own candidates and call
/// [`assign`] directly, which left two copies of "which conversation is this
/// pane in" in the tree, and the other copy was the one that went wrong (#564).
///
/// Only a binding the evidence supports draws bars. A card's bars are an
/// attribution — this agent is this tired, this far through its context, this
/// deep into its budget — and the note above [`assign`] is explicit that a wrong
/// FATIGUE reading is a shutdown decision taken on another agent's evidence. A
/// pane bound only by preference between live conversations therefore draws
/// nothing, which is what [`Update::Clear`] already meant.
pub fn sweep(reqs: &[PaneReq], home: &Path) -> Vec<(u32, Update)> {
    let facts: Vec<crate::paneident::PaneFacts> = reqs
        .iter()
        .map(|r| crate::paneident::PaneFacts {
            shell_pid: r.shell_pid,
            mode: r.mode.clone(),
            cwd: r.cwd.clone(),
            resume: r.resume.clone(),
        })
        .collect();
    let bound = crate::paneident::certain(&facts, home);

    reqs.iter()
        .map(|r| {
            let Some(path) = bound.get(&r.shell_pid) else {
                return (r.shell_pid, Update::Clear);
            };
            if !is_stale_stamp(r.known, path) {
                return (r.shell_pid, Update::Keep);
            }
            match read(path) {
                Some(v) => (r.shell_pid, Update::Set(Box::new(v))),
                None => (r.shell_pid, Update::Clear),
            }
        })
        .collect()
}

fn is_stale_stamp(known: Option<(u64, u64)>, path: &Path) -> bool {
    let Some(k) = known else { return true };
    let Ok(md) = std::fs::metadata(path) else {
        return true;
    };
    let now = (
        md.len(),
        md.modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
    now != k
}

// ─── the oracle CLI ────────────────────────────────────────────────────────

/// `terminal-delight agent-vitals <transcript.jsonl>` — the three bars as JSON,
/// in the same shape `scripts/td-agent-vitals.mjs --json` emits, so the two can
/// be diffed on real transcripts. `--parts` adds the fatigue components, which
/// is what a disagreement is actually localised with.
pub fn run_cli(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("usage: terminal-delight agent-vitals <transcript.jsonl>...");
        return 2;
    }
    let parts_wanted = args.iter().any(|a| a == "--parts");
    if args.iter().any(|a| a == "--keys") {
        for a in args.iter().filter(|a| !a.starts_with("--")) {
            let Ok(body) = std::fs::read_to_string(Path::new(a)) else {
                continue;
            };
            for c in parse_transcript(&body).calls {
                println!("{}", c.key);
            }
        }
        return 0;
    }
    let mut rows = Vec::new();
    for a in args {
        if a.starts_with("--") {
            continue;
        }
        let path = Path::new(a);
        if parts_wanted {
            if let Ok(body) = std::fs::read_to_string(path) {
                let mut t = parse_transcript(&body);
                attribute_tokens(&mut t);
                let win = window_stat(&t);
                let f = fatigue_stat(&t, win.limit);
                let r = relevance_stat(&t, &win);
                let names = ["scars", "errors", "churn", "latency", "retread", "age"];
                let mut ps: Vec<String> = names
                    .iter()
                    .zip(f.parts.iter())
                    .map(|(n, v)| format!("\"{n}\":{}", (v * 100.0).round()))
                    .collect();
                for (n, v) in [
                    "live",
                    "stale",
                    "superseded",
                    "errored",
                    "summary",
                    "resident",
                ]
                .iter()
                .zip(r.buckets.iter())
                {
                    ps.push(format!("\"{n}\":{}", v.round()));
                }
                rows.push(format!("{{{}}}", ps.join(",")));
                continue;
            }
        }
        // An unmeasured stat serialises as JSON `null`, never as 0. A consumer
        // that cannot tell an empty window from an unread one inherits this
        // module's old bug across the wire, and the oracle diff that compares
        // these rows against the JS twin would agree with it.
        let num = |x: Option<f64>| x.map_or_else(|| "null".into(), |v| format!("{v:.6}"));
        let int = |x: Option<u64>| x.map_or_else(|| "null".into(), |v| v.to_string());
        match read(path) {
            Some(v) => rows.push(format!(
                r#"{{"session":"{}","window":{},"fatigue":{},"relevance":{},"call":"{}","why":"{}","tokens":{},"limit":{},"turnsLeft":{},"ballast":{},"model":{},"effort":{}}}"#,
                path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
                num(v.window.fill.map(|f| f as f64)),
                num(v.fatigue.fill.map(|f| f as f64)),
                num(v.relevance.fill.map(|f| f as f64)),
                v.call.label(),
                v.why.replace('"', "'"),
                int(v.tokens),
                v.limit,
                int(v.turns_left),
                int(v.ballast),
                v.model.as_deref().map(|m| format!("\"{m}\"")).unwrap_or_else(|| "null".into()),
                v.effort.as_deref().map(|e| format!("\"{e}\"")).unwrap_or_else(|| "null".into()),
            )),
            None => eprintln!("{a}: no assistant turns"),
        }
    }
    println!("[{}]", rows.join(","));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_label_is_model_and_effort_and_never_invents_either() {
        assert_eq!(
            model_and_effort(Some("OPUS 5.5"), Some("max")).as_deref(),
            Some("OPUS 5.5 MAX")
        );
        assert_eq!(
            model_and_effort(Some("SOL 6"), Some(" ")).as_deref(),
            Some("SOL 6")
        );
        assert_eq!(
            model_and_effort(Some("SOL 6"), None).as_deref(),
            Some("SOL 6")
        );
        assert_eq!(model_and_effort(None, Some("high")), None);
    }

    // ── fixtures ───────────────────────────────────────────────────────────

    struct Build {
        rows: Vec<String>,
        clock: i64,
    }

    impl Build {
        fn new() -> Self {
            Build {
                rows: vec![],
                clock: 1_788_000_000,
            }
        }
        fn ts(&mut self) -> String {
            self.clock += 30;
            // 2026-09-02T…Z — only the ordering and spacing matter to the maths.
            let d = self.clock;
            let (h, m, s) = ((d / 3600) % 24, (d / 60) % 60, d % 60);
            format!("2026-09-02T{h:02}:{m:02}:{s:02}.000Z")
        }
        fn assistant(
            &mut self,
            ctx: u64,
            created: u64,
            out: u64,
            calls: &[(&str, &str, &str)],
        ) -> &mut Self {
            let ts = self.ts();
            let content: Vec<String> = calls
                .iter()
                .map(|(id, name, path)| {
                    format!(
                        r#"{{"type":"tool_use","id":"{id}","name":"{name}","input":{{"file_path":"{path}"}}}}"#
                    )
                })
                .collect();
            self.rows.push(format!(
                r#"{{"type":"assistant","timestamp":"{ts}","effort":"max","message":{{"model":"claude-opus-4-6","usage":{{"input_tokens":2,"cache_creation_input_tokens":{created},"cache_read_input_tokens":{},"output_tokens":{out}}},"content":[{}]}}}}"#,
                ctx.saturating_sub(created + 2),
                content.join(",")
            ));
            self
        }
        fn results(&mut self, items: &[(&str, usize, bool)]) -> &mut Self {
            let ts = self.ts();
            let content: Vec<String> = items
                .iter()
                .map(|(id, chars, err)| {
                    format!(
                        r#"{{"type":"tool_result","tool_use_id":"{id}","is_error":{err},"content":"{}"}}"#,
                        "x".repeat(*chars)
                    )
                })
                .collect();
            self.rows.push(format!(
                r#"{{"type":"user","timestamp":"{ts}","message":{{"content":[{}]}}}}"#,
                content.join(",")
            ));
            self
        }
        fn prompt(&mut self) -> &mut Self {
            let ts = self.ts();
            self.rows.push(format!(
                r#"{{"type":"user","timestamp":"{ts}","message":{{"content":"do the thing"}}}}"#
            ));
            self
        }
        /// A `<synthetic>` assistant record: all-zero usage, no content.
        ///
        /// Copied field-for-field from the shape Claude Code actually writes —
        /// `scripts/td-agent-vitals.mjs` reads the same rows, and a fixture
        /// invented to be convenient would have agreed with the bug.
        ///
        /// `days_later` stamps it away from the rest of the session, which is
        /// what the session-bridge record does and what aged one transcript to
        /// 307.9 hours.
        fn synthetic(&mut self, days_later: i64) -> &mut Self {
            self.clock += 30;
            let day = 2 + days_later;
            let d = self.clock;
            let (h, m, s) = ((d / 3600) % 24, (d / 60) % 60, d % 60);
            let ts = format!("2026-09-{day:02}T{h:02}:{m:02}:{s:02}.000Z");
            self.rows.push(format!(
                r#"{{"type":"assistant","timestamp":"{ts}","message":{{"model":"<synthetic>","usage":{{"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":0}},"content":[]}}}}"#
            ));
            self
        }
        fn compaction(&mut self, post: u64, dropped: u64) -> &mut Self {
            let ts = self.ts();
            self.rows.push(format!(
                r#"{{"type":"system","subtype":"compact_boundary","timestamp":"{ts}","compactMetadata":{{"trigger":"manual","postTokens":{post},"cumulativeDroppedTokens":{dropped}}}}}"#
            ));
            self
        }
        /// A `compact_boundary` carrying no `compactMetadata`: a compaction
        /// happened and its record says nothing about how much it dropped.
        fn compaction_without_counts(&mut self) -> &mut Self {
            let ts = self.ts();
            self.rows.push(format!(
                r#"{{"type":"system","subtype":"compact_boundary","timestamp":"{ts}"}}"#
            ));
            self
        }
        fn body(&self) -> String {
            self.rows.join("\n")
        }
    }

    /// `n` read/result pairs cycling `files`, each result `chars` long.
    fn session(n: usize, files: &[&str], chars: usize) -> String {
        let mut b = Build::new();
        b.prompt();
        let mut ctx = 20_000u64;
        for i in 0..n {
            let id = format!("c{i}");
            ctx += (chars / 4) as u64;
            b.assistant(
                ctx,
                (chars / 4) as u64,
                100,
                &[(&id, "Read", files[i % files.len()])],
            );
            b.results(&[(&id, chars, false)]);
        }
        b.assistant(ctx, 0, 50, &[]);
        b.body()
    }

    #[test]
    fn the_cache_clock_reads_the_last_call_its_lifetime_and_its_size() {
        // Two calls as Claude Code 2.1 writes them: a cold first call that
        // wrote the hour-long entry, then one that only read it.
        let body = concat!(
            r#"{"type":"assistant","timestamp":"2026-12-04T10:00:00.000Z","message":{"model":"claude-opus-5-5","usage":{"input_tokens":2,"cache_creation_input_tokens":90000,"cache_read_input_tokens":10000,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":90000},"output_tokens":40},"content":[{"type":"text","text":"a"}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-12-04T10:20:00.000Z","message":{"model":"claude-opus-5-5","usage":{"input_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":100500,"output_tokens":4},"content":[{"type":"text","text":"b"}]}}"#,
            "\n",
        );
        let vit = v(body);
        let r = &vit.cache;
        assert_eq!(r.life, Some(crate::cacheclock::Life::Hour));
        assert_eq!(r.holds(), Some(100_502));
        let last = r.last().expect("a last call");
        assert_eq!(last.wrote, 0);
        // 2026-12-04T10:20:00Z
        assert_eq!(last.at_ms, 1_796_379_600_000);
        assert_eq!(r.cold_at_ms(), Some(1_796_379_600_000 + 3_600_000));
    }

    fn v(body: &str) -> Vitals {
        from_body(body, (0, 0)).expect("a transcript with turns yields vitals")
    }

    /// A Codex rollout's size is its last call's input, cached input
    /// included, and its model is the last turn's — the Threshing Floor prices a
    /// copy from these. Before any call there is no size, not a size of zero.
    #[test]
    fn a_codex_rollout_gives_its_last_call_size_and_model() {
        let ctx = |model: &str| {
            format!(
                r#"{{"type":"turn_context","payload":{{"model":"{model}","effort":"xhigh","cwd":"/x"}}}}"#
            )
        };
        let count = |input: u64| {
            format!(
                r#"{{"type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":{input},"cached_input_tokens":{c},"output_tokens":5}},"model_context_window":475000}}}}}}"#,
                c = input - 100
            )
        };
        let empty_info = r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#;
        assert_eq!(
            codex_window(&[ctx("gpt-6.1-sol"), empty_info.to_string()].join("\n")),
            None,
            "no call yet: unknown"
        );
        let body = [
            ctx("gpt-6.1-sol"),
            count(41_800),
            ctx("gpt-6.1-luna"),
            count(181_040),
            empty_info.to_string(),
        ]
        .join("\n");
        let w = codex_window(&body).expect("a call was made");
        assert_eq!(w.tokens, 181_040, "the last call, cached input included");
        assert_eq!(w.window, 475_000);
        assert_eq!(w.model.as_deref(), Some("gpt-6.1-luna"));
        let vit = from_codex(&body, (1, 2)).unwrap();
        assert_eq!(vit.tokens, Some(181_040));
        assert_eq!(vit.model_id.as_deref(), Some("gpt-6.1-luna"));
        assert!(vit.fatigue.unknown() && vit.relevance.unknown());
        assert_eq!(vit.call, Call::Unknown, "never a guess that it is fine");
        assert!(
            from_body(&body, (1, 2)).is_none(),
            "not read as a Claude transcript"
        );
        assert_eq!(
            vit.started_ms, None,
            "missing timestamps are not session age zero"
        );
        let resumed = format!(
            "{}\n{}\n{body}",
            r#"{"type":"session_meta","timestamp":"2026-10-20T08:00:00Z","payload":{}}"#,
            r#"{"type":"turn_context","timestamp":"2026-10-23T09:00:00Z","payload":{}}"#
        );
        assert_eq!(
            from_codex(&resumed, (1, 2)).unwrap().started_ms,
            parse_ts(Some("2026-10-20T08:00:00Z")),
            "resume preserves the conversation's beginning"
        );
    }

    #[test]
    fn claude_session_age_uses_the_first_real_record() {
        let mut b = Build::new();
        b.assistant(1000, 0, 50, &[]);
        let body = format!(
            "{}\n{}\n{}",
            r#"{"type":"assistant","timestamp":"2026-08-01T00:00:00Z","message":{"model":"<synthetic>"}}"#,
            r#"{"type":"user","timestamp":"2026-09-01T12:00:00Z","message":{"content":"start"}}"#,
            b.body()
        );
        assert_eq!(v(&body).started_ms, parse_ts(Some("2026-09-01T12:00:00Z")));
        let no_times: String = b
            .body()
            .lines()
            .map(|line| {
                let mut record: Value = serde_json::from_str(line).unwrap();
                record.as_object_mut().unwrap().remove("timestamp");
                record.to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(v(&no_times).started_ms, None);
    }

    // ── the bar's own maths ────────────────────────────────────────────────

    #[test]
    fn a_measured_bar_always_draws_even_at_zero() {
        let b = Bar {
            label: "X",
            fill: Some(0.0),
            tone: Tone::Bad,
            charge: 0.0,
            caption: String::new(),
        };
        assert_eq!(b.drawn(), Some(MIN_FILL));
        assert!(!b.unknown());
    }

    #[test]
    fn an_unmeasured_bar_refuses_to_offer_a_length() {
        // The floor exists so a small reading stays visible. Applied to an
        // absent one it draws a 7% bar, which reads as a nearly empty context —
        // the most reassuring thing this card can imply, said about a stat
        // nobody measured. `None` makes the renderer handle it on purpose.
        let b = Bar {
            label: "X",
            fill: None,
            tone: Tone::Bad,
            charge: 0.0,
            caption: UNKNOWN.to_string(),
        };
        assert_eq!(b.drawn(), None);
        assert!(b.unknown());
    }

    #[test]
    fn window_stays_white_through_the_comfortable_range() {
        // The rule Parker set: white while rising is neither good nor bad. A
        // half-full context really is fine, and a bar that reddens there is
        // crying wolf on twelve cards at once.
        assert_eq!(smoothstep(WINDOW_CALM, WINDOW_ALARM, 0.10), 0.0);
        assert_eq!(smoothstep(WINDOW_CALM, WINDOW_ALARM, 0.55), 0.0);
        assert!(smoothstep(WINDOW_CALM, WINDOW_ALARM, 0.75) > 0.1);
        assert!(smoothstep(WINDOW_CALM, WINDOW_ALARM, 0.95) > 0.9);
        assert_eq!(smoothstep(WINDOW_CALM, WINDOW_ALARM, 1.0), 1.0);
    }

    #[test]
    fn a_healthy_session_shows_no_pink_at_all() {
        // The band a working session actually occupies: measured 14–25% across a
        // live seventeen-agent fleet. Ramping from zero put a permanent faint
        // pink on every card, which is how a warning colour stops meaning
        // anything.
        for v in [0.0_f32, 0.14, 0.20, 0.25, 0.40, 0.50] {
            assert_eq!(
                smoothstep(FATIGUE_CALM, FATIGUE_ALARM, v),
                0.0,
                "fatigue {v} is an ordinary working session and must draw white"
            );
        }
    }

    #[test]
    fn fatigue_reddens_as_stop_comes_into_view() {
        // WATCH says "Nothing wrong yet", so WATCH territory stays white; the
        // ramp aims at STOP instead.
        assert_eq!(
            smoothstep(FATIGUE_CALM, FATIGUE_ALARM, 0.45),
            0.0,
            "WATCH is not a warning"
        );
        assert!(
            smoothstep(FATIGUE_CALM, FATIGUE_ALARM, 0.70) > 0.6,
            "STOP must be visibly red"
        );
        assert_eq!(smoothstep(FATIGUE_CALM, FATIGUE_ALARM, 0.90), 1.0);
    }

    #[test]
    fn a_starved_relevance_is_loud_not_quiet() {
        // The failure this fixes: RELEVANCE is a "high is good" stat, so when it
        // is BAD the bar is SHORT. Ramping its colour with its value therefore
        // drew the worst possible reading as a small white stub — visually
        // indistinguishable from a card with nothing to say.
        let (tone, charge) = relevance_tone(0.08);
        assert_eq!(tone, Tone::Bad, "almost no relevance must read as bad");
        assert!(charge > 0.7, "and loudly: got {charge}");
    }

    #[test]
    fn relevance_is_green_when_high_white_in_between_red_when_low() {
        assert_eq!(relevance_tone(0.97).0, Tone::Good);
        assert!(
            relevance_tone(0.97).1 > 0.8,
            "nearly all of it is load-bearing"
        );

        // The middle band is genuinely unremarkable, and Parker's rule is that
        // a stat which is neither good nor bad stays white.
        assert_eq!(relevance_tone(0.55).1, 0.0);
        assert_eq!(relevance_tone(0.50).1, 0.0);

        assert_eq!(relevance_tone(0.20).0, Tone::Bad);
        assert!(relevance_tone(0.20).1 > 0.3);
    }

    #[test]
    fn the_relevance_bar_agrees_with_the_call_beside_it() {
        // The bar and the verdict share thresholds on purpose: a bar that looked
        // calm while the chip said COMPACT would teach you to trust neither.
        let compact = at(0.70, (RELEVANCE_BAD - 0.01) as f64, 0.10, 200_000);
        assert_eq!(compact.0, Call::Compact);
        assert_eq!(
            relevance_tone(RELEVANCE_BAD - 0.01).0,
            Tone::Bad,
            "if the call is COMPACT for low relevance, the bar must be red"
        );

        let handoff = at(0.90, (RELEVANCE_GOOD + 0.01) as f64, 0.10, 200_000);
        assert_eq!(handoff.0, Call::HandOff);
        assert_eq!(
            relevance_tone(RELEVANCE_GOOD + 0.01).0,
            Tone::Good,
            "if the call is HAND OFF because the context is in use, the bar is green"
        );
    }

    #[test]
    fn charge_is_monotonic_so_worse_never_looks_calmer() {
        let mut prev = -1.0;
        for i in 0..=100 {
            let c = smoothstep(WINDOW_CALM, WINDOW_ALARM, i as f32 / 100.0);
            assert!(c >= prev, "charge dipped at {i}%");
            prev = c;
        }
    }

    // ── context limit ──────────────────────────────────────────────────────

    #[test]
    fn the_1m_variant_is_read_from_cost_state() {
        // `.message.model` says plain `claude-opus-5` even in a 1M session.
        // Trusting it reported a 550k window as 275% full.
        let models = vec!["claude-opus-5[1m]".to_string()];
        assert_eq!(
            context_limit(&models, Some("claude-opus-5"), 549_905),
            1_000_000
        );
    }

    #[test]
    fn a_window_that_held_more_than_nominal_is_not_nominal() {
        assert_eq!(
            context_limit(&[], Some("claude-opus-5"), 549_905),
            1_000_000
        );
    }

    #[test]
    fn a_session_short_of_200k_has_the_limit_of_its_model() {
        let limit = |model: &str| context_limit(&[], Some(model), 120_000);
        for model in [
            "claude-opus-5-6",
            "claude-opus-5",
            "claude-opus-4-7",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-fable-5-2",
            "global.anthropic.claude-opus-5-6",
        ] {
            assert_eq!(limit(model), 1_000_000, "{model}");
        }
        for model in [
            "claude-opus-4-6",
            "claude-opus-4-1-20250805",
            "claude-haiku-4-5-20251001",
            "claude-sonnet-4-20250514",
            "claude-3-5-sonnet-20241022",
            "somebody-elses-model",
        ] {
            assert_eq!(limit(model), 200_000, "{model}");
        }
        // A model used for an errand does not lend the session its window.
        let costs = ["claude-haiku-5-5", "claude-opus-4-6"].map(String::from);
        assert_eq!(
            context_limit(&costs, Some("claude-opus-4-6"), 120_000),
            200_000
        );
        assert_eq!(context_limit(&costs, None, 120_000), 1_000_000);
    }

    /// Headroom is counted to where the session last compacted by itself.
    #[test]
    fn headroom_ends_where_the_session_compacts() {
        let turn = |at: u32, tokens: u64| {
            format!(
                r#"{{"type":"assistant","timestamp":"2026-12-28T10:00:{at:02}Z","message":{{"model":"claude-opus-5-6","usage":{{"input_tokens":{tokens},"output_tokens":50}},"content":[]}}}}"#
            )
        };
        let compact = |trigger: &str, tokens: u64| {
            format!(
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"{trigger}","preTokens":{tokens}}}}}"#
            )
        };
        let left = |lines: &[String]| {
            let v = from_body(&lines.join("\n"), (0, 0)).unwrap();
            assert_eq!(v.limit, 1_000_000);
            v.turns_left
        };
        let tail = [turn(1, 100_000), turn(2, 110_000), turn(3, 120_000)];
        assert_eq!(left(&tail), Some(80), "to 92% of the limit");
        let after = |c: String| left(&[&[turn(0, 360_000), c][..], &tail[..]].concat());
        assert_eq!(after(compact("auto", 370_000)), Some(25));
        assert_eq!(
            after(compact("manual", 370_000)),
            Some(80),
            "one a person asked for says nothing about the next"
        );
    }

    /// A transcript is read while the agent writes it, so its last letter can be
    /// half there.
    #[test]
    fn a_letter_cut_in_half_does_not_hide_the_session() {
        let dir = crate::testsync::Scratch::new("vitals-half-letter");
        let path = dir.join("t.jsonl");
        let mut body = br#"{"type":"assistant","timestamp":"2026-12-28T10:00:00Z","message":{"model":"claude-opus-5-6","usage":{"input_tokens":5000,"output_tokens":50},"content":[]}}"#.to_vec();
        body.extend_from_slice(b"\n{\"type\":\"user\",\"text\":\"\xc3");
        std::fs::write(&path, body).unwrap();
        assert_eq!(read(&path).and_then(|v| v.tokens), Some(5000));
    }

    // ── the provider chip ──────────────────────────────────────────────────

    #[test]
    fn the_chip_preserves_the_reported_family_and_version() {
        assert_eq!(model_name("claude-opus-5").as_deref(), Some("OPUS 5"));
        assert_eq!(model_name("claude-opus-4-8").as_deref(), Some("OPUS 4.8"));
        assert_eq!(model_name("claude-fable-5").as_deref(), Some("FABLE 5"));
        assert_eq!(model_name("gpt-5.6-sol").as_deref(), Some("SOL 5.6"));
        assert_eq!(model_name("<synthetic>"), None);
    }

    #[test]
    fn the_chip_reads_opus_max() {
        let vit = v(&session(6, &["a.rs", "b.rs"], 4000));
        assert_eq!(vit.chip().as_deref(), Some("OPUS 4.6 \u{b7} MAX"));
    }

    #[test]
    fn effort_comes_from_the_record_because_the_status_line_cannot_say_max() {
        // hud::extract_effort knows only high/medium/low, so scraping the status
        // line could never have produced MAX — the value on 7,600 real turns.
        let vit = v(&session(4, &["a.rs"], 4000));
        assert_eq!(vit.effort.as_deref(), Some("MAX"));
    }

    // ── window ─────────────────────────────────────────────────────────────

    // ── the synthetic turn, and what an absent reading must say ────────────

    #[test]
    fn a_trailing_synthetic_record_is_not_the_current_context() {
        // The shape of session 092de24b as it sat on the wall: 165,815 tokens
        // of real context, then a session-bridge record stamped thirteen days
        // later. Counted as a turn it is the NEWEST one, so WINDOW read it as
        // the live context and reported 0% full.
        let mut b = Build::new();
        b.prompt()
            .assistant(120_000, 1_000, 100, &[("c0", "Read", "a.rs")])
            .results(&[("c0", 4_000, false)])
            .assistant(165_815, 389, 996, &[])
            .synthetic(13);
        let vit = v(&b.body());

        assert_eq!(
            vit.tokens,
            Some(165_815),
            "the last REAL turn is the window"
        );
        assert_eq!(vit.window.caption, "83%");
        assert_ne!(vit.call, Call::Unknown, "there is a reading here");
        // The headroom promise that made the bug so loud: 92% of 1M minus zero,
        // divided by the growth rate, was 2,144 turns.
        assert!(
            vit.turns_left.is_none_or(|n| n < 100),
            "turns_left was {:?} on an 83%-full window",
            vit.turns_left
        );
    }

    #[test]
    fn a_transcript_of_nothing_but_a_synthetic_record_measures_nothing() {
        // Two live transcripts are in exactly this state, and the old code read
        // them as 0% full, 100% relevant, RUN.
        //
        // The answer is the one `from_body` already gives an unmeasurable
        // transcript: no vitals, so the card draws no bars rather than three
        // confident ones. That policy was already here and was right; the
        // synthetic record was slipping past it by looking like a turn.
        let mut b = Build::new();
        b.prompt().synthetic(0);
        assert!(from_body(&b.body(), (0, 0)).is_none());
    }

    #[test]
    fn window_stat_reports_an_absent_reading_rather_than_zero() {
        // `from_body` guards this case today, 200 lines away from the maths.
        // The type is where the guarantee belongs: the old `unwrap_or(0)` here
        // is what turned "nobody measured" into "the window is empty", and a
        // guard in a different function is one refactor from not applying.
        let t = parse_transcript(&{
            let mut b = Build::new();
            b.prompt().synthetic(0);
            b.body()
        });
        let win = window_stat(&t);
        assert_eq!(win.tokens, None);
        assert_eq!(win.fill, None);
        assert_eq!(win.turns_left, None, "no headroom without a starting point");

        let rel = relevance_stat(&t, &win);
        assert_eq!(rel.score, None, "an empty ratio is not a full one");
        assert_eq!(rel.ballast, None);
    }

    #[test]
    fn a_synthetic_record_beside_a_short_tail_does_not_become_the_growth_rate() {
        // The mid-transcript case, built at the size where it actually hurts.
        //
        // A full twelve-turn tail survives one of these: the median is what
        // absorbs an outlier, and replaying the 52 live transcripts that carry
        // a mid-transcript synthetic moved three growth figures and two
        // headroom estimates, none by more than 15%. So the honest test is not
        // "does anything change" — at twelve turns nothing does, and a test
        // built that way passes whether or not the fix is present.
        //
        // With two real deltas beside it the median lands halfway up the jump
        // back, and the growth rate the headroom divides by is off by fifty
        // times.
        let straight = {
            let mut b = Build::new();
            b.prompt();
            for i in 0..3 {
                b.assistant(100_000 + i * 1_000, 1_000, 100, &[]);
            }
            v(&b.body())
        };
        let interrupted = {
            let mut b = Build::new();
            b.prompt();
            for i in 0..2 {
                b.assistant(100_000 + i * 1_000, 1_000, 100, &[]);
            }
            b.synthetic(0);
            b.assistant(102_000, 1_000, 100, &[]);
            v(&b.body())
        };
        assert_eq!(
            straight.turns_left, interrupted.turns_left,
            "an interrupt changed the headroom estimate"
        );
        // And pin the arithmetic, so a regression reads as a wrong number
        // rather than just an unequal one: 92% of the 200k limit is 184,000,
        // the window holds 102,000, and growth is 1,000/turn.
        assert_eq!(straight.turns_left, Some(82));
    }

    #[test]
    fn a_session_bridge_thirteen_days_later_does_not_age_the_session() {
        // FATIGUE's age component is hours/8, so a record stamped thirteen days
        // after the work would peg it at its maximum on a session that had done
        // nothing in between.
        //
        // Worth saying what this does NOT fix, because the pane that prompted
        // it still reads 307.9 hours: `isMeta` user and system rows carry the
        // same late timestamp, and that session had genuinely been open from
        // the 6th to the 10th, so its age component pegs either way. This rules
        // out one cause and is measured to change no reading on the current
        // fleet. It is here because a synthetic record is not session activity,
        // not because it moved a number.
        let same_day = {
            let mut b = Build::new();
            b.prompt();
            for _ in 0..8 {
                b.assistant(50_000, 1_000, 100, &[]);
            }
            v(&b.body())
        };
        let bridged = {
            let mut b = Build::new();
            b.prompt();
            for _ in 0..8 {
                b.assistant(50_000, 1_000, 100, &[]);
            }
            b.synthetic(13);
            v(&b.body())
        };
        assert_eq!(
            same_day.fatigue.caption, bridged.fatigue.caption,
            "the bridge record aged the session"
        );
    }

    #[test]
    fn an_absent_window_is_not_a_call_to_run() {
        let (call, why) = at_opt(None, None, 0.1, 200_000);
        assert_eq!(call, Call::Unknown);
        assert_eq!(call.label(), "NO READING");
        assert!(!call.needs_you(), "a missing reading is not a decision");
        assert!(!why.contains("headroom"), "why promised headroom: {why}");
    }

    #[test]
    fn fatigue_still_decides_stop_without_a_window() {
        // Fatigue stands on compactions, error rate and churn, none of which
        // need a usage block. A tired session with an unreadable window is
        // still a tired session, and STOP is still the right call.
        let (call, _) = at_opt(None, None, 0.80, 200_000);
        assert_eq!(call, Call::Stop);
    }

    #[test]
    fn a_full_window_with_nothing_resident_stops_short_of_guessing() {
        // Which of COMPACT and HAND OFF a full window wants is exactly what
        // relevance answers. With no relevance the ladder says WATCH rather
        // than picking one, and never claims a share it did not measure.
        let (call, why) = at_opt(Some(0.90), None, 0.1, 200_000);
        assert_eq!(call, Call::Watch);
        assert!(!why.contains("ballast"), "claimed a ballast figure: {why}");
        assert!(!why.contains('—'), "printed an em dash as a number: {why}");
    }

    #[test]
    fn window_is_the_sum_of_the_last_turns_three_input_figures() {
        let mut b = Build::new();
        b.assistant(40_000, 1_000, 100, &[])
            .assistant(60_000, 2_000, 100, &[]);
        let vit = v(&b.body());
        assert_eq!(vit.tokens, Some(60_000));
        assert_eq!(vit.limit, 200_000);
        assert_eq!(vit.window.caption, "30%");
    }

    #[test]
    fn headroom_is_counted_in_turns_at_the_recent_rate() {
        let mut b = Build::new();
        let mut ctx = 10_000;
        for _ in 0..14 {
            ctx += 1_000;
            b.assistant(ctx, 1_000, 100, &[]);
        }
        let vit = v(&b.body());
        // 92% of 200k is 184k; from 24k at 1k a turn.
        assert_eq!(vit.turns_left, Some(160));
    }

    // ── token attribution ──────────────────────────────────────────────────

    #[test]
    fn parallel_calls_split_one_cache_write_rather_than_each_taking_it_all() {
        let mut b = Build::new();
        b.assistant(
            10_000,
            0,
            100,
            &[("a", "Read", "a.rs"), ("b", "Read", "b.rs")],
        )
        .results(&[("a", 4_000, false), ("b", 4_000, false)])
        .assistant(12_100, 2_100, 50, &[]);
        let mut t = parse_transcript(&b.body());
        attribute_tokens(&mut t);
        // 2,100 written minus 100 output = 2,000, split evenly by size.
        assert_eq!(t.results[0].tokens, 1_000);
        assert_eq!(t.results[1].tokens, 1_000);
    }

    #[test]
    fn a_cache_figure_that_dwarfs_its_text_is_not_believed() {
        // Eleven errored results totalling 3,800 characters were charged 197,400
        // tokens, because cache_creation also covers pasted messages and hook
        // output. A 300-character error is not 18k tokens.
        let mut b = Build::new();
        b.assistant(10_000, 0, 100, &[("a", "Bash", "x.sh")])
            .results(&[("a", 300, true)])
            .assistant(60_100, 50_100, 100, &[]);
        let mut t = parse_transcript(&b.body());
        attribute_tokens(&mut t);
        assert_eq!(t.results[0].tokens, 75); // 300/4, not 50,000
    }

    // ── call targets ───────────────────────────────────────────────────────

    #[test]
    fn a_path_is_lifted_out_of_a_shell_command() {
        let input = serde_json::json!({"command": "grep -n foo app/src/main.rs"});
        let (paths, _) = targets_of("Bash", &input);
        assert!(paths.iter().any(|p| p == "app/src/main.rs"));
    }

    #[test]
    fn a_dotted_module_name_is_not_a_path() {
        // `python3 -m http.server` contributed `http.server` to the focus set,
        // and one junk entry there scores unrelated work as on-topic.
        let input = serde_json::json!({"command": "python3 -m http.server 8000"});
        let (paths, _) = targets_of("Bash", &input);
        assert!(paths.is_empty(), "got {paths:?}");
    }

    // Each of the four below was a real disagreement with the reference
    // implementation, found by diffing call keys over live transcripts. None
    // would have failed a unit test written from the spec: both sides were
    // self-consistent and only one was right.

    #[test]
    fn a_trailing_slash_is_not_part_of_the_name() {
        // `app/src/` and `app/src` are one directory. Keeping the slash made
        // them two, splitting a focus entry and moving churn by two points.
        let input = serde_json::json!({"command": "ls app/src/ and app/src"});
        let (paths, _) = targets_of("Bash", &input);
        assert_eq!(paths, vec!["app/src".to_string()]);
    }

    #[test]
    fn a_path_cannot_cross_an_empty_segment() {
        // `jq '.conclusion//.state'` is not a file. Swallowing the run whole
        // gave it a slash, which made it look like one.
        let input = serde_json::json!({"command": "jq '.conclusion//.state' out.json"});
        let (paths, _) = targets_of("Bash", &input);
        assert_eq!(paths, vec!["out.json".to_string()]);
    }

    #[test]
    fn a_run_must_follow_a_delimiter_to_count() {
        // In `foo:bar/baz.rs` the reference sees `foo` (rejected: no extension)
        // and never `bar/baz.rs`, because nothing delimits it.
        let input = serde_json::json!({"command": "echo foo:bar/baz.rs"});
        let (paths, _) = targets_of("Bash", &input);
        assert!(paths.is_empty(), "got {paths:?}");
    }

    #[test]
    fn a_tilde_path_is_the_same_file_as_its_expansion() {
        // Leaving `~/` unexpanded split one file into two identities, and 4.4k
        // tokens that were superseded copies scored as live context.
        let home = std::env::var("HOME").unwrap_or_default();
        let input = serde_json::json!({"command": "cat ~/Work/x.rs"});
        let (paths, _) = targets_of("Bash", &input);
        assert_eq!(paths, vec![format!("{home}/Work/x.rs")]);
    }

    #[test]
    fn a_bare_slash_names_nothing() {
        let input = serde_json::json!({"command": "ls / && df /"});
        let (paths, _) = targets_of("Bash", &input);
        assert!(paths.is_empty(), "got {paths:?}");
    }

    #[test]
    fn the_call_key_reads_one_field_not_all_of_them() {
        // A Bash call carries `command` AND `description`; joining both made the
        // key change whenever the description did, splitting repeats of one
        // command into separate keys and moving churn.
        let a = targets_of(
            "Bash",
            &serde_json::json!({"command": "git status", "description": "check"}),
        );
        let b = targets_of(
            "Bash",
            &serde_json::json!({"command": "git status", "description": "look again"}),
        );
        assert_eq!(a.1, b.1, "the same command is the same call");
    }

    #[test]
    fn two_different_shell_commands_are_two_different_calls() {
        // Keying a path-less call by tool name alone made every shell call
        // supersede every other one, scoring a healthy transcript at 8%.
        let (_, a) = targets_of("Bash", &serde_json::json!({"command": "git status"}));
        let (_, b) = targets_of("Bash", &serde_json::json!({"command": "cargo test"}));
        assert_ne!(a, b);
    }

    // ── relevance ──────────────────────────────────────────────────────────

    #[test]
    fn a_session_reading_a_set_of_files_once_each_scores_high() {
        let files: Vec<String> = (0..20).map(|i| format!("app/src/f{i}.rs")).collect();
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        assert!(v(&session(20, &refs, 4000)).relevance.fill.unwrap() > 0.70);
    }

    #[test]
    fn the_same_file_fetched_twenty_times_is_nineteen_dead_copies() {
        // Not a defect in the measure — the window really is carrying nineteen
        // superseded copies, and that is what low relevance means.
        assert!(
            v(&session(20, &["app/src/main.rs"], 4000))
                .relevance
                .fill
                .unwrap()
                < 0.40
        );
    }

    #[test]
    fn relevance_is_measured_over_the_window_not_everything_ever_loaded() {
        // Summing every result a long session fetched put 1.6M tokens of
        // "context" inside a 456k window.
        let vit = v(&session(400, &["a.rs", "b.rs", "c.rs"], 8000));
        let (ballast, tokens) = (vit.ballast.unwrap(), vit.tokens.unwrap());
        assert!(
            ballast <= tokens,
            "ballast {ballast} exceeds window {tokens}"
        );
    }

    #[test]
    fn content_dropped_at_a_compaction_leaves_the_denominator_with_it() {
        let mut b = Build::new();
        b.prompt();
        let mut ctx = 20_000u64;
        for i in 0..30 {
            let id = format!("o{i}");
            ctx += 1_000;
            b.assistant(ctx, 1_000, 100, &[(&id, "Read", "old.rs")])
                .results(&[(&id, 4_000, false)]);
        }
        b.compaction(12_000, 168_000);
        ctx = 12_000;
        for i in 0..10 {
            let id = format!("n{i}");
            ctx += 1_000;
            b.assistant(ctx, 1_000, 100, &[(&id, "Read", "new.rs")])
                .results(&[(&id, 4_000, false)]);
        }
        b.assistant(ctx, 0, 50, &[]);
        let vit = v(&b.body());
        assert!(vit.ballast <= vit.tokens);
    }

    // ── fatigue ────────────────────────────────────────────────────────────

    #[test]
    fn a_clean_short_session_is_not_tired() {
        let vit = v(&session(12, &["a.rs", "b.rs", "c.rs", "d.rs"], 4000));
        assert!(
            vit.fatigue.fill.unwrap() < 0.35,
            "scored {:?}",
            vit.fatigue.fill
        );
    }

    #[test]
    fn surviving_a_compaction_is_a_scar() {
        let clean = v(&session(20, &["a.rs"], 4000));
        let mut b = Build::new();
        b.prompt().compaction(20_000, 160_000);
        let mut ctx = 20_000u64;
        for i in 0..20 {
            let id = format!("c{i}");
            ctx += 1_000;
            b.assistant(ctx, 1_000, 100, &[(&id, "Read", "a.rs")])
                .results(&[(&id, 4_000, false)]);
        }
        b.assistant(ctx, 0, 50, &[]);
        let scarred = v(&b.body());
        assert!(scarred.fatigue.fill.unwrap() > clean.fatigue.fill.unwrap());
    }

    /// `cumulativeDroppedTokens` is Claude Code's running total for the whole
    /// session, not the size of one compaction. Four compactions in one real
    /// transcript on this machine (December 2026) read 320,021, 639,963,
    /// 960,490 and 1,274,627: each the one before plus that compaction's
    /// `preTokens - postTokens`. Summing them told the fatigue bar 3.2M tokens
    /// were dropped from a session that had dropped 1.27M, and printed it.
    ///
    /// Mutation: putting back `.sum()` over the compactions fails both
    /// assertions (scars 0.755, reason `300k dropped`).
    #[test]
    fn tokens_dropped_are_the_last_running_total_not_the_sum_of_them() {
        let mut b = Build::new();
        b.prompt().compaction(40_000, 100_000);
        let mut ctx = 40_000u64;
        for i in 0..6 {
            let (id, file) = (format!("a{i}"), format!("a{i}.rs"));
            ctx += 1_000;
            b.assistant(ctx, 1_000, 100, &[(&id, "Read", &file)])
                .results(&[(&id, 4_000, false)]);
        }
        b.compaction(40_000, 200_000);
        b.assistant(ctx, 0, 50, &[]);
        let t = parse_transcript(&b.body());
        let f = fatigue_stat(&t, 1_000_000);
        let want = 2.0 * 0.34 + 0.2 * 0.25;
        assert!(
            (f.parts[0] - want).abs() < 1e-9,
            "scars {} — two compactions and 200k dropped of a 1M window is {want}",
            f.parts[0]
        );
        assert!(
            f.reason.contains("2 compactions") && !f.reason.contains("300"),
            "reason was {}",
            f.reason
        );
    }

    /// A compaction whose record carries no counts dropped an unknown amount,
    /// not nothing: it still counts as a scar, and the reason does not print a
    /// confident `0 dropped`.
    ///
    /// Mutation: defaulting the missing count to zero again fails it.
    #[test]
    fn a_compaction_with_no_counts_does_not_claim_nothing_was_dropped() {
        let mut b = Build::new();
        b.prompt().compaction_without_counts();
        let mut ctx = 30_000u64;
        for i in 0..6 {
            let (id, file) = (format!("b{i}"), format!("b{i}.rs"));
            ctx += 1_000;
            b.assistant(ctx, 1_000, 100, &[(&id, "Read", &file)])
                .results(&[(&id, 4_000, false)]);
        }
        b.assistant(ctx, 0, 50, &[]);
        let t = parse_transcript(&b.body());
        assert_eq!(
            t.compactions.len(),
            1,
            "the compaction itself is still read"
        );
        let f = fatigue_stat(&t, 200_000);
        assert!((f.parts[0] - 0.34).abs() < 1e-9, "scars {}", f.parts[0]);
        assert_eq!(f.reason, "1 compaction", "reason was {}", f.reason);
    }

    #[test]
    fn iterating_on_two_files_twice_over_is_not_churn() {
        // The third time, not the second. Counting a repeat pinned every working
        // session at 100 and measured nothing.
        let vit = v(&session(4, &["a.rs", "b.rs"], 4000));
        assert!(vit.fatigue.fill.unwrap() < 0.2);
    }

    #[test]
    fn two_late_errors_are_not_a_trend() {
        // A session with 2 errors in 81 calls read 100 for "errors climbing",
        // because both landed recently and the ratio against zero is unbounded.
        let mut b = Build::new();
        b.prompt();
        let mut ctx = 20_000u64;
        for i in 0..40 {
            let id = format!("c{i}");
            ctx += 1_000;
            b.assistant(ctx, 1_000, 100, &[(&id, "Read", "a.rs")])
                .results(&[(&id, 4_000, i >= 38)]);
        }
        b.assistant(ctx, 0, 50, &[]);
        let t = parse_transcript(&b.body());
        let f = fatigue_stat(&t, 200_000);
        assert!(!f.reason.contains("climbing"), "reason was {}", f.reason);
    }

    // ── the call ───────────────────────────────────────────────────────────

    fn at(fill: f64, rel: f64, fatigue: f64, limit: u64) -> (Call, String) {
        at_opt(Some(fill), Some(rel), fatigue, limit)
    }

    /// The same ladder, with either measurement allowed to be absent.
    fn at_opt(fill: Option<f64>, rel: Option<f64>, fatigue: f64, limit: u64) -> (Call, String) {
        let tokens = fill.map(|f| (f * limit as f64) as u64);
        let win = WindowStat {
            tokens,
            limit,
            fill,
            growth: 500,
            turns_left: fill.map(|_| 200),
        };
        let fat = FatigueStat {
            score: fatigue,
            reason: "quiet".into(),
            parts: [0.; 6],
        };
        let r = RelevanceStat {
            score: rel,
            ballast: rel
                .zip(tokens)
                .map(|(rv, tk)| ((1.0 - rv) * tk as f64) as u64),
            buckets: [0.; 6],
        };
        verdict(&win, &fat, &r)
    }

    #[test]
    fn a_full_window_still_in_use_is_a_hand_off_not_a_compaction() {
        // The whole point of the pair: identical on a token counter, opposite
        // treatment. Compacting here destroys detail in use.
        assert_eq!(at(0.91, 0.93, 0.10, 200_000).0, Call::HandOff);
    }

    #[test]
    fn a_full_window_of_ballast_is_a_cheap_compaction() {
        assert_eq!(at(0.90, 0.30, 0.10, 200_000).0, Call::Compact);
    }

    #[test]
    fn a_fresh_focused_session_runs() {
        assert_eq!(at(0.20, 0.90, 0.10, 1_000_000).0, Call::Run);
    }

    #[test]
    fn fatigue_overrides_a_comfortable_window() {
        assert_eq!(at(0.30, 0.90, 0.75, 1_000_000).0, Call::Stop);
    }

    #[test]
    fn ballast_is_judged_against_the_window_it_sits_in() {
        // A flat threshold judged a 1M context by a 200k yardstick and fired on
        // nearly every long session. A call that is always the same call is not
        // a call.
        assert_eq!(at(0.70, 0.35, 0.10, 200_000).0, Call::Compact);
        assert_eq!(at(0.20, 0.88, 0.10, 1_000_000).0, Call::Run);
    }

    #[test]
    fn needs_you_is_the_pair_a_human_must_decide() {
        assert!(Call::Stop.needs_you() && Call::HandOff.needs_you());
        assert!(!Call::Compact.needs_you() && !Call::Run.needs_you());
    }

    // ── timestamps ─────────────────────────────────────────────────────────

    #[test]
    fn timestamps_parse_without_a_date_crate() {
        // Milliseconds, not seconds — sub-second turn gaps are real and drop out
        // of the latency sample at second resolution.
        assert_eq!(
            parse_ts(Some("2026-09-02T18:45:11.840Z")),
            Some(1_788_374_711_840)
        );
        assert_eq!(
            parse_ts(Some("2026-09-02T18:45:11Z")),
            Some(1_788_374_711_000)
        );
        assert_eq!(parse_ts(Some("1970-01-01T00:00:00.000Z")), Some(0));
        assert_eq!(parse_ts(Some("not a date")), None);
        assert_eq!(parse_ts(None), None);
    }

    #[test]
    fn an_empty_transcript_yields_no_vitals_rather_than_empty_bars() {
        assert!(from_body("", (0, 0)).is_none());
        assert!(from_body("{\"type\":\"user\"}", (0, 0)).is_none());
    }

    // ── binding a pane to its own transcript ───────────────────────────────
    //
    // Both collisions below are real, captured off this machine on 2026-09-02
    // with seventeen agents running. See terminal-delight#272.

    /// `2026-09-02T20:15:46Z` → unix SECONDS, for readable fixtures.
    ///
    /// Seconds, not the milliseconds `parse_ts` returns: the fleet assignment
    /// compares transcript edges against `/proc` process start times, and those
    /// are seconds. [`edges`] does the same divide.
    fn t(hms: &str) -> i64 {
        parse_ts(Some(&format!("2026-09-02T{hms}.000Z"))).expect("fixture parses") / 1000
    }

    fn cand(id: &str, began: &str, spoke: &str) -> Cand {
        Cand {
            id: id.into(),
            began: Some(t(began)),
            spoke: Some(t(spoke)),
        }
    }

    #[test]
    fn an_agent_gets_the_conversation_that_began_when_it_started() {
        // The three addev agents. Ranking by "last spoken into" put two of them
        // on each other's transcript: e6bcd0ef was the most recently active, so
        // whichever pane was considered first took it — but it was opened by the
        // OTHER process, two seconds after that one started.
        let cands = vec![
            cand("e6bcd0ef", "20:15:46", "23:47:42"),
            cand("f88ffe3f", "18:37:24", "18:39:37"),
            cand("104e5de3", "20:15:46", "21:49:09"),
        ];
        let all = vec![0, 1, 2];
        let panes = vec![
            FleetPane {
                pid: 3862538,
                declared: None,
                started_at: Some(t("18:37:21")),
                cands: all.clone(),
            },
            FleetPane {
                pid: 784585,
                declared: None,
                started_at: Some(t("20:15:44")),
                cands: all.clone(),
            },
            FleetPane {
                pid: 1194661,
                declared: Some("104e5de3".into()),
                started_at: Some(t("20:42:58")),
                cands: all,
            },
        ];
        let got = assign(&panes, &cands);
        assert_eq!(cands[got[&3862538]].id, "f88ffe3f");
        assert_eq!(cands[got[&784585]].id, "e6bcd0ef");
        assert_eq!(cands[got[&1194661]].id, "104e5de3");
    }

    #[test]
    fn after_a_clear_the_agent_is_in_the_newer_conversation() {
        // The Akshat pane: process up since 20:26Z, but the conversation it is
        // in began at 22:26Z. Its predecessor stopped being spoken into at 22:23
        // while its FILE kept being touched — which is why mtime is not the
        // signal and the last record is.
        let cands = vec![
            cand("5f07a6ad", "21:15:13", "22:23:52"),
            cand("6697c339", "22:26:06", "22:41:22"),
        ];
        let panes = vec![FleetPane {
            pid: 2879008,
            declared: None,
            started_at: Some(t("20:26:04")),
            cands: vec![0, 1],
        }];
        assert_eq!(cands[assign(&panes, &cands)[&2879008]].id, "6697c339");
    }

    #[test]
    fn two_panes_never_share_one_conversation() {
        // The defect itself: `claude_transcript` falls through to newest-by-mtime,
        // so two bare `claude` panes in one directory both got the same file.
        let cands = vec![
            cand("aaaaaaaa", "10:00:00", "12:00:00"),
            cand("bbbbbbbb", "11:00:00", "13:00:00"),
        ];
        let panes = vec![
            FleetPane {
                pid: 111,
                declared: None,
                started_at: Some(t("10:00:00")),
                cands: vec![0, 1],
            },
            FleetPane {
                pid: 222,
                declared: None,
                started_at: Some(t("11:00:00")),
                cands: vec![0, 1],
            },
        ];
        let got = assign(&panes, &cands);
        assert_eq!(got.len(), 2);
        assert_ne!(
            got[&111], got[&222],
            "two agents cannot hold one conversation"
        );
    }

    #[test]
    fn the_edge_cache_notices_a_transcript_that_grew() {
        // The sweep reads `edges` over every transcript in a live pane's project
        // directory — 47 of them in one dir here — so the result is memoised.
        // A cache that missed a growing file would pin a live conversation's
        // "last spoken" to whenever it was first seen, and the /clear rotation
        // rule is built entirely on that value.
        let dir = std::env::temp_dir().join(format!("td-vitals-edge-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("11111111-2222-3333-4444-555555555555.jsonl");

        let line = |ts: &str| format!("{{\"type\":\"user\",\"timestamp\":\"{ts}\"}}\n");
        std::fs::write(&p, line("2026-09-02T10:00:00.000Z")).unwrap();
        let first = edges_cached(&p);
        assert_eq!(first.began, first.spoke, "one record: both ends are it");

        // Grow it. Size changes, so the stamp changes, so the cache must re-read.
        let mut body = line("2026-09-02T10:00:00.000Z");
        body.push_str(&line("2026-09-02T11:30:00.000Z"));
        std::fs::write(&p, &body).unwrap();

        let after = edges_cached(&p);
        assert_eq!(after.began, first.began, "the first record never moves");
        assert!(
            after.spoke > first.spoke,
            "a grown transcript must report the newer last record, got {:?} then {:?}",
            first.spoke,
            after.spoke
        );
        assert_eq!(after.spoke, edges(&p).spoke, "cached and uncached agree");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_declared_resume_outranks_any_forensic_guess() {
        let cands = vec![
            cand("aaaaaaaa", "10:00:00", "23:00:00"),
            cand("bbbbbbbb", "11:00:00", "12:00:00"),
        ];
        // Birth and recency both point at aaaaaaaa; the agent says otherwise.
        let panes = vec![FleetPane {
            pid: 111,
            declared: Some("bbbbbbbb".into()),
            started_at: Some(t("10:00:00")),
            cands: vec![0, 1],
        }];
        assert_eq!(cands[assign(&panes, &cands)[&111]].id, "bbbbbbbb");
    }

    #[test]
    fn a_pane_with_no_candidate_is_left_unbound_rather_than_given_someone_elses() {
        let cands = vec![cand("aaaaaaaa", "10:00:00", "12:00:00")];
        let panes = vec![
            FleetPane {
                pid: 111,
                declared: None,
                started_at: Some(t("10:00:00")),
                cands: vec![0],
            },
            FleetPane {
                pid: 222,
                declared: None,
                started_at: Some(t("11:00:00")),
                cands: vec![0],
            },
        ];
        let got = assign(&panes, &cands);
        assert_eq!(
            got.len(),
            1,
            "the second pane draws no bars rather than the first's"
        );
    }

    #[test]
    fn assignment_does_not_depend_on_pane_order() {
        // Greedy assignment is only trustworthy if it is deterministic: the wall
        // iterates tabs in whatever order they sit in.
        let cands = vec![
            cand("e6bcd0ef", "20:15:46", "23:47:42"),
            cand("f88ffe3f", "18:37:24", "18:39:37"),
        ];
        let a = FleetPane {
            pid: 1,
            declared: None,
            started_at: Some(t("18:37:21")),
            cands: vec![0, 1],
        };
        let b = FleetPane {
            pid: 2,
            declared: None,
            started_at: Some(t("20:15:44")),
            cands: vec![0, 1],
        };
        let fwd = assign(&[a.clone(), b.clone()], &cands);
        let rev = assign(&[b, a], &cands);
        assert_eq!(fwd, rev);
        assert_eq!(cands[fwd[&1]].id, "f88ffe3f");
    }

    #[test]
    fn the_card_words_are_display_only() {
        use crate::lang::Lang;
        // label() is the CLI's `call` value; label_in is only the chip.
        for c in [
            Call::Run,
            Call::Watch,
            Call::Compact,
            Call::HandOff,
            Call::Stop,
            Call::Unknown,
        ] {
            assert_eq!(c.label_in(Lang::En), c.label());
        }
        for label in ["CTX WINDOW", "FATIGUE", "RELEVANCE", "X"] {
            let b = Bar {
                label,
                fill: Some(0.5),
                tone: Tone::Bad,
                charge: 0.0,
                caption: String::new(),
            };
            assert_eq!(b.label_in(Lang::En), label);
        }
    }
}
