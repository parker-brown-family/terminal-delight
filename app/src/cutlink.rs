//! A link the agent cut short with `…`, and the whole one it was cut from.
//!
//! Claude Code lays a reply out for the width it had. Narrow the pane and the
//! newest reply keeps its old layout: every row of its table is chopped at the
//! new edge and ends in `…`, so the `Link` column reads
//! `file:///home/parker/Work/cinema-deligh…`. That text names no file, and
//! nothing on the screen holds the rest. The agent's transcript does.
//!
//! ```text
//!   │ Full-size film         │ file:///home/parker/Work/cinema-deligh…
//!     └──── label ────┘        └──────────── prefix ──────────────┘
//!                      │                        │
//!                      ▼                        ▼
//!   | Full-size film | file:///home/parker/Work/cinema-delight/out/curved.mp4 |
//! ```
//!
//! A prefix alone is not enough: the three links of one table are often cut
//! back to the same thirty characters. So a row is matched by what stands
//! before its link as well, and the reply is the one that matches the most of
//! the rows cut beside it. Where that leaves two different answers there is no
//! answer: opening the wrong file is worse than saying the link is cut.
//!
//! Pure, as [`crate::handover`] is: the pane reads the grid and the file.

use serde_json::Value;

/// The mark a program leaves where it cut a row.
const CUT: char = '…';

/// The least of a link worth completing: below this a prefix is a scheme and
/// little else.
const LEAST: usize = 9;

/// One row of the screen whose link was cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutRow {
    /// What stands before the link on its row, squashed by [`squash`].
    label: String,
    /// Whether the row is a table's: it opens with a cell rule.
    table: bool,
    /// The link as far as it was drawn, without its `…`.
    pub prefix: String,
    /// Columns of the drawn link, its `…` included.
    start: usize,
    end: usize,
}

/// Whether a link's text is one that was cut.
pub fn is_cut(link: &str) -> bool {
    link.ends_with(CUT)
}

/// The cut link on one row of the grid, if it has one.
fn cut_row(row: &[char]) -> Option<CutRow> {
    let end = row.iter().rposition(|c| *c == CUT)? + 1;
    // A `…` in the middle of a word is the text's own.
    if row.get(end).is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let mut start = end - 1;
    while start > 0 && !row[start - 1].is_whitespace() {
        start -= 1;
    }
    while start < end && matches!(row[start], '<' | '(' | '[' | '`' | '"' | '\'') {
        start += 1;
    }
    let prefix: String = row[start..end - 1].iter().filter(|c| **c != '\0').collect();
    let linkish = ["file://", "https://", "http://", "/", "~/"]
        .iter()
        .any(|s| prefix.starts_with(s));
    if !linkish || prefix.chars().count() < LEAST || prefix.contains(CUT) {
        return None;
    }
    let before: String = row[..start].iter().collect();
    Some(CutRow {
        table: before.trim_start().starts_with(['│', '┃', '|']),
        label: squash(&before),
        prefix,
        start,
        end,
    })
}

/// The cut links around grid row `vrow`, and which of them column `vcol` is
/// on. `None` when the click is not on a cut link.
///
/// A table's rows stand between rules, so its neighbours are looked for across
/// rows that hold no cut link, for as long as the rows look like a table's.
pub fn cut_rows(grid: &[Vec<char>], vrow: usize, vcol: usize) -> Option<(Vec<CutRow>, usize)> {
    let here = cut_row(grid.get(vrow)?).filter(|c| (c.start..c.end).contains(&vcol))?;
    if !here.table {
        return Some((vec![here], 0));
    }
    let tabled = |r: &&Vec<char>| {
        r.iter()
            .find(|c| !c.is_whitespace())
            .is_some_and(|c| matches!(c, '│' | '┃' | '|' | '├' | '┣'))
    };
    let mut rows: Vec<CutRow> = grid[..vrow]
        .iter()
        .rev()
        .take_while(tabled)
        .filter_map(|r| cut_row(r))
        .collect();
    rows.reverse();
    let clicked = rows.len();
    rows.push(here);
    rows.extend(
        grid[vrow + 1..]
            .iter()
            .take_while(tabled)
            .filter_map(|r| cut_row(r)),
    );
    Some((rows, clicked))
}

/// Text with everything a renderer adds or takes away gone: space, the second
/// cell of a double-width letter, cell rules and Markdown's marks. The screen's row and the source's line then compare.
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    c,
                    '\0' | '│'
                        | '┃'
                        | '|'
                        | '*'
                        | '_'
                        | '`'
                        | '\\'
                        | '['
                        | ']'
                        | '('
                        | ')'
                        | '<'
                        | '>'
                )
        })
        .collect()
}

