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
//! A cell too narrow for its link wraps it, and then the rows below the first
//! hold later pieces of it (#1662). A click on a piece opens the link of the row
//! the piece belongs to, and only a link that holds every piece drawn, in order:
//!
//! ```text
//!   │ X copy │ file:///home/you/project/a-long-na…   the start
//!   │        │ me-that-wrapped/film.mp4          …   its end: the row had room
//! ```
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
    /// The pieces of it the rows below hold, where its cell wrapped it. What
    /// stands below can also be the next words of the cell.
    later: Vec<Piece>,
    /// Whether the click was on one of those pieces. Then only a link that holds
    /// them answers.
    pub on_piece: bool,
    /// Columns of the drawn link, its `…` included.
    start: usize,
    end: usize,
}

/// A later piece of a link its cell wrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Piece {
    text: String,
    /// Whether the row was cut inside it. One that was not had room to spare, so
    /// it is the link's end.
    cut: bool,
}

impl CutRow {
    /// Whether this is the first row of its link. A piece can open with a `/` and
    /// look like a path, but the cells beside it are empty.
    fn begins_a_row(&self) -> bool {
        !self.label.is_empty() || self.prefix.contains("://")
    }

    fn held_by(&self, link: &str) -> bool {
        holds(link, self.prefix.len(), &self.later)
    }
}

/// Whether `link` holds the pieces after its first `from` letters, in order. A
/// `…` can stand over nothing but the space beside the cell's edge.
fn holds(link: &str, from: usize, pieces: &[Piece]) -> bool {
    let mut rest = link.get(from..).unwrap_or("");
    for piece in pieces {
        if !piece.cut {
            return rest.ends_with(&piece.text);
        }
        match rest.find(&piece.text) {
            Some(at) => rest = &rest[at + piece.text.len()..],
            None => return false,
        }
    }
    true
}

/// The piece of a wrapped link that opens at `start` on a table's row, and the
/// column it ends before. `None` where that row holds something else there.
fn piece_at(row: &[char], start: usize) -> Option<(Piece, usize)> {
    let opens = row
        .get(start)
        .is_some_and(|c| !c.is_whitespace() && *c != CUT)
        && row[..start].last().is_some_and(|c| c.is_whitespace());
    if !opens || !is_cell_row(row) {
        return None;
    }
    let end = (start..row.len())
        .find(|i| row[*i].is_whitespace())
        .unwrap_or(row.len());
    let cut = row[end - 1] == CUT;
    // A word after it on the row, or a cell rule, is a cell that was not cut here.
    let alone = row[end..].iter().all(|c| c.is_whitespace() || *c == CUT);
    let text: String = row[start..end - usize::from(cut)]
        .iter()
        .filter(|c| **c != '\0')
        .collect();
    (alone && !text.contains(CUT)).then_some((Piece { text, cut }, end))
}

/// The pieces of the link at `start` on grid row `at` that the rows below hold.
fn pieces_below(grid: &[Vec<char>], at: usize, start: usize) -> Vec<Piece> {
    let mut pieces = Vec::new();
    for row in &grid[at + 1..] {
        let Some((piece, _)) = piece_at(row, start) else {
            break;
        };
        let last = !piece.cut;
        if cut_row(row).is_some_and(|c| c.begins_a_row()) {
            break;
        }
        pieces.push(piece);
        if last {
            break;
        }
    }
    pieces
}

