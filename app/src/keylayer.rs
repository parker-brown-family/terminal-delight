//! Who owns a keystroke on a pane, when several surfaces are up at once.
//!
//! # Why this is a module and not a run of `if` statements
//!
//! A pane stacks surfaces: the paint overlay is drawn across every pane in the
//! window, the header carries a ⋯ menu and an inline rename box, a right-click
//! raises a copy tray, the FOCUS modal mirrors the pane, a sticky note can hold
//! the pen, and underneath all of it the pane is showing either its terminal or
//! its workbench. Every one of them wants keys.
//!
//! That precedence used to exist only as the order of branches in
//! `TerminalView::on_key`, and an order of branches has no runtime signal at
//! all: swapping two correct blocks compiles, and every behavioural test in the
//! suite stays green. It went wrong that way five times.
//!
//! Escape was lifted out first — this module's ancestor decided that one key and
//! nothing else — and the sentence left behind in `on_key` said exactly what was
//! still wrong with it: *"Only ESCAPE goes through here. Every other key keeps
//! the path it had."* The path it had ran `bench_key` in the middle of the
//! handler, and every exit from that function stops the event, so on the
//! workbench face the hundred lines below it were unreachable. Twenty-one of
//! twenty-seven chords did nothing there: the inline rename box took no letters,
//! `alt+s` stuck no note, `ctrl+shift+b` opened no left bar, and `ctrl+c` could
//! not interrupt the agent whose conversation was on the screen.
//!
//! So the whole decision moved here. [`route`] is the only thing that decides,
//! for every key, the way every control in gpui-kit routes through one
//! `resolve_style` so the layering cannot drift apart between controls. A new
//! surface is a new variant, which the compiler makes every caller handle, and a
//! new row in a table somebody can argue with.
//!
//! # One ladder, and each rung says what it claims
//!
//! The obvious mistake here is two ladders — one for escape, one for typing —
//! because escape and a letter genuinely land on different layers. The FOCUS
//! reader takes escape and the paging keys and nothing else; a letter typed
//! while it is up belongs to whatever has the caret. Two ladders drift, silently
//! and in exactly the way this module exists to prevent.
//!
//! There is one ladder. Each rung carries **what that layer claims**, so the
//! reader taking escape but not a letter is one row rather than two tables, and
//! the same walk answers both questions. [`Layer`]'s declaration order **is** the
//! precedence, topmost first.
//!
//! # Two layers answer for a stack of their own
//!
//! [`Layer::Paint`] and [`Layer::Bench`] are each a surface with an internal
//! order of its own — the overlay's shelves and chords; the bench's gallery,
//! shelf chords, note buffer, composer and rail. That order belongs to them, is
//! tested in their own modules, and is deliberately not restated here.
//!
//! Both may hand a key back: `paint_key` answers `Pass` and `bench_key` answers
//! `false`, and the caller then gives it to [`Layer::Terminal`], which is the
//! floor for both. **The bench handing a key back is the change this table was
//! rewritten for.** It used to end every path in `stop_propagation`, so a key it
//! had no use for died there instead of reaching the agent whose conversation
//! was on the screen.
//!
//! # Why this module imports nothing
//!
//! Zero `use` statements, like `tree.rs`. It compiles standalone, so
//! `rustc --test app/src/keylayer.rs` runs this file's tests in about a second
//! against `cargo test`'s several minutes — which is what makes mutation-testing
//! the table affordable enough that it actually gets done.
//!
//! The consequence is that a claim needing pane state arrives as an input:
//! [`Up::note`] is what makes `alt+backspace` a peel rather than readline's
//! kill-word. A claim that belongs to another module stays in that module,
//! tested there, and arrives here as an answer.

/// What a keystroke is for, on a pane, right now.
///
/// **Declaration order is precedence, topmost first.** Moving a variant in this
/// list changes behaviour; that is the point, and it is why the list is short
/// enough to read in one go.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum Layer {
    /// `F1` — the help modal, from anywhere, on either face.
    Help,
    /// `alt+k` — flip this pane between its two faces, from either side.
    ///
    /// Above [`Layer::Window`] because [`window_chord`] claims the letter `k` as
    /// well: the window refuses to encode it so it cannot reach a shell as
    /// `ESC k`, and the pane is the thing that acts on it.
    Face,
    /// The window's own chords — pane focus, the splits, close, the FOCUS
    /// reader. Never a pane's content, on either of its faces, so the pane
    /// consumes nothing and lets the event bubble.
    ///
    /// Above everything a pane can stack, which is the answer to the alt-chord
    /// complaint: a handler that runs early and keeps a key it cannot use is the
    /// whole bug class this module is about.
    Window,
    /// The paint overlay, drawn across every pane in the window at once. It
    /// outranks anything one pane owns because it is not one pane's surface.
    Paint,
    /// The right-click copy tray, floating at the cursor. Escape only — a menu
    /// is driven with the mouse.
    CtxMenu,
    /// The ⋯ overflow menu in the header, which is drawn on BOTH faces. Escape
    /// only, for the same reason.
    HeaderMenu,
    /// The pane is asking whether to hand an artifact to the browser: Alt+O
    /// found one TD cannot draw, a web address or a file, and it waits for a
    /// yes rather than jumping out of the window. Enter is the yes and Escape
    /// the no; every other key is somebody else's, Alt+O among them, which
    /// raises the artifact rail instead. Parker, 2026-11-03: *"a little
    /// dialogue pops up --- ENTER to open a BROWSER with THIS artifact"*.
    Ask,
    /// This pane mirrored large in the FOCUS modal. Escape closes it and the
    /// paging keys drive the reader's view; every other keystroke flows past, so
    /// you keep directing the agent while you read it big.
    Reader,
    /// The pane's own chords — the tab, find, cut, the panels, the note. True on
    /// both faces, which is the half of the alt-chord fix that never shipped:
    /// the *window's* chords were handed back and the *pane's* were not.
    ///
    /// **Above the two text fields below it**, and that is not a detail. `alt+s`
    /// is how you put the pen down on the note you are writing; a composer that
    /// swallowed it would leave Enter as the only way out, which is a bug this
    /// pane has already had once. The same argument the window makes one rung up
    /// — a surface may keep the keys it uses, not the ones it happens to
    /// receive — and a chord is never a character, so nothing a person types
    /// into a box is at stake.
    PaneChord,
    /// A sticky note holding the pen. A mode with a caret blinking in it, so it
    /// claims every key that is not one of the pane's own chords, until it is
    /// posted or reverted.
    Sticky,
    /// The inline rename box in the header, also drawn on both faces, also a
    /// caret you can see. Same terms as [`Layer::Sticky`].
    Rename,
    /// A page or a Markdown file being READ: drawn large in the FOCUS frame,
    /// or in the glow pane, wherever a person opened it to read. It takes
    /// every key the window's and the pane's chords leave, and [`read_key`]
    /// says what each does; the rest stop here. The shell underneath gets
    /// nothing while it is read: Parker, 2026-11-02, *"If we open an artifact,
    /// we intend to read it."* and, of the glow pane, 2026-11-05, *"we imagine
    /// the doc glowbox artifact is PRIMARY attention.. however we do not want
    /// to eat the other keystrokes for general TDS funcaitonlity."* A clip
    /// playing over the page is deaf: the page keeps the keys, because a video
    /// has nothing to note, concur or send.
    ///
    /// Below the sticky note and the rename box, whose carets keep their keys,
    /// and above [`Layer::Float`], whose square is the very document being read.
    Reading,
    /// A document floating over the terminal face that nobody opened to read:
    /// an agent's own deliverable, a picture, a PDF. Escape closes it,
    /// [`send_chord`] is its ↪ while its bar draws one, and [`glow_chord`]
    /// turns it; that is all it takes: every other key still reaches the
    /// shell underneath, so a square an agent opens never takes a prompt
    /// being typed.
    ///
    /// Below [`Layer::Sticky`] and [`Layer::Rename`], so a caret blinking
    /// somewhere else on the pane keeps its own Escape.
    Float,
    /// The pane's Document face. Claims every key the window's and the pane's
    /// chords leave: a few of them move the document (zoom, pan, page) and the
    /// rest are swallowed, because the shell behind the document is hidden and
    /// a letter typed into it would land where nobody can see it. alt+k, one
    /// rung up at [`Layer::Face`], is the way back to that shell.
    Document,
    /// The workbench face and everything stacked on it. Claimed whenever that
    /// face is showing; what the bench then does with the key is its own ladder,
    /// and it may decline.
    Bench,
    /// This pane's terminal is being shown in another window, so nothing
    /// typed here reaches it. A plain Enter asks for it back. Below a note
    /// being written, a rename box, a document and the bench, which keep
    /// their Enter; above scroll mode, which would swallow it with nothing to
    /// scroll (cross-provider review, 2026-11-16).
    Elsewhere,
    /// Scroll mode (Alt+[) on the terminal face: every plain key moves the
    /// view instead of reaching the program, until `q` or Escape. Ctrl and Alt
    /// chords pass under it, so Ctrl+C still reaches a running agent and the
    /// window's chords still work. Below the bench and the document, which
    /// hide the terminal this mode is moving.
    Scroll,
    /// The terminal: keyboard selection, the scrollback keys, and the
    /// pseudoterminal itself. The floor — everything not claimed above lands
    /// here, and so does everything [`Layer::Paint`] and [`Layer::Bench`] hand
    /// back, which is what makes `ctrl+c` reach a running agent from either face.
    Terminal,
}

/// One keystroke, in the terms this module decides with.
///
/// Built from a `gpui::Keystroke` at the call site rather than imported, so this
/// file keeps its second-long test run. `types_char` is the caller's answer to
/// *does this keystroke put a character in front of a person* — a question with a
/// subtlety worth keeping in one place, since gpui fills `key_char` for `alt+r`
/// with `"r"`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Key<'a> {
    pub key: &'a str,
    pub alt: bool,
    pub control: bool,
    pub shift: bool,
    pub platform: bool,
    pub function: bool,
    pub types_char: bool,
}

/// Which of a pane's surfaces are currently up.
///
/// A struct of named fields rather than a tuple, so that a call site cannot
/// silently swap two of them — they are all the same type, and the compiler has
/// nothing to say about `route(k, a, b, c, d, e, f, g)`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Up {
    /// The terminal belongs to an agent with human turns to navigate.
    pub agent: bool,
    pub paint: bool,
    pub ctx_menu: bool,
    pub header_menu: bool,
    /// This pane is mirrored in the FOCUS modal.
    pub reader: bool,
    /// A sticky note is holding the pen. Not merely stuck: a posted note claims
    /// nothing, because a note you stopped seeing this morning must not decide
    /// whether escape reaches your agent.
    pub sticky: bool,
    /// The inline rename box is open.
    pub rename: bool,
    /// A note is stuck on this pane — stuck, not being written. `alt+backspace`
    /// peels it, and with no note the chord belongs to readline.
    pub note: bool,
    /// The pane is showing its WORKBENCH face. Not "the bench wants the key" —
    /// what the bench does with it is its own ladder's call, and it may well be
    /// nothing.
    pub bench: bool,
    /// The bench has a box with a caret in it: a draft to the agent, or a
    /// private note.
    pub bench_caret: bool,
    /// A document is floating over the terminal face.
    pub float: bool,
    /// The floating document has a note being written in it: a caret, which
    /// takes every key the chords above it leave, like a sticky note's.
    pub float_caret: bool,
    /// The floating document's notes bar draws ↪: it sits beside an agent,
    /// so [`send_chord`] is the square's.
    pub float_sends: bool,
    /// The pane is showing its DOCUMENT face.
    pub document: bool,
    /// The Document face's document has a note being written in it: the
    /// face already takes every key the chords leave, and this says whether
    /// the paste chord is one of them ([`note_caret`]).
    pub doc_caret: bool,
    /// A page or a Markdown file is being read, lent to the FOCUS frame or
    /// opened in the glow pane ([`Layer::Reading`]). The pane says
    /// `reader: false` while it is, so the reader's own Escape and paging do
    /// not jump the pane's chords.
    pub reading: bool,
    /// The terminal is in scroll mode (Alt+[).
    pub scroll: bool,
    /// The pane is asking whether to open an artifact in the browser
    /// ([`Layer::Ask`]).
    pub ask: bool,
    /// Another window is showing this pane's terminal ([`Layer::Elsewhere`]).
    pub elsewhere: bool,
}

