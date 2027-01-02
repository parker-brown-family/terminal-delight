//! The reader's document model — the seam between *what the text is* and *how a
//! surface lays it out*.
//!
//! # Why this module exists
//!
//! The FOCUS reader used to render a **rendering**. The pane chops logical text
//! into fixed-width grid rows, pads every cell, and forgets which breaks were real
//! — then the reader tried to reverse-engineer the original out of that grid. Every
//! recovery step was a guess (was this break width-induced? is this row a code
//! fence? is that indent structure or a margin?), each new guess existed to patch
//! the previous one's misfire, and content that never reached the screen could not
//! be shown at all.
//!
//! The rule this module enforces is: **render from the source, not from another
//! rendering.** The pane and the reader are two *views* of one [`Document`], and
//! neither is derived from the other's layout decisions.
//!
//! # The three pieces
//!
//! - [`Document`] — WHAT the text is. Logical lines, real breaks only. No columns,
//!   no rows, no wrapping. A surface-independent snapshot.
//! - [`DocumentSource`] — WHERE it comes from. Implemented for a terminal pane
//!   today (viewport plus scrollback); an agent's own transcript is the natural
//!   second implementation, and needs none of the recovery below.
//! - [`layout`] — HOW it sits on one surface, at that surface's width. Pure, and
//!   it reports the document position behind every visual row so selection and copy
//!   keep working.
//!
//! # The quarantine
//!
//! [`Document::from_grid_rows`] is the ONLY place that guesses. When text arrives
//! already chopped — because a TUI hard-wrapped its own output before it ever
//! reached the terminal — the original breaks are genuinely gone and no
//! architecture recovers them. Recovery is therefore best-effort *by nature*, and
//! it is confined here rather than spread through the reader. A source that knows
//! its own structure bypasses it entirely.

use gpui::TextRun;

/// One logical line: real line breaks only, never a width chop. `runs` covers
/// `text` byte for byte.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DocLine {
    pub text: String,
    pub runs: Vec<TextRun>,
}

impl DocLine {
    pub fn new(text: String, runs: Vec<TextRun>) -> Self {
        Self { text, runs }
    }
}

/// The columns a letter fills on the glass: two for `日`, none for a mark drawn
/// over the letter before it.
pub fn letter_columns(c: char) -> usize {
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(1)
}

/// The columns `text` fills on the glass.
pub fn columns(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().map(letter_columns).sum()
    }
}

/// Which letter of `text` stands at `column`, or how many there are for a
/// column past the last.
pub fn letter_at(text: &str, column: usize) -> usize {
    let mut at = 0;
    for (i, c) in text.chars().enumerate() {
        at += letter_columns(c);
        if column < at {
            return i;
        }
    }
    text.chars().count()
}

/// Whether a line can be broken before `c` with no space there: Chinese and
/// Japanese are written without spaces and wrap between any two letters.
/// Korean puts spaces between words and wraps at them.
fn breaks_anywhere(c: char) -> bool {
    matches!(c,
        '\u{3000}'..='\u{30ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff00}'..='\u{ff60}'
        | '\u{20000}'..='\u{3ffff}')
}

/// An ordered run of logical lines — the reader's coordinate space. A position is
/// `(line index, char offset)`, which is stable regardless of the width any
/// surface happens to lay it out at.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Document {
    pub lines: Vec<DocLine>,
}

/// How much of a source's backlog a surface wants. A reader shrinking its glyphs
/// needs proportionally more lines to stay full, so it asks for what it can show
/// rather than accepting whatever one screenful happens to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowBudget {
    /// Maximum logical lines to return, counting back from the newest.
    pub lines: usize,
}

impl RowBudget {
    /// Everything the source retains — for a terminal, the whole scrollback.
    /// Sources clamp to what actually exists, so "all" is a request, not a claim.
    /// (A bounded constructor existed briefly; the mirror's move to full-history
    /// documents left it with no caller, so it went. Reintroduce it as `of()` if
    /// a surface ever wants less than everything.)
    pub fn all() -> Self {
        Self { lines: usize::MAX }
    }
}

/// Anything that can produce a [`Document`]. The reader talks to this, never to a
/// grid — which is what stops pane-width quirks becoming reader bugs.
pub trait DocumentSource {
    fn document(&self, budget: RowBudget) -> Document;
}

