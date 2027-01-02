//! Seeded fuzzing of the parsers that read words from outside this process:
//! JSON-RPC lines on the MCP socket, the far door's messages and replies, the
//! files a person edits by hand (`sharing.toml`, `machines.toml`), a
//! `start_team` call, the text typed into an agent's terminal, and, since the
//! December 2026 engineering-practices run, the readers it had not reached: a
//! usage record and its reset stamps, a surface payload, an agent transcript,
//! and the rule that decides which line of output earns a copy chip.
//!
//! The crate is one binary with no library target, so `cargo fuzz` cannot
//! link these functions. This is the same idea in the test harness: a small
//! seeded generator mutates a corpus of real inputs, and every input must
//! leave each parser standing and keep its stated property. A failure prints
//! the seed and the input, which is all a rerun needs.
//!
//! `cargo test fuzz::` runs a short, fixed pass on every suite. The deep run
//! is `TD_FUZZ_SECS=600 cargo test --release fuzz::deep -- --ignored`, which
//! the scheduled deep-verification workflow runs; `TD_FUZZ_SEED` starts it
//! somewhere else.

use serde_json::{json, Value};

/// xorshift64*: enough to spread inputs, and the same everywhere for a seed.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Pieces a hostile or merely odd input is made of: JSON punctuation,
/// control characters, escapes, multi-byte and zero-width characters,
/// numbers at the edges, and the words these parsers look for.
const ATOMS: &[&str] = &[
    "{",
    "}",
    "[",
    "]",
    "\"",
    ":",
    ",",
    "\\",
    "\\u0000",
    "\\ud800",
    "\n",
    "\r",
    "\t",
    "\u{1b}",
    "\u{1b}[201~",
    "\u{7}",
    "\u{0}",
    "\u{200b}",
    "\u{202e}",
    "é",
    "😀",
    "-",
    "--",
    "'",
    "`",
    "$(",
    "0",
    "-1",
    "18446744073709551615",
    "1e999",
    "null",
    "true",
    "[]",
    "{}",
    "conv:",
    "seat:",
    "pid:",
    "far/census",
    "far/prompt",
    "far/prompt_status",
    "tools/call",
    "prompt_agent",
    "start_team",
    "close_team",
    "machine",
    "agent",
    "from",
    "to",
    "prompt",
    "key",
    "reach",
    "host",
    "ssh",
    "[[machine]]",
    "=",
    "\t{",
    "err ",
    "session ",
    "td ",
    "…",
    "+😀",
    "-a€",
    "Z",
    "T",
    "kind",
    "weight",
    "op",
    "retire",
    "  ",
];

fn mutate(rng: &mut Rng, seed: &str) -> String {
    let mut s: Vec<char> = seed.chars().collect();
    for _ in 0..=rng.below(6) {
        let at = rng.below(s.len() + 1);
        match rng.below(5) {
            0 if !s.is_empty() => {
                let end = (at + rng.below(8)).min(s.len());
                s.drain(at.min(end)..end);
            }
            1 | 2 => {
                let atom = ATOMS[rng.below(ATOMS.len())];
                s.splice(at..at, atom.chars());
            }
            3 if !s.is_empty() => {
                let i = rng.below(s.len());
                s[i] = char::from_u32((rng.next() % 0x2_0000) as u32).unwrap_or('?');
            }
            _ => {
                // Repeat a slice, which is how a length limit is found.
                let end = (at + rng.below(32)).min(s.len());
                let piece: Vec<char> = s[at.min(end)..end].to_vec();
                let times = rng.below(64);
                s.splice(
                    at..at,
                    piece.iter().copied().cycle().take(piece.len() * times),
                );
            }
        }
    }
    s.into_iter().collect()
}