/// A note is being written in a document this pane shows, on either seat: the
/// floating square or the Document face. Read only where it matters to the
/// seat that is actually up, so a caret left in a square the face hides
/// claims nothing.
fn note_caret(up: &Up) -> bool {
    (up.float && up.float_caret) || (up.document && up.doc_caret)
}

/// ↪ send to agent, from the keyboard: ctrl+shift+enter over a floating
/// document whose notes bar draws the button.
///
/// The bar's ↪ was pointer-only, which left a person on the keyboard — and a
/// film with no pointer to press it — no way to finish the loop a brief exists
/// for. Shift keeps it apart from ctrl+enter, which the note box and the
/// brief's own dialog both read as "add this note". Claimed only while the
/// button is drawn: with no agent beside the square the chord goes where it
/// always went.
///
/// Takes the parts rather than a [`Key`], so the document, which reads a
/// `gpui::Keystroke`, asks the same question with the same answer.
pub fn send_chord(key: &str, control: bool, shift: bool, alt: bool) -> bool {
    key == "enter" && control && shift && !alt
}

/// A turn of a floating document from the keyboard: one step, or most of
/// the view, `-1` towards the top and `1` towards the end.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GlowMove {
    Step(i8),
    Page(i8),
}

/// ctrl+↑/↓ steps the floating square, ctrl+shift+↑/↓ pages it, and with its
/// note box open the same chords turn the notes.
///
/// Parker, 2026-10-21, laying the modifiers out by surface: ctrl for the
/// floating square, alt for the panes, ctrl+alt for the left spine. Alt+arrows
/// and ctrl+alt were already those. The square had nothing, so reading a
/// brief beside an agent needed the wheel. Paging is on shift rather than on
/// ctrl+PageUp/PageDown, which switch tabs and keep doing so with a square up:
/// his pick, over taking them while the square floats.
///
/// What it costs: while a square floats, ctrl+↑/↓ and ctrl+shift+↑/↓ do not
/// reach the shell as `CSI 1;5A` and `CSI 1;6A`. Word motion is ctrl+←/→, which
/// stays the shell's. With no square up nothing is taken.
///
/// Takes the parts rather than a [`Key`], as [`send_chord`] does, so the note
/// box, which reads a `gpui::Keystroke`, asks the same question.
pub fn glow_chord(key: &str, control: bool, shift: bool, alt: bool) -> Option<GlowMove> {
    if !control || alt {
        return None;
    }
    let dir = match key {
        "up" => -1,
        "down" => 1,
        _ => return None,
    };
    Some(if shift {
        GlowMove::Page(dir)
    } else {
        GlowMove::Step(dir)
    })
}

/// One rung: the layer, and whether it claims this keystroke.
type Rung = (Layer, fn(&Key, &Up) -> bool);

/// The ladder, in [`Layer`]'s declaration order.
///
/// Written as a list of pairs rather than a chain of early returns so that the
/// order is one readable column and adding a surface cannot accidentally be
/// written in the middle of an unrelated branch.
const LADDER: [Rung; 17] = [
    (Layer::Help, |k, _| k.key == "f1"),
    (Layer::Face, |k, _| k.alt && !k.control && k.key == "k"),
    (Layer::Window, |k, u| {
        window_chord(k.key, k.alt, k.control)
            || held_tab_chord(k.key, k.alt, k.control, k.shift).is_some()
            || (u.reading && tab_page_chord(k))
            || (human_turn_chord(k)
                && u.agent
                && !u.paint
                && !u.sticky
                && !u.rename
                && !note_caret(u)
                && !u.document
                && !u.bench
                && !u.reading)
    }),
    (Layer::Paint, |k, u| u.paint && paints(k)),
    (Layer::CtxMenu, |k, u| u.ctx_menu && k.key == "escape"),
    (Layer::HeaderMenu, |k, u| u.header_menu && k.key == "escape"),
    (Layer::Ask, |k, u| {
        u.ask && !k.alt && !k.control && !k.platform && matches!(k.key, "enter" | "escape")
    }),
    (Layer::Reader, |k, u| {
        u.reader && (k.key == "escape" || paging(k).is_some())
    }),
    (Layer::PaneChord, pane_chord),
    (Layer::Sticky, |_, u| u.sticky),
    (Layer::Rename, |_, u| u.rename),
    (Layer::Reading, |_, u| u.reading),
    (Layer::Float, |k, u| {
        u.float
            && (u.float_caret
                || k.key == "escape"
                || (u.float_sends && send_chord(k.key, k.control, k.shift, k.alt))
                || (!k.platform && glow_chord(k.key, k.control, k.shift, k.alt).is_some()))
    }),
    (Layer::Document, |_, u| u.document),
    (Layer::Bench, |_, u| u.bench),
    (Layer::Elsewhere, |k, u| {
        u.elsewhere
            && k.key == "enter"
            && !(k.alt || k.control || k.shift || k.platform || k.function)
    }),
    (Layer::Scroll, |k, u| {
        u.scroll && !k.control && !k.alt && !k.platform
    }),
];

/// The topmost layer that claims this keystroke, or [`Layer::Terminal`].
pub fn route(k: &Key, up: &Up) -> Layer {
    for (layer, claims) in LADDER {
        if claims(k, up) {
            return layer;
        }
    }
    Layer::Terminal
}

/// Ctrl+Up/Down steps through human turns. The routing table claims it only
/// on an agent terminal; shell programs and editing surfaces keep their keys.
pub fn human_turn_chord(k: &Key) -> bool {
    k.control && !k.alt && !k.shift && !k.platform && !k.function && matches!(k.key, "up" | "down")
}

/// Ctrl+PgUp/PgDn switch tabs and Ctrl+Shift+PgUp/PgDn move one. The terminal
/// types them and lets them bubble to the window, and a document being read
/// types nothing, so it has to hand them on rather than keep them.
fn tab_page_chord(k: &Key) -> bool {
    k.control && !k.alt && !k.platform && !k.function && matches!(k.key, "pageup" | "pagedown")
}

/// The tab hotkeys the window on this thread holds right now: whether
/// `alt+1`…`alt+9` jump by position, and which `alt+shift+<letter>` a tab has
/// been pinned to (bit 0 is `a`).
///
/// Held, not fixed, because they are the person's: a letter nobody pinned is
/// still the program's `ESC A`, and with the digits turned off `alt+3` is
/// readline's argument again. The window writes this as it draws; a pane reads
/// it when it decides whether a key leaves for the window. Per thread, because
/// one gpui app runs on one thread and the tests run one app per thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TabKeys {
    pub digits: bool,
    pub pinned: u32,
}

impl TabKeys {
    pub fn holds_letter(self, c: char) -> bool {
        letter_bit(c).is_some_and(|b| self.pinned & b != 0)
    }

    pub fn with_letter(mut self, c: char) -> Self {
        self.pinned |= letter_bit(c).unwrap_or(0);
        self
    }
}

fn letter_bit(c: char) -> Option<u32> {
    c.is_ascii_alphabetic()
        .then(|| 1 << (c.to_ascii_lowercase() as u32 - 'a' as u32))
}

thread_local! {
    static TAB_KEYS: std::cell::Cell<TabKeys> = const { std::cell::Cell::new(TabKeys { digits: false, pinned: 0 }) };
}

pub fn hold_tab_keys(keys: TabKeys) {
    TAB_KEYS.with(|k| k.set(keys));
}

pub fn tab_keys() -> TabKeys {
    TAB_KEYS.with(|k| k.get())
}

/// A tab hotkey.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabChord {
    /// `alt+1`…`alt+9`: the pane carrying that mark ([`crate::navkeys`]).
    /// A tap goes there and a hold marks the focused pane, so the window
    /// answers this one on the key coming up, not here.
    Mark(usize),
    /// `alt+shift+<letter>`: whichever tab that letter is pinned to.
    Pinned(char),
}

/// The tab hotkey this keystroke is, whoever holds it. [`held_tab_chord`] is
/// the one that asks whether the window currently does.
pub fn tab_chord(key: &str, alt: bool, control: bool, shift: bool) -> Option<TabChord> {
    if !alt || control {
        return None;
    }
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    match (shift, c) {
        (false, '1'..='9') => Some(TabChord::Mark(c as usize - '0' as usize)),
        (true, c) if c.is_ascii_alphabetic() => Some(TabChord::Pinned(c.to_ascii_lowercase())),
        _ => None,
    }
}

/// [`tab_chord`], only when the window holds it.
pub fn held_tab_chord(key: &str, alt: bool, control: bool, shift: bool) -> Option<TabChord> {
    let held = tab_keys();
    tab_chord(key, alt, control, shift).filter(|c| match *c {
        TabChord::Mark(_) => held.digits,
        TabChord::Pinned(l) => held.holds_letter(l),
    })
}

/// Why `alt+shift+<letter>` cannot be pinned to a tab: Terminal Delight
/// already answers `alt+<letter>` with or without shift (the window's chords
/// ignore shift), so the pin would never be reached.
pub fn pin_is_taken(c: char) -> bool {
    !c.is_ascii_alphabetic()
        || window_chord(&c.to_ascii_lowercase().to_string(), true, false)
        || c.eq_ignore_ascii_case(&'k')
}

/// Chords the WINDOW owns — never a pane's content, on either of its faces.
///
/// # Why this is one table and not two
///
/// A pane can be showing a terminal or a bench, and both of those are *content
/// inside a window*. The window's own gestures — close this pane, split it, open
/// the FOCUS reader, move the highlight — have to survive whichever one is on
/// top, and the way they survive is that the thing on top declines to take them.
///
/// The terminal face has always done this, in `pane::keystroke_bytes`: a short
/// list of alt chords it refuses to encode, so they bubble up to the workspace
/// instead of arriving at somebody's shell as `ESC w`. The bench never got one,
/// and it ended both of its key paths by stopping propagation — so on the
/// workbench face every chord in that list was dead. `alt+w` did nothing at all,
/// which is worse than the state it replaced, because the face toggle that used
/// to sit on `alt+w` was at least handled upstream.
///
/// Extracting the list rather than copying it is the point. Two lists drift, and
/// the drift is invisible: nothing fails to compile, nothing fails a test, a
/// chord just quietly stops working on one face.
///
/// # What is deliberately NOT here
///
/// Only chords carrying `alt` (or `control`+`alt`) qualify, and that boundary is
/// doing real work in both directions:
///
/// - `ctrl+c` must reach a running agent. A bench that refused it would take away
///   the only way to interrupt a turn.
/// - `alt+b` / `alt+f` are readline's word motion, which the composer mirrors
///   through `line_edit` — so a blanket "the window takes every alt chord" would
///   break typing.
/// - A PLAIN arrow walks the bench's rail and a PLAIN escape peels its overlays.
///   Only the modified forms leave.
pub fn window_chord(key: &str, alt: bool, control: bool) -> bool {
    // Backspace belongs to the active editor: Ctrl+Shift+Alt+Backspace clears
    // its input. The other Ctrl+Alt keys retain the tree-navigation route.
    if control && alt && key != "backspace" {
        return true;
    }
    if !alt {
        return false;
    }
    // `l` is LOOKUP; `g` is Git coordination. Neither belongs to a pane.
    key.eq_ignore_ascii_case("g")
        || nav_chord(key, alt, control, false).is_some()
        || matches!(
            key,
            "left" | "right" | "up" | "down" | "r" | "v" | "h" | "w" | "k" | "l"
        )
}

/// A keyboard-navigation chord the window answers (Hands on Keyboard,
/// `docs/plans/hands-on-keyboard/`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    /// `alt+o`: open what the focused pane handed over; with a document already
    /// open anywhere in the window, raise the artifact rail instead.
    Artifact,
    /// `alt+q`: the NEEDS ME queue, rows numbered so a digit goes.
    NeedsMe,
    /// `alt+e`: the previous error line above the view; `alt+shift+e` the next.
    Error { older: bool },
    /// `alt+0`: back along the panes you visited; `alt+shift+0` forward.
    Trail { back: bool },
}

