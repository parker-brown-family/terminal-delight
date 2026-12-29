//! The mouse, for a program that asked for it.
//!
//! `vim`, `htop`, `lazygit` and `tmux` ask a terminal to report the mouse, and
//! draw things to press. The wheel always reached them; a click selected text
//! instead (#1676). A plain click, its drag and its release now go to the
//! program, and Shift held keeps the gesture for selecting, as in xterm.
//!
//! **An agent's pane keeps its clicks.** Claude Code and Codex ask for the
//! mouse at times too, and what a person does with a mouse there is select
//! what the agent wrote.
use super::*;

/// What the program in a pane was last told about the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ProgramMouse {
    /// It has the press of a button that has not come up yet.
    held: bool,
    /// The last cell it was told of. A program is told of cells, so a pointer
    /// moving inside one says nothing new.
    cell: Option<(usize, usize)>,
}

/// The left button, and the bits xterm adds: 8 for Alt, 16 for Ctrl, 32 for a
/// move. A move with no button down is button 3.
const LEFT: u8 = 0;
const NONE: u8 = 3;
const MOVED: u8 = 32;

fn held_bits(mods: gpui::Modifiers) -> u8 {
    u8::from(mods.alt) * 8 + u8::from(mods.control) * 16
}

/// One mouse report in the form the program asked for: SGR (1006), UTF-8
/// (1005), or the first form there was, whose last column is 223.
pub(super) fn report(
    mode: TermMode,
    button: u8,
    (col, row): (usize, usize),
    pressed: bool,
) -> Vec<u8> {
    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if pressed { 'M' } else { 'm' };
        return format!("\x1b[<{button};{};{}{end}", col + 1, row + 1).into_bytes();
    }
    // Only SGR can say which button came up.
    let button = if pressed { button } else { button | NONE };
    let mut out = vec![0x1b, b'[', b'M', 32 + button];
    for at in [col, row] {
        if mode.contains(TermMode::UTF8_MOUSE) {
            let c = char::from_u32(32 + (at as u32 + 1).min(2015)).expect("below the surrogates");
            out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            out.push(32 + (at + 1).min(223) as u8);
        }
    }
    out
}

impl TerminalView {
    /// The mouse mode of the program a click with `mods` held is for, or
    /// `None` when the click is this window's: Shift is held, an agent runs
    /// here, what runs here is not known, the terminal is not the face shown,
    /// or the screen is scrolled back to where the program is not.
    fn program_mouse_mode(&self, mods: gpui::Modifiers) -> Option<TermMode> {
        if mods.shift
            || self.mode.is_agent()
            || self.mode == PaneMode::Unknown
            || self.bench.face() != crate::workbench::Face::Terminal
        {
            return None;
        }
        let term = self.session.term.lock();
        let mode = term.mode();
        (mode.intersects(TermMode::MOUSE_MODE) && term.display_offset() == 0).then_some(mode)
    }

    /// Whether `pos` is on the grid's part of the pane, and not its header.
    pub(super) fn on_the_grid(&self, pos: gpui::Point<Pixels>) -> bool {
        let screen = *self.content_bounds.lock().unwrap();
        screen.is_some_and(|b| b.contains(&pos))
    }

    /// The program's own cell under `pos`, column first.
    pub(super) fn program_cell(&self, pos: gpui::Point<Pixels>) -> (usize, usize) {
        let (row, col, _) = self.viewport_cell(pos);
        (col, self.paint_row_to_grid_row(row))
    }

    /// Hand a left press to the program that asked for the mouse. False when
    /// the press is this window's, or lands off the program's screen: the
    /// pane's header is not something it drew.
    pub(super) fn program_mouse_down(&mut self, ev: &MouseDownEvent) -> bool {
        let Some(mode) = self.program_mouse_mode(ev.modifiers) else {
            return false;
        };
        if !self.on_the_grid(ev.position) {
            return false;
        }
        let cell = self.program_cell(ev.position);
        self.session.term.lock().clear_selection();
        self.kbd_sel = None;
        self.program_mouse = ProgramMouse {
            held: true,
            cell: Some(cell),
        };
        self.session
            .notifier
            .notify(report(mode, LEFT + held_bits(ev.modifiers), cell, true));
        true
    }

    /// Tell the program the pointer moved to another cell, if it asked to hear
    /// of moves. True when the move belongs to a press it was given.
    pub(super) fn program_mouse_move(&mut self, ev: &MouseMoveEvent) -> bool {
        if self.program_mouse.held && ev.pressed_button != Some(MouseButton::Left) {
            // The button came up where nothing could say so.
            return self.program_mouse_up(ev.position, ev.modifiers);
        }
        let held = self.program_mouse.held;
        if !held && (self.selecting || ev.pressed_button.is_some()) {
            return false;
        }
        let Some(mode) = self.program_mouse_mode(ev.modifiers) else {
            return held;
        };
        let hears = TermMode::MOUSE_MOTION
            | if held {
                TermMode::MOUSE_DRAG
            } else {
                TermMode::empty()
            };
        let cell = self.program_cell(ev.position);
        if mode.intersects(hears) && self.program_mouse.cell != Some(cell) {
            self.program_mouse.cell = Some(cell);
            let button = if held { LEFT } else { NONE };
            self.session.notifier.notify(report(
                mode,
                button + MOVED + held_bits(ev.modifiers),
                cell,
                true,
            ));
        }
        held
    }

    /// The button came up: the program that was given its press is given its
    /// release, if it still listens. False when the press was not its.
    pub(super) fn program_mouse_up(
        &mut self,
        at: gpui::Point<Pixels>,
        mods: gpui::Modifiers,
    ) -> bool {
        if !std::mem::take(&mut self.program_mouse.held) {
            return false;
        }
        let mode = self.session.term.lock().mode();
        if mode.intersects(TermMode::MOUSE_MODE) {
            let cell = self.program_cell(at);
            self.session
                .notifier
                .notify(report(mode, LEFT + held_bits(mods), cell, false));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_takes_the_form_the_program_asked_for() {
        let click = TermMode::MOUSE_REPORT_CLICK;
        let sgr = click | TermMode::SGR_MOUSE;
        assert_eq!(report(sgr, LEFT, (11, 4), true), b"\x1b[<0;12;5M");
        assert_eq!(report(sgr, LEFT, (11, 4), false), b"\x1b[<0;12;5m");
        assert_eq!(report(sgr, 64, (300, 4), true), b"\x1b[<64;301;5M");
        // The first form: a byte each, and a release that names no button.
        assert_eq!(report(click, LEFT, (11, 4), true), b"\x1b[M ,%");
        assert_eq!(report(click, LEFT, (11, 4), false), b"\x1b[M#,%");
        assert_eq!(report(click, LEFT, (300, 4), true), b"\x1b[M \xff%");
        // The form between them carries the column whole, in UTF-8.
        let utf8 = click | TermMode::UTF8_MOUSE;
        assert_eq!(
            report(utf8, LEFT, (300, 4), true),
            [b"\x1b[M ".as_slice(), "\u{14d}%".as_bytes()].concat()
        );
    }
}