/// The row a clicked piece belongs to: the nearest above whose cut link opens in
/// the same column, with nothing but its pieces between.
fn start_of(grid: &[Vec<char>], vrow: usize, vcol: usize) -> Option<usize> {
    let row = grid.get(vrow)?;
    let at = vcol.min(row.len().checked_sub(1)?);
    if row[at].is_whitespace() {
        return None;
    }
    let start = (0..=at)
        .rev()
        .find(|i| *i == 0 || row[i - 1].is_whitespace())?;
    let (_, end) = piece_at(row, start)?;
    if vcol >= end {
        return None;
    }
    for above in (0..vrow).rev() {
        if let Some(c) = cut_row(&grid[above]) {
            if c.start == start
                && (c.begins_a_row() || above == 0 || !is_cell_row(&grid[above - 1]))
            {
                let pieces = pieces_below(grid, above, start).len();
                return (c.table && above + pieces >= vrow).then_some(above);
            }
        }
        piece_at(&grid[above], start).filter(|(p, _)| p.cut)?;
    }
    None
}

/// Whether a row is one of a table's cells, and not a rule or anything else.
fn is_cell_row(row: &[char]) -> bool {
    row.iter()
        .find(|c| !c.is_whitespace())
        .is_some_and(|c| matches!(c, '│' | '┃' | '|'))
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
        table: is_cell_row(row),
        label: squash(&before),
        prefix,
        later: Vec::new(),
        on_piece: false,
        start,
        end,
    })
}