fn corpus() -> Vec<String> {
    let rpc = |method: &str, params: Value| {
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string()
    };
    vec![
        rpc("initialize", json!({ "protocolVersion": "2025-06-18" })),
        rpc("tools/list", json!({})),
        rpc(
            "tools/call",
            json!({ "name": "list_panes", "arguments": {} }),
        ),
        rpc(
            "tools/call",
            json!({ "name": "prompt_agent", "arguments": { "machine": "farbox", "agent": "conv:abc", "prompt": "review", "key": "k1" } }),
        ),
        rpc(
            "tools/call",
            json!({ "name": "ask_agent", "arguments": { "agent": "seat:3" } }),
        ),
        rpc(
            "tools/call",
            json!({ "name": "start_team", "arguments": { "name": "crew", "project": "/tmp", "agents": [{ "role": "reviewer", "harness": "claude", "model": "opus", "prompt": "- read it" }] } }),
        ),
        rpc("far/census", json!({ "from": "legion" })),
        rpc(
            "far/prompt",
            json!({ "from": "legion", "sender": "lead", "to": "seat:2", "prompt": "hello", "key": "seat1/k" }),
        ),
        rpc("far/prompt_status", json!({ "from": "legion", "prompt_id": 7 })),
        "4242\t{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"structuredContent\":{\"machine\":\"farbox\",\"session\":\"1\",\"window\":4242,\"mcp\":true,\"ceiling\":\"prompt\",\"agents\":[{\"addr\":\"conv:abc\",\"name\":\"T\",\"harness\":\"CLAUDE\",\"state\":\"idle\",\"reach\":\"prompt\"}]}}}".into(),
        "4242\terr no control socket".into(),
        "[[machine]]\nhost = \"legion\"\nreach = \"ask\"\n".into(),
        "[[machine]]\nname = \"farbox\"\nssh = \"me@far-box\"\n".into(),
        "td /home/me/.local/bin/terminal-delight\nversion 0.5.4\nsession 1 window\nsession 2 \n".into(),
        // A surface the bench can type, one it cannot, and a retire.
        json!({ "td": "0.4", "kind": "response", "title": "What this turn did", "model": { "layman": "plain", "brief": "short" }, "weight": { "effort": "medium", "confidence": "hunch", "foundation": { "system": "copy", "depth": "leaf" } } }).to_string(),
        json!({ "td": "0.4", "kind": "sparkline", "title": "A kind nobody built", "model": { "points": [1, 2] } }).to_string(),
        json!({ "td": "0.4", "op": "retire", "id": "anon-1" }).to_string(),
        // A usage record as a collector writes it, and its stamp alone.
        json!({ "id": "claude", "name": "Claude", "tierLabel": "Max 20x", "ready": true, "limits": [{ "label": "Weekly (7-day)", "percent": 0.42, "resetsAt": "2026-12-20T10:00:00.5+00:00" }], "balance": { "remaining": 3.5 }, "recentDays": [{ "date": "2026-12-14", "messageCount": 5 }], "modelUsage": { "opus": { "inputTokens": 3, "outputTokens": 4 } }, "todayPrompts": 2 }).to_string(),
        "2026-09-02T19:59:59.724228+00:00".into(),
        // Two transcript lines, one agent's turn and one Codex window.
        "{\"type\":\"assistant\",\"timestamp\":\"2026-09-02T18:45:11.840Z\",\"message\":{\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":5,\"output_tokens\":3},\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"file_path\":\"/a/b.rs\"}}]}}\n{\"type\":\"user\",\"timestamp\":\"2026-09-02T18:45:12.000Z\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"t1\",\"content\":\"ok\"}]}}".into(),
        "{\"type\":\"event_msg\",\"timestamp\":\"2026-09-02T18:45:11.840Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":9},\"model_context_window\":272000}}}".into(),
        // Output an agent prints: a command wrapped across two rows, a margin,
        // and an illustration with its middle cut out.
        "cd ~/.claude && jq --slurpfile e /tmp/x/automode-env.json\n'.autoMode.environment = $e[0]' settings.json > s.tmp".into(),
        "  git -C /home/me/repo log --oneline -5\n  https://example.com/a/b\n\n  cargo test … -- --ignored".into(),
    ]
}