/// Every link in `line` that starts with `prefix`, with the text before it.
fn links_from<'a>(line: &'a str, prefix: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    line.match_indices(prefix).filter_map(move |(at, _)| {
        // The prefix has to start where a link starts, so `/home/…` is not
        // found inside `file:///home/…`.
        let opens = line[..at].chars().next_back().is_none_or(|c| {
            c.is_whitespace() || matches!(c, '|' | '<' | '(' | '[' | '`' | '"' | '\'' | '*')
        });
        let rest = &line[at..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '|' | '<' | '>' | '`' | '"' | ')'))
            .unwrap_or(rest.len());
        let link = rest[..end].trim_end_matches(['.', ',', ';', ':', '*', '\'', ']']);
        (opens && link.len() >= prefix.len()).then_some((&line[..at], link))
    })
}

/// The links of `reply` that `row` may have been cut from: those on a line
/// whose text before the link is the row's, else those it only begins, which
/// is a label the cell wrapped. Each link once.
fn sources<'a>(row: &'a CutRow, reply: &'a str) -> Vec<&'a str> {
    let (mut same, mut begins) = (Vec::new(), Vec::new());
    for line in reply.lines() {
        for (before, link) in links_from(line, &row.prefix) {
            let before = squash(before);
            let found = if before == row.label {
                &mut same
            } else if !row.label.is_empty() && before.starts_with(&row.label) {
                &mut begins
            } else {
                continue;
            };
            if !found.contains(&link) {
                found.push(link);
            }
        }
    }
    if same.is_empty() {
        begins
    } else {
        same
    }
}

/// The whole link the clicked row was cut from, out of the agent's replies,
/// oldest first. `None` when they do not name exactly one.
pub fn whole(rows: &[CutRow], clicked: usize, replies: &[String]) -> Option<String> {
    let row = rows.get(clicked)?;
    if row.table {
        let mut best: Option<(usize, Vec<&str>)> = None;
        // Newest first, so of two replies that match as well the newer wins.
        for reply in replies.iter().rev() {
            let links = sources(row, reply);
            if links.is_empty() {
                continue;
            }
            let score = rows
                .iter()
                .filter(|r| !sources(r, reply).is_empty())
                .count();
            if best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((score, links));
            }
        }
        if let Some((_, links)) = best {
            return match links[..] {
                [one] => Some(one.to_string()),
                _ => None,
            };
        }
    }
    // Nothing to match but the link itself: taken only when everything the
    // agent said names one link that begins this way.
    let mut only: Option<&str> = None;
    for line in replies.iter().flat_map(|r| r.lines()) {
        for (_, link) in links_from(line, &row.prefix) {
            match only {
                Some(seen) if seen != link => return None,
                _ => only = Some(link),
            }
        }
    }
    only.map(str::to_string)
}

