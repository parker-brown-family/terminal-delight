//! A small multi-line text editor's model: the lines, a caret, typing, the
//! motions, and undo. No window, no font: the side panel draws it
//! (`flyout_view.rs`) and hands it keys.
//!
//! Parker, 2026-11-10, of a Markdown file open in the right-bar side panel:
//! *"would be nice to be able to edit from the main OR source by just clicking
//! around and editing like a regular markedown editor! Let's get that in!"*
//!
//! The caret is a line and a column counted in characters, never bytes, so a
//! line with an accent or an emoji moves one character per press. Every edit
//! that changes the text is one undo step, except that typing a run of
//! letters is one step, as editors do: an undo takes back a word, not a key.
//!
//! A line that ends in CR LF keeps its CR at the end of its text, where the
//! caret never goes. So each line of a file with both kinds of ending keeps its
//! own, and a line made by splitting one ends as that one does.

use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct TextEdit {
    /// Shared with the undo steps and with the panel that draws it, and copied
    /// only when it changes.
    lines: Arc<Vec<String>>,
    /// The caret: a line, and a column in characters within it.
    pub line: usize,
    pub col: usize,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The last edit was typing a letter, so the next letter joins its step.
    typing: bool,
    /// Whether the text differs from what it was made from.
    changed: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    lines: Arc<Vec<String>>,
    line: usize,
    col: usize,
}

/// The most undo steps kept; older ones are let go.
const UNDO_KEPT: usize = 400;
/// And the most text they hold between them. Each holds the whole file, so
/// 400 steps through a page of a few megabytes would be gigabytes.
const UNDO_BYTES: usize = 64 * 1024 * 1024;

/// How many characters the caret can stand after: all of them but the CR of a
/// CR LF.
fn chars(s: &str) -> usize {
    drawn(s).chars().count()
}