/// Which navigation chord this is, if any. Shift matters only to the two that
/// have a direction.
///
/// The shifted zero arrives two ways, like the size chords' symbols: the
/// desktop names it by what it types and drops the shift (`)`), gpui's parser
/// keeps the shift on `0`. Both are the same press.
///
/// The letters are ones readline leaves unbound by default (`o`, `q`, `e`) and
/// its digit argument (`0`), which Alt+1…9 had already taken from it; `b` is
/// deliberately not here — it is back-one-word in every shell and agent prompt.
pub fn nav_chord(key: &str, alt: bool, control: bool, shift: bool) -> Option<Nav> {
    if !alt || control {
        return None;
    }
    Some(match key {
        "o" | "O" => Nav::Artifact,
        "q" | "Q" => Nav::NeedsMe,
        "e" | "E" => Nav::Error { older: !shift },
        "0" => Nav::Trail { back: !shift },
        ")" => Nav::Trail { back: false },
        _ => return None,
    })
}

/// Chords the PANE owns, on either of its faces.
///
/// The other half of [`window_chord`], and the half that was missing. These live
/// on the pane rather than the workspace for a reason their own call sites
/// explain at length: a focused terminal takes the keystroke first, so a chord
/// bound at the workspace compiles, tests green, and does nothing when pressed.
/// The same argument applies one layer down — a bench that keeps them does the
/// same damage for the same invisible reason.
///
/// `alt+backspace` is conditional, and the condition is about not stealing a key
/// that has a better owner: it peels a note only when one is stuck. With no note
/// the chord is readline's backward-kill-word — and the bench's composer mirrors
/// that, so the note costs the same key on both faces or on neither. The
/// question is a field read, so the table can answer it.
///
/// `ctrl+x` is conditional too and is NOT answered here. It is a cut only with
/// something selected, and the only honest way to ask that is to render the
/// selection — an allocation this function would be doing on every keystroke in
/// the session to decide one chord. So the claim does not ask, and
/// `TerminalView::pane_chord_key` hands the key to the terminal when there is
/// nothing to cut, which is what makes bare `ctrl+x` still readline's prefix key
/// (`C-x C-e` opens your editor).
///
/// It is not claimed at all while a box over the terminal has the caret
/// ([`keeps_cut`]): nothing is selected in the terminal then, so the key went
/// on to the shell or the agent as `^X`, past the box being written in.
///
/// `ctrl+shift+v` is conditional on a caret being written over the terminal.
/// The pane's paste writes the clipboard into the terminal. A note box is
/// drawn OVER that terminal, a sticky note being written is the same caret over
/// the same terminal, and the header rename box owns the keyboard while it is
/// open: claimed here, the chord pasted into the shell or agent under the
/// square, the paper or the title, which is the one thing a box with a caret
/// promised not to let happen
/// (`a_note_being_written_in_a_float_takes_every_key_but_the_chords`,
/// `a_sticky_note_being_written_takes_every_paste_chord`,
/// `a_header_being_renamed_takes_every_paste_chord`). The pane's other chords
/// still work over any of those boxes: they close, find and open panels, and
/// none of them writes into the terminal.
///
/// The four size chords ([`size_chord`]) are claimed over every box too, and
/// the shifted pair for the same reason as `ctrl+shift+t`: the window is what
/// acts on it, but only the pane can keep it out of the shell on its way up.
pub fn pane_chord(k: &Key, up: &Up) -> bool {
    if k.platform || k.function {
        return false;
    }
    // Ahead of the shift arm below, which would refuse the shifted pair: on the
    // desktop it arrives with its shift already dropped.
    if size_chord(k).is_some() {
        return true;
    }
    // Ctrl+Insert copies and Shift+Insert pastes: the old chords every other
    // terminal takes, and what Omarchy's Super+C and Super+V send a window it
    // tags as a terminal (#892). The paste leaves a note, a sticky or a header
    // name being written to take it, exactly as ctrl+shift+v does below.
    if k.key == "insert" && !k.alt && k.control != k.shift {
        return k.control || !keeps_paste(up);
    }
    if k.alt && !k.control && !k.shift {
        return match k.key {
            // `[` enters and leaves scroll mode: tmux's copy-mode key, with Alt
            // in place of the prefix.
            "a" | "s" | "[" => true,
            "backspace" => up.note,
            _ => false,
        };
    }
    if k.control && !k.alt {
        if k.shift {
            if k.key == "v" && keeps_paste(up) {
                return false;
            }
            // The panels, the clipboard and closing the tab. Shift is what keeps
            // raw ctrl+a / ^D / ^G / ^U / ^W reaching the pseudoterminal.
            return matches!(
                k.key,
                "t" | "c"
                    | "v"
                    | "k"
                    | "a"
                    | "b"
                    | "n"
                    | "i"
                    | "e"
                    | "r"
                    | "m"
                    | "z"
                    | "u"
                    | "y"
                    | "d"
                    | "g"
                    | "f"
                    | "w"
            );
        }
        // ctrl+, opens Settings (`pane::ToggleSettings`).
        if k.key == "," {
            return true;
        }
        // ctrl+w puts away the document box on top, one press per box. With no
        // box up it is ^W, werase, again: closing the tab moved to ctrl+shift+w,
        // because the close nearest to hand should take the smallest thing, and
        // a whole tab of live shells was what a stray ^W used to cost. A note
        // being written in the box keeps the chord, so the box decides.
        if k.key == "w" {
            return up.float && !up.float_caret;
        }
        // Find and cut act on the terminal. While a document is read, the
        // shell is hidden and gets nothing, so both are the document's to
        // swallow.
        return match k.key {
            "f" => !up.reading,
            "x" => !keeps_cut(up),
            _ => false,
        };
    }
    false
}

/// Something other than the shell is what a paste would land in: a box with a
/// caret takes it, and a document being read swallows it, because the pane's
/// paste writes to the shell and nothing reaches the shell while it is read.
///
/// An agent's bench takes one with or without a draft open: a paste there
/// starts the draft, as a letter does, and nothing on that face reaches the
/// agent until it is sent.
fn keeps_paste(up: &Up) -> bool {
    keeps_cut(up) || (up.bench && up.agent)
}

/// Whether a cut has a box to happen in, or a document to stop at, rather than
/// the terminal.
fn keeps_cut(up: &Up) -> bool {
    note_caret(up) || up.sticky || up.rename || up.reading || (up.bench && up.bench_caret)
}

/// A size step from the keyboard, and what it sizes.
///
/// ctrl+wheel sizes whatever the pointer is standing on. A key has no pointer,
/// so the keyboard names the two places instead, one notch per press so that
/// both hands travel alike.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Size {
    /// `ctrl+=` / `ctrl+-`: the highlighted pane's own content, as ctrl+wheel
    /// over its screen turns it.
    Pane(f32),
    /// `ctrl+shift+=` / `ctrl+shift+-`: the outer scale, as ctrl+wheel over the
    /// chrome turns it.
    Outer(f32),
}

/// Which size chord this keystroke is, if any, in signed wheel notches.
///
/// The shifted pair arrives spelled two ways, and both are the same press. The
/// desktop names a shifted symbol by what it types and drops the shift
/// (gpui keeps shift only on letters), so ctrl+shift+= reaches a pane as ctrl
/// and `+`, and ctrl+shift+- as ctrl and `_`. gpui's parser, which is how a
/// test or a keymap writes a chord, keeps the shift and the unshifted key. A
/// table that knew one spelling would pass its tests and do nothing on the
/// desktop, or the other way round.
///
/// Nothing a program could ask for is taken. With no keyboard protocol, ctrl+=
/// and ctrl+- reached the shell as a bare `=` and `-`, and the `^_` of
/// ctrl+shift+- carries no character, so the encoder sent nothing for it.
pub fn size_chord(k: &Key) -> Option<Size> {
    if !k.control || k.alt || k.platform || k.function {
        return None;
    }
    Some(match (k.key, k.shift) {
        ("=", false) => Size::Pane(1.0),
        ("-", false) => Size::Pane(-1.0),
        ("+", _) | ("=", true) => Size::Outer(1.0),
        ("_", _) | ("-", true) => Size::Outer(-1.0),
        _ => return None,
    })
}

/// The plain named keys that TYPE into a program — the overlay swallows them
/// so they never reach the terminal or the workbench composer behind it.
/// Enter is not here: it is a verb (done), handled beside escape.
///
/// Parker, 2026-10-16: *"RETURN from the active painter interface should not get
/// consumed by the terminal OR WORKBENCH!"* — Return passed straight through,
/// because the overlay claimed only single characters, and this table was
/// written so the next key like it is not found the same way.
pub const PAINT_SWALLOWS: [&str; 4] = ["tab", "space", "backspace", "delete"];

/// Does the raised paint overlay claim this keystroke?
///
/// Mirrors what `TerminalView::paint_key` would do with it: escape and enter
/// fold the overlay, a plain arrow walks the wall, a plain single character is
/// either a chord on the shelf or a deliberate no-op, and a plain key that would
/// type ([`PAINT_SWALLOWS`]) is eaten. Everything else passes, so the overlay is
/// never a trap — a modified chord still reaches its owner while the cards are
/// up, and so do the function and paging keys.
fn paints(k: &Key) -> bool {
    if k.key == "escape" {
        return true;
    }
    if k.control || k.alt || k.platform {
        return false;
    }
    matches!(k.key, "left" | "right" | "up" | "down" | "enter")
        || PAINT_SWALLOWS.contains(&k.key)
        || k.key.chars().count() == 1
}

/// A paging gesture, independent of which view answers it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Paging {
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// Which way a paging keystroke moves a view, or `None` for anything else.
///
/// Plain PageUp/PageDown page; ctrl+Home / ctrl+End jump to the ends. Any other
/// modifier combination is someone else's chord (ctrl+PageUp switches tabs, plain
/// Home/End belong to the shell), so it must NOT match here.
///
/// One table for two readers — the FOCUS modal's claim above, and the pane's own
/// scrollback keys — because they are the same four gestures and a second copy is
/// how one of them quietly stops matching.
pub fn paging(k: &Key) -> Option<Paging> {
    if k.alt || k.shift || k.platform || k.function {
        return None;
    }
    Some(match (k.key, k.control) {
        ("pageup", false) => Paging::PageUp,
        ("pagedown", false) => Paging::PageDown,
        ("home", true) => Paging::Top,
        ("end", true) => Paging::Bottom,
        _ => return None,
    })
}

/// What a key does to a document being read ([`Layer::Reading`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReadKey {
    /// A wheel notch: `-1` towards the top.
    Line(i8),
    /// Most of the view.
    Page(i8),
    /// The top (`-1`) or the end (`1`).
    End(i8),
    /// The next (`1`) or previous section, figure or decision.
    Target(i8),
    /// The next or previous decision with no CONCUR stamp yet.
    Decision(i8),
    /// Write a note on the selected target.
    Note,
    /// Stamp the selected decision, or lift its stamp.
    Concur,
    /// Copy the notes map.
    CopyMap,
    /// Send the notes to the agent beside the document, and close it: Parker,
    /// 2026-11-02, *"assume that send means done and close in a single
    /// keystroke"*.
    Send,
    ZoomIn,
    ZoomOut,
    Fit,
    Actual,
    /// Put away one thing: a draft, a selection, a clip, then the document.
    Escape,
}

impl ReadKey {
    /// Whether it writes on the page: a note, or the CONCUR stamp an agent
    /// reads as approval.
    pub fn marks(self) -> bool {
        matches!(self, ReadKey::Note | ReadKey::Concur)
    }
}