/// One grid row as the reader reads it: its text and styles, and whether the
/// terminal soft-wrapped it — carried it on to the next row because it ran out of
/// columns. The terminal sets that flag itself, so it is a fact about the row
/// rather than something guessed from how full the row looks.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GridRow {
    pub line: DocLine,
    pub wrapped: bool,
}

impl Document {
    /// Logical lines from rows that kept the terminal's own soft-wrap flag —
    /// **no guessing**, which is what a shell's output needs.
    ///
    /// A wrapped row carries straight on into the next, exactly as the terminal
    /// broke it, with its trailing spaces kept: a wrap that lands on a space is
    /// real text. Every other row ends its line, with the grid's space padding
    /// trimmed. A program that broke its own lines (`ls -C`, a TUI) wrote real
    /// line ends, and they stay; [`Self::from_grid_rows`] is the guess for those,
    /// and only an agent's screen still uses it.
    pub fn from_wrapped_rows<'a>(rows: impl IntoIterator<Item = &'a GridRow>) -> Document {
        let mut lines = Vec::new();
        let mut open: Option<DocLine> = None;
        for row in rows {
            let piece = if row.wrapped {
                row.line.clone()
            } else {
                let keep = row.line.text.trim_end_matches(' ').len();
                DocLine::new(
                    row.line.text[..keep].to_string(),
                    slice_runs(&row.line.runs, 0, keep),
                )
            };
            let line = match open.take() {
                Some(mut acc) => {
                    acc.text.push_str(&piece.text);
                    acc.runs.extend(piece.runs);
                    acc
                }
                None => piece,
            };
            if row.wrapped {
                open = Some(line);
            } else {
                lines.push(line);
            }
        }
        // The last row can still be wrapped: a line being typed past the edge.
        lines.extend(open);
        Document { lines }
    }

    /// Recover logical lines from grid rows — **the one place that guesses.**
    ///
    /// `src_cols` is the width the rows were chopped at. Rows arrive space-padded
    /// (a grid row is always full width) so padding is trimmed first: leave it on
    /// and every row reads as full to the width test below, gluing the whole screen
    /// into one line.
    ///
    /// Then the COMMON left indent is stripped before structure is judged.
    /// [`wrap_join`] refuses to merge an indented row, because an indented row is
    /// normally a code block or a list continuation — but a TUI agent indents its
    /// *entire* transcript, so every row trips that guard and nothing joins. A
    /// margin shared by every row is not structure, it is a margin. Removing it
    /// restores the guard to what it is for: rows indented *relative to their
    /// neighbours*. A block with no shared margin dedents by zero and is untouched.
    ///
    /// Where the terminal itself wrapped a row, nothing is guessed: that row and
    /// the next are one line, joined as they stand (#1608). An agent wraps most of
    /// its own rows, but Codex leaves a row holding only a link for the terminal to
    /// wrap. Such a pair keeps the spaces at the cut, and the row after the cut has
    /// no margin of its own to strip.
    pub fn from_grid_rows<'a>(
        rows: impl IntoIterator<Item = &'a GridRow>,
        src_cols: usize,
    ) -> Document {
        // Each row, and whether the terminal wrapped the one above into it.
        let mut above_wrapped = false;
        let trimmed: Vec<(DocLine, bool)> = rows
            .into_iter()
            .map(|row| {
                let continues = std::mem::replace(&mut above_wrapped, row.wrapped);
                let l = &row.line;
                let keep = if row.wrapped {
                    l.text.len()
                } else {
                    l.text.trim_end_matches(' ').len()
                };
                let line = DocLine::new(l.text[..keep].to_string(), slice_runs(&l.runs, 0, keep));
                (line, continues)
            })
            .collect();
        let indent = trimmed
            .iter()
            .filter(|(l, continues)| !continues && !l.text.trim().is_empty())
            .map(|(l, _)| l.text.len() - l.text.trim_start_matches(' ').len())
            .min()
            .unwrap_or(0);
        let trimmed: Vec<(DocLine, bool)> = if indent == 0 {
            trimmed
        } else {
            trimmed
                .into_iter()
                .map(|(l, continues)| {
                    let cut = if continues {
                        0
                    } else {
                        indent.min(l.text.len())
                    };
                    let end = l.text.len();
                    let line =
                        DocLine::new(l.text[cut..].to_string(), slice_runs(&l.runs, cut, end));
                    (line, continues)
                })
                .collect()
        };
        // The width test must judge against the width text actually had once that
        // margin is gone, or a dedented full row reads as short of the edge.
        let src_cols = src_cols.saturating_sub(indent).max(1);

        let mut lines: Vec<DocLine> = Vec::with_capacity(trimmed.len());
        // The logical line under construction, plus the columns the last raw row
        // appended filled — the row the width test is applied against.
        let mut cur: Option<(DocLine, usize)> = None;
        for (i, (row, continues)) in trimmed.iter().enumerate() {
            let row_len = columns(&row.text);
            if *continues {
                if let Some((acc, prev_len)) = cur.as_mut() {
                    acc.text.push_str(&row.text);
                    acc.runs.extend(row.runs.iter().cloned());
                    // Judged against a width the margin has been taken from.
                    *prev_len = row_len.saturating_sub(indent);
                    continue;
                }
            }
            // A blank row ends a paragraph, unless the terminal wrapped it: then it
            // is spaces inside the line that goes on below.
            let goes_on = trimmed.get(i + 1).is_some_and(|(_, continues)| *continues);
            if row.text.trim().is_empty() && !goes_on {
                if let Some((line, _)) = cur.take() {
                    lines.push(line);
                }
                lines.push(row.clone());
                continue;
            }
            match cur.take() {
                None => cur = Some((row.clone(), row_len)),
                Some((mut acc, prev_len)) => {
                    match wrap_join(&acc.text, prev_len, &row.text, src_cols) {
                        WrapJoin::Break => {
                            lines.push(acc);
                            cur = Some((row.clone(), row_len));
                        }
                        join => {
                            if matches!(join, WrapJoin::Space) {
                                acc.text.push(' ');
                                // the inserted space wears the style it follows
                                match acc.runs.last_mut() {
                                    Some(last) => last.len += 1,
                                    None => acc.runs.extend(slice_runs(&row.runs, 0, 1)),
                                }
                            }
                            acc.text.push_str(&row.text);
                            acc.runs.extend(row.runs.iter().cloned());
                            cur = Some((acc, row_len));
                        }
                    }
                }
            }
        }
        if let Some((line, _)) = cur.take() {
            lines.push(line);
        }
        Document { lines }
    }
}