/// A line without the CR of its ending, as it is drawn.
pub fn drawn(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn size(lines: &[String]) -> usize {
    lines.iter().map(|l| l.len() + 1).sum()
}

/// The byte offset of character `col` in `s`, or its end.
fn byte_at(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map(|(b, _)| b).unwrap_or(s.len())
}

impl TextEdit {
    /// The text split into lines. A trailing newline is kept as an empty last
    /// line, so writing it back gives the same bytes.
    pub fn new(text: &str) -> TextEdit {
        TextEdit {
            lines: Arc::new(text.split('\n').map(str::to_string).collect()),
            line: 0,
            col: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            changed: false,
        }
    }

    pub fn lines(&self) -> &Arc<Vec<String>> {
        &self.lines
    }

    /// The CR a line made here ends with, or nothing. The last line of a file
    /// has no ending of its own and takes the one above it.
    fn cr(&self) -> &'static str {
        let last = self.line + 1 == self.lines.len();
        let like = self.line - usize::from(last && self.line > 0);
        if self.lines[like].ends_with('\r') {
            "\r"
        } else {
            ""
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn changed(&self) -> bool {
        self.changed
    }

    /// The text has been written where it came from: it is the new start.
    pub fn saved(&mut self) {
        self.changed = false;
    }

    /// All of the text at once, as a change that can be taken back.
    pub fn rewrite(&mut self, text: &str) {
        self.remember(false);
        self.lines = Arc::new(text.split('\n').map(str::to_string).collect());
        self.place(self.line, self.col);
    }

    /// Put the caret at a place, clamped to the text.
    pub fn place(&mut self, line: usize, col: usize) {
        self.line = line.min(self.lines.len().saturating_sub(1));
        self.col = col.min(chars(&self.lines[self.line]));
        self.typing = false;
    }

    fn remember(&mut self, typing: bool) {
        if !(typing && self.typing) {
            self.undo.push(Snapshot {
                lines: self.lines.clone(),
                line: self.line,
                col: self.col,
            });
            let kept = (UNDO_BYTES / size(&self.lines).max(1)).clamp(1, UNDO_KEPT);
            if self.undo.len() > kept {
                self.undo.drain(..self.undo.len() - kept);
            }
        }
        self.redo.clear();
        self.typing = typing;
        self.changed = true;
    }

    /// Type text at the caret. A newline in it splits the line.
    pub fn insert(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let word = !text.contains('\n') && !text.chars().any(char::is_whitespace);
        self.remember(word && chars(text) == 1);
        let cr = self.cr();
        let lines = Arc::make_mut(&mut self.lines);
        let cur = &lines[self.line];
        let at = byte_at(cur, self.col);
        let (head, tail) = (cur[..at].to_string(), cur[at..].to_string());
        let mut parts: Vec<&str> = text.split('\n').collect();
        let last = parts.pop().unwrap_or("");
        if parts.is_empty() {
            lines[self.line] = format!("{head}{last}{tail}");
            self.col += chars(last);
            return;
        }
        lines[self.line] = format!("{head}{}{cr}", parts[0]);
        let mut at_line = self.line;
        for p in &parts[1..] {
            at_line += 1;
            lines.insert(at_line, format!("{p}{cr}"));
        }
        at_line += 1;
        lines.insert(at_line, format!("{last}{tail}"));
        self.line = at_line;
        self.col = chars(last);
    }

    /// Enter: split the line, keeping the indent and a list marker, as a
    /// Markdown editor does. An empty list item ends the list instead.
    pub fn newline(&mut self) {
        let cur = self.lines[self.line].clone();
        let cr = self.cr();
        let indent: String = cur
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let rest = &cur[indent.len()..];
        // The marker as it stands in the line, and the one the next line takes.
        let marker = ["- [ ] ", "- [x] ", "- ", "* ", "+ ", "> "]
            .into_iter()
            .find(|m| rest.starts_with(m))
            .map(|m| {
                let next = if m.starts_with("- [") { "- [ ] " } else { m };
                (m.len(), next.to_string())
            })
            .or_else(|| {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                let next = digits.parse::<u64>().ok()?.checked_add(1)?;
                rest[digits.len()..]
                    .starts_with(". ")
                    .then(|| (digits.len() + 2, format!("{next}. ")))
            });
        if let Some((len, _)) = &marker {
            if rest[*len..].trim().is_empty() && self.col >= chars(&cur) {
                self.remember(false);
                let own = if cur.ends_with('\r') { "\r" } else { "" };
                self.col = indent.len();
                Arc::make_mut(&mut self.lines)[self.line] = format!("{indent}{own}");
                return;
            }
        }
        // Only what stands before the caret is carried on. What is after it
        // moves to the next line and brings its own indent and marker along.
        let marker = marker
            .filter(|(len, _)| self.col >= indent.len() + len)
            .map(|(_, next)| next)
            .unwrap_or_default();
        let carry = format!("{}{marker}", &indent[..self.col.min(indent.len())]);
        self.remember(false);
        let at = byte_at(&cur, self.col);
        let lines = Arc::make_mut(&mut self.lines);
        lines[self.line] = format!("{}{cr}", &cur[..at]);
        lines.insert(self.line + 1, format!("{carry}{}", &cur[at..]));
        self.line += 1;
        self.col = chars(&carry);
    }

    /// Backspace: the character before the caret, or the line break.
    pub fn backspace(&mut self) {
        if (self.line, self.col) == (0, 0) {
            return;
        }
        self.remember(false);
        self.left();
        self.take();
    }

    /// Delete: the character after the caret, or the line break.
    pub fn delete(&mut self) {
        if self.line + 1 < self.lines.len() || self.col < chars(&self.lines[self.line]) {
            self.remember(false);
            self.take();
        }
    }

    /// Take out what is after the caret: a character, or the line break.
    fn take(&mut self) {
        if self.col < chars(&self.lines[self.line]) {
            let cur = &mut Arc::make_mut(&mut self.lines)[self.line];
            let (a, b) = (byte_at(cur, self.col), byte_at(cur, self.col + 1));
            cur.replace_range(a..b, "");
        } else {
            let lines = Arc::make_mut(&mut self.lines);
            let next = lines.remove(self.line + 1);
            let joined = format!("{}{next}", drawn(&lines[self.line]));
            lines[self.line] = joined;
        }
    }

    pub fn left(&mut self) {
        self.typing = false;
        if self.col > 0 {
            self.col -= 1;
        } else if self.line > 0 {
            self.line -= 1;
            self.col = chars(&self.lines[self.line]);
        }
    }

    pub fn right(&mut self) {
        self.typing = false;
        if self.col < chars(&self.lines[self.line]) {
            self.col += 1;
        } else if self.line + 1 < self.lines.len() {
            self.line += 1;
            self.col = 0;
        }
    }

    pub fn up(&mut self) {
        self.typing = false;
        if self.line > 0 {
            self.line -= 1;
            self.col = self.col.min(chars(&self.lines[self.line]));
        }
    }

    pub fn down(&mut self) {
        self.typing = false;
        if self.line + 1 < self.lines.len() {
            self.line += 1;
            self.col = self.col.min(chars(&self.lines[self.line]));
        }
    }

    pub fn home(&mut self) {
        self.typing = false;
        self.col = 0;
    }

    pub fn end(&mut self) {
        self.typing = false;
        self.col = chars(&self.lines[self.line]);
    }

    pub fn undo(&mut self) -> bool {
        let Some(s) = self.undo.pop() else {
            return false;
        };
        self.redo.push(Snapshot {
            lines: std::mem::replace(&mut self.lines, s.lines),
            line: self.line,
            col: self.col,
        });
        self.line = s.line;
        self.col = s.col;
        self.typing = false;
        self.changed = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(s) = self.redo.pop() else {
            return false;
        };
        self.undo.push(Snapshot {
            lines: std::mem::replace(&mut self.lines, s.lines),
            line: self.line,
            col: self.col,
        });
        self.line = s.line;
        self.col = s.col;
        self.typing = false;
        self.changed = true;
        true
    }
}

/// A line as the side panel draws it: a tab as four spaces, and no CR.
pub fn shown(line: &str) -> String {
    drawn(line).replace('\t', "    ")
}

/// Where column `col` of `line` begins in [`shown`], in bytes.
pub fn shown_byte(line: &str, col: usize) -> usize {
    drawn(line)
        .chars()
        .take(col)
        .map(|c| if c == '\t' { 4 } else { c.len_utf8() })
        .sum()
}

/// The caret column for a click `at` from where `line` starts: the nearest gap
/// between characters. `x_of` says where a byte of [`shown`] is drawn, which
/// only the font knows: a letter it has no cell for is wider than one.
pub fn col_near(line: &str, at: f32, x_of: impl Fn(usize) -> f32) -> usize {
    let mut byte = 0;
    let mut left = 0.0;
    for (i, c) in drawn(line).chars().enumerate() {
        byte += if c == '\t' { 4 } else { c.len_utf8() };
        let right = x_of(byte);
        if at < (left + right) / 2.0 {
            return i;
        }
        left = right;
    }
    chars(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_moves_the_caret_by_characters_and_round_trips_the_bytes() {
        let mut e = TextEdit::new("héllo\nwörld\n");
        assert_eq!(
            e.lines().len(),
            3,
            "a trailing newline is an empty last line"
        );
        e.place(0, 2);
        e.insert("X");
        assert_eq!(e.lines()[0], "héXllo", "inserted after the accented letter");
        e.place(1, 99);
        e.insert("!");
        assert_eq!(
            e.text(),
            "héXllo\nwörld!\n",
            "the trailing newline survives"
        );
        assert!(e.changed());
        e.saved();
        assert!(!e.changed());
    }

    #[test]
    fn enter_backspace_and_delete_join_and_split_lines() {
        let mut e = TextEdit::new("abcd");
        e.place(0, 2);
        e.newline();
        assert_eq!(**e.lines(), ["ab", "cd"]);
        assert_eq!((e.line, e.col), (1, 0));
        e.backspace();
        assert_eq!(**e.lines(), ["abcd"]);
        assert_eq!((e.line, e.col), (0, 2));
        e.end();
        e.insert("\nef");
        e.place(0, 4);
        e.delete();
        assert_eq!(**e.lines(), ["abcdef"]);
    }

    /// Enter before a list marker, inside it, or inside the indent makes an empty
    /// line and moves the item down whole. It does not give it a second marker.
    #[test]
    fn enter_before_a_marker_moves_the_item_down_as_it_is() {
        let split = |text: &str, col: usize| {
            let mut e = TextEdit::new(text);
            e.place(0, col);
            e.newline();
            (e.text(), e.line, e.col)
        };
        assert_eq!(split("- one", 0), ("\n- one".into(), 1, 0));
        assert_eq!(split("- one", 2), ("- \n- one".into(), 1, 2));
        assert_eq!(split("12. one", 1), ("1\n2. one".into(), 1, 0));
        assert_eq!(split("    code", 0), ("\n    code".into(), 1, 0));
        assert_eq!(split("    code", 2), ("  \n    code".into(), 1, 2));
        assert_eq!(split("  - one", 2), ("  \n  - one".into(), 1, 2));
        // A number with no number after it is not a list to go on with.
        let most = format!("{}. x", u64::MAX);
        assert_eq!(split(&most, most.len()), (format!("{most}\n"), 1, 0));
    }

    /// Each line keeps the ending it had, in a file with one kind and in a file
    /// with both, and the caret never stands between a CR and its LF.
    #[test]
    fn a_line_keeps_its_own_ending() {
        let mixed = "one\r\ntwo\nthree\r\n";
        let mut e = TextEdit::new(mixed);
        assert_eq!(e.text(), mixed);
        e.end();
        assert_eq!(e.col, 3, "before the CR");
        e.right();
        assert_eq!((e.line, e.col), (1, 0), "and over it in one step");
        e.end();
        e.insert("!");
        assert_eq!(e.text(), "one\r\ntwo!\nthree\r\n");
        e.backspace();
        e.newline();
        e.insert("x\ny");
        assert_eq!(e.text(), "one\r\ntwo\nx\ny\nthree\r\n");
        e.place(4, 2);
        e.newline();
        assert_eq!(e.text(), "one\r\ntwo\nx\ny\nth\r\nree\r\n");
        e.backspace();
        e.place(0, 3);
        e.delete();
        assert_eq!(e.text(), "onetwo\nx\ny\nthree\r\n", "one CR LF went");
        assert!(e.undo());
        assert_eq!((e.line, e.col), (0, 3), "undo puts the caret back too");
        // A last line without an ending gets the one above it.
        let mut end = TextEdit::new("a\r\nb");
        end.place(1, 1);
        end.newline();
        end.insert("c\nd");
        assert_eq!(end.text(), "a\r\nb\r\nc\r\nd");
        end.place(1, 1);
        end.backspace();
        assert!(end.undo());
        assert_eq!((end.line, end.col), (1, 1), "where Backspace was pressed");
    }

    /// Each step holds the whole text, so a big file keeps fewer of them.
    #[test]
    fn undo_holds_so_many_bytes_and_no_more() {
        let mut e = TextEdit::new(&"x".repeat(UNDO_BYTES / 4 + 64));
        for _ in 0..10 {
            e.backspace();
            e.right();
        }
        assert_eq!(e.undo.len(), 3);
        assert!(e.undo() && e.undo() && e.undo() && !e.undo());
        let mut small = TextEdit::new(&"x".repeat(UNDO_KEPT + 10));
        for _ in 0..UNDO_KEPT + 5 {
            small.delete();
        }
        assert_eq!(small.undo.len(), UNDO_KEPT);
    }

    /// Enter carries a list marker and the indent, numbers the next item,
    /// and on an empty item ends the list, as a Markdown editor does.
    #[test]
    fn enter_continues_a_list_and_an_empty_item_ends_it() {
        let mut e = TextEdit::new("  - first");
        e.end();
        e.newline();
        assert_eq!(e.lines()[1], "  - ");
        e.newline();
        assert_eq!(e.lines()[1], "  ", "an empty item ends the list");
        let mut n = TextEdit::new("3. three");
        n.end();
        n.newline();
        assert_eq!(n.lines()[1], "4. ");
        let mut t = TextEdit::new("- [x] done");
        t.end();
        t.newline();
        assert_eq!(t.lines()[1], "- [ ] ", "a new task starts unticked");
    }

    /// A run of letters is one undo step; a space or Enter starts another.
    ///
    /// Mutation-tested: making every key its own step fails the first undo.
    #[test]
    fn undo_takes_back_a_word_and_redo_brings_it_again() {
        let mut e = TextEdit::new("");
        for c in "hello".chars() {
            e.insert(&c.to_string());
        }
        e.insert(" ");
        for c in "you".chars() {
            e.insert(&c.to_string());
        }
        assert_eq!(e.text(), "hello you");
        assert!(e.undo());
        assert_eq!(e.text(), "hello ");
        assert!(e.undo());
        assert_eq!(e.text(), "hello");
        assert!(e.redo());
        assert_eq!(e.text(), "hello ");
    }

    /// A click lands in the nearer gap, where the font drew it. Here a letter
    /// is one wide, `日` and `本` two, and a tab the four spaces it is drawn as.
    #[test]
    fn a_click_lands_in_the_nearer_gap_as_drawn() {
        let near = |line: &str, at: f32| {
            let text = shown(line);
            col_near(line, at, |b| {
                text[..b]
                    .chars()
                    .map(|c| if c.is_ascii() { 1.0 } else { 2.0 })
                    .sum()
            })
        };
        assert_eq!(near("abc", 0.4), 0);
        assert_eq!(near("abc", 0.6), 1);
        assert_eq!(near("abc", 9.0), 3);
        assert_eq!(near("abc\r", 9.0), 3, "never after the CR");
        assert_eq!(near("\tb", 1.9), 0);
        assert_eq!(near("\tb", 3.0), 1);
        assert_eq!(near("\tb", 4.6), 2);
        assert_eq!(near("日本x", 2.9), 1);
        assert_eq!(near("日本x", 3.1), 2);
        assert_eq!(near("日本x", 4.6), 3);
        assert_eq!(shown_byte("\tb", 2), 5);
        assert_eq!(shown_byte("日\tb", 2), 7);
        assert_eq!(&shown("日\tb\r")[shown_byte("日\tb", 1)..], "    b");
    }
}