/// The cut links around grid row `vrow`, and which of them column `vcol` is
/// on. `None` when the click is not on a cut link.
///
/// A table's rows stand between rules, so its neighbours are looked for across
/// rows that hold no cut link, for as long as the rows look like a table's.
///
/// A click on a later piece of a wrapped link is a click on the row it began on.
pub fn cut_rows(grid: &[Vec<char>], vrow: usize, vcol: usize) -> Option<(Vec<CutRow>, usize)> {
    let read = |at: usize| {
        let mut row = cut_row(grid.get(at)?)?;
        if row.table {
            row.later = pieces_below(grid, at, row.start);
        }
        Some(row)
    };
    let on_start = read(vrow).filter(|c| (c.start..c.end).contains(&vcol));
    let began = on_start
        .as_ref()
        .is_none_or(|c| !c.begins_a_row())
        .then(|| start_of(grid, vrow, vcol))
        .flatten();
    let (here, vrow, on_piece) = match began {
        Some(at) => (read(at)?, at, true),
        None => (on_start?, vrow, false),
    };
    let here = CutRow { on_piece, ..here };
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
/// is a label the cell wrapped. Each link once. Of those, the ones that hold the
/// pieces drawn below the row; the rest count only for a click that was not on a
/// piece, since what is below may be other words.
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
    let found = if same.is_empty() { begins } else { same };
    let whole: Vec<&str> = found.iter().copied().filter(|l| row.held_by(l)).collect();
    if whole.is_empty() && !row.on_piece {
        found
    } else {
        whole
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
    only.filter(|link| !row.on_piece || row.held_by(link))
        .map(str::to_string)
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

    /// Issue #1662: a link its cell wrapped, in both the shapes a narrower pane
    /// cuts it to, and one of three rows. Every row opens it.
    #[test]
    fn every_row_of_a_wrapped_link_opens_it() {
        let link = "file:///home/you/project/a-long-name-that-wrapped/film.mp4";
        let said = [format!("| X copy | {link} |")];
        for rows in [
            &[
                "  │ X copy   │ file:///home/you/project/a-long-na…",
                "  │          │ me-that-wrapped/film.mp4          …",
            ][..],
            &[
                "  │ X copy   │ file:///home/you/project/a…",
                "  │          │ me-that-wrapped/film.mp4 …",
            ],
            &[
                "  │ X copy   │ file:///hom…",
                "  │          │ project/a-l…",
                "  │          │ apped/film.…",
            ],
        ] {
            for row in 0..rows.len() {
                for col in [15, 20, 26] {
                    let (cut, at) = cut_rows(&grid(rows), row, col).expect("a cut link");
                    assert_eq!(whole(&cut, at, &said).as_deref(), Some(link), "{rows:?}");
                }
            }
        }
    }

    /// Words below a cut link are not a piece of it, and do not stop the link
    /// itself from opening.
    #[test]
    fn words_below_a_cut_link_do_not_open_it() {
        let link = "file:///home/you/project/film.mp4";
        let said = [format!("| X copy | {link} and its notes |")];
        // And with a link beside it that begins the same way.
        let two = [format!(
            "{}\n| Y copy | file:///home/you/project/b.mp4 |",
            said[0]
        )];
        for below in [
            "and its notes      …",
            "notes              …",
            "film.mp4 it        …",
        ] {
            let g = grid(&[
                "  │ X copy   │ file:///home/you/p…",
                &format!("  │          │ {below}"),
            ]);
            for said in [&said, &two] {
                let open = |row, col| {
                    let (rows, at) = cut_rows(&g, row, col)?;
                    whole(&rows, at, said)
                };
                assert_eq!(open(0, 20).as_deref(), Some(link), "{below}");
                assert_eq!(open(1, 16), None, "{below}");
            }
        }
        // The next row of the table, with no rule between.
        let g = grid(&[
            "  │ X copy   │ file:///home/you/p…",
            "  │ Site     │ https://a.test/b  …",
        ]);
        assert!(cut_rows(&g, 1, 16).is_none_or(|(rows, at)| whole(&rows, at, &said).is_none()));
    }

    /// Random tables, wrapped and then cut as a narrowed pane cuts them. Wherever
    /// a person clicks on a link, it opens that link or none, and with a label of
    /// its own it always opens.
    #[test]
    fn a_click_on_a_wrapped_link_never_opens_another() {
        let mut rng = crate::fuzz::Rng::new(1662);
        let (mut first, mut later, mut none) = (0u32, 0u32, 0u32);
        for _ in 0..4_000 {
            let wide = 12 + rng.below(50);
            let shown = 10 + rng.below(wide - 9);
            let count = 1 + rng.below(4);
            let same_label = rng.below(4) == 0;
            let mut before = String::new();
            let (mut g, mut said, mut links) = (Vec::new(), String::new(), Vec::new());
            for n in 0..count {
                let label = if same_label {
                    "Log".into()
                } else {
                    format!("No {n}")
                };
                // Half of them go on from the start of the link above.
                let mut link = String::from("file:///");
                if rng.below(2) == 0 {
                    let keep = rng.below(before.len() + 1).max(link.len());
                    link = before.get(..keep).unwrap_or(&link).to_string();
                }
                for _ in 0..wide + rng.below(2 * wide) {
                    link.push(b"aab/-."[rng.below(6)] as char);
                }
                link.push('z');
                before.clone_from(&link);
                said.push_str(&format!("| {label} | {link} |\n"));
                let letters: Vec<char> = link.chars().collect();
                for (i, part) in letters.chunks(wide).enumerate() {
                    let label = if i == 0 { label.as_str() } else { "" };
                    let cell: String = part.iter().collect();
                    let row = format!("  │ {label:6} │ {cell:wide$} │");
                    let mut row: Vec<char> = row.chars().take(13 + shown).collect();
                    row.push('…');
                    g.push(row);
                    links.push(Some((link.clone(), i, part.len().min(shown))));
                }
                g.push("  ├────────┼────────…".chars().collect());
                links.push(None);
            }
            let said = [said];
            for (at, drawn) in links.iter().enumerate() {
                let Some((link, i, len)) = drawn else {
                    continue;
                };
                let got = cut_rows(&g, at, 13 + rng.below(*len))
                    .and_then(|(rows, n)| whole(&rows, n, &said));
                match &got {
                    Some(got) => assert_eq!(got, link, "{g:?}"),
                    None => assert!(same_label, "row {at} opens nothing: {g:?}\n{said:?}"),
                }
                match (got, i) {
                    (None, _) => none += 1,
                    (_, 0) => first += 1,
                    _ => later += 1,
                }
            }
        }
        assert!(
            first > 5_000 && later > 5_000 && none > 50,
            "{first} {later} {none}"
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