/// One laid-out visual row, plus where it came from in the [`Document`].
/// `doc_line` indexes `Document::lines`; `doc_col0` is the char offset within that
/// logical line. Selection and copy work in those coordinates, so they never see a
/// grid cell.
#[derive(Debug, Clone)]
pub struct VisualRow {
    pub text: String,
    pub runs: Vec<TextRun>,
    pub doc_line: usize,
    pub doc_col0: usize,
    /// How many letters this visual row holds (for clamping a click).
    pub cols: usize,
}

/// Lay a [`Document`] out at `fit_cols` columns per line. Pure and width-driven:
/// the same document at a narrower glyph yields more text per row, which is the
/// whole point — a smaller font must show MORE, not merely smaller.
pub fn layout(doc: &Document, fit_cols: usize) -> Vec<VisualRow> {
    let mut out = Vec::new();
    for (i, line) in doc.lines.iter().enumerate() {
        wrap_doc_line(i, &line.text, &line.runs, fit_cols, &mut out);
    }
    out
}

/// Break one logical line into visual rows at `fit_cols` columns, preferring a
/// word boundary and falling back to a hard cap so an over-long token still
/// cannot spill off the edge. A letter wider than the whole row gets a row.
fn wrap_doc_line(
    doc_line: usize,
    text: &str,
    runs: &[TextRun],
    fit_cols: usize,
    out: &mut Vec<VisualRow>,
) {
    let fit_cols = fit_cols.max(1);
    let keep = text.trim_end_matches(' ').len();
    let chars: Vec<(usize, char)> = text[..keep].char_indices().collect();
    let n = chars.len();
    if n == 0 {
        out.push(VisualRow {
            text: String::new(),
            runs: Vec::new(),
            doc_line,
            doc_col0: 0,
            cols: 0,
        });
        return;
    }
    let mut i = 0usize;
    while i < n {
        let mut filled = letter_columns(chars[i].1);
        let mut end = i + 1;
        while end < n && filled + letter_columns(chars[end].1) <= fit_cols {
            filled += letter_columns(chars[end].1);
            end += 1;
        }
        if end < n {
            if let Some(sp) = (i + 1..=end).rev().find(|&k| chars[k].1 == ' ') {
                end = sp;
            }
        }
        let byte_start = chars[i].0;
        let byte_end = if end < n { chars[end].0 } else { keep };
        out.push(VisualRow {
            text: text[byte_start..byte_end].to_string(),
            runs: slice_runs(runs, byte_start, byte_end),
            doc_line,
            doc_col0: i,
            cols: end - i,
        });
        i = end;
        while i < n && chars[i].1 == ' ' {
            i += 1; // swallow the break space(s) so the next row's head is a glyph
        }
    }
}