fn check_one(input: &str) {
    // The MCP line handler: any line gets a reply or none, never a panic,
    // and a reply is one JSON object on one line.
    let mut snap = crate::mcp::Snapshot::empty();
    for enabled in [false, true] {
        snap.config.enabled = enabled;
        if let Some(reply) = crate::mcp::handle_line(input, &snap, |_, _| vec![]) {
            assert!(!reply.contains('\n'), "a reply is one line: {reply:?}");
            let v: Value = serde_json::from_str(&reply).expect("a reply is JSON");
            assert!(v.is_object(), "a reply is an object");
        }
        let _ = crate::mcp::requires_snapshot(input);
        let _ = crate::mcp::names_agents(input);
    }

    // A far agent's name parses back to itself.
    if let Some(addr) = crate::farfloor::FarAddr::parse(input) {
        assert_eq!(
            crate::farfloor::FarAddr::parse(&addr.to_string()),
            Some(addr.clone()),
            "{input:?} -> {addr} does not read back"
        );
    }
    let _ = crate::farfloor::parse_reply_line(input);
    let _ = crate::farfloor::parse_census(input);
    let _ = crate::far::parse_probe(input);

    // A sharing file that reads writes back to one that reads the same.
    if let Ok(s) = crate::farfloor::Sharing::parse(input) {
        let back = crate::farfloor::Sharing::parse(&s.to_toml()).expect("written back, it reads");
        assert_eq!(back, s, "sharing.toml does not round-trip: {input:?}");
    }
    let _ = crate::entry::parse_machines(input);

    // The text typed into a terminal keeps no control character but the
    // two a prompt is allowed, and a header stays one line.
    let clean = crate::prompt::clean(input);
    assert!(
        clean
            .chars()
            .all(|c| !c.is_control() || c == '\n' || c == '\t'),
        "clean() kept a control character: {clean:?}"
    );
    let header = crate::prompt::header_far(crate::threshing_floor::AskId(1), input, true);
    assert!(!header.contains('\n') && !header.chars().any(char::is_control));
    let _ = crate::prompt::key_of(Some(input));

    // A reset stamp: a number or nothing, never a panic.
    let _ = crate::usage::parse_epoch(input);

    // A transcript body: whatever it holds, the reader answers or declines.
    let _ = crate::vitals::from_body(input, (0, 0));
    let _ = crate::vitals::codex_window(input);
    let _ = crate::vitals::model_name(input);

    copy_properties(input);

    if let Ok(v) = serde_json::from_str::<Value>(input) {
        usage_properties(&v);
        surface_properties(&v);
    }

    // A start_team call that reads is one a command line can carry.
    if let Ok(v) = serde_json::from_str::<Value>(input) {
        let args = v.pointer("/params/arguments").cloned().unwrap_or(v.clone());
        if let Ok(spec) = crate::team::parse(&args, Some(std::path::Path::new("/tmp"))) {
            assert!(!spec.members.is_empty() && spec.members.len() <= crate::team::MAX_MEMBERS);
            for m in &spec.members {
                assert!(m.role.chars().count() <= crate::team::NAME_MAX);
                for w in [&m.model, &m.effort].into_iter().flatten() {
                    assert!(!w.starts_with('-'), "a flag got through as a word: {w:?}");
                }
            }
        }
    }
}

/// The copy chip and the copy itself, on any text an agent could print.
fn copy_properties(input: &str) {
    let chip = crate::pane::is_copyable_command;
    // An illustration with its middle cut out is never offered.
    if input.contains('…') {
        assert!(!chip(input), "an elided line earned a chip: {input:?}");
    }
    // Blanks after the last character never change the verdict.
    assert_eq!(
        chip(input),
        chip(&format!("{input}  \t")),
        "trailing blanks changed the chip: {input:?}"
    );
    // Rejoining wrapped rows only ever trades a line break for a space or for
    // nothing, and drops a shared margin: every other character survives, in
    // order, at every width, and no line is invented.
    let ink = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    for cols in [0, 1, 7, 40, 80, 200] {
        let out = crate::pane::reflow_wrapped_copy(input, cols);
        assert_eq!(
            ink(&out),
            ink(input),
            "cols {cols} lost or invented ink: {input:?} -> {out:?}"
        );
        assert!(
            out.split('\n').count() <= input.split('\n').count(),
            "cols {cols} made more lines than it was given: {input:?}"
        );
    }
}

