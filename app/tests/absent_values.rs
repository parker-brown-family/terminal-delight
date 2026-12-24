//! A JSON number that was never sent is not zero.
//!
//! House doctrine (machine-wide `AGENTS.md`, "Unknown is not zero"): a value
//! nobody measured must not be filled in by a default, because everything
//! downstream inherits a confident wrong number. The shape that keeps doing it
//! in this crate is one expression: a number read out of a JSON document and
//! defaulted to zero when the key is missing,
//!
//! ```text
//! v.get("percent").and_then(Value::as_f64).unwrap_or(0.0)
//! ```
//!
//! which is how a usage limit with no `percent` came to be drawn as an
//! untouched allowance (`usage.rs`, December 2026 audit).
//!
//! Why a scan and not the compiler: the collapse is a legal expression on a
//! `serde_json::Value`, and no type or clippy lint can tell a measurement from
//! an argument default. So this is the "one exact, simple pattern" a source
//! scan stays acceptable for (`docs/agents/tests-and-gates.md`, source scans).
//!
//! **What it matches**, after deleting every whitespace character so a call
//! chain split across lines still matches: `as_u64)`, `as_i64)` or `as_f64)`
//! immediately followed by `.unwrap_or(<zero>)` (`0`, `0.0`, `0.`, or a zero
//! with a numeric suffix) or `.unwrap_or_default()`. It reads every `.rs` file
//! under `src/`, found by walking the directory, cut at the first
//! `#[cfg(test)]` + `mod tests` and with `//` line comments removed, so a test
//! fixture or a doc comment quoting the shape is not counted.
//!
//! **Allowed shapes** are the sites in [`ALLOWED`], each with the reason it is
//! harmless or the reason it is still here. The count per file is exact: a new
//! site fails, and so does fixing one without lowering its allowance, so the
//! list cannot drift into describing code that is gone. To keep a new site,
//! add it to the list with a reason a reviewer can check: "an argument whose
//! absence means zero", "tested for presence with `> 0`", and the like.
//!
//! **Not matched** (named so nobody believes otherwise): a zero default reached
//! through a helper closure that is not a `Value::as_*` (`.map(|x| x.as_u64()?)`),
//! a JSON boolean defaulted to `false` (the flag half of the doctrine: 39 sites,
//! most of them tool arguments where absent really does mean off), and every
//! `unwrap_or(0)` on something that is not JSON.
//!
//! Mutations exercised (December 2026, `burn/td-absent-values`, running the
//! compiled test binary against edited sources): a planted
//! `json!({}).get("n").and_then(serde_json::Value::as_u64)` + newline +
//! `.unwrap_or(0)` in `surface.rs` turned `no_unreviewed_json_number_defaults_to_zero`
//! red with `surface.rs: 1 found, 0 allowed`; the same line as a `//` comment
//! stayed green; merging the `usage.rs` fix without lowering its allowance
//! turned it red with `usage.rs: 3 found, 5 allowed`. The test-module cut and
//! the comment strip are also pinned by `the_matcher_takes_the_collapse_and_leaves_its_neighbours`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// file (relative to `src/`) → number of allowed sites, and why.
const ALLOWED: &[(&str, usize, &str)] = &[
    (
        "benchstore.rs",
        2,
        "a bench segment's `seq` and `pid`: this module's own writer (`to_json`) \
         always writes both, so absence means a record from before the field",
    ),
    (
        "cacheclock.rs",
        1,
        "a cache tier's token count, only ever tested with `> 0`: zero and absent \
         both mean that tier was not written",
    ),
    (
        "docview/cdp.rs",
        1,
        "a Chrome DevTools error's `code`, carried into an error message only",
    ),
    (
        "docview/snapshot.rs",
        1,
        "a dialog's measured `overflow`: absent stops the grow loop, which is the \
         conservative way to be wrong",
    ),
    (
        "mcp.rs",
        2,
        "`wait_seconds`, a tool argument whose absence means do not wait; and \
         `summarise_config`'s grade percents, read from a serialised \
         `GradeReport` whose every field is a non-optional number, so the \
         default is unreachable",
    ),
    (
        "plugins.rs",
        1,
        "a JSON-RPC error's `code`, carried into an error message only",
    ),
    (
        "usage.rs",
        3,
        "prompt, session and token counts: the record's own totals, one day's \
         tokens and one model's split. A collector that cannot count prompts \
         says so with `hasPromptStats` and the line is dropped; a count left \
         out without that flag still reads as zero. The limit and balance \
         sites this list was written for carry an `Option` since 2026-12-21",
    ),
    (
        "vitals.rs",
        1,
        "a turn's usage tokens: a turn whose summed context is zero is dropped as \
         a record with no measurement in it, and the other two parts are only \
         used beside a `> 40` or `> 0` filter",
    ),
];