/// Slice the styled runs covering bytes `[start, end)`, clamping the two boundary
/// runs so styling follows the text it belongs to.
pub fn slice_runs(runs: &[TextRun], start: usize, end: usize) -> Vec<TextRun> {
    let mut out = Vec::new();
    let mut acc = 0usize;
    for r in runs {
        let (r0, r1) = (acc, acc + r.len);
        acc = r1;
        if r1 <= start {
            continue;
        }
        if r0 >= end {
            break;
        }
        let (s, e) = (r0.max(start), r1.min(end));
        if e > s {
            let mut nr = r.clone();
            nr.len = e - s;
            out.push(nr);
        }
    }
    out
}

/// True when a row begins with whitespace — an indented code/list continuation
/// that must never be merged into the row above.
pub fn starts_indented(s: &str) -> bool {
    matches!(s.chars().next(), Some(' ') | Some('\t'))
}

/// True when a row is *structure*, not flowing text: a code fence, or a rule /
/// box-drawing separator (≥60% of its ink is `─│┌┐…`, `-`, `=`, `·` or `•`).
/// Such rows bound a paragraph and are never rejoined.
///
/// A row whose rule ink is only ASCII `-` and `=` must also hold three of them
/// in a row (`---`, `===`, `-=-`). The short tail of a wrapped command, such as
/// `-- =` or `-- -q`, is mostly dashes too, but its dashes come in ones and twos
/// between spaces; read as a rule, it split one command into two lines. A row
/// with any `─│┌┐…`, `·` or `•` keeps the plain share test, because commands
/// never carry those.
pub fn is_structural(s: &str) -> bool {
    let t = s.trim();
    let n = t.chars().count();
    if n < 3 {
        return false;
    }
    if t.starts_with("```") {
        return true;
    }
    let ascii_ink = |c: char| matches!(c, '-' | '=');
    let drawn_ink = |c: char| matches!(c, '\u{2500}'..='\u{257F}' | '·' | '•');
    let rule = t.chars().filter(|&c| ascii_ink(c) || drawn_ink(c)).count();
    if rule * 5 < n * 3 {
        return false;
    }
    let chars: Vec<char> = t.chars().collect();
    chars.iter().any(|&c| drawn_ink(c)) || chars.windows(3).any(|w| w.iter().all(|&c| ascii_ink(c)))
}

/// How a width-wrapped row rejoins the logical line above it.
pub enum WrapJoin {
    /// Mid-token wrap (previous row filled to `cols` partway through a token too
    /// long to have moved down whole) — concatenate, no space.
    Glue,
    /// Word-boundary wrap at the pane width — concatenate with one space.
    Space,
    /// A genuine line break — keep it.
    Break,
}

/// Decide how `raw` attaches to the accumulated logical line `acc` whose last raw
/// row filled `prev_len` columns. A join happens only when neither side is indented
/// or structural, the first word of `raw` could not have fit after that row (the
/// width test), and the row was at least half full or its line has more than one
/// word.
///
/// A row under half full was left short by a word wider than half the row (#1607).
/// The rows cannot prove it was a wrap, since a person may break a line there too.
/// Over 14,632 agent replies wrapped at seven widths, such a pair was a wrap 906
/// times and two lines 9 times. Under a line of a single word it was two lines 29
/// times in 212, and a list of paths looks just like that, so those stay as drawn.
pub fn wrap_join(acc: &str, prev_len: usize, raw: &str, cols: usize) -> WrapJoin {
    // Ink (Claude Code's renderer) wraps without trimming: when a word fills a
    // row exactly, the space that followed it opens the next row (`--oneline`,
    // then ` status`). A renderer that cuts by character leaves the same shape
    // when its cut lands on a space. Either way the row carries its own space,
    // so it glues as it is rather than reading as an indented row.
    let carries_its_space = {
        let mut c = raw.chars();
        c.next() == Some(' ') && c.next().is_some_and(|c| !c.is_whitespace())
    };
    if prev_len >= cols
        && carries_its_space
        && !starts_indented(acc)
        && !is_structural(raw)
        && !is_structural(acc)
    {
        return WrapJoin::Glue;
    }
    let joinable = (prev_len * 2 >= cols || acc.trim().contains(' '))
        && !starts_indented(raw)
        && !starts_indented(acc)
        && !is_structural(raw)
        && !is_structural(acc);
    if !joinable {
        return WrapJoin::Break;
    }
    if raw.chars().next().is_some_and(breaks_anywhere) {
        // Such a line goes on until a letter of two columns no longer fits.
        return if prev_len + 1 >= cols {
            WrapJoin::Glue
        } else {
            WrapJoin::Break
        };
    }
    let first_word = raw.split_whitespace().next().map_or(0, columns);
    if prev_len >= cols {
        return full_row_join(acc, first_word, cols);
    }
    if prev_len + 1 + first_word > cols {
        WrapJoin::Space
    } else {
        WrapJoin::Break
    }
}