/// A usage record: the identity it cannot omit, and its order.
fn usage_properties(v: &Value) {
    let Some(r) = crate::usage::Record::from_json(v) else {
        return;
    };
    assert!(
        !r.id.is_empty() && !r.name.is_empty(),
        "a record with no name: {v}"
    );
    for l in &r.limits {
        let _ = crate::usage::parse_epoch(&l.resets_at);
    }
    for pair in r.models.windows(2) {
        assert!(
            pair[0].total() >= pair[1].total(),
            "models out of order: {v}"
        );
    }
}

/// A surface payload: nothing is dropped, an unknown kind is kept as
/// unclassified, an omitted weight stays undeclared, and a title fits its row.
fn surface_properties(v: &Value) {
    use crate::surface::{Kind, Op};
    let strict = crate::surface::parse(v, 0);
    let post = crate::surface::parse_lenient(v, 0, "fallback");
    let retired = matches!(&strict, Ok(p) if p.op == Op::Retire);
    assert_eq!(
        post.surface.is_none(),
        retired,
        "only an accepted retire may leave no surface: {v}"
    );
    let Some(s) = &post.surface else {
        return;
    };
    let known = v
        .get("kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k == "comment" || crate::surface::catalogue_names().contains(&k));
    if !known || strict.is_err() {
        assert!(
            matches!(s.kind, Kind::Unclassified(_)),
            "an untyped payload was typed anyway: {v}"
        );
    }
    if !v.get("weight").is_some_and(Value::is_object) {
        assert!(
            s.weight.is_silent(),
            "a weight nobody declared was filled in: {v}"
        );
    }
    assert!(
        s.title.chars().count() <= crate::surface::TITLE_MAX_CHARS,
        "a title longer than its row: {:?}",
        s.title
    );
}

fn run(seed: u64, budget: std::time::Duration, max: u64) -> u64 {
    let corpus = corpus();
    let mut rng = Rng::new(seed);
    let start = std::time::Instant::now();
    let mut n = 0u64;
    while n < max && start.elapsed() < budget {
        let base = &corpus[rng.below(corpus.len())];
        let input = mutate(&mut rng, base);
        let caught = std::panic::catch_unwind(|| check_one(&input));
        if caught.is_err() {
            panic!("fuzz: seed {seed}, case {n}, input {input:?}");
        }
        n += 1;
    }
    n
}

/// The short pass every suite runs: fixed seed, fixed count.
#[test]
fn fuzz_parsers_survive_a_fixed_pass() {
    for base in corpus() {
        check_one(&base);
    }
    let n = run(1, std::time::Duration::from_secs(60), 3_000);
    assert_eq!(n, 3_000);
}

/// The deep pass, for the scheduled workflow.
#[test]
#[ignore]
fn deep() {
    let secs = std::env::var("TD_FUZZ_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let seed = std::env::var("TD_FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(7)
        });
    eprintln!("fuzz: seed {seed}, {secs}s");
    let n = run(seed, std::time::Duration::from_secs(secs), u64::MAX);
    eprintln!("fuzz: {n} cases, seed {seed}, no failure");
}

// ---------------------------------------------------------------------------
// Found by the fuzzer, and the copy chip's metamorphic relation
// ---------------------------------------------------------------------------