/// The reading keys. `None` is a key the document swallows and does nothing
/// with: nothing reaches the shell while a document is read.
///
/// Plain letters are free here because the frame takes every key the window
/// and the pane leave, which is why reading needs no prefix. Ctrl+Shift+Enter
/// stays the send it is everywhere else ([`send_chord`]), so the note box and
/// the page share one send; Ctrl+↑/↓ and Ctrl+Home/End keep the moves they
/// make on the square and in the reader.
pub fn read_key(key: &str, control: bool, shift: bool, alt: bool) -> Option<ReadKey> {
    use ReadKey::*;
    if alt {
        return None;
    }
    if send_chord(key, control, shift, alt) {
        return Some(Send);
    }
    if control {
        if let Some(mv) = glow_chord(key, control, shift, alt) {
            return Some(match mv {
                GlowMove::Step(d) => Line(d),
                GlowMove::Page(d) => Page(d),
            });
        }
        return match key {
            "home" => Some(End(-1)),
            "end" => Some(End(1)),
            _ => None,
        };
    }
    let back = if shift { -1 } else { 1 };
    Some(match key {
        "j" | "down" if !shift => Line(1),
        "k" | "up" if !shift => Line(-1),
        "space" => Page(back),
        "pagedown" => Page(1),
        "pageup" => Page(-1),
        "home" => End(-1),
        "end" => End(1),
        "g" => End(if shift { 1 } else { -1 }),
        "tab" => Target(back),
        "]" | "}" => Decision(1),
        "[" | "{" => Decision(-1),
        "enter" if !shift => Note,
        "c" if !shift => Concur,
        "y" if !shift => CopyMap,
        "escape" => Escape,
        "+" | "=" => ZoomIn,
        "-" if !shift => ZoomOut,
        "0" if !shift => Fit,
        "1" if !shift => Actual,
        _ => return None,
    })
}

/// Whether a key, pressed over a page an agent opened, shows that a person is
/// reading that page rather than still typing the prompt it opened over.
///
/// The keys nobody types in a sentence: the arrows up and down, the paging keys
/// and Home and End. A letter, Space, Tab, Enter and `]` are all typed in
/// prompts, so none of them counts, however much it moves the page.
pub fn reading_hand(key: &str, alt: bool) -> bool {
    !alt && matches!(key, "up" | "down" | "pageup" | "pagedown" | "home" | "end")
}