/// The agent's replies in a transcript's text, oldest first.
pub fn replies(body: &str) -> Vec<String> {
    body.lines()
        .filter(|l| l.contains("\"assistant\""))
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v.get("type").and_then(Value::as_str) == Some("assistant"))
        .flat_map(|v| {
            crate::derive::content_blocks(&v)
                .into_iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR: &str = "file:///home/parker/Work/cinema-delight";

    /// The reply of 2026-12-22, whose three links were cut back to the same
    /// text.
    fn reply() -> String {
        format!(
            "Links\n\n| What | Link |\n|---|---|\n\
             | X copy, new song | {DIR}/out/four/for-x.mp4 |\n\
             | **Full-size film** | {DIR}/out/four/curved.mp4 |\n\
             | Review page, for notes | {DIR}/reports/finished.html |\n"
        )
    }

    fn grid(rows: &[&str]) -> Vec<Vec<char>> {
        rows.iter().map(|r| r.chars().collect()).collect()
    }

    fn screen() -> Vec<Vec<char>> {
        grid(&[
            "  ┌────────────────────────┬─────────────────────────────────…",
            "  │          What          │                                 …",
            "  ├────────────────────────┼─────────────────────────────────…",
            "  │ X copy, new song       │ file:///home/parker/Work/cinema-…",
            "  ├────────────────────────┼─────────────────────────────────…",
            "  │ Full-size film         │ file:///home/parker/Work/cinema-…",
            "  ├────────────────────────┼─────────────────────────────────…",
            "  │ Review page, for notes │ file:///home/parker/Work/cinema-…",
            "  └────────────────────────┴─────────────────────────────────…",
        ])
    }

    fn click(grid: &[Vec<char>], row: usize, replies: &[String]) -> Option<String> {
        let (rows, at) = cut_rows(grid, row, 40)?;
        whole(&rows, at, replies)
    }

    /// Three rows cut to one prefix each open their own link.
    #[test]
    fn each_row_of_a_cut_table_finds_its_own_link() {
        let said = [reply()];
        let at = |row| click(&screen(), row, &said);
        assert_eq!(at(3), Some(format!("{DIR}/out/four/for-x.mp4")));
        assert_eq!(at(5), Some(format!("{DIR}/out/four/curved.mp4")));
        assert_eq!(at(7), Some(format!("{DIR}/reports/finished.html")));
        assert_eq!(at(4), None, "a rule is not a link");
    }

    /// Agents reuse a label every turn. The reply that matches the rows on the
    /// screen wins over a newer one that matches fewer; of equals, the newer.
    #[test]
    fn a_label_said_twice_is_read_from_the_reply_on_the_screen() {
        let newer = format!("| Full-size film | {DIR}/out/five/curved.mp4 |");
        let four = Some(format!("{DIR}/out/four/curved.mp4"));
        assert_eq!(click(&screen(), 5, &[reply(), newer.clone()]), four);
        let five = reply().replace("/four/", "/five/");
        assert_eq!(
            click(&screen(), 5, &[reply(), five]),
            Some(format!("{DIR}/out/five/curved.mp4"))
        );
    }

    /// Two rows of one reply with one label and one prefix cannot be told
    /// apart, and neither is opened.
    #[test]
    fn two_answers_are_no_answer() {
        let said = [format!("| Log | {DIR}/a.log |\n| Log | {DIR}/b.log |")];
        let g = grid(&["  │ Log                    │ file:///home/parker/Work/cinema-…"]);
        assert_eq!(click(&g, 0, &said), None);
        assert_eq!(click(&g, 0, &[]), None);
    }

    /// A label its cell wrapped is only the start of the source's.
    #[test]
    fn a_wrapped_label_still_names_its_row() {
        let g = grid(&["  │ Review page, for       │ file:///home/parker/Work/cinema-…"]);
        assert_eq!(
            click(&g, 0, &[reply()]),
            Some(format!("{DIR}/reports/finished.html"))
        );
    }

    /// Outside a table the prefix is all there is, so it has to be the only
    /// link that begins that way.
    #[test]
    fn a_cut_link_off_a_table_needs_to_be_the_only_one() {
        let g = grid(&["  See the pull request   at https://github.com/o/r/pu…"]);
        let one = "It is https://github.com/o/r/pull/15.".to_string();
        let two = "And https://github.com/o/r/pull/16.".to_string();
        assert_eq!(
            click(&g, 0, std::slice::from_ref(&one)),
            Some("https://github.com/o/r/pull/15".into())
        );
        assert_eq!(click(&g, 0, &[one, two]), None);
    }

    /// Cut exactly where it ended, a link is its own prefix.
    #[test]
    fn a_link_cut_at_its_last_letter_is_whole() {
        let said = ["| Film | file:///home/parker/a.mp4 |".to_string()];
        let g = grid(&["  │ Film                   │ file:///home/parker/a.mp4…"]);
        assert_eq!(
            click(&g, 0, &said),
            Some("file:///home/parker/a.mp4".into())
        );
    }

    /// Text that only holds a `…` is not a cut link.
    #[test]
    fn an_ellipsis_that_cuts_no_link_is_left_alone() {
        for row in [
            "  │ Writing                │ and then it went on to say so    …",
            "  │ Elided                 │ file:///tmp/…/whole.html and more ",
            "  │ Scheme                 │ file://…                          ",
        ] {
            assert_eq!(cut_rows(&grid(&[row]), 0, 32), None, "{row}");
        }
        let g = screen();
        assert_eq!(cut_rows(&g, 5, 6), None, "the label is not the link");
    }

    /// Only what the agent said counts, not a prompt or a tool's output.
    #[test]
    fn replies_are_the_agents_own_words() {
        let line = |who: &str, text: &str| {
            serde_json::json!({ "type": who, "message": { "content": [
                { "type": "text", "text": text }] } })
            .to_string()
        };
        let body = [
            "half a line\"assistant\"".to_string(),
            line("user", "say \"assistant\""),
            line("assistant", "one"),
            line("assistant", "two"),
        ]
        .join("\n");
        assert_eq!(replies(&body), ["one", "two"]);
    }
}