/// Found on 2026-12-14 by the first pass that reached `usage::parse_epoch`: the
/// zone after a `+` or `-` was cut by byte, so a multi-byte character there
/// panicked the reader of a usage file. A stamp that is not one reads as
/// nothing, the same answer a zone of letters already got.
#[test]
fn found_a_reset_stamp_with_a_wide_zone_reads_as_nothing() {
    for ts in [
        "2026-01-01T00:00:00+😀",
        "2026-01-01T00:00:00-a€",
        "2026-01-01T00:00:00.5+1€",
    ] {
        assert_eq!(crate::usage::parse_epoch(ts), None, "{ts:?}");
    }
    // The shapes collectors write still read, offset applied.
    assert_eq!(
        crate::usage::parse_epoch("1970-01-01T01:00:00+01:00"),
        Some(0)
    );
    assert_eq!(crate::usage::parse_epoch("1970-01-01T00:00:01Z"), Some(1));
}

/// Greedy word wrap, as an agent's renderer does it: a word that does not fit
/// starts the next row, and the space before it is dropped.
fn word_wrap(line: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    for w in line.split(' ') {
        let row = rows.last_mut().expect("never empty");
        let n = row.chars().count();
        if n == 0 {
            row.push_str(w);
        } else if n + 1 + w.chars().count() <= width {
            row.push(' ');
            row.push_str(w);
        } else {
            rows.push(w.to_string());
        }
    }
    rows
}