/// `shift+pgup` / `shift+pgdn`: page this pane's scrollback, in EVERY pane.
///
/// Plain PgUp/PgDn page only agent panes, because a shell keeps them (Arch's
/// inputrc binds PgUp to history search). Shift+PgUp is the chord every other
/// terminal on Linux uses to page its own history, and no shell binding wants
/// it, so it is the keyboard's way back up a shell's output. Like the plain
/// pair it defers to a program that owns its own view — the caller checks.
pub fn shift_page(k: &Key) -> Option<Paging> {
    if !k.shift || k.alt || k.control || k.platform || k.function {
        return None;
    }
    match k.key {
        "pageup" => Some(Paging::PageUp),
        "pagedown" => Some(Paging::PageDown),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hand on an agent's page is a key no prompt is typed with: never a
    /// letter, a digit, a sign, Space, Tab, Enter or Escape, with or without
    /// Shift or Ctrl.
    #[test]
    fn no_key_a_prompt_is_typed_with_is_a_hand_on_a_page() {
        let typed = "abcdefghijklmnopqrstuvwxyz0123456789-=[]{};',./\\`+"
            .chars()
            .map(String::from)
            .chain(
                [
                    "space",
                    "tab",
                    "enter",
                    "escape",
                    "backspace",
                    "delete",
                    "left",
                    "right",
                ]
                .map(String::from),
            );
        for key in typed {
            assert!(!reading_hand(&key, false), "{key}");
        }
        for key in ["up", "down", "pageup", "pagedown", "home", "end"] {
            assert!(reading_hand(key, false), "{key}");
            assert!(!reading_hand(key, true), "alt+{key}");
        }
    }

    /// A plain, unmodified key that types a character.
    fn ch(key: &str) -> Key<'_> {
        Key {
            key,
            types_char: true,
            ..Key::default()
        }
    }

    /// A named key with no character and no modifiers.
    fn named(key: &str) -> Key<'_> {
        Key {
            key,
            ..Key::default()
        }
    }

    fn ctrl(key: &str) -> Key<'_> {
        Key {
            key,
            control: true,
            ..Key::default()
        }
    }

    fn ctrl_shift(key: &str) -> Key<'_> {
        Key {
            key,
            control: true,
            shift: true,
            ..Key::default()
        }
    }

    fn alt(key: &str) -> Key<'_> {
        Key {
            key,
            alt: true,
            ..Key::default()
        }
    }

    /// Shift+Insert: the old paste chord, and the one Omarchy's clipboard
    /// manager types after it puts the chosen entry on the clipboard.
    fn shift_insert() -> Key<'static> {
        Key {
            key: "insert",
            shift: true,
            ..Key::default()
        }
    }

    /// The pane is showing its workbench.
    fn on_bench() -> Up {
        Up {
            bench: true,
            ..Up::default()
        }
    }

    #[test]
    fn a_plain_enter_takes_back_a_pane_shown_elsewhere_and_nothing_above_it_loses_its_enter() {
        let enter = Key {
            key: "enter",
            ..Key::default()
        };
        let held = Up {
            elsewhere: true,
            ..Up::default()
        };
        assert_eq!(route(&enter, &held), Layer::Elsewhere);
        assert_eq!(
            route(&enter, &Up::default()),
            Layer::Terminal,
            "only a held pane"
        );
        // Every other key in a held pane falls to the terminal, where it is dropped.
        let a = Key {
            key: "a",
            types_char: true,
            ..Key::default()
        };
        assert_eq!(route(&a, &held), Layer::Terminal);
        // A chord is not the gesture.
        for chord in [
            Key {
                shift: true,
                ..enter
            },
            Key {
                control: true,
                ..enter
            },
            Key { alt: true, ..enter },
        ] {
            assert_ne!(route(&chord, &held), Layer::Elsewhere, "{chord:?}");
        }
        // A note being written, a rename box and the bench keep their Enter.
        for (up, layer) in [
            (
                Up {
                    sticky: true,
                    ..held
                },
                Layer::Sticky,
            ),
            (
                Up {
                    rename: true,
                    ..held
                },
                Layer::Rename,
            ),
            (
                Up {
                    bench: true,
                    ..held
                },
                Layer::Bench,
            ),
            (
                Up {
                    document: true,
                    ..held
                },
                Layer::Document,
            ),
        ] {
            assert_eq!(route(&enter, &up), layer);
        }
        // Scroll mode would swallow it with nothing to scroll: Enter still
        // takes the pane back (cross-provider review).
        let scrolling = Up {
            scroll: true,
            ..held
        };
        assert_eq!(route(&enter, &scrolling), Layer::Elsewhere);
        // F1 and the window's chords still work from a held pane.
        let f1 = Key {
            key: "f1",
            function: true,
            ..Key::default()
        };
        assert_eq!(route(&f1, &held), Layer::Help);
    }

    #[test]
    fn human_turn_arrows_belong_only_to_agent_terminals() {
        for key in ["up", "down"] {
            let agent = Up {
                agent: true,
                ..Up::default()
            };
            assert_eq!(route(&ctrl(key), &agent), Layer::Window);
            assert_eq!(route(&ctrl(key), &Up::default()), Layer::Terminal);
            assert_eq!(route(&alt(key), &agent), Layer::Window);
            assert!(!human_turn_chord(&alt(key)));
            assert!(!human_turn_chord(&ctrl_shift(key)));
            for up in [
                Up {
                    sticky: true,
                    ..agent
                },
                Up {
                    rename: true,
                    ..agent
                },
                Up {
                    document: true,
                    ..agent
                },
                Up {
                    bench: true,
                    ..agent
                },
                Up {
                    float: true,
                    float_caret: true,
                    ..agent
                },
                Up {
                    paint: true,
                    ..agent
                },
            ] {
                assert_ne!(route(&ctrl(key), &up), Layer::Window);
            }
            assert_eq!(
                route(
                    &ctrl(key),
                    &Up {
                        reader: true,
                        ..agent
                    }
                ),
                Layer::Window
            );
        }
        for key in ["left", "right", "c", "home", "end", "pageup", "pagedown"] {
            assert!(!human_turn_chord(&ctrl(key)));
        }
    }

    // ── the ladder, as a whole ──────────────────────────────────────────────

    /// Nothing up, nothing claimed: the key is the terminal's.
    #[test]
    fn an_unclaimed_key_is_the_terminals() {
        assert_eq!(route(&ch("a"), &Up::default()), Layer::Terminal);
        assert_eq!(route(&ctrl("c"), &Up::default()), Layer::Terminal);
        assert_eq!(route(&named("escape"), &Up::default()), Layer::Terminal);
        assert_eq!(route(&named("f5"), &Up::default()), Layer::Terminal);
    }

    /// Every surface, alone, with a key it claims.
    #[test]
    #[allow(clippy::type_complexity)]
    fn a_surface_that_is_alone_gets_what_it_claims() {
        let cases: [(fn(&mut Up), Key, Layer); 9] = [
            (|u| u.paint = true, ch("r"), Layer::Paint),
            (|u| u.ctx_menu = true, named("escape"), Layer::CtxMenu),
            (|u| u.header_menu = true, named("escape"), Layer::HeaderMenu),
            (|u| u.reader = true, named("pageup"), Layer::Reader),
            (|u| u.sticky = true, ch("a"), Layer::Sticky),
            (|u| u.rename = true, ch("a"), Layer::Rename),
            (|u| u.float = true, named("escape"), Layer::Float),
            (|u| u.document = true, ch("a"), Layer::Document),
            (|u| u.bench = true, ch("a"), Layer::Bench),
        ];
        for (set, key, want) in cases {
            let mut up = Up::default();
            set(&mut up);
            assert_eq!(route(&key, &up), want, "alone: {want:?}");
        }
    }

    /// The ladder is total and monotone over every combination of state.
    ///
    /// All 131,072 state combinations against a corpus of sixteen keys, and the
    /// answer is always the FIRST rung that claims — the whole contract stated
    /// as a property rather than as rows. A variant moved in the enum fails this
    /// without anybody having to remember to add a case for it.
    #[test]
    fn the_topmost_claiming_layer_always_wins() {
        let keys = [
            named("f1"),
            alt("k"),
            alt("w"),
            ch("a"),
            named("escape"),
            ctrl("c"),
            ctrl("w"),
            ctrl_shift("b"),
            alt("s"),
            named("pageup"),
            named("left"),
            named("enter"),
            ctrl_shift("enter"),
            ctrl("v"),
            ctrl_shift("v"),
            shift_insert(),
        ];
        for bits in 0u32..262144 {
            let up = Up {
                elsewhere: false,
                bench_caret: bits & 131072 != 0,
                agent: bits & 8192 != 0,
                paint: bits & 1 != 0,
                ctx_menu: bits & 2 != 0,
                header_menu: bits & 4 != 0,
                reader: bits & 8 != 0,
                sticky: bits & 16 != 0,
                rename: bits & 32 != 0,
                note: bits & 64 != 0,
                bench: bits & 128 != 0,
                float: bits & 256 != 0,
                document: bits & 512 != 0,
                float_caret: bits & 1024 != 0,
                float_sends: bits & 2048 != 0,
                doc_caret: bits & 4096 != 0,
                scroll: bits & 16384 != 0,
                reading: bits & 32768 != 0,
                ask: bits & 65536 != 0,
            };
            for k in &keys {
                let want = LADDER
                    .iter()
                    .find(|(_, claims)| claims(k, &up))
                    .map(|(l, _)| *l)
                    .unwrap_or(Layer::Terminal);
                assert_eq!(route(k, &up), want, "bits={bits:08b} key={k:?}");
            }
        }
    }

    /// The table's order is the enum's order, probed PAIRWISE.
    ///
    /// The obvious version of this raises each layer on its own and checks the
    /// answers come back in ascending order. That version does not work: with one
    /// layer up, `route` returns that layer's variant whatever position its row
    /// occupies, so swapping two adjacent rows passes it. Raising a PAIR is what
    /// distinguishes them — with both claiming, the answer has to be the one
    /// declared earlier. `Layer` derives `Ord` so the assertion can be stated
    /// against the declaration itself rather than against a second list that
    /// could drift in the same way.
    #[test]
    fn of_any_two_layers_the_earlier_declared_one_wins() {
        // Escape is claimed by every one of these, which is what lets them be
        // compared pairwise at all.
        let setters: [fn(&mut Up); 11] = [
            |u| u.paint = true,
            |u| u.ctx_menu = true,
            |u| u.header_menu = true,
            |u| u.ask = true,
            |u| u.reader = true,
            |u| u.sticky = true,
            |u| u.rename = true,
            |u| u.reading = true,
            |u| u.float = true,
            |u| u.document = true,
            |u| u.bench = true,
        ];
        let k = named("escape");
        for (i, set_i) in setters.iter().enumerate() {
            for set_j in setters.iter().skip(i + 1) {
                let mut both = Up::default();
                set_i(&mut both);
                set_j(&mut both);
                let alone_i = {
                    let mut u = Up::default();
                    set_i(&mut u);
                    route(&k, &u)
                };
                let alone_j = {
                    let mut u = Up::default();
                    set_j(&mut u);
                    route(&k, &u)
                };
                assert!(
                    alone_i < alone_j,
                    "{alone_i:?} is declared before {alone_j:?} but does not order before it"
                );
                assert_eq!(
                    route(&k, &both),
                    alone_i,
                    "with {alone_i:?} and {alone_j:?} both claiming, the earlier one must take it"
                );
            }
        }
    }

    #[test]
    fn terminal_launcher_chord_belongs_to_the_pane_on_every_face() {
        for up in [
            Up::default(),
            Up {
                bench: true,
                ..Up::default()
            },
            Up {
                document: true,
                ..Up::default()
            },
            Up {
                sticky: true,
                ..Up::default()
            },
            Up {
                rename: true,
                ..Up::default()
            },
        ] {
            assert_eq!(route(&alt("a"), &up), Layer::PaneChord);
        }
        assert_eq!(route(&ctrl("a"), &Up::default()), Layer::Terminal);
        assert_eq!(route(&ch("a"), &Up::default()), Layer::Terminal);
        assert_eq!(route(&ctrl_shift("a"), &Up::default()), Layer::PaneChord);
        assert!(!pane_chord(
            &Key {
                shift: true,
                ..alt("a")
            },
            &Up::default()
        ));
    }

    /// Alt+L and Alt+G inspect the whole window, so no surface a pane can stack — a
    /// bench, a document, a note being written, a rename box — may keep it.
    /// The shell never sees it either: `keystroke_bytes` refuses every window
    /// chord, which is what keeps `ESC l` out of the PTY.
    #[test]
    fn the_window_inspection_chords_belong_to_the_window_on_every_face() {
        for up in [
            Up::default(),
            Up {
                bench: true,
                ..Up::default()
            },
            Up {
                document: true,
                ..Up::default()
            },
            Up {
                sticky: true,
                ..Up::default()
            },
            Up {
                rename: true,
                ..Up::default()
            },
            Up {
                float: true,
                float_caret: true,
                ..Up::default()
            },
        ] {
            for key in ["l", "g"] {
                assert_eq!(route(&alt(key), &up), Layer::Window, "alt+{key}: {up:?}");
            }
            assert_eq!(route(&alt("G"), &up), Layer::Window, "alt+G: {up:?}");
        }
        assert_eq!(route(&ch("l"), &Up::default()), Layer::Terminal);
        assert_eq!(route(&ch("g"), &Up::default()), Layer::Terminal);
        assert_eq!(
            route(&ctrl("l"), &Up::default()),
            Layer::Terminal,
            "ctrl+l clears"
        );
    }

    // ── the size chords ─────────────────────────────────────────────────────

    /// ctrl with `=` or `-` is a size step, in both spellings of the shifted
    /// pair, and nothing that merely shares a key with one is.
    #[test]
    fn the_size_chords_are_ctrl_with_equals_or_minus() {
        // As the desktop reports them: the shifted pair by what it types.
        assert_eq!(size_chord(&ctrl("=")), Some(Size::Pane(1.0)));
        assert_eq!(size_chord(&ctrl("-")), Some(Size::Pane(-1.0)));
        assert_eq!(size_chord(&ctrl("+")), Some(Size::Outer(1.0)));
        assert_eq!(size_chord(&ctrl("_")), Some(Size::Outer(-1.0)));
        // As gpui's parser spells the same two presses.
        assert_eq!(size_chord(&ctrl_shift("=")), Some(Size::Outer(1.0)));
        assert_eq!(size_chord(&ctrl_shift("-")), Some(Size::Outer(-1.0)));

        let ctrl_and = |key, alt, platform| Key {
            key,
            control: true,
            alt,
            platform,
            ..Key::default()
        };
        for k in [
            ch("="),
            ch("-"),
            ch("+"),
            ch("_"),
            alt("="),
            alt("-"),
            // ctrl+alt is the window's, and super is the desktop's.
            ctrl_and("=", true, false),
            ctrl_and("-", false, true),
        ] {
            assert_eq!(size_chord(&k), None, "{k:?} is not a size chord");
        }
    }

    /// A size chord is the pane's whatever is stacked on it. A box with a
    /// caret, a document, the bench and the paint overlay all let it past, so
    /// it types into neither the thing on top nor the shell underneath, and
    /// the keys it is made of still type.
    #[test]
    fn the_size_chords_are_the_panes_over_everything_it_stacks() {
        let stacks = [
            Up::default(),
            on_bench(),
            floating(),
            Up {
                float: true,
                float_caret: true,
                ..Up::default()
            },
            Up {
                document: true,
                doc_caret: true,
                ..Up::default()
            },
            Up {
                sticky: true,
                ..Up::default()
            },
            Up {
                rename: true,
                ..Up::default()
            },
            Up {
                paint: true,
                ..Up::default()
            },
            Up {
                reader: true,
                ..Up::default()
            },
        ];
        for up in stacks {
            for k in [
                ctrl("="),
                ctrl("-"),
                ctrl("+"),
                ctrl("_"),
                ctrl_shift("="),
                ctrl_shift("-"),
            ] {
                assert_eq!(route(&k, &up), Layer::PaneChord, "{k:?} over {up:?}");
            }
            for k in [ch("="), ch("-"), ch("+"), ch("_")] {
                assert_ne!(
                    route(&k, &up),
                    Layer::PaneChord,
                    "{k:?} still types, over {up:?}"
                );
            }
        }
    }

    // ── the floating document ───────────────────────────────────────────────

    fn floating() -> Up {
        Up {
            float: true,
            ..Up::default()
        }
    }

    // ── a document being read ───────────────────────────────────────────────

    /// A page lent to the FOCUS frame from a square, as a person opening an
    /// artifact leaves it: the square is up, the reader is not claiming.
    fn reading() -> Up {
        Up {
            agent: true,
            float: true,
            float_sends: true,
            reading: true,
            ..Up::default()
        }
    }

    /// Nothing a person types while reading reaches the shell: a letter, Enter,
    /// Ctrl+C and the find and cut chords all stop at the document. Parker
    /// concurred on 2026-11-02 that Ctrl+C is swallowed too.
    #[test]
    fn a_document_being_read_takes_every_key_the_chords_leave() {
        let up = reading();
        for k in [
            ch("j"),
            ch("c"),
            named("enter"),
            named("tab"),
            named("escape"),
            named("pageup"),
            ctrl("c"),
            ctrl("f"),
            ctrl("x"),
            ctrl("up"),
            ctrl_shift("enter"),
        ] {
            assert_eq!(route(&k, &up), Layer::Reading, "{k:?}");
        }
    }

    /// The window's and the pane's chords keep working over the frame, the
    /// sibling's navigation keys among them: reading must never swallow the
    /// key that moves you somewhere else.
    #[test]
    fn the_window_and_pane_chords_pass_over_a_document_being_read() {
        let up = reading();
        assert_eq!(route(&named("f1"), &up), Layer::Help);
        assert_eq!(route(&alt("k"), &up), Layer::Face);
        for k in [
            alt("left"),
            alt("r"),
            alt("l"),
            alt("w"),
            alt("o"),
            alt("q"),
            alt("e"),
            alt("0"),
        ] {
            assert_eq!(route(&k, &up), Layer::Window, "{k:?}");
        }
        for k in [alt("a"), alt("s"), ctrl("w"), ctrl_shift("t")] {
            assert_eq!(route(&k, &up), Layer::PaneChord, "{k:?}");
        }
    }

    /// The window switches and moves tabs on these. With no document up they
    /// stay the terminal's to type and bubble, and only a document that would
    /// otherwise keep them has to hand them on.
    #[test]
    fn tab_chords_leave_a_document_being_read_for_the_window() {
        for k in [
            ctrl("pageup"),
            ctrl("pagedown"),
            ctrl_shift("pageup"),
            ctrl_shift("pagedown"),
        ] {
            assert_eq!(route(&k, &reading()), Layer::Window, "{k:?}");
            assert_eq!(route(&k, &Up::default()), Layer::Terminal, "{k:?}");
        }
        assert_eq!(route(&named("pageup"), &reading()), Layer::Reading);
    }

    /// The pane's paste writes to the shell, and nothing reaches the shell
    /// while a document is read. With a note being written the note takes it,
    /// and that also happens on the Reading rung.
    #[test]
    fn a_paste_stops_at_a_document_being_read() {
        let caret = Up {
            float_caret: true,
            ..reading()
        };
        for k in [ctrl_shift("v"), shift_insert()] {
            assert_eq!(route(&k, &reading()), Layer::Reading, "{k:?}");
            assert_eq!(route(&k, &caret), Layer::Reading, "{k:?}");
            assert_eq!(route(&k, &Up::default()), Layer::PaneChord, "{k:?}");
        }
    }

    /// Ctrl+↑/↓ steps your own turns in an agent pane, and scrolls a document
    /// being read instead: the document is what is in front of you.
    #[test]
    fn ctrl_arrows_scroll_the_document_being_read_not_the_turns() {
        let k = ctrl("up");
        let agent = Up {
            agent: true,
            ..Up::default()
        };
        assert_eq!(route(&k, &agent), Layer::Window);
        assert_eq!(route(&k, &reading()), Layer::Reading);
    }

    /// A question about the browser takes Enter and Escape and nothing else:
    /// Alt+O raises the rail over it, and a letter still reaches the shell.
    #[test]
    fn a_question_about_the_browser_takes_enter_and_escape_only() {
        let up = Up {
            ask: true,
            ..Up::default()
        };
        assert_eq!(route(&named("enter"), &up), Layer::Ask);
        assert_eq!(route(&named("escape"), &up), Layer::Ask);
        assert_eq!(route(&alt("o"), &up), Layer::Window);
        assert_eq!(route(&ch("a"), &up), Layer::Terminal);
        assert_eq!(route(&ctrl("enter"), &up), Layer::Terminal);
    }

    /// The keys a document being read answers to, and the ones it swallows.
    #[test]
    fn the_reading_keys() {
        use ReadKey::*;
        let rk = |key, control, shift| read_key(key, control, shift, false);
        assert_eq!(rk("j", false, false), Some(Line(1)));
        assert_eq!(rk("down", false, false), Some(Line(1)));
        assert_eq!(rk("k", false, false), Some(Line(-1)));
        assert_eq!(rk("space", false, false), Some(Page(1)));
        assert_eq!(rk("space", false, true), Some(Page(-1)));
        assert_eq!(rk("g", false, false), Some(End(-1)));
        assert_eq!(rk("g", false, true), Some(End(1)));
        assert_eq!(rk("tab", false, false), Some(Target(1)));
        assert_eq!(rk("tab", false, true), Some(Target(-1)));
        assert_eq!(rk("]", false, false), Some(Decision(1)));
        assert_eq!(rk("[", false, false), Some(Decision(-1)));
        assert_eq!(rk("enter", false, false), Some(Note));
        assert_eq!(rk("c", false, false), Some(Concur));
        assert_eq!(rk("y", false, false), Some(CopyMap));
        assert_eq!(rk("enter", true, true), Some(Send));
        assert_eq!(rk("up", true, false), Some(Line(-1)));
        assert_eq!(rk("down", true, true), Some(Page(1)));
        assert_eq!(rk("end", true, false), Some(End(1)));
        assert_eq!(rk("escape", false, false), Some(Escape));
        assert_eq!(rk("0", false, false), Some(Fit));
        // Swallowed: a key with no reading meaning, and Ctrl+C.
        assert_eq!(rk("q", false, false), None);
        assert_eq!(rk("c", true, false), None);
        // Alt is never the document's: the window and the pane own those.
        assert_eq!(read_key("o", false, false, true), None);
    }

    /// Escape closes the square before the shell underneath ever sees it, and
    /// a letter goes past it to the shell: reading beside a prompt means you
    /// can still type at the prompt.
    #[test]
    fn escape_closes_a_floating_document_before_it_reaches_the_terminal() {
        assert_eq!(route(&named("escape"), &floating()), Layer::Float);
        assert_eq!(route(&ch("a"), &floating()), Layer::Terminal);
        assert_eq!(route(&ctrl("c"), &floating()), Layer::Terminal);
        assert_eq!(route(&named("enter"), &floating()), Layer::Terminal);
    }

    /// ctrl+w is the document box's close while one is up, and ^W otherwise;
    /// the tab's close is ctrl+shift+w whether a box is up or not.
    #[test]
    fn ctrl_w_closes_the_box_and_ctrl_shift_w_the_tab() {
        let up = floating();
        assert_eq!(route(&ctrl("w"), &up), Layer::PaneChord, "the box on top");
        assert_eq!(route(&ctrl_shift("w"), &up), Layer::PaneChord);
        assert_eq!(
            route(&ctrl("w"), &Up::default()),
            Layer::Terminal,
            "no box: ^W reaches the shell as werase"
        );
        assert_eq!(route(&ctrl_shift("w"), &Up::default()), Layer::PaneChord);
        assert_eq!(
            route(&ctrl("w"), &on_bench()),
            Layer::Bench,
            "no box on the bench: the composer's kill-word"
        );
        let writing = Up {
            float_caret: true,
            ..floating()
        };
        assert_eq!(
            route(&ctrl("w"), &writing),
            Layer::Float,
            "a note being written in the box hears the chord first"
        );
    }

    /// ctrl+shift+enter is ↪ over a square whose bar draws the button, and
    /// goes where it always went over one that does not — or with no square
    /// at all. The window's and the pane's chords still pass it by.
    #[test]
    fn ctrl_shift_enter_is_the_squares_only_while_it_draws_send() {
        let send = ctrl_shift("enter");
        let mut up = floating();
        assert_eq!(route(&send, &up), Layer::Terminal, "no button, no claim");
        up.float_sends = true;
        assert_eq!(route(&send, &up), Layer::Float);
        up.bench = true;
        assert_eq!(route(&send, &up), Layer::Float, "over the bench too");
        assert_eq!(
            route(&named("enter"), &up),
            Layer::Bench,
            "plain enter is the bench's"
        );
        assert_eq!(route(&ctrl("enter"), &up), Layer::Bench, "and ctrl+enter");
        let stray = Up {
            float_sends: true,
            ..Up::default()
        };
        assert_eq!(route(&send, &stray), Layer::Terminal, "it is the square's");
        assert!(send_chord("enter", true, true, false));
        assert!(!send_chord("enter", true, true, true), "not with alt");
        assert!(
            !send_chord("enter", true, false, false),
            "ctrl+enter adds a note"
        );
    }

    /// A note being written in a brief floating over the terminal is a caret:
    /// every letter, Enter and ctrl+c go to it and not to the shell under the
    /// square, while the window's and the pane's chords still work.
    #[test]
    fn a_note_being_written_in_a_float_takes_every_key_but_the_chords() {
        let mut up = floating();
        up.float_caret = true;
        for k in [
            ch("a"),
            named("enter"),
            ctrl("c"),
            named("backspace"),
            named("escape"),
        ] {
            assert_eq!(route(&k, &up), Layer::Float, "{k:?}");
        }
        assert_eq!(route(&alt("w"), &up), Layer::Window);
        assert_eq!(route(&ctrl_shift("w"), &up), Layer::PaneChord);
        assert_eq!(
            route(&ctrl("w"), &up),
            Layer::Float,
            "the note's, not the close"
        );
        assert_eq!(route(&alt("k"), &up), Layer::Face);
        // With no float the caret claims nothing: it is the float's.
        let stray = Up {
            float_caret: true,
            ..Up::default()
        };
        assert_eq!(route(&ch("a"), &stray), Layer::Terminal);
    }

    /// ctrl for the floating square, alt for the panes, ctrl+alt for the left
    /// spine. ctrl+↑/↓ and ctrl+shift+↑/↓ are the square's only while one
    /// floats; ctrl+PageUp/PageDown still switch tabs over it, and with no
    /// square the arrows are the shell's again.
    #[test]
    fn ctrl_arrows_turn_the_floating_square_and_nothing_else() {
        let up = floating();
        for k in [
            ctrl("up"),
            ctrl("down"),
            ctrl_shift("up"),
            ctrl_shift("down"),
        ] {
            assert_eq!(route(&k, &up), Layer::Float, "{k:?} over a square");
            assert_eq!(
                route(&k, &Up::default()),
                Layer::Terminal,
                "{k:?} with none"
            );
        }
        assert_eq!(
            glow_chord("up", true, false, false),
            Some(GlowMove::Step(-1))
        );
        assert_eq!(
            glow_chord("down", true, true, false),
            Some(GlowMove::Page(1))
        );
        assert_eq!(
            route(&ctrl("pageup"), &up),
            Layer::Terminal,
            "the tabs' chord"
        );
        assert_eq!(route(&ctrl("left"), &up), Layer::Terminal, "word motion");
        assert_eq!(route(&alt("up"), &up), Layer::Window, "pane focus");
        let spine = Key {
            key: "up",
            control: true,
            alt: true,
            ..Key::default()
        };
        assert_eq!(route(&spine, &up), Layer::Window, "the left spine");
        assert_eq!(glow_chord("up", true, false, true), None);
        assert_eq!(
            route(&named("up"), &up),
            Layer::Terminal,
            "a plain arrow is the shell's"
        );
    }

    /// Every paste chord goes to a note being written, on the square and on
    /// the Document face: ctrl+v, ctrl+shift+v and shift+insert, the three that
    /// Omarchy's Super+V and its clipboard manager arrive as. ctrl+shift+v used
    /// to be the pane's even then, and the pane pastes into the terminal under
    /// the square. With no note being written it is the pane's again, and a
    /// caret in a square that is not up claims nothing.
    #[test]
    fn a_note_being_written_takes_every_paste_chord_on_either_seat() {
        let pastes = [ctrl("v"), ctrl_shift("v"), shift_insert()];
        let mut float = floating();
        float.float_caret = true;
        let doc = Up {
            document: true,
            doc_caret: true,
            ..Up::default()
        };
        for k in &pastes {
            assert_eq!(route(k, &float), Layer::Float, "{k:?} on the square");
            assert_eq!(route(k, &doc), Layer::Document, "{k:?} on the face");
        }
        assert_eq!(
            route(&ctrl_shift("v"), &floating()),
            Layer::PaneChord,
            "no note being written: the pane's paste"
        );
        assert_eq!(
            route(
                &ctrl_shift("v"),
                &Up {
                    document: true,
                    ..Up::default()
                }
            ),
            Layer::PaneChord,
            "on the face as well"
        );
        for stray in [
            Up {
                float_caret: true,
                ..Up::default()
            },
            Up {
                doc_caret: true,
                ..Up::default()
            },
        ] {
            assert_eq!(
                route(&ctrl_shift("v"), &stray),
                Layer::PaneChord,
                "{stray:?}"
            );
        }
        assert_eq!(
            route(&ctrl_shift("c"), &float),
            Layer::PaneChord,
            "the pane's other chords still work over a note"
        );
    }

    /// A sticky note being written is a third caret over the terminal. The
    /// paste chords go to it, the same as a note in the square, and the
    /// pane's other chords still do.
    #[test]
    fn a_sticky_note_being_written_takes_every_paste_chord() {
        let up = Up {
            sticky: true,
            ..Up::default()
        };
        for k in [ctrl("v"), ctrl_shift("v"), shift_insert()] {
            assert_eq!(route(&k, &up), Layer::Sticky, "{k:?}");
        }
        assert_eq!(
            route(&ctrl_shift("c"), &up),
            Layer::PaneChord,
            "copy stays the pane's"
        );
        assert_eq!(
            route(&ctrl_shift("v"), &Up::default()),
            Layer::PaneChord,
            "with no note being written the paste is the pane's"
        );
    }

    /// The header rename box is a caret over the terminal too. Paste goes to
    /// the name, and the pane's other chords still do.
    #[test]
    fn a_header_being_renamed_takes_every_paste_chord() {
        let up = Up {
            rename: true,
            ..Up::default()
        };
        for k in [ctrl("v"), ctrl_shift("v"), shift_insert()] {
            assert_eq!(route(&k, &up), Layer::Rename, "{k:?}");
        }
        assert_eq!(
            route(&ctrl_shift("c"), &up),
            Layer::PaneChord,
            "copy stays the pane's"
        );
        assert_eq!(
            route(&ctrl_shift("v"), &Up::default()),
            Layer::PaneChord,
            "with the box closed the paste is the pane's"
        );
    }

    /// Omarchy's Super+C and Super+V arrive at a window it tags as a terminal
    /// as Ctrl+Insert and Shift+Insert (#892). On either face, with no caret
    /// up, both are the pane's: the copy and the paste that Ctrl+Shift+C and
    /// Ctrl+Shift+V are. Ctrl+Insert stays the pane's over a note being
    /// written, the way Ctrl+Shift+C does; a third modifier makes it nobody's.
    #[test]
    fn omarchys_universal_copy_and_paste_are_the_panes() {
        let copy = ctrl("insert");
        for up in [Up::default(), on_bench(), floating()] {
            assert_eq!(route(&copy, &up), Layer::PaneChord, "copy {up:?}");
            assert_eq!(
                route(&shift_insert(), &up),
                Layer::PaneChord,
                "paste {up:?}"
            );
        }
        for up in [
            Up {
                sticky: true,
                ..Up::default()
            },
            Up {
                rename: true,
                ..Up::default()
            },
        ] {
            assert_eq!(route(&copy, &up), Layer::PaneChord, "copy over {up:?}");
        }
        let neither = Key {
            key: "insert",
            control: true,
            shift: true,
            ..Key::default()
        };
        assert!(!pane_chord(&neither, &Up::default()));
        assert!(!pane_chord(
            &Key {
                key: "insert",
                ..Key::default()
            },
            &Up::default()
        ));
    }

    /// On the bench a paste and a cut are the draft's. The pane used to take
    /// all three chords first, and typed the clipboard, or `^X`, into the agent
    /// behind the bench (#1247). A bench with no agent has no draft to paste
    /// into; and a cut with no box open is the terminal's, as it always was.
    #[test]
    fn on_the_bench_a_paste_and_a_cut_are_the_drafts() {
        let agent = Up {
            agent: true,
            ..on_bench()
        };
        let writing = Up {
            bench_caret: true,
            ..agent
        };
        for up in [agent, writing] {
            for k in [ctrl("v"), ctrl_shift("v"), shift_insert()] {
                assert_eq!(route(&k, &up), Layer::Bench, "{k:?} over {up:?}");
            }
            assert_eq!(route(&ctrl_shift("c"), &up), Layer::PaneChord);
        }
        assert_eq!(route(&ctrl("x"), &writing), Layer::Bench);
        assert_eq!(route(&ctrl("x"), &agent), Layer::PaneChord);
        // A square over the bench with no note open in it leaves both alone.
        let under = Up {
            float: true,
            ..writing
        };
        assert_eq!(route(&shift_insert(), &under), Layer::Bench);
        assert_eq!(route(&ctrl("x"), &under), Layer::Bench);
    }

    /// Every other box on a pane keeps the cut from the shell too.
    #[test]
    fn a_cut_in_a_box_never_reaches_the_shell() {
        let boxes = [
            (
                Layer::Sticky,
                Up {
                    sticky: true,
                    ..Up::default()
                },
            ),
            (
                Layer::Rename,
                Up {
                    rename: true,
                    ..Up::default()
                },
            ),
            (
                Layer::Float,
                Up {
                    float_caret: true,
                    ..floating()
                },
            ),
        ];
        for (layer, up) in boxes {
            assert_eq!(route(&ctrl("x"), &up), layer, "{up:?}");
        }
    }

    /// A caret somewhere else on the pane keeps its own Escape: a note being
    /// written or a name being typed is reverted first, the square second.
    #[test]
    fn a_caret_elsewhere_on_the_pane_keeps_escape_over_a_float() {
        let mut up = floating();
        up.sticky = true;
        assert_eq!(route(&named("escape"), &up), Layer::Sticky);
        let mut up = floating();
        up.rename = true;
        assert_eq!(route(&named("escape"), &up), Layer::Rename);
        let mut up = floating();
        up.ctx_menu = true;
        assert_eq!(route(&named("escape"), &up), Layer::CtxMenu);
    }

    // ── the Document face ──────────────────────────────────────────────────

    fn on_document() -> Up {
        Up {
            document: true,
            ..Up::default()
        }
    }

    /// A pane showing a document takes every key the window and the pane do
    /// not: a letter, Enter, Escape and ctrl+c all stop at the document rather
    /// than reaching a shell nobody can see. The chords still work, and alt+k
    /// is the way back to the shell.
    #[test]
    fn the_document_face_claims_every_key_but_the_window_and_pane_chords() {
        let doc = on_document();
        for k in [
            ch("a"),
            ch("0"),
            named("enter"),
            named("escape"),
            named("pagedown"),
            named("down"),
            ctrl("c"),
            alt("m"),
        ] {
            assert_eq!(route(&k, &doc), Layer::Document, "{k:?}");
        }
        assert_eq!(route(&alt("w"), &doc), Layer::Window, "the window's chord");
        assert_eq!(
            route(&ctrl_shift("c"), &doc),
            Layer::PaneChord,
            "the pane's chord"
        );
        assert_eq!(
            route(&ctrl_shift("w"), &doc),
            Layer::PaneChord,
            "closing the tab"
        );
        assert_eq!(route(&alt("k"), &doc), Layer::Face, "alt+k to the shell");
        assert_eq!(route(&named("f1"), &doc), Layer::Help);
        assert_eq!(
            route(
                &ch("a"),
                &Up {
                    rename: true,
                    ..doc
                }
            ),
            Layer::Rename,
            "a caret in the header's rename box still takes its letters"
        );
    }

    // ── the bugs, as rows ───────────────────────────────────────────────────

    /// SIX KEYS, each of which reached the wrong layer on the workbench face.
    ///
    /// Five did nothing at all; the first typed into somebody's agent. Each is
    /// here as the case it was reported as, not as a general claim, so a reader
    /// can check them against their own memory of the bug.
    #[test]
    fn a_surface_over_the_bench_outranks_the_bench() {
        let bench = on_bench();

        // Right-click the title, type a name: the letters went to the agent.
        assert_eq!(
            route(
                &ch("m"),
                &Up {
                    rename: true,
                    ..bench
                }
            ),
            Layer::Rename,
            "the inline rename box is drawn on the workbench face and takes its own keys"
        );
        // A sticky note could not be started from the face you were reading.
        assert_eq!(
            route(&alt("s"), &bench),
            Layer::PaneChord,
            "alt+s sticks a note on either face"
        );
        // The panels, the bar and the rail were all dead there.
        assert_eq!(
            route(&ctrl_shift("b"), &bench),
            Layer::PaneChord,
            "ctrl+shift+b opens the left bar on either face"
        );
        assert_eq!(
            route(&ctrl_shift("w"), &bench),
            Layer::PaneChord,
            "ctrl+shift+w closes the tab on either face"
        );
        // The window's chords: the complaint that started this.
        assert_eq!(
            route(&alt("w"), &bench),
            Layer::Window,
            "the window's chords survive whichever face is on top"
        );
        // The paint cards, over a pane showing its bench.
        assert_eq!(
            route(
                &named("escape"),
                &Up {
                    paint: true,
                    ..bench
                }
            ),
            Layer::Paint,
            "the overlay is drawn across every pane, so it outranks one pane's face"
        );
        assert_eq!(
            route(
                &named("enter"),
                &Up {
                    paint: true,
                    ..bench
                }
            ),
            Layer::Paint,
            "return over the cards never reaches the bench composer"
        );
    }

    /// What the bench is asked for, it is still asked for first.
    ///
    /// The other half of the fix, and the one a careless version breaks: routing
    /// every key past the bench would leave the rail unwalkable and the composer
    /// unreachable. `ctrl+c` is the row that says where the floor is — the bench
    /// is asked, declines inside its own ladder, and the agent gets it.
    #[test]
    fn the_bench_is_still_asked_before_the_terminal() {
        let bench = on_bench();
        for k in [
            ch("a"),
            named("up"),
            named("tab"),
            named("enter"),
            named("escape"),
            ctrl("c"),
            alt("m"),
            alt("1"),
        ] {
            assert_eq!(route(&k, &bench), Layer::Bench, "{k:?}");
        }
        assert_eq!(
            route(&ctrl("c"), &Up::default()),
            Layer::Terminal,
            "…and on the terminal face the same key goes straight to the floor"
        );
    }

    // ── the claims ──────────────────────────────────────────────────────────

    #[test]
    fn the_windows_chords_are_never_a_panes_to_take() {
        for key in ["left", "right", "up", "down", "r", "v", "h", "w", "l", "g"] {
            assert!(
                window_chord(key, true, false),
                "alt+{key} is the window's: focus, split, close, FOCUS, LOOKUP"
            );
        }
        assert!(window_chord("up", true, true));
        assert!(window_chord("q", true, true), "the pair, not the letter");

        assert!(
            !window_chord("c", false, true),
            "ctrl+c must reach a running agent"
        );
        assert!(
            !window_chord("b", true, false),
            "alt+b is readline's word-back, which the composer mirrors"
        );
        assert!(!window_chord("f", true, false), "alt+f is word-forward");
        assert!(
            !window_chord("up", false, false),
            "a plain arrow walks the bench's rail"
        );
        assert!(
            !window_chord("escape", false, false),
            "a plain escape peels the bench's overlays"
        );
        assert!(!window_chord("a", false, false));
        assert!(!window_chord("enter", false, false));
    }

    /// `alt+k` is the window's letter and the pane's gesture, and the pane wins.
    ///
    /// It is in [`window_chord`] so the encoder refuses it — a `k` that reached a
    /// shell as `ESC k` would be a bug — and it is above [`Layer::Window`] here so
    /// the flip still happens. Delete the `Face` rung and this goes silent: the
    /// chord is declined by the pane, bubbles to the workspace, and nothing there
    /// binds it.
    #[test]
    fn the_face_toggle_outranks_the_letter_it_shares() {
        assert_eq!(route(&alt("k"), &Up::default()), Layer::Face);
        assert!(
            window_chord("k", true, false),
            "…and the encoder refuses it"
        );
        assert_eq!(
            route(
                &Key {
                    key: "k",
                    alt: true,
                    control: true,
                    ..Key::default()
                },
                &Up::default()
            ),
            Layer::Window,
            "ctrl+alt+k walks the left bar's tree and is not the face toggle"
        );
    }

    #[test]
    fn the_panes_chords_are_conditional_where_a_better_owner_exists() {
        let nothing = Up::default();
        let stuck = Up {
            note: true,
            ..Up::default()
        };

        assert!(
            pane_chord(&ctrl("x"), &nothing),
            "^X is claimed whether or not anything is selected — asking costs an \
             allocation, so `pane_chord_key` asks it and hands the key back"
        );

        assert!(
            !pane_chord(&alt("backspace"), &nothing),
            "alt+backspace is backward-kill-word with no note to peel"
        );
        assert!(pane_chord(&alt("backspace"), &stuck));

        assert!(
            !pane_chord(&ctrl("w"), &nothing),
            "^W is werase with no box up"
        );
        assert!(
            pane_chord(&ctrl_shift("w"), &nothing),
            "ctrl+shift+w closes the tab"
        );
        assert!(pane_chord(&ctrl("f"), &nothing));
        assert!(pane_chord(&ctrl_shift("f"), &nothing), "find across panes");
        assert!(pane_chord(&alt("s"), &nothing));

        assert!(!pane_chord(&ctrl("c"), &nothing), "^C is the agent's");
        assert!(!pane_chord(&ctrl("a"), &nothing), "^A is line-start");
        assert!(!pane_chord(&ctrl("d"), &nothing), "^D is EOF");
        assert!(!pane_chord(&ctrl("u"), &nothing), "^U kills the line");
        assert!(!pane_chord(&ch("w"), &nothing), "a bare letter is a letter");
        assert!(
            !pane_chord(&alt("m"), &nothing),
            "alt+m is the bench's note, not the pane's"
        );
        assert!(
            !pane_chord(&alt("1"), &nothing),
            "alt+<digit> lands on a bench shelf"
        );
    }

    /// The overlay is modal for what it uses and transparent for the rest.
    #[test]
    fn the_paint_overlay_claims_plain_keys_and_escape() {
        let up = Up {
            paint: true,
            ..Up::default()
        };
        assert_eq!(route(&ch("r"), &up), Layer::Paint, "a letter paints");
        assert_eq!(
            route(&named("left"), &up),
            Layer::Paint,
            "arrows walk the wall"
        );
        assert_eq!(
            route(&named("escape"), &up),
            Layer::Paint,
            "escape folds it"
        );
        assert_eq!(
            route(&ctrl_shift("b"), &up),
            Layer::PaneChord,
            "a modified chord passes, so the overlay is never a trap"
        );
        // Return is the overlay's: it folds it. It used to fall through to the
        // terminal, and a press meant to finish painting ran a command.
        assert_eq!(
            route(&named("enter"), &up),
            Layer::Paint,
            "return finishes painting"
        );
        for key in PAINT_SWALLOWS {
            assert_eq!(
                route(&named(key), &up),
                Layer::Paint,
                "{key} would type into the program behind the overlay"
            );
        }
        assert_eq!(
            route(&named("pageup"), &up),
            Layer::Terminal,
            "a named key that types nothing still passes"
        );
    }

    /// The reader takes two things and lets everything else past.
    ///
    /// This is the row that makes one ladder possible: escape and a letter land on
    /// different layers with the reader up, and a second table for typing would
    /// have had to encode that twice.
    #[test]
    fn the_reader_claims_escape_and_the_paging_keys_only() {
        let up = Up {
            reader: true,
            ..Up::default()
        };
        assert_eq!(route(&named("escape"), &up), Layer::Reader);
        assert_eq!(route(&named("pageup"), &up), Layer::Reader);
        assert_eq!(
            route(
                &Key {
                    key: "home",
                    control: true,
                    ..Key::default()
                },
                &up
            ),
            Layer::Reader
        );
        assert_eq!(
            route(&ch("a"), &up),
            Layer::Terminal,
            "you keep directing the agent while you read it big"
        );
        assert_eq!(
            route(&ch("a"), &Up { rename: true, ..up }),
            Layer::Rename,
            "…and a box with a caret in it still gets the letter"
        );
    }

    #[test]
    fn paging_is_four_gestures_and_nothing_else() {
        assert_eq!(paging(&named("pageup")), Some(Paging::PageUp));
        assert_eq!(paging(&named("pagedown")), Some(Paging::PageDown));
        assert_eq!(
            paging(&Key {
                key: "home",
                control: true,
                ..Key::default()
            }),
            Some(Paging::Top)
        );
        assert_eq!(
            paging(&Key {
                key: "end",
                control: true,
                ..Key::default()
            }),
            Some(Paging::Bottom)
        );

        assert_eq!(
            paging(&named("home")),
            None,
            "plain Home belongs to the shell"
        );
        assert_eq!(
            paging(&ctrl("pageup")),
            None,
            "ctrl+PageUp switches tabs at the workspace"
        );
        assert_eq!(paging(&named("up")), None);
    }

    /// A chord is not a character, so a box with a caret takes every character
    /// and none of the chords.
    ///
    /// The row that matters is `alt+s`. It is how you put the pen down on the
    /// note you are writing, and the pane has already shipped the version where
    /// the composer ate it: `EditBuffer::apply` drops alt-modified keys, so
    /// pressing it again did nothing at all and Enter was the only way out. The
    /// note's own chords have to outrank the note's own composer.
    #[test]
    fn a_box_with_a_caret_takes_the_characters_and_not_the_chords() {
        let writing = Up {
            sticky: true,
            note: true,
            ..Up::default()
        };
        assert_eq!(
            route(&alt("s"), &writing),
            Layer::PaneChord,
            "alt+s posts the note being written — the composer must not swallow the \
             chord for putting the pen down"
        );
        assert_eq!(route(&alt("backspace"), &writing), Layer::PaneChord);
        assert_eq!(
            route(&ch("s"), &writing),
            Layer::Sticky,
            "…while the bare letter is still a letter, and goes on the paper"
        );

        let renaming = Up {
            rename: true,
            ..Up::default()
        };
        assert_eq!(route(&ch("b"), &renaming), Layer::Rename);
        assert_eq!(route(&ctrl_shift("b"), &renaming), Layer::PaneChord);
        assert_eq!(
            route(&alt("w"), &renaming),
            Layer::Window,
            "…and the window's chords are above every one of a pane's surfaces"
        );
        assert_eq!(
            route(&named("f1"), &renaming),
            Layer::Help,
            "…as is the help modal"
        );
    }

    /// The bench sits with the terminal it is a face of, below the pane's chords.
    ///
    /// Typing at a shell does not cost you `ctrl+shift+b`, and the bench's
    /// composer is a mirror of that shell's own line editor — so it does not cost
    /// you one either. The same argument puts `alt+backspace` on the note when a
    /// note is stuck, on both faces or on neither.
    #[test]
    fn the_bench_is_below_the_panes_chords() {
        let bench = on_bench();
        assert_eq!(route(&ctrl_shift("b"), &bench), Layer::PaneChord);
        assert_eq!(
            route(&alt("backspace"), &bench),
            Layer::Bench,
            "kill-word in the composer, with no note stuck"
        );
        assert_eq!(
            route(
                &alt("backspace"),
                &Up {
                    note: true,
                    ..bench
                }
            ),
            Layer::PaneChord,
            "…and the peel, when there is one — the same trade the terminal makes"
        );
    }

    /// F1 is the one key no surface may keep.
    #[test]
    fn the_help_modal_is_reachable_from_under_everything() {
        let everything = Up {
            elsewhere: true,
            agent: true,
            paint: true,
            ctx_menu: true,
            header_menu: true,
            reader: true,
            sticky: true,
            rename: true,
            note: true,
            bench: true,
            bench_caret: true,
            float: true,
            document: true,
            float_caret: true,
            float_sends: true,
            doc_caret: true,
            reading: true,
            scroll: true,
            ask: true,
        };
        assert_eq!(route(&named("f1"), &everything), Layer::Help);
    }

    #[test]
    fn deletion_chords_reach_the_active_editor_even_with_a_note_stuck() {
        for (control, alt) in [(false, false), (true, false), (true, true)] {
            let key = Key {
                key: "backspace",
                shift: true,
                control,
                alt,
                ..Key::default()
            };
            assert_eq!(
                route(
                    &key,
                    &Up {
                        note: true,
                        ..Up::default()
                    }
                ),
                Layer::Terminal
            );
            assert_eq!(
                route(
                    &key,
                    &Up {
                        bench: true,
                        note: true,
                        ..Up::default()
                    }
                ),
                Layer::Bench
            );
            assert_eq!(
                route(
                    &key,
                    &Up {
                        sticky: true,
                        ..Up::default()
                    }
                ),
                Layer::Sticky
            );
            assert_eq!(
                route(
                    &key,
                    &Up {
                        rename: true,
                        ..Up::default()
                    }
                ),
                Layer::Rename
            );
            assert_eq!(
                route(
                    &key,
                    &Up {
                        document: true,
                        ..Up::default()
                    }
                ),
                Layer::Document
            );
        }
    }

    /// Alt+1…9 and the pinned Alt+Shift+letters leave a pane only while the
    /// window holds them. Unheld, each is the program's again: readline's
    /// numeric argument, a TUI's ESC-letter binding.
    #[test]
    fn a_tab_hotkey_leaves_the_pane_only_while_the_window_holds_it() {
        let three = alt("3");
        let shift_m = Key {
            key: "m",
            alt: true,
            shift: true,
            ..Key::default()
        };
        hold_tab_keys(TabKeys::default());
        assert_eq!(route(&three, &Up::default()), Layer::Terminal, "digits off");
        assert_eq!(
            route(&shift_m, &Up::default()),
            Layer::Terminal,
            "nothing pinned"
        );

        hold_tab_keys(
            TabKeys {
                digits: true,
                pinned: 0,
            }
            .with_letter('m'),
        );
        assert_eq!(route(&three, &Up::default()), Layer::Window);
        assert_eq!(route(&shift_m, &Up::default()), Layer::Window);
        // Over a bench, a document and a sticky note being written alike.
        for up in [
            Up {
                bench: true,
                ..Up::default()
            },
            Up {
                document: true,
                ..Up::default()
            },
            Up {
                sticky: true,
                ..Up::default()
            },
        ] {
            assert_eq!(route(&three, &up), Layer::Window, "{up:?}");
        }
        // A letter nobody pinned is still the program's.
        let shift_z = Key {
            key: "z",
            alt: true,
            shift: true,
            ..Key::default()
        };
        assert_eq!(route(&shift_z, &Up::default()), Layer::Terminal);
        // Alt+0 and Ctrl+Alt+3 are not tab chords: the second is the tree's.
        assert_eq!(tab_chord("0", true, false, false), None);
        assert_eq!(tab_chord("3", true, true, false), None);
        assert_eq!(tab_chord("3", true, false, false), Some(TabChord::Mark(3)));
        assert_eq!(
            tab_chord("M", true, false, true),
            Some(TabChord::Pinned('m'))
        );
        hold_tab_keys(TabKeys::default());
    }

    /// A letter the window already answers with Alt — shift or not — would
    /// never reach its tab, so it cannot be pinned.
    #[test]
    fn a_pin_refuses_the_letters_the_window_already_answers() {
        for c in ['w', 'v', 'h', 'l', 'r', 'k', 'g', 'W', 'o', 'q', 'e', 'Q'] {
            assert!(pin_is_taken(c), "{c}");
        }
        for c in ['a', 'm', 'z', 'S', 'b'] {
            assert!(!pin_is_taken(c), "{c}");
        }
        assert!(pin_is_taken('3'), "digits are marks, not pins");
    }

    fn alt_with(key: &str, shift: bool) -> Key<'_> {
        Key {
            key,
            alt: true,
            shift,
            ..Key::default()
        }
    }

    #[test]
    fn the_navigation_chords_read_as_planned() {
        assert_eq!(nav_chord("o", true, false, false), Some(Nav::Artifact));
        assert_eq!(nav_chord("q", true, false, false), Some(Nav::NeedsMe));
        assert_eq!(
            nav_chord("e", true, false, false),
            Some(Nav::Error { older: true })
        );
        assert_eq!(
            nav_chord("e", true, false, true),
            Some(Nav::Error { older: false })
        );
        assert_eq!(
            nav_chord("0", true, false, false),
            Some(Nav::Trail { back: true })
        );
        // The shifted zero, as the parser and as the desktop spell it.
        assert_eq!(
            nav_chord("0", true, false, true),
            Some(Nav::Trail { back: false })
        );
        assert_eq!(
            nav_chord(")", true, false, false),
            Some(Nav::Trail { back: false })
        );
        // Without Alt, or with Ctrl, they are nobody's here.
        assert_eq!(nav_chord("o", false, false, false), None);
        assert_eq!(nav_chord("o", true, true, false), None);
        // Alt+B stays readline's back-one-word.
        assert_eq!(nav_chord("b", true, false, false), None);
    }

    /// Every navigation chord leaves whatever surface is on top for the
    /// window — a note box being written, the bench, a document, a sticky —
    /// because a chord that works on one face and is dead on another is the
    /// failure this ladder exists to prevent.
    #[test]
    fn the_navigation_chords_reach_the_window_from_every_surface() {
        let surfaces = [
            Up::default(),
            Up {
                bench: true,
                ..Up::default()
            },
            Up {
                document: true,
                ..Up::default()
            },
            Up {
                float: true,
                float_caret: true,
                ..Up::default()
            },
            Up {
                sticky: true,
                ..Up::default()
            },
            Up {
                rename: true,
                ..Up::default()
            },
            Up {
                agent: true,
                ..Up::default()
            },
        ];
        for key in ["o", "q", "e", "0"] {
            for shift in [false, true] {
                for up in &surfaces {
                    assert_eq!(
                        route(&alt_with(key, shift), up),
                        Layer::Window,
                        "alt+{key} shift={shift} {up:?}"
                    );
                }
            }
        }
        assert_eq!(route(&alt_with(")", false), &Up::default()), Layer::Window);
    }

    /// The letter Parker first asked for, and why it is not taken: Alt+B must
    /// still reach a shell, and reach it as ESC b.
    #[test]
    fn alt_b_still_reaches_the_shell() {
        assert_eq!(
            route(&alt_with("b", false), &Up::default()),
            Layer::Terminal
        );
        assert!(!window_chord("b", true, false));
        assert!(!window_chord("f", true, false));
        assert!(!window_chord("d", true, false));
    }

    #[test]
    fn shift_page_is_shift_and_nothing_else() {
        let k = |key, shift, control, alt| Key {
            key,
            shift,
            control,
            alt,
            ..Key::default()
        };
        assert_eq!(
            shift_page(&k("pageup", true, false, false)),
            Some(Paging::PageUp)
        );
        assert_eq!(
            shift_page(&k("pagedown", true, false, false)),
            Some(Paging::PageDown)
        );
        assert_eq!(shift_page(&k("pageup", false, false, false)), None);
        assert_eq!(shift_page(&k("pageup", true, true, false)), None);
        assert_eq!(shift_page(&k("pageup", true, false, true)), None);
        assert_eq!(shift_page(&k("home", true, false, false)), None);
        // And the plain paging table still refuses the shifted pair, so the two
        // cannot both answer one press.
        assert_eq!(paging(&k("pageup", true, false, false)), None);
    }

    /// Scroll mode takes the plain keys and nothing else: Ctrl+C must still
    /// reach a running agent, and the window's chords must still work.
    #[test]
    fn scroll_mode_takes_plain_keys_and_lets_chords_through() {
        let up = Up {
            scroll: true,
            ..Up::default()
        };
        for key in ["j", "k", "g", "q", "[", "escape", "/"] {
            let k = Key {
                key,
                ..Key::default()
            };
            assert_eq!(route(&k, &up), Layer::Scroll, "{key}");
        }
        let shift_g = Key {
            key: "g",
            shift: true,
            ..Key::default()
        };
        assert_eq!(route(&shift_g, &up), Layer::Scroll);
        let ctrl_c = Key {
            key: "c",
            control: true,
            ..Key::default()
        };
        assert_eq!(
            route(&ctrl_c, &up),
            Layer::Terminal,
            "ctrl+c reaches the agent"
        );
        assert_eq!(route(&alt_with("o", false), &up), Layer::Window);
        // Alt+[ is the pane's, in and out of the mode.
        assert_eq!(route(&alt_with("[", false), &up), Layer::PaneChord);
        assert_eq!(
            route(&alt_with("[", false), &Up::default()),
            Layer::PaneChord
        );
        // And without the mode, a plain letter is the program's as ever.
        let j = Key {
            key: "j",
            ..Key::default()
        };
        assert_eq!(route(&j, &Up::default()), Layer::Terminal);
        // The bench, which hides the terminal, keeps its keys.
        let bench = Up {
            scroll: true,
            bench: true,
            ..Up::default()
        };
        assert_eq!(route(&j, &bench), Layer::Bench);
    }
}