/// A row that reached the last column is either a token cut mid-way or a word
/// wrap that happened to fill the row exactly. A word wrapper only cuts a token
/// too long to move down whole, so when the token ending the row and the one
/// starting the next would have fit on one row together, nothing was cut: the
/// row ended at a space and the join gets it back (`--oneline` + `status`). The
/// one exception is a row ending in a hyphen after a letter or digit
/// (`and-a-` + `longer`): a hyphenating wrapper breaks words there, so it glues
/// as it always did.
fn full_row_join(acc: &str, first_word: usize, cols: usize) -> WrapJoin {
    let last_word = acc.split_whitespace().next_back().map_or(0, columns);
    let mut tail = acc.chars().rev();
    let hyphen_break = tail.next() == Some('-') && tail.next().is_some_and(char::is_alphanumeric);
    if last_word + first_word > cols || hyphen_break {
        WrapJoin::Glue
    } else {
        WrapJoin::Space
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Font, FontFeatures, FontStyle, FontWeight, Hsla};

    fn font(family: &str) -> Font {
        Font {
            family: family.into(),
            features: FontFeatures::default(),
            weight: FontWeight::default(),
            style: FontStyle::Normal,
            fallbacks: None,
        }
    }

    fn run(len: usize) -> TextRun {
        TextRun {
            len,
            font: font("monospace"),
            color: Hsla {
                h: 0.,
                s: 0.,
                l: 0.,
                a: 1.,
            },
            background_color: None,
            underline: None,
            strikethrough: None,
        }
    }

    fn line(s: &str) -> DocLine {
        DocLine::new(s.to_string(), vec![run(s.len())])
    }

    /// Rows the agent wrapped itself, so none carries the terminal's flag.
    fn from_rows(rows: &[DocLine], cols: usize) -> Document {
        let rows: Vec<GridRow> = rows.iter().cloned().map(|l| row(l, false)).collect();
        Document::from_grid_rows(&rows, cols)
    }

    fn row(line: DocLine, wrapped: bool) -> GridRow {
        GridRow { line, wrapped }
    }

    /// Issue #1608: a row the terminal wrapped joins the next as it stands, in an
    /// agent's pane too. Each case is the rows, the width, and the lines.
    #[test]
    fn a_row_the_terminal_wrapped_is_joined_without_guessing() {
        type Case<'a> = (&'a [(&'a str, bool)], usize, &'a [&'a str]);
        let cases: &[Case] = &[
            // Cut inside a word that would have fitted on one row.
            (
                &[("$ cargo test --locked --packag", true), ("e td", false)],
                30,
                &["$ cargo test --locked --package td"],
            ),
            // Cut at a space, on either side of it.
            (
                &[("git log ", true), ("status", false)],
                8,
                &["git log status"],
            ),
            (
                &[("git logs", true), (" status", false)],
                8,
                &["git logs status"],
            ),
            // A shared margin comes off the line, not off what follows the cut.
            (
                &[
                    ("  see https:", true),
                    ("//a.b       ", false),
                    ("  then", false),
                ],
                12,
                &["see https://a.b", "then"],
            ),
            // A row of spaces inside a wrapped line is part of the line.
            (
                &[("ab  ", true), ("    ", true), ("cd", false)],
                4,
                &["ab      cd"],
            ),
            // So is one that opens it.
            (&[("    ", true), ("cd", false)], 4, &["    cd"]),
            // The last row can be wrapped with nothing after it yet.
            (&[("abcd", true)], 4, &["abcd"]),
        ];
        for (rows, cols, want) in cases {
            let rows: Vec<GridRow> = rows.iter().map(|(t, w)| row(line(t), *w)).collect();
            let doc = Document::from_grid_rows(&rows, *cols);
            let got: Vec<&str> = doc.lines.iter().map(|l| l.text.as_str()).collect();
            assert_eq!(&got, want, "{cols} columns");
            for l in &doc.lines {
                let bytes: usize = l.runs.iter().map(|r| r.len).sum();
                assert_eq!(bytes, l.text.len(), "runs cover {:?}", l.text);
            }
        }
    }

    /// The command that failed to paste four times on 2026-08-31: two grid rows,
    /// one logical line.
    #[test]
    fn recovery_heals_a_width_break_and_accounts_for_every_byte() {
        let rows = [
            line("cd ~/.claude && jq --slurpfile e /tmp/x/automode-env.json"),
            line("'.autoMode.environment = $e[0]' settings.json > s.tmp"),
        ];
        let doc = from_rows(&rows, 60);
        assert_eq!(doc.lines.len(), 1, "the width-break is healed");
        assert!(
            doc.lines[0]
                .text
                .contains("automode-env.json '.autoMode.environment"),
            "got {:?}",
            doc.lines[0].text
        );
        let bytes: usize = doc.lines[0].runs.iter().map(|r| r.len).sum();
        assert_eq!(bytes, doc.lines[0].text.len(), "runs cover every byte");
    }

    /// A TUI agent indents its whole transcript; that shared margin must not veto
    /// every join. But a row indented RELATIVE to its neighbours is still structure.
    #[test]
    fn recovery_dedents_a_shared_margin_but_keeps_relative_indent() {
        let shared = [
            line("  Target: https://github.com/parker-brown-fami"),
            line("  ly/terminal-delight/pull/212"),
        ];
        let doc = from_rows(&shared, 48);
        assert_eq!(
            doc.lines.len(),
            1,
            "a shared margin must not block the join"
        );
        assert!(
            !doc.lines[0].text.starts_with(' '),
            "the margin is stripped"
        );

        let relative = [
            line("  this line runs right up to edge"),
            line("      let x = code_block();"),
        ];
        assert_eq!(from_rows(&relative, 32).lines.len(), 2);
    }

    /// Structure bounds a paragraph: fences, box-drawing rules, blank rows.
    #[test]
    fn recovery_leaves_structure_alone() {
        let ruled = [
            line("a full width heading line here"),
            line("──────────────────────────────"),
            line("body paragraph text follows on"),
        ];
        assert_eq!(from_rows(&ruled, 30).lines.len(), 3);

        let blank = [line("git status"), line(""), line("git log")];
        assert_eq!(from_rows(&blank, 80).lines.len(), 3);
    }

    /// The reader rejoins with the same rules as the copy chip (issues 1573 and
    /// 1574): a word wrap that filled its row keeps its space, and a dashed tail
    /// is part of the command, while `---` still bounds a paragraph.
    #[test]
    fn recovery_keeps_the_space_of_a_full_row_and_the_tail_of_a_command() {
        let full = [line("git log --oneline"), line("status")];
        let doc = from_rows(&full, 17);
        assert_eq!(doc.lines.len(), 1);
        assert_eq!(doc.lines[0].text, "git log --oneline status");

        let tail = [
            line("cargo test --locked --package terminal-delight"),
            line("-- -q"),
        ];
        let doc = from_rows(&tail, 47);
        assert_eq!(doc.lines.len(), 1);
        assert_eq!(
            doc.lines[0].text,
            "cargo test --locked --package terminal-delight -- -q"
        );

        for (row, rule) in [
            ("-- =", false),
            ("-- -q", false),
            ("-- -- =", false),
            ("---", true),
            ("-=-=-=", true),
            ("=== Summary ===============", true),
            ("──────", true),
            ("│ │ │", true),
            ("·····", true),
            ("```rust", true),
        ] {
            assert_eq!(is_structural(row), rule, "{row:?}");
        }
    }

    /// Grid rows arrive space-padded. Untrimmed, every row reads as full-width to
    /// the width test and the whole screen glues into one line.
    #[test]
    fn recovery_trims_grid_padding_first() {
        let cols = 20;
        let padded = [
            DocLine::new(format!("{:cols$}", "git status"), vec![run(cols)]),
            DocLine::new(format!("{:cols$}", "git log"), vec![run(cols)]),
        ];
        let doc = from_rows(&padded, cols);
        assert_eq!(doc.lines.len(), 2, "padded rows must not glue together");
        assert_eq!(doc.lines[0].text, "git status");
        let bytes: usize = doc.lines[0].runs.iter().map(|r| r.len).sum();
        assert_eq!(bytes, doc.lines[0].text.len());
    }

    /// THE POINT OF THE WHOLE MODULE: the same document laid out narrower fits
    /// MORE text per row, because layout runs on logical lines rather than on
    /// somebody else's chopped rows.
    #[test]
    fn a_narrower_glyph_shows_more_text_per_row_not_merely_smaller_text() {
        let doc = Document {
            lines: vec![line(
                "the quick brown fox jumps over the lazy dog and keeps running well past the edge",
            )],
        };
        let wide = layout(&doc, 80);
        let narrow = layout(&doc, 20);
        assert_eq!(wide.len(), 1, "80 cols holds it in one row");
        assert!(narrow.len() > wide.len(), "20 cols needs more rows");
        // and every visual row still knows where it came from
        assert!(narrow.iter().all(|r| r.doc_line == 0));
        assert_eq!(narrow[0].doc_col0, 0);
        assert!(narrow[1].doc_col0 > 0, "the second row starts further in");
    }

    /// A row is as wide as its letters are drawn. Counted by letters, a row of
    /// Japanese was laid out at twice the glass and its second half never seen.
    #[test]
    fn layout_and_joins_measure_columns_and_not_letters() {
        let text = "日本語の文章は語の間に空白を置きません";
        let doc = Document {
            lines: vec![line(text)],
        };
        let rows = layout(&doc, 11);
        assert!(rows.iter().all(|r| columns(&r.text) <= 11), "{rows:?}");
        assert_eq!(rows[0].text, "日本語の文");
        assert_eq!((rows[1].doc_col0, rows[1].cols), (5, 5));
        let all: String = rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(all, text, "and nothing is lost between rows");
        // Marks stay with their letter and cost nothing.
        let hindi = Document {
            lines: vec![line("नमस्ते")],
        };
        assert_eq!(layout(&hindi, columns("नमस्ते")).len(), 1);
        // A letter too wide for the row still moves on.
        assert_eq!(layout(&doc, 1).len(), text.chars().count());

        // Which letter a click lands on.
        assert_eq!(letter_at("a日b", 0), 0);
        assert_eq!((letter_at("a日b", 1), letter_at("a日b", 2)), (1, 1));
        assert_eq!((letter_at("a日b", 3), letter_at("a日b", 9)), (2, 3));

        // A full row of Japanese goes on in the next; a short one ended there.
        let joined = |rows: &[&str], cols: usize| -> Vec<String> {
            let rows: Vec<DocLine> = rows.iter().map(|r| line(r)).collect();
            let doc = from_rows(&rows, cols);
            doc.lines.into_iter().map(|l| l.text).collect()
        };
        assert_eq!(joined(&["日本語の文", "章です"], 10), ["日本語の文章です"]);
        assert_eq!(joined(&["日本語の文", "章です"], 11), ["日本語の文章です"]);
        assert_eq!(
            joined(&["日本語。", "次の行です"], 10),
            ["日本語。", "次の行です"]
        );
        // Korean wraps at its spaces.
        assert_eq!(
            joined(&["한국어 문장", "입니다"], 12),
            ["한국어 문장 입니다"]
        );
    }

    #[test]
    fn layout_breaks_at_words_and_trims_trailing_blanks() {
        // trailing grid blanks are trimmed; a line that fits stays one row
        let doc = Document {
            lines: vec![line("abcdef     ")],
        };
        let rows = layout(&doc, 10);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "abcdef");
        assert_eq!(
            (rows[0].doc_line, rows[0].doc_col0, rows[0].cols),
            (0, 0, 6)
        );

        // word-boundary wrap: the break space is swallowed, not carried over
        let doc = Document {
            lines: vec![line("ab cd ef")],
        };
        let rows = layout(&doc, 4);
        let got: Vec<(&str, usize)> = rows.iter().map(|r| (r.text.as_str(), r.doc_col0)).collect();
        assert_eq!(got, vec![("ab", 0), ("cd", 3), ("ef", 6)]);
    }

    #[test]
    fn layout_hard_breaks_long_tokens_and_never_overflows() {
        // an unbreakable token longer than the width splits at the cap, so a row
        // can NEVER exceed fit_cols — the reader never scrolls sideways
        let fit = 5usize;
        let doc = Document {
            lines: vec![line("0123456789abc")],
        };
        let rows = layout(&doc, fit);
        assert_eq!(
            rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
            vec!["01234", "56789", "abc"]
        );
        assert!(
            rows.iter().all(|r| r.cols <= fit),
            "no row exceeds fit_cols"
        );
        // document columns stay contiguous, so a click on any row maps back right
        assert_eq!(
            rows.iter().map(|r| r.doc_col0).collect::<Vec<_>>(),
            vec![0, 5, 10]
        );

        // a blank line survives as one empty visual row (paragraph spacing)
        let doc = Document {
            lines: vec![line("   ")],
        };
        let rows = layout(&doc, 8);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cols, 0);
    }

    /// Rows a terminal of `cols` columns holds for `lines`: each line cut at the
    /// width, every piece but its last flagged as wrapped — what the grid keeps.
    fn wrapped_rows(lines: &[&str], cols: usize) -> Vec<GridRow> {
        let mut rows = Vec::new();
        for l in lines {
            let chars: Vec<char> = l.chars().collect();
            let pieces: Vec<String> = chars
                .chunks(cols)
                .map(|c| c.iter().collect::<String>())
                .collect();
            let last = pieces.len().saturating_sub(1);
            for (i, p) in pieces.into_iter().enumerate() {
                let padded = format!("{p:<cols$}");
                rows.push(GridRow {
                    line: line(&padded),
                    wrapped: i < last,
                });
            }
        }
        rows
    }

    /// Real `git log --oneline` output, as a 48-column shell pane holds it,
    /// comes back as the three lines git printed — joined where the terminal
    /// wrapped them, not where a width test guesses it might have.
    #[test]
    fn a_shells_wrapped_lines_join_where_the_terminal_wrapped_them() {
        let log = [
            "5ba60ed Merge pull request #883 from parker-brown-family/feat/border-phosphor-gauge",
            "c496fb0 The reading rail's lit blocks follow the phosphor gauge too",
            "e713847 The GAUGES tray has a phosphor gauge, and every lit border's glow goes through it",
        ];
        let rows = wrapped_rows(&log, 48);
        assert_eq!(rows.len(), 6, "each line takes two rows at 48 columns");
        let doc = Document::from_wrapped_rows(&rows);
        let got: Vec<&str> = doc.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(got, log.to_vec());
        for l in &doc.lines {
            assert_eq!(
                l.runs.iter().map(|r| r.len).sum::<usize>(),
                l.text.len(),
                "the styles still cover the joined text byte for byte"
            );
        }
    }

    /// What a program broke itself stays as it printed: `ls -C` laid its columns
    /// out for 48 columns and ended each row, so no row is joined to the next.
    #[test]
    fn a_program_that_broke_its_own_lines_keeps_them() {
        let ls = [
            "backend.rs   markdown_view.rs  poppler.rs",
            "cache.rs     md_notes.rs       pref.rs",
            "cdp.rs       mpv.rs            progress.rs",
        ];
        let doc = Document::from_wrapped_rows(&wrapped_rows(&ls, 48));
        let got: Vec<&str> = doc.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            got,
            ls.to_vec(),
            "three rows in, three lines out, padding trimmed"
        );
    }

    /// A wrap that lands on a space keeps the space: the row was full, so its last
    /// cell is text and not padding.
    #[test]
    fn a_space_at_the_wrap_point_survives_the_join() {
        let rows = vec![
            GridRow {
                line: line("hello "),
                wrapped: true,
            },
            GridRow {
                line: line("world "),
                wrapped: false,
            },
        ];
        let doc = Document::from_wrapped_rows(&rows);
        assert_eq!(doc.lines.len(), 1);
        assert_eq!(doc.lines[0].text, "hello world");
    }

    /// A line still being typed past the edge ends the grid wrapped; it is kept.
    #[test]
    fn a_line_left_open_at_the_end_is_kept() {
        let rows = vec![
            GridRow {
                line: line("$ echo one"),
                wrapped: false,
            },
            GridRow {
                line: line("$ git log --one"),
                wrapped: true,
            },
            GridRow {
                line: line("line"),
                wrapped: true,
            },
        ];
        let doc = Document::from_wrapped_rows(&rows);
        let got: Vec<&str> = doc.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(got, vec!["$ echo one", "$ git log --oneline"]);
    }
}