/// The metamorphic relation the copy chip promises: the same command, wrapped
/// by an agent at any pane width (with or without Claude Code's two-column
/// margin), copies back as the same command and keeps its chip; with an
/// ellipsis in it, it never gets one.
///
/// At every width its longest word fits on. Three kinds of row cannot be read
/// back, and are counted instead: a command whose first row is one word, under half
/// the width, above a long one, which looks just like a list of paths
/// (`doc::wrap_join`); a full row whose last word and the next are wider than a row
/// together, which looks just like one word cut in two; and a row that
/// `doc::is_structural` reads as a rule.
#[test]
fn a_command_copies_the_same_at_every_width() {
    const VERBS: &[&str] = &[
        "git",
        "cargo",
        "jq",
        "curl",
        "gh",
        "./scripts/land.sh",
        "TD_FUZZ_SECS=600",
    ];
    const WORDS: &[&str] = &[
        "-C",
        "/home/me/Work/repo",
        "log",
        "--oneline",
        "-5",
        "status",
        "--locked",
        "origin/dev/0.5.6",
        "fuzz::deep",
        "--",
        "--ignored",
        "|",
        "&&",
        ">",
        "s.tmp",
        "https://example.com/a/b?c=d",
        "'.a.b",
        "=",
        "$e[0]'",
        "settings.json",
        "é-ñ",
    ];
    let chip = crate::pane::is_copyable_command;
    let reflow = crate::pane::reflow_wrapped_copy;
    let mut rng = Rng::new(7);
    let (mut checked, mut short_rows) = (0u32, 0u32);
    let (mut lone_words, mut full_rows, mut rule_rows) = (0u32, 0u32, 0u32);
    for _ in 0..300 {
        let mut cmd = VERBS[rng.below(VERBS.len())].to_string();
        for _ in 0..=rng.below(12) {
            cmd.push(' ');
            cmd.push_str(WORDS[rng.below(WORDS.len())]);
        }
        assert!(chip(&cmd), "the generator made a non-command: {cmd:?}");
        let elided = format!("{cmd} … --release");
        let longest = cmd.split(' ').map(|w| w.chars().count()).max().unwrap_or(1);
        for width in longest.max(8)..=140 {
            for margin in [0usize, 2] {
                let pad = " ".repeat(margin);
                let wrapped = |line: &str| {
                    let rows = word_wrap(line, width);
                    let text = rows
                        .iter()
                        .map(|r| format!("{pad}{r}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    (text, rows)
                };
                let (text, rows) = wrapped(&cmd);
                let short = |r: &String| r.chars().count() * 2 < width;
                if rows.len() > 1 && short(&rows[0]) && !rows[0].contains(' ') {
                    lone_words += 1;
                    continue;
                }
                let len = |w: Option<&str>| w.map_or(0, |w| w.chars().count());
                if rows.windows(2).any(|r| {
                    r[0].chars().count() == width
                        && len(r[0].split(' ').next_back()) + len(r[1].split(' ').next()) > width
                }) {
                    full_rows += 1;
                    continue;
                }
                if rows.iter().any(|r| crate::doc::is_structural(r)) {
                    rule_rows += 1;
                    continue;
                }
                short_rows += u32::from(rows[..rows.len() - 1].iter().any(short));
                let back = reflow(&text, width + margin);
                assert_eq!(
                    back.trim_start(),
                    cmd,
                    "width {width}, margin {margin}: {text:?}"
                );
                assert!(chip(&back), "lost its chip at width {width}: {back:?}");
                let (text, _) = wrapped(&elided);
                assert!(
                    !chip(&reflow(&text, width + margin)),
                    "an elided command earned a chip at width {width}"
                );
                checked += 1;
            }
        }
    }
    eprintln!(
        "copy relation: {checked} wrappings held, {short_rows} of them with a row under half full; set aside {lone_words} that open with a word alone, {full_rows} with a full row that may be a cut word and {rule_rows} with a row that reads as a rule"
    );
    assert!(short_rows > 500, "few short rows: {short_rows}");
    assert!(
        checked > 10_000,
        "the relation was barely exercised: {checked}"
    );
}

/// The reader's promise for an agent's pane (#1608): a line the terminal cut at
/// the last column comes back letter for letter, wherever the cut fell and
/// whatever margin the pane has. A blank row stands between the lines, so nothing
/// here is left to the width guess.
#[test]
fn a_line_the_terminal_cut_reads_back_exactly() {
    use crate::doc::{DocLine, Document, GridRow};
    let mut rng = Rng::new(1608);
    let mut cuts = 0u32;
    for _ in 0..5_000 {
        let cols = 4 + rng.below(60);
        let margin = rng.below(4);
        let mut rows = Vec::new();
        let mut want = Vec::new();
        for _ in 0..=rng.below(4) {
            let mut text = String::from("x");
            for _ in 0..rng.below(4 * cols) {
                text.push(b"ab/-. "[rng.below(6)] as char);
            }
            let text = text.trim_end();
            let drawn: Vec<char> = format!("{}{text}", " ".repeat(margin)).chars().collect();
            let pieces: Vec<&[char]> = drawn.chunks(cols).collect();
            for (i, piece) in pieces.iter().enumerate() {
                let wrapped = i + 1 < pieces.len();
                cuts += u32::from(wrapped);
                let piece: String = piece.iter().collect();
                let line = DocLine::new(format!("{piece:cols$}"), Vec::new());
                rows.push(GridRow { line, wrapped });
            }
            rows.push(GridRow::default());
            want.extend([text.to_string(), String::new()]);
        }
        let doc = Document::from_grid_rows(&rows, cols);
        let got: Vec<&str> = doc.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(got, want, "{cols} columns, margin {margin}");
    }
    assert!(cuts > 10_000, "few cuts: {cuts}");
}

/// Found on 2026-12-14, fixed for #1573: a row filled to the last column at a
/// word boundary was glued to the next without its space.
#[test]
fn found_a_word_wrap_that_fills_its_row_loses_its_space() {
    assert_eq!(
        crate::pane::reflow_wrapped_copy("git log --oneline\nstatus", 17),
        "git log --oneline status"
    );
}

/// Found on 2026-12-14, fixed for #1574: a command whose wrapped tail is a short
/// run of punctuation read as a rule, and copied as two lines.
#[test]
fn found_a_wrapped_command_whose_last_row_reads_as_a_rule_splits() {
    let cmd = "cargo > > log -C '.a.b --oneline -- /home/me/Work/repo -- =";
    let wrapped = "cargo > > log -C '.a.b --oneline -- /home/me/Work/repo\n-- =";
    assert_eq!(crate::pane::reflow_wrapped_copy(wrapped, 55), cmd);
}