const ZEROS: &[&str] = &["0", "0.0", "0.", "0u64", "0i64", "0u32", "0f64", "0.0f64"];

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let p = e.expect("a directory entry").path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Live code only: cut at the test module, drop `//` comments, delete every
/// whitespace character.
fn live_squeezed(text: &str) -> String {
    let live = match text.find("#[cfg(test)]\nmod tests") {
        Some(at) => &text[..at],
        None => text,
    };
    live.lines()
        .map(|l| match l.find("//") {
            // A `//` inside a string literal (a URL) would cut real code; the
            // pattern never contains one, and a cut line can only lose a match,
            // never invent one, so the guard errs towards quiet there.
            Some(at) => &l[..at],
            None => l,
        })
        .flat_map(|l| l.chars())
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn count_collapses(squeezed: &str) -> usize {
    let mut n = 0;
    for head in ["as_u64)", "as_i64)", "as_f64)"] {
        let mut from = 0;
        while let Some(i) = squeezed[from..].find(head) {
            let rest = &squeezed[from + i + head.len()..];
            if rest.starts_with(".unwrap_or_default()") {
                n += 1;
            } else if let Some(arg) = rest.strip_prefix(".unwrap_or(") {
                if let Some(close) = arg.find(')') {
                    if ZEROS.contains(&&arg[..close]) {
                        n += 1;
                    }
                }
            }
            from += i + head.len();
        }
    }
    n
}

fn tree_counts() -> BTreeMap<String, usize> {
    let root = src_dir();
    let mut files = vec![];
    rust_files(&root, &mut files);
    let mut out = BTreeMap::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        let n = count_collapses(&live_squeezed(&text));
        if n > 0 {
            let rel = f
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            out.insert(rel, n);
        }
    }
    out
}

#[test]
fn no_unreviewed_json_number_defaults_to_zero() {
    let found = tree_counts();
    let allowed: BTreeMap<String, usize> = ALLOWED
        .iter()
        .map(|(f, n, _)| (f.to_string(), *n))
        .collect();
    let mut wrong = vec![];
    for (f, n) in &found {
        let a = allowed.get(f).copied().unwrap_or(0);
        if *n != a {
            wrong.push(format!("{f}: {n} found, {a} allowed"));
        }
    }
    for (f, a) in &allowed {
        if !found.contains_key(f) {
            wrong.push(format!(
                "{f}: 0 found, {a} allowed (lower or remove the allowance)"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "a JSON number defaulted to zero turns an absent measurement into a \
         confident zero. Carry an Option to the edge, drop the row, or add the \
         site to ALLOWED in tests/absent_values.rs with the reason it is \
         harmless:\n  {}",
        wrong.join("\n  ")
    );
}

/// The scan must find its own files: a walk that went quiet would pass.
#[test]
fn the_scan_reads_the_whole_source_tree() {
    let mut files = vec![];
    rust_files(&src_dir(), &mut files);
    assert!(files.len() > 150, "only {} source files found", files.len());
    for anchor in ["usage.rs", "vitals.rs", "mcp.rs", "docview/snapshot.rs"] {
        assert!(
            files.iter().any(|f| f.ends_with(anchor)),
            "{anchor} is not in the walk"
        );
    }
}

/// The matcher itself, on the shapes it claims and the ones it must not take.
#[test]
fn the_matcher_takes_the_collapse_and_leaves_its_neighbours() {
    let hit = |s: &str| count_collapses(&live_squeezed(s));
    assert_eq!(hit("v.get(\"n\").and_then(Value::as_u64).unwrap_or(0)"), 1);
    assert_eq!(
        hit("x.and_then(Value::as_f64)\n    .unwrap_or(0.0) as f32"),
        1
    );
    assert_eq!(hit("x.and_then(Value::as_i64).unwrap_or_default()"), 1);
    assert_eq!(
        hit("x.and_then(Value::as_u64).unwrap_or(7)"),
        0,
        "a non-zero default"
    );
    assert_eq!(hit("x.and_then(Value::as_u64).unwrap_or(0x10)"), 0);
    assert_eq!(hit("x.and_then(Value::as_u64)?"), 0, "absence propagated");
    assert_eq!(
        hit("// x.and_then(Value::as_u64).unwrap_or(0)"),
        0,
        "a comment"
    );
    assert_eq!(
        hit("fn f() {}\n#[cfg(test)]\nmod tests {\n x.and_then(Value::as_u64).unwrap_or(0)\n}"),
        0,
        "inside the test module"
    );
}
