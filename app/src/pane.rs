//! TerminalView — one pane: a real shell with themed rendering, selection,
//! scrollback, clipboard, CRT-lite effects, and the TD_LATENCY probe.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::crt;
use crate::doc::{wrap_join, DocLine, Document, DocumentSource, GridRow, RowBudget, WrapJoin};
use crate::screenread::{
    blocked_row, clip_evidence, human_input_rows, is_human_input_line, looks_blocked,
    rows_fingerprint, wants_human_row, wants_human_unless_answered, PROMPT_TAIL_ROWS,
};

mod afterglow;
/// The workbench half of this view — every method that draws or drives the
/// bench. A child module so it keeps private access; see `pane/bench.rs`.
mod bench;
/// The document half of this view — the floating square and the Document
/// face. A child module for the same reason; see `pane/doc.rs`.
mod doc;
mod draft_images;
mod grid_paint;
pub(crate) use grid_paint::reduced_motion;
/// What this pane's agent handed over: the header chip, the history page and
/// the screen scan. A child module for the same reason; see `pane/handed.rs`.
mod handed;
/// Visibility-aware housekeeping deadlines and wakeups.
mod housekeeping;
mod input_edit;
mod mouse;
/// Bounded reuse of the viewport's styled text.
mod styling;
use crate::term;
use crate::theme::{self, PaneTheme, Theme};
use crate::vt::{
    viewport_to_point, Color as AnsiColor, Column, Event as TermEvent, Flags, Line, NamedColor,
    Point as TermPoint, Scroll, SelectionType, Side, TermMode, WindowSize,
};
use futures::{FutureExt, StreamExt};
use gpui::{
    anchored, canvas, deferred, div, font, point, prelude::*, px, rgb, Animation, AnimationExt,
    App, Bounds, BoxShadow, ClipboardItem, Context, FocusHandle, Focusable, Font, FontStyle,
    FontWeight, Hsla, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, ScrollWheelEvent, StyledText, TextRun, UnderlineStyle, Window,
};

/// What the tube is showing — drives the per-pane screen colour.
/// Recommended phosphor quartet: green=shell, amber=claude, ice-cyan=codex,
/// violet=remote (you are not local).
#[derive(Clone, PartialEq, Debug)]
pub enum PaneMode {
    Shell,
    Claude,
    Codex,
    Remote,
    Other(String),
    /// Nobody has said what is in this pane yet.
    ///
    /// **Not a shell, and the difference is the whole point.** A pane this
    /// window forked is born `Shell` because that is a reading — the window
    /// started the shell and watched it start. A pane a host owns is born this,
    /// because the window has read nothing at all, and storing that as `Shell`
    /// makes "I have not been told" indistinguishable from "I was told, and it
    /// is a shell". Everything downstream then inherits a confident answer
    /// nobody gave: a shell is filtered out of the attention queue before a row
    /// exists, so eleven running agents went five hours without the ability to
    /// ask for help (#462).
    ///
    /// [`PaneMode::is_agent`] is false here, exactly as it is for a shell —
    /// "we do not know" is not a yes. What changes is that the rail can see the
    /// difference and draw the pane in its unknown lane rather than dropping it.
    Unknown,
}

/// What a command line runs: its program, and the script or package when that
/// program is an interpreter or a package runner that was handed one. A file an
/// editor was asked to open is neither, so `vim ~/Work/claude` names only `vim`.
fn programs(cmdline: &str) -> impl Iterator<Item = &str> {
    let mut words = cmdline.split_whitespace();
    let program = words.next();
    let name = program.map_or("", |p| p.rsplit('/').next().unwrap_or(p));
    let hands_over = matches!(
        name.trim_start_matches('-'),
        "node" | "bun" | "bunx" | "deno" | "npm" | "npx" | "pnpm" | "yarn" | "env"
    ) || matches!(name, "sh" | "bash" | "dash" | "zsh")
        || name.starts_with("python");
    let script = words
        .find(|w| !w.starts_with('-') && !matches!(*w, "exec" | "x" | "run" | "dlx"))
        .filter(|_| hands_over);
    program.into_iter().chain(script)
}

/// Whether a process is Claude Code: its name is `claude`, or what it runs
/// ([`programs`]) is a `claude` executable or Claude Code's own package. The one
/// copy of the rule, shared by the window, the session host and the resume line.
/// It used to ask whether the command line merely contained `/claude` anywhere,
/// so `vim ~/Work/claude-tools/x` read as Claude (issue #901).
pub(crate) fn runs_claude(comm: &str, cmdline: &str) -> bool {
    comm.trim() == "claude"
        || programs(cmdline).any(|p| {
            p == "claude" || p.ends_with("/claude") || p.contains("@anthropic-ai/claude-code")
        })
}

/// [`runs_claude`] for Codex, and shared by the same three readers. This half
/// kept the substring when #901 fixed the other one, so `vim ~/Work/codex-tools/x`
/// was saved as a Codex pane and came back with `codex resume --last` typed into
/// it. The release binary is named for its target (`codex-x86_64-…`).
pub(crate) fn runs_codex(comm: &str, cmdline: &str) -> bool {
    comm.trim() == "codex"
        || programs(cmdline).any(|p| {
            let name = p.rsplit('/').next().unwrap_or(p);
            name == "codex"
                || name.starts_with("codex-x86_64")
                || name.starts_with("codex-aarch64")
                || p.contains("@openai/codex")
        })
}

impl PaneMode {
    fn classify(comm: &str, cmdline: &str) -> PaneMode {
        let c = comm.trim();
        if runs_claude(c, cmdline) {
            PaneMode::Claude
        } else if runs_codex(c, cmdline) {
            PaneMode::Codex
        } else if matches!(c, "ssh" | "mosh-client" | "et" | "telnet") {
            PaneMode::Remote
        } else if matches!(c, "bash" | "zsh" | "fish" | "sh" | "dash" | "nu") {
            PaneMode::Shell
        } else {
            PaneMode::Other(c.to_string())
        }
    }

    /// The same classification, made by a session host instead of by us.
    ///
    /// A host watching its own pseudoterminals is in a better position to say
    /// what is running than a window that has to read /proc from outside, so
    /// where it has an answer that answer wins. Where it has none — a pane it
    /// has not classified yet — there is nothing to convert, and a pane keeps
    /// whatever it already believed rather than being told it is a shell.
    pub fn from_wire(mode: &crate::hostproto::WireMode) -> PaneMode {
        match mode {
            crate::hostproto::WireMode::Shell => PaneMode::Shell,
            crate::hostproto::WireMode::Claude => PaneMode::Claude,
            crate::hostproto::WireMode::Codex => PaneMode::Codex,
            crate::hostproto::WireMode::Remote => PaneMode::Remote,
            crate::hostproto::WireMode::Other(name) => PaneMode::Other(name.clone()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            PaneMode::Shell => "SHELL",
            PaneMode::Claude => "CLAUDE",
            PaneMode::Codex => "CODEX",
            PaneMode::Remote => "REMOTE",
            PaneMode::Other(name) if name == crate::launcher::LOCAL_AGENT_MODE => "LOCAL",
            PaneMode::Other(name) => name,
            // What `list_panes` hands an agent asking about its own fleet. A
            // reader that sees this knows the census could not describe the
            // pane, which is a different thing to act on than `SHELL`.
            PaneMode::Unknown => "UNKNOWN",
        }
    }

    /// Localised header label for the active UI language. SHELL, REMOTE and
    /// LOCAL translate; CLAUDE / CODEX stay (proper nouns) and `Other` keeps the live
    /// program name. The plain `label()` stays English for MCP/data callers.
    pub fn label_i18n(&self) -> std::borrow::Cow<'static, str> {
        use std::borrow::Cow;
        let st = crate::lang::current().strings();
        match self {
            PaneMode::Shell => Cow::Borrowed(st.ph_shell),
            PaneMode::Remote => Cow::Borrowed(st.ph_remote),
            PaneMode::Claude => Cow::Borrowed("CLAUDE"),
            PaneMode::Codex => Cow::Borrowed("CODEX"),
            PaneMode::Other(name) if name == crate::launcher::LOCAL_AGENT_MODE => {
                Cow::Borrowed(st.parts.pane_mode_local)
            }
            PaneMode::Other(name) => Cow::Owned(name.clone()),
            // Untranslated for the same reason CLAUDE and CODEX are: it is a
            // placeholder rather than a word about the pane's contents, and a
            // header reading UNKNOWN in every language is a header nobody
            // mistakes for a program name.
            PaneMode::Unknown => Cow::Borrowed("UNKNOWN"),
        }
    }

    /// True for Claude, Codex or a program declared by the local launch adapter —
    /// the modes where "your own input" is a meaningful, navigable, colourable
    /// thing distinct from the agent's replies.
    pub fn is_agent(&self) -> bool {
        matches!(self, PaneMode::Claude | PaneMode::Codex)
            || matches!(self, PaneMode::Other(name) if name == crate::launcher::LOCAL_AGENT_MODE)
    }

    /// True when the FOCUS reader can read this agent's conversation from
    /// its transcript: an agent whose records `transcript::Conversation`
    /// folds — Claude Code's transcripts and Codex's rollouts. Another agent
    /// arriving is read from its screen until its records fold too, rather
    /// than bound to a file the reader would read as an empty conversation.
    pub fn reads_transcript(&self) -> bool {
        matches!(self, PaneMode::Claude | PaneMode::Codex)
    }

    /// Is this terminal sitting at its own shell prompt, waiting to be typed
    /// into?
    ///
    /// `Shell` is exactly that claim and nothing weaker: the reading behind it
    /// is that the foreground process group IS the shell, so anything the
    /// shell had started has finished. An agent, a remote session or a `vim`
    /// is a `no` — a keystroke would go into that program's stdin. And
    /// `Unknown` is neither: nobody has classified this pane yet, and a
    /// default of "probably a prompt" is how a command line ends up typed into
    /// a terminal that was busy. Three answers, three values; see
    /// [`launcher::landing`](crate::launcher::landing), which is the only
    /// caller that may act on the first.
    pub fn at_a_prompt(&self) -> Option<bool> {
        match self {
            PaneMode::Shell => Some(true),
            PaneMode::Claude | PaneMode::Codex | PaneMode::Remote | PaneMode::Other(_) => {
                Some(false)
            }
            PaneMode::Unknown => None,
        }
    }
}

/// Foreground process of the PTY, the honest kernel answer.
fn foreground_mode(master: &std::fs::File, shell_pid: u32) -> PaneMode {
    use std::os::fd::AsRawFd;
    let pgid = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    if pgid <= 0 {
        // The kernel declined to say. That is `Unknown` and not `Shell`: this
        // used to answer "a shell" to a question it had just failed to ask,
        // and [`PaneMode::at_a_prompt`] now turns that answer into a decision
        // to type a command line into somebody's terminal.
        return PaneMode::Unknown;
    }
    let comm = std::fs::read_to_string(format!("/proc/{pgid}/comm")).unwrap_or_default();
    let cmdline = crate::session::proc_words(pgid as u32);
    if pgid as u32 == shell_pid {
        return PaneMode::Shell;
    }
    let mode = PaneMode::classify(&comm, &cmdline);
    if !matches!(mode, PaneMode::Claude | PaneMode::Codex | PaneMode::Remote)
        && std::fs::read(format!("/proc/{pgid}/environ"))
            .ok()
            .as_deref()
            .is_some_and(crate::launcher::local_agent_environment)
    {
        PaneMode::Other(crate::launcher::LOCAL_AGENT_MODE.into())
    } else {
        mode
    }
}

/// The consistent header icon size (≈2× the old glyphs).
pub const HICON: f32 = 28.0;

/// Every GLYPH BUTTON in the chrome, whether it sits on a pane's header or at
/// the bottom left of the window — half [`HICON`], which is the header BAR's
/// own icon metric rather than a glyph size.
///
/// The bar height was right and the glyphs in it were not: a palette, an
/// equaliser and a close × drawn at the bar's full icon metric filled the
/// header edge to edge and read as the loudest thing on a pane whose content is
/// the point. Halving them lands them on the size the window's own menu row
/// already uses, so one number now decides every glyph a person clicks, and the
/// two rows stop disagreeing about how big a button is.
///
/// [`HICON`] itself is untouched: it still sets the header bar's height budget
/// and the per-pane logo square, neither of which shrank.
pub const CHROME_GLYPH: f32 = HICON * 0.5;

/// A small EQ-waveform glyph — a row of bars at varying heights — used as the
/// consistent monitor/display icon. Drawn (not an emoji) so it can be wider than
/// a square and read as "the screen / levels" control.
pub fn eq_icon(accent: gpui::Hsla, scale: f32) -> gpui::Div {
    use gpui::{div, px};
    let bars = [8.0f32, 17.0, 12.0, 22.0, 14.0, 19.0, 9.0];
    let mut row = div()
        .flex()
        .flex_row()
        .items_end()
        .gap(px(2. * scale))
        .h(px(HICON * scale));
    for h in bars {
        row = row.child(
            div()
                .w(px(3. * scale))
                .h(px(h * scale))
                .rounded_sm()
                .bg(accent),
        );
    }
    row
}

/// The Alt-held chip: one reconstructed logical line, the PAINTED rows it
/// occupies, and what an Alt+click there would do. The text is what lands on
/// the clipboard for a copy — wrap seams already healed — and the row span is
/// where the border is drawn, in painted order so it frames the text where the
/// eye actually sees it.
#[derive(Debug, Clone, PartialEq)]
struct CopyHint {
    text: String,
    first_paint: usize,
    last_paint: usize,
    does: crate::docopen::AltClick,
}

/// An artifact TD cannot draw, waiting for a yes before it leaves the window
/// for the browser or the desktop ([`crate::keylayer::Layer::Ask`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AskOutside {
    /// What goes to the desktop's opener: the web address, or the file.
    href: String,
    /// The name the agent gave it.
    label: String,
    /// The handover it is, marked opened once it is.
    key: String,
    /// A web address rather than a file: what the question calls the place.
    web: bool,
}

/// A few words the pane shows for [`SAID_FOR`], in a chip where the click
/// that prompted them landed: why a click did something other than what its
/// chip promised. TD has no toast, and this is where the person is looking.
#[derive(Debug, Clone, PartialEq)]
struct Said {
    text: String,
    /// The painted row the click landed on. `None` when it did not land on
    /// the grid (a link in a document, a `ctl` caller); the chip then sits
    /// on the top row.
    row: Option<usize>,
    /// When it was said: a later saying replaces it, and only its own timer
    /// takes it down.
    at: Instant,
}

/// How long a [`Said`] chip stays up.
const SAID_FOR: Duration = Duration::from_secs(8);

/// A pane's title before its shell sets one. Kept English in [`Pane::title`]
/// because agents read it in the census; [`Pane::shown_title`] translates it.
pub const DEFAULT_TITLE: &str = "shell";

/// How often a pane in a tab that is not being shown asks for a frame for
/// what changed on its screen (#964). Parker: panes not on screen only need to
/// refresh every few seconds, and showing one draws it at once, which nobody
/// can perceive.
pub const OFFSCREEN_REFRESH: Duration = Duration::from_secs(5);

/// The shortest gap between frames a shown pane's OUTPUT asks for: about 30 a
/// second (#964). Parker: drawing within ~30 ms is not something a person can
/// perceive. Keystroke echoes skip it (`TerminalView::frame_now`).
pub const OUTPUT_FRAME_GAP: Duration = Duration::from_millis(33);

/// What a shown pane's output does about a frame.
#[derive(Debug, PartialEq, Eq)]
enum FrameAsk {
    /// The gap has passed: ask now.
    Now,
    /// Inside the gap, nothing scheduled: ask when it ends.
    After(Duration),
    /// Inside the gap, and the end of it is already booked.
    AlreadyScheduled,
}

/// The cap, pure: `since` the pane last asked, and whether a frame is already
/// scheduled for the end of the gap.
fn frame_ask(since: Duration, pending: bool) -> FrameAsk {
    if since >= OUTPUT_FRAME_GAP {
        FrameAsk::Now
    } else if pending {
        FrameAsk::AlreadyScheduled
    } else {
        FrameAsk::After(OUTPUT_FRAME_GAP - since)
    }
}

/// A live-screen copy, keyed by the content generation, rows and columns it
/// was read at. See `TerminalView::live_rows`.
type LiveRowsMemo = ((u64, usize, usize), std::rc::Rc<LiveRows>);

/// The live screen's rows as text, and which of them are an agent's empty
/// prompt with the agent's own hint in it ([`is_prompt_hint`]). Text alone
/// cannot tell a hint from words a person sent.
struct LiveRows {
    rows: Vec<String>,
    hints: Vec<usize>,
}

impl std::ops::Deref for LiveRows {
    type Target = Vec<String>;
    fn deref(&self) -> &Vec<String> {
        &self.rows
    }
}

/// Whether a screen row is an agent's empty prompt showing its hint: a prompt
/// mark, then words that are every one of them dim. Codex writes `› ESC[2mAsk
/// Codex to do anything`, Claude Code `❯ ESC[2mTry "fix typecheck errors"`.
///
/// The words decide it, never the mark: Codex draws the mark of an earlier
/// turn dim as well, and that turn's words plain.
fn is_prompt_hint<'a>(cells: impl IntoIterator<Item = &'a crate::vt::Cell>) -> bool {
    let mut inked = cells
        .into_iter()
        .filter(|c| !matches!(c.c, ' ' | '\0' | '\u{a0}'));
    if !matches!(inked.next().map(|c| c.c), Some('❯' | '›' | '»' | '▌' | '>')) {
        return false;
    }
    let mut words = inked.peekable();
    words.peek().is_some() && words.all(|c| c.flags.contains(Flags::DIM))
}

/// A status-line parse and the live-screen copy it was read from. The copy is
/// its key: [`TerminalView::live_rows`] hands out the same one until the
/// screen changes. See `TerminalView::agent_status`.
type StatusMemo = (std::rc::Rc<LiveRows>, crate::hud::AgentStatus);

/// The blur an inactive pane's terminal takes at 100% INACTIVE TERMINALS blur,
/// in logical px: a touch softer than the 7px backdrop behind a popup.
const INACTIVE_BLUR_PX: f32 = 9.0;

/// The frame round a bent tube's glass, for [`crate::warp::register_tube`]: a
/// plastic in the pane's own chrome hue, desaturated and at a fixed lightness so
/// it reads as a moulding beside the glass and not as another screen colour, at
/// a low strength. The CRT pass shades it as a slope lit from above, so it shows
/// most on the lower lip and round the inside of each corner, and it fades out
/// before the tube's straight boundary. Paper skins get none.
pub(crate) fn tube_bezel(th: &Theme, paper: bool) -> [f32; 2] {
    if paper {
        return crate::warp::NO_BEZEL;
    }
    let chrome = graded(th.surface, &th.grade, Channel::Bg);
    let moulding: gpui::Rgba = gpui::hsla(chrome.h, chrome.s.min(0.22), 0.30, 1.0).into();
    let byte = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u32;
    let rgb = (byte(moulding.r) << 16) | (byte(moulding.g) << 8) | byte(moulding.b);
    crate::warp::bezel(rgb, TUBE_BEZEL_STRENGTH)
}

/// How much of [`tube_bezel`]'s moulding shows. Kept low on purpose: the frame
/// should be noticed in the corners, not looked at.
const TUBE_BEZEL_STRENGTH: f32 = 0.4;

/// The pane header's shadows: the bright inner edge that makes it read as
/// solid, and, on a tube, its bloom.
///
/// The bloom is an outer shadow in the header's own ink, blurred 16 px and cast
/// one pixel down, so it falls onto the top of the screen below the header. On
/// a CRT that is phosphor glow and the scanlines and vignette sit over it. On a
/// flat screen nothing does, and it showed as a coloured haze under every
/// header — magenta on the Terminal Delight palette. So the bloom follows the
/// CRT switch, and the glow everywhere else (text, cursor, bench cards) stays.
///
/// On a tube, the bloom then goes through the pane's `phosphor` gauge like
/// every other border halo; the inner reflection is a bevel, not light, and
/// stays at every setting.
pub(crate) fn header_shadows(ink: Hsla, glow: f32, crt: bool, phosphor: f32) -> Vec<BoxShadow> {
    let mut shadows = vec![
        // the reflection: bright inner top edge
        BoxShadow {
            color: gpui::white().alpha(0.16),
            offset: point(px(1.), px(1.)),
            blur_radius: px(0.),
            spread_radius: px(0.),
            inset: true,
        },
    ];
    if crt && glow > 0.001 {
        shadows.extend(crate::theme::phosphor(
            phosphor,
            BoxShadow {
                color: ink.alpha(glow * 0.5),
                offset: point(px(0.), px(1.)),
                blur_radius: px(16.),
                spread_radius: px(0.),
                inset: false,
            },
        ));
    }
    shadows
}

/// The Alt chip, decided from what is under the pointer.
///
/// `line` is the logical line under the pointer as `(text, first painted row,
/// last painted row)`; `pointer_row` is the painted row the pointer is on; `doc`
/// is the document under the pointer, when a bare Alt is held. A document
/// arms the chip on any line, a prose line or the alt screen included, because
/// the pointer is on the path. A command line arms it for a copy, never on the
/// alt screen. On the alt screen the frame is the one row under the pointer:
/// its rows are a canvas, and "the logical line" means nothing there.
fn alt_hint(
    alt_screen: bool,
    pointer_row: usize,
    line: Option<(&str, usize, usize)>,
    doc: Option<crate::docopen::DocTarget>,
) -> Option<CopyHint> {
    let is_command = !alt_screen && line.is_some_and(|(text, _, _)| is_copyable_command(text));
    let does = crate::docopen::alt_click(alt_screen, is_command, doc)?;
    // The margin an agent draws its reply behind is not part of the command.
    let (text, first_paint, last_paint) = match line {
        Some((text, first, last)) if !alt_screen => (text.trim().to_string(), first, last),
        _ => (String::new(), pointer_row, pointer_row),
    };
    Some(CopyHint {
        text,
        first_paint,
        last_paint,
        does,
    })
}

/// What the chip says. Glyph, gesture, verb; the verb in the reader's language.
fn chip_label(
    does: &crate::docopen::AltClick,
    copied: bool,
    s: &'static crate::lang::Strings,
) -> &'static str {
    match does {
        crate::docopen::AltClick::OpenHere(_) => s.chip_open_here,
        crate::docopen::AltClick::Copy if copied => s.chip_copied,
        crate::docopen::AltClick::Copy => s.chip_copy,
    }
}

/// A document floating over the terminal face, opened by Alt+clicking its path.
///
/// Not saved with the layout: a square is for reading something beside the
/// prompt that printed it, and it goes when you are done with it. Dropping
/// this drops the view, and the view gives its texture back as it goes (see
/// [`crate::docview`]), so closing is nothing more than `self.float = None`.
///
/// # A clip over a square
///
/// A video opens as a clip in a box of its own, above whatever square is
/// already up, and closes itself when it plays out. The square it covers is
/// not closed: it rides in [`FloatingDoc::below`], drawn and deaf, and comes
/// back on top when the clip goes. `self.float` is always the top box, so
/// every press, key and control keeps reaching the box a person sees on top
/// without knowing there is anything beneath it. The stack is two deep at
/// most: a second clip replaces the first, and any other document replaces
/// both.
pub(crate) struct FloatingDoc {
    view: gpui::Entity<crate::docview::DocumentView>,
    /// Flat, relative to the screen's top-left, in logical pixels. Clamped to
    /// the screen again at every paint, so a pane that shrank keeps it inside.
    rect: crate::docopen::FloatRect,
    /// The strip, pressed and perhaps moving.
    drag: Option<crate::docopen::FloatDrag>,
    /// The document's body is held: the press went to the view, and so do the
    /// moves until the button comes up.
    holding: bool,
    /// Which control the pointer is over, for the wash that says it is one.
    hover: Option<crate::docopen::FloatHit>,
    /// A link pressed in the document comes back here to be routed
    /// ([`TerminalView::follow_doc_link`]). Dropped with the square.
    _links: gpui::Subscription,
    /// Why the square is up when a split was asked for, said in its strip.
    note: Option<crate::docopen::FloatNote>,
    /// The document's engine gave up (a browser that will not start): the
    /// file goes to the desktop. Dropped with the square.
    _gave_up: gpui::Subscription,
    /// ↪ pressed in the brief's notes bar comes back here, to be sent on to
    /// the workspace. Dropped with the square.
    _send: gpui::Subscription,
    /// A clip played out: the pane closes it and puts back what it covered.
    /// Dropped with the square.
    _finished: gpui::Subscription,
    /// The square this one is a clip over, kept whole and put back on top
    /// when the clip closes. `None` for every square that is not a clip, and
    /// for a clip opened over the bare terminal.
    below: Option<Box<FloatingDoc>>,
    /// A person opened this to read it ([`TerminalView::open_to_read`]): it
    /// came up in the FOCUS frame, and it goes when the frame does. A square
    /// an agent opened beside itself is not, and stays small.
    to_read: bool,
    /// A person is reading this in the glow pane rather than the FOCUS frame
    /// ([`TerminalView::set_float_to_read`]): it takes the keys the frame
    /// would ([`crate::keylayer::Layer::Reading`]).
    in_glow: bool,
    /// An agent opened this over its pane, and no hand has been on it yet: it
    /// takes the reading keys, but writes no note and no CONCUR stamp
    /// ([`TerminalView::reading_key`]). `]` and `c` are letters of a prompt.
    untouched: bool,
    /// Still where the glow pane put it, so it keeps its place as the pane
    /// changes size ([`crate::docopen::glow_home`]). Moving or resizing it by
    /// hand ends that, and it stays where it was put.
    seated: bool,
    /// A person went to the agent under this square, so it is drawn clear of
    /// the prompt ([`crate::docopen::clear_of_prompt`]) until a hand moves it.
    lifted: bool,
    /// And the keyboard is the agent's: the page's reading keys wait until a
    /// press on the square asks for them back. A note being written keeps its
    /// caret all the while.
    keys_to_agent: bool,
}

impl FloatingDoc {
    fn new(
        view: gpui::Entity<crate::docview::DocumentView>,
        rect: crate::docopen::FloatRect,
        links: gpui::Subscription,
        gave_up: gpui::Subscription,
        send: gpui::Subscription,
        finished: gpui::Subscription,
    ) -> Self {
        Self {
            view,
            rect,
            drag: None,
            holding: false,
            hover: None,
            _links: links,
            note: None,
            _gave_up: gave_up,
            _send: send,
            _finished: finished,
            below: None,
            to_read: false,
            in_glow: false,
            lifted: false,
            keys_to_agent: false,
            untouched: false,
            seated: false,
        }
    }

    /// This square, and the one it covers, on their way across a replica
    /// repair.
    fn carry(&self) -> FloatCarry {
        FloatCarry {
            view: self.view.clone(),
            rect: self.rect,
            note: self.note,
            in_glow: self.in_glow,
            lifted: self.lifted,
            keys_to_agent: self.keys_to_agent,
            untouched: self.untouched,
            seated: self.seated,
            below: self.below.as_ref().map(|b| Box::new(b.carry())),
        }
    }
}

/// What a pane's Document face is showing.
///
/// Set only by [`TerminalView::show_document`], which sets the face in the
/// same breath: a pane on the Document face always has one of these, and
/// `set_face(Document)` on a pane without one is refused. The target is kept
/// beside the view so the workspace can ask which file a pane shows without
/// reaching into the view.
pub(crate) struct DocFace {
    view: gpui::Entity<crate::docview::DocumentView>,
    target: crate::docopen::DocTarget,
    /// A link pressed in the document comes back here to be routed, as the
    /// square's do. Made when the view arrives on the face, so a promoted
    /// square's view is subscribed exactly once: its square's subscription
    /// went with the square.
    _links: gpui::Subscription,
    /// The document's engine gave up: the file goes to the desktop, as a
    /// square's does. `None` for a pane that came back after a restart,
    /// which says why in its own body and opens nothing by itself.
    _gave_up: Option<gpui::Subscription>,
    /// ↪ pressed in the brief's notes bar, as the square's is.
    _send: gpui::Subscription,
}

/// ↪ in the notes bar of a brief on this pane: the pane asks the workspace to
/// hand the map to the agent pane the brief sits beside — its own pane for a
/// floating square, the pane a split was opened beside, else the nearest agent
/// pane in the tab ([`crate::docopen::send_to`]). Only the workspace can see
/// the tab. `seat` says which of the pane's documents was pressed, so the
/// answer goes back into the right bar.
pub struct SendNotesBeside {
    pub map: String,
    pub unsaved: usize,
    pub pictures: Option<usize>,
    pub seat: crate::docopen::DocSeat,
}

impl gpui::EventEmitter<SendNotesBeside> for TerminalView {}

/// Where ↪ put a brief's notes map, and how many characters of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NotesLanded {
    /// Pasted into the agent's prompt on its terminal face, not sent.
    Prompt(usize),
    /// Written into the bench's composer as a draft: nothing reached the
    /// terminal, and the composer's own send is what delivers it.
    Composer(usize),
}

/// The bytes ↪ writes into an agent's prompt, or `None` when it must write
/// nothing. Pure, so the one property that matters is held by a test.
///
/// **No Enter, ever.** The map goes in as a bracketed paste, which a program
/// that asked for bracketing treats as text however many newlines it holds, and
/// every control character is taken out of it first but the newline and the
/// tab — a carriage return included, and every ESC, so no text in a brief can
/// close the bracket early and have what follows read as keys. A program that
/// has NOT asked for bracketed paste gets nothing: there every newline in the
/// map would be an Enter, and the answer is to say so rather than type.
pub(crate) fn notes_paste(map: &str, bracketed: bool) -> Option<Vec<u8>> {
    if !bracketed {
        return None;
    }
    let clean: String = map
        .replace("\r\n", "\n")
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect();
    let clean = clean.trim_end();
    if clean.is_empty() {
        return None;
    }
    Some([b"\x1b[200~", clean.as_bytes(), b"\x1b[201~"].concat())
}

/// The bytes a paste writes — the clipboard, the context menu's *Paste*, a
/// dropped file's path. Pure, so what it lets through is held by a test.
///
/// Every control character comes out of the text first except the newline,
/// the carriage return and the tab, and the reason is ESC. A program that
/// asked for bracketed paste reads everything between `ESC[200~` and
/// `ESC[201~` as text, so a clipboard carrying its own `ESC[201~` closes the
/// bracket early and whatever follows it is read as keys: copy a line off a
/// web page and the page can type `rm -rf ~` and an Enter into your shell.
/// The rest of C0 goes for the same reason with or without a bracket — a
/// `^C` or `^Z` in a paste reaches the line discipline as a signal — and so
/// do DEL and C1 (U+0080 to U+009F, among them the one-byte CSI), none of
/// which is text.
///
/// Unlike ↪'s `notes_paste`, line endings stay exactly as they came and an
/// unbracketed program still gets the paste: this is the person pasting, and
/// a multi-line paste behaves as it always has. Text that is nothing but
/// control characters writes nothing, not an empty bracket.
pub(crate) fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let clean: String = text
        .chars()
        .filter(|c| matches!(c, '\n' | '\r' | '\t') || !c.is_control())
        .collect();
    if clean.is_empty() {
        return Vec::new();
    }
    if bracketed {
        [b"\x1b[200~", clean.as_bytes(), b"\x1b[201~"].concat()
    } else {
        clean.into_bytes()
    }
}

/// A flat rectangle in window pixels, `(x, y, w, h)`: where something was
/// laid out before the barrel pass bent it.
type FlatRect = (f32, f32, f32, f32);

/// A document asked to open BESIDE this pane: Ctrl+Alt+click, the menu's
/// "Open beside", the floating square's "⇲ split", or `ctl doc beside`.
///
/// The pane cannot split itself — the tree is the workspace's — so it asks.
/// The workspace answers by focusing a pane in the tab already showing the
/// file, by splitting, or, at four panes, by floating the document here with
/// a sentence saying why.
pub struct OpenDoc {
    pub target: crate::docopen::DocTarget,
    /// The floating square's own view when the square is being promoted, so
    /// the new pane takes it over instead of opening the file a second time.
    pub carry: Option<gpui::Entity<crate::docview::DocumentView>>,
    pub by: crate::docopen::Asker,
    /// The painted row the click landed on, so a square opened instead of a
    /// split opens beside the line, as Alt+click's does.
    pub row: Option<usize>,
    /// Where `ctl doc beside` waits for the outcome. `None` for a gesture.
    pub reply: Option<std::sync::mpsc::Sender<String>>,
}

impl gpui::EventEmitter<OpenDoc> for TerminalView {}

/// A shift-clickable target lifted out of the grid: a web/file URL handed
/// straight to the system opener, or a filesystem path resolved against the
/// pane's cwd before opening.
#[derive(Debug, Clone, PartialEq)]
enum Link {
    Url(String),
    Path(String),
}

/// The modifiers a click was made with, as the `[doc-hit]` trace prints them:
/// `ctrl+alt`, `shift`, or `none`.
fn held_mods(m: crate::docopen::Mods) -> String {
    let held: Vec<&str> = [
        (m.control, "ctrl"),
        (m.alt, "alt"),
        (m.shift, "shift"),
        (m.platform, "super"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    if held.is_empty() {
        "none".into()
    } else {
        held.join("+")
    }
}

/// The click table's modifiers, from the ones gpui hands a press.
fn click_mods(m: gpui::Modifiers) -> crate::docopen::Mods {
    crate::docopen::Mods {
        alt: m.alt,
        control: m.control,
        shift: m.shift,
        platform: m.platform,
    }
}

/// Peel wrapping brackets/quotes and trailing sentence punctuation off a token
/// so `(https://x.com),` clicks as `https://x.com`.
fn trim_link_delims(s: &str) -> String {
    let mut s: String = s.trim().chars().filter(|c| *c != FILLER).collect();
    loop {
        let before = s.clone();
        // a fully-wrapping pair: ( … ), " … ", etc.
        let ch: Vec<char> = s.chars().collect();
        if ch.len() >= 2
            && matches!(
                (ch[0], ch[ch.len() - 1]),
                ('(', ')') | ('[', ']') | ('{', '}') | ('<', '>') | ('"', '"') | ('\'', '\'')
            )
        {
            s = ch[1..ch.len() - 1].iter().collect();
        }
        // trailing sentence punctuation
        while matches!(s.chars().last(), Some('.' | ',' | ';' | ':' | '!' | '?')) {
            s.pop();
        }
        // a stray closing bracket with no opener left inside (e.g. "x)" once the
        // comma is gone) — but keep balanced ones like a wikipedia "(foo)" URL
        while let Some(c) = s.chars().last() {
            let opener = match c {
                ')' => '(',
                ']' => '[',
                '}' => '{',
                '>' => '<',
                _ => break,
            };
            if s.contains(opener) {
                break;
            }
            s.pop();
        }
        if s == before {
            break;
        }
    }
    s
}

/// Collapse `.`/`..` segments lexically (no filesystem touch) so a joined
/// relative link is a clean absolute path.
fn lexical_normalize(path: &str) -> String {
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    for comp in std::path::Path::new(path).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

/// The link under byte `byte` of a run of bench text — the offset gpui's
/// layout answers a point with. [`link_at`] counts CHARACTERS, and bench text
/// is full of multi-byte glyphs (`→`, `◳`, `·`) ahead of the paths it quotes,
/// so the offset is converted here, once, rather than at each caller. `None`
/// for an offset that is not on a character boundary.
fn run_link(text: &str, byte: usize) -> Option<Link> {
    link_at(text, text.get(..byte)?.chars().count())
}

/// The link sitting under column `col` of a row of terminal text, if any. Pure:
/// expands the whitespace-delimited token, trims delimiters, then classifies it
/// as a URL (known scheme or `www.`) or a filesystem path (absolute, home-relative or containing a slash).
fn link_at(line: &str, col: usize) -> Option<Link> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let col = col.min(chars.len() - 1);
    if chars[col].is_whitespace() {
        return None;
    }
    let mut start = col;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let mut end = col;
    while end + 1 < chars.len() && !chars[end + 1].is_whitespace() {
        end += 1;
    }
    link_of_token(&chars[start..=end].iter().collect::<String>())
}

/// Classify one whitespace-free token as a link: trim delimiters, then a URL
/// (known scheme or `www.`) or a filesystem path (absolute, home-relative or containing a slash).
fn link_of_token(raw: &str) -> Option<Link> {
    let tok = trim_link_delims(raw);
    if tok.is_empty() {
        return None;
    }
    let lower = tok.to_ascii_lowercase();
    const SCHEMES: &[&str] = &[
        "http://", "https://", "file://", "ftp://", "ftps://", "mailto:",
    ];
    if SCHEMES.iter().any(|s| lower.starts_with(s)) {
        return Some(Link::Url(tok));
    }
    if let Some(rest) = lower.strip_prefix("www.") {
        if rest.contains('.') {
            return Some(Link::Url(format!("https://{tok}")));
        }
    }
    if tok.starts_with('/')
        || tok.starts_with("~/")
        || tok.starts_with("./")
        || tok.starts_with("../")
        // Codex displays repo-relative references without a leading "./".
        // pick_link still requires an anchored path that exists on disk.
        || (tok.contains('/') && !tok.contains(':'))
    {
        return Some(Link::Path(tok));
    }
    None
}

/// The column where a token broken at the end of grid row `r` carries on in row
/// `r+1`, or `None` when nothing runs across that boundary.
///
/// Row `r` must be filled to its last cell: a token that stopped short of the
/// edge was not broken by width. Then there are two ways a line gets broken. The
/// terminal's own soft wrap sets `WRAPLINE` (`wraps[r]`) and carries on at column
/// 0, so a space there means the token ended. An app that breaks its own lines
/// sets no flag and carries on at its margin: Claude Code indents every row of a
/// reply by two columns, so the second half of a path it broke begins at the
/// first cell with ink in it, never at column 0. Reading column 0 there is why a
/// wrapped link in a Claude pane opened as its first half, or not at all.
fn continuation_start(rows: &[Vec<char>], wraps: &[bool], r: usize) -> Option<usize> {
    let next = rows.get(r + 1)?;
    if !rows[r].last().is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    if wraps.get(r).copied().unwrap_or(false) {
        return next
            .first()
            .is_some_and(|c| !c.is_whitespace())
            .then_some(0);
    }
    next.iter().position(|c| !c.is_whitespace())
}

/// The second cell of a double-width letter, in a row read cell by cell. It
/// keeps every column where it stands on the glass and is no part of the text:
/// read as a space it would split the name `日本.md` in three.
const FILLER: char = '\0';

/// The blank a hidden cell is drawn as, as wide as the letter it hides.
fn blank_for(cell: &crate::vt::Cell) -> &'static str {
    if cell.flags.contains(Flags::WIDE_CHAR) {
        "  "
    } else {
        " "
    }
}

/// What stands in one cell of a row read cell by cell.
fn cell_letter(cell: &crate::vt::Cell) -> char {
    if cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
    {
        FILLER
    } else if cell.c == '\0' {
        ' '
    } else {
        cell.c
    }
}

/// The whitespace-free run of `row` that holds column `col`, as `start..end`.
fn token_span(row: &[char], col: usize) -> Option<(usize, usize)> {
    if !row.get(col).is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let mut start = col;
    while start > 0 && !row[start - 1].is_whitespace() {
        start -= 1;
    }
    let mut end = col + 1;
    while end < row.len() && !row[end].is_whitespace() {
        end += 1;
    }
    Some((start, end))
}

/// One reading of the link under a click, and the grid rows it covers.
#[derive(Debug, Clone, PartialEq)]
struct LinkSpan {
    link: Link,
    first: usize,
    last: usize,
}

/// Codex renders file references as parenthesized paths across indented rows,
/// sometimes breaking at a slash before the edge. The delimiters establish
/// that join without a width heuristic; blank rows and interior spaces stop it.
fn delimited_wrapped_link(rows: &[Vec<char>], vrow: usize, vcol: usize) -> Option<LinkSpan> {
    let last = vrow.min(rows.len().checked_sub(1)?);
    (0..=last).rev().find_map(|top| {
        rows[top]
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, ch)| **ch == '(')
            .find_map(|(start, _)| wrapped_link_from(rows, top, start, vrow, vcol))
    })
}

/// Read one explicit reference, discarding only the padding between its rows.
fn wrapped_link_from(
    rows: &[Vec<char>],
    top: usize,
    start: usize,
    vrow: usize,
    vcol: usize,
) -> Option<LinkSpan> {
    let head: String = rows[top][start + 1..].iter().collect();
    link_at(head.trim_end(), 0)?;
    let mut text = String::new();
    let mut clicked = false;
    let mut depth = 0;
    for (r, row) in rows.iter().enumerate().skip(top) {
        let begin = if r == top {
            start
        } else {
            row.iter().position(|c| !c.is_whitespace())?
        };
        let end = row.iter().rposition(|c| !c.is_whitespace())? + 1;
        for (c, ch) in row.iter().enumerate().take(end).skip(begin) {
            if ch.is_whitespace() {
                return None;
            }
            clicked |= r == vrow && c == vcol;
            text.push(*ch);
            match ch {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return (r > top && clicked)
                    .then(|| {
                        Some(LinkSpan {
                            link: link_of_token(&text)?,
                            first: top,
                            last: r,
                        })
                    })
                    .flatten();
            }
        }
    }
    None
}

/// The rules a table's cells are drawn between: Claude Code draws a Markdown
/// table with box rules, light or heavy.
fn is_cell_border(c: char) -> bool {
    matches!(c, '│' | '┃')
}

/// Every reading of a link broken inside a table cell, the most-joined first.
///
/// Claude Code wraps a cell's text at the cell's own width, so a path in a
/// cell is broken at the space before the `│`, never at the grid's edge, and
/// carries on in the same cell of the row below — where [`continuation_start`]
/// finds a rule, not the rest of the path. Parker's links table of 2026-10-20
/// opened as `…2026-10-19-g`, which is no file, and so did nothing.
///
/// The clicked cell is read as a grid of its own: every row of the table that
/// has the same two rules at the same columns, with the space of padding on
/// each side taken off, so text that fills the cell reaches that grid's edge
/// exactly as text that fills the screen reaches the screen's. Empty off a
/// table, on a rule or in the padding.
fn table_cell_readings(rows: &[Vec<char>], vrow: usize, vcol: usize) -> Vec<LinkSpan> {
    let Some(row) = rows.get(vrow).filter(|r| vcol < r.len()) else {
        return Vec::new();
    };
    let (Some(left), Some(right)) = (
        row[..vcol].iter().rposition(|c| is_cell_border(*c)),
        row[vcol..]
            .iter()
            .position(|c| is_cell_border(*c))
            .map(|r| vcol + r),
    ) else {
        return Vec::new();
    };
    let inside = |r: &Vec<char>| {
        r.get(left).copied().is_some_and(is_cell_border)
            && r.get(right).copied().is_some_and(is_cell_border)
    };
    let mut top = vrow;
    while top > 0 && inside(&rows[top - 1]) {
        top -= 1;
    }
    let mut bottom = vrow;
    while bottom + 1 < rows.len() && inside(&rows[bottom + 1]) {
        bottom += 1;
    }
    let (a, b) = (left + 2, right - 1);
    if vcol < a || vcol >= b {
        return Vec::new();
    }
    let cells: Vec<Vec<char>> = (top..=bottom).map(|r| rows[r][a..b].to_vec()).collect();
    wrapped_link_candidates(&cells, &vec![false; cells.len()], vrow - top, vcol - a)
        .into_iter()
        .map(|s| LinkSpan {
            first: s.first + top,
            last: s.last + top,
            ..s
        })
        .collect()
}

/// Every reading of the link under a click on grid row `vrow`, column `vcol`,
/// the most-joined first. Pure: testable without a live grid.
///
/// The clicked token is extended upward while it begins where its row carries
/// on from the row above (see [`continuation_start`]), and downward while it
/// runs to its row's last cell and the next row carries it on. Each half is only
/// the token at that edge, never the whole row, so a margin, a `Target:` label
/// or the prose after the link stays out of it.
///
/// Every join is offered rather than the longest alone, because the width alone
/// cannot tell a path broken at the edge from a path that ended exactly at the
/// edge with the next word starting the row below. [`pick_link`] asks the disk.
/// A join that holds two schemes is two links that happened to meet, and is
/// dropped here.
fn wrapped_link_candidates(
    rows: &[Vec<char>],
    wraps: &[bool],
    vrow: usize,
    vcol: usize,
) -> Vec<LinkSpan> {
    let Some((start, end)) = rows.get(vrow).and_then(|row| token_span(row, vcol)) else {
        return Vec::new();
    };
    let text = |r: usize, a: usize, b: usize| rows[r][a..b].iter().collect::<String>();
    // The halves above, nearest first.
    let mut ups: Vec<String> = Vec::new();
    let (mut r, mut from) = (vrow, start);
    while r > 0 && continuation_start(rows, wraps, r - 1) == Some(from) {
        let above = &rows[r - 1];
        let Some((a, b)) = token_span(above, above.len() - 1) else {
            break;
        };
        ups.push(text(r - 1, a, b));
        (r, from) = (r - 1, a);
    }
    // The halves below, nearest first.
    let mut downs: Vec<String> = Vec::new();
    let (mut r, mut to) = (vrow, end);
    while to == rows[r].len() {
        let Some(c) = continuation_start(rows, wraps, r) else {
            break;
        };
        let Some((a, b)) = token_span(&rows[r + 1], c) else {
            break;
        };
        downs.push(text(r + 1, a, b));
        (r, to) = (r + 1, b);
    }
    let middle = text(vrow, start, end);
    // A table cell's own reading first: it is the only one that can see past
    // the rule a cell's text was broken at.
    let mut out: Vec<LinkSpan> = table_cell_readings(rows, vrow, vcol);
    if let Some(d) = delimited_wrapped_link(rows, vrow, vcol) {
        if out.iter().all(|c| c.link != d.link) {
            out.push(d);
        }
    }
    for up in (0..=ups.len()).rev() {
        for down in (0..=downs.len()).rev() {
            let mut tok: String = ups[..up].iter().rev().map(String::as_str).collect();
            tok.push_str(&middle);
            downs[..down].iter().for_each(|d| tok.push_str(d));
            if up + down > 0 && tok.matches("://").count() > 1 {
                continue;
            }
            let Some(link) = link_of_token(&tok) else {
                continue;
            };
            if out.iter().all(|c| c.link != link) {
                out.push(LinkSpan {
                    link,
                    first: vrow - up,
                    last: vrow + down,
                });
            }
        }
    }
    out
}

/// The link a click opens, chosen from its readings most-joined first, as the
/// target and the grid rows it covers.
///
/// Anything on this disk is checked on this disk: a path or a `file://` link
/// is taken only if what it names exists, so a path that ended at the edge
/// before an ordinary word opens as itself rather than as the two glued
/// together. A web address cannot be checked and the most-joined one is taken.
/// With nothing confirmed, a `file://` link is still handed on as the old click
/// did, and a bare path that names nothing is not a link at all.
fn pick_link(
    readings: &[LinkSpan],
    cwd: Option<&str>,
    exists: impl Fn(&str) -> bool,
) -> Option<(String, usize, usize)> {
    for c in readings {
        let target = match &c.link {
            Link::Url(u) => match reveal_target(u) {
                Some(path) if !exists(&path) => continue,
                _ => u.clone(),
            },
            Link::Path(p) => match resolve_path(p, cwd).filter(|a| exists(a)) {
                Some(abs) => abs,
                None => continue,
            },
        };
        return Some((target, c.first, c.last));
    }
    match readings.first() {
        Some(LinkSpan {
            link: Link::Url(u),
            first,
            last,
        }) => Some((u.clone(), *first, *last)),
        _ => None,
    }
}

/// A bare file name under a click, such as `README.md` in a listing `ls`
/// printed. It has no slash, so [`link_of_token`] passes it by, and it names a
/// file only relative to some folder the screen does not say. It is offered
/// last, so [`pick_link`] takes it only when no other reading held and the
/// pane's own folder holds a file by that name.
///
/// Read at a click and never for colour: every word on the screen is a
/// possible file name, and only the disk can say which ones are.
fn bare_name_reading(rows: &[Vec<char>], vrow: usize, vcol: usize) -> Option<LinkSpan> {
    let row = rows.get(vrow)?;
    let (start, end) = token_span(row, vcol)?;
    let tok = trim_link_delims(&row[start..end].iter().collect::<String>());
    let bare = !matches!(tok.as_str(), "" | "." | "..")
        && !tok.contains('/')
        && !tok.starts_with('~')
        && link_of_token(&tok).is_none();
    bare.then_some(LinkSpan {
        link: Link::Path(tok),
        first: vrow,
        last: vrow,
    })
}

/// What a completed cut link was read from: the rows cut around it, which of
/// them was clicked, and the transcript's length and time.
type CutKey = (
    Vec<crate::cutlink::CutRow>,
    usize,
    u64,
    Option<std::time::SystemTime>,
);

/// What the cell under a click links to by OSC 8, the escape a program uses
/// to put a target behind the text it prints.
#[derive(Debug, Clone, PartialEq)]
enum CellLink {
    /// No hyperlink: the text on the screen is all there is to read.
    Text,
    /// A link TD does not follow: a web address, which its label may
    /// misstate, or a file on another machine. The text decides, as before.
    Unfollowed,
    /// A file on this machine, as the one reading a click takes.
    File(LinkSpan),
}

/// What an OSC 8 link `uri` on grid rows `first..=last` gives a click: the file
/// it names, when it is a `file://` link on this machine (`host` is this
/// machine's name), and otherwise [`CellLink::Unfollowed`].
///
/// `eza --hyperlink` writes `file:///home/…/my%20notes.md` behind
/// `'my notes.md'`, and GNU `ls --hyperlink` writes `file://legion/home/…`
/// behind a name: an exact path whichever folder was listed and wherever the
/// shell has been since, which the bare name alone cannot give.
fn hyperlink_reading(uri: &str, host: Option<&str>, first: usize, last: usize) -> CellLink {
    match uri
        .starts_with("file://")
        .then(|| reveal_target_on(uri, host))
        .flatten()
    {
        Some(path) => CellLink::File(LinkSpan {
            link: Link::Path(path),
            first,
            last,
        }),
        None => CellLink::Unfollowed,
    }
}

/// The grid rows a hyperlink on row `row` covers: that row, and every row
/// above and below it that `holds` the same link without a break. A name
/// wrapped at the pane's edge is one link on two rows, and the Alt frame takes
/// in both.
fn hyperlink_rows(row: usize, rows: usize, holds: impl Fn(usize) -> bool) -> (usize, usize) {
    let mut first = row;
    while first > 0 && holds(first - 1) {
        first -= 1;
    }
    let mut last = row;
    while last + 1 < rows && holds(last + 1) {
        last += 1;
    }
    (first, last)
}

/// The link under character `col` of one line of text the FOCUS reader shows,
/// chosen as [`pick_link`] chooses one on the grid. The reader's text is the
/// conversation, one whole line per entry and wrapped only as it is drawn, so
/// there is no row below to carry a link on into.
fn line_link(
    line: &str,
    col: usize,
    cwd: Option<&str>,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    let row: Vec<char> = line.chars().collect();
    pick_link(
        &wrapped_link_candidates(&[row], &[false], 0, col),
        cwd,
        exists,
    )
    .map(|(target, _, _)| target)
}

/// What a modified press in the FOCUS reader did with the link under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReaderClick {
    /// It opened in TD, over this pane or beside it, so the reader has to get
    /// out of the way for it to be seen.
    Opened,
    /// It went to the desktop, which shows it elsewhere; the reader stays.
    Handed,
    /// Nothing under it to open: the press is the reader's, a selection.
    Pass,
}

/// Paint the rest of a link the width broke in the colour of its first half.
///
/// The overlay classifies one row at a time, so a fragment on the row below
/// was coloured only when it looked like a link by itself: Claude's
/// `es/HANDOFF-….md` has a slash and lit up, `ascade-and-….md` has none and
/// stayed prose. Here, a row whose last token is a link (or the carried-on half
/// of one) and fills the row to its edge hands the colour of its last cell to
/// the token that carries it on, and a row that is nothing but that half hands
/// it further down. Colour only — [`wrapped_link_candidates`] decides what a
/// click opens.
fn carry_link_colour(rows: &[Vec<char>], wraps: &[bool], palettes: &mut [Vec<Hsla>]) {
    // The span of the carried-on half on the current row, if one arrived.
    let mut carried: Option<(usize, usize)> = None;
    for r in 0..rows.len() {
        let came = carried.take();
        let Some(c) = continuation_start(rows, wraps, r) else {
            continue;
        };
        let row = &rows[r];
        let Some((a, b)) = token_span(row, row.len() - 1) else {
            continue;
        };
        let inside =
            came == Some((a, b)) || link_of_token(&row[a..b].iter().collect::<String>()).is_some();
        let (Some(ink), Some((na, nb))) = (
            palettes.get(r).and_then(|p| p.get(b - 1)).copied(),
            token_span(&rows[r + 1], c),
        ) else {
            continue;
        };
        if !inside {
            continue;
        }
        if let Some(next) = palettes.get_mut(r + 1) {
            next.iter_mut().take(nb).skip(na).for_each(|h| *h = ink);
        }
        carried = Some((na, nb));
    }
}

/// Smart-reflow selected terminal text for the clipboard. TUI agents like Claude
/// Code wrap their own prose and commands to the pane width and emit *real* line
/// breaks; those breaks land in the grid as separate rows, so a naïve copy
/// pastes one paragraph (or one long command) as a stack of short lines. This
/// rejoins rows that were broken purely *by width* back into one logical line,
/// while leaving genuine structure alone.
///
/// Precision is the width test: a row counts as a wrap only when it reaches
/// ~`cols` — i.e. the first word of the next row could not have fit after it —
/// so text wrapped at a *narrower* fixed column (email at 72, source at 100) is
/// left untouched. A row filled to exactly `cols` partway through a token too
/// long to have moved down whole is a mid-token wrap and is glued with no space
/// (one that ended at a word is rejoined with its space, see
/// `doc::full_row_join`); a shorter-but-still-full row wrapped at a word boundary
/// (its trailing space trimmed) is rejoined with a single space. Blank lines
/// stay as paragraph breaks; indented, code-fenced, and rule/box-drawing rows
/// are never merged. The native `selection_to_string` already strips genuine
/// terminal soft-wrap, so those rows arrive pre-joined and pass through here
/// unchanged. Pure: unit-tested without a live grid.
pub(crate) fn reflow_wrapped_copy(text: &str, cols: usize) -> String {
    let rows: Vec<&str> = text.split('\n').collect();
    reflow_wrapped_copy_spans(&rows, cols)
        .into_iter()
        .map(|l| l.text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// One reconstructed logical line, plus the inclusive range of input rows it was
/// assembled from. The row span is what makes the reflow usable for anything
/// other than a drag-selection: it says *which rows on screen* a copyable line
/// occupies, so a hover affordance can be drawn around exactly those.
#[derive(Debug, Clone, PartialEq)]
struct LogicalLine {
    text: String,
    /// First input row of this logical line (inclusive).
    first: usize,
    /// Last input row of this logical line (inclusive). Equal to `first` for an
    /// unwrapped line.
    last: usize,
}

/// The span-reporting core of [`reflow_wrapped_copy`] — same joining rules, but
/// it also reports which rows produced each logical line. `reflow_wrapped_copy`
/// is a thin wrapper over this, so the two can never disagree about where a
/// logical line begins and ends.
///
/// Blank rows are emitted as empty lines (paragraph breaks) with their own
/// one-row span, exactly as the text path does, so the wrapper's `join("\n")`
/// reproduces its previous output byte for byte. Callers that want *hoverable*
/// regions must skip them.
///
/// IMPORTANT: rows must arrive with trailing padding trimmed. A terminal grid is
/// space-padded to the full column count, and `wrap_join`'s width test reads a
/// padded row as full-width — so feeding raw grid rows in makes every row look
/// like a wrap and glues the whole screen into one line. Pure: testable without
/// a live grid.
fn reflow_wrapped_copy_spans(rows: &[&str], cols: usize) -> Vec<LogicalLine> {
    reflow_rows(rows, &[], cols)
}

/// [`reflow_wrapped_copy_spans`] for rows read straight off the grid, with each
/// row's soft-wrap flag: `soft[i]` says the terminal itself wrapped row `i` into
/// row `i + 1`. Such a pair is one line cut by character, wherever the cut fell,
/// so it joins as it stands and never goes to `wrap_join`'s guess; a row the
/// terminal wrapped must arrive untrimmed, since a space in its last column is
/// part of the line. Rows with no flag (or past the end of `soft`) are judged by
/// the width test as before.
fn reflow_rows(rows: &[&str], soft: &[bool], cols: usize) -> Vec<LogicalLine> {
    let one_per_row = |rows: &[&str]| -> Vec<LogicalLine> {
        rows.iter()
            .enumerate()
            .map(|(i, r)| LogicalLine {
                text: (*r).to_string(),
                first: i,
                last: i,
            })
            .collect()
    };
    if cols == 0 {
        return one_per_row(rows);
    }
    let mut out: Vec<LogicalLine> = Vec::new();
    // The logical line under construction: its text, the columns the last raw row
    // filled (the row the wrap test is applied against), that row's
    // margin, and the span of input rows it has consumed so far.
    let mut cur: Option<(String, usize, usize, usize, usize)> = None;
    for (i, raw) in rows.iter().enumerate() {
        let raw = *raw;
        let row_len = crate::doc::columns(raw);
        let indent = raw.len() - raw.trim_start_matches(' ').len();
        let continues = i > 0 && soft.get(i - 1).copied().unwrap_or(false);
        if continues {
            if let Some((mut acc, _, prev_indent, first, _)) = cur.take() {
                acc.push_str(raw);
                cur = Some((acc, row_len, prev_indent, first, i));
                continue;
            }
        }
        if raw.trim().is_empty() {
            if let Some((text, _, _, first, last)) = cur.take() {
                out.push(LogicalLine { text, first, last });
            }
            out.push(LogicalLine {
                text: String::new(),
                first: i,
                last: i,
            });
            continue;
        }
        match cur.take() {
            None => cur = Some((raw.to_string(), row_len, indent, i, i)),
            Some((mut acc, prev_len, prev_indent, first, last)) => {
                // Claude Code starts every row of a reply two columns in. An
                // indent that two rows share is a margin, not structure, so the
                // pair is judged as if it were not there; an indent that differs
                // from the row above is still structure and still breaks. Every
                // joined row shares the margin, so `acc` opens with it too. A row
                // one column deeper than the margin may be a wrapped row carrying
                // the space it was cut at; `wrap_join` decides, judged past the
                // margin as well.
                let m = if indent == prev_indent || indent == prev_indent + 1 {
                    prev_indent
                } else {
                    0
                };
                // The row above can be shorter than the indent its line began
                // with, where the terminal's own wrap left a few letters over.
                let filled = prev_len.saturating_sub(m);
                let joined = wrap_join(&acc[m..], filled, &raw[m..], cols.saturating_sub(m));
                let raw = &raw[m..];
                match joined {
                    WrapJoin::Glue => {
                        acc.push_str(raw);
                        cur = Some((acc, row_len, prev_indent, first, i));
                    }
                    WrapJoin::Space => {
                        acc.push(' ');
                        acc.push_str(raw);
                        cur = Some((acc, row_len, prev_indent, first, i));
                    }
                    WrapJoin::Break => {
                        out.push(LogicalLine {
                            text: acc,
                            first,
                            last,
                        });
                        cur = Some((rows[i].to_string(), row_len, indent, i, i));
                    }
                }
            }
        }
    }
    if let Some((text, _, _, first, last)) = cur.take() {
        out.push(LogicalLine { text, first, last });
    }
    out
}

/// Shell verbs common enough in agent output that seeing one in first position
/// is strong evidence the line is a command rather than prose. Deliberately a
/// closed list: the copy affordance is opt-in per line, and a false positive
/// (a chip over an English sentence) is more corrosive than a false negative.
const COMMAND_VERBS: &[&str] = &[
    "awk",
    "bash",
    "bun",
    "bunx",
    "cargo",
    "cat",
    "cd",
    "chmod",
    "chown",
    "cp",
    "curl",
    "diff",
    "docker",
    "echo",
    "env",
    "find",
    "gh",
    "git",
    "grep",
    "gzip",
    "head",
    "hyprctl",
    "jq",
    "kubectl",
    "ln",
    "ls",
    "make",
    "mkdir",
    "mv",
    "node",
    "npm",
    "npx",
    "pip",
    "pip3",
    "python",
    "python3",
    "rg",
    "rm",
    "rsync",
    "scp",
    "sed",
    "sh",
    "ssh",
    "sudo",
    "systemctl",
    "tail",
    "tar",
    "tmux",
    "touch",
    "wget",
    "xargs",
    "zsh",
];

/// Whether a reconstructed logical line earns a one-click copy affordance.
///
/// v1 is deliberately STRICT — commands only. Offering a chip on every logical
/// line is never *wrong*, but it makes the pane restless, and the whole value of
/// the affordance is that its presence means "this is a thing you run". JSON and
/// prose are out of scope: JSON carries real line breaks, so the reflow leaves
/// it alone and there is nothing to reconstruct.
///
/// The elision rule is not a heuristic, it is a hard guarantee. A line carrying
/// `…` is an *illustration* — an agent showing the shape of a command with the
/// boring parts cut out. Copying it produces something that looks authoritative
/// and cannot work. Such lines get no chip at all: not a warning, not a disabled
/// state. Silence is the correct affordance for text that must not be copied.
pub(crate) fn is_copyable_command(line: &str) -> bool {
    let t = line.trim();
    if t.chars().count() < 4 {
        return false;
    }
    // an elided illustration is never runnable — never offer it
    if t.contains('…') {
        return false;
    }
    // `! cmd` (the Claude Code run prefix) and `$ cmd` (the docs convention) are
    // explicit "this is a command" markers, and settle it on their own.
    let body = match t.strip_prefix('!').or_else(|| t.strip_prefix('$')) {
        Some(rest) if rest.starts_with(' ') => return rest.trim().chars().count() >= 2,
        _ => t,
    };
    // Otherwise the first token has to look like something you can execute.
    let Some(first) = body.split_whitespace().next() else {
        return false;
    };
    // A path to an executable: ./script.sh, /usr/bin/thing, ~/bin/td-send
    if first.starts_with("./") || first.starts_with('/') || first.starts_with("~/") {
        return !first.ends_with('.') && body.split_whitespace().count() >= 1;
    }
    // A line-initial URL: the other string you constantly need WHOLE. Link
    // tables and agent replies wrap them, and half a URL is as dead as half a
    // command. First-token-only keeps prose ("see https://…") chip-free.
    let lower = first.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("file://")
    {
        return true;
    }
    // An env assignment prefix (FOO=1 cmd …) reads as a command line.
    if first.contains('=') && !first.contains(' ') && body.split_whitespace().count() >= 2 {
        return true;
    }
    COMMAND_VERBS.contains(&first)
}

/// Turn a path link into an absolute path: expand a leading `~`, and join a
/// relative path onto the pane's cwd. Returns None if it can't be anchored.
fn resolve_path(p: &str, cwd: Option<&str>) -> Option<String> {
    let expanded = if p == "~" {
        std::env::var("HOME").ok()?
    } else if let Some(rest) = p.strip_prefix("~/") {
        format!("{}/{}", std::env::var("HOME").ok()?, rest)
    } else {
        p.to_string()
    };
    let full = if expanded.starts_with('/') {
        expanded
    } else {
        let base = cwd?;
        std::path::Path::new(base)
            .join(&expanded)
            .to_string_lossy()
            .into_owned()
    };
    Some(lexical_normalize(&full))
}

/// Spawn a helper detached from us — its own session, no inherited stdio — so
/// it outlives the click and never blocks the UI.
///
/// A test build starts nothing: a pane driven by the harness that reached the
/// desktop would open a file manager or a browser on the machine running
/// `cargo test`. The launch is written down in [`DESKTOP_LAUNCHES`] instead,
/// so a test can say what would have gone to the desktop. Decided with
/// `cfg!` rather than a cfg attribute because the source scans in this file's
/// tests cut it at the first such attribute they find.
fn spawn_detached(program: &str, args: &[&str]) {
    if cfg!(test) {
        let line = std::iter::once(program)
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        DESKTOP_LAUNCHES.with(|l| l.borrow_mut().push(line));
        return;
    }
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = crate::session::spawn_and_reap(&mut cmd);
}

thread_local! {
    /// What [`spawn_detached`] would have started, in a test build; always
    /// empty in one that ships. Per thread because gpui runs a test's work on
    /// the test's own thread, and tests run beside each other.
    static DESKTOP_LAUNCHES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Is this session managed by uwsm (Omarchy's, and any `uwsm start`ed Wayland
/// session)? There, a GUI app is expected to be launched through `uwsm-app --`,
/// which puts it in its OWN systemd scope under `app.slice` instead of leaving
/// it a child of whatever spawned it — Omarchy's launchers are literally
/// `exec setsid uwsm-app -- nautilus …`, and its Quickshell panels reveal files
/// the same way. `uwsm-app` is a client for `wayland-wm-app-daemon.service` and
/// talks to it through a FIFO in `$XDG_RUNTIME_DIR`; with no daemon it restarts
/// units and blocks on its own timeouts, so the FIFO is the honest test of
/// whether this route is available. Anywhere else — GNOME, KDE, X11, a bare
/// compositor — this is false and we spawn the program directly, as before.
fn session_uses_uwsm() -> bool {
    let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") else {
        return false;
    };
    std::path::Path::new(&format!("{dir}/uwsm-app-daemon-in")).exists()
}

/// Hand a URL/path to the system default tool (`xdg-open`), detached so it
/// outlives the click and never blocks the UI. On a uwsm session the launch
/// goes through `uwsm-app` so the opened app is scoped to the desktop rather
/// than to this terminal — closing the pane that printed a link should not be
/// able to take the PDF it opened with it.
pub(crate) fn open_with_system(target: &str) {
    if session_uses_uwsm() {
        spawn_detached("uwsm-app", &["--", "xdg-open", target]);
    } else {
        spawn_detached("xdg-open", &[target]);
    }
}

/// Start a desktop program of its own — gliff showing a far machine's screen
/// is the first — detached, and on a uwsm session in its own scope, for the
/// reason [`open_with_system`] gives: the window it opens is the desktop's,
/// and closing this terminal must not be able to take it along.
pub(crate) fn launch_gui(program: &str, args: &[&str]) {
    if session_uses_uwsm() {
        let mut all = vec!["--", program];
        all.extend_from_slice(args);
        spawn_detached("uwsm-app", &all);
    } else {
        spawn_detached(program, args);
    }
}

/// The filesystem item a clicked link points at, or None when there is nothing
/// on this disk to show — an `http(s)` link, or a `file://` URI naming another
/// host. Accepts what `link_under` hands back: an already-absolute path, or a
/// URL. The tricky half (percent-decoding, which authorities mean this
/// machine) is [`reveal_target_on`], testable without a file manager.
/// The file name a link names when it is a local file that is not on disk,
/// for saying so; `None` for a file that is there, or for anything that is not
/// a local path (a web link, another machine's file).
fn missing_local_file(target: &str) -> Option<String> {
    let path = reveal_target(target)?;
    // A link into a page carries its #section (or a ?query): the file is the
    // part before it, and a file that is there is not missing.
    let bare = path.split(['#', '?']).next().unwrap_or(&path);
    if std::path::Path::new(&path).exists() || std::path::Path::new(bare).exists() {
        return None;
    }
    let path = std::path::Path::new(bare);
    Some(
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned()),
    )
}

fn reveal_target(target: &str) -> Option<String> {
    reveal_target_on(target, this_host())
}

/// [`reveal_target`], told the name this machine goes by. Pure.
///
/// `file://<authority>/path`: an empty authority or `localhost` means this
/// machine, and so does this machine's own name, which GNU `ls --hyperlink`
/// writes into every link it prints (`file://legion/home/…`). Any other
/// authority is someone else's disk and there is nothing here to reveal.
fn reveal_target_on(target: &str, host: Option<&str>) -> Option<String> {
    if target.starts_with('/') {
        return Some(target.to_string());
    }
    let rest = target.strip_prefix("file://")?;
    let (authority, path) = rest.split_at(rest.find('/')?);
    let here = authority.is_empty()
        || authority.eq_ignore_ascii_case("localhost")
        || host.is_some_and(|h| authority.eq_ignore_ascii_case(h));
    here.then(|| crate::docview::percent_decode(path))
}

/// The name this machine goes by, read once: the kernel's, which is what
/// `gethostname` answers and so what `ls --hyperlink` writes into its links.
/// `None` where it cannot be read, and then only an empty or `localhost`
/// authority counts as this machine.
fn this_host() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .ok()
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
    })
    .as_deref()
}

/// Encode an absolute path as a `file://` URI. Everything outside the URI
/// unreserved set is escaped, `/` excepted — a space or a `#` in a filename
/// otherwise truncates the URI at the receiving end.
fn path_to_file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Wrap a string so a POSIX shell reads it as one literal argument.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The shell one-liner that reveals `path`. Pure, so the quoting and both
/// branches are testable without a desktop.
///
/// `org.freedesktop.FileManager1.ShowItems` is the desktop-wide interface for
/// showing an item *selected* in its folder — Nautilus, Dolphin, Nemo, Thunar
/// and PCManFM all export it, and it is what "reveal in folder" means on every
/// other OS. It is also D-Bus *activation*: the manager is started by the
/// session, not by us, so it is correctly scoped whatever desktop this is. Only
/// the fallback — a desktop exporting no such manager, which gets the containing
/// directory opened instead — is ours to place, and there `use_uwsm` routes it
/// through `uwsm-app` the way the rest of an Omarchy session launches apps.
///
/// The fallback rides inside the same `sh` because whether the D-Bus call failed
/// is only knowable after it returns, and the UI thread will not wait for it.
///
/// The wait for that answer is capped at [`REVEAL_REPLY_TIMEOUT_MS`]. D-Bus's
/// own default is 25 seconds, and a manager can own the name and never answer:
/// Strata 0.21.0 does, so with it running every reveal sat for 25 seconds
/// before the fallback opened the folder (measured 2026-10-19). The cap is
/// generous enough for a manager that is being cold-started by activation, and
/// one that answers late gets the folder opened as well, a second window rather
/// than half a minute of nothing.
fn reveal_script(path: &str, use_uwsm: bool) -> String {
    let parent = std::path::Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "/".to_string());
    let opener = if use_uwsm {
        "uwsm-app -- xdg-open"
    } else {
        "xdg-open"
    };
    format!(
        "dbus-send --session --print-reply --reply-timeout={REVEAL_REPLY_TIMEOUT_MS} \
         --dest=org.freedesktop.FileManager1 \
         /org/freedesktop/FileManager1 org.freedesktop.FileManager1.ShowItems \
         array:string:{} string:'' >/dev/null 2>&1 || {opener} {} >/dev/null 2>&1",
        shell_quote(&path_to_file_uri(path)),
        shell_quote(&parent),
    )
}

/// How long a reveal waits for the file manager to answer before opening the
/// folder itself. See [`reveal_script`].
const REVEAL_REPLY_TIMEOUT_MS: u32 = 3000;

/// Show `path` in the system file manager with the item itself selected, rather
/// than opening it — the "where does this actually live?" answer to a path a
/// pane just printed.
fn reveal_with_system(path: &str) {
    spawn_detached("sh", &["-c", &reveal_script(path, session_uses_uwsm())]);
}

/// Screen→content barrel map — identical to the per-rect warp in
/// `gpui_wgpu/src/crt_pass.wgsl` (`fs_crt`): the content displayed at a
/// rect-local screen point `(sx, sy)` ∈ [0,1]² is sampled from
/// `0.5 + (s − 0.5)·f`, with `f = 1 + k1·r² + k2·r⁴` and `r²` in that same
/// rect-local space. The shader is a *gather*, so hit-testing applies the SAME
/// forward map (no inverse) to land a click on the exact cell shown under it.
/// `f == 1` when curvature is zero, so this is the identity for a flat pane.
pub(crate) fn warp_screen_to_content(sx: f32, sy: f32, k1: f32, k2: f32) -> (f32, f32) {
    let cu = sx - 0.5;
    let cv = sy - 0.5;
    let r2 = cu * cu + cv * cv;
    let f = 1.0 + k1 * r2 + k2 * r2 * r2;
    (0.5 + cu * f, 0.5 + cv * f)
}

/// Apply the mode's screen colour over the structural theme.
///
/// The catalog includes remote clients, providers, editors, monitors and
/// consoles. Gated by [`maybe_mode_theme`]; recognition grants no capabilities.
fn mode_theme(base: &Theme, mode: &PaneMode) -> Theme {
    let mut th = base.clone();
    let Some([accent, text, faint, cursor]) = crate::terminal_state::colours(mode) else {
        return th;
    };
    let acc: gpui::Hsla = gpui::rgb(accent).into();
    th.accent = acc;
    th.text = gpui::rgb(text).into();
    th.faint = gpui::rgb(faint).into();
    th.cursor = gpui::rgb(cursor).into();
    // tint the tube's depths toward the mode hue
    let mut bg = acc;
    bg.s = 0.35;
    bg.l = 0.035;
    th.bg = bg;
    let mut surface = acc;
    surface.s = 0.32;
    surface.l = 0.07;
    th.surface = surface;
    // default fg/ANSI-7-ish stays app-controlled; swap the green slots' default fg
    th.ansi[7] = th.text;
    th
}

/// Whether a pane wears the phosphor of the PROGRAM inside it, or the theme it
/// inherited — the whole of the TERMINAL STATE decision, as a pure function.
///
/// Two conditions, and they answer different questions. `inherit` is the pane's:
/// a pane carrying its own theme chose that look deliberately and the tint must
/// never stomp it. `tint` is the window's: [`agent_tint`], the persisted
/// preference this function exists to honour.
///
/// It existed as the `inherit` half alone, and the consequence was that
/// following outer did not mean "wear what the window wears" — it meant "wear
/// what the program is". Starting `claude` in a green shell pane turned the
/// whole tube amber, and the only escape was to pin a per-pane override, which
/// is the opposite of following. The preference defaults OFF, so an inherited
/// theme is now inherited; turn it on to get the amber/cyan/violet tubes back.
fn maybe_mode_theme(base: &Theme, mode: &PaneMode, inherit: bool, tint: bool) -> Theme {
    if inherit && tint {
        mode_theme(base, mode)
    } else {
        base.clone()
    }
}

/// The faces a floating document square is drawn over, hit-tested on, and
/// closed from with Escape: the terminal and the bench. Not the document face,
/// which is already a document filling the pane.
///
/// It was the terminal alone, and the bench was the one place an agent's
/// artifacts are listed — so a click on one handed the file to the desktop and
/// emptied the bench behind it. Parker, 2026-09-25: *"clicking on it wipes the
/// screen (which it shouldn't)"*.
fn float_shows_on(face: crate::workbench::Face) -> bool {
    matches!(
        face,
        crate::workbench::Face::Terminal | crate::workbench::Face::Workbench
    )
}

const HEADER_H: f32 = 40.0;
/// The smallest breathing border the grid ever keeps off any edge (px). On a
/// flat or tiny pane the 2% term falls below this and the floor takes over.
const PAD_MIN: f32 = 4.0;

/// How far up the scrollback the once-a-second latch looks for the person's
/// own last turn.
///
/// A floor on the cost of NOT finding one: the walk is cheap when it hits,
/// and the length of the whole history when it misses. Two thousand rows is
/// several screens of tool output above the message being answered, and a
/// turn further up than that is not the one on the bench.
const DEEP_ASK_ROWS: i32 = 2000;

/// Padding (px) that frames the terminal grid inside its tube, returned as
/// `(pad_x, pad_y)` for the left/right and top/bottom insets. Two terms add up:
///
/// 1. **Breathing border** — `max(PAD_MIN, 2%)` of the axis, so text never hugs
///    the glass and the border scales with the pane instead of being a fixed
///    sliver that looks cramped on a large pane.
/// 2. **Barrel-warp overscan** — the CRT warp is a framebuffer gather
///    (`fs_crt`, mirrored by [`warp_screen_to_content`]): each edge pixel samples
///    content from `0.5 + (s−0.5)·f`, `f = 1 + k1·r² + k2·r⁴`, so the outer
///    `~0.5·(f−1)` band of each axis maps *past* the content and smears into an
///    overscan border. Without compensation that band eats the edge rows — and
///    the **prompt lives on the bottom row**, so it was the visible casualty
///    (see the curve-bottom-cutoff bug). We reserve that band on every side so
///    the edge rows/cols sit inside the warp's visible region. `r²≈0.25` is the
///    mid-edge; the `1.15` nudges the inset toward the harder-bowing corners.
///
/// Curvature is symmetric top/bottom, so the frame reads even all around. A flat
/// pane (`k1=k2=0`) collapses term 2 and keeps just the breathing border.
/// Used by the renderer, [`Self::sync_size`] (grid fit) and
/// [`Self::viewport_cell`] (hit-test) so all three agree on where the grid sits.
/// A length as gpui lays it out: rounded to whole device pixels, ties toward
/// zero, the rule gpui applies to every authored size before layout
/// (`round_to_device_pixel` in gpui's util.rs). Returned in logical pixels.
pub(crate) fn laid_out_length(logical: f32, scale: f32) -> f32 {
    if scale <= 0.0 {
        return logical;
    }
    let device = logical * scale;
    (device.abs() - 0.5).ceil().copysign(device) / scale
}

/// A picture's pixels as a gpui texture: cropped to the part the program asked
/// to show, and turned from RGBA into the BGRA gpui uploads. Takes the pixels
/// by value, because they were copied out of the core to be converted here.
fn picture_texture(data: crate::vt::PictureData, crop: [f32; 4]) -> Option<Arc<gpui::RenderImage>> {
    let mut pixels = image::RgbaImage::from_raw(data.width, data.height, data.rgba)?;
    if crop != [0.0, 0.0, 1.0, 1.0] {
        let (w, h) = (data.width as f32, data.height as f32);
        let x = (crop[0] * w).round().clamp(0.0, w) as u32;
        let y = (crop[1] * h).round().clamp(0.0, h) as u32;
        let right = (crop[2] * w).round().clamp(0.0, w) as u32;
        let bottom = (crop[3] * h).round().clamp(0.0, h) as u32;
        if right <= x || bottom <= y {
            return None;
        }
        pixels = image::imageops::crop_imm(&pixels, x, y, right - x, bottom - y).to_image();
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
        pixels,
    )])))
}

/// The grid's padding as gpui lays it out: [`grid_pad`], rounded to whole
/// device pixels the way gpui rounds every authored padding before layout.
/// Anything that turns a row into a position adds this, not the raw padding,
/// or it lands up to half a device pixel off the drawn grid.
fn grid_pad_drawn(w: f32, h: f32, k1: f32, k2: f32, scale: f32) -> (f32, f32) {
    let (x, y) = grid_pad(w, h, k1, k2);
    (laid_out_length(x, scale), laid_out_length(y, scale))
}

fn grid_pad(w: f32, h: f32, k1: f32, k2: f32) -> (f32, f32) {
    let over = 0.5 * (0.25 * k1 + 0.0625 * k2) * 1.15;
    (
        (w * (0.02 + over)).max(PAD_MIN),
        (h * (0.02 + over)).max(PAD_MIN),
    )
}

/// The real xterm 16-colour palette. Cells always derive from these *true*
/// colours; the active [`ColorMode`] decides how they're finally painted (see
/// [`shape`]). The theme's own `ansi` array is reserved for chrome, except in a
/// window following Omarchy: see [`program_colour`].
const XTERM: [u32; 16] = [
    0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5, 0x7f7f7f,
    0xff0000, 0x00ff00, 0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
];

/// Fractional part of a hue — keeps it in `[0, 1)`.
fn wrap01(h: f32) -> f32 {
    h - h.floor()
}

/// Signed shortest distance of a hue from 0, in turns: `(-0.5, 0.5]`.
fn signed_turn(h: f32) -> f32 {
    let d = wrap01(h);
    if d > 0.5 {
        d - 1.0
    } else {
        d
    }
}

/// The colour-shape algorithm: map a *real* terminal colour through the pane's
/// active [`ColorMode`].
///
/// - `Default` — untouched, the honest xterm palette.
/// - `Monochrome` — collapse onto the theme's phosphor: adopt the text hue and
///   saturation, keep the source lightness so structure (bold/bright) survives.
/// - `OnTheme` — fold the whole ANSI hue wheel onto a harmonic arc centred on
///   the seed accent. The classic terminal green lands *on* the seed; warm hues
///   fan one way, cool hues the other, so the program's colour *structure* is
///   preserved while the palette becomes one coherent family. Greys stay grey.
fn shape(c: Hsla, th: &Theme) -> Hsla {
    use crate::theme::ColorMode;
    match th.color_mode {
        ColorMode::Default => c,
        ColorMode::Monochrome => Hsla {
            h: th.text.h,
            s: th.text.s,
            l: c.l,
            a: c.a,
        },
        ColorMode::OnTheme => {
            // ±~99° fan around the seed; greens are the anchor so a stock
            // terminal's prompt-green becomes the seed colour itself.
            const ARC: f32 = 0.55;
            const GREEN: f32 = 1.0 / 3.0;
            if c.s < 0.08 {
                // near-grey: keep it neutral, just breathe the seed hue in
                return Hsla {
                    h: th.accent.h,
                    s: c.s,
                    l: c.l,
                    a: c.a,
                };
            }
            let d = signed_turn(c.h - GREEN);
            Hsla {
                h: wrap01(th.accent.h + d * ARC),
                s: (c.s * 0.55 + th.accent.s * 0.55).clamp(0.25, 1.0),
                l: c.l,
                a: c.a,
            }
        }
    }
}

/// The real colour for an ANSI palette index (pre-[`shape`]). `<16` is the
/// xterm base; `16..232` the 6×6×6 cube; `232..` the greyscale ramp.
fn idx_color(i: u8) -> Hsla {
    if (i as usize) < 16 {
        return rgb(XTERM[i as usize]).into();
    }
    if i >= 232 {
        let v = 8 + 10 * (i - 232) as u32;
        return rgb(v << 16 | v << 8 | v).into();
    }
    let i = i - 16;
    let lv = |n: u8| -> u32 {
        if n == 0 {
            0
        } else {
            55 + 40 * n as u32
        }
    };
    let (r, g, b) = (lv(i / 36), lv((i / 6) % 6), lv(i % 6));
    rgb(r << 16 | g << 8 | b).into()
}

/// The colour a program means by palette index `i`, before [`shape`]. In the ANSI
/// colour mode a window following Omarchy answers its first sixteen from the
/// desktop theme, as the desktop's other terminals do. Monochrome and on-theme
/// reshape xterm's table themselves, so they are left on it.
///
/// Bright black is the exception. Omarchy maps it to the theme's `muted`, a shade
/// for chrome that sits 1.1:1 off matte-black's ground once graded, and it is what
/// agents and shells write their secondary text in. It stands 60% of the way from
/// the ground to the text instead, so it reads on any theme, dark or light.
fn program_colour(i: u8, th: &Theme) -> Hsla {
    if i >= 16 || !th.program_ansi || th.color_mode != crate::theme::ColorMode::Default {
        return idx_color(i);
    }
    if i == 8 {
        let l = th.bg.l + (th.text.l - th.bg.l) * 0.6;
        return Hsla { l, ..th.text };
    }
    th.ansi[i as usize]
}

fn ansi_to_hsla(color: AnsiColor, th: &Theme, default: Hsla) -> Hsla {
    match color {
        AnsiColor::Named(named) => match named {
            // Unstyled text is always the theme's text colour (the wheel's `T`
            // target). The ColorMode axis governs *program-emitted* colour only,
            // not default-fg — so `T` reads in every mode (ansi/mono/theme),
            // resolving the old collision where the mode picked this colour. The
            // `code`/syntax overlay layers on top of this (see the loop above).
            // bg + cursor stay structural so the UI never loses contrast.
            NamedColor::Foreground => th.text,
            NamedColor::Background => th.bg,
            NamedColor::Cursor => th.cursor,
            n => {
                let i = n as usize;
                if i < 16 {
                    shape(program_colour(i as u8, th), th)
                } else {
                    default
                }
            }
        },
        AnsiColor::Spec(c) => shape(
            rgb((c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32).into(),
            th,
        ),
        AnsiColor::Indexed(i) => shape(program_colour(i, th), th),
    }
}

/// What a program asking this pane for a colour (`OSC 4 ; n ; ?`, `OSC 10`,
/// `11` or `12 ; ?`) is told: the colour the pane draws it in, graded as the
/// pane grades it, so a program choosing light or dark styling sees the
/// background it will actually be drawn on. `index` is alacritty's: a palette
/// entry below 256, then the default foreground, background and cursor.
/// `None` for an index TD draws nothing in, which is left unanswered.
///
/// A palette entry is answered as ink. It can be drawn as either, and a
/// program asking for one is almost always about to write text in it.
///
/// TD draws from the theme and ignores colours a program sets for itself
/// (`OSC 4`/`10`/`11` with a value), so the answer is the theme's and never
/// the program's own override. Anything else would describe a colour nobody
/// can see.
fn asked_colour(index: usize, th: &Theme) -> Option<Hsla> {
    let g = &th.grade;
    Some(match index {
        i if i < 256 => graded(shape(program_colour(i as u8, th), th), g, Channel::Text),
        i if i == NamedColor::Foreground as usize => graded(th.text, g, Channel::Text),
        i if i == NamedColor::Background as usize => terminal_background(th),
        i if i == NamedColor::Cursor as usize => graded(th.cursor, g, Channel::Text),
        _ => return None,
    })
}

/// A colour as the eight-bit channels a colour reply carries.
fn rgb8(c: Hsla) -> crate::vt::Rgb {
    let c = c.to_rgb();
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    crate::vt::Rgb {
        r: byte(c.r),
        g: byte(c.g),
        b: byte(c.b),
    }
}

/// A short set of words worth popping in the accent (shell verbs + common
/// language keywords). Kept small on purpose — generic highlighting, not a
/// per-language grammar.
fn is_keyword(w: &str) -> bool {
    matches!(
        w,
        "fn" | "let"
            | "mut"
            | "pub"
            | "use"
            | "mod"
            | "impl"
            | "struct"
            | "enum"
            | "trait"
            | "match"
            | "if"
            | "else"
            | "for"
            | "while"
            | "loop"
            | "return"
            | "const"
            | "async"
            | "await"
            | "move"
            | "true"
            | "false"
            | "null"
            | "nil"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
            | "self"
            | "import"
            | "from"
            | "def"
            | "class"
            | "function"
            | "var"
            | "echo"
            | "cd"
            | "ls"
            | "git"
            | "cargo"
            | "sudo"
            | "export"
            | "rm"
            | "cp"
            | "mv"
            | "grep"
            | "cat"
            | "sed"
            | "awk"
            | "make"
    )
}

/// Token classes the generic highlighter recognises. `Word` is the default
/// (rendered in the theme's plain foreground); the rest each get a hue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tok {
    Word,
    Num,
    Str,
    Path,
    Flag,
    Op,
    Punct,
    Comment,
    Keyword,
}

/// Tokenise one line, returning a class per `char` (1:1 with `line.chars()`).
/// Pure and theme-free, so it's unit-testable on its own.
fn classify_line(line: &str) -> Vec<Tok> {
    let ch: Vec<char> = line.chars().collect();
    let n = ch.len();
    let mut out = vec![Tok::Word; n];
    let paint = |out: &mut [Tok], a: usize, b: usize, t: Tok| {
        out[a..b].iter_mut().for_each(|p| *p = t);
    };
    let boundary = |i: usize| i == 0 || ch[i - 1].is_whitespace();

    let mut i = 0;
    while i < n {
        let c = ch[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        // shell-style comment: # to end of line, only at a token boundary
        if c == '#' && boundary(i) {
            paint(&mut out, i, n, Tok::Comment);
            break;
        }
        // quoted string (single/double/back), runs to the matching quote
        if c == '"' || c == '\'' || c == '`' {
            let mut j = i + 1;
            while j < n && ch[j] != c {
                j += 1;
            }
            j = (j + 1).min(n); // include the closing quote if present
            paint(&mut out, i, j, Tok::Str);
            i = j;
            continue;
        }
        // flag: -x or --long, at a token boundary
        if c == '-'
            && boundary(i)
            && i + 1 < n
            && (ch[i + 1].is_ascii_alphabetic() || ch[i + 1] == '-')
        {
            let mut j = i;
            while j < n && !ch[j].is_whitespace() {
                j += 1;
            }
            paint(&mut out, i, j, Tok::Flag);
            i = j;
            continue;
        }
        // number: a digit-led run (handles 1, 1.5, 0xff, 12px, 3:14)
        if c.is_ascii_digit() {
            let mut j = i;
            while j < n
                && (ch[j].is_ascii_alphanumeric() || matches!(ch[j], '.' | ':' | '_' | 'x' | 'X'))
            {
                j += 1;
            }
            paint(&mut out, i, j, Tok::Num);
            i = j;
            continue;
        }
        // standalone operators / brackets
        if "=+|&;<>!*%^~".contains(c) {
            out[i] = Tok::Op;
            i += 1;
            continue;
        }
        if "()[]{},:.".contains(c) {
            out[i] = Tok::Punct;
            i += 1;
            continue;
        }
        // otherwise a word/path run: chars that hang together in a token
        let start = i;
        let mut j = i;
        while j < n && (ch[j].is_alphanumeric() || matches!(ch[j], '_' | '/' | '.' | '-' | '@')) {
            j += 1;
        }
        if j == start {
            i += 1; // unclassified single char — leave as Word, advance
            continue;
        }
        let word: String = ch[start..j].iter().collect();
        if word.contains('/') || word.starts_with('~') {
            paint(&mut out, start, j, Tok::Path);
        } else if is_keyword(word.trim_matches(|c: char| !c.is_alphanumeric())) {
            paint(&mut out, start, j, Tok::Keyword);
        }
        i = j;
    }
    out
}

/// Per-character foreground colours for one line under the `syntax` overlay:
/// classify the raw text, then paint each token class its own hue on the seed
/// arc. Returns one `Hsla` per `char` in `line` (so it maps 1:1 onto the row's
/// cells). The renderer only applies these to cells the program left at default
/// fg — cells with explicit ANSI colour still flow through [`ansi_to_hsla`].
fn syntax_colors(line: &str, th: &Theme) -> Vec<Hsla> {
    use crate::theme::SyntaxScheme;
    let roles: Vec<Role> = match th.syntax_scheme {
        SyntaxScheme::Code => classify_line(line).into_iter().map(tok_to_role).collect(),
        SyntaxScheme::Agentic => classify_agentic(line),
        SyntaxScheme::Logs => classify_logs(line),
        SyntaxScheme::Markdown => classify_markdown(line),
    };
    roles.into_iter().map(|r| role_color(r, th)).collect()
}

/// The shared 6-slot palette every syntax SCHEME maps its grammar into, so all
/// schemes are coloured identically by PROGRAM COLOUR (see [`role_color`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Text,       // body / unclassified
    Primary,    // loudest accent — keyword · callout · error · heading
    Secondary,  // string · link/reference · ok/pass · bold
    Tertiary,   // number · tool-call · warn · code-span
    Quaternary, // path · structure/title · timestamp · italic · url
    Muted,      // operators/punct/flags · list markers · debug · quotes
    Comment,    // comments / faint asides
}

/// Paint `out[a..b]` (char-indexed) with role `r`, clamped to bounds.
fn paint_roles(out: &mut [Role], a: usize, b: usize, r: Role) {
    let b = b.min(out.len());
    if a < b {
        out[a..b].iter_mut().for_each(|p| *p = r);
    }
}

/// `code`-scheme token → palette role.
fn tok_to_role(t: Tok) -> Role {
    match t {
        Tok::Word => Role::Text,
        Tok::Keyword => Role::Primary,
        Tok::Str => Role::Secondary,
        Tok::Num => Role::Tertiary,
        Tok::Path => Role::Quaternary,
        Tok::Flag | Tok::Op | Tok::Punct => Role::Muted,
        Tok::Comment => Role::Comment,
    }
}

/// Colour for one role, derived from the pane's PROGRAM COLOUR mode so the two
/// controls compose: `ansi` = vivid full-spectrum (a distinct hue per role on
/// the seed arc); `mono` = shades of the text phosphor (structure, no colour);
/// `theme` = the main roles in the ACTUAL selected palette, rest derived.
fn role_color(role: Role, th: &Theme) -> Hsla {
    use crate::theme::ColorMode;
    if role == Role::Text {
        return th.text;
    }
    if role == Role::Comment {
        return Hsla { a: 0.7, ..th.faint };
    }
    match th.color_mode {
        ColorMode::Default => {
            let dark = th.bg.l < 0.5;
            let l = if dark { 0.72 } else { 0.40 };
            let hue = |off: f32, a: f32| Hsla {
                h: wrap01(th.accent.h + off),
                s: th.accent.s.clamp(0.45, 0.95),
                l,
                a,
            };
            match role {
                Role::Primary => th.accent,
                Role::Secondary => hue(0.17, 1.0),
                Role::Tertiary => hue(0.09, 1.0),
                Role::Quaternary => hue(-0.09, 1.0),
                Role::Muted => hue(0.28, 0.80),
                _ => th.text,
            }
        }
        ColorMode::Monochrome => {
            let base = th.text;
            let shade = |dl: f32, a: f32| Hsla {
                h: base.h,
                s: base.s,
                l: (base.l + dl).clamp(0.05, 0.97),
                a,
            };
            match role {
                Role::Primary => shade(0.14, 1.0),
                Role::Secondary => shade(0.07, 1.0),
                Role::Tertiary => shade(0.04, 1.0),
                Role::Quaternary => shade(-0.05, 0.95),
                Role::Muted => shade(-0.12, 0.78),
                _ => base,
            }
        }
        ColorMode::OnTheme => {
            let nudge = |from: Hsla, off: f32| Hsla {
                h: wrap01(from.h + off),
                s: from.s,
                l: from.l,
                a: 1.0,
            };
            match role {
                Role::Primary => th.accent,
                Role::Secondary => th.complement,
                Role::Tertiary => th.human,
                Role::Quaternary => nudge(th.accent, 0.05),
                Role::Muted => th.faint,
                _ => th.text,
            }
        }
    }
}

/// First non-whitespace char index, or `n` if the line is blank.
fn lead_idx(ch: &[char]) -> usize {
    ch.iter()
        .position(|c| !c.is_whitespace())
        .unwrap_or(ch.len())
}

/// AGENTIC scheme — agent-watch markers: callouts, tool calls, links/files,
/// structure/titles, list & step markers. Heuristic + line-oriented.
fn classify_agentic(line: &str) -> Vec<Role> {
    let ch: Vec<char> = line.chars().collect();
    let n = ch.len();
    let mut out = vec![Role::Text; n];
    let lead = lead_idx(&ch);
    if lead == n {
        return out;
    }
    // structure: heading run of '#'
    if ch[lead] == '#' {
        paint_roles(&mut out, lead, n, Role::Quaternary);
        return out;
    }
    // structure: a table/separator rule (only box-drawing / dashes / pipes)
    let only_rule = ch
        .iter()
        .all(|c| matches!(c, '|' | '-' | '+' | '=' | '─' | '│' | '┼' | '╶' | ' '));
    if n >= 4 && only_rule && ch.iter().any(|c| !c.is_whitespace()) {
        paint_roles(&mut out, 0, n, Role::Quaternary);
        return out;
    }
    // inline: links / paths (Secondary) · tool-call Name( (Tertiary) · ALL-CAPS (Quaternary)
    let mut i = 0;
    while i < n {
        if ch[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && !ch[i].is_whitespace() {
            i += 1;
        }
        let tok: String = ch[start..i].iter().collect();
        let lower = tok.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("file://")
            || lower.starts_with("www.")
            || (tok.contains('/') && tok.len() > 2 && !tok.ends_with(':'))
        {
            paint_roles(&mut out, start, i, Role::Secondary); // link / file reference
        } else if let Some(p) = tok.chars().position(|c| c == '(') {
            let name = &tok[..tok
                .char_indices()
                .nth(p)
                .map(|(b, _)| b)
                .unwrap_or(tok.len())];
            if name.len() >= 2
                && name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                paint_roles(&mut out, start, start + p, Role::Tertiary); // tool call
            }
        } else if tok.chars().count() >= 2
            && tok
                .chars()
                .all(|c| c.is_ascii_uppercase() || matches!(c, '_' | '-'))
            && tok.chars().any(|c| c.is_ascii_uppercase())
        {
            paint_roles(&mut out, start, i, Role::Quaternary); // ALL-CAPS title-ish
        }
    }
    // sequence markers at the start (paint just the marker): 1. / 1) / - / * / • / phase|step|part|stage N
    if ch[lead].is_ascii_digit() {
        let mut k = lead;
        while k < n && ch[k].is_ascii_digit() {
            k += 1;
        }
        if k < n && (ch[k] == '.' || ch[k] == ')') {
            paint_roles(&mut out, lead, k + 1, Role::Muted);
        }
    } else if matches!(ch[lead], '-' | '*' | '•' | '·')
        && lead + 1 < n
        && ch[lead + 1].is_whitespace()
    {
        paint_roles(&mut out, lead, lead + 1, Role::Muted);
    }
    let rest_lower: String = ch[lead..].iter().collect::<String>().to_ascii_lowercase();
    for kw in ["phase ", "step ", "part ", "stage "] {
        if rest_lower.starts_with(kw) {
            let mut end = lead + kw.chars().count();
            while end < n && (ch[end].is_ascii_digit() || ch[end] == '.') {
                end += 1;
            }
            paint_roles(&mut out, lead, end, Role::Muted);
        }
    }
    // callout label at the start (wins on the label): KnownWord ':'
    let rest: String = ch[lead..].iter().collect();
    if let Some(colon) = rest.chars().position(|c| c == ':') {
        let word: String = rest.chars().take(colon).collect();
        const CALLOUTS: &[&str] = &[
            "recommendation",
            "recap",
            "goal",
            "note",
            "next",
            "why",
            "plan",
            "todo",
            "summary",
            "tip",
            "warning",
            "result",
            "caveat",
            "takeaway",
            "key",
            "fix",
            "action",
            "status",
            "context",
        ];
        let w = word.trim();
        if CALLOUTS.iter().any(|c| w.eq_ignore_ascii_case(c)) {
            paint_roles(&mut out, lead, lead + colon + 1, Role::Primary);
        }
    }
    out
}

/// LOGS scheme — error/warn/ok levels, timestamps, durations, paths, ✓/✗.
fn classify_logs(line: &str) -> Vec<Role> {
    let ch: Vec<char> = line.chars().collect();
    let n = ch.len();
    let mut out = vec![Role::Text; n];
    let mut i = 0;
    while i < n {
        let c = ch[i];
        if !(c.is_alphanumeric() || matches!(c, ':' | '/' | '.' | '-' | '_')) {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && (ch[i].is_alphanumeric() || matches!(ch[i], ':' | '/' | '.' | '-' | '_')) {
            i += 1;
        }
        let tok: String = ch[start..i].iter().collect();
        let role = match tok.to_ascii_uppercase().as_str() {
            "ERROR" | "ERR" | "FAIL" | "FAILED" | "FATAL" | "PANIC" | "CRITICAL" => {
                Some(Role::Primary)
            }
            "WARN" | "WARNING" => Some(Role::Tertiary),
            "OK" | "PASS" | "PASSED" | "DONE" | "SUCCESS" | "READY" | "UP" => Some(Role::Secondary),
            "INFO" | "DEBUG" | "TRACE" | "NOTE" | "DEBUG:" => Some(Role::Muted),
            _ => None,
        };
        if let Some(r) = role {
            paint_roles(&mut out, start, i, r);
        } else if tok.contains(':')
            && tok.chars().any(|c| c.is_ascii_digit())
            && tok
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, ':' | '.' | '-' | 'T' | 'Z'))
        {
            paint_roles(&mut out, start, i, Role::Muted); // timestamp
        } else if tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            paint_roles(&mut out, start, i, Role::Tertiary); // number / duration
        } else if tok.contains('/') && tok.len() > 2 {
            paint_roles(&mut out, start, i, Role::Quaternary); // path
        }
    }
    for (idx, c) in ch.iter().enumerate() {
        match c {
            '✓' | '✔' => out[idx] = Role::Secondary,
            '✗' | '✘' | '×' => out[idx] = Role::Primary,
            _ => {}
        }
    }
    out
}

/// MARKDOWN scheme — headings, bold/italic, code spans, links, quotes, lists.
fn classify_markdown(line: &str) -> Vec<Role> {
    let ch: Vec<char> = line.chars().collect();
    let n = ch.len();
    let mut out = vec![Role::Text; n];
    let lead = lead_idx(&ch);
    if lead < n && ch[lead] == '#' {
        paint_roles(&mut out, 0, n, Role::Primary);
        return out;
    }
    if lead < n && ch[lead] == '>' {
        paint_roles(&mut out, lead, n, Role::Muted);
        return out;
    }
    // list markers
    if lead < n && matches!(ch[lead], '-' | '*' | '+') && lead + 1 < n && ch[lead + 1] == ' ' {
        paint_roles(&mut out, lead, lead + 1, Role::Muted);
    } else if lead < n && ch[lead].is_ascii_digit() {
        let mut k = lead;
        while k < n && ch[k].is_ascii_digit() {
            k += 1;
        }
        if k < n && (ch[k] == '.' || ch[k] == ')') {
            paint_roles(&mut out, lead, k + 1, Role::Muted);
        }
    }
    // inline spans
    let mut i = 0;
    while i < n {
        if ch[i] == '`' {
            let mut j = i + 1;
            while j < n && ch[j] != '`' {
                j += 1;
            }
            let j = (j + 1).min(n);
            paint_roles(&mut out, i, j, Role::Tertiary);
            i = j;
        } else if i + 1 < n && ch[i] == '*' && ch[i + 1] == '*' {
            let mut j = i + 2;
            while j + 1 < n && !(ch[j] == '*' && ch[j + 1] == '*') {
                j += 1;
            }
            let j = (j + 2).min(n);
            paint_roles(&mut out, i, j, Role::Secondary); // **bold**
            i = j;
        } else if matches!(ch[i], '*' | '_') {
            let q = ch[i];
            let mut j = i + 1;
            while j < n && ch[j] != q {
                j += 1;
            }
            if j < n && j > i + 1 {
                paint_roles(&mut out, i, j + 1, Role::Quaternary); // *em*
                i = j + 1;
            } else {
                i += 1;
            }
        } else if ch[i] == '[' {
            let mut j = i + 1;
            while j < n && ch[j] != ']' {
                j += 1;
            }
            if j + 1 < n && ch[j + 1] == '(' {
                let mut k = j + 2;
                while k < n && ch[k] != ')' {
                    k += 1;
                }
                let k = (k + 1).min(n);
                paint_roles(&mut out, i, j + 1, Role::Secondary); // [text]
                paint_roles(&mut out, j + 1, k, Role::Quaternary); // (url)
                i = k;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Which independent level a graded cell takes: foreground text vs background.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Channel {
    Text,
    Bg,
}

fn terminal_background(th: &Theme) -> Hsla {
    th.field_background
        .unwrap_or_else(|| graded(th.bg, &th.grade, Channel::Bg))
}

/// What the pane's field is painted with. Below full opacity it replaces what
/// the window drew underneath, so the desktop shows through it and not the
/// chrome; letters are painted over it afterwards and stay solid. Parker,
/// 2026-11-04: *"active and inactive terminal OPACITY! just like we added for
/// the glowpane docs!"* Nothing stands behind a fullscreen window to see.
fn field_fill(th: &Theme, focused: bool, fullscreen: bool) -> gpui::Background {
    let field = terminal_background(th);
    let opacity = th.grade.opacity_for_focus(focused);
    if opacity < 1.0 && !fullscreen {
        gpui::Background::desktop_cutout(field.alpha(field.a * opacity), 0.)
    } else {
        field.into()
    }
}

/// Apply the monitor-OSD [`Grade`](crate::theme::Grade) to one final cell colour,
/// in HSLA, at paint time — the last step before a cell is committed so the whole
/// composited display is graded uniformly (text and background still take their
/// own levels). Each slider is `0..=1` with 0.5 neutral; a neutral grade is the
/// identity (and is the common case, so it short-circuits).
fn graded(c: Hsla, g: &crate::theme::Grade, ch: Channel) -> Hsla {
    if g.is_neutral() {
        return c;
    }
    // 0.5 → 1.0; the slider spans a 0..2 multiplier around neutral.
    let f = |v: f32| v / 0.5;
    let s = (c.s * f(g.colour)).clamp(0.0, 1.0);
    let mut l = c.l.clamp(0.0, 1.0);
    // gamma: 0.5 → exponent 1.0 (identity); <0.5 lifts mid-tones, >0.5 deepens.
    let gamma = 2f32.powf((0.5 - g.gamma) * 2.0);
    l = l.powf(gamma);
    // contrast pushes lightness away from (or toward) mid-grey…
    l = (l - 0.5) * f(g.contrast) + 0.5;
    // …then master brightness lights the SCREEN. The background field has dark
    // headroom and brightens fully; TEXT is already near the top of the lightness
    // range, where raising L in HSL just washes any hue toward white — so for text
    // brightness only ever DIMS (multiplier capped at 1.0). Turning brightness up
    // thus lights the screen without bleaching the text; brightening the text
    // itself is the per-channel `text` slider's job.
    let bri = f(g.brightness);
    l *= match ch {
        Channel::Text => bri.min(1.0),
        Channel::Bg => bri,
    };
    // …then the per-channel text/background level scales it.
    l *= match ch {
        Channel::Text => f(g.text),
        Channel::Bg => f(g.background),
    };
    Hsla {
        h: c.h,
        s,
        l: l.clamp(0.0, 1.0),
        a: c.a,
    }
}

/// The same monitor grade, applied ONCE to a whole palette instead of per cell.
///
/// # Why a pane has two ways to spend its grade
///
/// The terminal face grades at paint time, per cell, because the colour of a
/// cell is not known until the program has said what it is — a grid is
/// thousands of independently coloured things and [`GradeCoeffs`] exists to
/// make that cheap. The WORKBENCH face is the opposite: it is drawn entirely
/// from this palette's nine colours, every one of them known before a single
/// element is built. Grading the palette once is therefore both cheaper and
/// simpler, and — the part that matters — it needs **no change at any of the
/// call sites**. Seventy elements go on spelling `th.faint` and each one
/// quietly gets the graded `faint`.
///
/// It also means the bench cannot drift: a colour added to the bench next year
/// is graded on the day it is added, because the grading happened upstream of
/// anybody choosing it.
///
/// # The channel each colour takes
///
/// `brightness` deliberately behaves differently for text and for background
/// (see [`graded`]), so every field has to declare which it is. Backgrounds are
/// the two surfaces a pane paints behind things; everything else is ink,
/// including the hairlines and markers derived from `faint` and `accent` —
/// they are marks ON the surface, and grading them as backgrounds would let a
/// brightness lift bleach them.
///
/// # It is spent exactly once
///
/// The returned palette carries a colour-neutral [`Grade`](crate::theme::Grade)
/// so the transform cannot be applied twice. `text_size`, `scale`, `warp` and
/// the crawl dials are left alone: they are not paint grades, nothing here
/// consumed them, and the bench needs `text_size` immediately afterwards.
///
/// An ungraded palette is returned untouched. The predicate is
/// [`Grade::colour_is_neutral`](crate::theme::Grade::colour_is_neutral) rather
/// than `is_neutral`, and that is not a detail: `is_neutral` also asks about
/// `scale` and `text_size`, so a pane with only a TYPE gauge on it would fail
/// it and be sent round the arithmetic — an identity that is not quite the
/// identity, since `(l − 0.5) × 1.0 + 0.5` does not return every `l` exactly.
/// It is also what makes "spent once" true by construction rather than by
/// convention: the returned grade answers `true` here, so a second pass is a
/// clone.
pub(crate) fn graded_palette(th: &Theme) -> Theme {
    if th.grade.colour_is_neutral() {
        return th.clone();
    }
    let g = &th.grade;
    let ink = |c: Hsla| graded(c, g, Channel::Text);
    let field = |c: Hsla| graded(c, g, Channel::Bg);
    let mut out = th.clone();
    out.bg = field(th.bg);
    out.surface = field(th.surface);
    out.text = ink(th.text);
    out.accent = ink(th.accent);
    out.complement = ink(th.complement);
    out.human = ink(th.human);
    out.faint = ink(th.faint);
    out.cursor = ink(th.cursor);
    // Graded even though today's bench draws no ANSI: the mirror is one env var
    // away from being back on, and an ungraded sixteen sitting beside a graded
    // nine is a trap that only shows up as "why is that one line the wrong
    // colour" months later.
    for c in out.ansi.iter_mut() {
        *c = graded(*c, g, Channel::Text);
    }
    let mut spent = out.grade;
    let n = crate::theme::Grade::neutral();
    spent.brightness = n.brightness;
    spent.contrast = n.contrast;
    spent.colour = n.colour;
    spent.text = n.text;
    spent.background = n.background;
    spent.gamma = n.gamma;
    out.grade = spent;
    out
}

/// Frame-constant [`Grade`](crate::theme::Grade) coefficients, precomputed once
/// per pane render so the per-cell paint loop ([`TerminalView::styled_lines`])
/// doesn't redo identical work on every one of the thousands of cells in a
/// frame. The grade is fixed for the whole frame, so the gamma exponent's
/// `powf` and the six `÷0.5` channel scalings are loop-invariant — hoisting them
/// here leaves the per-cell hot path with a single `l.powf(gamma)` (its base
/// genuinely varies per cell) plus a few multiplies.
///
/// [`Self::apply`] is **bit-for-bit identical** to calling [`graded`] per cell
/// with the same grade: the precomputed terms equal their inlined originals
/// (same inputs ⇒ same `powf`/division), and the per-cell operation order is
/// unchanged — so no float result moves by even one ULP. The
/// `grade_coeffs_match_graded` test pins this across a grade × colour × channel
/// sweep; `graded` stays the single source of truth the fast path is checked
/// against.
#[derive(Clone, Copy)]
struct GradeCoeffs {
    /// A neutral grade is the identity; `apply` returns the colour untouched —
    /// the same short-circuit (and the same [`Grade::is_neutral`] predicate)
    /// `graded` takes.
    neutral: bool,
    colour_mul: f32,   // f(g.colour)
    gamma_exp: f32,    // 2^((0.5 − g.gamma) · 2)
    contrast_mul: f32, // f(g.contrast)
    text_bri: f32,     // f(g.brightness).min(1.0) — Text-channel brightness
    bg_bri: f32,       // f(g.brightness)           — Bg-channel brightness
    text_lvl: f32,     // f(g.text)
    bg_lvl: f32,       // f(g.background)
}

impl GradeCoeffs {
    /// Compute the per-frame coefficients from a stored grade. Mirrors the
    /// loop-invariant expressions in [`graded`] exactly.
    fn new(g: &crate::theme::Grade) -> Self {
        // 0.5 → 1.0; the slider spans a 0..2 multiplier around neutral — the
        // same `f` closure `graded` uses.
        let f = |v: f32| v / 0.5;
        let bri = f(g.brightness);
        Self {
            neutral: g.is_neutral(),
            colour_mul: f(g.colour),
            gamma_exp: 2f32.powf((0.5 - g.gamma) * 2.0),
            contrast_mul: f(g.contrast),
            text_bri: bri.min(1.0),
            bg_bri: bri,
            text_lvl: f(g.text),
            bg_lvl: f(g.background),
        }
    }

    /// Per-cell application — the hot path. Step-for-step the same arithmetic as
    /// [`graded`], with the frame-constant terms already resolved.
    #[inline]
    fn apply(&self, c: Hsla, ch: Channel) -> Hsla {
        if self.neutral {
            return c;
        }
        let s = (c.s * self.colour_mul).clamp(0.0, 1.0);
        let mut l = c.l.clamp(0.0, 1.0);
        l = l.powf(self.gamma_exp);
        l = (l - 0.5) * self.contrast_mul + 0.5;
        l *= match ch {
            Channel::Text => self.text_bri,
            Channel::Bg => self.bg_bri,
        };
        l *= match ch {
            Channel::Text => self.text_lvl,
            Channel::Bg => self.bg_lvl,
        };
        Hsla {
            h: c.h,
            s,
            l: l.clamp(0.0, 1.0),
            a: c.a,
        }
    }
}

/// Cached `resolved_theme` result + the inputs it was computed from
/// (effective choice, mode, inherit_theme, the TERMINAL STATE preference, theme
/// generation).
///
/// The preference is a memo input and not a generation bump because it is a
/// process-global atomic ([`agent_tint`]) that no `ThemeChoice` carries — a
/// window that flips it while a pane is quiet would otherwise keep serving the
/// look from before the flip.
type ThemeMemo = Option<(theme::ThemeChoice, PaneMode, bool, bool, u64, Theme)>;

/// Cache key for [`TerminalView::mirror_document`]. Matching keys guarantee a
/// byte-identical document: `generation` moves on every terminal event, the
/// grid dimensions cover resizes, and `style` is exactly what
/// [`TerminalView::resolved_theme`]'s memo keys on — its guarantee is what makes
/// comparing these enough, with no hash over the resolved palette.
#[derive(Clone, PartialEq)]
struct MirrorDocKey {
    generation: u64,
    cols: usize,
    rows: usize,
    style: ReadStyle,
}

/// What decides how a grid row reads in the FOCUS reader's styled runs: the
/// inputs [`TerminalView::resolved_theme`]'s memo keys on, and nothing else. The
/// document's memo and the kept history rows both key on it.
#[derive(Clone, PartialEq)]
struct ReadStyle {
    eff: theme::ThemeChoice,
    mode: PaneMode,
    inherit: bool,
    tint: bool,
    theme_gen: u64,
    field_background: Option<Hsla>,
}

/// What a WINDOW has decided about a pane, as distinct from what the pane's
/// terminal is doing.
///
/// The split matters exactly once, and it matters a lot there: when a hosted
/// window throws away a replica that has stopped agreeing with the session host
/// and builds a new one from a fresh snapshot. The terminal did not change
/// hands, did not restart, and did not lose a byte — only this window's picture
/// of its grid was wrong. So the pane's name, its dressing, the note stuck to
/// its glass and the moment it came into being are all still true of it, and
/// carrying them across is what makes the repair invisible instead of a pane
/// that flashes its power-on animation and comes back in the house colours.
///
/// Nothing captured from the kernel or from the host belongs here. The pid, the
/// mode and the grid are the host's to state, and a repaired pane takes them
/// fresh — that is the point of repairing it.
#[derive(Clone)]
pub struct Presentation {
    born: Instant,
    name: Option<String>,
    logo: Option<String>,
    dir_logo: Option<String>,
    appearance: PaneTheme,
    note: Option<crate::sticky::Sticky>,
    peeled: Option<String>,
    /// The document on the pane's Document face, and whether that face was
    /// the one showing. The view itself travels, so the page is not opened,
    /// decoded or laid out again and keeps its place.
    doc: Option<(DocCarry, bool)>,
    /// The floating square, where it was and what its strip was saying.
    float: Option<FloatCarry>,
    /// Who the document pane was opened beside: a repaired document pane is
    /// still beside the same agent.
    doc_opened_by: Option<u64>,
    /// The Threshing Floor seat and the person's access mark. A pane rebuilt
    /// from a fresh snapshot, or an asleep agent woken into a fresh shell, is
    /// still the pane a person seated and marked: without these it came back
    /// unseated, every line to it gone, and a pane marked off-limits came
    /// back open to agents.
    seat: Option<crate::threshing_floor::SeatId>,
    agent_access: crate::threshing_floor::AgentAccess,
    /// A team started this pane. A woken agent is still one a team started,
    /// and still counts under the window's limit (cross-provider review,
    /// round two: a wake used to clear it, and an unseat then freed room).
    team_member: bool,
}

/// A document view on its way from a pane being replaced to its replacement.
/// The view and the file it shows; its link subscription belonged to the old
/// pane and is made again on the new one.
#[derive(Clone)]
pub(crate) struct DocCarry {
    view: gpui::Entity<crate::docview::DocumentView>,
    target: crate::docopen::DocTarget,
}

/// A floating square on its way across a replica repair.
#[derive(Clone)]
pub(crate) struct FloatCarry {
    view: gpui::Entity<crate::docview::DocumentView>,
    rect: crate::docopen::FloatRect,
    note: Option<crate::docopen::FloatNote>,
    in_glow: bool,
    untouched: bool,
    seated: bool,
    lifted: bool,
    keys_to_agent: bool,
    /// The square a clip covers, carried with it.
    below: Option<Box<FloatCarry>>,
}

/// What a pseudoterminal is told about its size: the grid, and one cell in
/// device pixels. Compared whole, so a window moving to a monitor with another
/// scale factor re-announces the size even when the grid has not changed.
#[derive(Clone, Copy, PartialEq, Debug)]
struct PtySize {
    grid: term::GridSize,
    cell_px: (u16, u16),
}

/// The cell a window-owned pane's shell is spawned with, before the first
/// layout pass measures one: the same numbers a hosted pane is born at
/// (`main.rs`, `born_geom`).
const BORN_CELL_PX: (u16, u16) = (8, 20);

pub struct TerminalView {
    focus_handle: FocusHandle,
    session: term::Session,
    /// The session host's durable name for this pane, when the terminal in it
    /// belongs to a host rather than to this window. `None` is not a missing
    /// value to be filled in later: it says this pane's terminal is this
    /// process's own child, which is a different kind of pane, not an
    /// unidentified one.
    pane_id: Option<u64>,
    /// The divergence guard, on an attached pane only — the thing that can
    /// answer "is what I am drawing still what the host has?".
    guard: Option<crate::gridwire::ReplicaGuard>,
    /// Set when another window took this pane's terminal away.
    ///
    /// The terminal did not end — it is still running, one process over, with
    /// somebody else watching it. This window keeps the last grid it was sent
    /// and stops changing, which is what losing a steal is supposed to look
    /// like, and is emphatically not what a pane whose shell exited looks like.
    superseded: bool,
    /// A team started this pane (`start_team`). Counted under the window's
    /// limit of agent-started agents for as long as the pane lives, seated or
    /// not, and saved with the pane: a person may take it off the Floor, and
    /// then its seat no longer says so, but a restart must keep counting it.
    pub(crate) team_member: bool,
    /// What this pane was built from: the directory and the command that would
    /// put it back. Kept because on an attached pane it is the only copy — the
    /// window is a process away from the terminal, and a reading that comes
    /// back empty is not evidence that the recipe was wrong.
    staged: crate::session::PaneRestore,
    /// See [`Self::stand_in`].
    stands_in: bool,
    /// An agent woken in a terminal of our own that no reading has seen yet.
    /// Until one does, its line is still what the session file must say.
    waking: std::cell::Cell<bool>,
    /// A person's position for this pane, for every agent: open, read-only
    /// (agents may watch and ask, never write or type into its bench) or
    /// off-limits (no agent reads it or writes to it through MCP, except the
    /// one running inside it acting on its own pane — see
    /// `threshing_floor::may_write` — and the control socket's bench verbs never pick
    /// it). Set and cleared ONLY by a person: the terminal's right-click menu,
    /// or a Yes on the rail to an agent's `request_access` — no control-socket
    /// or MCP verb reaches it, because both answer agents, and a lock an agent
    /// can lift is decoration. Persisted per leaf in the state file.
    pub agent_access: crate::threshing_floor::AgentAccess,
    /// The agent's model and effort for the header (`OPUS 5.5 MAX`), handed
    /// down by the window from the transcript vitals it already reads for the
    /// Threshing Floor. `None` until a transcript has named the model.
    pub(crate) model_label: Option<String>,
    /// The cache clock's reading of this pane's conversation, handed down by
    /// the window from the same vitals as [`Self::model_label`]: when its prompt
    /// cache goes cold and how many tokens it holds. `None` until a transcript
    /// has been read; a reading may itself be unmeasured.
    pub(crate) cache: Option<crate::cacheclock::Reading>,
    /// Keep warm, when a person has switched it on for this pane: see
    /// `keepwarm.rs`. Set only by a person's click in this pane's own menu, and
    /// by a restore of what a person set. No socket or MCP verb reaches it.
    pub(crate) keep_warm: Option<crate::keepwarm::KeepWarm>,
    /// Why keep-warm last stopped on its own, for the menu to say until it is
    /// switched on again.
    pub(crate) keep_warm_note: Option<String>,
    /// This pane's seat in the Threshing Floor, once a person seats it. Saved with
    /// the leaf so it outlives the pane's number (see `threshing_floor::SeatId`).
    pub seat: Option<crate::threshing_floor::SeatId>,
    /// The Alt+digit this pane is marked with, 1 to 9, if a person held one
    /// down on it ([`crate::navkeys`]). One pane per digit per window: the
    /// window clears it from every other pane when it sets it. Saved with the
    /// leaf, like the seat, so a mark outlives a restart.
    pub mark: Option<u8>,
    /// Scroll mode (Alt+[): plain keys move the view instead of reaching the
    /// program, until `q` or Escape. See [`crate::navkeys::ScrollMotion`].
    pub(crate) scroll_mode: bool,
    /// Whether this pane is in the tab being shown, written by the workspace
    /// on every draw (`Workspace::render`). An atomic so the workspace can set
    /// it while only reading the pane, and so it is never a frame stale.
    shown: Arc<std::sync::atomic::AtomicBool>,
    hidden_generation: u64,
    #[cfg(test)]
    output_events: usize,
    housekeeping_wake: RefCell<futures::channel::mpsc::Sender<()>>,
    #[cfg(test)]
    housekeeping_ticks: usize,
    #[cfg(test)]
    foreground_polls: usize,
    /// Something changed while the pane was not shown, not yet drawn. See
    /// [`Self::repaint`].
    offscreen_dirty: bool,
    /// When a hidden pane last asked for a frame.
    offscreen_flushed: Instant,
    /// The last live-screen copy and the content generation and size it was
    /// read at. See [`Self::live_rows`].
    live_rows_memo: std::cell::RefCell<Option<LiveRowsMemo>>,
    /// The last status-line parse and the live-screen copy it was parsed from.
    /// See [`Self::agent_status`].
    status_memo: std::cell::RefCell<Option<StatusMemo>>,
    skills_memo: crate::skills::Memo,
    skills_identity: Option<(String, u64)>,
    #[cfg(test)]
    status_parses: std::cell::Cell<usize>,
    styled_memo: std::cell::RefCell<Option<styling::Memo>>,
    grid_paint: gpui::Entity<grid_paint::GridPaint>,
    /// When this pane last asked for a frame, and whether one is already
    /// scheduled for the end of the gap. See [`Self::repaint`].
    last_frame_ask: Instant,
    frame_pending: bool,
    /// The ask this pane's agent has made through `request_access`, waiting
    /// on the rail for a person's Yes or No. One at a time: a second ask
    /// replaces the first, so one agent cannot fill the rail. Never saved — an
    /// ask lives as long as the window that drew it, and dies with its pane.
    pub access_ask: Option<crate::access::Ask>,
    /// The OSC-driven shell title (apps overwrite it via the title sequence).
    pub title: String,
    /// A user-set name (right-click the header to rename). Wins over `title`
    /// and survives OSC title updates; persisted per leaf in the state file.
    pub name: Option<String>,
    /// Filesystem path to an EXPLICIT per-pane header logo image (MCP
    /// `set_pane_config`, or one saved by an older session). Shown to the left
    /// of the program label; click the logo (or the `＋ logo`
    /// placeholder when unset) to pick one. Persisted per leaf in the state file.
    pub logo: Option<String>,
    /// The mark this pane wears beside its mode label for the app-id it was
    /// launched under — `LOCAL MODEL` for a pane Omarchy's Local AI opened
    /// (`launch_mark` in main.rs). Display state from the launch, never saved.
    pub launch_mark: Option<&'static str>,
    /// The logo INHERITED from the pane's cwd via the per-directory map
    /// (`dirlogo`), resolved by the workspace's sweep — display state, never
    /// persisted (the map itself is the durable record). Shadowed by `logo`.
    pub dir_logo: Option<String>,
    /// The TOOL this agent is holding right now, read off its own transcript by
    /// the workspace's sweep. Display state, never persisted, and `None` the
    /// moment the agent stops working — which is the whole design: a busy pane
    /// wears what it is doing, a resting one goes back to wearing where it is.
    /// Outranks `dir_logo`, never outranks the explicit `logo`.
    pub tool_face: Option<crate::toolprop::Face>,
    /// Active inline-rename buffer; `Some` steals the keyboard from the PTY.
    renaming: Option<String>,
    pub exited: bool,
    grid: term::GridSize,
    cell_w: f32,
    cell_h: f32,
    /// The window's scale factor, as `sync_size` last saw it. The hit-test has
    /// no window to ask, and it has to snap the grid's padding the way gpui
    /// does for the rows to land where they are drawn.
    scale: f32,
    scroll_accum: f32,
    selecting: bool,
    /// What a program that asked for the mouse has been told of it.
    program_mouse: mouse::ProgramMouse,
    /// Drag-select auto-scroll: signed lines/tick (>0 = up into history), 0 idle.
    autoscroll: f32,
    /// True while the auto-scroll ticker loop is spinning (kept to exactly one).
    autoscroll_running: bool,
    /// Latest cursor position during a selection drag — the ticker re-extends
    /// the selection at this point as the viewport scrolls under it.
    last_mouse: gpui::Point<Pixels>,
    pending_input: Option<Instant>,
    latency_log: bool,
    /// Written by the measuring canvas during prepaint; read by sync_size.
    content_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    spawned: Instant,
    /// This pane's own CRT rhythm — desynced from every other pane.
    pub fx: crt::Fx,
    /// Barrel coefficients for the optional renderer patch. Public upstream
    /// GPUI builds keep this at zero so mouse hit testing stays linear.
    warp_k: (f32, f32),
    /// When this pane came into being — drives the one-shot CRT ignition, and
    /// nothing else. Set at construction rather than on first render so a pane
    /// created behind an inactive tab has already "fired" by the time you look
    /// at it, instead of ambushing you with a flash when you switch over.
    born: Instant,
    /// Painted-row → grid-viewport-row transform recorded each frame so hit-test
    /// (`cell_at` / `link_under`) and wheel scrolling can invert the same visual
    /// transform the render applied. `paint_offset` is the `bottom_anchor_rows`
    /// shift; `paint_inverted` is true in anchor-to-top inverted mode (the rows
    /// were bottom-anchored THEN reversed, so the prompt sits on top). Default
    /// `(0, false)` ⇒ no-op, byte-identical to the un-anchored path.
    paint_offset: usize,
    paint_inverted: bool,
    /// In wrap-aware inverted mode, `paint_to_grid[p]` = the grid viewport row
    /// drawn at painted row `p` (logical-line reverse permutes rows non-uniformly,
    /// so a formula won't do). `None` ⇒ use the `paint_offset`/`paint_inverted`
    /// formula (default + crawl).
    paint_to_grid: Option<Vec<usize>>,
    pub mode: PaneMode,
    /// Per-pane appearance: retained theme/grade overrides plus two independent
    /// follow-outer switches. A pristine pane inherits both groups (+ mode tint).
    pub appearance: PaneTheme,
    /// Debounced PTY resize: (what the PTY is to be told, when it stabilized).
    /// The time is the executor's, the clock the housekeeping timer runs on, so
    /// a test that moves that clock moves this wait with it.
    pending_pty: Option<(PtySize, Instant)>,
    /// The cell, in device pixels, the PTY was last told — beside `grid`, the
    /// grid it was last told. Together they are the kernel's winsize, and a
    /// window-owned pane answers `CSI 14 t` from them.
    cell_px: (u16, u16),
    /// Scroll-settle debounce: (display_offset, when last seen). Prevents spurious
    /// agent-done notifications when ▲/▼ message navigation scrolls away from the prompt.
    last_scroll_offset: Option<(i32, Instant)>,
    /// A prompt seek (▲/▼ in an alt-screen agent pane) is walking the AGENT's
    /// own scrollback right now. Guards against a second press stacking another
    /// walk on top of the first and doubling every synthetic wheel step.
    seeking: bool,
    /// Keys the person has pressed in this pane, counted by `on_key`. A prompt
    /// seek reads it to stop the moment somebody types (issue #322).
    keys_pressed: u64,
    /// Per-pane memo for `resolved_theme`, keyed on (effective choice, mode,
    /// inherit_theme, theme generation). resolve() deep-clones, recolours and
    /// grade-transforms the palette, and render() calls it every frame; this
    /// reuses the last result until one of those inputs actually changes.
    theme_cache: RefCell<ThemeMemo>,
    /// Memoised full-scrollback document for the FOCUS reader — see
    /// [`Self::mirror_document`] for the key's correctness argument. The `u64`
    /// is the document REVISION: bumped on every rebuild, never reused, so
    /// downstream caches (the reader's layout) can key on it safely where an
    /// `Arc` pointer would be unsound (a freed allocation's address can recur).
    mirror_doc: RefCell<Option<(MirrorDocKey, u64, Arc<Document>)>>,
    /// The history rows the FOCUS reader has read, kept while it reads this pane
    /// so a streaming pane costs the rows that arrived rather than the whole
    /// history (see `readrows`). Dropped when the reader closes.
    read_history: RefCell<Option<crate::readrows::ReadHistory<ReadStyle>>>,
    /// Right-click context menu (Copy / Paste / Open link) anchor, window-space.
    ctx_menu: Option<gpui::Point<Pixels>>,
    /// The context menu was opened from the header's cache chip, so it shows
    /// only the keep-warm block, with the cache's detail.
    ctx_menu_warm: bool,
    /// An agent in this pane finished and nobody has looked yet: the ping has
    /// played, the tab wears its 🔔 badge and the header reads "● done" until
    /// the focus-in edge acknowledges it ([`Self::ack_bell`]).
    bell: bool,
    /// When a person last typed or pasted into this pane, in ms since the
    /// epoch: a prompt another agent sent waits while a person may have a line
    /// half-typed here (`prompt::QUIET_MS`). A `Cell`, because the paste path
    /// borrows the pane shared.
    person_key_ms: std::cell::Cell<Option<u64>>,
    /// Which file each `[Image #n]` in the agent's prompt was pasted from,
    /// so the ctrl+c that clears the prompt copies the screenshots back too.
    draft_images: RefCell<draft_images::DraftImages>,
    /// When this pane's own scan last saw a turn begin, in ms since the epoch:
    /// a prompt's worker took it if a turn began after Enter, even one that
    /// began and ended between two of the prompt clock's looks.
    turn_began_ms: Option<u64>,
    /// The agent is stopped WAITING ON A HUMAN — a picker or permission prompt
    /// is on screen (see [`wants_human`]). Live state maintained by the 120ms
    /// scan, never latched: true exactly while the prompt is up. Drives the
    /// tab ❓ pulse and the "needs you" notification flavour.
    needs_input: bool,
    /// The screen the person last answered to, as a [`rows_fingerprint`].
    ///
    /// `None` means they have not engaged with a prompt on this pane, which is
    /// not the same as having engaged with a blank one — so the suppression is
    /// keyed on `Some(fingerprint)` and a fresh pane suppresses nothing. See
    /// [`wants_human_unless_answered`] for why this is a screen and not a clock.
    answered_on: Option<u64>,
    /// When this pane's rail lane was last seen to CHANGE, and what it was.
    ///
    /// The outer `None` on `last_rail_badge` means no observation has been taken
    /// yet; `attention_since` stays `None` until a lane is seen to *change*,
    /// because "we have not watched it change" is a different claim from "it
    /// changed just now" and the rail draws the first as a dash. Maintained by
    /// the same 120ms scan that already edge-detects every input the badge
    /// reads, so nothing new is polled to keep it.
    attention_since: Option<Instant>,
    last_rail_badge: Option<Option<crate::AgentBadge>>,
    /// The parsed agent state, refreshed on the 120ms scan.
    ///
    /// Cached for the same reason [`Self::agent_working`] is: the rail asks
    /// every pane for its lane on every frame, and [`Self::agent_status`] locks
    /// the grid and rebuilds every visible row as a `String`. Twenty panes
    /// paying that at frame rate is a cost nobody asked for, on a machine where
    /// TD's processor load is already a live question.
    rail_state: crate::hud::AgentState,
    /// How the latched finish classified at ring time: `true` = the agent hit
    /// a wall (an error banner was on screen — see [`looks_blocked`]) → the ❌
    /// badge; `false` = a clean finish → ✅. Meaningless while `bell` is off;
    /// cleared with it.
    bell_blocked: bool,
    /// The wall the latched finish hit, quoted from the screen at ring time.
    ///
    /// `None` on a clean finish, and that absence is the honest one: nothing
    /// matched, so there is nothing to quote. Captured at the ring rather than
    /// read back when the rail paints, because by then the error may have
    /// scrolled away while the latch — quite correctly — still holds.
    bell_line: Option<String>,
    /// The prompt line behind [`Self::needs_input`], quoted from the same rows
    /// and the same scan that set the flag. `None` whenever the flag is down.
    needs_input_line: Option<String>,
    /// What the agent in this pane says its last turn produced.
    ///
    /// **Declared through the `declare_deliverable` MCP verb and nowhere else.**
    /// Never parsed out of the screen: the links an agent prints mix what it
    /// just made with everything it happened to reference, and a rail that
    /// guessed between them would offer a confident click on the wrong file.
    /// An agent that declares nothing has a row with no deliverable, which is a
    /// fact rather than a blank.
    ///
    /// Not persisted. It belongs to a turn, and a turn does not survive the
    /// process that ran it — a restored pane offering yesterday's report as
    /// what it just produced is precisely the stale claim this surface exists
    /// to avoid.
    deliverable: Option<crate::attention::Deliverable>,
    /// Everything this pane's agent handed over in this conversation, which the
    /// header chip names and the history page lists. Rebuilt from the
    /// conversation's record when the pane is bound to one, so it outlives a
    /// window restart where `deliverable` deliberately does not. See
    /// [`crate::handover`].
    handovers: crate::handover::Ledger,
    /// The links this pane's agent listed in a table of a reply — its
    /// `## Links` — read off the screen for the flyout's `+` page to find.
    /// Kept apart from `handovers` on purpose: a link a reply referenced is not
    /// one it made, so none of these names the needs-me link, the header
    /// chip, the rail or the record. Held for the pane's life and never filed.
    /// See [`crate::handover::table_links`].
    linked: crate::handover::Ledger,
    /// The live player child for this pane's ping (hard-killed on stop/drop).
    bell_player: crate::bell::BellPlayer,
    /// Responsive header: when the pane narrows, controls tuck into a ⋯ overflow
    /// menu. `Some(pos)` = that menu is open, anchored at the ⋯ click. None = shut.
    hdr_overflow: Option<gpui::Point<Pixels>>,
    /// The Alt-held chip for the line under the pointer, or None when Alt is
    /// up or an Alt+click there would do nothing. It says which of the two it
    /// would do: open the document under the pointer, or copy a command line.
    /// Recomputed only while Alt is down, so ordinary mousing costs nothing.
    copy_hint: Option<CopyHint>,
    /// The bench's Alt chip: the flat rectangle of the document link a held
    /// bare Alt would open, as [`TerminalView::bench_alt_hint`] resolved it
    /// on the last move. The grid's `copy_hint`, on the bench's face.
    wb_alt_hint: Option<(f32, f32, f32, f32)>,
    /// When the last Alt+click copy landed — drives the brief "copied"
    /// confirmation in the chip. No timer: the next pointer move repaints it.
    copy_flash: Option<Instant>,
    /// What the pane is saying about the last click, while it says it.
    said: Option<Said>,
    /// Alt+O's question before an artifact leaves the window.
    ask_outside: Option<AskOutside>,
    /// The document floating over the terminal face, if one is open.
    float: Option<FloatingDoc>,
    /// Where the floating square's strip, buttons and body were laid out,
    /// flat, recorded as they paint. Cleared at the top of every render.
    float_zones: std::rc::Rc<std::cell::RefCell<Vec<crate::docopen::FloatZone>>>,
    /// The last link asked whether it is a document, and the answer. The Alt
    /// chip asks on every Alt-held move, and the answer reads the file's first
    /// bytes, so the same link under a still pointer is read once a second at
    /// most.
    doc_memo: std::cell::RefCell<
        Option<(
            String,
            std::time::Instant,
            Option<crate::docopen::DocTarget>,
        )>,
    >,
    /// The transcript of the agent in this pane, once the window has bound it.
    /// Read only to complete a link the agent cut short ([`crate::cutlink`]).
    wb_transcript: Option<std::path::PathBuf>,
    /// The last cut link completed, and what it came to: the pointer asks on
    /// every move with Alt held, and the answer is a file read away.
    cut_memo: std::cell::RefCell<Option<(CutKey, Option<String>)>>,
    /// The document this pane was opened to show, on its Document face. See
    /// [`DocFace`].
    doc: Option<DocFace>,
    /// The host id of the pane this one was split off to show a document
    /// beside, when this window made the split. `None` for every other pane,
    /// and for a document pane restored from a saved layout, which does not
    /// remember: "not recorded" rather than "nobody".
    doc_opened_by: Option<u64>,
    /// Who ↪ in the notes bar sends to, for the floating square's document
    /// and the Document face's: "agent", a pane's name, or `None` for no
    /// button. Set by the workspace, which can see the tab; handed to the
    /// views every frame, as the theme is.
    notes_beside: (Option<String>, Option<String>),
    /// Where the Document face's view was laid out, flat, in window pixels:
    /// `(x, y, w, h)`, recorded as it paints. `None` until it has painted.
    doc_rect: std::rc::Rc<std::cell::Cell<Option<FlatRect>>>,
    /// The document on the Document face is held: a press went to the view,
    /// and so do the moves until the button comes up.
    doc_holding: bool,
    /// Last-known OS focus, for edge-detected focus reporting (CSI I / CSI O).
    was_focused: bool,
    /// Rest and sleep: this pane's memory group, its freezer gate, the clocks
    /// that say how long it has been untouched and quiet, and whether it is
    /// awake, resting or asleep. See `agentrest`.
    pub(crate) rest: crate::agentrest::PaneRest,
    /// Last observed agent working state; absent until the first settled scan.
    agent_thinking: Option<bool>,
    /// Throttle for the (cheap) grid scan that detects the agent spinner.
    last_screen_output: Option<Instant>,
    last_think_scan: Instant,
    /// True while this pane is the one mirrored in the FOCUS modal — a plain Esc
    /// then closes the modal instead of reaching the PTY. Set by the workspace.
    being_read: bool,
    /// The document view this pane has lent to the FOCUS reader, by entity:
    /// the reader draws it, and this pane draws "being read" where it would
    /// have. Named by entity rather than by seat, so a document replaced while
    /// it is read is never taken for the one that was lent. `None` while
    /// nothing is lent. See [`TerminalView::reader_document`].
    lent: Option<gpui::EntityId>,
    /// The clip playing over the page lent to the reader, lent with it, so
    /// the reader draws it on top of the page and this pane does not.
    lent_clip: Option<gpui::EntityId>,
    /// What is lent is a document a person opened to read
    /// ([`TerminalView::open_to_read`]), so the frame closes when it goes.
    lent_to_read: bool,
    /// The sticky note pinned to this pane's glass, if any. See [`crate::sticky`]
    /// — in particular why Esc does NOT take it down.
    note: Option<crate::sticky::Sticky>,
    /// The text of the note last peeled off, so `alt+s` re-opens the composer
    /// holding it (selected). This is what makes intercepting `alt+backspace`
    /// defensible: the chord already means word-erase in a shell, so a note up
    /// changes what it does, and the cost of being wrong has to be one keystroke.
    peeled: Option<String>,
    /// Which part of the note the pointer is over. Drives the peel corner's
    /// curl, which is the only thing that teaches the mouse gesture.
    note_hover: Option<crate::sticky::Hit>,
    /// Keyboard-driven selection state: `(anchor, active end)` in absolute grid
    /// points. `shift+←/→` (char) and `shift+ctrl+←/→` (word) move the active end
    /// while the anchor stays put — combinative, never resetting. `None` until a
    /// shift-arrow starts one (seeding from the cursor or an existing mouse
    /// selection); cleared whenever a normal key or a fresh mouse-down resets the
    /// selection.
    kbd_sel: Option<(TermPoint, TermPoint)>,
    /// The pictures programs have drawn in this pane, as gpui textures, keyed by
    /// image and crop. Built the first frame a picture is on screen, dropped the
    /// frame it leaves, and all dropped when the pane's tab is hidden: pictures
    /// in Terminal Delight are attentional, not kept.
    pictures: std::collections::HashMap<(crate::vt::PictureKey, [u32; 4]), Arc<gpui::RenderImage>>,
    /// When the current agent "thinking" spell began — used to ring the bell on
    /// the thinking→done edge (agents don't reliably emit a terminal BEL).
    think_since: Option<Instant>,
    /// When the agent transitioned to not-thinking; used to debounce false positives
    /// from transient state changes (e.g., error messages clearing). Only ring the bell
    /// if not-thinking persists for at least 300ms.
    not_thinking_since: Option<Instant>,
    /// Agent-wall HUD token accounting (agent panes only). `tokens_banked` sums
    /// the peak token count of every *completed* turn this session;
    /// `turn_peak_tokens` is the running peak of the turn in flight;
    /// `tok_was_working` edge-detects turn end to bank the peak, AND (a second
    /// consumer, added later) gates `should_open_a_new_turn`'s spinner
    /// fallback on the idle→working edge rather than the working level. Fed
    /// by [`TerminalView::accrue_tokens`]; the first two are read by the
    /// agent-wall HUD. All three are reset in `set_mode`'s `departed` branch —
    /// a pane can outlive the agent that set them, and each has its own
    /// concrete failure mode if left stale for the next one.
    tokens_banked: u64,
    turn_peak_tokens: u64,
    tok_was_working: bool,
    /// This pane's WORKBENCH — its second face, and everything the agent in it
    /// has presented as a work object rather than as typing.
    ///
    /// Per pane and never shared: a surface belongs to the conversation that
    /// made it, and one store across the wall would put one agent's diagram on
    /// another agent's bench. See [`crate::workbench`] for why it lives inside
    /// the pane rather than in the window's chrome.
    pub bench: crate::workbench::Bench,
    /// A comment being typed against the selected surface. `None` is not the
    /// same as empty: a composer that is open and holding nothing is a person
    /// who has started answering, and closing it under them loses that.
    wb_compose: Option<crate::workbench::Line>,
    /// The draft Escape closed, emptied, with its words in its undo.
    wb_put_away: Option<crate::workbench::Line>,
    /// A NOTE being typed for the comments board.
    ///
    /// Deliberately a second field rather than a mode on `wb_compose`, because
    /// the two are opposite things wearing the same shape. `wb_compose` is a
    /// MIRROR: its bytes have already gone down the pseudoterminal and the local
    /// copy exists only so the caret can be drawn. This is a BUFFER: nothing
    /// leaves it until the person presses return, and then it goes to a file and
    /// never to the agent.
    ///
    /// A flag on one field would have made every keystroke path ask which mode
    /// it was in, and the cost of getting that branch wrong is not a glitch —
    /// it is a private note typed into somebody's agent. Two fields make the
    /// wrong path fail to compile instead.
    wb_note: Option<crate::workbench::Line>,
    /// Where layout actually put the composer, in the three forms different
    /// readers need. See [`crate::benchdraw::Slots`].
    ///
    /// Two approximations died in the first of them: a scaled cell width and a
    /// measured advance for `M`. Both answered a question about a FONT when the
    /// question was about this string in this box on this line, and a wrapped
    /// line has no single answer to it at all.
    wb_slots: crate::benchdraw::Slots,
    /// How many sweeps in a row this pane has looked like it is no longer
    /// waiting on a person.
    ///
    /// A counter rather than a flag, because the screen is a sensor and one
    /// sample of it is not a state change — see
    /// [`crate::workbench::SETTLE_SWEEPS`].
    wb_quiet: u8,
    /// Which agent state the bar is showing and when it began, so the bar can
    /// carry one honest counter instead of the rail carrying one per row.
    wb_state_since: Option<(crate::workbench::AgentState, u64)>,
    /// Whether this pane is in the active tab, as the workspace last told it.
    /// The bench types into the pseudoterminal only while this is true; a
    /// write that arrives otherwise waits in `wb_queued` until the pane is
    /// seen. A click on the bench sets it, because a click is on a pane that
    /// is on screen by definition.
    wb_on_screen: bool,
    /// Bytes the bench would have typed while the pane was off screen, in
    /// order, each already journalled. Drained the moment the pane is seen.
    wb_queued: Vec<Vec<u8>>,
    /// When the bench last typed into the pseudoterminal, so the bar can say
    /// "Reading your answer" until the agent's own state moves, and the live
    /// question is not re-presented as waiting inside that window.
    wb_delivered_ms: Option<u64>,
    /// When the bench last stopped a turn on purpose — the one fact behind
    /// [`crate::workbench::AgentState::Paused`].
    ///
    /// **`None` is "nobody stopped anything", which is not the same as "the
    /// turn is running".** Every other rung of the state ladder is a sensor
    /// reading and this one is not readable at all: a harness back at its
    /// prompt after an interrupt is pixel-for-pixel a harness that finished,
    /// and the only thing in the world that knows the difference is the
    /// process that sent the interrupt. So it is held here, stamped, and
    /// cleared by the three things that end it — a resume, any other message
    /// from the bench, and a turn starting again by any route
    /// ([`TerminalView::bench_pause_settle`]).
    wb_paused_ms: Option<u64>,
    /// Until when the bench draws that it just typed — a border pulse, so a
    /// write into a pane is something a person sees happen.
    wb_flash_until_ms: Option<u64>,
    /// Every click target on the bench this frame, in flat layout pixels and
    /// paint order. Cleared at the top of each bench render, filled by the
    /// elements as they paint, read by the root mouse handler. See
    /// [`crate::benchdraw::zone`].
    wb_zones: std::rc::Rc<std::cell::RefCell<Vec<crate::workbench::Zone>>>,
    /// Every run of text on the bench this frame, as BUILT — before anything
    /// has been laid out. Filled by [`crate::benchdraw::sel`] while
    /// [`crate::benchdraw::collecting`] is armed, in build order, which is
    /// reading order.
    wb_drawn: std::rc::Rc<std::cell::RefCell<Vec<crate::benchdraw::Drawn>>>,
    /// The same runs once the frame has PAINTED: flat rectangles beside the
    /// text layouts that turn a point into a character. Two vectors rather
    /// than one because `workbench::Atom` may not hold a gpui type; built in
    /// one pass at the same indices so they cannot drift.
    #[allow(clippy::type_complexity)]
    wb_atoms: std::rc::Rc<std::cell::RefCell<(Vec<crate::workbench::Atom>, Vec<gpui::TextLayout>)>>,
    /// The measured rectangles that decide which runs a reader may drag over.
    /// Parker's "not the menus" line, drawn on the surface rather than kept in
    /// a list by hand.
    #[allow(clippy::type_complexity)]
    wb_regions:
        std::rc::Rc<std::cell::RefCell<Vec<(crate::workbench::Rect, crate::workbench::Region)>>>,
    /// The live text selection, and the text its anchor was made against.
    ///
    /// The text is kept because the atom list is rebuilt every frame and its
    /// indices are positions in a tree that can change under a live drag — see
    /// `workbench::Sel::still_valid`, which turns a selection that no longer
    /// describes what the reader dragged over into no selection at all.
    wb_sel: Option<(crate::workbench::Sel, String)>,
    /// A press on something that might turn out to be a drag.
    ///
    /// The card body and the rail rows are the two places worth dragging over
    /// AND already click targets, so their press cannot act until the button
    /// comes back up — anything else would make every drag also open a card.
    /// Buttons, tabs and dials are absent from this and still act on push.
    wb_press: Option<(gpui::Point<gpui::Pixels>, crate::workbench::Hit)>,
    /// Where the bench's outermost box is in the window, as of the last frame
    /// that painted one.
    ///
    /// The only thing that turns a window-space rectangle — a dial's, read back
    /// out of [`Self::wb_zones`] — into the coordinates an absolutely-positioned
    /// child of that box is placed in. NOT cleared per frame, unlike the zones:
    /// the tree is BUILT before it is painted, so a frame can only ever be
    /// placed with what the previous one measured, and clearing it would mean
    /// every frame drew with nothing. See [`crate::benchdraw::probe`].
    wb_bench_rect: std::rc::Rc<std::cell::RefCell<Option<crate::workbench::Rect>>>,
    /// What the pointer looks like over the bench, decided from the un-bent
    /// position on every mouse move and painted by the bench's pointer hook.
    wb_pointer: crate::workbench::Pointer,
    /// What the pointer is over, so a pressable thing can say so.
    ///
    /// The shape of the cursor was already derived from this and then the hit
    /// itself thrown away — which is why the bench could turn the pointer into
    /// a hand over a chip and still leave the chip looking exactly as dead as
    /// the label beside it.
    wb_hover: Option<crate::workbench::Hit>,
    wb_key_focus: Option<crate::workbench::Hit>,
    wb_draft_verb: Option<(crate::surface::SurfaceId, crate::surface::Action)>,
    /// Whether a dragged file is over the composer right now, so the box can
    /// say it will take it. Set from the same un-bent hover that decides the
    /// pointer, and cleared when the drag leaves the window — which arrives
    /// as a `FileDropEvent`, not as a mouse move, and so is listened for in
    /// [`TerminalView::pointer_hook`].
    wb_drop: bool,
    /// Whether the bench is showing the agent's own scrollback this frame —
    /// `shows.mirror`, kept for the wheel handler that runs between frames.
    wb_mirror: bool,
    /// The live question currently on this pane's bench, if one is up.
    ///
    /// Held so it can be RETIRED the moment the pane stops waiting — the
    /// transcript's own copy of the same question then arrives carrying the
    /// answer, and without this the bench would show both.
    wb_live_q: Option<crate::surface::SurfaceId>,
    /// Where the card in the body has been scrolled to.
    ///
    /// The body was `overflow_hidden` with no handle at all, so a card taller
    /// than its pane was clipped and no gesture on the surface could reach the
    /// rest of it — `wheel_target` resolved a turn over the body to `Nothing`.
    wb_card_scroll: gpui::ScrollHandle,
    wb_rail_scroll: gpui::ScrollHandle,
    /// Which surface the scroll offset above belongs to.
    ///
    /// A card is a different document from the one before it, so the offset
    /// does not carry across: opening a short reply after scrolling a long one
    /// would otherwise land in the middle of it, or past its end. Compared at
    /// render and reset when it differs.
    wb_card_at: Option<crate::surface::SurfaceId>,
    /// Which of the strip's dials has its list open, if either.
    wb_dial: Option<crate::workbench::Dial>,
    wb_dial_options: Vec<crate::model_catalog::DialChoice>,
    wb_dial_scroll: gpui::ScrollHandle,
    /// A dial press that has typed its command and is waiting on the harness.
    ///
    /// See [`crate::workbench::DialSent`]. While this is `Some`, the bench
    /// holds every write instead of sending it: the person's line editor is
    /// under a modal picker that belongs to the harness, and a keystroke sent
    /// into that picker chooses something.
    wb_dial_sent: Option<crate::workbench::DialSent>,
    /// The last turn this window WATCHED the person send, in this pane.
    ///
    /// The overview draws the person's own words above the reply to them, and
    /// it used to read them off the scrollback at every paint. That read
    /// answers nothing the moment the message scrolls past the history, which
    /// on a long turn is most of the time — and the block then said so, which
    /// is honest and useless. Latched at one hertz instead, so the sentence is
    /// kept by whoever saw it rather than re-derived by whoever needs it.
    ///
    /// EMPTY is still a real state: a pane adopted mid-conversation was never
    /// watched, and inventing a message for it would be worse than the line
    /// that admits nothing was seen.
    wb_asked: Vec<String>,
    /// The model this pane's agent was TOLD to use — by the launcher, or by a
    /// press on the strip's dial since.
    ///
    /// **`None` is a reading, not a default.** Nothing can ask a running
    /// process what model it is on, so a pane whose agent somebody started by
    /// hand in the terminal genuinely has no answer here, and storing a
    /// plausible one would invent a fact about what is being billed.
    wb_model: Option<String>,
    /// The model id this pane's agent last ANSWERED on, as its transcript
    /// records it — `claude-opus-5-5`. Pushed by the window's 2s tool sweep,
    /// which already reads the transcript's tail for the header's tool glyph.
    /// Not the vitals sweep: that one only runs while the wall is open.
    ///
    /// The one source that knows a version. [`Self::wb_model`] is what the
    /// agent was told, which is an alias; this is what it resolved to.
    wb_running_model: Option<String>,
    /// The effort level this pane's agent was told to use. `None` for the same
    /// reason as [`Self::wb_model`], and never the harness's default: a level
    /// nobody chose and a level someone chose are different facts.
    wb_effort: Option<String>,
    /// Has an agent ever run in this pane?
    ///
    /// The third state a pane has always had and the code has never stored.
    /// *An agent was here and is gone* is not *nobody ever ran one here*, and
    /// both were `Shell`: the strip, the composer and every affordance on the
    /// bench vanished the instant an agent quit, leaving the surfaces it made
    /// with no chrome around them and no way to start another without closing
    /// the pane.
    ///
    /// Set on the agent→pane arrival edge and never cleared, because it is a
    /// fact about the pane's history rather than about its present.
    wb_had_agent: bool,
    /// Whether the Claude agent in this pane was briefed by the launcher,
    /// read once from its environment when it arrives
    /// ([`crate::launcher::BRIEFED_ENV`]). `None` is *could not tell*, and
    /// the bench offers nothing on a guess: only `Some(false)` — an agent the
    /// person started by typing — is offered the typed-agent hook.
    wb_briefed: Option<bool>,
    /// What came of the person's answer to that offer on this pane, kept so
    /// the card can say so after the offer itself stops being due: `Ok(yes)`
    /// for the answer carried out, `Err` for a yes that failed.
    wb_typed_said: Option<Result<bool, String>>,
    /// This pane's agent channel: the rounds a hook has carried, what has been
    /// pressed on them, and whether the harness has spoken through it at all.
    /// See [`crate::channel`].
    wb_channel: crate::channel::State,
    /// The overview's caption came through the channel, in the harness's own
    /// words. While true the screen latch stops overwriting it.
    wb_asked_by_hook: bool,
    /// What opened the NEWEST turn, when it was not the person — a background
    /// task finishing, a peer session talking. `None` is the ordinary state
    /// and means the newest turn was theirs.
    ///
    /// Held beside [`Self::wb_asked`] rather than inside it because the two
    /// answer different questions and only one of them is about their voice.
    /// Cleared by the next real prompt, which is the only thing that can
    /// supersede it: every turn a person types fires the same hook, so a pane
    /// cannot get stuck saying it was woken once they speak again.
    wb_woken: Option<crate::channel::Woken>,
    /// What this bench has sent, oldest first, for the up key to recall.
    wb_sent: Vec<String>,
    /// Which sent message the composer is showing, if the person is walking
    /// back through them. `None` is the ordinary state: a fresh draft.
    wb_recall: Option<usize>,
    /// The last liveness marker this pane wrote: whether its bench was open,
    /// and when. `None` until the first one goes.
    wb_beacon: Option<(bool, u64)>,
    /// Which conversation this pane's bench belongs to, once the window has
    /// bound it. `None` means nobody has established it — a shell pane, an
    /// agent whose binding is not certain, or a sweep that has not run yet —
    /// and **nothing is filed while it is `None`**. A guess here would write
    /// one conversation's surfaces into another's record, which is the defect
    /// this whole key exists to prevent.
    wb_conv: Option<crate::benchstore::ConvKey>,
    /// How strongly the pane was bound when [`Self::wb_conv`] was set, kept so
    /// every line filed can say what it was attributed on.
    wb_conv_bond: crate::vitals::Bond,
    /// Lines made before the window could say which conversation this pane is
    /// in, oldest first. Drained into the record the moment it can. See
    /// `bench_write`.
    wb_unfiled: Vec<crate::benchstore::Rec>,
    /// The open record for [`Self::wb_conv`]: where the next turn starts, and
    /// the name of every line already in the file, so a journal replayed after
    /// a restart is recognised instead of written again.
    ///
    /// `None` means no conversation has been established, and nothing is
    /// written — see `bench_write`, which holds instead.
    wb_writer: Option<crate::benchstore::Writer>,
}

/// Click on the header's theme icon — the workspace opens the breakout menu.
/// Carries the window-space click position so the tray opens at the icon that
/// was clicked (each sub-tab's icon lives in its own header), not a fixed spot.
pub struct OpenThemeMenu {
    pub at: gpui::Point<gpui::Pixels>,
}
impl gpui::EventEmitter<OpenThemeMenu> for TerminalView {}

/// Click on the header's display icon — the workspace opens the monitor-OSD
/// tray for this pane. Like [`OpenThemeMenu`], carries the window-space click
/// position so the tray anchors at the icon that was clicked.
pub struct OpenDisplayMenu {
    pub at: gpui::Point<gpui::Pixels>,
}
impl gpui::EventEmitter<OpenDisplayMenu> for TerminalView {}

/// The user grabbed this sub-tab's header to drag it. The workspace takes over
/// from here (window-level move/up) and decides where it lands. Carries the
/// window-space press position so the drag has an anchor.
pub struct DragPaneStart {
    pub at: gpui::Point<gpui::Pixels>,
}
impl gpui::EventEmitter<DragPaneStart> for TerminalView {}

/// The × on this sub-tab's header was clicked — close just this pane.
pub struct ClosePane;
impl gpui::EventEmitter<ClosePane> for TerminalView {}

/// Ctrl+Shift+W in this pane — the workspace closes the whole active tab, always via
/// the serious confirmation dialog (never a silent close).
pub struct RequestCloseTab;
impl gpui::EventEmitter<RequestCloseTab> for TerminalView {}

/// This sub-tab's name just changed (rename committed) — the workspace
/// persists the layout so the custom name survives a restart.
pub struct PaneRenamed;
impl gpui::EventEmitter<PaneRenamed> for TerminalView {}

/// A sticky note was posted or peeled off — the workspace persists the layout so
/// the note is still there tomorrow morning (same contract as [`PaneRenamed`]).
/// Emitted only on COMMIT, never per keystroke: a note being typed rewrites the
/// state file once, when you press Enter.
pub struct StickyChanged;
impl gpui::EventEmitter<StickyChanged> for TerminalView {}

/// A person marked this pane off-limits to agents, or lifted the mark — the
/// workspace persists the layout so the mark is still there after a restart
/// (same contract as [`StickyChanged`]).
pub struct OffLimitsChanged;
impl gpui::EventEmitter<OffLimitsChanged> for TerminalView {}

/// Alt+A, the pane header's ⌁ AGENT button, and the empty workbench's launch
/// offer all open the same workspace launcher, scoped to this pane's directory.
/// The workspace decides whether a known shell prompt can receive the command
/// or the launch needs a new tab; the entry point never writes to the PTY.
pub struct OpenAgentLauncher;
/// A person switched keep warm on or off, or changed its length: the window
/// saves it with the rest store and arms its clock.
pub struct KeepWarmChanged;

/// How the header's cache chip is coloured: from the theme's own palette, so a
/// cold cache reads as a state (blue), never as a fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheTone {
    Warm,
    Kept,
    Cold,
    Unmeasured,
}
impl gpui::EventEmitter<OpenAgentLauncher> for TerminalView {}
impl gpui::EventEmitter<KeepWarmChanged> for TerminalView {}

/// A key or a click on an asleep pane: bring its agent back.
pub struct WakeAsleep;
impl gpui::EventEmitter<WakeAsleep> for TerminalView {}

/// Click on this pane's header logo (or the `＋ logo` placeholder when none is
/// set) — ask the workspace to open the image-file picker scoped to this pane.
pub struct OpenLogoPicker;
impl gpui::EventEmitter<OpenLogoPicker> for TerminalView {}

/// F1 was pressed in this pane — ask the workspace to open the help modal.
pub struct OpenHelp;
impl gpui::EventEmitter<OpenHelp> for TerminalView {}

/// Ctrl+Shift+A in this pane — ask the workspace to open the agent-watch (MCP)
/// panel. It spans every pane, so the workspace owns it; the pane just signals.
pub struct OpenAgentPanel;
impl gpui::EventEmitter<OpenAgentPanel> for TerminalView {}

/// Ctrl+Shift+U — the Σ usage face: what each AI subscription has left.
pub struct OpenUsagePanel;
impl gpui::EventEmitter<OpenUsagePanel> for TerminalView {}

/// Ctrl+Shift+B — show or hide the left bar (the session's project tree).
pub struct ToggleLeftBar;
impl gpui::EventEmitter<ToggleLeftBar> for TerminalView {}

/// Ctrl+Shift+N — open or close the attention rail's queue.
pub struct ToggleRail;
impl gpui::EventEmitter<ToggleRail> for TerminalView {}

/// Ctrl+Shift+I — turn the left spine between PROJECTS and INBOX.
pub struct ToggleInbox;
impl gpui::EventEmitter<ToggleInbox> for TerminalView {}

/// Ctrl+Shift+E — open the composer: start an agent from a sentence.
pub struct OpenComposer;
impl gpui::EventEmitter<OpenComposer> for TerminalView {}

/// Ctrl+, — open or close Settings (`settings_view.rs`).
pub struct ToggleSettings;
impl gpui::EventEmitter<ToggleSettings> for TerminalView {}

/// Ctrl+Shift+R — open or close the right-bar flyout (`flyout_view.rs`).
pub struct ToggleFlyout;
impl gpui::EventEmitter<ToggleFlyout> for TerminalView {}

/// Alt+click on a code file or a GitHub pull request link: show it in the
/// right-bar flyout, beside this pane's conversation, at the line a
/// `path:line` named. The workspace owns the flyout, so the pane asks.
pub struct OpenSide {
    pub target: crate::flyout::Target,
    pub line: Option<u32>,
}
impl gpui::EventEmitter<OpenSide> for TerminalView {}

/// Ctrl+Shift+Z — bring back the most recently closed thing.
///
/// Z because the feature is an undo on a close. Not ctrl+shift+T, which this
/// terminal already spends on a new tab and so does every other one; not plain
/// ctrl+Z, which belongs to whatever is running in the pane — a terminal that
/// claims an unshifted control chord takes it away from every program in every
/// pane, with no way for them to ask for it back.
pub struct ReopenClosed;
impl gpui::EventEmitter<ReopenClosed> for TerminalView {}

/// Ctrl+F (`global = false`) / Ctrl+Shift+F (`global = true`) was pressed in this
/// pane — ask the workspace to open the find panel. In-pane find searches just
/// this pane (and the panel centres over it); global find searches every pane.
pub struct OpenFind {
    pub global: bool,
}
impl gpui::EventEmitter<OpenFind> for TerminalView {}

/// A paint-overlay tile was clicked on this pane — the recolour is already
/// applied to `appearance`; the workspace just persists the layout so the new
/// coat survives a restart (same contract as [`PaneRenamed`]).
pub struct PaintApplied;
impl gpui::EventEmitter<PaintApplied> for TerminalView {}

/// What [`TerminalView::paint_key`] decided about a keystroke offered to the
/// raised PAINT overlay. Named rather than a bool pair because the three
/// outcomes are genuinely different promises, and getting them confused is
/// exactly how a modal starts typing into the agent behind it.
enum PaintKey {
    /// The overlay acted (or deliberately swallowed a printable miss). Halt
    /// propagation — nothing below may see this key.
    Took,
    /// Declined ON PURPOSE: return without halting, so the Workspace still gets
    /// it. Bare arrows walk the wall, and only the Workspace knows the geometry.
    Bubble,
    /// Not a paint key at all — fall through to the rest of `on_key`.
    ///
    /// Unreachable through [`TerminalView::on_key`]: `keylayer` only routes here
    /// for the keys this overlay claims, and its claim is written to match.
    Pass,
}

/// Whether the pane consumed a keystroke, and therefore whether the event may
/// keep travelling to the Workspace.
///
/// **INVARIANT: a key this pane DECLINES must bubble.** Every workspace chord —
/// alt+arrows (pane nav), alt+v/h and ctrl+alt+d (split), ctrl+alt+r (rename the
/// highlighted tree row), ctrl+pgup/pgdn
/// (tabs) — reaches the Workspace only by bubbling out of a focused pane, so
/// swallowing the fall-through kills all of them at once with no compile error
/// and nothing else failing.
///
/// Consuming a key is different from swallowing one, and the difference used to
/// be a rule about where `cx.stop_propagation()` was allowed to appear, enforced
/// by a source scan counting characters after each call. It is a value now:
/// [`TerminalView::on_key`] stops in exactly one place, on `Consumed`, and every
/// handler says which it did in its return type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Handled {
    /// The pane acted on it. Nothing above may see this key.
    Consumed,
    /// The pane did not, or acted on it in a way the Workspace should still see.
    /// The event keeps travelling.
    Declined,
}

/// The inclusive grid line range a [`RowBudget`] selects: the newest `lines`
/// rows, clamped to what history actually holds.
///
/// `oldest` is `grid.topmost_line()` — zero when nothing has scrolled off yet, and
/// increasingly negative as history accumulates. `newest` is the last row of the
/// visible screen. Pure so the arithmetic is testable: the reader's whole vertical
/// fill rests on this being right, and an off-by-one here shows up as one missing
/// or one duplicated line at the top of the document, which is invisible until you
/// go looking for it.
fn budget_range(oldest: i32, newest: i32, lines: usize) -> (i32, i32) {
    // i64 internally: `RowBudget::all()` passes usize::MAX, which `as i32` would
    // wrap NEGATIVE — want = -1, first = newest + 2, an inverted range, and the
    // reader would render an empty document precisely when asked for everything.
    let want = (lines.max(1)).min(i64::MAX as usize) as i64;
    let first = (newest as i64 - want + 1).max(oldest as i64);
    (first as i32, newest)
}

/// A pane as a [`DocumentSource`]: the terminal grid, scrollback included, run
/// through the hard-wrap recovery.
///
/// This is the seam the FOCUS reader talks to. It replaced "mirror the pane's
/// rendered rows and try to undo the rendering", which could only ever show one
/// screenful — so shrinking the reader's text just zoomed out instead of revealing
/// more. Here the budget decides how far back to read, so a smaller glyph genuinely
/// gets more content.
///
/// A source is a *bound* thing — a pane plus the theme its cells are coloured
/// through — which is why this is a struct rather than an impl on the pane itself.
/// It keeps `doc.rs` free of any dependency on theming.
pub struct PaneSource<'a> {
    pub pane: &'a TerminalView,
    pub theme: &'a Theme,
    style: &'a ReadStyle,
}

impl DocumentSource for PaneSource<'_> {
    fn document(&self, budget: RowBudget) -> Document {
        self.pane.document_with(budget, self.theme, self.style)
    }
}

impl TerminalView {
    /// Build a [`Document`] from this pane's grid: its history, kept between
    /// reads (see `readrows`), then its live screen — the newest `budget.lines`
    /// rows of them, clamped to what the terminal holds.
    ///
    /// A shell's rows join exactly where the terminal soft-wrapped them. An
    /// agent's screen still goes through the width guess, because its TUI broke
    /// its own lines and left no flag to join on. Blank rows under the last line
    /// are dropped, so a short screen does not push its content off the top of a
    /// reader that follows the bottom.
    fn document_with(&self, budget: RowBudget, th: &Theme, style: &ReadStyle) -> Document {
        let mut kept = self.read_history.borrow_mut();
        let screen = {
            let term = self.session.term.lock();
            crate::readrows::ReadHistory::refresh(&mut kept, &term, style, |cells| {
                grid_row(cells, th)
            });
            crate::readrows::screen_rows(&term, |cells| grid_row(cells, th))
        };
        let history = kept.as_ref().map(|h| h.rows());
        let held = history.map_or(0, |h| h.len()) as i32;
        // Line 0 is the top of the screen; history runs negative from there.
        let (first, last) = budget_range(-held, screen.len() as i32 - 1, budget.lines);
        let (skip, take) = ((first + held) as usize, (last - first + 1).max(0) as usize);
        let rows = history
            .into_iter()
            .flatten()
            .chain(screen.iter())
            .skip(skip)
            .take(take);
        let mut doc = if self.mode.is_agent() {
            Document::from_grid_rows(rows, self.grid.cols)
        } else {
            Document::from_wrapped_rows(rows)
        };
        while doc.lines.last().is_some_and(|l| l.text.trim().is_empty()) {
            doc.lines.pop();
        }
        doc
    }
}

/// One grid row as the FOCUS reader reads it: the characters, their foreground
/// colours, and the terminal's own soft-wrap flag.
///
/// Colour comes from the cells, so history keeps the ANSI colours the program
/// emitted; TD's own overlays (the syntax pass, human-input tinting, selection,
/// cursor) are viewport-only and deliberately not reproduced — they are
/// decoration on the live screen, not properties of the text. A wide
/// character's spacer cells are skipped, including the one it leaves at the end
/// of a row it did not fit on, or the join would put a blank inside the line.
fn grid_row(cells: &[crate::vt::Cell], th: &Theme) -> GridRow {
    let mut text = String::with_capacity(cells.len());
    let mut runs: Vec<TextRun> = Vec::new();
    let mut wrapped = false;
    for cell in cells {
        wrapped |= cell.flags.contains(Flags::WRAPLINE);
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        let color = ansi_to_hsla(cell.fg, th, th.text);
        let before = text.len();
        if cell.flags.contains(Flags::HIDDEN) {
            text.push_str(blank_for(cell));
        } else {
            push_cell(&mut text, cell);
        }
        let len = text.len() - before;
        // coalesce identical adjacent styles so a row is a handful of runs
        match runs.last_mut() {
            Some(prev) if prev.color == color => prev.len += len,
            _ => runs.push(TextRun {
                len,
                font: reader_grid_font(th, FontWeight::default()),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }),
        }
    }
    GridRow {
        line: DocLine::new(text, runs),
        wrapped,
    }
}

/// The most rows the FOCUS reader's foot shows: a pasted wall of input still
/// leaves the conversation room.
const INPUT_ROWS_MAX: usize = 12;

/// How often the screen is read for the tag a pasted picture becomes, while
/// one is awaited (see `TerminalView::paste_image_paths`).
const DRAFT_IMAGE_LOOK: Duration = Duration::from_millis(50);

/// Where an agent's input box is on a screen: from the status line just above
/// its top border to the last row with anything on it. `None` when the screen
/// draws no box.
///
/// A border is a row whose every mark is box drawing — Claude Code's two long
/// rules, or a rounded box's top and bottom — at least ten of them, so a short
/// rule inside a reply is not taken for one. The box is the lowest border and the
/// one above it. Within two rows above the top border, the status line is kept —
/// where Claude Code says what it is doing, behind its spinner
/// ("✻ Writing… (4m 12s · esc to interrupt)") — and nothing else is: with the
/// agent at rest those rows are the end of its reply, which the transcript
/// already shows.
fn input_box(rows: &[GridRow]) -> Option<std::ops::Range<usize>> {
    let border = |r: &GridRow| is_box_border(&r.line.text);
    let blank = |r: &GridRow| r.line.text.trim().is_empty();
    let status = |r: &GridRow| {
        let t = r.line.text.trim_start();
        t.starts_with(['·', '✢', '✳', '✶', '✻', '✽']) || t.contains("esc to interrupt")
    };
    let Some(bottom) = rows.iter().rposition(border) else {
        // Current Codex has an unboxed composer. This is its live placeholder
        // captured from the reporting pane: "› Ask Codex to do anything".
        let start = rows
            .iter()
            .rposition(|r| r.line.text.trim_start().starts_with("› "))?;
        let end = rows.iter().rposition(|r| !blank(r)).map(|i| i + 1)?;
        if end - start > INPUT_ROWS_MAX {
            return None;
        }
        return Some(start..end);
    };
    let top = rows[..bottom].iter().rposition(border).unwrap_or(bottom);
    let start = (top.saturating_sub(2)..top)
        .find(|&k| status(&rows[k]))
        .unwrap_or(top);
    let end = rows
        .iter()
        .rposition(|r| !blank(r))
        .map_or(bottom + 1, |e| e + 1);
    let end = end.max(bottom + 1).min(start + INPUT_ROWS_MAX);
    Some(start..end)
}

/// A row an agent draws its input box with: every mark box drawing — Claude
/// Code's two long rules, or a rounded box's top and bottom — and at least ten
/// of them, so a short rule inside a reply is not taken for one.
fn is_box_border(text: &str) -> bool {
    let mut n = 0;
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        if !matches!(c, '─' | '━' | '╭' | '╮' | '╰' | '╯' | '├' | '┤') {
            return false;
        }
        n += 1;
    }
    n >= 10
}

/// What the person has typed into an agent's prompt, read off the screen, for
/// the ctrl+c that clears it to put on the clipboard first.
///
/// Parker, 2026-11-02: ctrl+c clears the prompt in Claude Code and Codex, which
/// is useful, *"but fatfingering is a REAL AND AWEFUL PAIN POINT"* — a long
/// prompt gone on one stray chord. So in a TD pane that chord is a cut.
///
/// `rows` are the screen's rows with every DIM cell already blanked, because
/// both agents draw their empty-prompt placeholder dim and their typed text
/// plain — captured off the real programs the same day: Codex writes
/// `› ESC[2mAsk Codex to do anything`, Claude Code `❯ ESC[2mTry "fix
/// typecheck errors"`. Without that, ctrl+c on an empty prompt would put the
/// placeholder over whatever the person had on the clipboard.
///
/// The prompt is the caret row (`❯`, `›` or `> `) whose block holds the cursor
/// — both agents park the cursor in their prompt, and that is what tells it
/// apart from the same caret echoing an earlier turn in the scrollback above.
/// The block runs down to the box's closing rule (Claude Code, which draws
/// one), or else to the first blank row below the cursor (Codex, which leaves a
/// blank before its footer); a row not indented under the caret ends it, which
/// is how the agent's own words below an echoed turn stop the block short of
/// the cursor. Continuation rows lose the caret's indent, and rows
/// the agent broke only for width are joined back, as a selection copy does.
fn agent_draft(rows: &[String], cursor: usize, cols: usize) -> Option<String> {
    let inner = |r: &str| -> String {
        let t = r.trim_end().trim_end_matches('│').trim_end();
        t.strip_prefix('│').unwrap_or(t).to_string()
    };
    let caret_at = |r: &str| -> Option<usize> {
        let r = inner(r);
        let lead = r.chars().take_while(|c| c.is_whitespace()).count();
        let mut rest = r.chars().skip(lead);
        let caret = rest.next()?;
        if !matches!(caret, '❯' | '›' | '>') {
            return None;
        }
        match rest.next() {
            None => Some(lead + 1),
            Some(' ' | '\u{a0}') if !(caret == '>' && rest.next() == Some('>')) => Some(lead + 2),
            _ => None,
        }
    };
    let first = (0..=cursor.min(rows.len().checked_sub(1)?))
        .rev()
        .find(|&k| caret_at(&rows[k]).is_some())?;
    let indent = caret_at(&rows[first])?;
    let boxed = first > 0 && is_box_border(&rows[first - 1]);
    let mut end = first + 1;
    while end < rows.len() && !is_box_border(&rows[end]) {
        let row = inner(&rows[end]);
        let blank = row.trim().is_empty();
        let under = row.chars().take_while(|c| c.is_whitespace()).count() >= indent;
        if !blank && !under || !boxed && blank && end > cursor {
            break;
        }
        end += 1;
    }
    if cursor >= end {
        return None;
    }
    let mut lines: Vec<String> = rows[first..end]
        .iter()
        .map(|r| {
            let r = inner(r);
            let pad = r
                .chars()
                .take(indent)
                .take_while(|c| c.is_whitespace())
                .count();
            r.chars()
                .skip(pad)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();
    lines[0] = inner(&rows[first])
        .chars()
        .skip(indent)
        .collect::<String>()
        .trim_end()
        .to_string();
    // `❯ 1. Yes` is a menu's cursor, not a prompt: a picker on screen has no
    // draft to save, and its option is not worth the person's clipboard.
    let digits = lines[0].chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && lines[0][digits..].starts_with(". ") {
        return None;
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return None;
    }
    Some(reflow_wrapped_copy(
        &lines.join("\n"),
        cols.saturating_sub(indent),
    ))
}

/// One matched line inside a pane's grid: its absolute grid line index, the line
/// as it reads, the fuzzy score, which letters of it matched (for the snippet's
/// highlight) and the first and last column they cover (for the selection a jump
/// makes). A double-width letter fills two columns, so the last two differ.
pub struct GridHit {
    pub line: i32,
    pub text: String,
    pub score: i64,
    pub positions: Vec<usize>,
    pub columns: (usize, usize),
}

/// Write what a cell reads as onto `text`: its letter with the marks drawn over
/// it, a space for a blank, and nothing for the second cell of a wide letter.
fn push_cell(text: &mut String, cell: &crate::vt::Cell) {
    if cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
    {
        return;
    }
    text.push(if cell.c == '\0' { ' ' } else { cell.c });
    text.extend(cell.zerowidth().unwrap_or(&[]));
}

/// Read a row as text into `text`, and into `starts` the column each of its
/// letters begins at. A mark begins where its letter does.
fn read_row<'a>(
    cells: impl Iterator<Item = &'a crate::vt::Cell>,
    text: &mut String,
    starts: &mut Vec<usize>,
) {
    text.clear();
    starts.clear();
    for (column, cell) in cells.enumerate() {
        let before = text.len();
        push_cell(text, cell);
        starts.extend(text[before..].chars().map(|_| column));
    }
}

/// Whether two letters are the same one, capital or not.
fn same_letter(a: char, b: char) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b || a.to_lowercase().eq(b.to_lowercase())
    }
}

/// Where `needle` first stands in `hay` letter for letter, capitals aside, in
/// the shape [`fuzzy_match`] answers in. The score is unused.
fn exact_match(hay: &str, needle: &str) -> Option<(i64, Vec<usize>)> {
    let needle: Vec<char> = needle.chars().collect();
    if needle.is_empty() {
        return None;
    }
    let hay: Vec<char> = hay.chars().collect();
    let at = hay
        .windows(needle.len())
        .position(|w| w.iter().zip(&needle).all(|(a, b)| same_letter(*a, *b)))?;
    Some((0, (at..at + needle.len()).collect()))
}

/// A lightweight fzf-style fuzzy subsequence match, capitals aside. Returns `None`
/// unless every needle char appears in order; otherwise `(score, positions)` —
/// higher score is better (contiguous runs + word-start hits weigh more) and
/// `positions` are the char indices in `hay` that matched, for highlighting. An
/// empty needle never matches.
pub(crate) fn fuzzy_match(hay: &str, needle: &str) -> Option<(i64, Vec<usize>)> {
    if needle.is_empty() {
        return None;
    }
    let needle: Vec<char> = needle.chars().collect();
    let mut positions = Vec::with_capacity(needle.len());
    let mut ni = 0usize;
    let mut score: i64 = 0;
    let mut prev_match: Option<usize> = None;
    let mut prev_char: Option<char> = None;
    for (hi, hc) in hay.chars().enumerate() {
        if ni >= needle.len() {
            break;
        }
        if same_letter(hc, needle[ni]) {
            score += 8;
            // contiguity bonus: adjacent to the previously matched char
            if prev_match == Some(hi.wrapping_sub(1)) {
                score += 14;
            }
            // word-start bonus: first char, or preceded by a non-alphanumeric
            if prev_char.map(|c| !c.is_alphanumeric()).unwrap_or(true) {
                score += 10;
            }
            positions.push(hi);
            prev_match = Some(hi);
            ni += 1;
        }
        prev_char = Some(hc);
    }
    if ni == needle.len() {
        // tighter (shorter) haystacks edge out sprawling ones at equal matches
        score -= (hay.chars().count() as i64) / 16;
        Some((score, positions))
    } else {
        None
    }
}

/// Header glyphs retired in favour of hotkeys, so a narrow pane spends its
/// width on the terminal instead of on controls. The pane header now keeps only
/// 🎨 (theme) and 📊 (display).
///
/// Ctrl+↑/↓ walks your own messages in an agent pane, and Alt+R opens the
/// FOCUS reader. Flip either back to `true` to restore its glyph and its ⋯ entry.
const SHOW_HUMAN_NAV_GLYPH: bool = false;
const SHOW_FOCUS_GLYPH: bool = false;

/// The 👓 (reading-glasses) icon on this sub-tab's header was clicked — the
/// workspace opens a FOCUS modal: an 80%-of-window mirror of this pane's live
/// screen, with the rest of the window dimmed back. No anchor: the modal is
/// always centred in the window.
pub struct OpenFocusRead;
impl gpui::EventEmitter<OpenFocusRead> for TerminalView {}

/// A person opened a readable document; the workspace chooses its saved mode.
/// Explicit Alt+R still uses OpenFocusRead regardless of that preference.
pub struct OpenDocumentRead;
impl gpui::EventEmitter<OpenDocumentRead> for TerminalView {}

/// Esc was pressed while this pane is the one being focus-read — close the
/// modal. Routed through the pane (not the workspace) because the mirrored pane
/// keeps keyboard focus so you can keep typing into it while you read.
pub struct CloseFocusRead;
impl gpui::EventEmitter<CloseFocusRead> for TerminalView {}

/// An agent in this pane just finished a real turn (the bell edge, both the
/// thinking-scan and a BEL from the app itself). The workspace turns it into a
/// system notification when the pane isn't the one being watched — the pane
/// can't decide that alone, and the tab/window naming lives up there too.
pub struct AgentDone;
impl gpui::EventEmitter<AgentDone> for TerminalView {}

/// A person pressed Enter in a pane whose terminal is being shown in another
/// window: bring it back to this one. The workspace does it, because taking a
/// pane again is the host's business and the host is the workspace's.
pub struct TakeBack;
impl gpui::EventEmitter<TakeBack> for TerminalView {}

/// A person chose the Orchestrator row on this pane's own menu: promote the
/// pane (`true`) or take the promotion back. The workspace does it, because
/// who is promoted is the window's record, kept by seat (`team_view`).
pub struct PromoteOrchestrator(pub bool);
impl gpui::EventEmitter<PromoteOrchestrator> for TerminalView {}

/// A cached attention state flipped (either direction): "agent is working"
/// (the 🤖 pulse) or "agent needs a human" (the ❓ pulse). The workspace
/// listens so the mother bar repaints on the actual edge — the pulse
/// animations drive their own repaints only while already on screen, so
/// something must repaint the tab bar to START one.
pub struct AgentWorkingChanged;
impl gpui::EventEmitter<AgentWorkingChanged> for TerminalView {}

/// Where a paging key asks the FOCUS reader's view to go. `Top`/`Bottom` are the
/// ends of the whole document (ctrl+Home / ctrl+End); the pages overlap slightly
/// so context carries across a press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadNav {
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// A paging key pressed while this pane is mirrored in the FOCUS modal — the
/// workspace moves the READER's view. Routed through the pane for the same
/// reason as [`CloseFocusRead`]: the mirrored pane keeps keyboard focus.
pub struct FocusReadNav(pub ReadNav);
impl gpui::EventEmitter<FocusReadNav> for TerminalView {}

/// A read-only snapshot the workspace paints into the FOCUS modal. It's just the
/// same styled rows [`styled_lines`] already builds for the live pane, plus the
/// metrics needed to scale them up to fill the modal — so the mirror costs one
/// extra (cheap) grid scan of a single pane, never a second terminal or PTY.
pub struct MirrorSnapshot {
    /// The reader's document: logical lines with scrollback, width-breaks healed.
    /// This is what the FOCUS reader lays out. `lines` below is the raw mirrored
    /// viewport, still needed by the crawl path (which never wraps or joins).
    pub doc: Arc<Document>,
    /// Revision of `doc` — bumps on every rebuild, for downstream layout caches.
    pub doc_rev: u64,
    pub lines: Vec<(String, Vec<TextRun>)>,
    pub bg: Hsla,
    pub text: Hsla,
    pub accent: Hsla,
    pub font_family: String,
    /// The live base glyph size (font_size × the pane's effective scale).
    pub base_size: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub cols: usize,
    pub rows: usize,
    pub title: String,
    /// Crawl mode is on for this pane — the FOCUS modal inherits the look: the
    /// rows are already in the crawl font (baked into `lines`' runs) and the
    /// modal centres each row, matching the live pane.
    pub crawl: bool,
    /// This pane's resolved barrel-warp shader coefficients (`k1`, `k2`) and
    /// screen-glare strength. The FOCUS reader uses them when "Inherit theme" is
    /// on, registering the panel as a warp tube so it bends + glares like the
    /// pane it mirrors (identity `0`/`0`/`0` for a flat pane → no change).
    pub k1: f32,
    pub k2: f32,
    pub glare: f32,
    /// An agent runs in the pane — Claude, Codex — so the screen it draws
    /// stands in for a conversation the reader could not read.
    pub agent: bool,
    /// The agent's conversation is one the reader can read from its
    /// transcript ([`PaneMode::reads_transcript`]).
    pub talk: bool,
    /// A program has the alternate screen (vim, htop), which keeps no history:
    /// the reader says so on its chip.
    pub alt_screen: bool,
}

/// Which size dial a ctrl+wheel at `pos` is turning, given where this pane's
/// CONTENT area was last painted and which face it is showing.
///
/// A pane is two regions and the gesture means a different thing in each. The
/// header is chrome and answers to [`theme::GradeKey::Scale`], the same dial
/// the outer cabinet uses and the reason a pane's header can be sized on its
/// own. Below it is content, and which content depends on the face: the
/// terminal grid takes [`theme::GradeKey::TextSize`], the workbench takes
/// [`theme::GradeKey::BenchSize`]. `content` is the rect below the header — it
/// is captured by the canvas inside the pane's content div, so "not in it" is
/// exactly "in the header or on the pane's own frame".
///
/// `None` when the pane has never been painted and there is therefore no rect
/// to compare against. That is not the header: it is *we have not measured this
/// pane*, and answering with a dial would size whatever the guess landed on.
/// One frame later the answer exists; until then the gesture does nothing.
fn size_dial_at(
    pos: gpui::Point<Pixels>,
    content: Option<Bounds<Pixels>>,
    on_bench: bool,
) -> Option<theme::GradeKey> {
    let content = content?;
    Some(if content.contains(&pos) {
        if on_bench {
            theme::GradeKey::BenchSize
        } else {
            theme::GradeKey::TextSize
        }
    } else {
        theme::GradeKey::Scale
    })
}

impl TerminalView {
    /// The theme this pane actually renders with: each appearance group
    /// (theme, grade) resolved to the pane's own override or the live outer
    /// scope, then — when the window's TERMINAL STATE preference is on and the
    /// theme group follows outer — tinted by what's running (mode).
    pub fn resolved_theme(&self, cx: &App) -> Theme {
        let outer = theme::outer_choice(cx);
        let eff = self.appearance.effective(&outer);
        let inherit = self.appearance.inherit_theme;
        let tint = agent_tint();
        let gen = theme::theme_gen(cx);
        // Per-frame memo: resolve() deep-clones + recolours + grade-transforms the
        // palette and render() calls this every frame, so reuse the last result
        // while every input is unchanged. The generation counter covers the two
        // global inputs a ThemeChoice doesn't carry (custom hot-reload, tracking
        // override), so this can't serve a stale look.
        if let Some((k_eff, k_mode, k_inherit, k_tint, k_gen, th)) = &*self.theme_cache.borrow() {
            if *k_gen == gen
                && *k_inherit == inherit
                && *k_tint == tint
                && *k_mode == self.mode
                && *k_eff == eff
            {
                return crate::skin::for_theme(cx, th, 1.).terminal_theme(th.clone());
            }
        }
        let base = (*theme::resolve(cx, &eff)).clone();
        // The mode tint (what's running in the pane) is off unless the window
        // asked for it, and applies only while the theme group follows outer —
        // an explicit per-pane theme is a deliberate look the tint shouldn't
        // stomp. The grade rides along untouched either way (mode_theme leaves
        // `grade`/`color_mode` alone).
        let mut out = maybe_mode_theme(&base, &self.mode, inherit, tint);
        // Terminal text-size: scale the GRID font + cell height by the pane's
        // effective text-size grade so the terminal reflows (sync_size measures
        // cell_w from font_size and cell_h from this). Chrome is untouched —
        // that's `grade.scale` (the menu-bar slider). Neutral 1.0 = config size.
        let ts = eff.grade.text_size;
        if (ts - 1.0).abs() > f32::EPSILON {
            out.font_size *= ts;
            out.cell_h *= ts;
        }
        *self.theme_cache.borrow_mut() =
            Some((eff, self.mode.clone(), inherit, tint, gen, out.clone()));
        crate::skin::for_theme(cx, &out, 1.).terminal_theme(out)
    }

    /// Build the read-only [`MirrorSnapshot`] the workspace paints into the
    /// FOCUS modal. Reuses the exact same styled rows the live pane renders, so
    /// the mirror is pixel-identical and stays live (the workspace re-renders
    /// whenever this pane notifies). No second terminal, no extra PTY work.
    /// The reader's document — this pane's ENTIRE retained scrollback as logical
    /// lines — memoised against a key that can only match when the result would
    /// be byte-identical: the terminal's content generation (bumped by the I/O
    /// thread on every event), the grid dimensions, and exactly the inputs
    /// [`Self::resolved_theme`]'s own memo keys on. Same key ⇒ same colours went
    /// into every run, by that memo's guarantee — no hashing of the theme itself.
    ///
    /// A mouse-move frame therefore costs one Arc clone; real PTY output reads
    /// the rows that arrived plus the screen, and only a resize or a theme change
    /// reads the whole history again (see `readrows`).
    fn mirror_document(&self, th: &Theme, cx: &App) -> (Arc<Document>, u64) {
        let key = MirrorDocKey {
            generation: self.session.content_generation(),
            cols: self.grid.cols,
            rows: self.grid.rows,
            style: ReadStyle {
                eff: self.appearance.effective(&theme::outer_choice(cx)),
                mode: self.mode.clone(),
                inherit: self.appearance.inherit_theme,
                tint: agent_tint(),
                theme_gen: theme::theme_gen(cx),
                field_background: th.field_background,
            },
        };
        let next_rev = {
            let cache = self.mirror_doc.borrow();
            match &*cache {
                Some((k, rev, doc)) if *k == key => return (doc.clone(), *rev),
                Some((_, rev, _)) => rev + 1,
                None => 1,
            }
        };
        let doc = Arc::new(
            PaneSource {
                pane: self,
                theme: th,
                style: &key.style,
            }
            .document(RowBudget::all()),
        );
        *self.mirror_doc.borrow_mut() = Some((key, next_rev, doc.clone()));
        (doc, next_rev)
    }

    /// What the FOCUS reader shows for this pane when it reads the terminal.
    /// Which it reads is [`crate::docopen::read_from`]'s to say: a pane showing
    /// a document, or with a square floating over it, lends that document to
    /// the reader instead ([`Self::reader_document`]).
    ///
    /// **The GRID on the workbench face — deliberately.** Until `alt+r`
    /// started reaching the bench again (#524) nobody had to decide which of
    /// the two faces FOCUS mirrors. The answer is the terminal, and the reason
    /// is that it is the one a person cannot otherwise read: the bench hides
    /// the agent's scrollback by default (`shows.mirror` is off unless
    /// `TD_BENCHMIRROR=1`), and the bench itself is already drawn at whatever
    /// size its owner set. Mirroring the bench would enlarge the thing that is
    /// legible and keep hiding the thing that is not.
    ///
    /// So on the workbench face, `alt+r` is how you see what the bench is
    /// holding back. That is a feature and it is written down here because it
    /// was an accident first — pinned by
    /// `the_focus_reader_never_mirrors_the_bench`, and by `read_from`'s table.
    pub fn mirror_snapshot(&self, cx: &App) -> MirrorSnapshot {
        let th = self.resolved_theme(cx);
        // Mirror the live pane's anchor-to-top inverted read: bottom-anchor the
        // rows (prompt to the bottom) THEN reverse, so the FOCUS reader shows the
        // prompt on TOP with older output flowing down, exactly like the pane.
        // Crawl keeps its own bottom-anchor look (handled in the modal), so it is
        // excluded — matching the live render's `anchor_top() && !th.crawl` gate.
        // Off (the default) leaves `lines` untouched → byte-identical to before.
        // Alt-screen shell TUIs (vim/htop) must not be inverted in the mirror
        // either, but agent TUIs (Codex) still need the prompt-first read.
        let alt_screen_active = self
            .session
            .term
            .lock()
            .mode()
            .contains(TermMode::ALT_SCREEN);
        let agent_mode = self.mode.is_agent();
        let inverted = should_invert(anchor_top(), th.crawl, alt_screen_active, agent_mode);
        let mut lines = self.styled_lines(&th, inverted);
        arm_grid_fallbacks(&mut lines, cx.text_system());
        if inverted {
            let wraps = if agent_mode {
                Vec::new()
            } else {
                self.row_wraps()
            };
            let (new_lines, perm) = invert_logical_read(lines, &wraps, agent_mode);
            lines = new_lines;
            // #149: the FOCUS mirror gets the same visual-order selection as the
            // live pane (the highlight was skipped in styled_lines).
            self.apply_visual_selection(&mut lines, &perm, &th);
        }
        // The pane's own resolved CRT curvature + glare, so the FOCUS reader can
        // inherit the look on demand (flat 0/0/0 for a flat pane → no-op).
        let (k1, k2) = crate::theme::warp_coeffs(th.warp);
        // The reader's document — scrollback included, so shrinking its text can
        // reveal MORE content instead of merely smaller content. The budget is a
        // whole retained scrollback ("the entire terminal convo" — operator
        // decision, 2026-08-31), rebuilt only when the terminal's content
        // generation moves. Building a 10k-line document with styled runs every
        // render frame would jank the modal; the cache makes a mouse-move frame
        // an Arc clone, and only real PTY output (or a theme/width change) pays
        // for a rebuild. The key mirrors `resolved_theme`'s own memo exactly, so
        // "same key" *guarantees* the same colours went into the runs.
        let (doc, doc_rev) = self.mirror_document(&th, cx);
        MirrorSnapshot {
            doc,
            doc_rev,
            lines,
            bg: th.field_background.unwrap_or(th.bg),
            text: th.text,
            accent: th.accent,
            font_family: th.font_family.clone(),
            // The grid renders at its native size now (the scrubber sizes the
            // menu bar, not the terminal), so the mirror matches it untouched.
            base_size: th.font_size,
            cell_w: self.cell_w,
            cell_h: self.cell_h,
            cols: self.grid.cols,
            rows: self.grid.rows,
            title: self.name.clone().unwrap_or_else(|| self.shown_title()),
            crawl: th.crawl,
            k1,
            k2,
            glare: th.screen_glare,
            agent: agent_mode,
            talk: self.mode.reads_transcript(),
            alt_screen: alt_screen_active,
        }
    }

    /// Toggle whether this pane is the one currently mirrored in the FOCUS modal.
    /// When set, a plain Esc closes the modal instead of reaching the PTY. When
    /// cleared, a document lent to the reader comes back to this pane, and the
    /// history rows the reader kept are let go: up to ten thousand styled rows
    /// are worth holding while someone reads them, and not after.
    pub fn set_being_read(&mut self, on: bool, cx: &mut Context<Self>) {
        self.being_read = on;
        if !on {
            self.take_back(cx);
            *self.read_history.get_mut() = None;
            // A document a person opened to read goes with the frame it was
            // read in, clip and all; a square that was already up when the
            // reader opened over it stays, as it was.
            let read = |f: &FloatingDoc| f.to_read || f.below.as_ref().is_some_and(|b| b.to_read);
            while self.float.as_ref().is_some_and(read) {
                if !self.request_close_float(cx) {
                    break;
                }
            }
        }
    }

    /// The document the FOCUS reader draws for this pane this frame, lent to
    /// it; `None` when the reader reads the terminal.
    ///
    /// Asked every frame the reader is up, and the only place a document is
    /// lent: a face flipped with alt+k, a square opened or closed, or a
    /// document replaced while the reader is up all change what it reads at
    /// the next frame, and whatever was lent before comes back first. The
    /// workspace keeps no handle between frames, so it holds nothing that can
    /// go stale.
    pub fn reader_document(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Entity<crate::docview::DocumentView>> {
        let want = if self.being_read {
            self.read_document(cx)
        } else {
            None
        };
        let want_id = want.as_ref().map(|v| v.entity_id());
        if want_id != self.lent {
            // A document opened to be read that has gone — Ctrl+W, a link
            // that replaced it, its file handed to the desktop — takes the
            // frame it was read in with it, rather than leaving the reader
            // to fall back on the terminal it was opened over.
            let ended = self.lent_to_read && want.is_none();
            self.take_back(cx);
            if let Some(view) = &want {
                view.update(cx, |v, cx| v.lend(true, cx));
            }
            self.lent = want_id;
            self.lent_to_read = want.as_ref().is_some_and(|w| {
                let mut floats = self
                    .float
                    .iter()
                    .chain(self.float.iter().filter_map(|f| f.below.as_deref()));
                floats.any(|f| f.to_read && f.view == *w)
            });
            if ended {
                cx.emit(CloseFocusRead);
            }
            cx.notify();
        }
        want
    }

    /// The clip the FOCUS frame draws over the page it reads, lent to it with
    /// the page; `None` when no clip plays over the page being read. Asked
    /// every frame, after [`Self::reader_document`], on the same terms.
    pub fn reader_clip(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Entity<crate::docview::DocumentView>> {
        let want = self
            .float
            .as_ref()
            .filter(|top| top.below.as_ref().is_some_and(|b| self.lends(&b.view)))
            .map(|top| top.view.clone());
        let want_id = want.as_ref().map(|v| v.entity_id());
        if want_id != self.lent_clip {
            self.take_back_clip(cx);
            if let Some(view) = &want {
                view.update(cx, |v, cx| v.lend(true, cx));
            }
            self.lent_clip = want_id;
            cx.notify();
        }
        want
    }

    /// The page or Markdown file being READ, in the FOCUS frame or the glow
    /// pane, while one is: the document that takes every key
    /// ([`crate::keylayer::Layer::Reading`]). A picture or a PDF lent to the
    /// reader is only being looked at. A page an agent opened over its own
    /// pane is read like any other ([`Self::open_here`]).
    pub(crate) fn reading_view(
        &self,
        cx: &App,
    ) -> Option<gpui::Entity<crate::docview::DocumentView>> {
        if self.being_read {
            return self
                .lent_view()
                .filter(|v| v.read(cx).target().kind.reads());
        }
        if !float_shows_on(self.bench.face()) {
            return None;
        }
        // A clip over a page leaves the page the keys, as it does in the frame.
        let top = self.float.as_ref()?;
        let doc = match top.below.as_deref() {
            Some(page) if top.view.read(cx).target().kind.plays() => page,
            _ => top,
        };
        (doc.in_glow && !doc.keys_to_agent).then(|| doc.view.clone())
    }

    /// The document [`crate::docopen::read_from`] names for this pane now,
    /// while the pane holds one there.
    fn read_document(&self, cx: &App) -> Option<gpui::Entity<crate::docview::DocumentView>> {
        use crate::docopen::{DocSeat, ReadFrom};
        let face = self.bench.face();
        let square_up = self.float.is_some() && float_shows_on(face);
        match crate::docopen::read_from(face, square_up) {
            // A clip over a page is read as the page, with the clip drawn on
            // top of it in the frame: the page is what takes the keys.
            ReadFrom::Document(DocSeat::Float) => {
                self.float.as_ref().map(|f| match f.below.as_deref() {
                    Some(page) if f.view.read(cx).target().kind.plays() => page.view.clone(),
                    _ => f.view.clone(),
                })
            }
            ReadFrom::Document(DocSeat::Face) => self.doc.as_ref().map(|d| d.view.clone()),
            ReadFrom::Grid => None,
        }
    }

    /// The document this pane has lent to the FOCUS reader, while it still
    /// holds it.
    pub fn lent_view(&self) -> Option<gpui::Entity<crate::docview::DocumentView>> {
        let id = self.lent?;
        let float = self.float.as_ref().map(|f| &f.view);
        let below = self
            .float
            .as_ref()
            .and_then(|f| f.below.as_ref())
            .map(|b| &b.view);
        let face = self.doc.as_ref().map(|d| &d.view);
        [float, below, face]
            .into_iter()
            .flatten()
            .find(|v| v.entity_id() == id)
            .cloned()
    }

    /// Whether `view` is lent to the reader, which draws it; this pane then
    /// does not. A view drawn in two places measures two boxes, and a page
    /// laid out at each in turn never settles.
    fn lends(&self, view: &gpui::Entity<crate::docview::DocumentView>) -> bool {
        let id = Some(view.entity_id());
        self.lent == id || self.lent_clip == id
    }

    /// Take back whatever was lent to the reader, if this pane still holds
    /// it. A view it no longer holds was handed back where it went:
    /// `show_document` and `float_of` hand back any view they are given.
    fn take_back(&mut self, cx: &mut Context<Self>) {
        self.take_back_clip(cx);
        self.lent_to_read = false;
        let view = self.lent_view();
        self.lent = None;
        if let Some(view) = view {
            view.update(cx, |v, cx| v.lend(false, cx));
            cx.notify();
        }
    }

    /// Take back the clip lent with the page, if it is still on top here.
    fn take_back_clip(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.lent_clip.take() else {
            return;
        };
        if let Some(view) = self.float.as_ref().map(|f| f.view.clone()) {
            if view.entity_id() == id {
                view.update(cx, |v, cx| v.lend(false, cx));
                cx.notify();
            }
        }
    }

    /// The pane's own paper, ink and accent, which the FOCUS reader's glass
    /// wears whatever it reads.
    pub fn reader_palette(&self, cx: &App) -> (gpui::Hsla, gpui::Hsla, gpui::Hsla) {
        let th = self.resolved_theme(cx);
        (th.bg, th.text, th.accent)
    }

    /// The pane's font and palette in the roles the FOCUS reader draws a
    /// conversation in ([`crate::transcript::Ink`]): the pane's own, so the
    /// agent's words read in the reader as they do in its pane.
    pub fn reader_ink(&self, cx: &App) -> crate::transcript::Ink {
        let th = self.resolved_theme(cx);
        crate::transcript::Ink {
            font: reader_grid_font(&th, FontWeight::default()),
            text: th.text,
            human: th.human,
            faint: th.faint,
            accent: th.accent,
            error: th.ansi[1],
        }
    }

    /// The pane's input rows, live, for the FOCUS reader's foot: the agent's
    /// input box from its top border down, with the status line above it where
    /// Claude Code says what it is doing. A transcript holds a reply only once
    /// each block of it is finished, and never what is being typed, so the foot
    /// carries the turn in flight. Empty when the screen draws no input box.
    pub fn input_rows(&self, cx: &App) -> Vec<DocLine> {
        let th = self.resolved_theme(cx);
        let rows = {
            let term = self.session.term.lock();
            crate::readrows::screen_rows(&term, |cells| grid_row(cells, &th))
        };
        input_box(&rows)
            .map(|at| rows[at].iter().map(|r| r.line.clone()).collect())
            .unwrap_or_default()
    }

    /// What this pane is doing right now — cwd + resumable agent session —
    /// captured from the kernel for the workspace snapshot.
    pub fn runtime(&self) -> crate::session::PaneRuntime {
        let live = self.live_runtime();
        if live.resume.is_some() {
            self.waking.set(false);
        }
        let kept = self.stands_in || self.waking.get() || self.rest.dormancy.asleep().is_some();
        if self.pane_id.is_none() && !kept {
            // A terminal of our own: today's answer, unchanged. A recipe that
            // has stopped being true here stops being written, which is what
            // the dead-agent reaping downstream expects. A sleeper's has not:
            // its agent is not running because it is asleep, and the line is
            // how the next window finds the sleep again (`hold_sleeper`).
            return live;
        }
        // A terminal a host owns. The reading is taken through /proc from
        // outside, and "I could not see an agent" is not the same claim as
        // "there is no agent" — so what the pane was built from is kept where
        // the reading came back with nothing. Losing it would thin the file
        // that a host crash falls back to.
        crate::session::PaneRuntime {
            cwd: live.cwd.or_else(|| self.staged.cwd.clone()),
            resume: live.resume.or_else(|| self.staged.resume.clone()),
        }
    }

    fn live_runtime(&self) -> crate::session::PaneRuntime {
        match (self.session.master.as_ref(), self.session.shell_pid) {
            // Our own terminal: ask the kernel through the descriptor we hold.
            (Some(master), Some(pid)) => master
                .file()
                .map_or_else(crate::session::PaneRuntime::default, |file| {
                    crate::session::capture(Some(&file), pid)
                }),
            // Somebody else's: the descriptor is theirs, so the same questions
            // are asked of /proc instead. Same answers, one hop further away.
            (None, Some(pid)) => crate::session::capture_via_proc(pid),
            // No terminal we can name. Nothing is known, and nothing is the
            // honest thing to report — a pane with no process is not a pane in
            // the root directory running nothing.
            (_, None) => crate::session::PaneRuntime::default(),
        }
    }

    /// Show a sleeping agent in this pane, whose shell is the window's own and
    /// has been told nothing: the session host refused the pane it would have
    /// slept in (issue 1656). `line` is the resume line the session file held.
    ///
    /// The line must name the conversation, because that is all the next window
    /// has to find the sleep by; one that names none is replaced.
    pub(crate) fn hold_sleeper(&mut self, asleep: crate::agentrest::Asleep, line: Option<String>) {
        let names_it = |line: &String| {
            crate::session::resume_session_id(line).as_deref() == Some(asleep.session.as_str())
        };
        let resume = line
            .filter(names_it)
            .unwrap_or_else(|| match asleep.program.as_deref() {
                Some("CODEX") => format!("codex resume {}", asleep.session),
                _ => format!("claude --resume {}", asleep.session),
            });
        self.staged.resume = Some(resume);
        self.rest.gate.set_blocked(true);
        self.rest.dormancy = crate::agentrest::Dormancy::Asleep(asleep);
    }

    /// This pane has just been told to wake the agent `line` resumes, and a save
    /// comes before the agent is up. A window that died in between would leave a
    /// tab that says nothing, and the sleep record is gone by then.
    pub(crate) fn wakes(&mut self, line: Option<String>) {
        if self.pane_id.is_none() && line.is_some() {
            self.staged.resume = line;
            self.waking.set(true);
        }
    }

    /// Stand in for a pane the session host may be running and would not say:
    /// a shell of the window's own that has been told nothing. `line` is the
    /// resume line of the agent that would be in it. The session file keeps it,
    /// so the next window finds the agent by its conversation (issue 1696).
    pub(crate) fn stand_in(&mut self, line: Option<String>) {
        self.staged.resume = line;
        self.stands_in = true;
    }

    /// Be the pane `old` was, asleep or kept awake. For a pane taken again from
    /// its host: what the window knows of its rest is nowhere in the terminal.
    pub(crate) fn take_up_rest(&mut self, old: &Self) {
        if old.rest.dormancy.asleep().is_some() {
            self.rest.gate.set_blocked(true);
            self.rest.dormancy = old.rest.dormancy.clone();
        }
        self.rest.keep_awake = old.rest.keep_awake;
        self.keep_warm = old.keep_warm.clone();
        self.staged.resume = self.staged.resume.take().or(old.staged.resume.clone());
    }

    /// Explicit user close for a terminal this window owns. Dropping a replica
    /// or disconnecting a window is deliberately not a close request.
    pub fn close_owned_terminal(&self) {
        if self.session.master.is_some() {
            self.session.notifier.shutdown();
        }
    }

    /// The pane's live cwd, cheaply (no agent-session scan) — polled by the
    /// workspace's dir-logo sweep and read at picker-open / pick time.
    pub fn current_cwd(&self) -> Option<String> {
        if crate::far::current().is_some() {
            // Another machine's pane: no pid here to ask, so it is what that
            // machine's host last said (`set_host_facts`).
            return self.staged.cwd.clone();
        }
        let pid = self.session.shell_pid?;
        match &self.session.master {
            Some(master) => crate::session::capture_cwd(Some(master.file()?.as_ref()), pid),
            None => crate::session::capture_cwd(None, pid),
        }
    }

    /// This pane's shell pid — the kernel handle behind its identity. Ephemeral
    /// (recycles across a resume); the durable key is the agent session. Read by
    /// the read-only MCP snapshot.
    ///
    /// `None` when nobody has said what runs here: an attached pane whose host
    /// named no process. Callers that use a pid as an address have to decide
    /// what to do about that, which is the point — the old signature let them
    /// address a pane by a number that had been invented for them.
    pub fn shell_pid(&self) -> Option<u32> {
        self.session.shell_pid
    }

    /// The terminal's content generation — the token every cached view of this
    /// pane is invalidated against, and the way a caller tells a pane that is
    /// sitting still from one that is printing.
    pub fn content_generation(&self) -> u64 {
        self.session.content_generation()
    }

    /// The host's durable name for this pane, if it has one.
    pub fn pane_id(&self) -> Option<u64> {
        self.pane_id
    }

    /// A key its person pressed here at `at_ms`.
    #[cfg(test)]
    pub(crate) fn fixture_person_key(&self, at_ms: u64) {
        self.person_key_ms.set(Some(at_ms));
    }

    #[cfg(test)]
    pub(crate) fn fixture_set_pane_id(&mut self, id: u64) {
        self.pane_id = Some(id);
    }

    /// Everything this WINDOW decided about the pane, lifted off it so it can be
    /// put back on a replacement replica. See [`Presentation`].
    pub fn presentation(&self) -> Presentation {
        Presentation {
            born: self.born,
            name: self.name.clone(),
            logo: self.logo.clone(),
            dir_logo: self.dir_logo.clone(),
            appearance: self.appearance.clone(),
            note: self.note.clone(),
            peeled: self.peeled.clone(),
            doc: self.doc.as_ref().map(|d| {
                (
                    DocCarry {
                        view: d.view.clone(),
                        target: d.target.clone(),
                    },
                    self.bench.face() == crate::workbench::Face::Document,
                )
            }),
            float: self.float.as_ref().map(FloatingDoc::carry),
            doc_opened_by: self.doc_opened_by,
            seat: self.seat,
            agent_access: self.agent_access,
            team_member: self.team_member,
        }
    }

    /// Wear what the pane this one replaces was wearing.
    ///
    /// Called on a repaired pane, i.e. one whose replica was thrown away and
    /// rebuilt from a fresh snapshot because it had stopped agreeing with the
    /// host. The terminal is the same terminal; only this window's copy of its
    /// grid was wrong. Everything here is therefore still true, and dropping it
    /// was the visible half of the repair — a pane that re-fired its ignition
    /// and came back in the house colours, every couple of minutes, while the
    /// user watched.
    pub fn adopt_presentation(&mut self, from: Presentation, cx: &mut Context<Self>) {
        // `born` first and on purpose: it drives the one-shot CRT ignition and
        // nothing else, so inheriting it is the whole of "this is not a birth".
        self.born = from.born;
        self.name = from.name;
        self.logo = from.logo;
        self.dir_logo = from.dir_logo;
        self.appearance = from.appearance;
        self.note = from.note;
        self.peeled = from.peeled;
        // The document and the square are the window's decisions too, and a
        // replica repair used to drop both: the page someone was reading beside
        // their prompt turned back into a shell. The same views move across —
        // nothing re-opened — and are subscribed again here, on the pane that
        // now owns them.
        if let Some((doc, on_face)) = from.doc {
            self.show_document(doc.target, Some(doc.view), cx);
            if !on_face {
                self.bench.set_face(crate::workbench::Face::Terminal);
            }
        }
        if let Some(f) = from.float {
            self.float = Some(Self::float_back(f, cx));
        }
        self.doc_opened_by = from.doc_opened_by;
        // A restore, not a decision: the person's own seat and mark, carried.
        self.seat = from.seat;
        self.agent_access = from.agent_access;
        self.team_member = from.team_member;
    }

    /// Whether this pane has reported an ending that has not been explained yet.
    ///
    /// A replica learns that its stream stopped, and nothing more: the byte
    /// stream has no way to say whether the program inside the terminal exited
    /// or whether another window took the terminal away. Both arrive here as
    /// the same flag, which is why something has to ask.
    pub fn ended_unexplained(&self) -> bool {
        self.exited && self.pane_id.is_some() && !self.superseded
    }

    /// Whether this pane is frozen because its terminal is being shown
    /// somewhere else.
    pub fn superseded(&self) -> bool {
        self.superseded
    }

    /// Another window took this pane's terminal. Not an ending.
    pub fn mark_superseded(&mut self, cx: &mut Context<Self>) {
        self.exited = false;
        self.superseded = true;
        cx.notify();
    }

    /// Where a far host says this pane is, and what would resume its agent.
    ///
    /// A reading the host did not take is `None`, and leaves what is known
    /// alone: a host that could not see where a pane is has not said the pane
    /// is nowhere.
    pub fn set_host_facts(
        &mut self,
        cwd: Option<String>,
        resume: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if cwd.is_some() && cwd != self.staged.cwd {
            self.staged.cwd = cwd;
            changed = true;
        }
        if resume.is_some() && resume != self.staged.resume {
            self.staged.resume = resume;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// One more report that this pane's stream closed, delivered the way the
    /// terminal's own loop delivers it.
    #[cfg(test)]
    pub(crate) fn stream_closed_for_test(&mut self, cx: &mut Context<Self>) {
        self.handle_term_event(TermEvent::Exit, cx);
    }

    /// A pane held through a dropped link turned out to have finished while
    /// the link was down. It is over, and the next reap takes it.
    pub fn mark_ended(&mut self, cx: &mut Context<Self>) {
        self.superseded = false;
        self.exited = true;
        cx.notify();
    }

    /// The mode a session host reported, replacing the answer a pane with a PTY
    /// of its own reads from the kernel. Nothing calls this until the host has
    /// a way to say so; it is the receiving half of that sentence.
    #[allow(dead_code)]
    pub fn set_host_mode(&mut self, mode: PaneMode, cx: &mut Context<Self>) {
        self.set_mode(mode, cx);
    }

    /// What is running in this pane, from whichever of the two readings got
    /// here — the host's classification, or the kernel through our own
    /// descriptor.
    ///
    /// One funnel, because something now depends on the TRANSITION and not
    /// just the value: the bench holds its writes for a pane with no agent, and
    /// an agent appearing is when they are allowed to land. A second site
    /// assigning `self.mode` would leave that queue sitting there until the
    /// person switched tabs.
    pub(crate) fn set_mode(&mut self, mode: PaneMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        let arrived = !self.mode.is_agent() && mode.is_agent();
        let departed = self.mode.is_agent() && !mode.is_agent();
        self.mode = mode;
        self.wake_housekeeping();
        if arrived {
            self.wb_had_agent = true;
            self.wb_briefed = (self.mode == PaneMode::Claude)
                .then(|| self.shell_pid())
                .flatten()
                .and_then(crate::vitals::agent_under)
                .and_then(|agent| std::fs::read(format!("/proc/{agent}/environ")).ok())
                .map(|env| crate::launcher::briefed_environment(&env));
            self.bench_drain(cx);
        }
        if departed {
            self.wb_briefed = None;
            self.wb_typed_said = None;
            // The dials describe an agent that has gone. Keeping the words
            // would make the strip assert that the NEXT agent — which does not
            // exist yet — is on opus at high, and the whole rule for these two
            // is that they never say anything nobody said to them.
            self.wb_model = None;
            self.wb_running_model = None;
            self.wb_effort = None;
            self.wb_dial = None;
            self.wb_dial_options.clear();
            // And the conversation with it. The next agent in this pane is a
            // different conversation, and the last thing said to the one that
            // left would be drawn over its first reply as if it had been the
            // question — a caption that is wrong in the one way a caption
            // must never be.
            self.wb_dial_sent = None;
            self.wb_asked.clear();
            // And the channel: the next agent is a different process with
            // different rounds, and a card waiting on the one that left would
            // route its answer to a hook that is no longer there. The sent
            // history is the person's own and stays.
            self.wb_channel = crate::channel::State::new();
            self.wb_asked_by_hook = false;
            self.wb_woken = None;
            self.wb_recall = None;
            // And the conversation key, which is the same argument as the
            // channel's: the next agent in this pane is a different
            // conversation, and filing its surfaces into the departed one's
            // record is the cross-conversation write this key exists to stop.
            // Nothing on disk is touched — the record outlives the process.
            self.wb_conv = None;
            self.wb_transcript = None;
            // And what it handed over: the chip names the agent in this pane,
            // and the next one has handed over nothing yet. The record keeps
            // the departed conversation's list for the day it is resumed.
            self.handovers = crate::handover::Ledger::default();
            self.wb_conv_bond = crate::vitals::Bond::Guess;
            self.wb_writer = None;
            // Anything held for a conversation that never got named belongs to
            // the agent that left, and the next one in this pane is not it.
            self.wb_unfiled.clear();
            // And the surfaces, which is the same argument one step further
            // on. The ask above is cleared because captioning a new agent's
            // reply with the old agent's question is wrong; the channel is
            // cleared because an answer would route to a hook that has gone.
            // Leaving the departed conversation's SURFACES on the bench is
            // that error with nothing cleared at all — the next agent inherits
            // a stranger's diagrams and answered questions as its own.
            //
            // Only reached by a pane that HELD an agent. A shell pane that
            // never did keeps its bench, because the script and demo drop
            // paths write into a pane with no conversation anywhere in the
            // picture, and that is the rig this feature is verified with.
            //
            // Nothing on disk is touched: the conversation's record outlives
            // the process it belonged to.
            self.bench.clear_surfaces();
            // And the three pieces of per-surface state that live on the PANE
            // rather than in the bench, which the exhaustive destructure in
            // `clear_surfaces` therefore cannot reach.
            //
            // `wb_live_q` names the live screen-read question. Clearing the
            // bench without it is worse than not clearing at all: the question
            // card goes, the flag stays, and `bench_agent_state` passes
            // `wb_live_q.is_some()` as `asking` — which `agent_state` tests
            // BEFORE `Exited`. The pane would report that it is waiting on the
            // person, with nothing on the bench to answer and the agent's
            // departure hidden, and nothing could clear it because the only
            // writer returns early on a non-agent pane.
            self.wb_live_q = None;
            // `wb_queued` holds keystrokes typed while the bench could not
            // write — an off-screen pane, mostly — and the ARRIVED edge above
            // drains it into whatever agent is now here. A line the person
            // aimed at the conversation that left, carriage return included,
            // would be typed into the next agent as its first input.
            self.wb_queued.clear();
            // `wb_paused_ms` is the third, and the only one of them that no
            // sensor can correct. It says a PERSON stopped a turn, and
            // `agent_state` tests it before every other rung — so a latch left
            // down here outlives the conversation it belonged to and the NEXT
            // agent in this pane is born reading as `Paused`, with the strip
            // offering RESUME TURN on a turn it has never run. Pressing that
            // sends `RESUME_SAY` as the new conversation's first message.
            //
            // Nothing else would have caught it. `bench_pause_settle` is the
            // designed escape hatch and it cannot reach this case, because the
            // sweep that calls it returns early on a pane that is no longer an
            // agent — the same reason given for `wb_live_q` four lines up.
            // `bench_end_agent` clears the latch for exactly this hazard, but
            // it is one of four ways an agent leaves a pane and the only one
            // that goes through the strip.
            self.wb_paused_ms = None;
            // `wb_delivered_ms` is the eight-second window in which the strip
            // says "Reading your answer", and that rung outranks a question.
            // It names the agent the bench just typed to. Left set, a pane
            // whose agent has gone keeps those words until the window ends,
            // and the next agent started inside it is born reading, so a
            // question it asks is not shown.
            self.wb_delivered_ms = None;
            // And the HUD token-accounting trio, for the same reason as
            // `wb_paused_ms`: nothing else corrects them, because
            // `accrue_tokens` returns early on a non-agent pane and so never
            // reaches its own reset. Left alone, a NEXT agent in this pane
            // inherits two different faults from ONE stale bit.
            // `tok_was_working` is also `turn_seen_working`'s idle→working
            // edge-guard (`accrue_tokens`) — stuck at `true` from whatever the
            // departed agent was doing, the next agent's very first working
            // poll reads `live().is_none() && !tok_was_working` as
            // `true && false`, and the fallback that is supposed to open its
            // live-turn card never fires: the workbench shows no live turn
            // for a visibly-working agent, the exact symptom this field's
            // guard exists to prevent, reintroduced by the one path that was
            // never supposed to leave it stale. And `turn_peak_tokens`,
            // uncleared, is a departed agent's leftover peak waiting to be
            // banked onto whichever agent starts here next the first time it
            // goes idle — its spend, attributed to a session that never spent
            // it.
            self.tok_was_working = false;
            self.tokens_banked = 0;
            self.turn_peak_tokens = 0;
        }
        cx.notify();
    }

    /// How many bytes of the host's stream this pane has taken. `None` on a
    /// pane whose terminal is its own — there is no stream to be at a point in.
    pub fn stream_consumed(&self) -> Option<u64> {
        self.guard.as_ref().map(|guard| guard.consumed())
    }

    /// Answer a host's integrity probe about this pane.
    ///
    /// A mismatch is not repaired here: the repair is to take the pane again,
    /// which is a workspace-level act (a fresh stream, a fresh snapshot), and a
    /// pane cannot re-attach itself.
    #[allow(dead_code)]
    pub fn check_divergence(
        &self,
        probe: &crate::gridwire::GridCheck,
    ) -> Option<crate::gridwire::GuardVerdict> {
        self.guard.as_ref().map(|guard| guard.check(probe))
    }

    /// Whether this pane is floating a click-target popup of its OWN over the
    /// glass — the ⋯ header-overflow menu, the right-click context menu, or the
    /// BELL+ tray. The workspace's overlay flags can't see pane-local state, so
    /// `Workspace::render` asks each visible leaf this and folds the answer into
    /// [`crate::warp::set_suppressed`]: a pane popup bows with the barrel warp
    /// while gpui keeps hit-testing its flat layout box, so the glass must read
    /// flat while one is up. Any new pane-owned floating MENU belongs in this OR
    /// — decoration that carries no click target (the bell toast)
    /// deliberately does not, since bending costs nothing there.
    pub fn popup_open(&self) -> bool {
        self.hdr_overflow.is_some() || self.ctx_menu.is_some()
    }

    /// The position, set to a value: a person's choice in the right-click menu
    /// or a Yes on the rail (`Workspace::rail_answer`) — the only writer of
    /// [`Self::agent_access`] outside a restore. A person's press either way,
    /// which is the whole rule of the field. Emits nothing when the
    /// position is already so; a position that takes writes again releases any
    /// bench input held while it did not.
    pub(crate) fn set_agent_access(
        &mut self,
        access: crate::threshing_floor::AgentAccess,
        cx: &mut Context<Self>,
    ) {
        if self.agent_access == access {
            return;
        }
        self.agent_access = access;
        if access.takes_writes() {
            self.bench_drain(cx);
        }
        cx.emit(OffLimitsChanged);
        cx.notify();
    }

    /// Seat this pane in the Threshing Floor, or take it off. Called from the War
    /// Room panel only — a person's click — and saved with the leaf.
    pub(crate) fn set_seat(
        &mut self,
        seat: Option<crate::threshing_floor::SeatId>,
        cx: &mut Context<Self>,
    ) {
        if self.seat != seat {
            self.seat = seat;
            cx.notify();
        }
    }

    /// Row #10 of `docs/security/terminal-input.md`: a prompt another agent
    /// sent along a line a person drew at prompt, typed when `prompt.rs`
    /// decides and `Workspace::prompt_tick` acts. Two shapes and no others:
    /// the prompt's words as one bracketed paste ([`crate::prompt::paste`]),
    /// which a program that asked for bracketing takes as text however many
    /// newlines it holds; and one carriage return, pressed once, after the
    /// paste has shown at the worker's prompt. Nothing is written — `false` —
    /// to a pane that is not an agent, one a person marked read-only or
    /// off-limits, one asleep, or, for the paste, a prompt that never asked
    /// for bracketing.
    pub(crate) fn type_prompt(&mut self, keys: crate::prompt::Keys<'_>) -> bool {
        if !self.mode.is_agent()
            || !self.agent_access.takes_writes()
            || self.rest.dormancy.asleep().is_some()
            || self.stream_elsewhere().is_some()
        {
            return false;
        }
        let bytes = match keys {
            crate::prompt::Keys::Paste(text) => {
                match crate::prompt::paste(text, self.takes_bracketed_paste()) {
                    Some(bytes) => bytes,
                    None => return false,
                }
            }
            crate::prompt::Keys::Enter => b"\r".to_vec(),
        };
        self.session.notifier.notify(bytes);
        true
    }

    /// Why this pane's screen is not its terminal's any more: shown in another
    /// window, or its stream ended. The grid stays as it was last sent, so an
    /// agent left at its prompt still looks at rest, and nothing typed here
    /// reaches it (issue 1491). `None` for a pane whose terminal is its own.
    pub(crate) fn stream_elsewhere(&self) -> Option<&'static str> {
        if self.superseded {
            Some("its terminal is shown in another window")
        } else if self.exited {
            Some("its terminal's stream ended")
        } else {
            None
        }
    }

    /// Whether the program in this pane has asked for bracketed paste.
    pub(crate) fn takes_bracketed_paste(&self) -> bool {
        self.session
            .term
            .lock()
            .mode()
            .contains(TermMode::BRACKETED_PASTE)
    }

    /// When a person last typed or pasted here.
    pub(crate) fn person_key_ms(&self) -> Option<u64> {
        self.person_key_ms.get()
    }

    /// When this pane's scan last saw a turn begin.
    pub(crate) fn turn_began_ms(&self) -> Option<u64> {
        self.turn_began_ms
    }

    /// Whether a picker the workbench's dial raised is on screen.
    pub(crate) fn dial_picker_up(&self) -> bool {
        self.wb_dial_sent.is_some()
    }

    /// What a prompt sees of this pane: the screen's own word, before the
    /// finish bell. The bell turns a screen nobody could read into "done" as
    /// readily as a resting one, so `Ready` here is the idle furniture on
    /// screen and nothing else.
    pub(crate) fn prompt_seen(&self) -> crate::prompt::Seen {
        use crate::prompt::Seen;
        if self.rest.dormancy.asleep().is_some() || self.rest.dormancy.is_resting() {
            return Seen::Dormant;
        }
        if !self.mode.is_agent() {
            return Seen::Gone;
        }
        // A frozen screen is not a worker at rest, however idle it looks.
        if self.stream_elsewhere().is_some() {
            return Seen::Unreadable;
        }
        let rows = self.live_rows();
        let cached = match self.status_memo.borrow().as_ref() {
            Some((seen, st)) if std::rc::Rc::ptr_eq(seen, &rows) => Some(st.state),
            _ => None,
        };
        let state = cached.unwrap_or_else(|| crate::hud::parse_status_line(&rows).state);
        Seen::of_screen(state, &rows)
    }

    /// Whether this pane's screen shows a running turn beyond doubt, which is
    /// what a steer is typed on.
    pub(crate) fn turn_is_running(&self) -> bool {
        self.mode.is_agent() && crate::hud::turn_is_running(&self.live_rows())
    }

    /// This pane as the Threshing Floor's rules see it.
    pub(crate) fn party(&self) -> crate::threshing_floor::Party {
        crate::threshing_floor::Party {
            seat: self.seat,
            // An asleep agent is still an agent: its conversation is kept and
            // one key brings it back, so the rules treat it as one (#1160).
            is_agent: self.counts_as_agent(),
            access: self.agent_access,
        }
    }

    /// The off-limits mark alone, as a Yes to `open_pane` / `close_pane` sets
    /// it: closing makes the pane off-limits, opening makes it fully open.
    pub(crate) fn set_off_limits(&mut self, on: bool, cx: &mut Context<Self>) {
        let access = if on {
            crate::threshing_floor::AgentAccess::OffLimits
        } else {
            crate::threshing_floor::AgentAccess::Open
        };
        self.set_agent_access(access, cx);
    }

    /// Plain spawn (no restore context); kept for `cx.new(TerminalView::new)`.
    #[allow(dead_code)]
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::new_restored(crate::session::PaneRestore::default(), cx)
    }

    /// Spawn with session-restore context: shell starts in `restore.cwd`, and
    /// a resumable agent (`claude --resume <id>` / `codex resume <id>`) is
    /// typed into the PTY — the kernel queues it until the first prompt reads.
    ///
    /// With `restore.program` the pane runs that program instead of a shell,
    /// and nothing is typed: a resume line is for a shell, and there is none.
    pub fn new_restored(restore: crate::session::PaneRestore, cx: &mut Context<Self>) -> Self {
        let grid = term::GridSize {
            cols: 100,
            rows: 28,
        };
        let cwd = restore.cwd.clone().map(std::path::PathBuf::from);
        let (cell_w, cell_h) = BORN_CELL_PX;
        let (env, identity) = if restore.program.is_none() {
            crate::skills::local_environment()
        } else {
            (vec![], None)
        };
        let session =
            term::spawn_in_with_env(grid, cell_w, cell_h, cwd, restore.program.as_ref(), env)
                .expect("spawn shell");
        if let Some(cmd) = restore
            .resume
            .as_deref()
            .filter(|_| restore.program.is_none())
        {
            session.notifier.notify(format!("{cmd}\n").into_bytes());
        }
        let mut pane = Self::around(session, None, None, &restore, grid, BORN_CELL_PX, cx);
        pane.skills_identity = identity;
        pane
    }

    /// A pane showing a terminal this window does not own.
    ///
    /// Everything below the seam is identical to a pane with its own shell —
    /// the same event pump, the same grid reads, the same selection and scroll,
    /// which stay client state because they were never anywhere else. What
    /// differs is what the pane may assume about the process at the far end:
    /// there is no descriptor to ask the kernel through, and the pid it has is
    /// somebody else's child.
    ///
    /// `grid` and `cell_px` are the size the host holds the terminal at, so the
    /// pane re-announces a size only once its own layout measures a different
    /// one.
    pub fn new_attached(
        session: term::Session,
        guard: crate::gridwire::ReplicaGuard,
        pane_id: u64,
        restore: crate::session::PaneRestore,
        grid: term::GridSize,
        cell_px: (u16, u16),
        cx: &mut Context<Self>,
    ) -> Self {
        Self::around(
            session,
            Some(guard),
            Some(pane_id),
            &restore,
            grid,
            cell_px,
            cx,
        )
    }

    /// Everything a pane is once its terminal exists, whichever kind it is.
    /// `grid` and `cell_px` are what its pseudoterminal was last told.
    fn around(
        session: term::Session,
        guard: Option<crate::gridwire::ReplicaGuard>,
        pane_id: Option<u64>,
        restore: &crate::session::PaneRestore,
        grid: term::GridSize,
        cell_px: (u16, u16),
        cx: &mut Context<Self>,
    ) -> Self {
        let mut session = session;
        let logo = restore.logo.clone();
        // A restored note comes back POSTED, never composing: the window just
        // opened and the cursor belongs to the shell, not to a piece of paper.
        let note = restore
            .note
            .clone()
            .filter(|n| {
                // A title-only agent note ("GET MILK!") is still a note.
                !n.text.trim().is_empty()
                    || n.title.as_deref().is_some_and(|t| !t.trim().is_empty())
            })
            .map(|n| crate::sticky::Sticky {
                title: n.title,
                text: n.text,
                seed: n.seed,
                edit: None,
                pinned: n.pinned,
                by: n.by,
            });
        let mut events = session.events.take().expect("events taken once");
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let keep_going = this
                    .update(cx, |view: &mut TerminalView, cx| {
                        view.handle_term_event(event, cx)
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        // foreground-process watcher: what is this tube showing?
        //
        // Only for a terminal this window owns. An attached pane is told by the
        // host, which is holding the pseudoterminal and therefore knows first —
        // and knows properly, through the descriptor, rather than by reading
        // /proc from outside. Two watchers on one terminal was work done twice
        // for an answer that already existed in the right process (#336), and
        // the reason it was here at all is that the host had no way to say it.
        // It has one now: `set_host_mode`, fed by the push feed.
        if session.master.is_some() && session.shell_pid.is_some() {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(800))
                    .await;
                let alive = this
                    .update(cx, |view: &mut TerminalView, cx| {
                        #[cfg(test)]
                        {
                            view.foreground_polls += 1;
                        }
                        let detected = match (view.session.master.as_ref(), view.session.shell_pid)
                        {
                            (Some(master), Some(pid)) => {
                                master.file().map(|file| foreground_mode(&file, pid))
                            }
                            // Somebody else's terminal, or nobody's: not this
                            // window's question to answer.
                            _ => None,
                        };
                        if let Some(detected) = detected {
                            // Sticky agent detection (spec §4): an agent runs child
                            // processes (bash/node/rg) as the terminal's foreground group
                            // while working, momentarily reclassifying the pane as Shell —
                            // which FLICKERS the anchor-top inversion frame to frame (the
                            // "sometimes / middle-screen prompt" bug). Keep the agent mode
                            // through that, but only while the ALTERNATE SCREEN is active
                            // (the agent's live TUI); when the agent exits and the plain
                            // shell returns on the normal screen, we correctly demote.
                            let on_alt = view
                                .session
                                .term
                                .lock()
                                .mode()
                                .contains(TermMode::ALT_SCREEN);
                            let mode = if view.mode.is_agent() && !detected.is_agent() && on_alt {
                                view.mode.clone()
                            } else {
                                detected
                            };
                            view.set_mode(mode, cx);
                        }
                        !view.exited
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            })
            .detach();
        }

        // per-pane effects clock. Visibility and a staged resize may interrupt
        // its sleep, but output keeps using the independent terminal event pump.
        let hidden_wake = session.hidden_wake.clone();
        let generation = session.generation.clone();
        let (housekeeping_wake, mut housekeeping_wakes) = futures::channel::mpsc::channel(1);
        cx.spawn(async move |this, cx| {
            loop {
                let delay = this.update(cx, |view: &mut TerminalView, cx| {
                    #[cfg(test)]
                    {
                        view.housekeeping_ticks += 1;
                    }
                    // Rest's clocks: a changed screen is output, a write is a
                    // touch, and a thaw on the pump thread is a wake to show.
                    {
                        let now = Instant::now();
                        let generation = view.session.content_generation();
                        view.rest.saw_generation(generation, now);
                        view.rest.saw_writes(now);
                        if view.rest.absorb_wake(now) {
                            cx.notify();
                        }
                    }
                    let th = theme::theme(cx);
                    // A direct skin runs no effects clock, unless the CRT glass is
                    // switched on: its roll and flicker need the clock.
                    let direct = crate::skin::spec(cx).shape.tube
                        == Some(crate::skin::Tube::Direct)
                        && !view.resolved_theme(cx).crt;
                    if direct
                        || !view.fx_recent()
                        || !view.shown.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        if view.fx.active() {
                            view.fx.clear_active();
                            view.repaint(cx);
                        }
                    } else if view.fx.tick(&th) {
                        view.repaint(cx);
                    }
                    view.flush_offscreen(cx);
                    // Poll the grid (throttled) for the agent
                    // spinner and its working-state transitions.
                    // A hidden pane is checked once a second: its badge and its
                    // bell stay timely well inside OFFSCREEN_REFRESH, and the
                    // checks read the screen (#964).
                    let every = if view.shown.load(std::sync::atomic::Ordering::Relaxed) {
                        std::time::Duration::from_millis(120)
                    } else {
                        housekeeping::HIDDEN_INTERVAL
                    };
                    if view.hosts_agent() && view.last_think_scan.elapsed() >= every
                        || view
                            .completion_deadline()
                            .is_some_and(|at| Instant::now() >= at)
                    {
                        view.last_think_scan = Instant::now();
                        // Agent-wall HUD: accrue per-turn → session token totals off
                        // the live status line every tick (independent of the bell's
                        // scroll-settle gate below, which would otherwise skip it).
                        view.accrue_tokens();
                        if view.hosts_agent() {
                            let session = match &view.skills_identity {
                                Some((session, _)) => Some(session.as_str()),
                                None => crate::surfacefeed::session(),
                            };
                            let pane = view.skills_identity.as_ref().map(|v| v.1).or(view.pane_id);
                            if view
                                .skills_memo
                                .refresh(session, pane, view.session.shell_pid)
                            {
                                cx.notify();
                            }
                        }
                        // A dial press waiting on the harness's own "are you
                        // sure" — answered here, at the clock's own rate,
                        // because the person's composer is held until it is.
                        // Outside the scroll gate below for the same reason
                        // the token accrual is: a held draft must not wait on
                        // somebody having stopped scrolling.
                        if view.wb_dial_sent.is_some() {
                            let rows = view.recent_lines(crate::screenread::PROMPT_TAIL_ROWS);
                            view.dial_watch(&rows, cx);
                        }
                        // Scroll-settle debounce: Alt+up/down scrollback navigation
                        // moves the "esc to interrupt" line off-screen and would trip
                        // a false agent-done bell. Only run the thinking-scan once the
                        // display offset has held steady for 200ms.
                        let cur_offset = view.session.term.lock().display_offset() as i32;
                        let scroll_settled = match view.last_scroll_offset {
                            Some((off, since)) if off == cur_offset => {
                                since.elapsed() > std::time::Duration::from_millis(200)
                            }
                            _ => {
                                view.last_scroll_offset = Some((cur_offset, Instant::now()));
                                false
                            }
                        };
                        if scroll_settled {
                            let thinking = view.agent_is_thinking();
                            let was_thinking = view.agent_thinking == Some(true);
                            view.agent_thinking = Some(thinking);
                            if thinking != was_thinking {
                                // repaint the mother bar: the tab 🤖 pulse
                                // starts/stops on this edge
                                cx.emit(AgentWorkingChanged);
                                if thinking {
                                    view.think_since = Some(Instant::now());
                                    view.turn_began_ms = Some(crate::prompt::now_ms());
                                    view.not_thinking_since = None;
                                    // A turn is running, so whatever was paused
                                    // is over. THE RISING EDGE, at 120ms, rather
                                    // than the once-a-second level read in
                                    // `bench_pause_settle` — a turn started from
                                    // the TERM face that began and ended between
                                    // two of those samples was never seen, and
                                    // left the latch down on a completed turn.
                                    //
                                    // Both are kept, and the second is not
                                    // belt-and-braces. This scan is gated on
                                    // `scroll_settled` above: while somebody is
                                    // walking the scrollback with alt+up, it does
                                    // not run at all, and the edge it would have
                                    // fired is simply not there afterwards. The
                                    // sweep is ungated and catches that pane.
                                    // Two clearers of one latch, both saying the
                                    // same thing, neither able to set it.
                                    view.wb_paused_ms = None;
                                } else {
                                    // Transitioned to not-thinking; debounce to avoid false
                                    // positives from transient state changes (error messages, etc).
                                    view.not_thinking_since = Some(Instant::now());
                                }
                            }
                            // COME INTERACT: the agent stopped because it needs a
                            // HUMAN — a picker or permission prompt is on screen,
                            // not a finished turn. Live state, never latched: it
                            // clears the moment the prompt is answered. Drives
                            // the tab ❓ pulse, the header "❓ your turn", and
                            // upgrades the finish notification to "needs you".
                            // ONE bottom-rows scan feeds this and the ✅/❌
                            // classification when the bell latches below.
                            let recent = view.recent_lines(PROMPT_TAIL_ROWS);
                            // `answered_on` is the clearing edge: a keystroke in
                            // this pane records the screen it was typed at, and
                            // an unchanged screen cannot re-arm the flag. Without
                            // it the scan re-asserts the prompt 120ms after the
                            // person answers, because an answered prompt is still
                            // the visible tail on a quiet pane.
                            // A question the channel carried never paints a
                            // picker for the screen to see, so the channel is
                            // asked beside the screen — and it is the one
                            // reading here that is not a reading at all.
                            let needs = (view.mode.is_agent()
                                && !thinking
                                && wants_human_unless_answered(&recent, view.answered_on))
                                || view.wb_channel.has_open_question();
                            if needs != view.needs_input {
                                view.needs_input = needs;
                                cx.emit(AgentWorkingChanged);
                                cx.notify();
                            }
                            // The line behind the flag, quoted at the moment the
                            // flag was set and from the same rows it was set
                            // from. Recorded here rather than read back later
                            // because "later" is a different screen: the rail
                            // paints minutes after the prompt appeared, and by
                            // then the pane may have scrolled it away while the
                            // latch quite correctly still holds.
                            view.needs_input_line = needs
                                .then(|| wants_human_row(&recent).and_then(clip_evidence))
                                .flatten();
                            // The person's own turn, off the screen copy already
                            // made. Eight times a second, which is what catches
                            // a message that a fast turn scrolls out of sight
                            // before the slow latch comes round.
                            view.latch_asked(false);
                            // One grid walk per pane per tick, not per frame.
                            // Inside the scroll gate with the rest of the
                            // screen-reading: a parse taken mid-scroll reads a
                            // status line that has slid out of place.
                            view.rail_state = view.agent_status().state;
                            // Only ring the bell if we've been not-thinking for 300ms+ AND
                            // the original thinking period was real (> 1200ms).
                            if !thinking && view.mode.is_agent() {
                                if let Some(not_since) = view.not_thinking_since {
                                    if not_since.elapsed() >= std::time::Duration::from_millis(300)
                                    {
                                        // "Real" = the thinking spell itself lasted
                                        // > 1200ms (measure start→end, not start→now,
                                        // so the debounce delay doesn't skew it).
                                        let real = match (view.think_since, view.not_thinking_since)
                                        {
                                            (Some(start), Some(end)) => {
                                                end.duration_since(start)
                                                    > std::time::Duration::from_millis(1200)
                                            }
                                            _ => false,
                                        };
                                        if real && !view.bell {
                                            view.bell = true;
                                            // classify the finish while the
                                            // stop-state is still on screen
                                            view.bell_blocked = looks_blocked(&recent);
                                            // …and quote the wall while it is
                                            // still on screen too. A clean
                                            // finish matched nothing and stores
                                            // nothing: there is no line to show
                                            // and inventing one would be the
                                            // placeholder this surface refuses.
                                            view.bell_line =
                                                blocked_row(&recent).and_then(clip_evidence);
                                            view.bell_player.play();
                                            view.think_since = None;
                                            view.not_thinking_since = None;
                                            // the workspace decides whether this
                                            // becomes a system notification
                                            cx.emit(AgentDone);
                                            cx.notify();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // The rail's clock. Every signal the badge reads was just
                    // edge-detected above, so the lane is recomputed once here
                    // and an instant is written only when it CHANGES. This is
                    // the producer the plan said was missing: before it, age was
                    // not merely unexposed, it was unrecorded.
                    //
                    // **The first sighting of a pane stamps nothing.** We know
                    // what its lane IS, not when it became that, and writing a
                    // timestamp here would make every pane claim it changed the
                    // moment TD started — a number that reads as a measurement
                    // and is not one. `attention_since` stays None and the row
                    // draws a dash.
                    //
                    // Sits outside the scroll-settle gate on purpose: a bell
                    // acknowledged by focusing the pane changes the lane without
                    // anything on screen moving.
                    let badge_now = crate::agent_badge(
                        view.needs_input,
                        view.agent_thinking == Some(true),
                        view.bell,
                        view.bell && view.bell_blocked,
                    );
                    match view.last_rail_badge {
                        Some(prev) if prev != badge_now => {
                            view.attention_since = Some(Instant::now());
                            view.last_rail_badge = Some(badge_now);
                        }
                        None => view.last_rail_badge = Some(badge_now),
                        Some(_) => {}
                    }
                    // reap a finished bell clip so ffplay zombies don't pile up
                    view.bell_player.reap();
                    // debounced PTY resize: fire once the drag settles. The
                    // cell goes over in device pixels, as `sync_size` staged it.
                    if let Some((size, since)) = view.pending_pty {
                        let now = cx.background_executor().now();
                        if now.saturating_duration_since(since) >= housekeeping::RESIZE_SETTLE {
                            view.pending_pty = None;
                            view.grid = size.grid;
                            view.cell_px = size.cell_px;
                            view.session
                                .resize(size.grid, size.cell_px.0, size.cell_px.1);
                            cx.notify();
                        }
                    }
                    // Stay at frame-rate only while something is actually
                    // moving — CRT effects. Agent status uses the idle cadence.
                    // And never for a pane whose tab is not being shown: its
                    // frames are not drawn, so thirty a second is all cost
                    // (#964). The scans below still run at the idle cadence,
                    // which is what keeps its badge and its bell timely.
                    let hidden = !view.shown.load(std::sync::atomic::Ordering::Relaxed);
                    (
                        view.housekeeping_delay(cx.background_executor().now()),
                        hidden.then_some(view.hidden_generation),
                    )
                });
                // `this` is weak: once this pane's TerminalView is dropped (close
                // a pane / tab / window) the update errors — break so the ticker
                // ends instead of waking forever on a dead entity. Without this,
                // every closed pane leaks a permanent background loop and idle
                // CPU climbs over a session.
                let Ok((delay, hidden)) = delay else { break };
                if let Some(delay) = delay {
                    futures::select_biased! {
                        signal = housekeeping_wakes.next().fuse() => if signal.is_none() { break; },
                        _ = cx.background_executor().timer(delay).fuse() => {},
                    }
                } else if let Some(observed) = hidden {
                    // The pump wakes this only on the first output after parking.
                    // Register before checking the generation to cover an arrival
                    // between the previous grid read and this await.
                    let dirty = futures::future::poll_fn(|cx| {
                        hidden_wake.register(cx.waker());
                        if generation.load(std::sync::atomic::Ordering::Acquire) != observed {
                            std::task::Poll::Ready(())
                        } else {
                            std::task::Poll::Pending
                        }
                    });
                    futures::select_biased! {
                        signal = housekeeping_wakes.next().fuse() => if signal.is_none() { break; },
                        _ = dirty.fuse() => {
                            // The wake only starts the preview deadline. A hidden
                            // output chunk never runs housekeeping on arrival.
                            futures::select_biased! {
                                signal = housekeeping_wakes.next().fuse() => if signal.is_none() { break; },
                                _ = cx.background_executor().timer(OFFSCREEN_REFRESH).fuse() => {},
                            }
                        },
                    }
                } else if housekeeping_wakes.next().await.is_none() {
                    break;
                }
            }
        })
        .detach();

        let shown = session.screen_wakeups.clone();
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
            .unwrap_or(7);
        Self {
            focus_handle: cx.focus_handle(),
            session,
            pane_id,
            guard,
            superseded: false,
            team_member: false,
            agent_access: crate::threshing_floor::AgentAccess::Open,
            model_label: None,
            cache: None,
            keep_warm: None,
            keep_warm_note: None,
            seat: None,
            mark: None,
            scroll_mode: false,
            staged: restore.clone(),
            stands_in: false,
            waking: std::cell::Cell::new(false),
            title: DEFAULT_TITLE.into(),
            name: None,
            logo,
            launch_mark: restore.mark,
            dir_logo: None,
            tool_face: None,
            renaming: None,
            exited: false,
            grid,
            cell_w: 8.4,
            cell_h: 20.,
            scale: 1.0,
            scroll_accum: 0.,
            selecting: false,
            program_mouse: Default::default(),
            autoscroll: 0.,
            autoscroll_running: false,
            last_mouse: point(px(0.), px(0.)),
            pending_input: None,
            latency_log: std::env::var("TD_LATENCY").is_ok(),
            content_bounds: Arc::new(Mutex::new(None)),
            spawned: Instant::now(),
            fx: crt::Fx::new(seed),
            warp_k: (0., 0.),
            born: Instant::now(),
            paint_offset: 0,
            paint_inverted: false,
            paint_to_grid: None,
            // A terminal of our own is a shell because we just forked one and
            // watched it start — that is a reading. A terminal a host owns has
            // not been read by anything in this process, and saying `Shell`
            // there is inventing an answer that the attention queue then
            // silently acts on. The host's word arrives a line later at attach,
            // or at the next sweep; until one of those, this is the truth.
            mode: match pane_id {
                Some(_) => PaneMode::Unknown,
                None => PaneMode::Shell,
            },
            appearance: PaneTheme::default(),
            ctx_menu: None,
            ctx_menu_warm: false,
            bell: false,
            person_key_ms: std::cell::Cell::new(None),
            draft_images: RefCell::default(),
            turn_began_ms: None,
            needs_input: false,
            answered_on: None,
            attention_since: None,
            last_rail_badge: None,
            rail_state: crate::hud::AgentState::default(),
            bell_blocked: false,
            bell_line: None,
            needs_input_line: None,
            shown,
            hidden_generation: 0,
            #[cfg(test)]
            output_events: 0,
            housekeeping_wake: RefCell::new(housekeeping_wake),
            #[cfg(test)]
            housekeeping_ticks: 0,
            #[cfg(test)]
            foreground_polls: 0,
            offscreen_dirty: false,
            offscreen_flushed: Instant::now(),
            live_rows_memo: std::cell::RefCell::new(None),
            status_memo: std::cell::RefCell::new(None),
            skills_memo: crate::skills::Memo::default(),
            skills_identity: None,
            #[cfg(test)]
            status_parses: std::cell::Cell::new(0),
            styled_memo: std::cell::RefCell::new(None),
            grid_paint: cx.new(|_| grid_paint::GridPaint::default()),
            last_frame_ask: Instant::now(),
            frame_pending: false,
            deliverable: None,
            access_ask: None,
            handovers: crate::handover::Ledger::default(),
            linked: crate::handover::Ledger::default(),
            bell_player: crate::bell::BellPlayer::default(),
            hdr_overflow: None,
            copy_hint: None,
            wb_alt_hint: None,
            copy_flash: None,
            said: None,
            ask_outside: None,
            float: None,
            float_zones: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            doc_memo: std::cell::RefCell::new(None),
            wb_transcript: None,
            cut_memo: std::cell::RefCell::new(None),
            doc: None,
            doc_opened_by: None,
            notes_beside: (None, None),
            doc_rect: std::rc::Rc::new(std::cell::Cell::new(None)),
            doc_holding: false,
            was_focused: false,
            rest: crate::agentrest::PaneRest::new(Instant::now()),
            pending_pty: None,
            cell_px,
            last_scroll_offset: None,
            seeking: false,
            keys_pressed: 0,
            theme_cache: RefCell::new(None),
            mirror_doc: RefCell::new(None),
            read_history: RefCell::new(None),
            agent_thinking: None,
            last_screen_output: None,
            last_think_scan: Instant::now()
                .checked_sub(std::time::Duration::from_secs(1))
                .unwrap_or_else(Instant::now),
            being_read: false,
            lent: None,
            lent_clip: None,
            lent_to_read: false,
            note,
            peeled: None,
            note_hover: None,
            kbd_sel: None,
            pictures: Default::default(),
            think_since: None,
            not_thinking_since: None,
            tokens_banked: 0,
            turn_peak_tokens: 0,
            tok_was_working: false,
            bench: crate::workbench::Bench::new(),
            wb_compose: None,
            wb_put_away: None,
            wb_note: None,
            wb_slots: crate::benchdraw::Slots::default(),
            wb_quiet: 0,
            wb_state_since: None,
            wb_on_screen: true,
            wb_queued: Vec::new(),
            wb_delivered_ms: None,
            wb_paused_ms: None,
            wb_flash_until_ms: None,
            wb_zones: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            wb_drawn: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            wb_atoms: std::rc::Rc::new(std::cell::RefCell::new((Vec::new(), Vec::new()))),
            wb_regions: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            wb_sel: None,
            wb_press: None,
            wb_bench_rect: std::rc::Rc::new(std::cell::RefCell::new(None)),
            wb_pointer: crate::workbench::Pointer::Arrow,
            wb_hover: None,
            wb_key_focus: None,
            wb_draft_verb: None,
            wb_drop: false,
            wb_mirror: false,
            wb_live_q: None,
            wb_card_scroll: gpui::ScrollHandle::new(),
            wb_rail_scroll: gpui::ScrollHandle::new(),
            wb_card_at: None,
            wb_dial: None,
            wb_dial_options: Vec::new(),
            wb_dial_scroll: gpui::ScrollHandle::new(),
            wb_dial_sent: None,
            wb_asked: Vec::new(),
            wb_model: None,
            wb_running_model: None,
            wb_effort: None,
            wb_had_agent: false,
            wb_briefed: None,
            wb_typed_said: None,
            wb_channel: crate::channel::State::new(),
            wb_asked_by_hook: false,
            wb_woken: None,
            wb_sent: Vec::new(),
            wb_recall: None,
            wb_beacon: None,
            wb_conv: None,
            wb_conv_bond: crate::vitals::Bond::Guess,
            wb_unfiled: Vec::new(),
            wb_writer: None,
        }
    }

    /// Is the agent in this pane "thinking" right now? We scan the visible grid
    /// for the furniture Claude/Codex print while a turn runs — the footer's
    /// "esc to interrupt", or the spinner line above it.
    ///
    /// The rule itself is [`crate::hud::turn_on_screen`], which is
    /// also what the rail's parser asks. They were two lists until 2026-09-17,
    /// and they disagreed: the rail knew about "still thinking" and this did
    /// not. One ranking, or the tab badge and the rail argue about whether you
    /// are the bottleneck.
    ///
    /// Reads [`Self::live_rows`] — the LIVE bottom screen (Line(0)..screen_lines),
    /// NOT `renderable_content().display_iter`, which honours the display offset:
    /// when ▲ scrolls back to a human message the running agent's status block
    /// leaves the *viewport* and the scan falsely reads "done". The agent is
    /// still working at the buffer bottom, so detection must read the live screen
    /// regardless of how far the user has scrolled up.
    ///
    /// A screen that cannot settle it changes nothing: the answer stays what it
    /// last was. Taken as a stop, a message queued under the spinner would ring
    /// the finish bell in the middle of a turn.
    fn agent_is_thinking(&self) -> bool {
        if !self.mode.is_agent() {
            return false;
        }
        // The SAME rule the status line uses, over the LIVE screen rows
        // (`live_rows` reads the buffer bottom regardless of how far the
        // person has scrolled up — a running agent's spinner leaving the
        // viewport must not read as "done").
        match crate::hud::turn_on_screen(&self.live_rows()) {
            crate::hud::Turn::Running => true,
            crate::hud::Turn::Stopped => false,
            crate::hud::Turn::Unsure => self.agent_thinking == Some(true),
        }
    }

    /// Snapshot the live bottom screen as plain-text rows (top→bottom) — the same
    /// region [`TerminalView::agent_is_thinking`] scans. Feeds the HUD parser.
    ///
    /// Copied once per change and shared after (#964). Seventeen readers ask
    /// for this — the thinking check, the status line, the prompt watch, the
    /// bench — several of them on every tick of every pane's clock, and perf
    /// on Parker's window found the copy itself (`Term::row_into`, `live_rows`)
    /// taking about 30% of the main thread, nearly all of it re-reading screens
    /// that had not changed since the last read.
    fn live_rows(&self) -> std::rc::Rc<LiveRows> {
        let key = {
            let term = self.session.term.lock();
            (
                self.session.content_generation(),
                term.screen_lines(),
                term.columns(),
            )
        };
        if let Some((k, rows)) = self.live_rows_memo.borrow().as_ref() {
            if *k == key {
                return rows.clone();
            }
        }
        let rows = std::rc::Rc::new(self.read_live_rows());
        *self.live_rows_memo.borrow_mut() = Some((key, rows.clone()));
        rows
    }

    /// The copy [`Self::live_rows`] shares: every cell of the live screen.
    fn read_live_rows(&self) -> LiveRows {
        let term = self.session.term.lock();
        let grid = &*term;
        let rows = grid.screen_lines();
        let cols = grid.columns();
        let mut out = Vec::with_capacity(rows);
        let mut hints = Vec::new();
        for line in 0..rows as i32 {
            let row = grid.row(Line(line));
            if is_prompt_hint((0..cols).map(|col| &row[Column(col)])) {
                hints.push(out.len());
            }
            let mut s = String::with_capacity(cols);
            for col in 0..cols {
                let cell = &row[Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                s.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
            out.push(s);
        }
        LiveRows { rows: out, hints }
    }

    /// What the person last asked, off the live screen alone. Blank rows are
    /// kept, since one ends a message ([`crate::screenread::human_message`]),
    /// and an empty prompt with a hint in it reads as a blank row.
    fn asked_on_screen(&self, max_lines: usize) -> Vec<String> {
        let live = self.live_rows();
        let rows: Vec<&str> = live
            .iter()
            .enumerate()
            .map(|(i, r)| {
                if live.hints.contains(&i) {
                    ""
                } else {
                    r.as_str()
                }
            })
            .collect();
        crate::screenread::human_message(&rows, max_lines)
    }

    /// The last `n` non-blank rows of the live bottom screen, top→bottom — the
    /// agent's most recent output, for the dashboard card's mini "chat scroller".
    /// Trimmed of trailing whitespace; blank rows dropped so the feed stays dense.
    pub fn recent_lines(&self, n: usize) -> Vec<String> {
        let mut lines: Vec<String> = self
            .live_rows()
            .iter()
            .map(|r| r.trim_end().to_string())
            .filter(|r| !r.trim().is_empty())
            .collect();
        let start = lines.len().saturating_sub(n);
        lines.drain(..start);
        lines
    }

    /// The most recent USER prompt visible in this pane — its first line (marker
    /// stripped) plus any wrapped continuation, up to `max_lines`. Empty if none.
    /// Skips the empty live-input box: a prompt marker with no text, or with the
    /// agent's own dim hint in it ([`is_prompt_hint`]). Used by the
    /// agent-wall card so an IDLE agent shows what you last ASKED it instead of a
    /// blank input window.
    pub fn last_human_message(&self, max_lines: usize) -> Vec<String> {
        let term = self.session.term.lock();
        let grid = &*term;
        let cols = grid.columns();
        let screen = grid.screen_lines() as i32;
        // BOUNDED, where it used to be the whole history.
        //
        // This is no longer read at paint — it is a once-a-second latch (see
        // [`Self::latch_asked`]) — and a walk with no floor costs the length
        // of the scrollback every time it finds nothing, which is precisely
        // the case it is called in. A turn that is two thousand rows above the
        // bottom is not the turn being answered anyway.
        let hist = (grid.history_size() as i32).min(DEEP_ASK_ROWS);
        // Read a grid line by absolute index — NEGATIVE indices are SCROLLBACK, so
        // the prompt is found even when the agent's reply has scrolled it off the
        // visible screen (the whole point: an idle agent's last ask).
        let read = |line: i32| -> String {
            let row = grid.row(Line(line));
            if is_prompt_hint((0..cols).map(|col| &row[Column(col)])) {
                return String::new();
            }
            let mut s = String::with_capacity(cols);
            for col in 0..cols {
                let cell = &row[Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                s.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
            s.trim_end().to_string()
        };
        // The rule for which rows are a turn of theirs lives ONCE, in
        // `screenread`, because the pane's fast clock reads the same thing off
        // the screen alone ([`Self::asked_on_screen`]). Two walks would be two
        // answers to one question.
        let rows: Vec<String> = (-hist..screen).map(read).collect();
        crate::screenread::human_message(&rows, max_lines)
    }

    /// Remember the newest turn of the person's that this window has SEEN.
    ///
    /// The overview draws their own words above the reply to them, and it read
    /// them off the scrollback at every paint — so the block went blank the
    /// moment a long turn scrolled the message past the history, which is most
    /// of the time and is exactly when a person most wants to see what they
    /// asked. Parker: *"the user message prompt... not available because of
    /// scrollback limitation... TOTALLY unacceptable, this is EXACTLY
    /// important"*.
    ///
    /// Kept by whoever watched it rather than re-derived by whoever needs it.
    /// Called from two clocks with two windows — the screen at 120ms, the `deep`
    /// walk of the scrollback at one hertz — and an EMPTY read never overwrites a full one: not
    /// finding a message is not the same as there not being one, and this is
    /// the field where that difference is the whole feature.
    pub fn latch_asked(&mut self, deep: bool) {
        let seen = if deep {
            self.last_human_message(crate::screenread::ASKED_LINES)
        } else {
            self.asked_on_screen(crate::screenread::ASKED_LINES)
        };
        // Once the harness has handed this pane the person's exact words, a
        // screen reading of the same turn is the lesser record and never
        // overwrites them — see `channel_events`.
        if !seen.is_empty() && !self.wb_asked_by_hook {
            self.wb_asked = seen;
        }
    }

    /// What the person last said in this pane, as far as this window knows.
    ///
    /// Empty means nobody here watched them say anything — a pane adopted
    /// mid-conversation, or a turn that had already left the history. The
    /// block that draws this says so in those words rather than drawing
    /// nothing.
    pub fn asked_latched(&self) -> Vec<String> {
        self.wb_asked.clone()
    }

    /// What woke this pane's agent, when the newest turn was not the person's.
    ///
    /// `None` means they opened it themselves — the ordinary case, and the
    /// only one in which [`Self::asked_latched`] is a caption for the reply
    /// standing underneath it.
    pub fn woken_latched(&self) -> Option<crate::channel::Woken> {
        self.wb_woken.clone()
    }

    /// Parse this pane's live status line into an [`crate::hud::AgentStatus`] for
    /// the agent-wall HUD. Non-agent panes read Idle; an otherwise-idle agent with
    /// an unacknowledged finish bell is promoted to `Finished`.
    ///
    /// Parsed once per screen change and shared after (#1005). The sidebar's
    /// agent counter asks for every agent pane on every frame, and each parse
    /// lowercases and searches the whole screen: on Parker's window, with about
    /// thirty agent panes, string scanning was 11% of the main thread, nearly
    /// all of it on screens that had not changed. The bell is applied after the
    /// memo, because it changes without the screen changing.
    /// Whether an agent lives in this pane, awake or not. A sleeping agent's
    /// pane runs a shell, and a signalled one is on its way there, but the
    /// conversation is kept and wakes on its first prompt: it is not a pure
    /// shell, and the Threshing Floor must be able to seat it.
    pub(crate) fn hosts_agent(&self) -> bool {
        self.mode.is_agent()
            || self.rest.dormancy.asleep().is_some()
            || self.rest.stopping.is_some()
    }

    /// The sleep record behind this pane, when its agent is asleep or going.
    pub(crate) fn sleep_record(&self) -> Option<&crate::agentrest::Asleep> {
        self.rest
            .dormancy
            .asleep()
            .or(self.rest.stopping.as_ref().map(|s| &s.asleep))
    }

    /// The program in this pane. A sleeping agent's pane runs a shell, so it
    /// is named by its sleep record: the program it will wake as.
    pub(crate) fn program_label(&self) -> String {
        match self.sleep_record() {
            Some(a) => a.program.clone().unwrap_or_else(|| "AGENT".to_string()),
            None => self.mode.label().to_string(),
        }
    }

    pub fn agent_status(&self) -> crate::hud::AgentStatus {
        // The window's own word comes first: an asleep pane's screen is a shell,
        // and a resting one's is a frozen frame, so neither is the screen's call.
        if self.rest.dormancy.asleep().is_some() {
            return crate::hud::AgentStatus {
                state: crate::hud::AgentState::Asleep,
                ..Default::default()
            };
        }
        if !self.mode.is_agent() {
            return crate::hud::AgentStatus::default();
        }
        let rows = self.live_rows();
        let cached = match self.status_memo.borrow().as_ref() {
            Some((seen, st)) if std::rc::Rc::ptr_eq(seen, &rows) => Some(st.clone()),
            _ => None,
        };
        let mut st = cached.unwrap_or_else(|| {
            #[cfg(test)]
            self.status_parses.set(self.status_parses.get() + 1);
            let st = crate::hud::parse_status_line(&rows);
            *self.status_memo.borrow_mut() = Some((rows, st.clone()));
            st
        });
        st.state = crate::hud::with_bell(st.state, self.bell);
        // After the bell, so a latched bell cannot turn rest into a finish.
        if self.rest.dormancy.is_resting() {
            st.state = crate::hud::AgentState::Resting;
        }
        st
    }

    /// Whether this pane is on screen and held the keyboard focus when it
    /// last drew. A pane in a tab that is not shown stops drawing, so its
    /// last-drawn focus goes stale; it is not being looked at.
    pub fn focused_last_frame(&self) -> bool {
        self.was_focused && self.shown.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn skills_chip(
        &self,
        th: &Theme,
        sk: &crate::skin::Skin,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if !self.hosts_agent() {
            return None;
        }
        let ui = crate::lang::current().strings().ui;
        let info = &self.skills_memo.info;
        let glyph = match info.status {
            crate::skills::Status::Attached => "✓",
            crate::skills::Status::Partial => "~",
            crate::skills::Status::NotAttached => "×",
            crate::skills::Status::Unknown => "?",
        };
        Some(
            sk.chip(false)
                .id("pane-skills")
                .debug_selector(|| "pane-skills".into())
                .text_size(sk.text_px(9. * scale))
                .text_color(if info.status == crate::skills::Status::Unknown {
                    th.text.alpha(0.65)
                } else {
                    th.accent
                })
                .cursor_pointer()
                .whitespace_nowrap()
                .child(format!(
                    "{} {glyph}{}",
                    ui.skill_hdr,
                    if info.pending_restart { " *" } else { "" }
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, event: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        view.hdr_overflow = Some(event.position);
                        cx.notify();
                    }),
                )
                .into_any_element(),
        )
    }

    /// The RESTING or ASLEEP chip for the header, or nothing while awake.
    fn rest_chip(
        &self,
        th: &Theme,
        fg: Hsla,
        sk: &crate::skin::Skin,
        scale: f32,
    ) -> Option<gpui::Div> {
        let parts = crate::lang::current().strings().parts;
        let (glyph, word) = match &self.rest.dormancy {
            crate::agentrest::Dormancy::Awake => return None,
            crate::agentrest::Dormancy::Resting { since } => (
                '\u{f0594}',
                format!(
                    "{} · {}",
                    parts.hud_state_resting.to_uppercase(),
                    crate::agentrest::short_age(since.elapsed())
                ),
            ),
            crate::agentrest::Dormancy::Asleep(_) => {
                ('\u{f04b2}', parts.hud_state_asleep.to_uppercase())
            }
        };
        let tint = fg.alpha(0.85);
        Some(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(3. * scale))
                .px(px(5. * scale))
                .rounded(sk.rad(4.))
                .border_1()
                .border_color(tint.alpha(0.5))
                .text_color(tint)
                .text_size(sk.text_px(9.5 * scale))
                .child(
                    div()
                        .when_some(chrome_glyph_font(glyph, th), |d, family| {
                            d.font_family(family)
                        })
                        .child(glyph.to_string()),
                )
                .child(word),
        )
    }

    /// What this pane costs: everything its group holds in RAM and swap, or,
    /// while it rests, what is left in RAM and what went out. `unmeasured`
    /// where the group could not be made or read, never a smaller number.
    pub(crate) fn memory_label(&self) -> Option<String> {
        use crate::agentrest::short_bytes;
        let parts = crate::lang::current().strings().parts;
        let u = self.rest.usage;
        let text = match (self.rest.group.is_some(), u.resident) {
            (true, Some(ram)) if self.rest.dormancy.is_resting() => match u.swapped {
                Some(out) => format!(
                    "{} + {} {}",
                    short_bytes(ram),
                    short_bytes(out),
                    parts.pane_mem_out
                ),
                None => format!("{} + ?", short_bytes(ram)),
            },
            (true, Some(ram)) => match u.swapped {
                Some(out) => short_bytes(ram + out),
                None => format!("{} + ?", short_bytes(ram)),
            },
            (true, None) => parts.pane_mem_unmeasured.to_string(),
            (false, _) if self.rest.group_error.is_some() => parts.pane_mem_unmeasured.to_string(),
            // Not looked at yet: a blank, not a guess.
            (false, _) => return None,
        };
        Some(text)
    }

    fn memory_figure(&self, fg: Hsla, sk: &crate::skin::Skin, scale: f32) -> Option<gpui::Div> {
        let text = self.memory_label()?;
        Some(
            div()
                .flex_none()
                .text_color(fg.alpha(0.62))
                .text_size(sk.text_px(9.5 * scale))
                .child(text),
        )
    }

    /// An agent pane, or one whose agent is asleep. Asleep panes run a shell
    /// in the foreground, and anything that counts agents by mode alone would
    /// lose them.
    pub fn counts_as_agent(&self) -> bool {
        self.mode.is_agent() || self.rest.dormancy.asleep().is_some()
    }

    /// Tokens this agent has spent this session: banked completed turns plus the
    /// running peak of any turn in flight. Zero for non-agent panes.
    pub fn session_tokens(&self) -> u64 {
        self.tokens_banked.saturating_add(self.turn_peak_tokens)
    }

    /// What is being written on the bench, for a test.
    #[cfg(test)]
    pub(crate) fn fixture_draft(&self) -> Option<String> {
        self.wb_compose.as_ref().map(|l| l.text().to_string())
    }

    /// The visible screen as text, one line per row, for a window-level test
    /// that has to know what reached the program.
    #[cfg(test)]
    pub(crate) fn fixture_screen_text(&self) -> String {
        let (rows, _) = self.grid_snapshot();
        rows.iter()
            .map(|r| r.iter().collect::<String>().replace(FILLER, " "))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Give a window-level fixture the same reader cleanup as the pane harness.
    #[cfg(test)]
    pub(crate) fn fixture_shutdown(&self) -> impl FnOnce() + 'static {
        let notifier = self.session.notifier.clone();
        move || notifier.shutdown()
    }

    /// Should a working poll open a new live-turn via the spinner fallback?
    ///
    /// `live_is_none` alone (the pre-existing rule) is a LEVEL check, and a
    /// turn's own response surface can reach `Bench::apply` — retiring
    /// `self.live` — before the turn has actually finished: the agent can
    /// keep working after presenting it, e.g. to compose its closing reply.
    /// A level check reads that as a brand new turn beginning on the very
    /// next poll, opens a phantom `LiveTurn` for the tail end of the SAME
    /// turn, and then has nothing left to retire it, since the one response
    /// surface that turn will ever present already went by. The pane's
    /// screen was never wrong here — it was continuously working the whole
    /// time — only the `live()->None` reading was premature, and re-opening
    /// on a level rather than an EDGE turned that momentary staleness into a
    /// workbench stuck forever saying "no reply has landed" over a turn that
    /// answered minutes ago.
    ///
    /// Requiring `!was_working` — the idle→working edge, not merely `working`
    /// this poll — means a turn already in flight, however `self.live` reads,
    /// is never mistaken for a new one: the fallback only fires for a spinner
    /// that just started. `was_working` is `tok_was_working`, an edge bit
    /// already tracked for token-banking one poll away; callers of THIS
    /// function are responsible for resetting it on every path that can end
    /// an agent's tenancy in a pane (see `set_mode`'s `departed` branch) —
    /// a stale `true` surviving a departed agent silently disables this
    /// fallback for whichever agent starts in that pane next.
    fn should_open_a_new_turn(live_is_none: bool, was_working: bool) -> bool {
        live_is_none && !was_working
    }

    /// Drive HUD token accounting off the live status line: track the current
    /// turn's peak token count and, on the working→idle edge, bank it into the
    /// session total. Called (throttled) from the per-pane effects clock.
    fn accrue_tokens(&mut self) {
        if !self.mode.is_agent() {
            return;
        }
        let st = self.agent_status();
        let working = st.working();
        if working {
            // THE SPINNER STARTING IS A TURN BEGINNING, for every pane whose
            // harness has no hooks installed and for every turn typed at the
            // terminal face of a pane that does. It fills a gap and never
            // overwrites: where the channel already named the turn, that
            // record knows the words and the voice and this edge knows
            // neither. The latched message is offered as a headline because it
            // is the best this side has; the voice stays unknown, because a
            // screen cannot tell a person typing from a task notification
            // being pasted in. See `should_open_a_new_turn`'s own doc for why
            // this is gated on an edge rather than a level.
            if Self::should_open_a_new_turn(self.bench.live().is_none(), self.tok_was_working) {
                let headline = self.wb_asked.first().cloned();
                self.bench
                    .turn_seen_working(headline, crate::surfacefeed::now_ms());
            }
            if let Some(t) = st.turn_tokens {
                self.turn_peak_tokens = self.turn_peak_tokens.max(t);
            }
        } else if self.tok_was_working {
            self.tokens_banked = self.tokens_banked.saturating_add(self.turn_peak_tokens);
            self.turn_peak_tokens = 0;
        }
        self.tok_was_working = working;
    }

    /// Does this pane have an unacknowledged "agent finished" bell raised? Read by
    /// the workspace to badge the owning tab; cleared by [`Self::ack_bell`] on
    /// the focus-in edge (looking at the pane is the acknowledgement).
    pub fn has_bell(&self) -> bool {
        self.bell
    }

    /// Is the agent in this pane actively working RIGHT NOW? Reads the cached
    /// thinking state the 120ms effects-clock scan maintains — the same signal
    /// that arms the bell edge — so the mother-bar 🤖
    /// pulse can ask every frame for free. Flips are announced via
    /// [`AgentWorkingChanged`].
    /// This pane's screen rect as it was last painted, in window coordinates.
    /// The workspace reads it on the way OUT — a closing pane has to leave its
    /// stage behind, because by the time the shutdown plays the pane is gone.
    pub fn screen_rect(&self) -> Option<Bounds<Pixels>> {
        *self.content_bounds.lock().unwrap()
    }

    pub fn agent_working(&self) -> bool {
        self.mode.is_agent() && self.agent_thinking == Some(true)
    }

    /// Is the agent stopped WAITING ON A HUMAN right now (picker / permission
    /// prompt on screen)? Cached by the same 120ms scan; live, never latched.
    pub fn needs_input(&self) -> bool {
        self.needs_input
    }

    /// Did the latched finish classify as BLOCKED (an error banner was on
    /// screen at ring time)? Only meaningful while [`Self::has_bell`] is true.
    pub fn bell_blocked(&self) -> bool {
        self.bell && self.bell_blocked
    }

    /// The pictures on this pane's screen, as elements to lay over the grid:
    /// those under the text (a negative z), then those over it.
    ///
    /// Positioned in the grid's own cells: the core reports each picture's
    /// cell and its size in device pixels, and this converts with the ratio
    /// between the cell the pane lays out and the cell it told the core.
    /// Nothing is drawn while the rows are permuted (the anchor-to-top
    /// inverted read) or in crawl, where a picture would have no one cell to
    /// sit in; the pictures are still held and come back with the plain read.
    fn picture_elements(
        &mut self,
        pad: (f32, f32),
        crawl: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Vec<gpui::AnyElement>, Vec<gpui::AnyElement>) {
        let (cell_px_w, cell_px_h) = self.cell_px;
        let placed = if crawl || self.paint_inverted || cell_px_w == 0 || cell_px_h == 0 {
            Vec::new()
        } else {
            // Read under the terminal's lock; convert after letting it go. The
            // lock is the read loop's too, and turning a large picture into a
            // texture takes long enough to hold up the program's output.
            let wanted: Vec<_> = {
                let term = self.session.term.lock();
                let mut fetched = std::collections::HashSet::new();
                term.pictures()
                    .into_iter()
                    .map(|picture| {
                        let key = (picture.key, picture.crop.map(f32::to_bits));
                        let data = (!self.pictures.contains_key(&key) && fetched.insert(key))
                            .then(|| term.picture_data(picture.key))
                            .flatten();
                        (key, picture, data)
                    })
                    .collect()
            };
            let mut placed = Vec::with_capacity(wanted.len());
            for (key, picture, data) in wanted {
                let texture = match self.pictures.get(&key) {
                    Some(texture) => texture.clone(),
                    None => {
                        let Some(texture) =
                            data.and_then(|data| picture_texture(data, picture.crop))
                        else {
                            continue;
                        };
                        self.pictures.insert(key, texture.clone());
                        texture
                    }
                };
                placed.push((key, picture, texture));
            }
            placed
        };
        // A texture whose picture has left the screen goes now, not later.
        let gone: Vec<_> = self
            .pictures
            .keys()
            .filter(|key| !placed.iter().any(|(k, ..)| k == *key))
            .copied()
            .collect();
        for key in gone {
            if let Some(texture) = self.pictures.remove(&key) {
                cx.drop_image(texture, Some(window));
            }
        }
        let (sx, sy) = (
            self.cell_w / cell_px_w.max(1) as f32,
            self.cell_h / cell_px_h.max(1) as f32,
        );
        let (mut under, mut over) = (Vec::new(), Vec::new());
        for (_, picture, texture) in placed {
            let row = picture.line + self.paint_offset as i32;
            let left = pad.0 + picture.column as f32 * self.cell_w + picture.offset.0 * sx;
            let top = pad.1 + row as f32 * self.cell_h + picture.offset.1 * sy;
            let el = gpui::img(gpui::ImageSource::Render(texture))
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(picture.size.0 * sx))
                .h(px(picture.size.1 * sy))
                .into_any_element();
            if picture.z < 0 {
                under.push(el);
            } else {
                over.push(el);
            }
        }
        (under, over)
    }

    /// Forget every picture this pane holds — the textures here and the images
    /// in the core. Called when its tab stops being shown.
    pub fn forget_pictures(&mut self, cx: &mut Context<Self>) {
        self.grid_paint.update(cx, |v, _| v.clear_afterglow());
        let held = {
            let mut term = self.session.term.lock();
            let held = term.pictures().len();
            term.forget_pictures();
            held
        };
        let textures = self.pictures.len();
        for (_, texture) in self.pictures.drain() {
            cx.drop_image(texture, None);
        }
        // What a hidden tab let go of, for a window being checked by script:
        // there is no pointer to switch tabs with there, and no other way to
        // see that a picture went.
        if std::env::var_os("TD_PICTUREDEBUG").is_some() && (held > 0 || textures > 0) {
            eprintln!("[pictures] hidden: forgot {held} picture(s), dropped {textures} texture(s)");
        }
    }

    /// Ask for a frame for something that changed on this pane's screen —
    /// now if the pane is shown, otherwise at most every [`OFFSCREEN_REFRESH`].
    ///
    /// The workspace reads every pane while it draws (tab badges, the rail),
    /// so gpui redraws the WHOLE window whenever any pane notifies, shown or
    /// not. Twenty-five agents' spinners in tabs nobody was looking at kept one
    /// core busy redrawing the tab somebody was (#964). Edges — a mode change,
    /// a bell, an agent starting or stopping — still notify at once from their
    /// own sites; only the stream of screen updates waits.
    ///
    /// A shown pane asks for at most one frame per [`OUTPUT_FRAME_GAP`]: a
    /// frame redraws the whole window, and an agent streaming into the tab
    /// being watched asked for every one the panel could show. What arrives
    /// inside the gap is drawn when it ends, so nothing is lost and nothing
    /// waits longer than one gap. Output answering a keystroke does not come
    /// through here — see [`Self::frame_now`].
    pub(crate) fn repaint(&mut self, cx: &mut Context<Self>) {
        if !self.shown.load(std::sync::atomic::Ordering::Relaxed) {
            self.offscreen_dirty = true;
            return;
        }
        let wait = match frame_ask(self.last_frame_ask.elapsed(), self.frame_pending) {
            FrameAsk::Now => {
                self.frame_now(cx);
                return;
            }
            FrameAsk::AlreadyScheduled => return,
            FrameAsk::After(wait) => wait,
        };
        self.frame_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |view: &mut TerminalView, cx| {
                if view.frame_pending {
                    view.frame_now(cx);
                }
            });
        })
        .detach();
    }

    /// Ask for a frame now, and start the next [`OUTPUT_FRAME_GAP`] from here.
    fn frame_now(&mut self, cx: &mut Context<Self>) {
        self.frame_pending = false;
        self.last_frame_ask = Instant::now();
        cx.notify();
    }

    /// The hidden half of [`Self::repaint`]: draw what changed while hidden,
    /// once [`OFFSCREEN_REFRESH`] has passed. Called by the pane's own clock.
    fn flush_offscreen(&mut self, cx: &mut Context<Self>) {
        if !self.shown.load(std::sync::atomic::Ordering::Relaxed) {
            let generation = self.session.content_generation();
            if generation != self.hidden_generation {
                self.hidden_generation = generation;
                self.offscreen_dirty = true;
            }
        }
        if self.offscreen_dirty && self.offscreen_flushed.elapsed() >= OFFSCREEN_REFRESH {
            self.offscreen_dirty = false;
            self.offscreen_flushed = Instant::now();
            cx.notify();
        }
    }

    fn handle_term_event(&mut self, event: TermEvent, cx: &mut Context<Self>) -> bool {
        match event {
            TermEvent::Wakeup => {
                let was_quiet = !self.fx_recent();
                self.last_screen_output = Some(Instant::now());
                if was_quiet {
                    self.wake_housekeeping();
                }
                #[cfg(test)]
                {
                    self.output_events += 1;
                }
                let typed = self.pending_input.take();
                if let Some(t) = typed {
                    if self.latency_log {
                        eprintln!("td_latency_us={}", t.elapsed().as_micros());
                    }
                }
                // The echo of a keystroke is drawn at once — typing is the one
                // thing a person feels a frame late. Everything else streams
                // through the capped path.
                if typed.is_some() && self.shown.load(std::sync::atomic::Ordering::Relaxed) {
                    self.frame_now(cx);
                } else {
                    self.repaint(cx);
                }
            }
            TermEvent::PtyWrite(text) => self.session.notifier.notify(text.into_bytes()),
            // A program asking for the text area in pixels (`CSI 14 t`). Only a
            // terminal this window owns gets here: on a replica the host has
            // answered and `term::EventProxy` swallows the question. `CSI 16 t`
            // is not heard at all in a window-owned pane — vte drops it, and the
            // scanner that hears it runs in the host's tee.
            TermEvent::TextAreaSizeRequest(format) => self
                .session
                .notifier
                .notify(format(self.pty_window_size()).into_bytes()),
            // A program asking what colour something is drawn in: the
            // background most often, to choose light or dark styling. Codex
            // asks for the foreground and the background as it starts, and
            // waits 100 ms for replies that never came.
            //
            // Answered HERE in both modes, which is why a replica forwards
            // this question instead of swallowing it. The host has no theme
            // and answers nothing; this pane is the one place that knows the
            // colours it draws. The reply goes back through the notifier the
            // way a hosted pane's keystrokes do, so no host has to be
            // restarted for it.
            TermEvent::ColorRequest(index, format) => {
                if let Some(c) = asked_colour(index, &self.resolved_theme(cx)) {
                    self.session.notifier.notify(format(rgb8(c)).into_bytes());
                }
            }
            TermEvent::Title(title) => {
                // A terminal reset reports an empty title, and so does a program
                // that takes its own away. Neither names the pane (#1616).
                self.title = if title.trim().is_empty() {
                    DEFAULT_TITLE.into()
                } else {
                    title
                };
                cx.notify();
            }
            // The core reports a reset as an empty title, so this arm is for one that
            // says so outright.
            TermEvent::ResetTitle => {
                self.title = DEFAULT_TITLE.into();
                cx.notify();
            }
            // An agent rang the bell — raise the alert and play this pane's sound.
            // Gated to agent (claude/codex) panes: the card literally reads "agent
            // finished", so a plain shell BEL (e.g. readline's "cannot perform that
            // action" beep on a failed tab-complete) must NOT trigger it.
            //
            // A BEL is an ACCELERATOR for a finish, never an independent trigger.
            // This arm used to take every bell byte as a completed turn, carrying
            // none of the guards the thinking-scan path below has — no real-spell
            // test, no debounce, no scroll-settle gate — so two ordinary things
            // both rang it falsely:
            //
            //   - a TUI beeping mid-turn (scrolling past the end of its own
            //     history is the one that gets hit), and
            //   - a NEW window, where restoring the session replays each resumed
            //     agent's transcript and with it every bell that transcript
            //     already contains, so opening a window announced a burst of
            //     completions for turns that finished hours ago.
            //
            // Two conditions, one for each. `think_since` is Some only while a
            // turn has STARTED in this pane and not yet produced a finish (it is
            // set when the spinner appears and cleared when a finish rings), so
            // it is exactly "there is an outstanding turn to complete" — a
            // freshly restored pane has none, and a replayed bell is ignored. And
            // if the spinner is still on the LIVE bottom screen the agent is
            // demonstrably working, so the beep is UI noise. It also drops a
            // duplicate bell arriving after a finish already rang.
            //
            // Suppressing a REAL bell costs nothing: the 120ms scan rings the
            // same finish ~300ms later through the debounced path, so the failure
            // mode is a slightly later notification rather than a lost one. That
            // asymmetry is the whole argument — a false finish interrupts Parker,
            // clears the tab's badge, and lies about an agent that is still going.
            TermEvent::Bell
                if self.mode.is_agent()
                    && self.think_since.is_some()
                    && !self.agent_is_thinking() =>
            {
                self.bell = true;
                self.bell_blocked = looks_blocked(&self.recent_lines(14));
                self.bell_player.play();
                cx.emit(AgentDone);
                cx.notify();
            }
            TermEvent::Exit | TermEvent::ChildExit(_) => {
                // A stream that closes reports it more than once, and the
                // reports are not atomic with the frame that asks the host what
                // the first one meant. A pane already known to be held — its
                // terminal still running, shown elsewhere or behind a dropped
                // link — stays held: taking a late report as a fresh ending
                // would reap a pane whose work never stopped, and with it the
                // last tab and the window.
                if !self.superseded {
                    self.exited = true;
                }
                cx.notify();
                return false;
            }
            _ => {}
        }
        true
    }

    /// Measure the real cell metrics from the active theme, fit grid to window.
    /// Fit the PTY grid to the measured content area. The terminal's own text
    /// size is fixed (the global scrubber now sizes the menu bar, not the grid),
    /// so this always measures at the theme's native cell/font metrics.
    fn sync_size(&mut self, th: &Theme, window: &mut Window, now: Instant) {
        // The row pitch gpui actually draws, not the theme's number. Every row
        // is a div of this height, and gpui rounds an authored height to whole
        // device pixels before layout; at a fractional cell and a scale like
        // 1.6 each row lands a fraction of a pixel lower than `row × cell_h`
        // says. Everything that turns a row into a position — the click's
        // hit-test, the Alt chip's box, where a floating document opens, the
        // grid fit — reads `cell_h`, so it has to be the laid-out value, or
        // they drift up from the text by half a row by the bottom of a tall pane.
        self.scale = window.scale_factor();
        self.cell_h = laid_out_length(th.cell_h, self.scale);
        // The face alone: resolving a font that carries the fallback chain is
        // what loads every family in it, and 'M' is the primary's own glyph.
        let font = grid_face(th, FontWeight::NORMAL);
        if let Ok(w) = window.text_system().advance(
            window.text_system().resolve_font(&font),
            px(th.font_size),
            'M',
        ) {
            if f32::from(w.width) > 1.0 {
                self.cell_w = f32::from(w.width);
            }
        }
        // Fit the grid to the tube minus its (curvature-aware) frame, so the
        // padding and the row/col count never disagree. `th` gives the exact warp
        // for this frame — no dependence on `self.warp_k`'s render-time update.
        let (k1, k2) = theme::warp_coeffs(th.warp);
        let stored = *self.content_bounds.lock().unwrap();
        let (tube_w, tube_h) = match stored {
            Some(b) => (f32::from(b.size.width), f32::from(b.size.height)),
            None => {
                let viewport = window.viewport_size();
                (
                    f32::from(viewport.width),
                    f32::from(viewport.height) - HEADER_H,
                )
            }
        };
        let (pad_x, pad_y) = grid_pad_drawn(tube_w, tube_h, k1, k2, self.scale);
        let (avail_w, avail_h) = (tube_w - pad_x * 2., tube_h - pad_y * 2.);
        let cols = ((avail_w / self.cell_w).floor() as usize).max(10);
        let rows = ((avail_h / self.cell_h).floor() as usize).max(3);
        // The cell in device pixels: what a program drawing an image into this
        // terminal actually has, and what `14 t` and `16 t` report. The scale
        // is read here because this runs with the window every frame, and the
        // resize ticker that applies it has none.
        let target = PtySize {
            grid: term::GridSize { cols, rows },
            cell_px: crate::ptyscan::device_cell(self.cell_w, self.cell_h, window.scale_factor()),
        };
        self.stage_pty_size(target, now);
    }

    /// The size this pane's pseudoterminal was last told, in the shape a size
    /// question's formatter takes. It is the kernel's winsize, so an answer
    /// built from it agrees with what `TIOCGWINSZ` says.
    fn pty_window_size(&self) -> WindowSize {
        WindowSize {
            num_lines: self.grid.rows as u16,
            num_cols: self.grid.cols as u16,
            cell_width: self.cell_px.0,
            cell_height: self.cell_px.1,
        }
    }

    /// Window-space anchor for a keyboard-opened header menu (theme/display):
    /// the pane's top-right, level with the header icons, so a Ctrl+Shift+G/D
    /// chord opens the tray in the same spot the icon click would. Falls back to
    /// the top-left header line before the first layout caches the bounds.
    fn header_anchor(&self) -> gpui::Point<Pixels> {
        match *self.content_bounds.lock().unwrap() {
            Some(b) => point(b.origin.x + b.size.width, b.origin.y),
            None => point(px(0.), px(HEADER_H)),
        }
    }

    /// Map a screen point to a viewport cell (row, col in 0..rows/cols) plus the
    /// side of the cell, inverting the tube's barrel warp so hit-testing follows
    /// the curved glass. Shared by selection (`cell_at`) and link hit-testing.
    fn viewport_cell(&self, pos: gpui::Point<Pixels>) -> (usize, usize, Side) {
        let bounds = *self.content_bounds.lock().unwrap();
        let (bx, by, bw, bh) = match bounds {
            Some(b) => (
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.size.width).max(1.),
                f32::from(b.size.height).max(1.),
            ),
            None => (0., HEADER_H, 1000., 1000.),
        };
        // Normalise the click into rect-local [0,1], apply the SAME barrel map
        // the shader gathers with, then convert content-local back to a cell.
        let (k1, k2) = self.warp_k;
        let (lx, ly) = warp_screen_to_content(
            (f32::from(pos.x) - bx) / bw,
            (f32::from(pos.y) - by) / bh,
            k1,
            k2,
        );
        // Same frame the renderer laid the grid into, so a click maps to the
        // cell shown under it (the grid starts at pad_x/pad_y inside the tube).
        let (pad_x, pad_y) = grid_pad_drawn(bw, bh, k1, k2, self.scale);
        let fx = (lx * bw - pad_x) / self.cell_w;
        let y = ((ly * bh - pad_y) / self.cell_h).max(0.) as usize;
        let col = (fx.max(0.) as usize).min(self.grid.cols.saturating_sub(1));
        let row = y.min(self.grid.rows.saturating_sub(1));
        if std::env::var("TD_HITDEBUG").is_ok() {
            // Fractional row/col BEFORE flooring: a value landing near .0 (a cell
            // boundary) is where an off-by-one shows up. Click a KNOWN link row and
            // compare `frac=rN.NN` to its visual row: a consistent offset at the
            // bottom of tall panes means the grid is painted off from where the
            // hit-test models it (a placement delta), not a warp-coefficient delta.
            let frac_row = (ly * bh - pad_y) / self.cell_h;
            let frac_col = (lx * bw - pad_x) / self.cell_w;
            eprintln!(
                "hit pos=({:.0},{:.0}) rect=({:.0},{:.0},{:.0},{:.0}) k={:?} local=({:.3},{:.3}) frac=(r{frac_row:.2},c{frac_col:.2}) cell=(r{row},c{col}) cellhw=({:.1},{:.1}) pad=({:.1},{:.1}) rows={}",
                f32::from(pos.x),
                f32::from(pos.y),
                bx,
                by,
                bw,
                bh,
                self.warp_k,
                lx,
                ly,
                self.cell_w,
                self.cell_h,
                pad_x,
                pad_y,
                self.grid.rows,
            );
        }
        let side = if fx.fract() < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        (row, col, side)
    }

    /// Invert the per-frame paint transform: a PAINTED/visual viewport row `p`
    /// (what `viewport_cell` returns) → the GRID viewport row `g` the renderer
    /// drew there. The render either bottom-anchored (`g = p - offset`, incl.
    /// crawl) or, in anchor-to-top inverted mode, bottom-anchored THEN reversed
    /// (`g = (rows-1 - p) - offset`). Clamped to `0..rows-1`. With the default
    /// `paint_offset == 0 && !paint_inverted`, this is the identity (`g == p`),
    /// so the un-anchored path is byte-identical to before.
    fn paint_row_to_grid_row(&self, p: usize) -> usize {
        if let Some(perm) = &self.paint_to_grid {
            return perm
                .get(p)
                .copied()
                .unwrap_or(0)
                .min(self.grid.rows.saturating_sub(1));
        }
        paint_row_to_grid_row_impl(p, self.grid.rows, self.paint_offset, self.paint_inverted)
    }

    /// Per-row WRAPLINE flags in grid viewport order: `wraps[r]` ⇒ grid row `r`
    /// soft-wraps into `r+1`. Lets the wrap-aware inverted read keep a wrapped
    /// logical line grouped. Cheap: one term lock + a `display_iter` pass.
    fn row_wraps(&self) -> Vec<bool> {
        let term = self.session.term.lock();
        let content = term.renderable_content();
        let display_offset = content.display_offset;
        let rows = self.grid.rows;
        let mut wraps = vec![false; rows];
        for indexed in content.display_iter {
            let r = indexed.point.line.0 + display_offset as i32;
            if r < 0 || r as usize >= rows {
                continue;
            }
            if indexed.cell.flags.contains(Flags::WRAPLINE) {
                wraps[r as usize] = true;
            }
        }
        wraps
    }

    fn cell_at(&self, pos: gpui::Point<Pixels>, display_offset: usize) -> (TermPoint, Side) {
        let (row, col, side) = self.viewport_cell(pos);
        let row = self.paint_row_to_grid_row(row);
        (
            viewport_to_point(
                display_offset,
                TermPoint::new(Line(row as i32), Column(col)),
            ),
            side,
        )
    }

    /// Resolve the Alt chip for a pointer position: what an Alt+click there
    /// would do, and the painted rows to frame. See [`alt_hint`] for the rule.
    ///
    /// `doc` is the document under the pointer when a bare Alt is held — the
    /// caller resolves it, because the click needs it anyway and Ctrl+Alt must
    /// not offer "open here" for a click that will not open here. `None`
    /// whenever nothing should be offered: off the terminal face, over the
    /// floating square (a press there is the square's), or on nothing.
    /// Callers gate on Alt being held.
    fn alt_hint_at(
        &self,
        pos: gpui::Point<Pixels>,
        doc: Option<crate::docopen::DocTarget>,
    ) -> Option<CopyHint> {
        if self.bench.face() != crate::workbench::Face::Terminal {
            return None;
        }
        if self.float_hit(pos).is_some() {
            return None;
        }
        // Alt-screen apps (vim, htop) lay their rows out as a canvas, not as
        // flowed text, so "rejoin what the width broke" means nothing there.
        // An agent drawing fullscreen is on the alternate screen too — Claude
        // Code with `"tui": "fullscreen"` always is — but what it draws is a
        // conversation, flowed behind a margin, and its commands copy as they
        // do on the normal screen. Treating it as a canvas switched the chip
        // off in every Claude pane the day that setting went on.
        let alt_screen = !self.mode.is_agent()
            && self
                .session
                .term
                .lock()
                .mode()
                .contains(TermMode::ALT_SCREEN);
        let (prow, _, _) = self.viewport_cell(pos);
        // A drag-selection owns the pointer, so no line is offered for a copy
        // while there is one — a document under the pointer still is, since
        // Alt+click opens it whatever is selected.
        let line = if alt_screen || self.selecting || self.has_selection() {
            None
        } else {
            let grow = self.paint_row_to_grid_row(prow);
            self.grid_logical_lines()
                .into_iter()
                .find(|l| l.first <= grow && grow <= l.last)
        };
        // A document's frame takes in every row its path was broken across. The
        // copy reflow keeps a Claude reply's indented rows apart, so the logical
        // line alone would frame one half of the path the click is about to open.
        let rows = line.as_ref().map(|line| {
            let link = doc
                .as_ref()
                .and_then(|_| self.link_span_under(pos))
                .map_or((line.first, line.last), |(_, a, b)| (a, b));
            (line.first.min(link.0), line.last.max(link.1))
        });
        // Map the GRID span back to painted rows. The paint transform can be an
        // arbitrary permutation (anchor-to-top reverses in groups), so invert it
        // by scanning every row rather than assuming the identity mapping.
        let span = line.as_ref().zip(rows).and_then(|(line, (first, last))| {
            let painted: Vec<usize> = (0..self.grid.rows)
                .filter(|p| {
                    let g = self.paint_row_to_grid_row(*p);
                    first <= g && g <= last
                })
                .collect();
            Some((line.text.as_str(), *painted.first()?, *painted.last()?))
        });
        alt_hint(alt_screen, prow, span, doc)
    }

    /// Read the whole visible grid as characters plus per-row soft-wrap flags,
    /// both in grid-viewport order. One term lock, one `display_iter` pass.
    ///
    /// Rows are space-padded to the full column count — that is what
    /// [`wrapped_link_candidates`] wants, since a row filled to its last cell is
    /// how it tells a broken token. Anything doing width arithmetic (the copy
    /// reflow) must trim the padding first; see [`grid_logical_lines`].
    fn grid_snapshot(&self) -> (Vec<Vec<char>>, Vec<bool>) {
        let term = self.session.term.lock();
        let content = term.renderable_content();
        let display_offset = content.display_offset;
        let cols = self.grid.cols;
        let rows = self.grid.rows;
        let mut grid: Vec<Vec<char>> = vec![vec![' '; cols]; rows];
        let mut wraps: Vec<bool> = vec![false; rows];
        for indexed in content.display_iter {
            let r = indexed.point.line.0 + display_offset as i32;
            if r < 0 || r as usize >= rows {
                continue;
            }
            let r = r as usize;
            if indexed.cell.flags.contains(Flags::WRAPLINE) {
                wraps[r] = true;
            }
            let c = indexed.point.column.0;
            if c < cols {
                grid[r][c] = cell_letter(&indexed.cell);
            }
        }
        (grid, wraps)
    }

    /// The visible grid reconstructed into logical lines, each carrying the grid
    /// rows it spans. Trailing padding is trimmed per row FIRST — without that
    /// every row reads as full-width to `wrap_join`'s width test and the whole
    /// screen glues into a single line.
    ///
    /// A row the terminal soft-wrapped keeps its padding, because it has none: it
    /// reached the last column, and a space there is part of the line. Its
    /// flag goes along, so the reflow joins it exactly instead of guessing.
    fn grid_logical_lines(&self) -> Vec<LogicalLine> {
        let count = self.grid.rows;
        let mut rows = vec![String::new(); count];
        let mut wraps = vec![false; count];
        {
            let term = self.session.term.lock();
            let content = term.renderable_content();
            let display_offset = content.display_offset as i32;
            for indexed in content.display_iter {
                let row = usize::try_from(indexed.point.line.0 + display_offset);
                if let Some(row) = row.ok().filter(|row| *row < count) {
                    push_cell(&mut rows[row], &indexed.cell);
                    wraps[row] |= indexed.cell.flags.contains(Flags::WRAPLINE);
                }
            }
        }
        for (i, row) in rows.iter_mut().enumerate() {
            if !wraps[i] || i + 1 == count {
                row.truncate(row.trim_end().len());
            }
        }
        let borrowed: Vec<&str> = rows.iter().map(String::as_str).collect();
        reflow_rows(&borrowed, &wraps, self.grid.cols)
    }

    fn link_under(&self, pos: gpui::Point<Pixels>) -> Option<String> {
        self.link_span_under(pos).map(|(target, _, _)| target)
    }

    /// What a click at `pos` opens, and the grid rows its link covers. A path
    /// is resolved against the pane's cwd; see [`pick_link`] for which of the
    /// readings of a broken link is taken.
    ///
    /// A link the agent cut short with `…` is answered whole, or, when nothing
    /// says what it was, as it stands: still ending in its `…`, which
    /// [`crate::cutlink::is_cut`] tells a caller not to open.
    fn link_span_under(&self, pos: gpui::Point<Pixels>) -> Option<(String, usize, usize)> {
        let cwd = self.runtime().cwd;
        if let Some((cut, row)) = self.cut_link_under(pos) {
            return Some((cut, row, row));
        }
        pick_link(&self.link_readings_under(pos), cwd.as_deref(), |p| {
            std::path::Path::new(p).exists()
        })
    }

    /// The cut link under the pointer and the grid row it is on: the whole
    /// link where the terminal or the agent's transcript has it, else the text
    /// on the screen. `None` when the pointer is on no cut link, and for a
    /// bare cut path nothing completes, which is no more a link than any other
    /// path that is not there.
    fn cut_link_under(&self, pos: gpui::Point<Pixels>) -> Option<(String, usize)> {
        let (vrow, vcol, _) = self.viewport_cell(pos);
        let vrow = self.paint_row_to_grid_row(vrow);
        let (grid, _) = self.grid_snapshot();
        let (rows, at) = crate::cutlink::cut_rows(&grid, vrow, vcol)?;
        let prefix = rows[at].prefix.as_str();
        let drawn = format!("{prefix}…");
        // The program may have put the whole link behind the text it cut:
        // Claude Code does for a web address.
        let behind = {
            let term = self.session.term.lock();
            let line = Line(vrow as i32 - term.display_offset() as i32);
            term.hyperlink(TermPoint::new(line, Column(vcol)))
                .map(|l| l.uri().to_string())
        };
        if let Some(uri) = behind {
            // Any other target is the hyperlink rule's, which has its own
            // answer for text that does not match what is behind it.
            return uri.starts_with(prefix).then_some((uri, vrow));
        }
        // A name can end in `…` honestly, and the disk says when one does.
        if reveal_target(&drawn).is_some_and(|p| std::path::Path::new(&p).exists()) {
            return None;
        }
        let whole = self.whole_link(&rows, at);
        // Text below a cut link that no link holds may be any other words.
        if whole.is_none() && (rows[at].on_piece || !drawn.contains("://")) {
            return None;
        }
        Some((whole.unwrap_or(drawn), vrow))
    }

    /// The link a cut row was cut from, out of this pane's transcript.
    fn whole_link(&self, rows: &[crate::cutlink::CutRow], at: usize) -> Option<String> {
        let path = self.wb_transcript.as_deref()?;
        let meta = std::fs::metadata(path).ok()?;
        let key = (rows.to_vec(), at, meta.len(), meta.modified().ok());
        if let Some((seen, whole)) = self.cut_memo.borrow().as_ref() {
            if *seen == key {
                return whole.clone();
            }
        }
        let body = crate::mcp_tail::read_tail_public(path)?;
        let whole = crate::cutlink::whole(rows, at, &crate::cutlink::replies(&body));
        *self.cut_memo.borrow_mut() = Some((key, whole.clone()));
        whole
    }

    /// The window bound this pane's agent to its transcript.
    pub(crate) fn set_transcript(&mut self, path: &std::path::Path) {
        if self.wb_transcript.as_deref() != Some(path) {
            self.wb_transcript = Some(path.to_path_buf());
            self.cut_memo.take();
        }
    }

    /// The URL or path token under the pointer, as the grid spells it, before
    /// a path is resolved against the pane's cwd and checked on disk. Kept
    /// apart from [`Self::link_under`] so the `[doc-hit]` trace can tell a
    /// click on no token from a click on a path that did not resolve.
    fn link_token_under(&self, pos: gpui::Point<Pixels>) -> Option<Link> {
        self.link_readings_under(pos)
            .into_iter()
            .next()
            .map(|c| c.link)
    }

    /// What an Alt+click at `pos` shows in the right-bar flyout: a GitHub
    /// pull request by its address, or a code file on this disk, at the line
    /// a `path:line` names. The resolved link is asked first; then the bare
    /// token, because `src/main.rs:120` is not a link to [`link_of_token`]
    /// (a colon there reads as a host and port) but is exactly what a
    /// compiler or an agent prints.
    fn side_target_under(&self, pos: gpui::Point<Pixels>) -> Option<crate::flyout_view::SideOpen> {
        let cwd = self.runtime().cwd;
        if let Some(l) = self.link_under(pos) {
            if crate::cutlink::is_cut(&l) {
                return None;
            }
            if let Some(open) = crate::flyout_view::side_of(&l, cwd.as_deref()) {
                return Some(open);
            }
        }
        let (vrow, vcol, _) = self.viewport_cell(pos);
        let vrow = self.paint_row_to_grid_row(vrow);
        let (grid, _) = self.grid_snapshot();
        let row = grid.get(vrow)?;
        let (start, end) = token_span(row, vcol)?;
        let token = trim_link_delims(&row[start..end].iter().collect::<String>());
        crate::flyout_view::side_of(&token, cwd.as_deref())
    }

    /// Every reading of the link under the pointer, the most-joined first.
    ///
    /// A cell carrying an OSC 8 link to a file on this machine is read as that
    /// file and nothing else. The program said which file it meant, so when
    /// that file is gone the click opens nothing rather than a guess from the
    /// text. Any other hyperlink leaves the text to speak, as before. With no
    /// hyperlink at all, a bare name is offered last, against the pane's
    /// folder.
    fn link_readings_under(&self, pos: gpui::Point<Pixels>) -> Vec<LinkSpan> {
        let (vrow, vcol, _) = self.viewport_cell(pos);
        // Map the painted/visual row back to the grid viewport row it shows
        // (identity in the default un-anchored path; inverts the anchor-to-top
        // flip + any bottom-anchor offset otherwise).
        let vrow = self.paint_row_to_grid_row(vrow);
        let cell = self.cell_link_at(vrow, vcol);
        if let CellLink::File(file) = cell {
            return vec![file];
        }
        // Read the whole visible grid plus per-row soft-wrap flags, so a
        // URL/path broken across rows is read as one token.
        let (grid, wraps) = self.grid_snapshot();
        let mut readings = wrapped_link_candidates(&grid, &wraps, vrow, vcol);
        if cell == CellLink::Text {
            readings.extend(bare_name_reading(&grid, vrow, vcol));
        }
        readings
    }

    /// The OSC 8 link on grid row `vrow`, column `vcol`, and the rows it
    /// runs across. One term lock, held only while the cells are asked.
    fn cell_link_at(&self, vrow: usize, vcol: usize) -> CellLink {
        let term = self.session.term.lock();
        let offset = term.display_offset() as i32;
        let cols = self.grid.cols;
        let at =
            |r: usize, c: usize| term.hyperlink(TermPoint::new(Line(r as i32 - offset), Column(c)));
        let Some(link) = at(vrow, vcol) else {
            return CellLink::Text;
        };
        let (first, last) = hyperlink_rows(vrow, self.grid.rows, |r| {
            (0..cols).any(|c| at(r, c).as_ref() == Some(&link))
        });
        hyperlink_reading(link.uri(), this_host(), first, last)
    }

    /// Alt+click on a chip armed for a copy: the command line goes to both
    /// clipboards, and the chip says so until the pointer next moves.
    fn copy_chip(&mut self, hint: CopyHint, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(hint.text.clone()));
        cx.write_to_primary(ClipboardItem::new_string(hint.text.clone()));
        self.copy_flash = Some(Instant::now());
        self.copy_hint = Some(hint);
        cx.notify();
    }

    /// ↪ send to agent: a brief's notes map, pasted into this pane's prompt
    /// and NOT sent. Row #9 of `docs/security/terminal-input.md`.
    ///
    /// Started only by a press on ↪ in a brief's notes bar, which the
    /// workspace routes here from the pane the brief is on — the one way a
    /// pointer gesture in one pane reaches the prompt beside it. The bytes are
    /// [`notes_paste`]'s: a bracketed paste with no carriage return and no
    /// escape inside it, so the person reads the notes in the prompt and
    /// presses Enter themselves. Answers where the map went and how many
    /// characters, or why nothing did.
    ///
    /// On the WORKBENCH face the map goes into the bench's composer instead,
    /// as a draft, and nothing reaches the terminal at all: the composer's own
    /// send is the write, when the person makes it. That is where a brief
    /// opened from a bench card sits — floating over the bench — and a ↪
    /// that answered "turn it to its prompt first" there broke the one loop
    /// the Workbench asks agents to build briefs for.
    pub(crate) fn send_notes(
        &mut self,
        map: &str,
        cx: &mut Context<Self>,
    ) -> Result<NotesLanded, crate::docview::notes_ui::Words> {
        // Every refusal here is drawn in the notes bar in the reader's
        // language, and carried in English by the notes report.
        use crate::docview::notes_ui::Words;
        if !self.mode.is_agent() {
            return Err(Words::said(|l| {
                l.strings().parts.pane_notes_err_no_agent.into()
            }));
        }
        match self.bench.face() {
            crate::workbench::Face::Terminal => {}
            crate::workbench::Face::Workbench => {
                self.bench_type(map, cx);
                return Ok(NotesLanded::Composer(map.chars().count()));
            }
            crate::workbench::Face::Document => {
                return Err(Words::said(|l| {
                    l.strings().parts.pane_notes_err_doc_face.into()
                }));
            }
        }
        let bracketed = self
            .session
            .term
            .lock()
            .mode()
            .contains(TermMode::BRACKETED_PASTE);
        let bytes = notes_paste(map, bracketed)
            .ok_or_else(|| Words::said(|l| l.strings().parts.pane_notes_err_no_paste.into()))?;
        self.session.notifier.notify(bytes);
        Ok(NotesLanded::Prompt(map.chars().count()))
    }

    /// Put a [`Said`] chip up on `row`, and take it down after [`SAID_FOR`]
    /// unless something newer has been said by then.
    pub(crate) fn say(&mut self, text: String, row: Option<usize>, cx: &mut Context<Self>) {
        let at = Instant::now();
        self.said = Some(Said { text, row, at });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAID_FOR).await;
            let _ = this.update(cx, |view, cx| {
                if view.said.as_ref().is_some_and(|s| s.at == at) {
                    view.said = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The screen (the warp tube) in window pixels, once it has been laid out.
    pub(crate) fn tube_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let b = (*self.content_bounds.lock().ok()?)?;
        Some((
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height),
        ))
    }

    /// The pointer is no longer over this pane, so whatever it lit here goes
    /// out: the square's strip controls, a brief's note buttons, the bench's
    /// chips and its drop target, the peel corner.
    ///
    /// Every one of those is set from [`Self::on_mouse_move`], and gpui runs
    /// that only while the pane is hovered. The move that leaves the pane is
    /// the one move the pane never hears, so the last control under the
    /// pointer stayed lit until the pointer came back. Called from
    /// [`Self::pointer_leave_hook`]. Notifies only when something was lit;
    /// each document repaints itself only if a note button goes out.
    fn pointer_left(&mut self, cx: &mut Context<Self>) {
        let mut out = false;
        if let Some(float) = self.float.as_mut() {
            out |= float.hover.take().is_some();
        }
        out |= self.note_hover.take().is_some();
        out |= self.wb_hover.take().is_some();
        out |= self.wb_key_focus.take().is_some();
        out |= std::mem::take(&mut self.wb_drop);
        out |= std::mem::take(&mut self.wb_pointer) != crate::workbench::Pointer::Arrow;
        let float_doc = self.float.as_ref().map(|f| f.view.clone());
        let face_doc = self.doc_on_face().map(|d| d.view.clone());
        for view in [float_doc, face_doc].into_iter().flatten() {
            view.update(cx, |v, cx| v.hover(None, cx));
        }
        if out {
            cx.notify();
        }
    }

    /// Hears the pointer leave this pane, which the pane's own
    /// `on_mouse_move` never can.
    ///
    /// There are two ways out. A move to anywhere this hitbox is not hovered:
    /// a neighbouring pane, the left bar, a menu drawn over the pane. And the
    /// pointer leaving the window, which gpui passes on as its own event with
    /// no move and no new position, so no hitbox test would notice it. Both
    /// listen in the capture phase, ahead of any bubble handler that stops
    /// the event (the window's resize edges do).
    ///
    /// It is the root's LAST child, so its hitbox has the root's bounds and
    /// lies above every child's. Anything that stops it being hovered stops
    /// the root being hovered too, so it acts only on a move the root's own
    /// handler did not get, and the two never both act on one move.
    fn pointer_leave_hook(&self, weak: gpui::WeakEntity<Self>) -> impl IntoElement {
        canvas(
            |bounds, window, _cx| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
            move |_bounds, hitbox, window, _cx| {
                let moved = weak.clone();
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Capture && !hitbox.is_hovered(window) {
                        let _ = moved.update(cx, |view, cx| view.pointer_left(cx));
                    }
                });
                window.on_mouse_event(move |_: &gpui::MouseExitEvent, phase, _window, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        let _ = weak.update(cx, |view, cx| view.pointer_left(cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }

    /// While drag-selecting, the signed scroll rate (lines/tick) for cursor
    /// `pos`: positive = up into history (cursor at/above the top edge),
    /// negative = down toward live (at/below the bottom). 0 inside the safe
    /// band. The rate ramps up the further past the edge the cursor goes.
    fn autoscroll_rate(&self, pos: gpui::Point<Pixels>) -> f32 {
        let Some(b) = *self.content_bounds.lock().unwrap() else {
            return 0.0;
        };
        let top = f32::from(b.origin.y);
        let bottom = top + f32::from(b.size.height);
        let y = f32::from(pos.y);
        let band = self.cell_h.max(1.0); // arm within ~one row of an edge
        if y < top + band {
            (1.0 + (top + band - y).max(0.0) / self.cell_h)
                .ceil()
                .min(6.0)
        } else if y > bottom - band {
            -((1.0 + (y - (bottom - band)).max(0.0) / self.cell_h)
                .ceil()
                .min(6.0))
        } else {
            0.0
        }
    }

    /// Spin a ticker that scrolls the scrollback and drags the selection edge
    /// along with it, so a selection can run past the visible region while the
    /// cursor sits at (or beyond) an edge. Idempotent — only one loop runs; it
    /// exits when the drag ends or the cursor returns inside the band.
    fn ensure_autoscroll(&mut self, cx: &mut Context<Self>) {
        if self.autoscroll_running {
            return;
        }
        self.autoscroll_running = true;
        cx.spawn(async move |this, cx| loop {
            let keep = this
                .update(cx, |view: &mut TerminalView, cx| {
                    if !view.selecting || view.autoscroll == 0.0 {
                        view.autoscroll_running = false;
                        return false;
                    }
                    let lines = view.autoscroll.round() as i32;
                    if lines != 0 {
                        view.session
                            .term
                            .lock()
                            .scroll_display(Scroll::Delta(lines));
                        let offset = view.session.term.lock().display_offset();
                        let (point, side) = view.cell_at(view.last_mouse, offset);
                        view.session.term.lock().update_selection(point, side);
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(45))
                .await;
        })
        .detach();
    }

    /// Type `bytes` at the PTY: drop any selection, snap the view back to the
    /// prompt, and mark the pane as having pending input.
    fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        // An asleep pane has a shell behind its card. A key that would type
        // asks for the agent back instead — the workspace does that in a fresh
        // pane — and a chord the key table handles still works as it would.
        if self.rest.dormancy.asleep().is_some() {
            cx.emit(WakeAsleep);
            return;
        }
        {
            let mut term = self.session.term.lock();
            term.clear_selection();
            term.scroll_display(Scroll::Bottom);
        }
        // a real keystroke ends any keyboard selection in progress
        self.kbd_sel = None;
        self.pending_input = Some(Instant::now());
        self.person_key_ms.set(Some(crate::prompt::now_ms()));
        self.session.notifier.notify(bytes);
        cx.notify();
    }

    /// Run one command line in this pane, as if a person had typed it.
    ///
    /// The LAUNCH AGENT panel's other landing: instead of opening a tab
    /// somewhere else, the recipe goes into the prompt the button was pressed
    /// in front of. Deliberately narrow — it takes a whole line rather than
    /// keystrokes, it is reached from `Workspace::launch_agent` or the freshly
    /// created plain-shell skills initializer. The latter never targets an
    /// adopted pane or a resume recipe. For a launch, what
    /// makes the line safe to run (the terminal is at a prompt; the prompt is
    /// cleared first) is decided in [`crate::launcher`] where it can be
    /// asserted without a window.
    ///
    /// The scrollback is the record: the line appears in the terminal exactly
    /// as it would have if typed, which is the point. A window that starts
    /// programs in a person's shell without leaving the command where they can
    /// read it is doing something they cannot check.
    pub fn run_line(&mut self, line: String, cx: &mut Context<Self>) {
        self.send(line.into_bytes(), cx);
    }

    /// Apply a paint-overlay pick to THIS pane.
    ///
    /// [`crate::paint::Pick::Default`] re-attaches the pane to the outer/desktop
    /// look — the live inherit link, not a copy of what the outer happens to
    /// wear, and non-destructive: the pane's own retained override survives it.
    /// Anything else pins the pane's theme group.
    ///
    /// What a pick CLEARS is not decided here: that is [`crate::paint::stamp`],
    /// the single copy of the rule, shared with the cabinet's card so the two
    /// painted scopes cannot drift into different ideas of what a pick means.
    /// Identity — texture, CRT effects, grade, warp — is deliberately left
    /// alone: paint is colour, not look.
    fn paint_apply(&mut self, pick: &crate::paint::Pick, cx: &mut Context<Self>) {
        match pick {
            crate::paint::Pick::Default => self.appearance.inherit_theme = true,
            _ => {
                let outer = theme::outer_choice(cx);
                let mut g = theme::ThemeGroup::of(&self.appearance.effective(&outer));
                crate::paint::stamp(&mut g, pick);
                self.appearance.set_theme(g);
            }
        }
        cx.emit(PaintApplied);
        cx.notify();
    }

    /// One keystroke offered to the raised PAINT overlay.
    ///
    /// Split out of [`Self::on_key`] so the overlay's whole keyboard reads in one
    /// place, and so `on_key` keeps exactly ONE `stop_propagation` — the thing
    /// `pane_on_key_only_stops_propagation_when_it_consumes_the_key` guards.
    ///
    /// PAINT mode owns the keyboard while it is up: it is the topmost surface
    /// across ALL panes at once, so nothing it handles may reach the PTY
    /// underneath (an ESC byte into a running agent kills it; a stray `w` lands
    /// in someone's shell). Only the FOCUSED pane runs this, which is what makes
    /// "the letter paints the selected terminal" true with no selection state to
    /// keep — the spotlight in the overlay and the focus here are one fact.
    ///
    /// The letters still ARRIVE here when the overlay is aimed at the cabinet
    /// instead ([`theme::Target`]): focus has not moved, only the aim, so this
    /// stays the one place the overlay's keyboard is read and simply paints the
    /// other scope. A window with no pane focused at all is the exception, and
    /// the workspace answers that one — see `Workspace::on_key`.
    fn paint_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> PaintKey {
        let m = &ks.modifiers;
        let plain = !m.control && !m.alt && !m.platform;
        let key = ks.key.as_str();
        // Escape and Return both mean DONE. Folding here folds every other
        // window on this workspace too: the hotkey raised the overlay in all of
        // them, and one left standing beside a closed one is what the second
        // press of the hotkey could never bring back into step.
        if key == "escape" || (plain && key == "enter") {
            theme::set_paint_mode(cx, false);
            crate::ctl::fold_paint_on_my_workspace();
            cx.notify();
            // Escape bubbles so the workspace closes anything of its own
            // underneath; Return stops here — it must reach neither the
            // terminal nor the bench composer behind the cards.
            return if key == "escape" {
                PaintKey::Bubble
            } else {
                PaintKey::Took
            };
        }
        if !plain {
            // Modified chords still pass, so the overlay is never a trap.
            return PaintKey::Pass;
        }
        // Bare arrows walk the wall — bubbled on purpose to the Workspace, which
        // owns the geometry and does the directional focus move.
        if matches!(key, "left" | "right" | "up" | "down") {
            return PaintKey::Bubble;
        }
        // `z` turns the SHELF, `shift+z` turns it back. It is allowed to be a
        // verb rather than a name because nothing on our own shelves is spelled
        // with one — guarded by `the_shelf_key_is_not_a_chord_on_either_shelf`.
        if key.eq_ignore_ascii_case("z") {
            theme::cycle_paint_shelf(cx, if m.shift { -1 } else { 1 });
            return PaintKey::Took;
        }
        // `f` is the second verb, and the FAVOURITES shelf is why: it is the one
        // shelf worth reaching without counting `z` presses, because it is the
        // one you actually wear from. `shift+f` is the other half of the same
        // verb — it stars, or unstars, the look this pane is WEARING, so a
        // shortlist is built where you can see it rather than by editing a file.
        //
        // Unlike `z` this letter is NOT free: it costs `flexoki-light` its chord
        // on the desktop shelf. That is the trade `z` already documents — a
        // collision costs one letter, never the shelf — and the palette keeps
        // its tile and its click either way. Guarded by
        // `the_shelf_verbs_are_not_chords_on_our_own_shelves`.
        if key.eq_ignore_ascii_case("f") {
            if m.shift {
                // Stars what the AIMED scope is wearing, so a shortlist can be
                // built from the cabinet as well as from a pane.
                match self.aimed_wearing(cx).fav() {
                    // Nothing to star: the scope is following the desktop, or
                    // wearing a look with no name to write down (a custom
                    // palette, a hand-seeded tint). A no-op, not a wrong entry.
                    None => {}
                    Some(worn) => {
                        crate::fav::toggle(cx, worn);
                    }
                }
            } else {
                theme::set_paint_shelf(cx, theme::Shelf::Favourites);
            }
            cx.notify();
            return PaintKey::Took;
        }
        if !m.shift {
            // ONE chord table for every shelf and both scopes — `d` included,
            // the one entry that belongs to no shelf's own alphabet, and the one
            // that means something different on each scope (follow the outer
            // again / back to the house cabinet), which is why each scope still
            // applies it itself.
            let target = theme::paint_target(cx);
            let worn = self.aimed_wearing(cx);
            if let Some(pick) = crate::paint::chord(cx, key, theme::paint_shelf(cx), &worn) {
                match target {
                    theme::Target::Pane => self.paint_apply(&pick, cx),
                    theme::Target::Outer => {
                        crate::paint::apply_outer(cx, &pick);
                        // The cabinet's look is workspace state, and this is the
                        // event the workspace already persists a pick with.
                        cx.emit(PaintApplied);
                        cx.notify();
                    }
                }
                return PaintKey::Took;
            }
        }
        // Anything else printable is swallowed rather than typed: the overlay is
        // modal, and a miss should be a no-op, not a keystroke into whatever is
        // running behind it. The named keys that type (tab, space, backspace,
        // delete) are the same miss, and `keylayer` routes them here for it.
        if key.chars().count() == 1 || crate::keylayer::PAINT_SWALLOWS.contains(&key) {
            return PaintKey::Took;
        }
        PaintKey::Pass
    }

    /// What this pane is WEARING — the cursor every letter-cycle walks from,
    /// the thing `⇧F` stars, and the fact that decides which tile is lit.
    ///
    /// A pane that follows the outer scope wears nothing OF ITS OWN, so the next
    /// `r` starts the `r` group from the top rather than from wherever the
    /// mother happens to sit. The same shape the cabinet answers in
    /// ([`crate::paint::outer_wearing`]), which is what lets one chord table
    /// serve both.
    /// What the AIMED scope wears — this pane, or the cabinet the card at the
    /// top of the window paints. One question with one answer, so a letter, a
    /// star and a lit tile can never disagree about which scope they are about.
    fn aimed_wearing(&self, cx: &App) -> crate::paint::Wearing {
        match theme::paint_target(cx) {
            theme::Target::Pane => self.worn(cx),
            theme::Target::Outer => crate::paint::outer_wearing(cx),
        }
    }

    fn worn(&self, cx: &App) -> crate::paint::Wearing {
        crate::paint::pane_wearing(
            self.appearance.inherit_theme,
            &self.appearance.effective(&theme::outer_choice(cx)),
        )
    }

    /// This pane's note box on the glass — recomputed from the LIVE content rect
    /// rather than cached, so a resize can never leave the paper and the thing
    /// you click in different places.
    fn note_layout(&self, cx: &App) -> Option<crate::sticky::Layout> {
        // NO NOTE ON THE BENCH.
        //
        // Two rounds went into finding a corner for it and the answer was that
        // there isn't one: the workbench is already an attention surface —
        // framed, tinted, carrying a queue of things wanting a person — and a
        // paper note on top of it is a second thing shouting the same kind of
        // thing. Parker: *"it may be that the workbench does not get the sticky
        // note. This attention surface is already basically sticky-note-ized...
        // so workbench = no sticky note -- terminal = sticky notes"*.
        //
        // The note is not lost, it is one keystroke away on the face where it
        // belongs, and the `Corner` machinery built to place it here went with
        // this decision rather than staying as an option nobody takes.
        //
        // Nor on a document, for the same reason turned round: the note is
        // the terminal's, and a page being read is not where it belongs.
        if self.bench.face() != crate::workbench::Face::Terminal {
            return None;
        }
        let note = self.note.as_ref()?;
        let bounds = (*self.content_bounds.lock().ok()?)?;
        note.layout(bounds, crate::skin::skin(cx, 1.).unboxed())
    }

    /// `alt+s`, or a click on the paper: stick a note on, or pick the pen back up
    /// on the one already here.
    ///
    /// Alt+S never DESTROYS. One chord that both creates and destroys makes a
    /// blind press a coin flip over thirty seconds of typing, so taking a note
    /// down is always an explicit second gesture.
    pub fn sticky_open(&mut self, cx: &mut Context<Self>) {
        // One caret: a name being written is committed first, as a click out
        // of the rename box commits it (see `rename_open`).
        if self.renaming.is_some() {
            self.commit_rename(cx);
        }
        match self.note.as_mut() {
            Some(note) => note.reopen(),
            None => {
                // A note peeled off a moment ago comes back SELECTED, so this is
                // both "write a note" and the undo for a stray alt+backspace,
                // and the first keystroke still replaces it either way.
                let prefill = self.peeled.clone().unwrap_or_default();
                self.note = Some(crate::sticky::Sticky::composing(
                    &prefill,
                    crate::sticky::seed(),
                ));
            }
        }
        cx.notify();
    }

    /// Take the note down. `false` when there was none, so the caller can let the
    /// keystroke through to the PTY instead of silently eating it.
    pub fn sticky_peel(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(note) = self.note.take() else {
            return false;
        };
        let text = match note.edit {
            Some(edit) => edit.buf.text(),
            None => note.text,
        };
        if !text.trim().is_empty() {
            self.peeled = Some(text);
        }
        self.note_hover = None;
        cx.emit(StickyChanged);
        cx.notify();
        true
    }

    /// The OSC title as a person reads it. Until the shell names itself the
    /// title is the placeholder [`DEFAULT_TITLE`], which stays English in
    /// `title` (agents read it from the census as "nobody has named this").
    /// A person sees the pane's number there instead, which tells two unnamed
    /// panes apart. A pane that is this window's own child has no number, and
    /// keeps the placeholder word in the reader's language.
    pub fn shown_title(&self) -> String {
        if self.title != DEFAULT_TITLE {
            return self.title.clone();
        }
        match self.pane_id {
            Some(id) => id.to_string(),
            None => crate::lang::current()
                .strings()
                .parts
                .pane_title_default_shell
                .to_string(),
        }
    }

    /// What leads this pane's header: an agent's model and effort as its
    /// transcript names them (`OPUS 5.5 MAX`, `SOL 6 XHIGH`), never the harness
    /// running it. Until the transcript has said which model, the harness is
    /// all that is known, so it stands in. Every other pane leads with its mode.
    pub(crate) fn header_lead(&self) -> std::borrow::Cow<'static, str> {
        match self.model_label.clone().filter(|_| self.mode.is_agent()) {
            Some(model) => std::borrow::Cow::Owned(model),
            None => self.mode.label_i18n(),
        }
    }

    /// Whether Claude Code runs here: the only program the cache clock reads.
    pub(crate) fn runs_claude(&self) -> bool {
        matches!(self.mode, PaneMode::Claude)
    }

    /// What keep-warm needs to know of this pane.
    pub(crate) fn warm_facts(&self) -> crate::keepwarm::Facts {
        crate::keepwarm::Facts {
            claude: self.runs_claude(),
            asleep: self.rest.dormancy.asleep().is_some(),
            takes_writes: self.agent_access.takes_writes(),
        }
    }

    /// The cache chip on the left of the header: a glyph, the time, and the
    /// conversation's size in tokens, with the colour it is drawn in. `None`
    /// on a pane the clock does not read, or before anything was read.
    /// Kept warm `♨ 7h52m · Ŧ199k`, warm `◔ 42m · Ŧ83k`, cold `◌ cold · Ŧ321k`,
    /// and a size alone when the cache's lifetime could not be read.
    pub(crate) fn cache_chip(&self, now_ms: u64) -> Option<(String, CacheTone)> {
        use crate::cacheclock::{tokens, State};
        if !self.runs_claude() {
            return None;
        }
        let reading = self.cache.as_ref()?;
        let size = reading.holds().map(tokens);
        if let Some(kw) = &self.keep_warm {
            let left = crate::cacheclock::span(kw.left_ms(now_ms));
            return Some((
                match size {
                    Some(s) => format!("\u{2668} {left} \u{b7} {s}"),
                    None => format!("\u{2668} {left}"),
                },
                CacheTone::Kept,
            ));
        }
        let size = size?;
        Some(match reading.state(now_ms) {
            State::Warm { left_ms } => (
                format!(
                    "\u{25d4} {} \u{b7} {size}",
                    crate::cacheclock::span(left_ms)
                ),
                CacheTone::Warm,
            ),
            State::Cold { .. } => (
                format!(
                    "\u{25cc} {} \u{b7} {size}",
                    crate::lang::current().strings().warm.chip_cold
                ),
                CacheTone::Cold,
            ),
            State::Unmeasured => (size, CacheTone::Unmeasured),
        })
    }

    /// A person's choice in the keep-warm rows: on for `hours`, or off. Only a
    /// person's click reaches this (see [`Self::keep_warm`]). Switching on
    /// where [`crate::keepwarm::may_start`] refuses changes nothing; the menu
    /// shows the refusal instead of the lengths.
    pub(crate) fn set_keep_warm(&mut self, hours: Option<u64>, cx: &mut Context<Self>) {
        let now = crate::prompt::now_ms();
        match hours {
            Some(h) => {
                let reading = self.cache.clone().unwrap_or_default();
                if crate::keepwarm::may_start(self.warm_facts(), &reading).is_ok() {
                    // A new length keeps the proofs so far; the clock restarts.
                    let proved = self.keep_warm.as_ref().map_or(0, |k| k.proved);
                    let last = self.keep_warm.as_ref().and_then(|k| k.last_proved_ms);
                    let ping = self.keep_warm.as_ref().and_then(|k| k.ping);
                    let mut kw = crate::keepwarm::KeepWarm::new(now, h);
                    kw.proved = proved;
                    kw.last_proved_ms = last;
                    kw.ping = ping;
                    self.keep_warm = Some(kw);
                    self.keep_warm_note = None;
                    cx.emit(KeepWarmChanged);
                }
            }
            None => {
                if self.keep_warm.take().is_some() {
                    cx.emit(KeepWarmChanged);
                }
            }
        }
        cx.notify();
    }

    /// The keep-warm rows of this pane's menu: the cache's detail when the
    /// header chip opened it (`detail`), then the switch. Off, a pane that may
    /// start shows the five lengths; on, the time left, the lengths (to
    /// change it) and a row that stops it; a pane that may not start says why.
    /// Every row here is a person's click; nothing else reaches the switch.
    fn keep_warm_rows(
        &self,
        detail: bool,
        (acc, txt, faint): (gpui::Hsla, gpui::Hsla, gpui::Hsla),
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let w = crate::lang::current().strings().warm;
        let now = crate::prompt::now_ms();
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        let dim = |text: String| {
            div()
                .px(px(13.))
                .py(px(2.))
                .text_size(px(12.))
                .text_color(faint)
                .child(text)
                .into_any_element()
        };
        if detail {
            for line in self.cache_detail(now) {
                rows.push(dim(line));
            }
            rows.push(
                div()
                    .my(px(3.))
                    .h(px(1.))
                    .bg(faint.alpha(0.35))
                    .into_any_element(),
            );
        }
        let reading = self.cache.clone().unwrap_or_default();
        let chips = |current: Option<u64>, cx: &mut Context<Self>| {
            div()
                .id("ctx-keep-warm-lengths")
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.))
                .px(px(13.))
                .pl(px(26.))
                .py(px(4.))
                .children(crate::keepwarm::HOURS.iter().map(|&h| {
                    let on = current == Some(h);
                    div()
                        .id(gpui::SharedString::from(format!("ctx-keep-warm-{h}h")))
                        .debug_selector(move || format!("ctx-keep-warm-{h}h"))
                        .px(px(7.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(acc.alpha(0.6))
                        .when(on, |d| d.bg(acc.alpha(0.35)))
                        .text_color(txt)
                        .cursor_pointer()
                        .hover(move |s| s.bg(acc.alpha(0.22)))
                        .child(format!("{h} h"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _, _, cx| {
                                cx.stop_propagation();
                                v.ctx_menu = None;
                                v.set_keep_warm(Some(h), cx);
                            }),
                        )
                }))
                .into_any_element()
        };
        if let Some(kw) = &self.keep_warm {
            rows.push(
                div()
                    .id("ctx-keep-warm-on")
                    .debug_selector(|| "ctx-keep-warm-on".into())
                    .px(px(13.))
                    .py(px(5.))
                    .text_color(txt)
                    .child(format!(
                        "\u{25cf} {}",
                        w.row_on
                            .replace("{left}", &crate::cacheclock::span(kw.left_ms(now)))
                    ))
                    .into_any_element(),
            );
            rows.push(chips(Some(kw.hours), cx));
            rows.push(
                div()
                    .id("ctx-keep-warm-stop")
                    .debug_selector(|| "ctx-keep-warm-stop".into())
                    .px(px(13.))
                    .py(px(5.))
                    .cursor_pointer()
                    .text_color(txt)
                    .hover(move |s| s.bg(acc.alpha(0.22)))
                    .child(w.stop.to_string())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, _, cx| {
                            cx.stop_propagation();
                            v.ctx_menu = None;
                            v.set_keep_warm(None, cx);
                        }),
                    )
                    .into_any_element(),
            );
            return rows;
        }
        match crate::keepwarm::may_start(self.warm_facts(), &reading) {
            Ok(()) => {
                rows.push(
                    div()
                        .id("ctx-keep-warm")
                        .debug_selector(|| "ctx-keep-warm".into())
                        .px(px(13.))
                        .py(px(5.))
                        .text_color(txt)
                        .child(format!("\u{25cb} {}", w.row_for))
                        .into_any_element(),
                );
                rows.push(chips(None, cx));
                if matches!(reading.state(now), crate::cacheclock::State::Cold { .. }) {
                    rows.push(dim(w.armed.to_string()));
                }
            }
            Err(why) => {
                rows.push(
                    div()
                        .id("ctx-keep-warm")
                        .debug_selector(|| "ctx-keep-warm".into())
                        .px(px(13.))
                        .py(px(5.))
                        .text_color(faint)
                        .child(format!("\u{25cb} {}", w.row))
                        .into_any_element(),
                );
                use crate::keepwarm::Refusal;
                rows.push(dim(match why {
                    Refusal::NotClaude => w.no_claude,
                    Refusal::Asleep => w.no_asleep,
                    Refusal::Closed => w.no_closed,
                    Refusal::Unmeasured => w.no_reading,
                    Refusal::FiveMinutes => w.no_five,
                }
                .to_string()));
            }
        }
        if let Some(note) = &self.keep_warm_note {
            rows.push(dim(note.clone()));
        }
        rows
    }

    /// The cache's detail, one line each, for the menu the chip opens.
    fn cache_detail(&self, now_ms: u64) -> Vec<String> {
        use crate::cacheclock::{tokens, Life, State};
        let w = crate::lang::current().strings().warm;
        let mut out = Vec::new();
        let Some(r) = self.cache.as_ref() else {
            out.push(w.unmeasured.to_string());
            return out;
        };
        match r.state(now_ms) {
            State::Warm { left_ms } => {
                out.push(w.warm.replace("{left}", &crate::cacheclock::span(left_ms)))
            }
            State::Cold { since_ms } => {
                out.push(w.cold.replace("{time}", &crate::keepwarm::hm(since_ms)))
            }
            State::Unmeasured => out.push(w.unmeasured.to_string()),
        }
        if let Some(n) = r.holds() {
            out.push(w.holds.replace("{tokens}", &tokens(n)));
            if matches!(r.state(now_ms), State::Cold { .. }) {
                out.push(w.wake.replace("{tokens}", &tokens(n)));
            }
        }
        match r.life {
            Some(Life::Hour) => out.push(w.life_hour.to_string()),
            Some(Life::FiveMinutes) => out.push(w.life_five.to_string()),
            None => {}
        }
        if let Some(kw) = &self.keep_warm {
            if kw.proved > 0 {
                out.push(
                    w.proved.replace("{n}", &kw.proved.to_string()).replace(
                        "{time}",
                        &kw.last_proved_ms
                            .map_or_else(String::new, crate::keepwarm::hm),
                    ),
                );
            } else if matches!(r.state(now_ms), State::Cold { .. }) {
                out.push(w.armed.to_string());
            }
        }
        out
    }

    /// The title on this pane's own header: the name a person gave it, else,
    /// on the Document face, the file's name (the shell's own title describes
    /// a terminal that is not on screen), else the OSC title. The Threshing Floor
    /// names a pane with this too, so the two cannot disagree.
    pub fn header_title(&self) -> String {
        let document = (self.bench.face() == crate::workbench::Face::Document)
            .then(|| self.document_path())
            .flatten()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        self.name
            .clone()
            .filter(|n| !n.is_empty())
            .or(document)
            .unwrap_or_else(|| self.shown_title())
    }

    /// This pane's note for the state file.
    ///
    /// A note being COMPOSED saves what has been typed, not the draft's
    /// ancestor: an unattended save — a window closing, a crash — should not
    /// throw away the sentence you were half way through.
    pub fn saved_note(&self) -> Option<crate::sticky::Saved> {
        let note = self.note.as_ref()?;
        let text = match &note.edit {
            Some(edit) => edit.buf.text(),
            None => note.text.clone(),
        };
        let text = text.trim().to_string();
        let title = note
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        (!text.is_empty() || title.is_some()).then_some(crate::sticky::Saved {
            title,
            text,
            seed: note.seed,
            pinned: note.pinned,
            by: note.by,
        })
    }

    /// Post (or replace) this pane's note programmatically — the MCP
    /// `leave_note` landing. The caller has already validated the words; this
    /// just puts the paper up, POSTED, never composing: the writer is an agent
    /// that has finished, not a person holding the pen. A replaced note keeps
    /// its lean — same paper, new words — where a brand-new one rolls a fresh
    /// seed, so an agent updating its own note doesn't twitch the sheet.
    ///
    /// Everything that arrives here was written by something other than the
    /// person at the keyboard, so the note is the agent's and wears the
    /// robot stamp.
    pub fn note_post(
        &mut self,
        title: Option<String>,
        text: String,
        pin: bool,
        cx: &mut Context<Self>,
    ) {
        let seed = self
            .note
            .as_ref()
            .map(|n| n.seed)
            .unwrap_or_else(crate::sticky::seed);
        self.note = Some(crate::sticky::Sticky {
            title,
            text,
            seed,
            edit: None,
            pinned: pin,
            by: Some(crate::sticky::Author::Agent),
        });
        self.note_hover = None;
        cx.emit(StickyChanged);
        cx.notify();
    }

    /// Peel this pane's note programmatically — the MCP `leave_note` clear.
    /// Shares [`Self::sticky_peel`] so the peeled text stays recoverable by a
    /// human `alt+s`, exactly as if they had peeled it themselves.
    pub fn note_clear(&mut self, cx: &mut Context<Self>) -> bool {
        self.sticky_peel(cx)
    }

    /// Is this pane's note pinned? Read every frame by the mother bar to decide
    /// whether the tab carries a pin badge, so it stays a field read.
    pub fn note_pinned(&self) -> bool {
        self.note.as_ref().is_some_and(|n| n.pinned)
    }

    /// Open the header's rename box, seeded with the pane's name. The header's
    /// double-click and right-click both come here. A pane holds one caret,
    /// the one opened last: a note being written is posted first, as a click
    /// away from it posts it, or the routing ladder (where Sticky sits above
    /// Rename) would send the letters meant for the name into the note
    /// (verify/keys-in-a-pane, `OneCaret`).
    pub fn rename_open(&mut self, cx: &mut Context<Self>) {
        if self.sticky_composing() {
            self.sticky_commit(cx);
        }
        self.renaming = Some(self.name.clone().unwrap_or_default());
        cx.notify();
    }

    pub fn sticky_composing(&self) -> bool {
        self.note.as_ref().is_some_and(|n| n.is_editing())
    }

    /// Post what is being written and hand the cursor back.
    ///
    /// The single commit path: Enter, a second `alt+s`, and a click away from the
    /// note all land here, so "done" cannot come to mean three different things.
    /// A note emptied first is thrown away instead — the one way a commit can
    /// remove a note, and it takes deleting the text to reach it.
    pub fn sticky_commit(&mut self, cx: &mut Context<Self>) {
        let Some(note) = self.note.as_mut() else {
            return;
        };
        let Some(edit) = note.edit.as_ref() else {
            return;
        };
        let text = edit.buf.text().trim().to_string();
        if text.is_empty() {
            self.sticky_peel(cx);
            return;
        }
        note.by = crate::sticky::author_after_edit(note.by, &note.text, &text);
        note.text = text;
        note.edit = None;
        cx.emit(StickyChanged);
        cx.notify();
    }

    /// `alt+s`. A toggle: it gives the note the cursor and takes it back.
    pub fn sticky_toggle(&mut self, cx: &mut Context<Self>) {
        match crate::sticky::alt_s(self.sticky_composing()) {
            crate::sticky::Act::Post => self.sticky_commit(cx),
            _ => self.sticky_open(cx),
        }
    }

    /// One keystroke offered to the note's composer. `true` when the note took
    /// it, which is EVERY key while composing: the composer is modal, and a
    /// letter that leaked past it would land in whatever is running behind.
    ///
    /// Esc lives here and only here. While composing it reverts the draft and
    /// the PTY never sees it — same contract as the inline rename box. Once the
    /// note is posted this function isn't reached at all, so a posted note
    /// cannot swallow the Esc that stops a running agent.
    fn sticky_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(note) = self.note.as_mut() else {
            return false;
        };
        let Some(edit) = note.edit.as_mut() else {
            return false;
        };
        // A paste is the paper's, by the same three chords a document note
        // takes. ctrl+shift+v used to stay the pane's, and the pane typed the
        // clipboard into the shell under the note; ctrl+v and shift+insert
        // reached here and then vanished, because `apply` drops ctrl chords
        // and has no arm for insert. The paper draws one line, so the paste
        // arrives as one: typing can never put a line break here, since Enter
        // posts the note.
        let m = &ks.modifiers;
        if crate::workbench::is_paste_chord(ks.key.as_str(), m.control, m.shift) {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                edit.buf.insert_capped(
                    &crate::workbench::pasted_as_one_line(&text),
                    crate::sticky::MAX_CHARS,
                );
            }
            cx.notify();
            return true;
        }
        match crate::sticky::press(true, ks.key.as_str()) {
            crate::sticky::Press::Pass => return false,
            crate::sticky::Press::Post => self.sticky_commit(cx),
            crate::sticky::Press::Revert => {
                match edit.restore.take() {
                    Some(previous) => {
                        note.text = previous;
                        note.edit = None;
                    }
                    None => {
                        self.note = None;
                    }
                }
                cx.notify();
            }
            crate::sticky::Press::Write => {
                edit.buf.apply(
                    ks.key.as_str(),
                    &ks.modifiers,
                    ks.key_char.as_deref(),
                    crate::sticky::MAX_CHARS,
                );
                cx.notify();
            }
        }
        true
    }

    /// A click resolved against the note, inverting its tilt.
    ///
    /// `true` when the note SWALLOWED the click, so the pane's own selection
    /// never starts under the paper. Committing does not swallow it: a click
    /// away from a note being written posts the note AND lands in the terminal
    /// where you aimed it, the same as clicking out of the tab-rename box.
    fn sticky_click(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let hit = self
            .note_layout(cx)
            .and_then(|l| crate::sticky::Hit::at(at, &l));
        match crate::sticky::click(self.sticky_composing(), hit) {
            crate::sticky::Act::Peel => {
                self.sticky_peel(cx);
                true
            }
            crate::sticky::Act::Open => {
                self.sticky_open(cx);
                true
            }
            crate::sticky::Act::Post => {
                self.sticky_commit(cx);
                false
            }
            // A LEFT click never pins — `click` cannot return it, and the arm is
            // written out rather than folded into `Pass` so that adding a
            // left-button route to the pin has to be a deliberate edit here.
            crate::sticky::Act::Pin | crate::sticky::Act::Pass => false,
        }
    }

    /// A right click resolved against the note: push the pin in, or pull it out.
    ///
    /// `true` when the note took the gesture, which is what keeps the pane's
    /// copy/paste tray from opening on top of the note you just pinned. A right
    /// click that misses the paper returns `false` and the menu comes up exactly
    /// where it always has.
    ///
    /// It does NOT touch the composer. Pinning a note you are still writing is a
    /// reasonable thing to do — you are marking it as you write it — and posting
    /// the note out from under the pen because the other mouse button was used
    /// would be a surprise on a gesture whose whole job is to be uneventful.
    fn sticky_right_click(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let hit = self
            .note_layout(cx)
            .and_then(|l| crate::sticky::Hit::at(at, &l));
        if crate::sticky::right_click(hit) != crate::sticky::Act::Pin {
            return false;
        }
        let Some(note) = self.note.as_mut() else {
            return false;
        };
        note.pinned = !note.pinned;
        // Persisted like a rename: a pin that did not survive a restart would be
        // a reminder that forgets itself overnight, which is the one night it
        // needed to hold.
        cx.emit(StickyChanged);
        cx.notify();
        true
    }

    /// Track what the pointer is over so the peel corner can curl under it —
    /// the only thing that teaches the mouse gesture.
    fn sticky_hover(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let was = self.note_hover;
        self.note_hover = self
            .note_layout(cx)
            .and_then(|l| crate::sticky::Hit::at(at, &l));
        if was != self.note_hover {
            cx.notify();
        }
    }

    /// Every keystroke this pane receives, routed once.
    ///
    /// # One decision, in one place
    ///
    /// This function used to be the decision: twenty-odd `if`s in an order that
    /// nothing observed, each testing a key name and returning. Escape was lifted
    /// out of it into [`crate::keylayer`] and the rest was left behind with a
    /// sentence admitting as much — *"Only ESCAPE goes through here. Every other
    /// key keeps the path it had."*
    ///
    /// The path it had ran `bench_key` in the middle, and every exit from that
    /// function stopped the event, so on the workbench face nothing below it ran
    /// at all. The inline rename box took no letters; `alt+s` stuck no note;
    /// `ctrl+shift+b` opened no left bar; `ctrl+c` could not interrupt the agent
    /// whose conversation was on the screen. Twenty-one of twenty-seven chords
    /// were dead there, and every one of them was the same bug: a handler that
    /// runs early and keeps a key it cannot use.
    ///
    /// So the whole decision is [`crate::keylayer::route`] now, and this function
    /// is a `match` over its answer. **It never looks at a key itself** — guarded
    /// by `on_key_decides_nothing_it_can_decide_in_the_table`, because a single
    /// `if ks.key.as_str() == …` added here is how the order grows back.
    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        self.keys_pressed = self.keys_pressed.wrapping_add(1);
        self.rest.touch(Instant::now());
        // Typing into the pane is attention too — covers the frozen-badge case
        // where the pane kept idle keyboard focus across the whole latch, so
        // no focus-in edge ever fired. No-op when nothing is latched.
        self.ack_bell(cx);
        // ...and the same edge answers a live prompt. Self-healing rather than
        // latched: the suppression holds only while the screen is byte-identical
        // to the one typed at, so an arrow key that moves a picker's selection
        // re-arms the flag on the very next scan. What it cannot do is keep
        // asserting a question the person has already dealt with.
        self.ack_needs_input(cx);

        let k = keylayer_key(ks);
        let up = self.layers_up(cx);
        let handled = match crate::keylayer::route(&k, &up) {
            // F1 opens the help modal, never the PTY. CONSUMED: the workspace
            // root also binds F1 (its no-pane-focused fallback), and a bubbled
            // F1 toggled `help_open` a SECOND time in the same frame — the modal
            // opened and closed instantly, so F1 read as dead everywhere except
            // the outer bar's `?` button.
            crate::keylayer::Layer::Help => {
                cx.emit(OpenHelp);
                Handled::Consumed
            }
            // This terminal is being shown in another window, so nothing
            // typed here reaches it. Enter is the one key that does
            // something: it asks for the terminal back. Every other key is
            // dropped where it used to be, but no longer silently, since the
            // header says where the terminal is.
            crate::keylayer::Layer::Elsewhere => {
                cx.emit(TakeBack);
                Handled::Consumed
            }
            // alt+k flips this pane between its two faces, from either side. It
            // was alt+w for one day, and alt+w was already taken: it is the
            // middle rung of the close ladder (ctrl+w the document box,
            // ctrl+shift+w the tab, super+w the tile, alt+w the focused PANE). `keystroke_bytes` is told about `k` too,
            // so the letter cannot reach a shell as ESC k on the way past.
            crate::keylayer::Layer::Face => {
                self.toggle_face(cx);
                Handled::Consumed
            }
            // Not ours on either face. Declining IS the handling.
            crate::keylayer::Layer::Window => Handled::Declined,
            crate::keylayer::Layer::Paint => match self.paint_key(ks, cx) {
                PaintKey::Took => Handled::Consumed,
                // `paint_key` folds the overlay and BUBBLES, so the workspace
                // sees the same press and can close anything of its own
                // underneath.
                PaintKey::Bubble => Handled::Declined,
                PaintKey::Pass => {
                    debug_assert!(
                        false,
                        "keylayer routed a key to the paint overlay that paint_key passes on — \
                         `paints` and `paint_key` have drifted apart"
                    );
                    Handled::Declined
                }
            },
            crate::keylayer::Layer::CtxMenu => {
                self.ctx_menu = None;
                cx.notify();
                Handled::Declined
            }
            crate::keylayer::Layer::HeaderMenu => {
                self.hdr_overflow = None;
                cx.notify();
                Handled::Declined
            }
            crate::keylayer::Layer::Ask => self.ask_key(ks, cx),
            crate::keylayer::Layer::Reader => self.reader_key(&k, ks, cx),
            crate::keylayer::Layer::Sticky => {
                // A note holding the cursor owns the keyboard, rename-box style:
                // every keystroke writes on the paper instead of reaching the
                // PTY, Enter posts it, Esc reverts it. This runs ONLY while
                // composing — see `sticky_key` for why a posted note must never
                // see a key.
                self.sticky_key(ks, cx);
                Handled::Consumed
            }
            crate::keylayer::Layer::Rename => self.rename_key(&k, ks, cx),
            // Escape over a floating document closes it, and ctrl+↑/↓ turns it;
            // nothing else about the key is the square's — unless a note is
            // being written in it, when `keylayer` routes every key here for the
            // note box to take. The document is asked first: the note box, then
            // a brief's own dialog, is what Escape puts away before the square
            // itself, and an open note box turns its notes on the same chords.
            crate::keylayer::Layer::Reading => self.reading_key(ks, cx),
            crate::keylayer::Layer::Float => self.float_key(ks, cx),
            // The Document face: its own keys move the document, and every
            // other key it was handed stops there — the shell is hidden.
            crate::keylayer::Layer::Document => self.doc_key(ks, cx),
            crate::keylayer::Layer::PaneChord => self.pane_chord_key(&k, ks, cx),
            // ── the WORKBENCH face, in one of its modes ─────────────────────
            //
            // READING: arrows walk the rail, digits answer a question, enter
            // takes the surface's first action.
            //
            // TALKING: every keystroke goes STRAIGHT to the pseudoterminal,
            // encoded by [`keystroke_bytes`] — the same function the terminal
            // face uses, so there is one encoder and the bench cannot drift from
            // it. Slash commands complete, history works, ctrl+c interrupts,
            // because the agent's own line editor is doing all of it.
            //
            // Typing any ordinary character in reading mode starts talking, with
            // that character — so there is no "click here first".
            //
            // AND IT MAY DECLINE. A key the bench has no use for falls to the
            // terminal underneath it rather than dying here, which is what makes
            // `ctrl+c` reach a working agent from the face that is showing you
            // its turn.
            crate::keylayer::Layer::Bench => {
                if self.bench_key(ks, _window, cx) {
                    Handled::Consumed
                } else {
                    self.terminal_key(&k, ks, cx)
                }
            }
            crate::keylayer::Layer::Scroll => self.scroll_key(&k, cx),
            crate::keylayer::Layer::Terminal => self.terminal_key(&k, ks, cx),
        };
        if handled == Handled::Consumed {
            cx.stop_propagation();
        }
    }

    /// Which of this pane's surfaces are up, for [`crate::keylayer::route`].
    ///
    /// One read per keystroke, so every layer is judged against the same instant
    /// — the alternative is a ladder whose rungs disagree about what is open.
    pub(crate) fn layers_up(&self, cx: &mut Context<Self>) -> crate::keylayer::Up {
        let reading = self.reading_view(cx).is_some();
        crate::keylayer::Up {
            elsewhere: self.superseded,
            ask: self.ask_outside.is_some(),
            reading,
            agent: self.mode.is_agent(),
            paint: theme::paint_mode(cx),
            ctx_menu: self.ctx_menu.is_some(),
            header_menu: self.hdr_overflow.is_some(),
            // A note being written in the document lent to the reader takes
            // every key, as it does on the pane — Escape puts the note box
            // away, and a page key is the note's — so the reader claims none
            // until the box is closed.
            // A document being read takes the reader's keys too, Escape and
            // paging among them: one ladder of Escape, and one way to page.
            reader: self.being_read
                && !reading
                && !self.lent_view().is_some_and(|v| v.read(cx).has_caret()),
            sticky: self.sticky_composing(),
            rename: self.renaming.is_some(),
            note: self.note.is_some(),
            bench: self.bench.face() == crate::workbench::Face::Workbench,
            bench_caret: self.wb_compose.is_some() || self.wb_note.is_some(),
            float: self.float.is_some() && float_shows_on(self.bench.face()),
            document: self.bench.face() == crate::workbench::Face::Document,
            float_caret: self
                .float
                .as_ref()
                .is_some_and(|f| f.view.read(cx).has_caret()),
            float_sends: self.float.as_ref().is_some_and(|f| f.view.read(cx).sends()),
            doc_caret: self
                .doc_on_face()
                .is_some_and(|d| d.view.read(cx).has_caret()),
            scroll: self.scroll_mode,
        }
    }

    /// This pane, mirrored large in the FOCUS modal.
    ///
    /// The workspace owns the modal; this is the pane asking it to close. The
    /// workspace's capture-phase Escape leaves the reader to this pane while the
    /// pane holds the keyboard (`escape_closes_the_reader`), because only the
    /// pane can clear its own read flag and take back what it lent; a reader
    /// closed over its head left Escape dead here. The paging keys drive the READER's view —
    /// page through the mirrored convo, jump to its ends — rather than the pane's
    /// own scrollback, because that is the surface you are actually reading.
    /// Every other keystroke flows past to the terminal, so you keep directing
    /// the agent while you read it big.
    ///
    /// A document lent to the reader is the surface being read, so it pages
    /// itself, by its own height in the reader's glass; and Escape is offered
    /// to it first, because a brief's own dialog closes before the reader does.
    /// A note being written never gets here: the reader claims no key while one
    /// is (see `layers_up`).
    fn reader_key(
        &mut self,
        k: &crate::keylayer::Key,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) -> Handled {
        if let Some(view) = self.lent_view() {
            if let Some(paging) = crate::keylayer::paging(k) {
                view.update(cx, |v, cx| v.page(paging, cx));
                return Handled::Consumed;
            }
            if view.update(cx, |v, cx| v.key(ks, cx)) {
                return Handled::Consumed;
            }
        }
        match read_nav(k) {
            Some(nav) => cx.emit(FocusReadNav(nav)),
            None => cx.emit(CloseFocusRead),
        }
        Handled::Declined
    }

    /// The inline rename box in the header, which owns the keyboard while open.
    ///
    /// Mirrors the main-tab rename: ↵ commits, esc drops the half-typed name, and
    /// a click anywhere outside the box commits too (see `commit_rename`).
    fn rename_key(
        &mut self,
        k: &crate::keylayer::Key,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) -> Handled {
        let Some(mut buf) = self.renaming.take() else {
            return Handled::Declined;
        };
        // A paste is the name's, by the same three chords a note takes.
        // ctrl+shift+v used to stay the pane's, and the pane typed the
        // clipboard into the shell under the header. ctrl+v and shift+insert
        // reached here and vanished, because a modified key is not a character.
        let m = &ks.modifiers;
        if crate::workbench::is_paste_chord(k.key, m.control, m.shift) {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                // A name is one line, kept to the 24 characters a typed name
                // stops at.
                for ch in crate::workbench::pasted_as_one_line(&text).chars() {
                    if buf.chars().count() >= 24 {
                        break;
                    }
                    buf.push(ch);
                }
            }
            self.renaming = Some(buf);
            cx.notify();
            return Handled::Consumed;
        }
        match k.key {
            "enter" => {
                self.renaming = Some(buf);
                self.commit_rename(cx);
            }
            // Cancel: `take` above already dropped it.
            "escape" => {}
            "backspace" => {
                buf.pop();
                self.renaming = Some(buf);
            }
            _ => {
                // A MODIFIED KEYSTROKE IS NOT A CHARACTER, however gpui fills
                // its `key_char` — the same rule the bench learned when `alt+r`
                // opened a composer and typed nothing into it. This arm used to
                // push `key_char` unconditionally, so every chord that reached
                // the box put a letter in the name: `ctrl+w` typed a `w`,
                // `alt+w` typed another. Now the chords have owners above this
                // one and the guard is here as well, because the arm cannot tell
                // on its own.
                if k.types_char {
                    if let Some(ch) = ks.key_char.as_ref() {
                        if buf.chars().count() < 24 {
                            buf.push_str(ch);
                        }
                    }
                }
                self.renaming = Some(buf);
            }
        }
        cx.notify();
        Handled::Declined
    }

    /// The pane's own chords, on either of its faces.
    ///
    /// These live HERE, not in `Workspace::on_key`, and the difference is the
    /// whole feature: a focused terminal takes the keystroke first, so the
    /// workspace handler only ever runs when no pane has focus — which is almost
    /// never. A chord added there compiles, tests green, and does nothing when
    /// you press it.
    ///
    /// Which chords reach this function is [`crate::keylayer::pane_chord`]'s
    /// call, and the conditional ones are conditional there: `ctrl+x` only with a
    /// selection, `alt+backspace` only with a note stuck.
    fn pane_chord_key(
        &mut self,
        k: &crate::keylayer::Key,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) -> Handled {
        if let Some(size) = crate::keylayer::size_chord(k) {
            return self.size_key(size, cx);
        }
        if k.alt {
            match k.key {
                "a" => cx.emit(OpenAgentLauncher),
                // Alt+S sticks a note to this pane, picks the pen back up on the
                // one already there, and — pressed again while writing — posts
                // it. Taken in the pane because the note belongs to the pane: at
                // the Workspace, `keystroke_bytes` would send `ESC s` on the way
                // past. It costs the shell alt+s, which nothing standard binds.
                "s" => self.sticky_toggle(cx),
                // Alt+[ enters scroll mode, and leaves it.
                "[" => self.toggle_scroll_mode(cx),
                // Alt+Backspace peels it off. The shell loses the binding exactly
                // when the pane is visibly carrying a note and not otherwise, and
                // peeling by accident costs one keystroke: alt+s brings the text
                // straight back.
                _ => {
                    self.sticky_peel(cx);
                }
            }
            return Handled::Consumed;
        }
        // Ctrl+, opens Settings, as it does in T3 Code and most apps. A
        // terminal has nothing for the chord: Ctrl with a comma sends a bare
        // comma, or nothing at all.
        if k.control && !k.shift && k.key == "," {
            cx.emit(ToggleSettings);
            return Handled::Consumed;
        }
        // Ctrl+Insert is the copy Ctrl+Shift+C is, and Shift+Insert the paste
        // Ctrl+Shift+V is (see `keylayer::pane_chord`).
        if k.key == "insert" {
            if k.control {
                self.copy_what_is_selected(cx);
            } else {
                self.paste_clipboard(cx);
            }
            return Handled::Declined;
        }
        if k.shift {
            match k.key {
                // Ctrl+Shift+T is the workspace's new-tab chord: taken from the
                // PTY here, acted on there.
                "t" => {}
                // The bench's own selection wins when there is one, and
                // falls through to the grid's copy when there is not — so the
                // chord keeps working on a bench with nothing dragged over.
                // `ctrl+c` is untouched either way: it is the only way to
                // interrupt a running agent (see `workbench::window_chord`).
                "c" => self.copy_what_is_selected(cx),
                "v" => self.paste_clipboard(cx),
                "k" => self.clear_scrollback(cx),
                // Ctrl+Shift+F finds across ALL panes; plain Ctrl+F in this one.
                // Both open a workspace-owned panel, so it can search siblings
                // and centre itself.
                "f" => cx.emit(OpenFind { global: true }),
                // Ctrl+Shift+A → agent-watch (MCP) panel; Ctrl+Shift+D → this
                // pane's DESIGN menu (theme); Ctrl+Shift+G → its GAUGES tray. The
                // Shift guard keeps raw Ctrl+A/D/G/U (line-start / EOF / BEL /
                // kill-line) reaching the PTY. The menus anchor at this pane's
                // top-right, under the header, where the icon click opens them.
                "a" => cx.emit(OpenAgentPanel),
                // B for bar — the chord an editor user already has in their
                // fingers.
                "b" => cx.emit(ToggleLeftBar),
                // N for "needs me": the attention rail's queue.
                "n" => cx.emit(ToggleRail),
                // I for inbox: the left spine's other face.
                "i" => cx.emit(ToggleInbox),
                // E for entry: the composer that starts an agent from a
                // sentence.
                "e" => cx.emit(OpenComposer),
                // R for the right bar: diffs, files and pull requests.
                "r" => cx.emit(ToggleFlyout),
                // M for made: what this pane's agent handed over, as a page
                // over the pane. The pane's own, so it is acted on here rather
                // than sent up to the workspace.
                "m" => self.toggle_handover_page(cx),
                // The most recently closed thing comes back.
                "z" => cx.emit(ReopenClosed),
                // Ctrl+Shift+W closes the whole tab (always confirmed by the
                // workspace). It was plain Ctrl+W until that chord went to the
                // document box, the smallest thing a close can take.
                "w" => cx.emit(RequestCloseTab),
                // Two keys for one panel, and the second is not redundant.
                // fcitx5's Unicode addon binds Ctrl+Shift+U — `libunicode.so`
                // carries both `Control+Shift+U` and `Control+Alt+Shift+U` — and
                // an input method takes the chord before the compositor hands it
                // on, so on a box running fcitx or ibus that arm never runs. U is
                // the obvious key for usage and most machines have nothing
                // claiming it; Y is the one that always arrives. Verified by
                // logging what the pane actually receives: Ctrl+Shift+A landed
                // seven times, Ctrl+Shift+U never once.
                "u" | "y" => cx.emit(OpenUsagePanel),
                "d" => cx.emit(OpenThemeMenu {
                    at: self.header_anchor(),
                }),
                "g" => cx.emit(OpenDisplayMenu {
                    at: self.header_anchor(),
                }),
                _ => {}
            }
            return Handled::Declined;
        }
        match k.key {
            // Ctrl+W puts away the document box on top — a clip, then the
            // square it was covering — the way its ✕ and Escape do, notes and
            // all guarded. The table claims it only while a box is up, so with
            // none it reaches the PTY as werase (^W).
            "w" => {
                self.request_close_float(cx);
            }
            "f" => cx.emit(OpenFind { global: false }),
            // Ctrl+X = CUT the selection: copy it, and when it is the trailing
            // run on the live input line, erase it there too (see
            // `cut_selection`).
            //
            // THE ONE CHORD THE TABLE CANNOT FINISH DECIDING. With nothing
            // selected this is readline's prefix key — `C-x C-e` opens your
            // editor — and asking whether anything is selected means rendering
            // the selection to a string, which is not a thing to do on every
            // keystroke of the session to settle one chord. So the claim is
            // unconditional and the answer is here, one layer down, where it is
            // paid for only when the chord actually arrives.
            "x" => {
                if !self.has_selection() {
                    return self.terminal_key(k, ks, cx);
                }
                self.cut_selection(cx);
            }
            _ => {}
        }
        Handled::Declined
    }

    /// The terminal: its own selection and scrollback keys, then the PTY.
    ///
    /// The floor of the ladder, and where both surfaces that own an internal
    /// stack — the paint overlay and the workbench — hand back what they have no
    /// use for.
    fn terminal_key(
        &mut self,
        k: &crate::keylayer::Key,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) -> Handled {
        // Nothing reaches a dead pseudoterminal, or one that has not finished
        // being born. Scoped to the terminal rather than the whole handler,
        // which is where it used to sit: an exited pane still closes its tab and
        // still opens the left bar, because neither of those is a write.
        if self.exited || self.spawned.elapsed() < Duration::from_millis(150) {
            return Handled::Declined;
        }
        // Keyboard-driven visual selection: shift+←/→ extends TD's own selection
        // by a character, shift+ctrl+←/→ by a word — combinative (anchor fixed,
        // active end moves), seeded from the cursor or an existing mouse
        // selection. Shells don't bind shift-arrows, so this never steals shell
        // word-nav (plain ctrl+arrow still reaches the PTY) or ordinary typing.
        // Works in the FOCUS reader too (the mirror repaints the highlight via
        // the pane notify).
        if k.shift && !k.alt && matches!(k.key, "left" | "right") {
            self.extend_kbd_selection(k.key == "right", k.control, cx);
            return Handled::Declined;
        }
        // Backspace or Delete over a selection on the line being typed takes
        // the whole selection, the way it does in any text box, rather than the
        // one character beside the caret. The terminal cannot edit that line
        // itself, so it types the edit (see `erase_selection_keys`). A selection
        // anywhere else is not text being typed, and the key goes through as it
        // always has.
        let deletion_chord = k.key == "backspace" && k.shift && !k.platform && !k.function;
        let edit_keys = if deletion_chord {
            let term = self.session.term.lock();
            let editable = (self.mode == PaneMode::Shell || self.mode.is_agent())
                && (!term.mode().contains(TermMode::ALT_SCREEN) || self.mode.is_agent())
                && term.display_offset() == 0;
            if !editable {
                None
            } else if k.control && k.alt {
                // Readline's whole edit buffer, including literal newlines.
                // No Enter, interrupt or terminal-history clearing.
                Some(b"\x01\x0b".to_vec())
            } else if k.control {
                input_edit::line_keys(&term)
            } else if !k.alt {
                Some(b"\x1b\x7f".to_vec())
            } else {
                None
            }
        } else if !k.control
            && !k.alt
            && !k.shift
            && !k.platform
            && matches!(k.key, "backspace" | "delete")
        {
            self.erase_selection_keys()
        } else {
            None
        };
        if let Some(keys) = edit_keys {
            self.send(keys, cx);
            return Handled::Declined;
        }
        // Paging the pane itself. PageUp/PageDown page the scrollback in AGENT
        // panes — a Claude/Codex session keeps its whole convo in our history and
        // never binds the keys itself, while a shell keeps them (Arch's inputrc
        // binds PageUp to history-search, and `send` would snap the view to the
        // prompt anyway). ctrl+Home / ctrl+End jump to the ends of the scrollback
        // in EVERY pane — no shell or readline binding wants those chords. Both
        // defer to an app that owns its own view (alt screen or mouse reporting:
        // less, vim, tmux), where our scrollback is not the surface on screen.
        // In an inverted (anchor-top) pane the keys keep their MEANING — PageUp
        // steps toward older, ctrl+Home is the oldest row — wherever older is
        // painted; the wheel's per-gesture flip is about physical direction,
        // which a named key doesn't have.
        // Shift+PgUp / Shift+PgDn page the scrollback in EVERY pane, shells
        // included — the chord every other Linux terminal uses — on the same
        // terms as the plain pair: an app that owns its own view keeps it.
        if let Some(page) = crate::keylayer::shift_page(k) {
            let tmode = self.session.term.lock().mode();
            if !tmode.contains(TermMode::ALT_SCREEN) && !tmode.intersects(TermMode::MOUSE_MODE) {
                let scroll = match page {
                    crate::keylayer::Paging::PageDown => Scroll::PageDown,
                    _ => Scroll::PageUp,
                };
                self.session.term.lock().scroll_display(scroll);
                cx.notify();
                return Handled::Declined;
            }
        }
        if let Some(nav) = read_nav(k) {
            let paging = matches!(nav, ReadNav::PageUp | ReadNav::PageDown);
            if !paging || self.mode.is_agent() {
                let tmode = self.session.term.lock().mode();
                if !tmode.contains(TermMode::ALT_SCREEN) && !tmode.intersects(TermMode::MOUSE_MODE)
                {
                    let scroll = match nav {
                        ReadNav::PageUp => Scroll::PageUp,
                        ReadNav::PageDown => Scroll::PageDown,
                        ReadNav::Top => Scroll::Top,
                        ReadNav::Bottom => Scroll::Bottom,
                    };
                    self.session.term.lock().scroll_display(scroll);
                    cx.notify();
                    return Handled::Declined;
                }
            }
        }
        // Read images in the GUI, not in the agent process: a session host
        // can outlive the desktop environment it inherited at startup.
        if !k.alt
            && crate::workbench::is_paste_chord(k.key, k.control, k.shift)
            && self.clipboard_holds_an_image()
        {
            self.paste_clipboard(cx);
            return Handled::Declined;
        }
        // Ctrl+C clears an agent's prompt; take what it clears to the
        // clipboard first, so a stray one costs nothing. The ^C still goes.
        if k.control && !k.shift && !k.alt && k.key == "c" {
            self.save_agent_draft(cx);
        }
        // Enter sends an agent's prompt, and its pictures go with it: a tag in
        // the next prompt is never one of these files.
        if k.key == "enter" && !k.control && !k.shift && !k.alt && self.mode.is_agent() {
            self.draft_images.borrow_mut().clear();
        }
        let app_cursor = {
            let term = self.session.term.lock();
            term.mode().contains(TermMode::APP_CURSOR)
        };
        if let Some(bytes) = keystroke_bytes(ks, app_cursor) {
            self.send(bytes, cx);
        }
        Handled::Declined
    }

    /// Grow TD's visual selection one step from the keyboard. `right` picks the
    /// direction; `word` jumps by a semantic word (else one cell). The anchor is
    /// fixed and only the active end moves, so repeated presses extend the same
    /// selection (combinative) instead of starting a new one. Seeds from any live
    /// keyboard selection, else an existing mouse selection's range, else the
    /// cursor. The highlight is rendered by the normal grid scan, so it shows in
    /// both the live pane and the FOCUS mirror.
    fn extend_kbd_selection(&mut self, right: bool, word: bool, cx: &mut Context<Self>) {
        let last_col = self.grid.cols.saturating_sub(1);
        let next = {
            let mut term = self.session.term.lock();
            // A soft wrap is still the same editable line. Keep hard row
            // boundaries as boundaries so shift-arrows do not enter history.
            let step = |p: TermPoint| -> TermPoint {
                if right {
                    if p.column.0 < last_col {
                        TermPoint::new(p.line, Column(p.column.0 + 1))
                    } else if p.line < term.bottommost_line()
                        && term
                            .row(p.line)
                            .iter()
                            .any(|c| c.flags.contains(Flags::WRAPLINE))
                    {
                        TermPoint::new(Line(p.line.0 + 1), Column(0))
                    } else {
                        p
                    }
                } else if p.column.0 > 0 {
                    TermPoint::new(p.line, Column(p.column.0 - 1))
                } else if p.line > term.topmost_line()
                    && term
                        .row(Line(p.line.0 - 1))
                        .iter()
                        .any(|c| c.flags.contains(Flags::WRAPLINE))
                {
                    TermPoint::new(Line(p.line.0 - 1), Column(last_col))
                } else {
                    p
                }
            };
            let (anchor, active) = match self.kbd_sel {
                Some(ae) => ae,
                None => {
                    if let Some(r) = term.selection_range() {
                        (r.start, r.end)
                    } else {
                        let c = term.renderable_content().cursor.point;
                        (c, c)
                    }
                }
            };
            let active = if word {
                let np = if right {
                    term.semantic_search_right(active)
                } else {
                    term.semantic_search_left(active)
                };
                if np == active {
                    // already on a word boundary — step one cell into the next word
                    let s = step(active);
                    if s == active {
                        active
                    } else if right {
                        term.semantic_search_right(s)
                    } else {
                        term.semantic_search_left(s)
                    }
                } else {
                    np
                }
            } else {
                step(active)
            };
            // anchor on the trailing edge, active on the leading edge, so the run
            // is inclusive in whichever direction it grew.
            let (a_side, e_side) = if active >= anchor {
                (Side::Left, Side::Right)
            } else {
                (Side::Right, Side::Left)
            };
            term.start_selection(SelectionType::Simple, anchor, a_side);
            term.update_selection(active, e_side);
            (anchor, active)
        };
        self.kbd_sel = Some(next);
        cx.notify();
    }

    /// The pane's own wheel: over the floating square it pans the document,
    /// anywhere else it scrolls. Ctrl+wheel sizes whatever is under the
    /// pointer — the document over a document, the pane's region anywhere
    /// else — so it is decided first.
    ///
    /// The square is asked HERE and not in [`Self::scroll_by_wheel`], which
    /// the FOCUS modal also calls with pointers over the modal: a square
    /// hidden under the modal would otherwise take turns meant for the mirror.
    fn on_wheel(&mut self, ev: &ScrollWheelEvent, _w: &mut Window, cx: &mut Context<Self>) {
        if self.size_by_wheel(ev, cx) {
            cx.stop_propagation();
            return;
        }
        if self.doc_wheel(ev, cx) {
            cx.stop_propagation();
            return;
        }
        self.scroll_by_wheel(ev, cx);
    }

    /// Step one of THIS pane's size dials by `notches` wheel notches — the
    /// ctrl+wheel gesture, after [`size_dial_at`] has decided which dial the
    /// cursor was standing on.
    ///
    /// Only `key` becomes the pane's own; every other dial keeps tracking
    /// outer, which is what makes sizing one region of one pane a local act
    /// rather than a detachment from the mother theme.
    ///
    /// A notch that changes nothing — the channel is already at its stop —
    /// leaves the pane exactly as it found it, pin included. Sizing past the end
    /// must not silently detach a pane from outer: nothing about its size was
    /// chosen here, and a pane that quietly stopped following would only be
    /// noticed the next time outer moved and this one did not.
    pub fn nudge_size(&mut self, key: theme::GradeKey, notches: f32, cx: &mut Context<Self>) {
        let outer = theme::outer_choice(cx);
        let mut grade = self.appearance.effective(&outer).grade;
        // A size dial always holds its own position; a dial left to the theme
        // has no position here to step from, so the turn does nothing.
        let Some(from) = grade.get(key) else {
            return;
        };
        let next = key.nudged(from, notches);
        if (next - from).abs() < f32::EPSILON {
            return;
        }
        grade.set(key, next);
        self.appearance
            .pin_grade(grade, theme::GradePins::only(key.into()));
        // Same contract as a paint pick: the pane has already changed, the
        // workspace just writes the layout down so the size survives a restart.
        cx.emit(PaintApplied);
        cx.notify();
    }

    /// ctrl+= / ctrl+- and the shifted pair: ctrl+wheel, from the keyboard.
    ///
    /// A key has no pointer, so the pane it sizes is the highlighted one, the
    /// pane holding the keyboard, and the dial is the one ctrl+wheel over its
    /// screen turns: the grid's text on the terminal face, the bench's type on
    /// the workbench, the document's zoom on the Document face.
    ///
    /// Two presses go up to the window instead, declined so they bubble: the
    /// shifted pair, because the outer scale is the window's, and any press
    /// while this pane is open in the FOCUS reader. The reader has a size of
    /// its own, and ctrl+wheel over it already steps that rather than this
    /// pane's text, which nobody can see behind the scrim.
    fn size_key(&mut self, size: crate::keylayer::Size, cx: &mut Context<Self>) -> Handled {
        let crate::keylayer::Size::Pane(notches) = size else {
            return Handled::Declined;
        };
        if self.being_read {
            return Handled::Declined;
        }
        // Read in the glow pane, the document is what these size, as they do
        // in the frame.
        if let Some(view) = self.reading_view(cx) {
            let step = if notches > 0.0 {
                crate::docview::ZoomStep::In
            } else {
                crate::docview::ZoomStep::Out
            };
            view.update(cx, |v, cx| v.zoom(step, cx));
            return Handled::Consumed;
        }
        match self.bench.face() {
            crate::workbench::Face::Terminal => {
                self.nudge_size(theme::GradeKey::TextSize, notches, cx);
            }
            crate::workbench::Face::Workbench => {
                self.nudge_size(theme::GradeKey::BenchSize, notches, cx);
            }
            crate::workbench::Face::Document => {
                if let Some(view) = self.doc_on_face().map(|d| d.view.clone()) {
                    let step = if notches > 0.0 {
                        crate::docview::ZoomStep::In
                    } else {
                        crate::docview::ZoomStep::Out
                    };
                    view.update(cx, |v, cx| v.zoom(step, cx));
                }
            }
        }
        Handled::Consumed
    }

    /// Which of this pane's size dials sits under `pos`, if the pane has been
    /// painted yet. Sugar over [`size_dial_at`] with the pane's own geometry.
    fn size_dial_under(&self, pos: gpui::Point<Pixels>) -> Option<theme::GradeKey> {
        size_dial_at(
            pos,
            *self.content_bounds.lock().unwrap(),
            self.bench.face() == crate::workbench::Face::Workbench,
        )
    }

    /// Take a wheel turn AS THE SIZE CHORD, if ctrl is held: resolve which of
    /// this pane's dials the pointer is standing on and turn it. Answers
    /// whether the turn WAS the chord, so every caller knows to stop there.
    ///
    /// The one place that decision lives, because a pane has more than one
    /// handler that sees a wheel and the chord has to mean the same thing in
    /// all of them. It did not: the bench paints a CAPTURE-phase hook
    /// ([`Self::bench_wheel`]) that runs ahead of every bubble listener and
    /// swallows the turn, so ctrl+wheel over the workbench scrolled the
    /// composer and never reached the pane root at all. The workbench was the
    /// one surface in the window whose own size dial could not be turned from
    /// it — and it still looked like it worked, because sizing the terminal
    /// and flipping back showed a resized bench.
    ///
    /// Sizing nothing is still taking the turn. A pane with no measured rect
    /// yet resolves no dial, and letting that fall through would size whatever
    /// happened to be behind it.
    ///
    /// A document under the pointer is what is under it, so it is asked
    /// first, and takes the turn as its own zoom. It used to be the pane's
    /// text dial there too, and the text behind the square grew while the
    /// brief in it stayed the size it was. Parker, 2026-09-25: *"When I am
    /// hovering over a floating doc to read the ctl+mouse wheel should resize
    /// THE DOC! not the pane underneath!"* Asking here rather than in one
    /// handler is what reaches the square over the workbench as well, whose
    /// capture hook ([`Self::bench_wheel`]) runs before the pane root's.
    ///
    /// The position is trusted to be over this pane. The FOCUS reader is the
    /// one caller whose pointer is over something else, and it never hands
    /// over a chord: it names the grid's dial itself.
    pub fn size_by_wheel(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) -> bool {
        if !ev.modifiers.control {
            return false;
        }
        if let Some(view) = self.doc_under(ev.position) {
            let notches = theme::wheel_notches(ev.delta);
            view.update(cx, |v, cx| v.zoom_by_wheel(notches, cx));
            cx.notify();
            return true;
        }
        if let Some(key) = self.size_dial_under(ev.position) {
            self.nudge_size(key, theme::wheel_notches(ev.delta), cx);
        }
        true
    }

    /// Scroll the terminal scrollback from a wheel event. Public so the FOCUS
    /// reading modal (rendered by the Workspace) can route its wheel events here:
    /// the modal's locking scrim `.occlude()`s the pane behind it and would
    /// otherwise swallow the wheel, leaving the mirror un-scrollable.
    pub fn scroll_by_wheel(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) {
        // ctrl+wheel is the SIZE gesture, not a scroll. The Workspace binds the
        // same chord to the outer cabinet; both handlers are bubble-phase, a
        // pane's is registered deeper, and gpui runs the deepest first — so
        // halting here is what keeps one flick from doing both jobs at once.
        if self.size_by_wheel(ev, cx) {
            cx.stop_propagation();
            return;
        }
        let dy = match ev.delta {
            gpui::ScrollDelta::Lines(l) => l.y * 3.0,
            gpui::ScrollDelta::Pixels(p) => f32::from(p.y) / self.cell_h,
        };
        self.scroll_accum += dy;
        let lines = self.scroll_accum.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_accum -= lines as f32;
        // Inverted (anchor-top) panes read "older is DOWN". Compute the gesture's
        // intent ONCE — "reveal older?" — so EVERY scroll leg honours the inversion,
        // not just the local-scrollback leg (Leg 3). This is the Claude alt-screen
        // fix: Leg 2 (arrow keys) previously sent the un-flipped arrow, so a physical
        // scroll-DOWN scrolled toward NEWER. See docs/spec/anchor-top-read.md §5.
        // Leg 3 keeps its own `-lines` flip below (it uses the exact line count).
        let up = (lines > 0) ^ self.paint_inverted; // true = reveal OLDER (app "up")
        let count = (lines.unsigned_abs() as usize).clamp(1, 8);

        let mode = self.session.term.lock().mode();
        // Diagnostic for the anchor-top read (see docs/spec/anchor-top-read.md §7).
        if std::env::var("TD_ANCHORDEBUG").is_ok() {
            eprintln!(
                "[anchor] scroll pane={:?} paint_inverted={} reveal_older={} mouse_mode={} alt_screen={} alt_scroll={} (spec §5)",
                self.mode,
                self.paint_inverted,
                up,
                mode.intersects(TermMode::MOUSE_MODE),
                mode.contains(TermMode::ALT_SCREEN),
                mode.contains(TermMode::ALTERNATE_SCROLL),
            );
        }
        // 1) The app has mouse reporting on (tmux, some TUIs) → send wheel button
        //    events so it handles the scroll itself.
        // 2) The app is on the ALTERNATE SCREEN with alternate-scroll (the default
        //    for Claude Code, less, man, vim) → translate the wheel to arrow keys,
        //    because the alt screen has NO scrollback for us to move. THIS is the
        //    fix: without it the wheel does nothing inside a full-screen app.
        // 3) Otherwise (a normal-screen shell) → scroll OUR scrollback as before;
        //    inverted anchor-top panes flip "older is down".
        if mode.intersects(TermMode::MOUSE_MODE) {
            let button = if up { 64 } else { 65 };
            // Where the pointer is: the program scrolls the part under it. The
            // FOCUS modal scrolls a pane its pointer is not over.
            let at = if self.on_the_grid(ev.position) {
                ev.position
            } else {
                self.last_mouse
            };
            let step = mouse::report(mode, button, self.program_cell(at), true);
            self.session.notifier.notify(step.repeat(count));
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            let app_cursor = mode.contains(TermMode::APP_CURSOR);
            let seq: &[u8] = match (up, app_cursor) {
                (true, false) => b"\x1b[A",
                (false, false) => b"\x1b[B",
                (true, true) => b"\x1bOA",
                (false, true) => b"\x1bOB",
            };
            let mut out = Vec::with_capacity(seq.len() * count);
            for _ in 0..count {
                out.extend_from_slice(seq);
            }
            self.session.notifier.notify(out);
        } else {
            // In inverted (anchor-to-top) mode "older is DOWN", so flip the sign.
            let d = if self.paint_inverted { -lines } else { lines };
            self.session.term.lock().scroll_display(Scroll::Delta(d));
            cx.notify();
        }
    }

    /// The most recent `cap` lines of this pane's grid (scrollback and screen) that
    /// `find` picks out, oldest first; blank lines are skipped. The cap is what
    /// keeps a search over many deep panes, run on every key, from stalling.
    fn matching_lines(
        &self,
        cap: usize,
        find: impl Fn(&str) -> Option<(i64, Vec<usize>)>,
    ) -> Vec<GridHit> {
        let term = self.session.term.lock();
        let bot = term.bottommost_line().0;
        let start = (bot - cap as i32 + 1).max(term.topmost_line().0);
        let mut hits = Vec::new();
        let (mut text, mut starts) = (String::new(), Vec::new());
        for line in start..=bot {
            read_row(term.row(Line(line)).iter(), &mut text, &mut starts);
            let read = text.trim_end();
            if read.is_empty() {
                continue;
            }
            let Some((score, positions)) = find(read) else {
                continue;
            };
            let (Some(&first), Some(&last)) = (positions.first(), positions.last()) else {
                continue;
            };
            // Up to where the next letter begins, so a wide one is taken whole.
            let next = starts[last..].iter().find(|s| **s > starts[last]);
            let end = next.map_or(starts[last], |next| next - 1);
            hits.push(GridHit {
                line,
                text: read.to_string(),
                score,
                columns: (starts[first], end),
                positions,
            });
        }
        hits
    }

    /// Fuzzy-search this pane's grid for `needle`: the find panel's search.
    pub fn search_grid(&self, needle: &str, cap: usize) -> Vec<GridHit> {
        self.matching_lines(cap, |line| fuzzy_match(line, needle))
    }

    /// Search this pane's grid for exactly `needle`, capitals aside: the MCP `grep`
    /// tool, where an agent wants the words it asked for. One hit per line, at the
    /// first place it stands.
    pub fn grep_grid(&self, needle: &str, cap: usize) -> Vec<GridHit> {
        self.matching_lines(cap, |line| exact_match(line, needle))
    }

    /// Scroll this pane so grid line `line` sits at the top of the viewport, and
    /// (when `sel` is given) select that inclusive column span so a find-jump
    /// lands with the hit highlighted. Mirrors `scroll_to_human`'s offset math.
    pub fn scroll_to_line(
        &mut self,
        line: i32,
        sel: Option<(usize, usize)>,
        cx: &mut Context<Self>,
    ) {
        {
            let mut term = self.session.term.lock();
            let hist = term.history_size() as i32;
            let off = (-line).clamp(0, hist);
            let cur = term.display_offset() as i32;
            term.scroll_display(Scroll::Delta(off - cur));
            if let Some((lo, hi)) = sel {
                let a = TermPoint::new(Line(line), Column(lo));
                let b = TermPoint::new(Line(line), Column(hi));
                term.start_selection(SelectionType::Simple, a, Side::Left);
                term.update_selection(b, Side::Right);
            }
        }
        cx.notify();
    }

    /// Part 1: grid-line indices (alacritty `Line.0`) of the user's own input
    /// lines across the full scrollback + screen, oldest→newest. Only the first
    /// columns are read (the prompt caret sits at the line start), so a scan is
    /// cheap even on deep history. Agent panes only — call sites gate on mode.
    fn human_line_indices(&self) -> Vec<i32> {
        let term = self.session.term.lock();
        let grid = &*term;
        let cols = grid.columns().min(24); // prompt caret is near the start
        let mut out = Vec::new();
        for l in grid.topmost_line().0..=grid.bottommost_line().0 {
            let row = grid.row(Line(l));
            let mut s = String::with_capacity(cols);
            for c in 0..cols {
                let ch = row[Column(c)].c;
                s.push(if ch == '\0' { ' ' } else { ch });
            }
            if is_human_input_line(&s) && s.trim_start().chars().skip(1).any(|c| !c.is_whitespace())
            {
                out.push(l);
            }
        }
        out
    }

    /// Part 1: jump the viewport to the previous (`next = false`) or next
    /// (`next = true`) of *your own* messages. The viewport top is grid line
    /// `-display_offset`; we step to the nearest human line above/below it and
    /// scroll so it lands at the top. Stepping past the newest snaps to live.
    /// Driven by the optional ▲/▼ header buttons; Ctrl+↑/↓ opens transcript turns.
    pub fn scroll_to_human(&mut self, next: bool, cx: &mut Context<Self>) {
        // In the anchor-top INVERTED read the newest message sits at the TOP, so
        // the ▲/▼ directions flip: "up" steps toward NEWER, "down"
        // toward OLDER — the opposite of the default bottom-anchored read. The
        // overshoot snap-to-live still lands on the newest (rendered at top).
        let next = next ^ self.paint_inverted;
        // A full-screen agent TUI (Claude Code 2.x paints on the ALTERNATE
        // screen) keeps its own scrollback and leaves the terminal none: our
        // grid history is empty, so there are no `❯` lines to walk and this
        // used to be a silent no-op. Drive the AGENT's scrollback instead.
        if self
            .session
            .term
            .lock()
            .mode()
            .contains(TermMode::ALT_SCREEN)
        {
            self.seek_agent_prompt(next, cx);
            return;
        }
        let idx = self.human_line_indices();
        if idx.is_empty() {
            return;
        }
        let mut term = self.session.term.lock();
        let top = -(term.display_offset() as i32);
        let target = if next {
            idx.iter().copied().filter(|&l| l > top).min()
        } else {
            idx.iter().copied().filter(|&l| l < top).max()
        };
        match target {
            Some(l) => {
                let hist = term.history_size() as i32;
                let off = (-l).clamp(0, hist);
                let cur = term.display_offset() as i32;
                term.scroll_display(Scroll::Delta(off - cur));
            }
            // Already at/below the newest message → snap to the live bottom.
            None if next => term.scroll_display(Scroll::Bottom),
            None => {}
        }
        drop(term);
        cx.notify();
    }

    /// Grid lines (alacritty `Line.0`) across scrollback and screen that read
    /// as an error report ([`crate::navkeys::looks_like_error`]), oldest first.
    /// A run of error lines (a compiler's message and its context) counts once,
    /// at its first line, so one press is one error rather than one line.
    fn error_line_indices(&self) -> Vec<i32> {
        let term = self.session.term.lock();
        let grid = &*term;
        let cols = grid.columns().min(200);
        let mut out = Vec::new();
        let mut prev = false;
        for l in grid.topmost_line().0..=grid.bottommost_line().0 {
            let row = grid.row(Line(l));
            let mut s = String::with_capacity(cols);
            for c in 0..cols {
                let ch = row[Column(c)].c;
                s.push(if ch == '\0' { ' ' } else { ch });
            }
            let hit = crate::navkeys::looks_like_error(&s);
            if hit && !prev {
                out.push(l);
            }
            prev = hit;
        }
        out
    }

    /// Alt+E: scroll to the nearest error line above the top of the view
    /// (`older`), or below it (Alt+Shift+E), and put it at the top. With none
    /// that way the pane says so rather than doing nothing, because a key that
    /// silently does nothing reads as a key that is broken. On the alternate
    /// screen the program owns the view and there is no history to search.
    /// Returns where it went, for the tests.
    pub(crate) fn jump_error(&mut self, older: bool, cx: &mut Context<Self>) -> Option<i32> {
        let older = older ^ self.paint_inverted;
        if self
            .session
            .term
            .lock()
            .mode()
            .contains(TermMode::ALT_SCREEN)
        {
            return None;
        }
        let idx = self.error_line_indices();
        let top = -(self.session.term.lock().display_offset() as i32);
        let target = crate::navkeys::nearest(&idx, top, older);
        match target {
            Some(l) => self.scroll_to_line(l, None, cx),
            None => {
                let ui = crate::lang::current().strings().ui;
                let text = if older {
                    ui.nav_err_none_older
                } else {
                    ui.nav_err_none_newer
                };
                self.say(text.to_string(), None, cx);
            }
        }
        target
    }

    /// Alt+[: enter scroll mode, or leave it for the live bottom.
    pub(crate) fn toggle_scroll_mode(&mut self, cx: &mut Context<Self>) {
        if self.scroll_mode {
            self.leave_scroll_mode(cx);
        } else {
            self.scroll_mode = true;
            cx.notify();
        }
    }

    fn leave_scroll_mode(&mut self, cx: &mut Context<Self>) {
        self.scroll_mode = false;
        let alt = self
            .session
            .term
            .lock()
            .mode()
            .contains(TermMode::ALT_SCREEN);
        if !alt {
            self.session.term.lock().scroll_display(Scroll::Bottom);
        }
        cx.notify();
    }

    /// The grid lines `[` and `]` step between: your own turns (in an agent
    /// pane) and error lines, oldest first. A shell's commands are not among
    /// them: Terminal Delight does not read the prompt marks a shell can emit.
    fn block_line_indices(&self) -> Vec<i32> {
        let mut lines = self.error_line_indices();
        if self.mode.is_agent() {
            lines.extend(self.human_line_indices());
        }
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    /// Scroll a full-screen program (Claude Code paints on the alternate
    /// screen and keeps its own history) by asking it, the way the ▲/▼
    /// buttons do: wheel notches when it reports the mouse, else its page key.
    fn nudge_program(&mut self, older: bool, notches: usize) {
        let mode = self.session.term.lock().mode();
        let bytes = if mode.intersects(TermMode::MOUSE_MODE) {
            wheel_step_bytes(older, mode.contains(TermMode::SGR_MOUSE)).repeat(notches.max(1))
        } else if older {
            b"\x1b[5~".to_vec()
        } else {
            b"\x1b[6~".to_vec()
        };
        self.session.notifier.notify(bytes);
    }

    /// One key in scroll mode. Every plain key stops here, used or not, so
    /// nothing typed lands in a program whose output the person scrolled away
    /// from.
    pub(crate) fn scroll_motion_key(
        &mut self,
        motion: Option<crate::navkeys::ScrollMotion>,
        cx: &mut Context<Self>,
    ) {
        use crate::navkeys::ScrollMotion as M;
        let Some(motion) = motion else {
            return;
        };
        let ui = crate::lang::current().strings().ui;
        let alt = self
            .session
            .term
            .lock()
            .mode()
            .contains(TermMode::ALT_SCREEN);
        if alt {
            let half = (self.session.term.lock().screen_lines() / 2).max(1);
            match motion {
                M::Lines(n) => self.nudge_program(n > 0, n.unsigned_abs() as usize),
                M::PageUp => self.nudge_program(true, half),
                M::PageDown => self.nudge_program(false, half),
                M::Turn { older } | M::Block { older } => self.seek_agent_prompt(!older, cx),
                M::Exit => self.leave_scroll_mode(cx),
                M::Find => {
                    self.leave_scroll_mode(cx);
                    cx.emit(OpenFind { global: false });
                }
                M::Top | M::Bottom | M::Error { .. } => {
                    self.say(ui.nav_scroll_owned.to_string(), None, cx);
                }
            }
            cx.notify();
            return;
        }
        let top = -(self.session.term.lock().display_offset() as i32);
        match motion {
            M::Lines(n) => self.session.term.lock().scroll_display(Scroll::Delta(n)),
            M::PageUp => self.session.term.lock().scroll_display(Scroll::PageUp),
            M::PageDown => self.session.term.lock().scroll_display(Scroll::PageDown),
            M::Top => self.session.term.lock().scroll_display(Scroll::Top),
            M::Bottom => self.session.term.lock().scroll_display(Scroll::Bottom),
            M::Block { older } => {
                match crate::navkeys::nearest(&self.block_line_indices(), top, older) {
                    Some(l) => self.scroll_to_line(l, None, cx),
                    None => self.say(ui.nav_no_blocks.to_string(), None, cx),
                }
            }
            M::Turn { older } => self.scroll_to_human(!older, cx),
            M::Error { older } => {
                self.jump_error(older, cx);
            }
            M::Find => {
                self.leave_scroll_mode(cx);
                cx.emit(OpenFind { global: false });
            }
            M::Exit => self.leave_scroll_mode(cx),
        }
        cx.notify();
    }

    fn scroll_key(&mut self, k: &crate::keylayer::Key, cx: &mut Context<Self>) -> Handled {
        let motion = crate::navkeys::scroll_motion(k.key, k.shift);
        self.scroll_motion_key(motion, cx);
        Handled::Consumed
    }

    /// The ▲/▼ header buttons in an agent pane whose TUI owns the
    /// whole screen. On the alternate screen there is no terminal-side history to
    /// move a viewport through, so we ask the AGENT to scroll and watch what it
    /// repaints, stepping until one of the human's own prompt lines (`❯`/`>`)
    /// reaches the top row. The input is a synthetic WHEEL notch, never an arrow
    /// key: Claude Code binds ↑/↓ to prompt-history recall, so arrows would
    /// rewrite the composer instead of scrolling. If the app never asked for
    /// mouse reports we fall back to PageUp/PageDown, which it maps to a
    /// half-screen scroll — a coarser landing, but still nothing typed.
    fn seek_agent_prompt(&mut self, next: bool, cx: &mut Context<Self>) {
        if self.seeking {
            return;
        }
        let mode = self.session.term.lock().mode();
        let up = !next; // "previous message" = scroll toward OLDER output
        let (step, coarse) = if mode.intersects(TermMode::MOUSE_MODE) {
            (
                wheel_step_bytes(up, mode.contains(TermMode::SGR_MOUSE)),
                false,
            )
        } else if up {
            (b"\x1b[5~".to_vec(), true)
        } else {
            (b"\x1b[6~".to_vec(), true)
        };
        // A line-at-a-time walk needs a long leash (one agent turn can be hundreds
        // of rows); half-screen jumps need very few. Either way the walk is
        // bounded, and a screen that stops changing means we reached the end of
        // the agent's own scrollback.
        let max_steps = if coarse { 24 } else { 400 };
        self.seeking = true;
        let keys0 = self.keys_pressed;
        let mouse0 = mode.intersects(TermMode::MOUSE_MODE);
        cx.spawn(async move |this, cx| {
            let mut stalls = 0;
            for _ in 0..max_steps {
                let before = match this.update(cx, |view: &mut TerminalView, _cx| {
                    // Re-check before every write: the walk can run for half a
                    // minute, and a person typing or the program leaving its
                    // mouse mode means the next scroll step is no longer ours
                    // to send (issue #322).
                    let mouse = view
                        .session
                        .term
                        .lock()
                        .mode()
                        .intersects(TermMode::MOUSE_MODE);
                    if !seek_may_continue(keys0, view.keys_pressed, mouse0, mouse) {
                        return None;
                    }
                    view.session.notifier.notify(step.clone());
                    Some(view.screen_signature())
                }) {
                    Ok(Some(sig)) => sig,
                    Ok(None) => break,
                    Err(_) => return, // pane closed mid-walk
                };
                // Wait for the agent to actually repaint before reading the top
                // row — a busy turn must not let us race ahead of its redraw.
                let mut painted = false;
                for _ in 0..14 {
                    cx.background_executor()
                        .timer(Duration::from_millis(6))
                        .await;
                    match this.update(cx, |view: &mut TerminalView, _cx| view.screen_signature()) {
                        Ok(sig) if sig != before => {
                            painted = true;
                            break;
                        }
                        Ok(_) => {}
                        Err(_) => return,
                    }
                }
                if !painted {
                    stalls += 1;
                    if stalls >= 3 {
                        break; // top (or bottom) of the agent's scrollback
                    }
                    continue;
                }
                stalls = 0;
                match this.update(cx, |view: &mut TerminalView, _cx| view.top_is_human(coarse)) {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(_) => return,
                }
            }
            let _ = this.update(cx, |view: &mut TerminalView, cx| {
                view.seeking = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// A fingerprint of the visible screen — cheap enough to poll during a seek,
    /// and all we need to tell "the agent repainted" from "nothing moved".
    fn screen_signature(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for row in self.live_rows().iter() {
            row.hash(&mut h);
        }
        h.finish()
    }

    /// Has one of the human's own prompt lines arrived at the top of the screen?
    /// The line walk tests the first two rows (a one-line step lands the prompt
    /// exactly at the top); the coarse PageUp fallback accepts a hit anywhere in
    /// the upper half, since a half-screen jump cannot place it precisely. Empty
    /// carets (the live composer, which every agent paints) never count.
    fn top_is_human(&self, coarse: bool) -> bool {
        let rows = self.live_rows();
        let depth = if coarse { (rows.len() / 2).max(1) } else { 2 };
        rows.iter().enumerate().take(depth).any(|(i, r)| {
            is_human_input_line(r)
                && !rows.hints.contains(&i)
                && !r
                    .trim_start()
                    .trim_start_matches(|c| {
                        matches!(c, '\u{276f}' | '›' | '>' | '\u{258c}' | '\u{00b7}' | ' ')
                    })
                    .trim()
                    .is_empty()
        })
    }

    /// Map a logical grid `point` to a `(painted_row, col)` visual position under
    /// the current inverted permutation `perm` (`perm[p]` = grid viewport row drawn
    /// at painted row `p`). The viewport row is `point.line + display_offset`,
    /// clamped on-screen; the painted row is the `perm` slot that draws it.
    fn point_to_painted(
        &self,
        point: TermPoint,
        perm: &[usize],
        display_offset: usize,
    ) -> (usize, usize) {
        let rows = self.grid.rows.max(1);
        let vr = (point.line.0 + display_offset as i32).clamp(0, rows as i32 - 1) as usize;
        let painted = perm
            .iter()
            .position(|&g| g == vr)
            .unwrap_or_else(|| vr.min(rows - 1));
        (painted, point.column.0)
    }

    /// #149: re-apply the current selection to already-permuted `lines` in VISUAL
    /// (painted) order. styled_lines skipped the logical highlight in inverted
    /// mode; here every painted row in the visual span between the two drag
    /// endpoints is inverted, so a cross-section drag fills the cells you SEE
    /// (not the whole reversed blocks a logical range would cover).
    fn apply_visual_selection(
        &self,
        lines: &mut [(String, Vec<TextRun>)],
        perm: &[usize],
        th: &Theme,
    ) {
        let (start, end, is_block, display_offset) = {
            let term = self.session.term.lock();
            let Some(range) = term.selection_range() else {
                return;
            };
            (
                range.start,
                range.end,
                range.is_block,
                term.display_offset(),
            )
        };
        let a = self.point_to_painted(start, perm, display_offset);
        let b = self.point_to_painted(end, perm, display_offset);
        let last_col = self.grid.cols.saturating_sub(1);
        // Match styled_lines' resolved INVERSE default background so the
        // visual highlight is the same colour as the non-inverted selection.
        let default_bg = terminal_background(th);
        for (p, c_lo, c_hi) in visual_selection_spans(a, b, last_col, is_block) {
            if let Some(row) = lines.get_mut(p) {
                invert_run_range(row, c_lo, c_hi, default_bg);
            }
        }
    }

    /// #149: the selected text in VISUAL reading order for an inverted pane — walk
    /// the painted-row span and read each row's grid cells through `paint_to_grid`,
    /// so what-you-copy == what-you-see. `None` when nothing is selected. The
    /// default (non-inverted) path keeps alacritty's logical `selection_to_string`.
    fn visual_selection_to_string(&self) -> Option<String> {
        let perm = self.paint_to_grid.as_ref()?;
        let rows = self.grid.rows;
        let cols = self.grid.cols;
        let (start, end, is_block, display_offset, grid) = {
            let term = self.session.term.lock();
            let range = term.selection_range()?;
            let content = term.renderable_content();
            let display_offset = content.display_offset;
            let mut grid = vec![vec![String::new(); cols]; rows];
            for indexed in content.display_iter {
                let r = indexed.point.line.0 + display_offset as i32;
                if r < 0 || r as usize >= rows {
                    continue;
                }
                let c = indexed.point.column.0;
                if c < cols {
                    push_cell(&mut grid[r as usize][c], &indexed.cell);
                }
            }
            (range.start, range.end, range.is_block, display_offset, grid)
        };
        let a = self.point_to_painted(start, perm, display_offset);
        let b = self.point_to_painted(end, perm, display_offset);
        let last_col = cols.saturating_sub(1);
        let mut out = String::new();
        for (p, c_lo, c_hi) in visual_selection_spans(a, b, last_col, is_block) {
            let g = *perm.get(p).unwrap_or(&p);
            if g >= rows {
                continue;
            }
            let line = grid[g][c_lo..=c_hi].concat();
            out.push_str(line.trim_end());
            out.push('\n');
        }
        let out = out.trim_end_matches('\n').to_string();
        (!out.is_empty()).then_some(out)
    }

    /// Copy the current selection to the system clipboard (no-op if empty). In an
    /// inverted (anchor-to-top) pane the copy follows VISUAL reading order (#149).
    /// The current selection as clipboard-ready text: pick the right extractor
    /// for the pane's paint mode (inverted read vs. native logical order), then
    /// smart-reflow so app-hard-wrapped agent output pastes as logical lines
    /// (see `reflow_wrapped_copy`). Returns `None` for an empty selection. One
    /// entry point so every copy surface — Ctrl+C, cut, select-to-PRIMARY —
    /// yields identical text.
    fn selection_clipboard_text(&self) -> Option<String> {
        let raw = if self.paint_inverted {
            self.visual_selection_to_string()
        } else {
            self.session.term.lock().selection_to_string()
        }?;
        if raw.is_empty() {
            return None;
        }
        Some(reflow_wrapped_copy(&raw, self.grid.cols))
    }

    /// Put the agent's typed prompt on the clipboard, if it has one: the ctrl+c
    /// that is about to clear it becomes a cut (see [`agent_draft`]). A shell,
    /// an empty prompt or a screen with no prompt leaves the clipboard alone.
    fn save_agent_draft(&self, cx: &mut Context<Self>) {
        if !self.mode.is_agent() {
            return;
        }
        let draft = self.agent_draft_now();
        let mut images = self.draft_images.borrow_mut();
        if let Some(text) = draft {
            // One last look first: a ctrl+c straight after a paste can beat
            // the watcher to the tag the agent has just drawn.
            images.observe(&draft_images::tag_set(&text), Instant::now());
            let text = images.restore(&text);
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
        images.clear();
    }

    /// The words typed into the agent's prompt as the screen shows them now
    /// (see [`agent_draft`]), or `None` when there is no prompt to read.
    fn agent_draft_now(&self) -> Option<String> {
        let (rows, cursor) = {
            let term = self.session.term.lock();
            let mut rows = Vec::with_capacity(term.screen_lines());
            term.for_each_row(Line(0), term.bottommost_line(), |_, cells| {
                rows.push(
                    cells
                        .iter()
                        .filter(|c| {
                            !c.flags.intersects(
                                Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
                            )
                        })
                        .map(|c| {
                            if c.flags.contains(Flags::DIM) || c.c == '\0' {
                                ' '
                            } else {
                                c.c
                            }
                        })
                        .collect::<String>(),
                )
            });
            (rows, term.cursor().point.line.0)
        };
        let cursor = usize::try_from(cursor).ok()?;
        agent_draft(&rows, cursor, self.grid.cols)
    }

    /// Paste image files' paths into the terminal, and in an agent's prompt
    /// remember which `[Image #n]` each one becomes (see `draft_images`).
    ///
    /// The tags on screen are read before the paste goes, so a tag already
    /// there is never taken for this one; a watcher then looks every
    /// [`DRAFT_IMAGE_LOOK`] until the agent has drawn the new tags or
    /// `draft_images::WAIT` runs out. It runs only after an image paste.
    fn paste_image_paths(&self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        let text = crate::workbench::paths_as_words(paths);
        if self.mode.is_agent() && draft_images::trackable(paths) {
            let before = self
                .agent_draft_now()
                .map(|d| draft_images::tag_set(&d))
                .unwrap_or_default();
            let now = Instant::now();
            let mut images = self.draft_images.borrow_mut();
            for path in paths {
                images.pasted(path.display().to_string(), before.clone(), now);
            }
            if !images.watching {
                images.watching = true;
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(DRAFT_IMAGE_LOOK).await;
                    let waiting = this.update(cx, |view, _| {
                        let tags = view
                            .agent_draft_now()
                            .map(|d| draft_images::tag_set(&d))
                            .unwrap_or_default();
                        let mut images = view.draft_images.borrow_mut();
                        let waiting = images.observe(&tags, Instant::now());
                        images.watching = waiting;
                        waiting
                    });
                    if !matches!(waiting, Ok(true)) {
                        break;
                    }
                })
                .detach();
            }
        }
        self.paste_text(&text);
    }

    /// The copy chords and the right-click tray's Copy: what is selected in the
    /// box being written, then on the bench, then in the terminal. With nothing
    /// selected on the bench, a box being written is copied whole, as Ctrl+C
    /// copies it.
    fn copy_what_is_selected(&mut self, cx: &mut Context<Self>) {
        let writing = self.bench.face() == crate::workbench::Face::Workbench;
        if writing && self.bench_copy_draft_selection(cx)
            || self.bench_copy(cx)
            || writing && self.bench_copy_draft(false, cx)
        {
            return;
        }
        self.copy_selection(cx);
    }

    fn copy_selection(&self, cx: &mut Context<Self>) {
        let text = self.selection_clipboard_text();
        if let Some(text) = text {
            if !text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                // Mirror to the X11 PRIMARY selection so middle-click paste works
                // in other apps. No-op on platforms without a primary selection.
                cx.write_to_primary(ClipboardItem::new_string(text));
            }
        }
    }
    /// Cut: copy the selection to the clipboard, then erase it from the line
    /// being typed when it lies on that line — the same erase Backspace makes
    /// over a selection ([`Self::erase_selection_keys`]). Anywhere else it is a
    /// plain copy, so a cut over history can never touch the buffer. Bound to
    /// Ctrl+X, and only when something is selected (so a bare Ctrl+X still
    /// reaches the shell as the readline prefix key).
    fn cut_selection(&mut self, cx: &mut Context<Self>) {
        let text = match self.selection_clipboard_text() {
            Some(t) => t,
            None => return,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        cx.write_to_primary(ClipboardItem::new_string(text));
        if let Some(keys) = self.erase_selection_keys() {
            self.send(keys, cx);
        }
        cx.notify();
    }

    /// The keys that erase the selection from the line being typed, or `None`
    /// when the selection is not on that line.
    ///
    /// Soft-wrapped rows form one editable line. A selection crossing explicit
    /// newlines must span the cursor's row; unrelated history is only copied.
    /// The view must be at the bottom. And
    /// not a full-screen program unless it is an agent: in `less` or `vim` the
    /// arrow keys scroll or move rather than walk a caret through a line, but
    /// Claude Code draws its prompt on the alternate screen too, with the
    /// cursor parked at its caret, and that prompt is exactly where a person
    /// selects and deletes.
    fn erase_selection_keys(&self) -> Option<Vec<u8>> {
        let term = self.session.term.lock();
        let mode = term.mode();
        if term.display_offset() != 0
            || (mode.contains(TermMode::ALT_SCREEN) && !self.mode.is_agent())
        {
            return None;
        }
        input_edit::selection_keys(&term)
    }
    /// Paste the clipboard into the PTY, honouring bracketed-paste mode.
    ///
    /// Only while the terminal is showing. Behind a document or the workbench a
    /// paste would land where nobody can see it, and a shell runs each line of
    /// one it was not told is a paste. An agent's bench takes the paste itself
    /// ([`Self::bench_takes_paste`]); a shell's keeps it, as it keeps a letter.
    fn paste_clipboard(&self, cx: &mut Context<Self>) {
        if self.bench.face() != crate::workbench::Face::Terminal {
            return;
        }
        if self.clipboard_holds_an_image() {
            if let Some(path) = self.clipboard_image_path() {
                self.paste_image_paths(&[path.into()], cx);
            } else {
                eprintln!("terminal-delight: could not read the clipboard image");
            }
            return;
        }
        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
            self.paste_text(&text);
        }
    }

    /// Paste text that did not come from the clipboard — a dropped file's
    /// path — into the PTY on the same terms, bracketing included.
    ///
    /// Bracketed because the far end asked to be told: an editor that turns
    /// paste bracketing on is an editor that will treat these bytes as
    /// content rather than as keys, which is exactly what a dropped path is.
    /// What the text may carry is `paste_bytes`'s decision, not this one's.
    fn paste_text(&self, text: &str) {
        let bracketed = self
            .session
            .term
            .lock()
            .mode()
            .contains(TermMode::BRACKETED_PASTE);
        let bytes = paste_bytes(text, bracketed);
        if bytes.is_empty() {
            return;
        }
        self.person_key_ms.set(Some(crate::prompt::now_ms()));
        self.session.notifier.notify(bytes);
    }
    fn has_selection(&self) -> bool {
        self.session
            .term
            .lock()
            .selection_to_string()
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    }
    /// Clear the saved scrollback history. This is NOT the shell's Ctrl+L (which
    /// just clears the visible screen) — it drops the lines you scroll back to.
    fn clear_scrollback(&self, cx: &mut Context<Self>) {
        {
            let mut term = self.session.term.lock();
            term.clear_history();
            term.scroll_display(Scroll::Bottom);
        }
        cx.notify();
    }

    /// Acknowledge the "agent finished" bell: clear the flag (tab badge and
    /// "● done" status revert) and stop a ping still sounding. Fired on the
    /// focus-in edge — looking at the pane IS the acknowledgement — and by the
    /// workspace when a notification click jumps here (the jump focuses the
    /// pane, so this is also just the focus edge arriving).
    pub fn ack_bell(&mut self, cx: &mut Context<Self>) {
        if !self.bell {
            return;
        }
        self.bell = false;
        self.bell_blocked = false;
        self.bell_line = None;
        self.bell_player.stop();
        self.not_thinking_since = None;
        cx.notify();
    }

    /// When this pane's rail lane was last seen to change, or `None` when it has
    /// not been seen to change yet. The rail draws `None` as a dash; rendering
    /// it as a zero age would be the same defect as the idle fallback.
    pub fn attention_since(&self) -> Option<Instant> {
        self.attention_since
    }

    /// This pane's agent state as of the last 120ms scan. Free to ask every
    /// frame — see the field for why it is cached rather than parsed on demand.
    pub fn rail_state(&self) -> crate::hud::AgentState {
        self.rail_state
    }

    /// The screen line behind whatever this pane is asking for, or `None`.
    ///
    /// The prompt wins over the wall when a pane somehow has both, matching the
    /// badge precedence exactly: a live question outranks a rung bell, so the
    /// quote must be of the thing the row is about. Two quotes on one row would
    /// be a second ranking, which is the thing the rail spent Slice 2 removing.
    ///
    /// A clean finish returns `None` and the row draws no quote. That is not a
    /// gap to fill later: a review-ready row exists *because a turn ended*, and
    /// no single line on the screen is the reason.
    /// Record what this pane's agent says it produced, or withdraw it.
    ///
    /// Takes no `cx` and notifies nothing: the rail reads this while painting,
    /// and the MCP apply path that calls it already notifies. A second notify
    /// here would repaint the window twice for one write.
    pub fn declare_deliverable(&mut self, d: Option<crate::attention::Deliverable>) {
        self.deliverable = d;
    }

    /// What this pane's last turn produced, if its agent declared anything.
    pub fn deliverable(&self) -> Option<crate::attention::Deliverable> {
        self.deliverable.clone()
    }

    pub fn attention_evidence(&self) -> Option<String> {
        if self.needs_input {
            return self.needs_input_line.clone();
        }
        self.bell.then(|| self.bell_line.clone()).flatten()
    }

    /// Answer the prompt that is on screen: the person has engaged, so the
    /// needs-you flag drops and cannot re-arm while that screen is still showing.
    ///
    /// The bell has had a clearing edge since [`Self::ack_bell`]. The live prompt
    /// had none, which is how a stopped agent could hold the ❓ pulse for as long
    /// as its question stayed the visible tail — the scan re-asserts it 120ms
    /// later from the very rows the person just dealt with. Fired from the key
    /// handler beside the bell acknowledgement, because typing at a prompt IS
    /// the answer to it.
    pub fn ack_needs_input(&mut self, cx: &mut Context<Self>) {
        if !self.needs_input {
            return;
        }
        let answered = rows_fingerprint(&self.recent_lines(PROMPT_TAIL_ROWS));
        self.answered_on = Some(answered);
        // Recorded above, and then NOT cleared below, when the channel is
        // still holding a round.
        //
        // Typing answers the SCREEN's prompt. It does not answer a round the
        // hook carried: that ends when the round ends, and until then this
        // flag is not this edge's to drop. The 120ms scan sets it from
        // `screen || channel` (see the scan in `Workspace`), and this edge
        // used to clear it from the screen half alone — so every keystroke put
        // the tab badge and the rail lane out and the next scan put them back,
        // once per key, for as long as a question stayed open. Parker, watching
        // his own pane on 2026-09-21: *"it should PERSIST WITHOUT BLINKING ON
        // KEYSTROKE.. until the question SET is actually submitted"*, which is
        // this predicate exactly — `has_open_question` is false once every
        // question has an answer, or the round is sent, or it has ended.
        if self.wb_channel.has_open_question() {
            return;
        }
        self.needs_input = false;
        cx.emit(AgentWorkingChanged);
        cx.notify();
    }

    /// Commit an in-flight header rename (if any) and leave edit mode — the
    /// "click off saves" behaviour, on the same terms as the tab strip. An
    /// empty name clears back to the terminal's own OSC title.
    pub fn commit_rename(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(buf) = self.renaming.take() else {
            return false;
        };
        self.name = (!buf.trim().is_empty()).then(|| buf.trim().to_string());
        cx.emit(PaneRenamed);
        cx.notify();
        true
    }

    /// `TD_HITDEBUG`: a press that stopped at `branch` before it reached the
    /// click table. A modified click that never printed its `[doc-hit]`
    /// decision still says where it went, so "Alt+click did nothing" can be
    /// told apart from "something on the glass took the press first". Nothing
    /// is read or printed unless the variable is set.
    fn trace_press_taken(branch: &str, ev: &MouseDownEvent) {
        if std::env::var_os("TD_HITDEBUG").is_some() {
            eprintln!(
                "[doc-hit] taken by {branch} before the click table: button={:?} held={}",
                ev.button,
                held_mods(click_mods(ev.modifiers))
            );
        }
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Any press that is not the rename box itself (which stops propagation)
        // closes the rename and saves it — including a press inside this pane's
        // own grid, which the workspace's click-off sweep never sees when this
        // pane swallows the event for a sticky note or its context menu.
        if self.renaming.is_some() {
            self.commit_rename(cx);
        }
        if std::env::var("TD_KEYDEBUG").is_ok() {
            eprintln!("pane mousedown at {:?}", ev.position);
        }
        // Clicking into a terminal makes it the focused leaf, so keystrokes and
        // the split buttons (which target the focused pane) follow the pane the
        // user is actually working in — not whichever pane happened to start focused.
        window.focus(&self.focus_handle, cx);
        // A click is attention even when it makes no focus EDGE (a bell that
        // latched while this pane already held idle focus froze the ✅ badge —
        // the edge never came). ack_bell is a no-op when nothing is latched.
        self.ack_bell(cx);
        // THE DOCUMENT FACE, through the same inverse. The whole screen is the
        // document, so every press on it is the document's — a selection in
        // the hidden grid, or the copy/paste tray offering the hidden shell's
        // links, would be acting on something nobody can see. First of all,
        // because nothing else is drawn on that face: no square, no bench.
        if self.doc_face_press(ev, window, cx) {
            Self::trace_press_taken("the document face", ev);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // THE FLOATING SQUARE lies over the grid, over the note and over the
        // bench, so a press on it is its own and never the surface's behind
        // it: a click on a picture must not start a selection nobody can see,
        // and on the bench it must not press the card the square covers. Asked
        // FIRST for that reason — the bench branch below takes every press on
        // its face. Found through the warp's inverse for the bench's reason,
        // against zones its strip and body recorded as they painted. A right
        // press is the square's too: the copy/paste tray would otherwise offer
        // the link HIDDEN under it.
        if let Some((zone, flat)) = self.float_hit(ev.position) {
            Self::trace_press_taken("the floating square", ev);
            if ev.button == MouseButton::Left {
                self.float_press(zone, flat, ev, window, cx);
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // THE BENCH, through the warp's inverse.
        //
        // The bench is bent by the same barrel post-pass as the grid, and gpui
        // hit-tests the flat tree — so a button drawn inside a bent tube is
        // clicked where it is not. The grid survives that because its clicks
        // go through `viewport_cell`, which un-bends the point; this is the
        // same move for a tree of controls. Every bench element records its
        // flat rectangle as it paints, the pointer is un-bent here with the
        // pane's own curvature, and the flat point is looked up. No bench
        // element carries a gpui click handler of its own any more.
        if ev.button == MouseButton::Left && self.bench.face() == crate::workbench::Face::Workbench
        {
            let landed = self.bench_hit_at(ev.position);
            // An open dial menu eats this click first — see
            // [`TerminalView::bench_dismiss_dial`]. Before the `if let`,
            // because a click on the bench's empty background lands on no
            // zone and would otherwise never be seen at all.
            if self.bench_dismiss_dial(landed.as_ref().map(|(hit, _)| hit), cx) {
                Self::trace_press_taken("the bench's open dial menu", ev);
                cx.stop_propagation();
                return;
            }
            // Alt or Ctrl on an artifact: the terminal's click table, so Alt
            // means the floating square and Ctrl+Alt a pane beside, here as on
            // the grid. Shift is left to the bench, where it extends a
            // selection. See `bench_doc_click`.
            if (ev.modifiers.alt || ev.modifiers.control)
                && self.bench_doc_click(
                    ev.position,
                    click_mods(ev.modifiers),
                    landed.as_ref().map(|(hit, _)| hit),
                    cx,
                )
            {
                Self::trace_press_taken("a document on the bench", ev);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            // Every press on the bench goes through here now, including one
            // that landed on nothing: "on the bench but on nothing" is where
            // a selection starts, and it used to fall through and begin a
            // selection in the TERMINAL GRID behind the bench — invisible,
            // and the slot this takes.
            if self.bench_press_at(ev.position, landed, window, cx) {
                Self::trace_press_taken("the bench", ev);
                cx.stop_propagation();
                return;
            }
        }
        // The note is a physical object lying on the glass, so a click lands on
        // it before anything underneath: the bottom-left corner tears it off,
        // anywhere else picks the pen back up. Resolved here rather than with a
        // gpui click target for the same reason as the copy chip below — the
        // paper is tilted, and gpui would hit-test its flat layout box.
        if ev.button == MouseButton::Left && self.sticky_click(ev.position, cx) {
            Self::trace_press_taken("the sticky note", ev);
            cx.stop_propagation();
            return;
        }
        // Right-click on the paper pins the note (or unpins it), and the pane's
        // copy/paste tray stays shut. Resolved HERE, ahead of the context-menu
        // branch below, for the same reason the left-click one is: the menu
        // would otherwise open over the note under the same pixels, and the
        // gesture would read as doing two things at once.
        if ev.button == MouseButton::Right && self.sticky_right_click(ev.position, cx) {
            cx.stop_propagation();
            return;
        }
        // right-click → copy/paste context menu at the cursor
        if ev.button == MouseButton::Right {
            self.ctx_menu = Some(ev.position);
            self.ctx_menu_warm = false;
            cx.notify();
            return;
        }
        // any other click dismisses an open menu (then proceeds normally)
        if self.ctx_menu.take().is_some() {
            cx.notify();
        }
        if self.hdr_overflow.take().is_some() {
            cx.notify();
        }
        // EVERY MODIFIED CLICK ON A PATH OR LINK, decided in one table:
        // `docopen::click_intent`. Alt on a document opens it in a floating
        // square beside the line; Alt on an armed chip copies the command
        // line; Shift on a file reveals it in the file manager, Super+Ctrl
        // too; Shift or Ctrl on anything else opens it with the desktop. A
        // modified click on nothing falls through to a selection, and so does
        // Alt+click with no chip armed, so it still reaches an app that asked
        // for mouse reporting.
        //
        // Resolved here rather than as click targets on the chip or the
        // link: both are painted inside the warped tube, so gpui would
        // hit-test them flat and land beside them, whereas `viewport_cell`
        // (which `link_under` and `alt_hint_at` go through) inverts the warp.
        // The grid is read only when a modifier is held, so a plain click
        // costs what it always did.
        if ev.button == MouseButton::Left
            && (ev.modifiers.alt || ev.modifiers.shift || ev.modifiers.control)
        {
            let mods = click_mods(ev.modifiers);
            let link = self.link_under(ev.position);
            // A link cut short that nothing could complete. Half an address
            // is not one to open: a web page would answer it, with something
            // else (Parker, 2026-12-22: a cut `file://` link was called a
            // file that is not there yet).
            if link.as_deref().is_some_and(crate::cutlink::is_cut) {
                let (row, _, _) = self.viewport_cell(ev.position);
                let ui = crate::lang::current().strings().ui;
                self.say(ui.link_cut_short.to_string(), Some(row), cx);
                cx.stop_propagation();
                return;
            }
            // A link to a local file that is not on disk opened nothing and
            // said nothing: the desktop's opener failed quietly and Alt found
            // no document (Parker, 2026-11-18, on a link an agent wrote before
            // the file existed: "oh, so there just isn't a file.. gross").
            if let Some(name) = link.as_deref().and_then(missing_local_file) {
                let (row, _, _) = self.viewport_cell(ev.position);
                let ui = crate::lang::current().strings().ui;
                self.say(
                    crate::lang::fill(ui.link_not_there, &[("name", &name)]),
                    Some(row),
                    cx,
                );
                cx.stop_propagation();
                return;
            }
            let revealable = link.as_deref().and_then(reveal_target);
            let doc = (mods.alt && self.bench.face() == crate::workbench::Face::Terminal)
                .then(|| link.as_deref().and_then(|l| self.document_of(l)))
                .flatten();
            // A code file or a pull request link, for the right-bar flyout:
            // asked only with Alt held and only where no document answered.
            let side = (mods.alt
                && doc.is_none()
                && self.bench.face() == crate::workbench::Face::Terminal)
                .then(|| self.side_target_under(ev.position))
                .flatten();
            // The chip a copy would take, asked without the document: it is
            // armed for a copy exactly when the line is a command line.
            let copy = mods
                .alt
                .then(|| self.alt_hint_at(ev.position, None))
                .flatten()
                .filter(|h| h.does == crate::docopen::AltClick::Copy);
            let intent = crate::docopen::click_intent(
                mods,
                doc.is_some(),
                side.is_some(),
                link.is_some(),
                revealable.is_some(),
                copy.is_some(),
            );
            // TD_HITDEBUG: one line per modified left press, saying what the
            // table was handed and what it chose. An Alt+click that does
            // nothing in one pane and works in the next is otherwise silent;
            // this line shows whether the pointer found no token, a path that
            // did not resolve against the pane's cwd, a file that is not a
            // document, or a grid on the alternate screen with an app reading
            // the mouse. `unasked` is not `none`: the document and the chip
            // are only asked for with Alt held, the document only on the
            // terminal face. Nothing extra is read unless the variable is set.
            if std::env::var_os("TD_HITDEBUG").is_some() {
                let (row, col, _) = self.viewport_cell(ev.position);
                let mode = self.session.term.lock().mode();
                let face = self.bench.face();
                let doc_seen = match (&doc, mods.alt && face == crate::workbench::Face::Terminal) {
                    (Some(d), _) => format!("{:?}", d.kind),
                    (None, true) => "none".to_string(),
                    (None, false) => "unasked".to_string(),
                };
                let chip = match (&copy, mods.alt) {
                    (Some(_), _) => "armed",
                    (None, true) => "none",
                    (None, false) => "unasked",
                };
                eprintln!(
                    "[doc-hit] cell=(r{row},c{col}) grid_row={} alt_screen={} mouse_mode={} face={face:?} held={} token={:?} cwd={:?} link={:?} doc={doc_seen} chip={chip} intent={intent:?}",
                    self.paint_row_to_grid_row(row),
                    mode.contains(TermMode::ALT_SCREEN),
                    mode.intersects(TermMode::MOUSE_MODE),
                    held_mods(mods),
                    self.link_token_under(ev.position),
                    self.runtime().cwd,
                    link,
                );
            }
            use crate::docopen::ClickIntent;
            // What the click did, if anything. The Alt gestures stop the event
            // here, as the chip always has; opening and revealing let it
            // bubble, as they always have.
            enum Took {
                Stop,
                Bubble,
            }
            let took = match intent {
                // A second Alt+click on the path the square is already
                // showing promotes the square to a split: the click said
                // "this one" twice. Any other path opens in the square.
                ClickIntent::OpenHere => {
                    if let Some(target) = doc {
                        let floating = self.float_path(cx);
                        if crate::docopen::promotes(floating.as_deref(), &target.path) {
                            self.promote_float(cx);
                        } else {
                            let (row, _, _) = self.viewport_cell(ev.position);
                            // Refused only for HTML with no engine, which has
                            // already gone to the desktop and said why.
                            let _ = self.open_to_read(target, Some(row), cx);
                        }
                    }
                    Some(Took::Stop)
                }
                // A pane beside this one, and focus stays here. The workspace
                // owns the tree, so the pane asks; see `OpenDoc`.
                ClickIntent::OpenBeside => {
                    if let Some(target) = doc {
                        let (row, _, _) = self.viewport_cell(ev.position);
                        self.request_beside(
                            target,
                            Some(row),
                            crate::docopen::Asker::Click,
                            None,
                            cx,
                        );
                    }
                    Some(Took::Stop)
                }
                // Beside the conversation, in the flyout; the keyboard stays
                // in this pane, which is where the person was typing.
                ClickIntent::OpenSide => side.map(|open| {
                    cx.emit(OpenSide {
                        target: open.target,
                        line: open.line,
                    });
                    Took::Stop
                }),
                ClickIntent::CopyChip => copy.map(|hint| {
                    self.copy_chip(hint, cx);
                    Took::Stop
                }),
                ClickIntent::Reveal => revealable.map(|item| {
                    reveal_with_system(&item);
                    Took::Bubble
                }),
                ClickIntent::OpenWithDesktop => link.map(|target| {
                    open_with_system(&target);
                    Took::Bubble
                }),
                ClickIntent::Pass => None,
            };
            if let Some(took) = took {
                if matches!(took, Took::Stop) {
                    cx.stop_propagation();
                }
                cx.notify();
                return;
            }
        }
        if self.program_mouse_down(ev) {
            cx.notify();
            return;
        }
        let offset = self.session.term.lock().display_offset();
        let (point, side) = self.cell_at(ev.position, offset);
        let ty = match ev.click_count {
            2 => SelectionType::Semantic,
            n if n >= 3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.session.term.lock().start_selection(ty, point, side);
        // a fresh mouse selection supersedes any keyboard-extension anchor; the
        // next shift-arrow re-seeds from this new selection's range.
        self.kbd_sel = None;
        self.selecting = true;
        self.last_mouse = ev.position;
        self.autoscroll = 0.;
        cx.notify();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _w: &mut Window, cx: &mut Context<Self>) {
        // On the bench, the pointer's shape follows the UN-BENT position —
        // a hand over what the tube shows as a button. Notifies on a change
        // only, like the two below.
        if self.bench.face() == crate::workbench::Face::Workbench {
            self.bench_hover(ev.position, cx);
            // The bench's Alt chip, on the grid's terms: only while a bare
            // Alt is held, so ordinary mousing reads nothing.
            let bare_alt = ev.modifiers.alt && !ev.modifiers.control && !ev.modifiers.platform;
            let hint = bare_alt.then(|| self.bench_alt_hint(ev.position)).flatten();
            if hint != self.wb_alt_hint {
                self.wb_alt_hint = hint;
                cx.notify();
            }
        }
        // A held strip or a held document owns the pointer, ahead of anything
        // else that reads a move: the square follows the hand, or the picture
        // in it does, and the grid behind builds no selection.
        if self.float_drag_move(ev, cx) {
            return;
        }
        // The same for a document held on the Document face: a picture being
        // panned follows the hand, and the hidden grid builds nothing.
        if self.doc_face_drag_move(ev, cx) {
            return;
        }
        // The square's controls light under the pointer. Notifies on a change.
        self.float_hover(ev.position, cx);
        // A brief's note buttons show under the pointer, as a browser shows
        // them: the document is told where the pointer is, un-bent.
        self.doc_hover(ev.position, cx);
        // Alt held over a document outlines what takes a note. Read on every
        // move, so a pane that was not focused when Alt went down still sees it.
        self.doc_alt(&ev.modifiers, cx);
        // The peel corner curls under the pointer. No-op with no note stuck here,
        // and it only notifies on a change, so ordinary mousing costs nothing.
        self.sticky_hover(ev.position, cx);
        // The Alt-held chip. Gated on the modifier so the grid is only re-read
        // while Alt is actually down — ordinary mousing costs nothing, and
        // nothing can arm by accident. A document is asked about only for a
        // bare Alt, the only Alt that opens one here.
        let hint = if ev.modifiers.alt {
            let bare = !ev.modifiers.control && !ev.modifiers.platform;
            let doc = bare.then(|| self.document_under(ev.position)).flatten();
            self.alt_hint_at(ev.position, doc)
        } else {
            None
        };
        if hint != self.copy_hint {
            if hint.is_none() || self.copy_hint.is_none() {
                self.copy_flash = None;
            }
            self.copy_hint = hint;
            cx.notify();
        }
        // A live bench drag owns the pointer. Ahead of the grid's own drag
        // below, which must not also run: the two would fight over the same
        // motion and the terminal would quietly build a selection nobody can
        // see behind the bench.
        if ev.pressed_button == Some(MouseButton::Left)
            && self.bench.face() == crate::workbench::Face::Workbench
            && self.bench_drag_to(ev.position, cx)
        {
            return;
        }
        if self.program_mouse_move(ev) {
            return;
        }
        if !self.selecting || ev.pressed_button != Some(MouseButton::Left) {
            return;
        }
        self.last_mouse = ev.position;
        let offset = self.session.term.lock().display_offset();
        let (point, side) = self.cell_at(ev.position, offset);
        self.session.term.lock().update_selection(point, side);
        // dragging to/over an edge arms the auto-scroll ticker (which keeps
        // scrolling even if the cursor then holds still at the edge).
        self.autoscroll = self.autoscroll_rate(ev.position);
        if self.autoscroll != 0.0 {
            self.ensure_autoscroll(cx);
        }
        cx.notify();
    }

    fn on_mouse_up(&mut self, _ev: &MouseUpEvent, _w: &mut Window, cx: &mut Context<Self>) {
        // A held strip or document lets go first; the press was the square's,
        // so its release is too.
        if self.float_drag_end(cx) {
            return;
        }
        if self.doc_face_release(cx) {
            return;
        }
        // The bench first: a press it deferred either fires now as a click or
        // settles as a selection. Returns false on the terminal face and on
        // any press it did not take, so the grid's own release still runs.
        if self.bench_release_at(_ev.position, _w, cx) {
            return;
        }
        if self.program_mouse_up(_ev.position, _ev.modifiers) {
            return;
        }
        self.selecting = false;
        self.autoscroll = 0.;
        // Finishing a drag publishes the selection to the X11 PRIMARY selection
        // (classic select-to-copy → middle-click paste). Empty selections (plain
        // clicks) are skipped; no-op on platforms without a primary selection.
        if let Some(text) = self.selection_clipboard_text() {
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
    }

    /// Snapshot the viewport into one styled line per row.
    /// Build the per-row styled text from the grid. `sel_visual` ⇒ inverted
    /// (anchor-to-top) mode: SKIP the logical selection highlight here, because the
    /// caller re-applies it in painted/visual order after the permutation (#149).
    /// In the default path `sel_visual` is false and this is byte-identical.
    fn styled_lines(&self, th: &Theme, sel_visual: bool) -> Vec<(String, Vec<TextRun>)> {
        let content = self.session.term.lock().renderable_content();
        let display_offset = content.display_offset;
        let selection = content.selection;
        let cursor = content.cursor;
        let show_cursor = content.mode.contains(TermMode::SHOW_CURSOR) && display_offset == 0;
        let key = styling::Key {
            cells: content.display_iter.collect(),
            selection,
            cursor,
            display_offset,
            show_cursor,
            cols: self.grid.cols,
            rows: self.grid.rows,
            agent: self.mode.is_agent(),
            sel_visual,
            fallbacks_armed: GRID_FALLBACKS.armed(),
            theme: th.clone(),
        };
        if let Some(memo) = self.styled_memo.borrow().as_ref() {
            if memo.key == key {
                return (*memo.lines).clone();
            }
        }
        let cells = &key.cells;

        // Each row fills toward `cols` chars and at most `cols` style runs, so
        // size both buffers up front — a row never reallocates mid-paint.
        let cols = self.grid.cols;
        let mut lines: Vec<(String, Vec<TextRun>)> = (0..self.grid.rows)
            .map(|_| (String::with_capacity(cols), Vec::with_capacity(cols)))
            .collect();
        let mut glyphs: styling::Lines = (0..self.grid.rows)
            .map(|_| (String::with_capacity(cols), Vec::new()))
            .collect();

        // The `syntax` overlay tokenises the literal text, so it needs each full
        // row up front. Collect the cells once, build per-row colour palettes,
        // then paint cell-by-cell with a per-row cursor that stays in lock-step
        // with pass one (identical row-clamp + spacer skip ⇒ ordinals line up).
        let syntax = th.syntax;
        // In an agent (claude/codex) pane, the user's own input lines are painted
        // in `th.human` so they stand out from the agent's replies (Part 2).
        let agent = self.mode.is_agent();
        // Build per-row literal text once if either the syntax overlay or the
        // human-input highlighting needs it.
        let mut wraps = vec![false; self.grid.rows];
        let rows_text: Vec<String> = if syntax || agent {
            let mut rows_text = vec![String::new(); self.grid.rows];
            for indexed in cells {
                let row = indexed.point.line.0 + display_offset as i32;
                if row < 0 || row as usize >= self.grid.rows {
                    continue;
                }
                let cell = &indexed.cell;
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                if cell.flags.contains(Flags::WRAPLINE) {
                    wraps[row as usize] = true;
                }
                rows_text[row as usize].push(if cell.c == '\0' { ' ' } else { cell.c });
            }
            rows_text
        } else {
            Vec::new()
        };
        let palettes: Vec<Vec<Hsla>> = if syntax {
            let mut palettes: Vec<Vec<Hsla>> =
                rows_text.iter().map(|t| syntax_colors(t, th)).collect();
            let rows: Vec<Vec<char>> = rows_text.iter().map(|t| t.chars().collect()).collect();
            carry_link_colour(&rows, &wraps, &mut palettes);
            palettes
        } else {
            Vec::new()
        };
        // Which rows are the user's own input (only computed in agent mode).
        // Span-aware: the whole wrapped message is marked, not just the caret row.
        let human_rows: Vec<bool> = if agent {
            human_input_rows(&rows_text)
        } else {
            Vec::new()
        };
        // Where a skin owns the field, an agent's shades of it become lines:
        // collect the tinted columns per row, then the bands they make, and
        // leave those cells unfilled below. See `styling::BandRow`.
        let bands: styling::Bands = match th.field_background.filter(|_| agent) {
            Some(field) => {
                let mut tinted = vec![Vec::new(); self.grid.rows];
                for indexed in cells {
                    let row = indexed.point.line.0 + display_offset as i32;
                    if row < 0 || row as usize >= self.grid.rows {
                        continue;
                    }
                    let cell = &indexed.cell;
                    if cell.flags.contains(Flags::INVERSE)
                        || matches!(cell.bg, AnsiColor::Named(NamedColor::Background))
                    {
                        continue;
                    }
                    if styling::is_field_tint(ansi_to_hsla(cell.bg, th, th.bg), field) {
                        tinted[row as usize].push(indexed.point.column.0);
                    }
                }
                let mut bands: styling::Bands = tinted
                    .iter_mut()
                    .map(|t| {
                        t.sort_unstable();
                        t.dedup();
                        styling::band_row(t, cols)
                    })
                    .collect();
                styling::join_wrapped(&mut bands);
                bands
            }
            None => Vec::new(),
        };
        let banded = |row: usize, col: usize| {
            bands.get(row).is_some_and(|b| {
                b.rule.is_some_and(|(a, z)| (a..z).contains(&col))
                    || b.notes.iter().any(|&(a, z)| (a..z).contains(&col))
            })
        };
        let mut ords = vec![0usize; self.grid.rows];
        // Hoist the frame-constant grade math out of the per-cell loop below.
        // `grade.apply(..)` is bit-identical to `graded(.., &th.grade, ..)` but
        // computes the gamma exponent and channel scalars once, not per cell.
        let grade = GradeCoeffs::new(&th.grade);
        // The four faces a cell can ask for, by bold and by italic.
        let faces = [FontWeight::NORMAL, FontWeight::BOLD].map(|weight| {
            let upright = grid_font(th, weight);
            let mut italic = upright.clone();
            italic.style = FontStyle::Italic;
            [upright, italic]
        });

        for indexed in cells {
            let row = indexed.point.line.0 + display_offset as i32;
            if row < 0 || row as usize >= self.grid.rows {
                continue;
            }
            let cell = &indexed.cell;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            // Overlay rule: the token hue lands only on cells the program left
            // at its default foreground; anything the program explicitly
            // coloured still flows through `color_mode` (so ls/git/vim keep
            // their palette). The ord cursor advances on every non-spacer cell
            // regardless, keeping the palette aligned with the row text.
            let mut fg_is_field = matches!(cell.fg, AnsiColor::Named(NamedColor::Background));
            let mut fg = if syntax {
                let ord = ords[row as usize];
                ords[row as usize] += 1;
                if matches!(cell.fg, AnsiColor::Named(NamedColor::Foreground)) {
                    palettes[row as usize].get(ord).copied().unwrap_or(th.text)
                } else {
                    ansi_to_hsla(cell.fg, th, th.text)
                }
            } else {
                ansi_to_hsla(cell.fg, th, th.text)
            };
            // Part 2: your own input in an agent session is recoloured to
            // `th.human` (whole-line), overriding syntax/ANSI so your turns pop.
            // Selection-inverse and the cursor below still apply on top.
            if agent && human_rows.get(row as usize).copied().unwrap_or(false) {
                fg = th.human;
                fg_is_field = false;
            }
            let mut bg: Option<Hsla> = match cell.bg {
                AnsiColor::Named(NamedColor::Background) => None,
                _ if !cell.flags.contains(Flags::INVERSE)
                    && banded(row as usize, indexed.point.column.0) =>
                {
                    None
                }
                other => Some(ansi_to_hsla(other, th, th.bg)),
            };
            // A background the program chose itself, still standing where it
            // put it: not swapped by an inverse, a selection or the cursor.
            let mut bg_is_program = bg.is_some() && !cell.flags.contains(Flags::INVERSE);
            let mut flags = cell.flags;
            // Retain the program's text colour, including its own inverse/DIM,
            // before TD draws a selection or its block cursor over the glyph.
            let glyph_is_field = if flags.contains(Flags::INVERSE) {
                bg.is_none()
            } else {
                fg_is_field
            };
            let mut glyph_fg = if flags.contains(Flags::INVERSE) {
                bg.unwrap_or(th.bg)
            } else {
                fg
            };
            if flags.contains(Flags::DIM) {
                glyph_fg.a *= 0.6;
            }
            let glyph_fg = if glyph_is_field {
                th.field_background
                    .map(|c| c.alpha(glyph_fg.a))
                    .unwrap_or_else(|| grade.apply(glyph_fg, Channel::Text))
            } else {
                grade.apply(glyph_fg, Channel::Text)
            };
            if !sel_visual && selection.is_some_and(|s| s.contains(indexed.point)) {
                flags.insert(Flags::INVERSE);
            }
            if flags.contains(Flags::INVERSE) {
                fg_is_field = bg.is_none();
                bg_is_program = false;
                let new_fg = bg.unwrap_or(th.bg);
                bg = Some(fg);
                fg = new_fg;
            }
            // themed block cursor on top of everything
            if show_cursor
                && cursor.point.line == indexed.point.line
                && cursor.point.column == indexed.point.column
            {
                bg_is_program = false;
                bg = Some(th.cursor);
                fg = th.bg;
                fg_is_field = true;
            }
            if flags.contains(Flags::DIM) {
                fg.a *= 0.6;
            }

            // Monitor OSD: grade the final colours (text + background take their
            // own levels). Neutral grade is the identity, so the default render
            // is byte-for-byte unchanged.
            fg = if fg_is_field {
                th.field_background
                    .map(|c| c.alpha(fg.a))
                    .unwrap_or_else(|| grade.apply(fg, Channel::Text))
            } else {
                grade.apply(fg, Channel::Text)
            };
            // A program picks its backgrounds against the field TD reported
            // (OSC 11). Where a skin paints that field ungraded, the program's
            // own backgrounds stay ungraded too: graded, a shade meant to sit
            // just off the field landed far below it and read as black.
            bg = bg.map(|c| {
                if bg_is_program && th.field_background.is_some() {
                    c
                } else {
                    grade.apply(c, Channel::Bg)
                }
            });

            let font = &faces[usize::from(flags.contains(Flags::BOLD))]
                [usize::from(flags.contains(Flags::ITALIC))];
            // gpui draws a line straight or wavy; the double, dotted and dashed
            // ones are drawn straight.
            let underline = flags
                .intersects(Flags::ALL_UNDERLINES)
                .then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(cell.underline_color().map_or(fg, |c| {
                        grade.apply(ansi_to_hsla(c, th, th.text), Channel::Text)
                    })),
                    wavy: flags.contains(Flags::UNDERCURL),
                });
            let strikethrough =
                flags
                    .contains(Flags::STRIKEOUT)
                    .then_some(gpui::StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(fg),
                    });

            let (text, runs) = &mut lines[row as usize];
            let before = text.len();
            if flags.intersects(Flags::HIDDEN | Flags::LEADING_WIDE_CHAR_SPACER) {
                text.push_str(blank_for(cell));
            } else {
                push_cell(text, cell);
            }
            let ch_len = text.len() - before;

            let (glyph_text, glyph_runs) = &mut glyphs[row as usize];
            glyph_text.push_str(&text[before..]);
            if let Some(last) = glyph_runs
                .last_mut()
                .filter(|r| r.color == glyph_fg && r.font == *font)
            {
                last.len += ch_len;
            } else {
                glyph_runs.push(TextRun {
                    len: ch_len,
                    font: font.clone(),
                    color: glyph_fg,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                });
            }

            let matches_last = runs.last().is_some_and(|r: &TextRun| {
                r.color == fg
                    && r.background_color == bg
                    && r.font == *font
                    && r.underline == underline
                    && r.strikethrough == strikethrough
            });
            if matches_last {
                runs.last_mut().unwrap().len += ch_len;
            } else {
                runs.push(TextRun {
                    len: ch_len,
                    font: font.clone(),
                    color: fg,
                    background_color: bg,
                    underline,
                    strikethrough,
                });
            }
        }
        *self.styled_memo.borrow_mut() = Some(styling::Memo {
            key,
            lines: std::rc::Rc::new(lines.clone()),
            glyphs: std::rc::Rc::new(glyphs),
            bands: std::rc::Rc::new(bands),
        });
        lines
    }
}

/// Global "anchor terminal content to TOP" toggle. When `false` (the default)
/// panes hug their content to the BOTTOM of the pane via [`bottom_anchor_rows`];
/// when `true` that bottom pad is skipped, so the grid's naturally top-anchored
/// rows are left as-is and the prompt/typing area sits near the TOP of the pane
/// (easier on the neck on a tall monitor). This is a single GLOBAL setting, not
/// per-pane: the pane render can't reach `&Workspace`, so the workspace publishes
/// the live value into this process-global atomic each frame (mirrors
/// [`crate::warp::set_suppressed`] / [`crate::lang::set_current`]).
static ANCHOR_TOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Publish the live global anchor-to-top setting (called from `Workspace::render`
/// each frame, beside `lang::set_current` / `warp::set_suppressed`).
pub fn set_anchor_top(top: bool) {
    ANCHOR_TOP.store(top, std::sync::atomic::Ordering::Relaxed);
}

/// Read the global anchor-to-top setting. `true` ⇒ content hugs the TOP (skip the
/// bottom pad); `false` (default) ⇒ content hugs the BOTTOM.
pub fn anchor_top() -> bool {
    ANCHOR_TOP.load(std::sync::atomic::Ordering::Relaxed)
}

/// Global TERMINAL STATE toggle: whether a pane that FOLLOWS OUTER wears the
/// phosphor of the program running in it (claude amber · codex cyan · remote
/// violet) instead of the theme it inherited. Default `false` — inherit.
///
/// Published per frame out of `Workspace::render`, exactly like [`ANCHOR_TOP`]
/// and for the same reason: [`TerminalView::resolved_theme`] cannot reach
/// `&Workspace`. Both memos that depend on it key on it (see [`ThemeMemo`]),
/// so flipping it repaints quiet panes rather than waiting for their next byte.
static AGENT_TINT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Publish the live global TERMINAL STATE preference (called from `Workspace::render`
/// each frame, beside [`set_anchor_top`]).
pub fn set_agent_tint(on: bool) {
    AGENT_TINT.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Read the global TERMINAL STATE preference. `true` ⇒ an inheriting pane is tinted
/// by what is running in it; `false` (default) ⇒ an inherited theme is inherited.
pub fn agent_tint() -> bool {
    AGENT_TINT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the inverted anchor-to-top read should apply. The read reverses row
/// order so the prompt lands on TOP. That is correct for scrolling shells and
/// conversational agents, including Codex's alternate-screen TUI, but corrupts
/// non-agent full-screen TUIs (vim/htop/less) whose box drawing assumes a fixed
/// top-to-bottom layout.
///
/// TARGET BEHAVIOUR SPEC: `docs/spec/anchor-top-read.md`. Read it before changing
/// the inverted read or the wheel handling — the behaviour must hold for shell,
/// Codex, AND Claude, and a fix for one client must not regress another (PR #142
/// was closed for regressing Codex). `TD_ANCHORDEBUG=1` dumps the per-pane state.
fn should_invert(anchor_top: bool, crawl: bool, alt_screen: bool, agent_mode: bool) -> bool {
    anchor_top && !crawl && (!alt_screen || agent_mode)
}

/// Bottom-anchor painted rows: slide content down until the last non-blank row
/// sits on the bottom (near) edge, with blank padding pushed to the top. This is
/// what makes a crawl pane read as a Star-Wars crawl — prompt at the near edge,
/// output stacking up into the distance — and, in normal mode, keeps a short
/// session's prompt hugging the bottom of the pane (the default). When the global
/// [`anchor_top`] toggle is on, callers skip this so content stays top-aligned.
/// Row count is preserved (layout height unchanged). No-op when the screen is
/// full (offset 0) or all-blank. Pure. Returns the `offset` it applied (0 when
/// no-op) so the render can record it for the hit-test inverse.
fn bottom_anchor_rows(lines: &mut Vec<(String, Vec<TextRun>)>, rows: usize) -> usize {
    let Some(last) = lines.iter().rposition(|(t, _)| !t.trim_end().is_empty()) else {
        return 0;
    };
    let offset = rows.saturating_sub(last + 1);
    if offset == 0 {
        return 0;
    }
    lines.truncate(last + 1); // drop the trailing blank rows we're re-adding on top
    let mut shifted: Vec<(String, Vec<TextRun>)> =
        std::iter::repeat_with(|| (String::new(), Vec::new()))
            .take(offset)
            .collect();
    shifted.append(lines); // moves content below the blank padding
    *lines = shifted;
    offset
}

/// Invert the per-frame paint transform (pure): a PAINTED/visual viewport row
/// `p` → the GRID viewport row `g` the renderer drew there, given the grid
/// `rows`, the `bottom_anchor_rows` `offset`, and whether the render `inverted`
/// (anchor-to-top: bottom-anchored THEN reversed). Result clamped to `0..rows-1`.
///   inverted: g = (rows-1 - p) - offset
///   else:     g = p - offset
/// With `offset == 0 && !inverted` this is the identity, so the un-anchored path
/// is byte-identical to before the feature. Split out so it's unit-testable
/// without a live `Pane`.
fn paint_row_to_grid_row_impl(p: usize, rows: usize, offset: usize, inverted: bool) -> usize {
    let last = rows.max(1) - 1;
    let g = if inverted {
        last.saturating_sub(p).saturating_sub(offset)
    } else {
        p.saturating_sub(offset)
    };
    g.min(last)
}

/// Per-PAINTED-row inclusive column spans for a VISUAL (painted-order) selection
/// between two viewport endpoints `a` and `b` (each `(painted_row, col)`, in any
/// order). This is the fix for #149: in an inverted (anchor-to-top) pane the
/// display is a group-reversed permutation, so a logically-contiguous range paints
/// as a visually DISJOINT set. Defining the selection in painted-row order instead
/// makes "drag from here to there" fill exactly the cells you see between them.
///
/// - `block` ⇒ rectangular: every row clipped to the same `[c0..=c1]` column band.
/// - else (linear): the first visual row runs from the anchor column to the row
///   end, whole rows fill the middle, and the last visual row runs from the start
///   to the active column — i.e. crossing into a section first highlights only its
///   TOP visual line, then fills downward. Pure + unit-tested.
fn visual_selection_spans(
    a: (usize, usize),
    b: (usize, usize),
    last_col: usize,
    block: bool,
) -> Vec<(usize, usize, usize)> {
    if block {
        let (r0, r1) = (a.0.min(b.0), a.0.max(b.0));
        let (c0, c1) = (a.1.min(b.1).min(last_col), a.1.max(b.1).min(last_col));
        return (r0..=r1).map(|r| (r, c0, c1)).collect();
    }
    // Linear: order the endpoints in visual reading order (row, then column).
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    if lo.0 == hi.0 {
        return vec![(lo.0, lo.1.min(last_col), hi.1.min(last_col))];
    }
    let mut out = Vec::with_capacity(hi.0 - lo.0 + 1);
    out.push((lo.0, lo.1.min(last_col), last_col)); // anchor row → end
    for r in (lo.0 + 1)..hi.0 {
        out.push((r, 0, last_col)); // middle rows: whole row
    }
    out.push((hi.0, 0, hi.1.min(last_col))); // start → active row
    out
}

/// Flip INVERSE (swap fg/bg) on columns `c_lo..=c_hi` of one already-built
/// painted row, in place: expand the row's coalesced runs to per-letter styles,
/// swap the ones standing in those columns (one with no background takes
/// `default_bg`), then re-coalesce. A mark goes with the letter it is drawn on.
/// This applies a selection highlight AFTER the inverted permutation, where rows
/// are already in visual order, so the highlight is visually contiguous (#149).
fn invert_run_range(row: &mut (String, Vec<TextRun>), c_lo: usize, c_hi: usize, default_bg: Hsla) {
    let (text, runs) = row;
    if c_lo >= crate::doc::columns(text) {
        return;
    }
    // Expand coalesced runs → one TextRun per char (run.len is BYTES, so walk the
    // text slice each run covers and clone the style per char).
    let mut cells: Vec<TextRun> = Vec::with_capacity(text.len());
    let mut byte = 0usize;
    for run in runs.iter() {
        let end = (byte + run.len).min(text.len());
        for ch in text[byte..end].chars() {
            cells.push(TextRun {
                len: ch.len_utf8(),
                font: run.font.clone(),
                color: run.color,
                background_color: run.background_color,
                underline: run.underline,
                strikethrough: run.strikethrough,
            });
        }
        byte = end;
    }
    let (mut from, mut to) = (0, 0);
    for (c, ch) in cells.iter_mut().zip(text.chars()) {
        let wide = crate::doc::letter_columns(ch);
        if wide > 0 {
            (from, to) = (to, to + wide);
        }
        if from <= c_hi && to > c_lo {
            let new_fg = c.background_color.unwrap_or(default_bg);
            c.background_color = Some(c.color);
            c.color = new_fg;
        }
    }
    // Re-coalesce adjacent cells that share a style (mirrors styled_lines).
    let mut merged: Vec<TextRun> = Vec::with_capacity(cells.len());
    for c in cells {
        if let Some(last) = merged.last_mut() {
            if last.color == c.color
                && last.background_color == c.background_color
                && last.font == c.font
                && last.underline == c.underline
                && last.strikethrough == c.strikethrough
            {
                last.len += c.len;
                continue;
            }
        }
        merged.push(c);
    }
    *runs = merged;
}

/// Anchor-to-top INVERTED read (pure): reverse the ORDER of logical groups so the
/// live input/prompt lands on top and older content flows down, while keeping each
/// group's rows in natural reading order. Two grouping modes:
///
/// - **`block_mode` (agent panes):** a group is a maximal run of consecutive
///   NON-BLANK rows — a whole message or the input BOX. Agents draw multi-row
///   input/output by cursor positioning (no soft-wrap flag), so line-level reverse
///   flips them bottom-to-top; block grouping keeps each box/message UPRIGHT and
///   lets the input grow DOWN as you type. Blanks separate the reversed blocks.
/// - **line mode (shells):** a group is a soft-wrapped logical line (WRAPLINE-
///   chained via `wraps`), so a wrapped line stays in order but each line reverses.
///
/// Returns the reordered lines + `perm`, where `perm[p]` is the grid viewport row
/// drawn at painted row `p` (the hit-test inverts via this). Row count preserved.
fn invert_logical_read(
    lines: Vec<(String, Vec<TextRun>)>,
    wraps: &[bool],
    block_mode: bool,
) -> (Vec<(String, Vec<TextRun>)>, Vec<usize>) {
    let n = lines.len();
    let is_blank: Vec<bool> = lines.iter().map(|(t, _)| t.trim_end().is_empty()).collect();
    let Some(last) = (0..n).rev().find(|&i| !is_blank[i]) else {
        return (lines, (0..n).collect()); // all blank → identity
    };
    // Build logical groups over the content rows 0..=last.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    if block_mode {
        // Group by conversational TURN, not paragraph (spec §3a). A turn opens at a
        // human-input line (`is_human_input_line`) and runs until the NEXT human-input
        // line — the human prompt plus the agent's full multi-step reply, keeping the
        // blank lines *within* a message in natural order. Reversing TURN order then
        // puts the newest turn on top while each message still reads top→bottom. The
        // old "split on every blank line" reversed a message's own paragraphs/steps
        // (the "out of order" bug on Claude, whose replies blank-separate their steps).
        // Rows before the first human turn form a leading group.
        let mut i = 0;
        while i <= last {
            if is_blank[i] {
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            while i <= last && !is_human_input_line(&lines[i].0) {
                i += 1;
            }
            // Trailing blanks become inter-turn separators / bottom padding.
            let mut end = i;
            while end > start && is_blank[end - 1] {
                end -= 1;
            }
            groups.push((start..end).collect());
        }
        // Fallback: if the client's human-prompt caret wasn't recognised, turn
        // detection yields a SINGLE group → reversing is a no-op → the pane reads
        // BOTTOM-anchored instead of inverted (the regression). Split on blank-line
        // blocks so anchor-top still inverts (prompt on top); the finer turn-grouping
        // resumes once the caret is recognised (`is_human_input_line`). Spec §3a/§6.
        if groups.len() < 2 {
            groups.clear();
            let mut i = 0;
            while i <= last {
                if is_blank[i] {
                    i += 1;
                    continue;
                }
                let start = i;
                while i <= last && !is_blank[i] {
                    i += 1;
                }
                groups.push((start..i).collect());
            }
        }
    } else {
        let mut cur: Vec<usize> = Vec::new();
        for i in 0..=last {
            cur.push(i);
            if !wraps.get(i).copied().unwrap_or(false) {
                groups.push(std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() {
            groups.push(cur);
        }
    }
    // Reverse group ORDER (newest on top), rows within a group natural. Blank rows
    // become padding: one separator between reversed blocks (block mode breathing
    // room), the remainder at the bottom so the input/prompt hugs the top.
    // Blanks INSIDE a turn group are kept in place (a message's own paragraph
    // breaks); only the ungrouped blanks are free to become inter-turn separators
    // and bottom padding.
    let grouped: Vec<bool> = {
        let mut g = vec![false; n];
        for grp in &groups {
            for &r in grp {
                g[r] = true;
            }
        }
        g
    };
    let mut blanks: Vec<usize> = (0..n).filter(|&i| is_blank[i] && !grouped[i]).collect();
    let mut perm: Vec<usize> = Vec::with_capacity(n);
    let g = groups.len();
    for (bi, grp) in groups.iter().rev().enumerate() {
        perm.extend(grp.iter().copied());
        if block_mode && bi + 1 < g {
            if let Some(b) = blanks.pop() {
                perm.push(b);
            }
        }
    }
    perm.extend(blanks); // remaining blanks pad the bottom
    while perm.len() < n {
        perm.push(perm.len().min(n - 1)); // safety; normally never hit
    }
    perm.truncate(n);
    if std::env::var("TD_ANCHORDEBUG").is_ok() {
        // Group boundaries reveal §3a over-splitting (one message → many blocks).
        let sizes: Vec<usize> = groups.iter().map(|g| g.len()).collect();
        eprintln!(
            "[anchor] invert_logical_read block_mode={} groups={} sizes={:?}",
            block_mode,
            groups.len(),
            sizes
        );
    }
    let new_lines: Vec<(String, Vec<TextRun>)> = perm.iter().map(|&gi| lines[gi].clone()).collect();
    (new_lines, perm)
}

/// Font families installed on this system, captured once at startup so the grid
/// can fall back deliberately instead of letting gpui pick a silent substitute
/// (a past bug shipped DejaVu Sans without anyone noticing).
static AVAILABLE_FONTS: OnceLock<Vec<String>> = OnceLock::new();

/// Common monospace families to try, in order, when the requested one is absent.
///
/// This chain is the LAST resort, not the first: a theme naming no font takes
/// the desktop's monospace family (see [`default_font_family`]), and only a
/// machine that cannot answer that question falls through to here.
const MONO_FALLBACKS: &[&str] = &[
    SHIPPED_FONT,
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Noto Sans Mono",
    "Source Code Pro",
    "Ubuntu Mono",
    "monospace",
];

/// Record the system's available font families. Call once at startup with
/// `cx.text_system().all_font_names()`.
pub fn init_font_registry(names: Vec<String>) {
    let _ = AVAILABLE_FONTS.set(names);
}

fn font_available(name: &str) -> bool {
    match AVAILABLE_FONTS.get() {
        Some(list) => list.iter().any(|n| n.eq_ignore_ascii_case(name)),
        // Registry not populated (e.g. unit tests) — assume present, don't rewrite.
        None => true,
    }
}

/// The desktop's own monospace font, resolved once per process.
///
/// **This is the default TD dresses in, and the reason is that Omarchy already
/// answered the question.** `omarchy font set` writes the chosen family into
/// every terminal's config and then into `~/.config/fontconfig/fonts.conf` as a
/// strong `prepend_first` on the `monospace` alias, with this comment above it:
/// *"fontconfig is the canonical source of truth — the omarchy shell, Qt apps,
/// and anything resolving `monospace` all read from here."* Its own
/// `omarchy-font-current` is one line: `fc-match monospace`. A terminal that
/// picked its own family would be the one window on the desktop wearing a
/// different face, and would go stale the moment somebody changed the system
/// font.
///
/// `fc-match` answers with a comma-separated alias list
/// (`JetBrainsMono Nerd Font,JetBrainsMono NF`); the head is the family.
/// Returns `None` when fontconfig is not there to ask — a machine without it is
/// not an Omarchy desktop, and the shipped default takes over.
static SYSTEM_MONO: OnceLock<Option<String>> = OnceLock::new();

/// The first family in an `fc-match` alias list, trimmed. Pure, so the parsing
/// is tested without a fontconfig to run.
fn first_family(fc_output: &str) -> Option<String> {
    let head = fc_output.lines().next()?.split(',').next()?.trim();
    (!head.is_empty()).then(|| head.to_string())
}

pub fn system_mono_family() -> Option<String> {
    SYSTEM_MONO
        .get_or_init(|| {
            let out = std::process::Command::new("fc-match")
                .args(["monospace", "-f", "%{family}"])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            first_family(&String::from_utf8_lossy(&out.stdout))
        })
        .clone()
}

/// The family a theme that names no font should use: the desktop's, if it has
/// one that is actually installed, else the shipped default.
///
/// A theme file that DOES name a font still wins — someone who wrote
/// `family = "Iosevka"` in their theme meant it, and the desktop does not get a
/// vote over an explicit choice.
pub fn default_font_family() -> String {
    system_mono_family()
        .filter(|f| font_available(f))
        .unwrap_or_else(|| SHIPPED_FONT.to_string())
}

/// What TD asks for when the desktop cannot say. Also the head of
/// [`MONO_FALLBACKS`].
pub const SHIPPED_FONT: &str = "JetBrains Mono";

/// The same family under another spelling — a patched build of the font the
/// user asked for, which is the font they asked for.
///
/// Measured on this machine 2026-09-10: TD asked for `JetBrains Mono`, the box
/// had it installed as `JetBrainsMono Nerd Font` / `JetBrainsMono NF`, the
/// exact-name test missed both, and the whole chrome silently fell through to
/// Liberation Mono — which has no `▾` (U+25BE), no `▸` (U+25B8), no `⋯`, no
/// `⟨⟩`, and drew each of them as nothing at all. The diagnostic even said so
/// on every launch, and read as noise because the font *was* installed.
///
/// The match is on the family name with its spaces removed, optionally followed
/// by one of the Nerd Font suffixes — tight enough that `Noto Sans` cannot
/// capture `Noto Sans Devanagari`, loose enough to catch the packaging every
/// patched font on earth uses.
fn same_family_variant(requested: &str, candidate: &str) -> bool {
    let compact = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let (want, got) = (
        compact(requested).to_lowercase(),
        compact(candidate).to_lowercase(),
    );
    if want == got {
        return true;
    }
    let Some(rest) = got.strip_prefix(&want) else {
        return false;
    };
    matches!(
        rest,
        "nerdfont" | "nf" | "nerdfontmono" | "nerdfontpropo" | "nerdfontproportional"
    )
}

/// A variant spelling of the requested family that IS installed, if any.
fn family_variant(requested: &str) -> Option<String> {
    AVAILABLE_FONTS
        .get()?
        .iter()
        .find(|name| same_family_variant(requested, name))
        .cloned()
}

/// Resolve the requested family against what's actually installed, falling back
/// through a chain of common monospace families. Returns the family to request.
pub fn resolve_family(requested: &str) -> String {
    if font_available(requested) {
        return requested.to_string();
    }
    // The font the user asked for, packaged under a patched name, is not a
    // fallback — it is the font. Tried before any substitute.
    if let Some(variant) = family_variant(requested) {
        return variant;
    }
    for fb in MONO_FALLBACKS {
        if !fb.eq_ignore_ascii_case(requested) && font_available(fb) {
            return (*fb).to_string();
        }
    }
    // Nothing matched; hand back the request and let gpui do its own fallback.
    requested.to_string()
}

/// The family the chrome's fullwidth glyphs are drawn from (see
/// [`chrome_glyph_family`]).
///
/// The font search lands on Noto Sans CJK JP Regular for them, and naming that
/// family would load all seven of its weights — seven `.ttc` files, 4.3 MiB
/// mapped on Parker's box — for one glyph. Its monospaced sibling lives in the
/// same Regular and Bold files only, and carries the same glyph: for U+FF0B the
/// same glyph id (59057), advance, ascent and descent, and a byte-identical
/// rasterisation through swash (what gpui rasterises with) at 13 px times every
/// scale from 1 to 2.5, checked 2026-10-15.
const CHROME_CJK_FAMILY: &str = "Noto Sans Mono CJK JP";

/// The family a chrome glyph has to be drawn from, named, when the UI font has
/// no shape for it.
///
/// A glyph the element's font lacks goes to cosmic-text's fallback, and when no
/// preset fallback covers it, cosmic-text tries every installed font in turn —
/// mapping each file, parsing its tables and keeping it for the life of the
/// process. Two glyphs on an idle window's chrome did that on Parker's box
/// (#953): the logo placeholder's FULLWIDTH PLUS SIGN (U+FF0B), which the search
/// found in Noto Sans CJK JP Regular after 242 fonts, and the agent counter's
/// robot (U+F06A9, a Nerd Font icon), found in JetBrainsMono Nerd Font Regular
/// after 233 — between them 236 font files held open, about 8 MiB mapped and
/// 4 MiB of parsed tables, for two glyphs. Naming the face the search ends on
/// (or, for the plus, a family carrying the identical glyph — see
/// [`CHROME_CJK_FAMILY`]) draws the same glyph without the search.
///
/// - A Nerd Font icon (the private use areas) comes from the grid's resolved
///   family, which is the Nerd Font TD dresses the grid in. A grid font without
///   the glyph searches from there exactly as the UI font would have.
/// - A fullwidth form comes from [`CHROME_CJK_FAMILY`] when it is installed, and
///   is left to the search when it is not.
/// - Anything else is the UI font's to draw: `None`.
pub(crate) fn chrome_glyph_family(
    ch: char,
    grid_family: &str,
    installed: impl Fn(&str) -> bool,
) -> Option<String> {
    match ch {
        '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}' => {
            Some(grid_family.to_string())
        }
        '\u{FF01}'..='\u{FF60}' | '\u{FFE0}'..='\u{FFE6}' => {
            installed(CHROME_CJK_FAMILY).then(|| CHROME_CJK_FAMILY.to_string())
        }
        _ => None,
    }
}

/// [`chrome_glyph_family`] against this box's fonts and a theme's grid family.
pub(crate) fn chrome_glyph_font(ch: char, th: &Theme) -> Option<String> {
    chrome_glyph_family(ch, &resolve_family(&th.font_family), font_available)
}

/// Startup diagnostic: if the ACTIVE font family isn't installed, describe the
/// fallback that will be used (so a silent substitution can never hide again).
/// Returns None when the wanted family is present. Call after
/// `init_font_registry`.
///
/// `want` is the family the running theme actually asks for — NOT the ship
/// default. It used to be the hardcoded literal "JetBrains Mono", so a user who
/// had deliberately configured an installed family still got told, on every
/// single launch, that a font they never asked for was missing. That is the
/// first thing the program says to you, and it was crying wolf. Guarded by
/// `the_font_diagnostic_is_silent_about_a_family_that_resolves`.
pub fn font_diagnostic(want: &str) -> Option<String> {
    let n = AVAILABLE_FONTS.get().map(|v| v.len()).unwrap_or(0);
    font_diagnostic_from(want, &resolve_family(want), font_available(want), n)
}

/// [`font_diagnostic`] over its inputs, so the case with no fallback at all
/// can be tested without the process-wide font registry.
fn font_diagnostic_from(want: &str, got: &str, want_installed: bool, n: usize) -> Option<String> {
    // Handed back unchanged: either it is installed, or nothing matched and the
    // system will pick a font itself. The second is the case this diagnostic
    // exists for, and it used to say nothing (issue #205).
    if got == want {
        return (!want_installed).then(|| {
            format!(
                "font '{want}' not installed, and no fallback font is installed either \
                 ({n} families available); the system will choose one. \
                 Install {want} for the intended look."
            )
        });
    }
    // Same font, other spelling — nothing was substituted, so there is nothing
    // to report. Saying "JetBrains Mono not installed" about a box that has
    // JetBrainsMono Nerd Font is how a true warning gets trained into noise.
    if same_family_variant(want, got) {
        return None;
    }
    Some(format!(
        "font '{want}' not installed; falling back to '{got}' ({n} families available). \
         Install {want} for the intended look."
    ))
}

/// Family names handed to gpui as PER-GLYPH fallbacks so scripts the primary mono
/// font lacks — CJK ideographs (中文), kana/kanji (日本語), hangul (한글), and
/// Devanagari (हिन्दी) — render real glyphs instead of tofu (□) boxes. gpui's
/// cosmic-text system tries these in order for any glyph missing from the grid
/// font; the Latin path is untouched (a fallback only fires on a miss, so the
/// default look never changes). Ordered mono-first to keep grid metrics closest.
const SCRIPT_FALLBACKS: &[&str] = &[
    "Noto Sans Mono CJK SC",
    "Noto Sans Mono CJK JP",
    "Noto Sans Mono CJK KR",
    "Noto Sans CJK SC",
    "Noto Sans CJK JP",
    "Noto Sans Devanagari",
    "Noto Sans Mono",
];

/// The installed subset of [`SCRIPT_FALLBACKS`], built once into a gpui
/// `FontFallbacks`. Filtered to what's actually present (the same discipline as
/// [`resolve_family`]) so we never request an absent family. `None` when the box
/// has no non-Latin coverage at all — a missing glyph still tofus then, but
/// nothing regresses. Built lazily, after [`init_font_registry`] has run.
pub(crate) fn script_fallbacks() -> Option<gpui::FontFallbacks> {
    static FB: OnceLock<Option<gpui::FontFallbacks>> = OnceLock::new();
    FB.get_or_init(|| {
        let present: Vec<String> = SCRIPT_FALLBACKS
            .iter()
            .filter(|f| font_available(f))
            .map(|f| (*f).to_string())
            .collect();
        (!present.is_empty()).then(|| gpui::FontFallbacks::from_fonts(present))
    })
    .clone()
}

/// When the grid starts handing gpui its per-glyph fallback chain.
///
/// A font that carries [`script_fallbacks`] makes gpui load every face of every
/// family in the chain the first time the font is resolved — on Parker's box
/// seven weights each of the Noto Sans CJK families, six of Noto Sans Mono and
/// seven of Noto Sans Devanagari, about 5 MiB of mapped font files and parsed
/// tables in an idle window that has not drawn one CJK glyph (#953). The chain
/// only ever changes a glyph the run's own font has no shape for: gpui gives
/// every other character to the primary font, with or without a chain. So the
/// chain is withheld until the first frame whose rows hold such a glyph, put on
/// every run of that frame, and carried by every grid font from then on, which
/// is exactly what the grid did before.
///
/// One per process, like the chain itself; the tests build their own.
pub(crate) struct FallbackLatch(std::sync::atomic::AtomicBool);

static GRID_FALLBACKS: FallbackLatch = FallbackLatch::new();

impl FallbackLatch {
    pub(crate) const fn new() -> Self {
        Self(std::sync::atomic::AtomicBool::new(false))
    }

    fn armed(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The chain a grid font carries right now: none until a row has needed it.
    fn chain(&self) -> Option<gpui::FontFallbacks> {
        if self.armed() {
            script_fallbacks()
        } else {
            None
        }
    }

    /// Read a frame's rows before they are shaped. If any holds a glyph its own
    /// run's font does not carry, switch the chain on and hang it on every run
    /// of the frame, so the row that needed it is drawn with it. Returns whether
    /// this call is the one that switched it on.
    ///
    /// `face` names a run's font as the coverage check knows it, and `covers`
    /// answers whether that face has a glyph for a character. ASCII is never
    /// asked about: gpui gives it to the primary font whatever the chain says.
    fn arm<K: Copy>(
        &self,
        lines: &mut [(String, Vec<TextRun>)],
        face: impl FnMut(&Font) -> K,
        covers: impl FnMut(K, char) -> bool,
    ) -> bool {
        if self.armed() || !rows_need_fallbacks(lines, face, covers) {
            return false;
        }
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        let chain = script_fallbacks();
        for (_, runs) in lines.iter_mut() {
            for run in runs {
                run.font.fallbacks = chain.clone();
            }
        }
        true
    }
}

/// Whether any run holds a non-ASCII character its own font has no glyph for.
/// A row whose runs do not tile its text is answered yes, which is the old
/// behaviour, rather than guessed at.
fn rows_need_fallbacks<K: Copy>(
    lines: &[(String, Vec<TextRun>)],
    mut face: impl FnMut(&Font) -> K,
    mut covers: impl FnMut(K, char) -> bool,
) -> bool {
    for (text, runs) in lines {
        if text.is_ascii() {
            continue;
        }
        let mut at = 0;
        for run in runs {
            let Some(span) = text.get(at..at + run.len) else {
                return true;
            };
            at += run.len;
            if span.is_ascii() {
                continue;
            }
            let key = face(&run.font);
            if span.chars().any(|ch| !ch.is_ascii() && !covers(key, ch)) {
                return true;
            }
        }
    }
    false
}

/// Whether a font's own face — its fallbacks ignored — has a glyph for `ch`.
/// The grid asks about the same box-drawing and prompt glyphs every frame until
/// the chain is armed, so a yes is remembered; a no arms the chain at once and
/// is never asked again.
fn face_has_glyph(ts: &gpui::TextSystem, face: gpui::FontId, ch: char) -> bool {
    thread_local! {
        static HAS: RefCell<std::collections::HashSet<(gpui::FontId, char)>> =
            RefCell::default();
    }
    if HAS.with(|h| h.borrow().contains(&(face, ch))) {
        return true;
    }
    let yes = ts.advance(face, px(16.), ch).is_ok();
    if yes {
        HAS.with(|h| h.borrow_mut().insert((face, ch)));
    }
    yes
}

/// [`FallbackLatch::arm`] for the grid, against gpui's own fonts.
fn arm_grid_fallbacks(lines: &mut [(String, Vec<TextRun>)], ts: &gpui::TextSystem) {
    GRID_FALLBACKS.arm(
        lines,
        |f| {
            let mut bare = f.clone();
            bare.fallbacks = None;
            ts.resolve_font(&bare)
        },
        |id, ch| face_has_glyph(ts, id, ch),
    );
}

/// The grid's face for a theme and weight, with no fallback chain at all.
fn grid_face(th: &Theme, weight: FontWeight) -> Font {
    // Crawl mode swaps the whole grid to the bundled News-Gothic crawl font,
    // italic, for that iconic recede-into-the-distance look. The perspective
    // itself is the renderer's job (the tube's crawl warp); here we only change
    // the typeface. Lines are shaped as runs, so the proportional font lays out
    // correctly even though the grid advances per cell.
    let family = if th.crawl {
        resolve_family(crate::theme::CRAWL_FONT_FAMILY)
    } else {
        resolve_family(&th.font_family)
    };
    let mut f = font(family);
    f.weight = weight;
    if th.crawl {
        f.style = FontStyle::Italic;
    }
    f
}

/// The live grid's font: per-glyph fallback so CJK / Devanagari content renders
/// real glyphs instead of tofu boxes, once a row has needed it (see
/// [`FallbackLatch`]); it only fires for glyphs the primary mono font is missing.
pub(crate) fn grid_font(th: &Theme, weight: FontWeight) -> Font {
    let mut f = grid_face(th, weight);
    f.fallbacks = GRID_FALLBACKS.chain();
    f
}

/// The grid's font for the FOCUS reader, which draws a transcript the live grid
/// may never have shown: it carries the chain from the start, as before.
fn reader_grid_font(th: &Theme, weight: FontWeight) -> Font {
    let mut f = grid_face(th, weight);
    f.fallbacks = script_fallbacks();
    f
}

/// Crawl-mode row centring: alacritty fills each row to full width with blank
/// cells, so trim the trailing blanks (clamping the runs to match) and hand back
/// the visible content to be justify-centred. Returns `None` for a blank row.
/// Shared by the live pane and the FOCUS mirror so both centre identically.
pub(crate) fn crawl_centered_runs(
    text: String,
    runs: Vec<TextRun>,
) -> Option<(String, Vec<TextRun>)> {
    let keep = text.trim_end_matches(' ').len();
    if keep == 0 {
        return None;
    }
    let mut acc = 0usize;
    let mut cut = Vec::with_capacity(runs.len());
    for mut r in runs {
        if acc >= keep {
            break;
        }
        if acc + r.len > keep {
            r.len = keep - acc;
        }
        acc += r.len;
        cut.push(r);
    }
    Some((text[..keep].to_string(), cut))
}

/// Paint a selection background over glyph columns `[from, to)` of a wrapped
/// row's styled runs, splitting the two boundary runs so ONLY the selected glyphs
/// are tinted (the surrounding text keeps its own styling). `from`/`to` are char
/// offsets into `text`. Used by the FOCUS reader to draw a click-drag selection.
pub fn highlight_runs(
    text: &str,
    runs: &[TextRun],
    from: usize,
    to: usize,
    bg: Hsla,
) -> Vec<TextRun> {
    if from >= to {
        return runs.to_vec();
    }
    // char offset → byte offset (clamped to the string end past the last glyph)
    let byte_of = |c: usize| {
        text.char_indices()
            .nth(c)
            .map(|(b, _)| b)
            .unwrap_or(text.len())
    };
    let (fb, tb) = (byte_of(from), byte_of(to));
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut acc = 0usize;
    for r in runs {
        let (r0, r1) = (acc, acc + r.len);
        acc = r1;
        // Split this run at the selection edges that fall inside it, then tint the
        // piece that lies within [fb, tb).
        let mut cuts = vec![r0, r1];
        if fb > r0 && fb < r1 {
            cuts.push(fb);
        }
        if tb > r0 && tb < r1 {
            cuts.push(tb);
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let (s, e) = (w[0], w[1]);
            if e <= s {
                continue;
            }
            let mut nr = r.clone();
            nr.len = e - s;
            if s >= fb && e <= tb {
                nr.background_color = Some(bg);
            }
            out.push(nr);
        }
    }
    out
}

/// Cursor & nav keys carry modifiers in xterm's CSI 1;<mod> form, so ctrl+→/←
/// skip by word, shift+→/← extend selection, and so on.
///
/// Pressed plain they have two forms, and a program picks: one that turned
/// application cursor keys on (`app_cursor`) reads `ESC O A` and takes
/// `ESC [ A` for three keys. `less`, `man` and every curses program do.
fn cursor_key_bytes(ks: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let fin = match ks.key.as_str() {
        "up" => b'A',
        "down" => b'B',
        "right" => b'C',
        "left" => b'D',
        "home" => b'H',
        "end" => b'F',
        _ => return None,
    };
    let m = &ks.modifiers;
    // xterm modifier code: 1 + shift(1) + alt(2) + ctrl(4)
    let code = 1 + u8::from(m.shift) + u8::from(m.alt) * 2 + u8::from(m.control) * 4;
    Some(if code == 1 {
        vec![0x1b, if app_cursor { b'O' } else { b'[' }, fin]
    } else {
        format!("\x1b[1;{code}{}", fin as char).into_bytes()
    })
}

/// The keys that erase columns `from..=to` of `row` from the line being typed
/// on it, with the cursor at column `caret`: walk the caret to just past the
/// run, then rub out each character of it with DEL, which is what Backspace
/// sends and what readline, zsh and Claude Code all read as "delete the
/// character before the caret".
///
/// The walk and the count are in characters, not cells, so a wide
/// character's spacer is skipped. Left of the caret every cell is text,
/// typed spaces included. Right of it, a blank past the row's last printed
/// character is not text at all — a keyboard selection grown leftwards takes
/// the blank cell the caret sits on at the end of a line — and counting one
/// would rub out a real character in its place, so the run stops at the
/// text. A run that holds no text erases nothing: `None`.
///
/// What it cannot see is where the line editor's text begins. A run reaching
/// back over a prompt sends a DEL for each prompt glyph too, and those land
/// at the start of the line, where a line editor ignores them.
fn erase_run_keys(
    row: &[crate::vt::Cell],
    from: usize,
    to: usize,
    caret: usize,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    let counts = |c: &crate::vt::Cell| {
        !c.flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
    };
    let printed = row
        .iter()
        .rposition(|c| counts(c) && !matches!(c.c, ' ' | '\0'));
    let text_end = printed.max(caret.checked_sub(1))?;
    let to = to.min(text_end).min(row.len().checked_sub(1)?);
    if from > to {
        return None;
    }
    let chars = |cells: std::ops::Range<usize>| row[cells].iter().filter(|c| counts(c)).count();
    let erase = chars(from..to + 1);
    if erase == 0 {
        return None;
    }
    let past = to + 1;
    let (walk, arrow): (usize, &[u8]) = match (caret > past, app_cursor) {
        (true, false) => (chars(past..caret), b"\x1b[D"),
        (true, true) => (chars(past..caret), b"\x1bOD"),
        (false, false) => (chars(caret..past), b"\x1b[C"),
        (false, true) => (chars(caret..past), b"\x1bOC"),
    };
    let mut keys = arrow.repeat(walk);
    keys.resize(keys.len() + erase, 0x7f);
    Some(keys)
}

/// One synthetic wheel notch, encoded the way the running app asked for its
/// mouse reports: SGR when it negotiated 1006, otherwise the legacy X10 form.
/// Target column 1, row 2: Codex reserves the first row for a pinned prompt
/// header and ignores wheel reports outside the transcript body. Scroll mode
/// and [`TerminalView::seek_agent_prompt`] use this to scroll a full-screen TUI
/// that keeps its scrollback to itself.
fn wheel_step_bytes(up: bool, sgr: bool) -> Vec<u8> {
    let button: u8 = if up { 64 } else { 65 };
    if sgr {
        format!("\u{1b}[<{button};1;2M").into_bytes()
    } else {
        vec![0x1b, b'[', b'M', 32 + button, 33, 34]
    }
}

/// A `gpui` keystroke in the terms [`crate::keylayer`] decides with.
///
/// The one place a `Keystroke` is translated, so that the question *does this
/// keystroke type a character* is answered once. gpui fills `key_char` for
/// `alt+r` with `"r"`, which is how a chord came to read as a letter in two
/// different surfaces before [`crate::workbench::types_a_character`] existed.
pub(crate) fn keylayer_key(ks: &Keystroke) -> crate::keylayer::Key<'_> {
    let m = &ks.modifiers;
    crate::keylayer::Key {
        key: ks.key.as_str(),
        alt: m.alt,
        control: m.control,
        shift: m.shift,
        platform: m.platform,
        function: m.function,
        types_char: crate::workbench::types_a_character(
            ks.key_char.as_deref(),
            m.alt,
            m.control,
            m.platform,
        ),
    }
}

/// Map a paging keystroke to a [`ReadNav`], or `None` for anything else.
///
/// The gesture itself is [`crate::keylayer::paging`]'s table, because the FOCUS
/// modal's claim on these four keys and the pane's own scrollback binding are the
/// same four keys — and a second copy is how one of them quietly stops matching.
/// This is the naming layer over it.
fn read_nav(k: &crate::keylayer::Key) -> Option<ReadNav> {
    use crate::keylayer::Paging;
    Some(match crate::keylayer::paging(k)? {
        Paging::PageUp => ReadNav::PageUp,
        Paging::PageDown => ReadNav::PageDown,
        Paging::Top => ReadNav::Top,
        Paging::Bottom => ReadNav::Bottom,
    })
}

/// Whether a prompt seek may send its next scroll step: nobody has pressed a
/// key in the pane since it started, and the program is still in the mouse mode
/// (or not) that the walk chose its step for (issue #322).
fn seek_may_continue(keys0: u64, keys_now: u64, mouse0: bool, mouse_now: bool) -> bool {
    keys_now == keys0 && mouse_now == mouse0
}

/// A function key's xterm sequence, with its modifiers in the CSI parameter
/// (1 + shift 1 + alt 2 + ctrl 4). F1 never gets here: the key layer routes it
/// to Help first. Without these, F2 to F12 reached no program at all, since
/// they carry no `key_char` (issue #1084).
fn function_key_bytes(key: &str, m: &gpui::Modifiers) -> Option<Vec<u8>> {
    let n: u8 = key.strip_prefix('f')?.parse().ok()?;
    let param = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let ss3 = |c: char| {
        if param == 1 {
            format!("\x1bO{c}")
        } else {
            format!("\x1b[1;{param}{c}")
        }
    };
    let tilde = |code: u8| {
        if param == 1 {
            format!("\x1b[{code}~")
        } else {
            format!("\x1b[{code};{param}~")
        }
    };
    let seq = match n {
        1 => ss3('P'),
        2 => ss3('Q'),
        3 => ss3('R'),
        4 => ss3('S'),
        5 => tilde(15),
        6 => tilde(17),
        7 => tilde(18),
        8 => tilde(19),
        9 => tilde(20),
        10 => tilde(21),
        11 => tilde(23),
        12 => tilde(24),
        _ => return None,
    };
    Some(seq.into_bytes())
}

/// The control character Ctrl makes of a key, as xterm sends it: a letter's
/// place in the alphabet, the five marks that follow Z in ASCII, and the
/// digits and `/` that stand in for marks a keyboard makes awkward to reach.
fn control_byte(key: &str) -> Option<u8> {
    if key == "space" {
        return Some(0);
    }
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    Some(match c.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 - b'a' + 1,
        '@' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '/' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

/// gpui Keystroke → PTY bytes. `app_cursor` is whether the program turned
/// application cursor keys on.
fn keystroke_bytes(ks: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let m = &ks.modifiers;
    if let Some(bytes) = function_key_bytes(ks.key.as_str(), m) {
        return Some(bytes);
    }
    // Enter: plain submits (CR); shift/alt+enter sends a literal newline (LF) so
    // multi-line input in claude/codex inserts a line break instead of submitting.
    if ks.key.as_str() == "enter" && !m.control {
        return Some(if m.shift || m.alt {
            vec![b'\n']
        } else {
            vec![b'\r']
        });
    }
    if m.alt {
        // alt+arrows move pane focus by direction; alt+r opens the FOCUS reader (the 👓 header
        // glyph it replaces is gone); alt+v / alt+h and the ctrl+alt chords
        // split; alt+w closes the focused pane — all owned by the Workspace.
        // alt+k flips the pane's face and is the PANE's own, handled in `on_key`
        // before this is ever reached; it is listed anyway, because a chord
        // absent from the table is one deleted `return` away from arriving as
        // ESC k. Taking alt+r costs readline's revert-line, alt+v its
        // page-scroll, alt+h its mark-paragraph, alt+w its copy-region-as-kill
        // and alt+k its (unbound-by-default) slot (^W werase is ctrl+w, taken a
        // layer up in `on_key` only while a document box is up, and is
        // untouched here) — fair trades for one-hand pane chords.
        //
        // THE LIST ITSELF LIVES IN `workbench`, because the bench needs exactly
        // the same one: a terminal and a bench are both content inside a pane,
        // and the window's gestures have to survive whichever is on top. It was
        // written out here and nowhere else, so the bench competed for all of
        // them and won — see [`crate::keylayer::window_chord`] (#524).
        if crate::keylayer::window_chord(ks.key.as_str(), m.alt, m.control) {
            return None;
        }
        // A tab hotkey the window holds leaves too. One it does not hold —
        // digits switched off, a letter nobody pinned — is the program's.
        if crate::keylayer::held_tab_chord(ks.key.as_str(), m.alt, m.control, m.shift).is_some() {
            return None;
        }
        // other alt+<char>: ESC prefix for readline (alt+b, alt+f, alt+.)
        let base = ks.key_char.as_ref().map(|s| s.as_bytes().to_vec())?;
        let mut out = vec![0x1b];
        out.extend(base);
        return Some(out);
    }
    if let Some(byte) = control_byte(ks.key.as_str()).filter(|_| m.control) {
        return Some(vec![byte]);
    }
    if m.control && matches!(ks.key.as_str(), "pageup" | "pagedown") {
        return None; // workspace: tab switching
    }
    // ctrl+arrows belong to the SHELL, not the workspace: they fall through to
    // `cursor_key_bytes` as CSI 1;5 so readline/zsh word-jump works in every
    // pane, split or not. Pane focus is alt+arrows, which costs the terminal
    // nothing it had a use for.
    if let Some(bytes) = cursor_key_bytes(ks, app_cursor) {
        return Some(bytes);
    }
    let seq: &[u8] = match ks.key.as_str() {
        "enter" => b"\r",
        "backspace" => &[0x7f],
        "tab" if m.shift => b"\x1b[Z",
        "tab" => b"\t",
        "escape" => &[0x1b],
        "pageup" => b"\x1b[5~",
        "pagedown" => b"\x1b[6~",
        "delete" if m.control => b"\x1b[3;5~",
        "delete" => b"\x1b[3~",
        "space" => b" ",
        _ => return ks.key_char.as_ref().map(|s| s.as_bytes().to_vec()),
    };
    Some(seq.to_vec())
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

// ───────────────────────────── the workbench face ──────────────────────────
//
// The pane's half of [`crate::workbench`]: what a click does, how an answer
// reaches the agent, and the element tree for the bench itself. The rules live
// in that module and are tested there; this is the wiring.
impl TerminalView {
    /// Show a face. Idempotent, so a click on the chip already lit is free.
    ///
    /// The Document face is refused to a pane with no document: there would be
    /// nothing to draw, and a face that shows nothing while swallowing every
    /// key is a pane that has silently stopped working. The only way onto it
    /// is [`Self::show_document`], which brings the document with it.
    pub fn set_face(&mut self, face: crate::workbench::Face, cx: &mut Context<Self>) {
        if face == crate::workbench::Face::Document && self.doc.is_none() {
            return;
        }
        if self.bench.face() != face {
            self.grid_paint.update(cx, |v, _| v.clear_afterglow());
            self.bench.set_face(face);
            self.document_visibility(self.shown.load(std::sync::atomic::Ordering::Relaxed), cx);
            // A pane whose face changed has changed what its keystrokes mean,
            // so the header's own count and the tab badge both want redrawing.
            cx.notify();
        }
    }

    /// alt+k. On a pane showing a document it moves between the document and
    /// its shell; anywhere else it swaps the terminal and the bench. See
    /// [`crate::workbench::next_face`].
    pub fn toggle_face(&mut self, cx: &mut Context<Self>) {
        self.grid_paint.update(cx, |v, _| v.clear_afterglow());
        self.bench.toggle_face(self.doc.is_some());
        self.document_visibility(self.shown.load(std::sync::atomic::Ordering::Relaxed), cx);
        cx.notify();
    }

    /// Put a work object on this pane's bench.
    ///
    /// The one entry point, whichever transport carried it: the MCP verb, a
    /// dropped file and a fenced block in the transcript all arrive here, so
    /// there is one place where a surface becomes visible and one place to put
    /// a breakpoint when it does not.
    pub fn present(&mut self, mut post: crate::surface::Post, cx: &mut Context<Self>) {
        // An MCP caller is "this pane's agent" when its pid runs under this
        // pane's shell, and "somebody else" otherwise — another pane's agent,
        // or a script. Decided here, once, where both pids are known, rather
        // than at every paint; the relay that stamped the pid could not know
        // which pane it was talking about.
        if let (Some(s), Some(shell)) = (post.surface.as_mut(), self.shell_pid()) {
            if let crate::surface::Origin::Mcp { pid, own: None } = s.origin {
                s.origin = crate::surface::Origin::Mcp {
                    pid,
                    own: Some(crate::ctl::descends_from(pid, shell)),
                };
            }
        }
        // The transcript is a REPORTER of a round the channel OWNS. Both now
        // spell a question's id the same way (`channel::question_surface_id`),
        // so a derived question for a round this channel is carrying would
        // land on the channel's own card and overwrite it — losing the round
        // strip, which only the channel can build, because only the channel is
        // told that an ask is a round of several questions rather than one.
        //
        // Dropped rather than merged: the channel re-presents the whole round
        // whenever anything about it changes, so there is nothing in this copy
        // that the surviving card does not already have.
        if let Some(s) = post.surface.as_ref() {
            if matches!(s.kind, crate::surface::Kind::Question(_))
                && s.origin == crate::surface::Origin::Derived
                && self.wb_channel.owns(&post.id).is_some()
            {
                return;
            }
        }
        // A reply the agent presented itself means the hook's copy of the same
        // turn is not wanted — see [`crate::channel::State::saw_response`].
        if let Some(s) = post.surface.as_ref() {
            if matches!(s.kind, crate::surface::Kind::Response(_))
                && s.origin != crate::surface::Origin::Hook
            {
                self.wb_channel.saw_response();
            }
        }
        // An artifact the agent presented is something it handed over, and the
        // header chip names it. Read before the bench takes the post.
        if let Some(s) = post.surface.as_ref() {
            if post.op != crate::surface::Op::Retire {
                self.handover_presented(s);
            }
        }
        if self.bench.apply(post).is_some() {
            cx.notify();
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = self.resolved_theme(cx);
        let focused_now = self.focus_handle(cx).is_focused(window);
        let letter_glow = th
            .grade
            .letter_glow_for_focus(focused_now, th.terminal_light);
        // INACTIVE TERMINALS blur, in logical px: at 100% a little past the
        // frosted backdrop behind a TERMINIMALIST popup (7px, `Skin::popup`).
        let pwords = crate::lang::current().strings().parts;
        let inactive_blur = if focused_now {
            0.0
        } else {
            th.grade.inactive_blur_at_edge() * INACTIVE_BLUR_PX
        };
        let mut grid_th = th.clone();
        grid_th.grade.text = th.grade.text_for_focus(focused_now, th.terminal_light);
        // ACTIVE TERMINALS brightness: the focused pane's text and background
        // are drawn this much lighter, through the per-channel levels the grade
        // already multiplies by, so the per-cell loop gains no work. It is the
        // inactive veil's partner, and it does not use master brightness, which
        // never lifts text (see `graded`). A field a skin paints ungraded stays
        // where the skin put it; the letters on it still lift.
        if focused_now {
            let gain = th.grade.active_brightness_at_edge();
            grid_th.grade.text *= gain;
            grid_th.grade.background *= gain;
        }
        let menu_skin = crate::skin::for_theme(cx, &th, th.grade.scale);
        // The floating square re-records where its controls are as it paints.
        self.float_zones.borrow_mut().clear();
        // right-click context menu (Copy / Paste / Open link), anchored at the cursor
        let ctx_menu_el = self.ctx_menu.map(|pos| {
            let link = self.link_under(pos).filter(|l| !crate::cutlink::is_cut(l));
            // A code file or a pull request link offers the flyout too.
            let side = (self.bench.face() == crate::workbench::Face::Terminal)
                .then(|| self.side_target_under(pos))
                .flatten();
            // The bench's selection counts too, and on the bench face it is
            // usually the only one — the grid behind it is not what a person
            // dragged over. Both are checked so the row is live in either
            // case and the handler below picks whichever exists.
            let has_sel = self.has_selection() || self.bench_selected_text().is_some();
            let (acc, surf, txt, faint, ff) = (
                th.accent,
                th.surface,
                th.text,
                th.faint,
                menu_skin.font_family.clone(),
            );
            let row = |label: &str, lit: bool| {
                div()
                    .px(px(13.))
                    .py(px(5.))
                    .cursor_pointer()
                    .text_color(if lit { txt } else { faint })
                    .hover(move |s| s.bg(acc.alpha(0.22)))
                    .child(label.to_string())
            };
            // A link row: the action, and the click that does the same thing
            // without the menu, dim at the right edge.
            let link_row = |label: &str, keys: &'static str| {
                div()
                    .px(px(13.))
                    .py(px(5.))
                    .flex()
                    .justify_between()
                    .gap(px(18.))
                    .cursor_pointer()
                    .text_color(txt)
                    .hover(move |s| s.bg(acc.alpha(0.22)))
                    .child(label.to_string())
                    .child(
                        div()
                            .debug_selector(move || format!("ctx-hint-{keys}"))
                            .text_color(txt.alpha(0.8))
                            .child(keys),
                    )
            };
            let s = crate::lang::current().strings();
            let mut menu = div()
                .id("pane-context-menu")
                .debug_selector(|| "pane-context-menu".to_string())
                .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                    v.ctx_menu = None;
                    cx.notify();
                }))
                .flex()
                .flex_col()
                .min_w(px(168.))
                .py(px(4.))
                .bg(surf)
                .border_1()
                .border_color(acc.alpha(0.55))
                .rounded(menu_skin.rad_raw(8.))
                .occlude()
                .text_size(menu_skin.text_px(13.))
                .font_family(ff)
                .shadow_md()
                .map(|d| menu_skin.finish(d));
            // Opened from the header's cache chip: keep warm alone, with the
            // cache's detail above it.
            if self.ctx_menu_warm {
                let rows = self.keep_warm_rows(true, (acc, txt, faint), cx);
                return deferred(
                    anchored()
                        .position(pos)
                        .snap_to_window()
                        .child(menu.min_w(px(240.)).children(rows)),
                );
            }
            if let (None, Some(open)) = (&link, side.clone()) {
                // A `path:line` the link reader does not take still opens in
                // the flyout, and that is the only row it has.
                menu = menu.child(link_row(s.flyout.menu_open, "alt+click").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _, _, cx| {
                        cx.emit(OpenSide {
                            target: open.target.clone(),
                            line: open.line,
                        });
                        v.ctx_menu = None;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ));
                menu = menu.child(div().my(px(3.)).h(px(1.)).bg(faint.alpha(0.35)));
            }
            if let Some(l) = link {
                // The rows come from `docopen::link_menu`, so a row is offered
                // only where it does something: Open here on a document TD can
                // draw, Reveal where there is a file to point at, never on an
                // http link. Copy link copies what the click resolved — the
                // absolute path, or the URL.
                let item = reveal_target(&l);
                // The square floats over the terminal face only.
                let doc = (self.bench.face() == crate::workbench::Face::Terminal)
                    .then(|| self.document_of(&l))
                    .flatten();
                let (row_at, _, _) = self.viewport_cell(pos);
                for entry in
                    crate::docopen::link_menu(doc.is_some(), side.is_some(), item.is_some())
                {
                    let el = match entry {
                        crate::docopen::LinkItem::OpenSide => {
                            let open = side.clone();
                            link_row(s.flyout.menu_open, "alt+click").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _, _, cx| {
                                    if let Some(open) = open.clone() {
                                        cx.emit(OpenSide {
                                            target: open.target,
                                            line: open.line,
                                        });
                                    }
                                    v.ctx_menu = None;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                        }
                        crate::docopen::LinkItem::OpenHere => {
                            let doc = doc.clone();
                            link_row(s.m_open_here, "alt+click").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _, _, cx| {
                                    if let Some(doc) = doc.clone() {
                                        let _ = v.open_to_read(doc, Some(row_at), cx);
                                    }
                                    v.ctx_menu = None;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                        }
                        crate::docopen::LinkItem::OpenBeside => {
                            let doc = doc.clone();
                            link_row(s.m_open_beside, "ctrl+alt+click").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _, _, cx| {
                                    if let Some(doc) = doc.clone() {
                                        v.request_beside(
                                            doc,
                                            Some(row_at),
                                            crate::docopen::Asker::Menu,
                                            None,
                                            cx,
                                        );
                                    }
                                    v.ctx_menu = None;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                        }
                        crate::docopen::LinkItem::OpenWithDesktop => {
                            let l = l.clone();
                            link_row(s.m_open_desktop, "ctrl+click").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _, _, cx| {
                                    open_with_system(&l);
                                    v.ctx_menu = None;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                        }
                        crate::docopen::LinkItem::Reveal => {
                            let item = item.clone().unwrap_or_default();
                            link_row(s.m_reveal, "shift+click").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _, _, cx| {
                                    reveal_with_system(&item);
                                    v.ctx_menu = None;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                        }
                        crate::docopen::LinkItem::CopyLink => {
                            let l = l.clone();
                            link_row(s.m_copy_link, "").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(l.clone()));
                                    cx.write_to_primary(ClipboardItem::new_string(l.clone()));
                                    v.ctx_menu = None;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                        }
                    };
                    menu = menu.child(el);
                }
                // A rule between what the link offers and what the pane does.
                menu = menu.child(div().my(px(3.)).h(px(1.)).bg(faint.alpha(0.35)));
            }
            menu = menu
                .when(has_sel, |menu| {
                    menu.child(link_row(s.m_copy, "Ctrl+Shift+C").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, _, cx| {
                            v.copy_what_is_selected(cx);
                            v.ctx_menu = None;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ))
                })
                .child(link_row(s.m_paste, "Ctrl+Shift+V").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _, _, cx| {
                        if !v.bench_takes_paste(cx) {
                            v.paste_clipboard(cx);
                        }
                        v.ctx_menu = None;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ))
                .child(link_row(s.m_clear, "Ctrl+Shift+K").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _, _, cx| {
                        v.clear_scrollback(cx);
                        v.ctx_menu = None;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ))
                // What agents may see of this pane. A pointer gesture on the
                // pane itself, and deliberately nowhere else: the control socket
                // and MCP both answer agents, and a mark an agent could lift
                // would be decoration.
                .child(div().my(px(3.)).h(px(1.)).bg(faint.alpha(0.35)))
                // Three positions, the current one marked: open, read-only (agents
                // may watch and ask, never write or type into the bench), and
                // off-limits. Picking one is a person's choice of the position.
                .children({
                    use crate::threshing_floor::AgentAccess;
                    let parts = crate::lang::current().strings().parts;
                    [
                        (
                            AgentAccess::Open,
                            parts.pane_ctx_let_agents_see,
                            "ctx-agents-open",
                        ),
                        (
                            AgentAccess::ReadOnly,
                            parts.pane_ctx_read_only,
                            "ctx-agents-read-only",
                        ),
                        (
                            AgentAccess::OffLimits,
                            parts.pane_ctx_off_limits,
                            "ctx-agents-off-limits",
                        ),
                    ]
                    .into_iter()
                    .map(|(access, label, id)| {
                        let face = menu_skin.choice_label(
                            label,
                            self.agent_access == access,
                            parts.ctl_selected,
                        );
                        row(&face, true).id(id).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _, _, cx| {
                                v.ctx_menu = None;
                                cx.stop_propagation();
                                v.set_agent_access(access, cx);
                            }),
                        )
                    })
                    .collect::<Vec<_>>()
                })
                // Orchestrator: whether the agent in this pane may start
                // agents of its own. Here because the pane is the first place
                // a person looks for it; the same row is on the pane's card
                // on the Threshing Floor. A person's click, like the three
                // rows above, and for an agent pane only.
                .when(self.hosts_agent(), |menu| {
                    let t = crate::lang::current().strings().team;
                    let (switch_on, promoted) = crate::team_view::published(self.seat);
                    let label = format!(
                        "{} {}{}",
                        if promoted { "\u{25cf}" } else { "\u{25cb}" },
                        t.orch_row,
                        if switch_on {
                            String::new()
                        } else {
                            format!(" \u{b7} {}", t.orch_needs_switch)
                        }
                    );
                    menu.child(row(&label, true).id("ctx-orchestrator").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _, _, cx| {
                            v.ctx_menu = None;
                            cx.stop_propagation();
                            cx.emit(PromoteOrchestrator(!promoted));
                            cx.notify();
                        }),
                    ))
                });
            // Keep warm, for a Claude pane: see `keepwarm.rs`. Default off.
            if self.runs_claude() {
                let rows = self.keep_warm_rows(false, (acc, txt, faint), cx);
                menu = menu
                    .child(div().my(px(3.)).h(px(1.)).bg(faint.alpha(0.35)))
                    .children(rows);
            }
            deferred(anchored().position(pos).snap_to_window().child(menu))
        });
        // PAINT mode — the wall-wide palette overlay (raised by `terminal-delight
        // ctl paint …`, e.g. the Omarchy bar's palette widget). EVERY pane draws
        // its own glyph grid at once, so a wall of terminals recolours like
        // dipping a brush: paint this one, arrow to the next, Esc when the wall
        // reads right. The tiles are the desktop's own themes — the list
        // Omarchy's picker shows ([`crate::palette::offered`]) — so a pane can
        // match every other window on the machine.
        //
        // It plays like Omarchy's own picker, mouse optional: the SELECTED pane
        // is spotlit (everything else keeps the scrim), bare arrows walk the
        // selection, and a tile's FIRST LETTER paints it. That letter is drawn
        // the way it is pressed — bigger, bolder, underlined — so the keyboard
        // is legible from the tile itself instead of a legend somewhere else.
        //
        // TWO SHELVES, cycled with `z` (`shift+z` back) or by clicking a pill:
        // FAVOURITES, and OMARCHY THEMES. A pick replaces the colours outright
        // and leaves the theme's texture. `z` can be the shelf key because no
        // theme is spelled with one (`the_shelf_key_is_not_a_chord_on_either_shelf`).
        //
        // Each pane's grid sits on the cabinet's own card ([`crate::paint::card`]),
        // the one recipe both scopes wear.
        let paint_el = theme::paint_mode(cx).then(|| {
            // the spotlight: only the focused pane is lit, and only IT answers
            // the letters — so the keyboard always has one unambiguous target.
            // Aiming the CABINET takes the light off the whole wall, because the
            // letters have gone with it.
            let sel = self.focus_handle(cx).is_focused(window)
                && theme::paint_target(cx) == theme::Target::Pane;
            let shelf = theme::paint_shelf(cx);
            let shelves = theme::shelves(cx);
            // What the pane wears, resolved once: it decides which tile is lit,
            // where a letter-cycle starts, and whether `⇧F` has anything to say.
            let worn = self.worn(cx);
            let txt = th.text;
            // This pane's own skin: the tiles and pills are chrome, so their
            // corners follow the skin, and a pane wearing its own palette gets
            // a card baked against THAT rather than against the window's.
            let card_sk = crate::skin::for_theme(
                cx,
                &th,
                self.appearance
                    .effective(&theme::outer_choice(cx))
                    .grade
                    .scale,
            );
            let mut grid = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_center()
                .items_start()
                .gap(px(crate::paint::TILE_GAP))
                .max_w(px(430.));
            // The tiles — `⟲ D` first ("stop deciding, follow the desktop
            // again"), then the shelf on show. Built by [`crate::paint`], which
            // is also what the cabinet's card draws from: one tile shape, one
            // shelf order, two surfaces that cannot disagree about either.
            // DESKTOP in the reader's language; the chord stays `D`, so a
            // word that does not start with it sits whole under the key.
            let pt = &crate::lang::current().strings().parts;
            let (lead, lead_second) = crate::paint::split_lead(pt.paint_tile_desktop);
            let mut entries = crate::paint::entries(cx, shelf, &worn, &lead);
            entries[0].second = lead_second;
            for e in entries {
                let pick = e.pick.clone();
                grid = grid.child(crate::paint::tile(&e, &th, &card_sk).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _, _, cx| {
                        // A click is unambiguous about which scope it means, so
                        // it also takes the aim — the keyboard follows the mouse
                        // rather than painting somewhere else on the next letter.
                        theme::set_paint_target(cx, theme::Target::Pane);
                        v.paint_apply(&pick, cx);
                        cx.stop_propagation();
                    }),
                ));
            }
            // The shelf pills — the visible half of `z`. Shown only when there is
            // somewhere to switch TO (no Omarchy installed → no second shelf).
            let pills = (shelves.len() > 1).then(|| {
                let mut row = div().flex().flex_row().gap(px(4.));
                for s in shelves.iter().copied() {
                    row = row.child(crate::paint::pill(s, s == shelf, &card_sk).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_v, _, _, cx| {
                            theme::set_paint_shelf(cx, s);
                            cx.stop_propagation();
                        }),
                    ));
                }
                row
            });
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                // the spotlight, and the whole reason arrows are worth pressing:
                // the pane the letters will hit sits under a THIN scrim, every
                // other pane under a heavy one. Which terminal you are painting
                // is answered from across the room, without reading a word.
                .bg(gpui::hsla(0., 0., 0., if sel { 0.42 } else { 0.78 }))
                .flex()
                .items_center()
                .justify_center()
                .when(sel, |d| {
                    // …and the selected pane is FRAMED, inset so the band reads
                    // as "this window" rather than as another card border.
                    d.border(px(3.)).border_color(txt.alpha(0.9))
                })
                .child(
                    // The tiles' own sizes are unscaled, so the card is too.
                    crate::paint::card(&th, &card_sk, 1.0, sel)
                        .child(crate::paint::card_head(
                            &th,
                            &card_sk,
                            1.0,
                            sel,
                            pt.pane_paint_card_title,
                            &worn,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(8.))
                                // Unselected cards fade back: same layout, quieter
                                // tiles, so the wall still shows what every pane is
                                // wearing. The CONTENTS fade and the card stays
                                // opaque — a card you can see the terminal through
                                // is the decal the cabinet's card learned not to be.
                                .opacity(if sel { 1.0 } else { 0.34 })
                                .children(pills)
                                .child(grid)
                                .child(
                                    // The legend is the contract: everything named
                                    // here works, and nothing that works is unnamed.
                                    // `↑ outer` is the whole discovery path for the
                                    // card hanging above the wall, so it is named
                                    // here rather than only on the card nobody has
                                    // looked up at yet.
                                    div()
                                        .text_size(card_sk.text_px(9.))
                                        .text_color(th.faint)
                                        .child(crate::paint::legend(
                                            cx,
                                            &[
                                                pt.pane_paint_legend_select,
                                                pt.pane_paint_legend_outer,
                                            ],
                                            pt.pane_paint_legend_desktop,
                                            &worn,
                                        )),
                                ),
                        ),
                )
        });
        // Menu-bar size rides the grade group: a pane uses its own scale when its
        // grade is detached, else the live outer (Mother) scale. This scrubber
        // sizes the HEADER (height + glyphs/icons), never the terminal grid.
        //
        // Its neighbours on the tray are DIFFERENT dials with different jobs,
        // and all three are read here off the one resolved grade. Chrome takes
        // `scale`; the terminal grid takes `text_size`; the bench takes its own
        // `bench_gauge`, which is `text_size` until somebody splits them.
        //
        // The two faces used to share `text_size` outright, so flipping a pane
        // kept the size somebody had chosen. They are separate now because they
        // are read differently — a grid at arm's length for hours against a
        // feed of replies — and because ctrl+wheel resolves to whichever one is
        // under the cursor, which needs somewhere distinct to land. `None` keeps
        // the old behaviour for every pane nobody has split.
        let grade = self.appearance.effective(&theme::outer_choice(cx)).grade;
        let scale = grade.scale;
        let bench_k = grade.bench_gauge();
        // This pane's chrome shape. Baked against THIS pane's palette rather than
        // the window's — a pane wearing its own theme has to have its own header
        // edge, or the two disagree by exactly the amount the pane was retinted.
        let sk = crate::skin::for_theme(cx, &th, scale);
        self.sync_size(&th, window, cx.background_executor().now());
        // Warp curvature is PER-PANE (it rides the grade group): keep this pane's
        // hit-test coefficients in sync with its OWN resolved warp, so clicks land
        // correctly whether this pane is bent and its neighbour flat, or vice versa.
        self.warp_k = theme::warp_coeffs(th.warp);
        // Does this pane's tube fire on its way in? Only a BENT tube ignites —
        // read off the resolved coefficients rather than the dial, so the gate
        // follows whatever `warp_coeffs` decides "bent" means. The elapsed test
        // is what makes it one-shot: once the window has passed the overlay
        // stops being built at all, for the rest of the pane's life.
        let frozen_ignition = crt::ignition_freeze();
        let ignites = {
            let (k1, k2) = self.warp_k;
            (k1.abs() > 1e-5 || k2.abs() > 1e-5)
                && (frozen_ignition.is_some()
                    || self.born.elapsed() < Duration::from_millis(crt::IGNITION_MS))
        };
        // edge-detected focus reporting (CSI I / CSI O) for apps that ask for it.
        // The bell persists until you actually LOOK at the pane: the focus-in
        // edge below is the acknowledgement (a click, alt+arrows, or the
        // notification jump all land here), so you never miss which agent
        // finished while you were away, and there is nothing to dismiss.
        if focused_now != self.was_focused {
            self.was_focused = focused_now;
            if focused_now {
                self.ack_bell(cx);
                // Looking at a resting pane wakes it: a fifth of a second.
                self.rest.touch(Instant::now());
            }
            if self
                .session
                .term
                .lock()
                .mode()
                .contains(TermMode::FOCUS_IN_OUT)
            {
                self.session.notifier.notify(if focused_now {
                    b"\x1b[I".to_vec()
                } else {
                    b"\x1b[O".to_vec()
                });
            }
        }
        // The inverted-read decision is needed up-front: styled_lines SKIPS the
        // logical selection highlight when inverted, because #149 re-applies the
        // selection in painted/visual order after the permutation below (a logical
        // range paints as a visually disjoint set once groups are reversed).
        let alt_screen_active = self
            .session
            .term
            .lock()
            .mode()
            .contains(TermMode::ALT_SCREEN);
        let agent_mode = self.mode.is_agent();
        let inverted = should_invert(anchor_top(), th.crawl, alt_screen_active, agent_mode);
        // Diagnostic for the anchor-top read (see docs/spec/anchor-top-read.md §7).
        if std::env::var("TD_ANCHORDEBUG").is_ok() {
            eprintln!(
                "[anchor] render pane={:?} agent={} alt_screen={} anchor_top={} crawl={} inverted={}",
                self.mode,
                agent_mode,
                alt_screen_active,
                anchor_top(),
                th.crawl,
                inverted
            );
        }
        // Covered faces still receive terminal output, but no grid pixels are
        // drawn there. The next terminal frame snapshots the current viewport.
        let mut lines =
            if self.bench.face() == crate::workbench::Face::Workbench || self.has_doc_face() {
                self.grid_paint.update(cx, |v, _| v.clear_afterglow());
                Vec::new()
            } else {
                self.styled_lines(&grid_th, inverted)
            };
        let mut glyphs = if lines.is_empty() {
            Vec::new()
        } else {
            (*self
                .styled_memo
                .borrow()
                .as_ref()
                .expect("styled viewport built")
                .glyphs)
                .clone()
        };
        // An agent's tinted bands, by grid row. They move with the rows below,
        // so a rule stays on the line it rules.
        let mut bands: styling::Bands = if lines.is_empty() {
            Vec::new()
        } else {
            (*self
                .styled_memo
                .borrow()
                .as_ref()
                .expect("styled viewport built")
                .bands)
                .clone()
        };
        arm_grid_fallbacks(&mut lines, window.text_system());
        arm_grid_fallbacks(&mut glyphs, window.text_system());
        if std::env::var("TD_ANCHORDEBUG").is_ok() {
            // The last few non-blank grid rows + whether each is detected as the
            // human prompt line — reveals a caret we don't recognise or a leading
            // box-border char that defeats detection (spec §3a/§4).
            for (t, _) in lines
                .iter()
                .rev()
                .filter(|(t, _)| !t.trim().is_empty())
                .take(3)
            {
                let head: String = t.chars().take(12).collect();
                eprintln!(
                    "[anchor]   row human_input={} head={:?}",
                    is_human_input_line(t),
                    head
                );
            }
        }
        // Crawl mode reads as a Star-Wars crawl: the prompt belongs at the near
        // (bottom) edge with output stacking UP into the distance. The grid
        // paints top-anchored, so after a clear/Ctrl+L the prompt would land at
        // the far/small top instead. Bottom-anchor the painted rows: slide them
        // down until the last non-blank row hugs the bottom edge, with the blank
        // padding pushed to the (receding) top. The row count is unchanged, so
        // layout height is identical; a full screen (vim/less, all rows used)
        // gives offset 0 and is left exactly as-is. Visual only — the grid model,
        // PTY, and shell are untouched (so the perspective shader composes on top).
        // Crawl mode ALWAYS bottom-anchors (the prompt belongs at the near edge).
        // In normal mode, content hugs the bottom too UNLESS the global
        // anchor-to-top toggle is on — then we INVERT the read: bottom-anchor
        // first (push the prompt to the grid bottom) THEN reverse the rows, so
        // the prompt lands on TOP, recent output just under it, older output
        // flowing DOWN, blank padding at the bottom ("neck looks up a tiny bit").
        //
        // Record the transform on `self` so the hit-test (`cell_at` /
        // `link_under`) and wheel scrolling can invert it: painted row `p` shows
        //   inverted: g = (rows-1 - p) - offset
        //   else:     g = p - offset            (incl. crawl)
        // The default un-anchored path leaves `(0, false)` ⇒ identity, so it is
        // byte-identical to before this feature.
        if th.crawl || !anchor_top() {
            // Bottom-anchor (crawl + default normal mode).
            self.paint_offset = bottom_anchor_rows(&mut lines, self.grid.rows);
            bottom_anchor_rows(&mut glyphs, self.grid.rows);
            if !bands.is_empty() {
                let mut shifted = vec![styling::BandRow::default(); self.paint_offset];
                shifted.extend(bands.into_iter().take(lines.len() - self.paint_offset));
                bands = shifted;
            }
            self.paint_inverted = false;
            self.paint_to_grid = None;
        } else if inverted {
            // anchor-to-top inverted read → the live input/prompt lands on top,
            // older content flows down. Agent panes group by message/box (so the
            // input box stays upright + grows DOWN as you type); shells reverse by
            // soft-wrapped logical line.
            let wraps = if agent_mode {
                Vec::new()
            } else {
                self.row_wraps()
            };
            let (new_lines, perm) = invert_logical_read(lines, &wraps, agent_mode);
            lines = new_lines;
            glyphs = invert_logical_read(glyphs, &wraps, agent_mode).0;
            // #149: paint the selection in VISUAL order now that rows are permuted,
            // so a cross-section drag highlights the visually-contiguous span (not
            // whole reversed blocks). styled_lines skipped the logical highlight.
            self.apply_visual_selection(&mut lines, &perm, &th);
            bands = perm
                .iter()
                .map(|&g| bands.get(g).cloned().unwrap_or_default())
                .collect();
            self.paint_to_grid = Some(perm);
            self.paint_inverted = true;
            self.paint_offset = 0;
        } else {
            self.paint_offset = 0;
            self.paint_inverted = false;
            self.paint_to_grid = None;
        }
        // The cell the block cursor was painted in, after the rows above moved:
        // what the cursor's afterimage remembers. Read off the memo the rows
        // came from, never off the terminal again, so it is this frame's.
        let cursor_cell = (!lines.is_empty())
            .then(|| self.styled_memo.borrow())
            .and_then(|memo| {
                let key = &memo.as_ref()?.key;
                if !key.show_cursor {
                    return None;
                }
                let g = key.cursor.point.line.0 + key.display_offset as i32;
                let g = usize::try_from(g).ok().filter(|&g| g < self.grid.rows)?;
                let p = match &self.paint_to_grid {
                    Some(perm) => perm.iter().position(|&r| r == g)?,
                    None => g + self.paint_offset,
                };
                (p < lines.len()).then_some((p, key.cursor.point.column.0))
            });
        let ps = crate::lang::current().strings();
        // UI CONFIG, the PANES layer: one config for every pane — no pane is in
        // charge of its own. The title, the state word and ⋯ are not switches.
        let ui = |k: crate::uiconfig::Key| crate::uiconfig::shown(cx, k);
        let minimal_header = sk.unboxed();
        let ui_logo = !sk.text_controls() && ui(crate::uiconfig::Key::PaneLogo);
        let ui_mode = ui(crate::uiconfig::Key::PaneMode);
        let ui_face = ui(crate::uiconfig::Key::PaneFace);
        let ui_agent = ui(crate::uiconfig::Key::PaneAgent);
        let ui_handover = ui(crate::uiconfig::Key::PaneHandover);
        let ui_surface = ui(crate::uiconfig::Key::PaneSurface);
        let ui_sliders = ui(crate::uiconfig::Key::PaneSliders);
        let ui_close = ui(crate::uiconfig::Key::PaneClose);
        // With the face toggle put away, what the bench is holding still has
        // to be said somewhere: the state word says it.
        let held = if ui_face { 0 } else { self.bench_queued() };
        let status = if held > 0 {
            let l = crate::lang::current();
            let n = held.to_string();
            format!(
                "\u{25c7} {}",
                crate::lang::fill(
                    &l.count(&l.strings().parts.pane_queued_answers, held),
                    &[("queued", &n)]
                )
            )
        } else if self.needs_input {
            // waiting on the HUMAN outranks "done": the turn isn't over, it's
            // yours. The phrases that detect it stay English (they read the
            // agent's own TUI); the chip is drawn in the reader's language.
            ps.parts.pane_status_your_turn.to_string()
        } else if self.bell_blocked() {
            ps.parts.pane_status_blocked.to_string()
        } else if self.bell {
            format!("✔ {}", ps.ph_done)
        } else if self.exited {
            ps.ph_exited.to_string()
        } else if self.superseded {
            // Not live here: another window is showing this terminal, and
            // keys typed in this pane do not reach it. A pane in this state
            // used to say "live" and swallow what was typed.
            ps.far.elsewhere.to_string()
        } else {
            ps.ph_live.to_string()
        };
        let glow = th.glow;

        // ── Responsive header ────────────────────────────────────────────────
        // As the pane narrows, the right-side controls tuck into a ⋯ overflow
        // menu in priority order. The × (close) NEVER collapses; 👓 FOCUS is the
        // LAST to go. Driven by the measured content width (one frame stale —
        // imperceptible) so the header reflows live as panes split/resize.
        let pane_w = self
            .content_bounds
            .lock()
            .unwrap()
            .map(|b| f32::from(b.size.width))
            .unwrap_or(f32::MAX);
        // Reserve the launch button before deciding which optional controls fit.
        let optical = sk.type_scale;
        let controls_w = (pane_w - 64. * scale) / optical;
        let show_human = !sk.text_controls() && SHOW_HUMAN_NAV_GLYPH && controls_w >= 470.; // 1st: 👤 ▲▼ nav
        let show_eq = !sk.text_controls() && ui_sliders && controls_w >= 410.; //    2nd: EQ / display
        let show_theme = !sk.text_controls() && ui_surface && controls_w >= 360.; //  3rd: 🎨 theme
        let show_focus = !sk.text_controls() && SHOW_FOCUS_GLYPH && controls_w >= 264.; // 4th & last: 👓 FOCUS
                                                                                        // ⋯ shows only once something is actually tucked (👤-nav is agent-only).
                                                                                        // The handover chip shrinks before anything tucks: its name above
                                                                                        // 470, the word for its list down to 264, and below that it is a row
                                                                                        // in the ⋯ menu like every other control here.
        let handover_name = controls_w >= 470.;
        let show_handover = ui_handover && controls_w >= 264. && self.has_handovers();
        // UI CONFIG's hidden controls go where narrow-pane controls already go.
        let overflow = !ui_face
            || !ui_agent
            || !ui_close
            || (SHOW_FOCUS_GLYPH && !show_focus)
            || !show_theme
            || !show_eq
            || (SHOW_HUMAN_NAV_GLYPH && !show_human && self.mode.is_agent())
            || (!show_handover && self.has_handovers());

        // The ⋯ overflow menu lists exactly the controls hidden at this width, in
        // the same order they collapse. Mirrors the right-click menu's look.
        // An asleep pane: its last screen dimmed under a card that says when,
        // what it will come back as, and what it will come back without. A
        // click on it wakes the agent, the same as a key.
        let sleep_el = self.rest.dormancy.asleep().cloned().map(|asleep| {
            let lang = crate::lang::current();
            let parts = lang.strings().parts;
            let when = crate::surface::stamp_local(asleep.since_ms, lang)
                .unwrap_or_else(|| "?".to_string());
            let mut kept = parts.sleep_card_kept.to_string();
            if let Some(model) = &asleep.model {
                kept = format!("{kept} \u{b7} {model}");
            }
            let refused = matches!(
                &self.rest.refusal,
                Some(crate::agentrest::Refusal::AgentBusy(Some(why))) if why == "open elsewhere"
            );
            let (surf, txt, acc) = (th.surface, th.text, th.accent);
            let violet = gpui::hsla(0.72, 0.45, 0.72, 1.);
            div()
                .id("sleep-card")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().alpha(0.55))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        v.rest.touch(Instant::now());
                        cx.emit(WakeAsleep);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .max_w(px(360.))
                        .px(px(16.))
                        .py(px(12.))
                        .rounded(px(9.))
                        .bg(surf.alpha(0.94))
                        .border(sk.box_border(1.))
                        .border_color(violet.alpha(0.55))
                        .shadow_md()
                        .text_color(txt)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .text_size(px(14.))
                                .child(
                                    div()
                                        .text_color(violet)
                                        .when_some(chrome_glyph_font('\u{f04b2}', &th), |d, f| {
                                            d.font_family(f)
                                        })
                                        .child(sk.control("\u{f04b2}", pwords.ctl_asleep)),
                                )
                                .child(crate::lang::fill(
                                    parts.sleep_card_since,
                                    &[("when", &when)],
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(txt.alpha(0.75))
                                .child(kept),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(if refused {
                                    gpui::hsla(0.11, 0.85, 0.60, 1.)
                                } else {
                                    acc
                                })
                                .child(if refused {
                                    parts.sleep_card_open_elsewhere
                                } else {
                                    parts.sleep_card_wake
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(txt.alpha(0.55))
                                .child(parts.sleep_card_lost),
                        ),
                )
        });
        let overflow_el = self.hdr_overflow.map(|pos| {
            let sk = &sk;
            let (acc, surf, txt, human, _ff) = (
                th.accent,
                th.surface,
                th.text,
                th.human,
                th.font_family.clone(),
            );
            let item = move |icon: &str, label: &str| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px(px(12.))
                    .py(px(6.))
                    .cursor_pointer()
                    .text_color(txt)
                    .hover(move |s| s.bg(acc.alpha(0.22)))
                    .when(!sk.text_controls(), |d| {
                        d.child(div().w(px(22.)).child(icon.to_string()))
                    })
                    .child(sk.control_text(label))
            };
            let mut menu = div()
                .flex()
                .flex_col()
                .min_w(px(196.))
                .py(px(4.))
                .bg(surf)
                .border(sk.box_border(1.))
                .border_color(acc.alpha(0.55))
                .rounded(sk.rad_raw(8.))
                .occlude()
                .text_size(sk.text_px(13.))
                .font_family(sk.font_family.clone())
                .shadow_md()
                .map(|d| sk.finish(d));
            if minimal_header {
                menu = menu.child(
                    div()
                        .px(px(12.))
                        .py(px(6.))
                        .flex()
                        .gap_2()
                        .children(self.rest_chip(&th, txt, sk, scale))
                        .children(self.memory_figure(txt, sk, scale))
                        .child(sk.control_text(&status)),
                );
            }
            if self.hosts_agent() {
                let ui = crate::lang::current().strings().ui;
                let info = &self.skills_memo.info;
                let mut details = div()
                    .max_w(px(340.))
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(format!("{} · {}", ui.skill_hdr, info.status.label(ui)))
                    .child(
                        div()
                            .text_size(sk.text_px(10.))
                            .text_color(txt.alpha(0.7))
                            .child(ui.skill_details),
                    );
                if info.pending_restart {
                    details = details.child(ui.skill_restart);
                }
                if let Some(receipt) = &info.receipt {
                    if let Some(method) = &receipt.method {
                        details = details.child(method.clone());
                    }
                    if let Some(available) = &receipt.available {
                        for source in available {
                            details = details.child(format!(
                                "✓ {} · {}",
                                source.name,
                                source.revision.chars().take(16).collect::<String>()
                            ));
                        }
                    }
                    for missing in &receipt.missing {
                        details = details.child(format!("× {}: {}", missing.name, missing.reason));
                    }
                    if let Some(reason) = &receipt.reason {
                        details = details.child(reason.clone());
                    }
                } else {
                    details = details.child(if info.bridge_ready == Some(false) {
                        ui.skill_no_bridge
                    } else {
                        ui.skill_waiting
                    });
                }
                menu = menu.child(details);
            }
            // 👤 ▲▼ message-nav keeps its live steppers inline so you can step
            // repeatedly; this row does not dismiss the menu.
            if SHOW_HUMAN_NAV_GLYPH && !show_human && self.mode.is_agent() {
                let step = |glyph: &'static str, next: bool, cx: &mut Context<Self>| {
                    div()
                        .px(px(7.))
                        .py(px(1.))
                        .rounded(sk.radius())
                        .border(sk.box_border(1.))
                        .border_color(human.alpha(0.6))
                        .text_color(human)
                        .cursor_pointer()
                        .child(sk.control_text(glyph))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _ev: &MouseDownEvent, _w, cx| {
                                cx.stop_propagation();
                                view.scroll_to_human(next, cx);
                            }),
                        )
                };
                menu = menu.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px(px(12.))
                        .py(px(6.))
                        .child(div().w(px(22.)).child(sk.control("👤", pwords.ctl_turns)))
                        .child(
                            crate::lang::current()
                                .strings()
                                .parts
                                .pane_overflow_your_messages,
                        )
                        .child(div().flex_1())
                        .child(step("▲", false, cx))
                        .child(step("▼", true, cx)),
                );
            }
            // Parker's order for a Clean header's ⋯: "agent + / surface (painter)
            // Sliders (guages) / Bench" — then what was already here.
            let uis = &crate::lang::current().strings().ui;
            if !ui_agent {
                menu = menu.child(
                    item(
                        "⌁",
                        crate::lang::current()
                            .strings()
                            .parts
                            .pane_launch_agent_chip,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _ev: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            v.hdr_overflow = None;
                            cx.emit(OpenAgentLauncher);
                            cx.notify();
                        }),
                    ),
                );
            }
            if !show_theme {
                menu = menu.child(item("🎨", uis.cfg_surface).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        v.hdr_overflow = None;
                        cx.emit(OpenThemeMenu { at: pos });
                        cx.notify();
                    }),
                ));
            }
            if !show_eq {
                menu = menu.child(item("📊", uis.cfg_sliders).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        v.hdr_overflow = None;
                        cx.emit(OpenDisplayMenu { at: pos });
                        cx.notify();
                    }),
                ));
            }
            if !ui_face {
                // The face this pane is NOT showing: one press goes there.
                let other = if self.bench.face() == crate::workbench::Face::Workbench {
                    crate::workbench::Face::Terminal
                } else {
                    crate::workbench::Face::Workbench
                };
                let queued = self.bench_queued();
                let label = if queued > 0 && other == crate::workbench::Face::Workbench {
                    format!("{} \u{b7} {queued}", other.chip())
                } else {
                    other.chip().to_string()
                };
                menu = menu.child(item("\u{25e8}", &label).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        v.hdr_overflow = None;
                        v.set_face(other, cx);
                        cx.notify();
                    }),
                ));
            }
            // Rest and sleep, by hand: pin an agent awake, or send an idle
            // one to sleep now (the clocks are skipped, never the refusals).
            if self.counts_as_agent() && self.pane_id.is_some() {
                let parts = crate::lang::current().strings().parts;
                let label = if self.rest.keep_awake {
                    format!("{} \u{2713}", parts.pane_keep_awake)
                } else {
                    parts.pane_keep_awake.to_string()
                };
                menu = menu.child(item("\u{2615}", &label).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        v.hdr_overflow = None;
                        v.rest.keep_awake = !v.rest.keep_awake;
                        v.rest.touch(Instant::now());
                        cx.notify();
                    }),
                ));
                if self.mode.is_agent() && self.rest.dormancy.asleep().is_none() {
                    menu = menu.child(item("\u{1f4a4}", parts.pane_sleep_now).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _ev: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            v.hdr_overflow = None;
                            v.rest.sleep_now = true;
                            cx.notify();
                        }),
                    ));
                }
            }
            if !show_handover && self.has_handovers() {
                let word = crate::lang::current().strings().artifacts_word;
                menu = menu.child(item("▤", word).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        v.hdr_overflow = None;
                        v.toggle_handover_page(cx);
                        cx.notify();
                    }),
                ));
            }
            if SHOW_FOCUS_GLYPH && !show_focus {
                menu = menu.child(item("👓", pwords.pane_overflow_focus).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        v.hdr_overflow = None;
                        cx.emit(OpenFocusRead);
                        cx.notify();
                    }),
                ));
            }
            if !ui_close {
                menu = menu.child(item("×", uis.cfg_close).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        v.hdr_overflow = None;
                        cx.emit(ClosePane);
                    }),
                ));
            }
            deferred(anchored().position(pos).snap_to_window().child(menu))
        });

        // The sub-tab header is this pane's TITLE — painted in the theme's
        // complement (the wheel's `C` target; defaults to the accent's opposite
        // hue, or the active dynamic's complement). Lightness is floored so a
        // dark complement override stays legible on the header.
        let bar_fg = if sk.text_controls() {
            sk.ink.ink
        } else {
            Hsla {
                l: th.complement.l.clamp(0.5, 0.92),
                ..th.complement
            }
        };

        // The global text-size scrubber now drives the MENU BAR: the bar height,
        // its glyphs/icons, and its title text all scale by `scale` together, so
        // the whole header grows/shrinks smoothly as one piece. (0.7..1.6 → a
        // 28..64px tall bar.)
        let header_h = HEADER_H * scale;
        // The glyph metric for everything in this header a person can click.
        // NOT `HICON`, which is the bar's own height budget: the bar is the
        // right size and the glyphs in it were not. See [`CHROME_GLYPH`].
        let hicon = CHROME_GLYPH * scale;
        let hicon = if sk.text_controls() {
            11. * scale
        } else {
            hicon
        };
        let hpad = px(12. * scale); // header horizontal padding / control gap

        // ── The face toggle ─────────────────────────────────────────────────
        // TERMINAL ⇄ WORKBENCH, on every pane, at the top, always. It does NOT
        // tuck into the ⋯ overflow at narrow widths and it is not behind a
        // keybinding only: a second face nobody can find is a second face
        // nobody has. The × is the only other control with that standing, and
        // for the same reason — both answer "what is this pane even doing".
        //
        // BOTH labels stay visible, because a switch with one word on it has to
        // be read twice ("is it on? on meaning what?") and a pane header is not
        // a place anyone reads twice. What changed on 2026-09-18 is that the two
        // words now share ONE bordered track instead of being two chips with a
        // gap: two adjacent buttons, each reserving its own ring, put four
        // vertical edges on the header for one binary choice, and the lit one
        // was a glowing pill you could not read the word inside. Parker: *"TERM
        // and BENCH — combine into a single bordered slider toggler, also pretty
        // unreadable"*. See [`skin::Skin::slider`].
        let face_now = self.bench.face();
        let queued = self.bench_queued();
        let face_toggle = {
            let half = |face: crate::workbench::Face, cx: &mut Context<Self>| {
                let lit = face_now == face;
                sk.slider_half(lit, sk.ink.select)
                    .text_size(sk.text_px((hicon * 0.42).max(8.5)))
                    .child(face.chip())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _ev: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            view.set_face(face, cx);
                        }),
                    )
            };
            // DOC · TERM · BENCH on a pane opened to show a document: the
            // document is what that pane is for, so it leads.
            let mut slider = sk.slider();
            if self.doc.is_some() {
                slider = slider.child(half(crate::workbench::Face::Document, cx));
            }
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.))
                .child(
                    slider
                        .child(half(crate::workbench::Face::Terminal, cx))
                        .child(half(crate::workbench::Face::Workbench, cx)),
                )
                // What the bench is holding, and WHY it is holding it. Nobody
                // looking at this pane is the old reason and lands the moment
                // it is on screen; no agent to receive it is the other, and
                // that one can sit there — so it says so rather than counting
                // silently. A person typing into the composer of a pane whose
                // agent has gone otherwise watches their words appear in the
                // mirror and has no way to know they went nowhere.
                .when(queued > 0, |d| {
                    let l = crate::lang::current();
                    let t = &l.strings().parts;
                    let n = queued.to_string();
                    let why = if self.mode.is_agent() {
                        crate::lang::fill(
                            &l.count(&t.pane_queued_answers, queued),
                            &[("queued", &n)],
                        )
                    } else {
                        crate::lang::fill(t.pane_queued_held_no_agent, &[("queued", &n)])
                    };
                    d.child(
                        div()
                            .text_size(sk.text_px((hicon * 0.40).max(8.)))
                            .text_color(th.accent)
                            .child(why),
                    )
                })
            // NO BARE NUMBER LIVES HERE.
            //
            // A second badge used to sit beside that one holding the count of
            // surfaces nobody had opened, drawn as the digit alone. Parker, on
            // seeing a `2` next to BENCH: *"the little 2 up here beside bench
            // needs to go away - not sure what that is"* — and not knowing what
            // it is IS the defect. The badge above it counts the same kind of
            // thing and says `2 answers waiting`, which anybody can read once
            // and never wonder about again.
            //
            // The rule this leaves behind: **a number on the chrome says what
            // it counts, or it does not go on the chrome.** An unread count is
            // not worth a word here, because arriving unread is the normal
            // state of a feed — the shelf rows already carry an unseen dot
            // each, which is where a person is when the distinction matters.
        };

        // The bench is built here, before the element tree that will hold it,
        // because building it needs `&mut self` and the tree below borrows the
        // pane for the rest of the frame.
        let on_bench = face_now == crate::workbench::Face::Workbench;
        // The sticky note and the crawl are the terminal's alone: not on the
        // bench (Parker's rule, see `note_layout`), and not on a document.
        let on_terminal = face_now == crate::workbench::Face::Terminal;
        // The glass seated in its bezel (`crt::rim`), for a screen the CRT pass
        // leaves flat. The pass's own flatness test, mirrored: a tube it bends
        // or crawls is rounded and shaded in the shader, and must not get both.
        let rim_strength = if !sk.glass() {
            0.0
        } else {
            crate::workbench::vignette_on(face_now, th.vignette)
        };
        let tube_bezel = tube_bezel(&th, !sk.glass());
        let seat_flat_rim = rim_strength > 0.001 && {
            let (k1, k2) = self.warp_k;
            let bent = k1.abs() >= 0.0005 || k2.abs() >= 0.0005 || (th.crawl && on_terminal);
            !bent || crate::warp::is_suppressed()
        };
        let pane_h = self
            .content_bounds
            .lock()
            .unwrap()
            .map(|b| f32::from(b.size.height))
            .unwrap_or(0.0);
        let bench_el = if on_bench {
            // The bench's own palette and its own skin — the pane's gauges, spent
            // the way a surface drawn from a palette spends them rather than the
            // way a grid does. `graded_palette` puts the six colour dials into
            // the nine colours; `with_type` puts the text-size dial into the type
            // ramp. Both are bench-local: the header above keeps the plain skin,
            // because chrome answers to the menu-bar scale and content answers to
            // these. See [`graded_palette`] and [`crate::skin::Skin::ty`].
            let mut bench_th = graded_palette(&th);
            let bench_sk = crate::skin::for_theme(cx, &bench_th, scale).with_type(bench_k);
            bench_sk.apply_chrome_ink(&mut bench_th);
            self.bench_el(
                &bench_th,
                &bench_sk,
                pane_w,
                pane_h,
                focused_now,
                cx.weak_entity(),
            )
        } else {
            div().into_any_element()
        };

        // solid, reflective header: gradient face + crisp top reflection line
        let mut lighter = th.surface;
        lighter.l = (lighter.l * 1.9).min(0.9);
        // a per-pane hover group so the ✎ affordance only reveals for THIS header
        let hdr_grp = gpui::SharedString::from(format!("pane-hdr-{}", cx.entity_id()));

        // Per-pane header LOGO, immediately left of the `▸ {label}` text. When a
        // logo is set we render it cover-cropped into a fixed square (a non-square
        // image fills + centre-crops via `.size_full()` inside an `.overflow_hidden()`
        // box). When none is set we show a dim, clickable `＋ logo` placeholder.
        // Either way a left-click emits `OpenLogoPicker` so the workspace opens the
        // image picker scoped to this pane. The square scales with the header.
        let logo_box = (header_h - 10. * scale).max(12.);
        let logo_el = {
            let base = div()
                .flex_none()
                .h(px(logo_box))
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_view, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        cx.emit(OpenLogoPicker);
                    }),
                );
            // PRECEDENCE — explicit logo, then the TOOL the agent is holding,
            // then the logo its directory lends it. A working agent wears what
            // it is doing; the moment it rests, `tool_face` goes to None and the
            // pane goes back to wearing WHERE it is. That ordering is why the
            // per-directory default did not have to be given up to get this.
            if let Some(face) = self.tool_face.as_ref().filter(|_| self.logo.is_none()) {
                let ring: gpui::Hsla = face.tint.map(|t| gpui::rgb(t).into()).unwrap_or(th.accent);
                base.w(px(logo_box))
                    .relative()
                    .overflow_hidden()
                    .rounded(sk.rad(4.))
                    .border(sk.box_border(1.))
                    .border_color(ring.alpha(0.65))
                    .child(
                        gpui::img(face.plate.clone())
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    )
                    // Lettering ONLY on the anonymous plate: a known tool's
                    // drawing is its identity and wants nothing written on it.
                    .when_some(face.mark.clone(), |d, mark| {
                        d.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(sk.text_px((logo_box * 0.42).max(7.)))
                                .font_weight(gpui::FontWeight::EXTRA_BOLD)
                                .text_color(ring)
                                .child(mark),
                        )
                    })
                    .into_any_element()
            } else if let Some(path) = self.logo.clone().or_else(|| self.dir_logo.clone()) {
                base.w(px(logo_box))
                    .overflow_hidden()
                    .rounded(sk.rad(4.))
                    .border(sk.box_border(1.))
                    .border_color(th.accent.alpha(0.35))
                    .child(
                        gpui::img(std::path::PathBuf::from(path))
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    )
                    .into_any_element()
            } else {
                // Dim, tasteful placeholder: a `＋` upload glyph + tiny label that
                // brightens on header hover (shares the per-pane hover group).
                base.gap_1()
                    .px(px(5. * scale))
                    .rounded(sk.rad(4.))
                    .border(sk.box_border(1.))
                    .border_color(bar_fg.alpha(0.18))
                    .text_color(bar_fg.alpha(0.4))
                    .group_hover(hdr_grp.clone(), move |s| {
                        s.text_color(bar_fg.alpha(0.85))
                            .border_color(sk.ink.edge_strong)
                    })
                    .child(
                        div()
                            .text_size(sk.text_px(13. * scale))
                            .when_some(chrome_glyph_font('\u{ff0b}', &th), |d, family| {
                                d.font_family(family)
                            })
                            .child(sk.control("\u{ff0b}", pwords.ctl_add)),
                    )
                    .child(
                        div()
                            .text_size(sk.text_px(9.5 * scale))
                            .child(crate::lang::current().strings().parts.pane_logo_placeholder),
                    )
                    .into_any_element()
            }
        };

        let mut header = div()
            .relative()
            .children(sk.grain())
            .children(sk.focus_hatch(focused_now))
            .font_family(sk.font_family.clone())
            .group(hdr_grp.clone())
            .h(px(header_h))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(sk.fit(0., 8. * scale)))
            .px(hpad)
            // Lit or flat is the skin's call, not this call site's — see
            // `Shine`. Both stops are this PANE's, so a retinted pane keeps its
            // own header rather than borrowing the window's.
            .bg(sk.ground(
                lighter,
                if sk.text_controls() {
                    sk.ink.panel_raised
                } else {
                    th.surface
                },
            ))
            .border_b(sk.box_border(1.))
            .border_color(if sk.unboxed() && focused_now {
                sk.ink.focus
            } else {
                sk.ink.edge_strong
            })
            .text_color(bar_fg)
            // the title / status / grid-label text scales with the bar
            .text_size(sk.text_px(th.font_size * scale))
            .child(if let Some(buf) = self.renaming.clone() {
                // inline rename box: ↵ commits, esc reverts, and a click
                // anywhere outside the box commits too (see `commit_rename`) —
                // clicking away must never leave this eating the keystrokes
                // you meant for the terminal underneath.
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .flex_1()
                    // min-width:0 lets the title actually shrink (a nowrap flex
                    // child keeps min-width:auto otherwise) — so it clips instead
                    // of shoving the controls (and the ×) off the right edge.
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .when(ui_logo, |d| d.child(logo_el))
                    .child(format!(
                        "{}{} · {buf}",
                        sk.control("▸ ", ""),
                        self.header_lead()
                    ))
                    .child(div().w(px(6.)).h(px(13.)).bg(th.cursor))
                    .into_any_element()
            } else {
                // the title doubles as the drag handle: grab it to move this
                // sub-tab onto another tab, or drop it on a pane to split there.
                // Right-click renames it (custom name wins over the OSC title).
                // On the Document face the title is the file's name, unless the
                // pane was renamed — see `header_title`.
                let label = self.header_title();
                div()
                    .id("pane-title")
                    .debug_selector(|| "pane-title".into())
                    .flex_1()
                    // min-width:0 lets the title actually shrink (a nowrap flex
                    // child keeps min-width:auto otherwise) — so it clips instead
                    // of shoving the controls (and the ×) off the right edge.
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    // A pane's title is what its program said — a command, a
                    // host, a path — so it is set as data, not as a name.
                    .map(|d| sk.data(d))
                    .when(ui_logo, |d| d.child(logo_el))
                    // The launch mark rides before the label rather than after
                    // it: the title clips on a narrow pane, and the mark is the
                    // part that says how this pane came to be here.
                    .children(self.launch_mark.filter(|_| ui_logo).map(|mark| {
                        div()
                            .flex_none()
                            .px(px(5. * scale))
                            .rounded(sk.rad(4.))
                            .border(sk.box_border(1.))
                            .border_color(th.accent.alpha(0.6))
                            .text_color(th.accent)
                            .text_size(sk.text_px(9.5 * scale))
                            .child(mark)
                    }))
                    // The Alt+digit this pane is marked with, so the person can
                    // see which key comes back here. Shown whatever the logo
                    // switch says: it is a key to press, not decoration.
                    .children(self.mark.map(|n| {
                        div()
                            .id("pane-mark")
                            .debug_selector(|| "pane-mark".into())
                            .flex_none()
                            .px(px(5. * scale))
                            .rounded(sk.rad(4.))
                            .border(sk.box_border(1.))
                            .border_color(th.accent)
                            .text_color(th.accent)
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_size(sk.text_px(9.5 * scale))
                            .child(format!("{n}"))
                    }))
                    // Under a chevron title the focused pane's » replaces the
                    // ▸: one lead mark, not two. Unfocused panes keep the ▸, so
                    // the chevron says which pane has the keyboard.
                    .children(focused_now.then(|| sk.chevron("»")).flatten())
                    // The cache clock, on the left where the eye starts: warm
                    // and for how long, kept warm, or cold, with the size of
                    // the conversation in tokens. A click opens keep warm.
                    .children(
                        self.cache_chip(crate::prompt::now_ms())
                            .map(|(text, tone)| {
                                let ink = match tone {
                                    CacheTone::Warm => th.ansi[2],
                                    CacheTone::Kept => th.ansi[3],
                                    CacheTone::Cold => th.ansi[4],
                                    CacheTone::Unmeasured => th.faint,
                                };
                                div()
                                    .id("pane-cache")
                                    .debug_selector(|| "pane-cache".into())
                                    .flex_none()
                                    .px(px(5. * scale))
                                    .rounded(sk.rad(4.))
                                    .border(sk.box_border(1.))
                                    .border_color(ink.alpha(0.6))
                                    .text_color(ink)
                                    .text_size(sk.text_px(10. * scale))
                                    .cursor_pointer()
                                    .child(text)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|view, ev: &MouseDownEvent, _w, cx| {
                                            cx.stop_propagation();
                                            view.ctx_menu = Some(ev.position);
                                            view.ctx_menu_warm = true;
                                            cx.notify();
                                        }),
                                    )
                            }),
                    )
                    .child(if !ui_mode || minimal_header {
                        // Minimal furniture puts the model in its own slot.
                        label.clone()
                    } else if focused_now && sk.chevron("»").is_some() {
                        format!("{} · {label}", self.header_lead())
                    } else {
                        if sk.text_controls() {
                            format!("{} · {label}", self.header_lead())
                        } else {
                            format!("▸ {} · {label}", self.header_lead())
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if ev.click_count >= 2 {
                                // double-click to rename (the file-manager gesture)
                                view.rename_open(cx);
                                window.focus(&view.focus_handle, cx);
                                cx.notify();
                            } else {
                                cx.emit(DragPaneStart { at: ev.position });
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if minimal_header {
                                view.hdr_overflow = Some(ev.position);
                            } else {
                                view.rename_open(cx);
                                window.focus(&view.focus_handle, cx);
                            }
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    // the control cluster keeps its natural width — only the title
                    // (min-w:0) shrinks, so these controls never get squeezed off.
                    .flex_shrink_0()
                    // roomier spacing between the header glyphs — scales with the bar
                    .gap(hpad)
                    .when(minimal_header && self.mode.is_agent(), |d| {
                        d.child(
                            div()
                                .id("pane-model")
                                .debug_selector(|| "pane-model".into())
                                .text_size(sk.text_px(11. * scale))
                                .text_color(sk.ink.ink_dim)
                                .cursor_pointer()
                                .child(self.header_lead().into_owned())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        view.hdr_overflow = Some(ev.position);
                                        cx.notify();
                                    }),
                                ),
                        )
                    })
                    .children(self.skills_chip(&th, &sk, scale, cx))
                    .when(ui_face, |d| d.child(face_toggle))
                    .when(ui_agent, |d| {
                        d.child(
                            sk.chip(false)
                                .id("launch-agent")
                                .debug_selector(|| "launch-agent".into())
                                .cursor_pointer()
                                .text_size(sk.text_px((hicon * 0.42).max(8.5)))
                                .whitespace_nowrap()
                                .child(sk.control_text(if pane_w / optical >= 470. {
                                    crate::lang::current()
                                        .strings()
                                        .parts
                                        .pane_launch_agent_chip
                                } else {
                                    "⌁"
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        cx.emit(OpenAgentLauncher);
                                    }),
                                ),
                        )
                    })
                    // What this pane's agent handed over: ARTIFACT, which opens
                    // the newest, and the list behind ▼. See `pane/handed.rs`.
                    .children(
                        show_handover
                            .then(|| self.handover_chip(&sk, hicon, handover_name, cx))
                            .flatten(),
                    )
                    // Part 1: only in an agent (claude/codex) pane — jump between
                    // *your own* messages. Coloured like your input (`th.human`).
                    // FIRST control to tuck into the ⋯ overflow as the pane narrows.
                    .when(show_human && self.mode.is_agent(), |row| {
                        // jump between YOUR messages: a 👤 bust groups the ▲/▼
                        // steppers into one unit so it reads as "your turns",
                        // not two stray arrows.
                        let step = |glyph: &'static str, next: bool, cx: &mut Context<Self>| {
                            div()
                                .px(px(2.))
                                .rounded(sk.radius())
                                .cursor_pointer()
                                .child(sk.control_text(glyph))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        view.scroll_to_human(next, cx);
                                    }),
                                )
                        };
                        row.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(1.))
                                .px_1()
                                .rounded(sk.radius())
                                .border(sk.box_border(1.))
                                .border_color(th.human.alpha(0.6))
                                .text_color(th.human)
                                // the bust matches the consistent 2× glyph set
                                .child(
                                    div()
                                        .text_size(sk.text_px(hicon))
                                        .line_height(px(hicon))
                                        .mr(px(1.))
                                        .child(sk.control("👤", pwords.ctl_turns)),
                                )
                                .child(step("▲", false, cx))
                                .child(step("▼", true, cx)),
                        )
                    })
                    // 👓 FOCUS: mirror just this pane, big, with the rest of the
                    // window dimmed back. The LAST control to collapse (kept the
                    // longest, per the tuck order) — only hides on the narrowest panes.
                    .when(show_focus, |row| {
                        row.child(
                            div()
                                .px_1()
                                .rounded(sk.radius())
                                .border(sk.box_border(1.))
                                .border_color(sk.ink.edge_strong)
                                .cursor_pointer()
                                // the FOCUS lens reads +50% over the other 2× glyphs
                                .text_size(sk.text_px(hicon * 1.5))
                                .line_height(px(hicon * 1.5))
                                .child(sk.control("👓", pwords.pane_overflow_focus))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        cx.emit(OpenFocusRead);
                                    }),
                                ),
                        )
                    })
                    // theme: a consistent 🎨 (click for the theme breakout)
                    .when(show_theme, |row| {
                        row.child(
                            div()
                                .px_1()
                                .rounded(sk.radius())
                                .border(sk.box_border(1.))
                                .border_color(sk.ink.edge_strong)
                                .cursor_pointer()
                                .text_size(sk.text_px(hicon))
                                .line_height(px(hicon))
                                .child(sk.control("🎨", pwords.ctl_look))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        cx.emit(OpenThemeMenu { at: ev.position });
                                    }),
                                ),
                        )
                    })
                    // display: a consistent EQ-waveform (click for monitor-OSD)
                    .when(show_eq, |row| {
                        row.child(
                            div()
                                .px_1()
                                .flex()
                                .items_center()
                                .rounded(sk.radius())
                                .border(sk.box_border(1.))
                                .border_color(sk.ink.edge_strong)
                                .cursor_pointer()
                                .child(eq_icon(th.accent, scale * 0.5))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        cx.emit(OpenDisplayMenu { at: ev.position });
                                    }),
                                ),
                        )
                    })
                    // ⋯ overflow: appears once anything has been tucked away. Tap to
                    // open the menu of hidden controls (built above as overflow_el).
                    .when(overflow && !minimal_header, |row| {
                        row.child(
                            div()
                                .px_1()
                                .rounded(sk.radius())
                                .border(sk.box_border(1.))
                                .border_color(sk.ink.edge_strong)
                                .cursor_pointer()
                                .text_size(sk.text_px(hicon))
                                .line_height(px(hicon))
                                .child(sk.control("⋯", pwords.ctl_menu))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|v, ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        v.hdr_overflow = if v.hdr_overflow.is_some() {
                                            None
                                        } else {
                                            Some(ev.position)
                                        };
                                        cx.notify();
                                    }),
                                ),
                        )
                    })
                    // Off-limits sits with the controls on the right, which a
                    // narrow pane keeps while its title clips: it is the one
                    // thing on this header that changes what an agent may do.
                    .children({
                        let parts = crate::lang::current().strings().parts;
                        match self.agent_access {
                            crate::threshing_floor::AgentAccess::Open => None,
                            crate::threshing_floor::AgentAccess::ReadOnly => {
                                Some(parts.pane_read_only_badge)
                            }
                            crate::threshing_floor::AgentAccess::OffLimits => {
                                Some(parts.pane_off_limits_badge)
                            }
                        }
                        .map(|badge| {
                            div()
                                .flex_none()
                                .px(px(5. * scale))
                                .rounded(sk.rad(4.))
                                .border(sk.box_border(1.))
                                .border_color(bar_fg.alpha(0.75))
                                .text_color(bar_fg)
                                .text_size(sk.text_px(9.5 * scale))
                                .child(badge)
                        })
                    })
                    // Rest and sleep: whether the window has frozen or ended
                    // this pane's agent, and what the pane costs.
                    .when(!minimal_header, |d| {
                        d.children(self.rest_chip(&th, bar_fg, &sk, scale))
                            .children(self.memory_figure(bar_fg, &sk, scale))
                            .child(sk.control_text(&status))
                    })
                    .when(ui_close, |d| {
                        d.child(
                            // close just this sub-tab (×): ends this pane's shell.
                            // Big, borderless, full-height — a generous click target;
                            // a soft hover tint stands in for the dropped border.
                            div()
                                .id("close-pane")
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .px_4()
                                .rounded_md()
                                .text_color(bar_fg)
                                .cursor_pointer()
                                // Still bigger than the other header glyphs, and by
                                // exactly as much as it always was — the old
                                // `hicon + 10` was 1.36× the old glyph metric, so
                                // the ratio is kept as a ratio rather than as an
                                // offset that would have grown to half again as
                                // dominant once the glyphs halved.
                                .text_size(sk.text_px(hicon * 1.36))
                                .line_height(px(hicon * 1.36))
                                .hover(|s| s.bg(bar_fg.alpha(0.18)))
                                .child(sk.control("×", pwords.ctl_close))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        cx.emit(ClosePane);
                                    }),
                                ),
                        )
                    }),
            );
        if !sk.text_controls() {
            header = header.shadow(header_shadows(bar_fg, glow, th.crt, th.grade.phosphor));
        }

        let jiggle = if sk.shape.tube == crate::skin::Tube::Direct {
            0.
        } else {
            self.fx.jiggle_px
        };
        let shake_y = jiggle;
        // The frame the grid sits in: a 2%/4px breathing border plus a
        // curvature-proportional inset so the bottom prompt clears the barrel
        // overscan. Same `grid_pad` the fit + hit-test use, so they stay locked.
        let (grid_pad_x, grid_pad_y) = {
            let (w, h) = self
                .content_bounds
                .lock()
                .unwrap()
                .map(|b| (f32::from(b.size.width), f32::from(b.size.height)))
                .unwrap_or((0.0, 0.0));
            let (k1, k2) = theme::warp_coeffs(th.warp);
            grid_pad_drawn(w, h, k1, k2, window.scale_factor())
        };
        // The Alt-held copy affordance: a border around the logical line under the
        // pointer with a ⎘ chip at its right edge. Painted INSIDE the tube, so it
        // bends with the glass like the text it frames — and deliberately carries
        // no gpui mouse handler, because gpui would hit-test it flat and miss.
        // The click is taken in `on_mouse_down`, which resolves through
        // `viewport_cell` and so already inverts the warp. That is why this needs
        // no `warp::set_suppressed` entry and never flattens the screen.
        let copy_el = self.copy_hint.clone().map(|hint| {
            let rows = (hint.last_paint - hint.first_paint + 1) as f32;
            let copied = self
                .copy_flash
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1200));
            let (acc, surf) = (th.accent, th.surface);
            div()
                .absolute()
                .left(px(grid_pad_x - 2.))
                .top(px(grid_pad_y + hint.first_paint as f32 * self.cell_h - 1.))
                .right(px(grid_pad_x - 2.))
                .h(px(rows * self.cell_h + 2.))
                .border_1()
                .border_color(acc.alpha(0.75))
                .rounded(px(4.))
                .child(
                    div()
                        .absolute()
                        .right(px(2.))
                        .top(px(-1.))
                        .px(px(6.))
                        .bg(surf)
                        .border_1()
                        .border_color(acc.alpha(0.75))
                        .rounded(px(4.))
                        .text_color(acc)
                        .text_size(sk.text_px(11.))
                        .child(chip_label(
                            &hint.does,
                            copied,
                            crate::lang::current().strings(),
                        )),
                )
        });
        // The bench's Alt chip: the run a held bare Alt would open, outlined,
        // with the grid's own label. Drawn in the screen's coordinates, which
        // are the flat ones the bench's text was recorded in, less the
        // screen's origin — so the tube bends it exactly as it bends the text
        // it sits on.
        //
        // The label hangs from whichever end of the outline has room: from
        // its right end when the outline reaches past the screen's middle,
        // as a whole line of text does, and from its left end otherwise. A
        // Markdown link's words are outlined alone, and a short label near a
        // card's left edge would otherwise push the label off the bench.
        let bench_hint_el = self
            .wb_alt_hint
            .filter(|_| on_bench)
            .and_then(|(x, y, w, h)| {
                let b = (*self.content_bounds.lock().ok()?)?;
                let (ox, oy) = (f32::from(b.origin.x), f32::from(b.origin.y));
                let (acc, surf) = (th.accent, th.surface);
                let from_right = x - ox + w > f32::from(b.size.width) / 2.0;
                Some(
                    div()
                        .absolute()
                        .left(px(x - ox - 3.))
                        .top(px(y - oy - 2.))
                        .w(px(w + 6.))
                        .h(px(h + 4.))
                        .border_1()
                        .border_color(acc.alpha(0.75))
                        .rounded(px(4.))
                        .child(
                            div()
                                .absolute()
                                .when(from_right, |d| d.right(px(2.)))
                                .when(!from_right, |d| d.left(px(2.)))
                                .top(px(-14.))
                                .px(px(6.))
                                .bg(surf)
                                .border_1()
                                .border_color(acc.alpha(0.75))
                                .rounded(px(4.))
                                .text_color(acc)
                                .text_size(sk.text_px(11.))
                                .whitespace_nowrap()
                                .child(crate::lang::current().strings().chip_open_here),
                        ),
                )
            });
        // What the pane is saying about the last click, in the Alt chip's own
        // shape and place: at the right end of the row the click landed on,
        // where the eye already is. Cut short with an ellipsis rather than
        // run off a narrow pane; the whole sentence is in the log. Nothing
        // on the bench face, where no click on the grid or in a document
        // could have prompted it.
        let said_el = self.said.as_ref().filter(|_| !on_bench).map(|said| {
            let (acc, surf) = (th.accent, th.surface);
            let row = said.row.unwrap_or(0) as f32;
            div()
                .absolute()
                .left(px(grid_pad_x))
                .right(px(grid_pad_x))
                .top(px(grid_pad_y + row * self.cell_h - 2.))
                .flex()
                .justify_end()
                .child(
                    div()
                        .min_w(px(0.))
                        .px(px(6.))
                        .bg(surf)
                        .border_1()
                        .border_color(acc.alpha(0.75))
                        .rounded(px(4.))
                        .text_color(acc)
                        .text_size(sk.text_px(11.))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(said.text.clone()),
                )
        });
        // Alt+O's question about an artifact TD cannot draw: a card near the
        // top of the screen, naming it, with the keys that answer it.
        let ask_el = self.ask_outside.as_ref().filter(|_| !on_bench).map(|ask| {
            let parts = crate::lang::current().strings().parts;
            let title = if ask.web {
                parts.pane_ask_browser
            } else {
                parts.pane_ask_desktop
            };
            div()
                .absolute()
                .left(px(grid_pad_x))
                .right(px(grid_pad_x))
                .top(px(grid_pad_y + self.cell_h))
                .flex()
                .justify_center()
                .child(
                    div()
                        .max_w(px(560.))
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .px(px(14.))
                        .py(px(10.))
                        .bg(th.surface.alpha(0.96))
                        .border_2()
                        .border_color(th.accent)
                        .rounded(px(6.))
                        .shadow(crate::float_shadows(th.accent, th.grade.phosphor))
                        .text_size(sk.text_px(12.))
                        .text_color(th.text)
                        .child(
                            div()
                                .text_color(th.accent)
                                .font_weight(gpui::FontWeight::BOLD)
                                .child(title),
                        )
                        .child(div().child(ask.label.clone()))
                        .child(
                            div()
                                .text_color(th.text.alpha(0.6))
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(ask.href.clone()),
                        )
                        .child(
                            div()
                                .text_color(th.accent.alpha(0.85))
                                .child(parts.pane_ask_keys),
                        ),
                )
        });
        // Scroll mode's key strip, along the bottom of the screen, so the keys
        // the mode answers are in front of the person using them.
        let scroll_el = (self.scroll_mode && on_terminal).then(|| {
            let ui = crate::lang::current().strings().ui;
            div()
                .absolute()
                .left(px(grid_pad_x))
                .right(px(grid_pad_x))
                .bottom(px(grid_pad_y))
                .px(px(8.))
                .py(px(2.))
                .bg(th.surface.alpha(0.92))
                .border_1()
                .border_color(th.accent.alpha(0.8))
                .rounded(px(4.))
                .text_color(th.accent)
                .text_size(sk.text_px(11.))
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .debug_selector(|| "scroll-strip".into())
                .child(ui.nav_scroll_strip)
        });
        // The sticky note. Its geometry comes from the same `content_bounds` the
        // warp tube is registered from, because the note is drawn through the
        // INVERSE of that tube's distortion and the two must be measuring the
        // same rectangle or the cancellation is against the wrong curve.
        // Nothing on the bench face — see [`Self::note_layout`].
        // UI CONFIG's notes switch: one for every pane, like the rest.
        let ui_notes = crate::uiconfig::shown(cx, crate::uiconfig::Key::PaneNotes);
        let note_el = self
            .note
            .clone()
            .filter(|_| on_terminal && ui_notes)
            .map(|note| {
                let paper_stock = sk.note_decoration == crate::skin::NoteDecoration::Flower;
                let flat = sk.unboxed();
                let store = self.content_bounds.clone();
                let pal = sk.marked_note_palette(&th, note.pinned);
                let peeling = self.note_hover == Some(crate::sticky::Hit::Peel);
                // The pane's own curvature, and zero while a modal has flattened the
                // whole screen — the note un-bends with everything else that frame
                // rather than being the one thing that stayed compensated.
                let (k1, k2) = if crate::warp::is_suppressed() || th.crawl {
                    (0.0, 0.0)
                } else {
                    crate::theme::warp_coeffs(th.warp)
                };
                div().absolute().inset_0().child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, cx| {
                            let Some(content) = store.lock().ok().and_then(|b| *b) else {
                                return;
                            };
                            if let Some(mut lay) = note.layout(content, flat) {
                                lay.pre_warp(content, k1, k2);
                                crate::sticky::paint(
                                    &note,
                                    &lay,
                                    &pal,
                                    peeling,
                                    paper_stock,
                                    window,
                                    cx,
                                );
                            }
                        },
                    )
                    .size_full(),
                )
            });

        // The document inside the square paints in THIS pane's resolved theme,
        // which a pane can hold apart from the window's. Handed down every
        // frame the square is up; the view repaints only when the palette or
        // the text size actually moved.
        // Who each document's ↪ sends to rides down the same way.
        if let Some(float) = &self.float {
            let theme = Arc::new(th.clone());
            let beside = self.notes_beside.0.clone();
            float.view.update(cx, |v, cx| {
                v.set_theme(theme, cx);
                v.set_beside(beside, cx);
            });
        }
        // The Document face's view, the same way.
        if let Some(doc) = self.doc_on_face() {
            let theme = Arc::new(th.clone());
            let beside = self.notes_beside.1.clone();
            doc.view.update(cx, |v, cx| {
                v.set_theme(theme, cx);
                v.set_beside(beside, cx);
            });
        }
        let float_el = self.float_el(&th, face_now, cx);
        let float_cursor = float_shows_on(face_now)
            .then(|| self.float_resize_cursor())
            .flatten();
        // Inside the same padding the grid keeps off the bent edges, so the
        // corners of a page are not the part the barrel pass pushes out of
        // the tube.
        let doc_el = self.doc_face_el((grid_pad_x, grid_pad_y), th.text);
        // The pictures programs drew, over the grid in its own cells — and only
        // over the grid: the bench and a document face show no terminal.
        let (pictures_under, pictures_over) = if on_bench || doc_el.is_some() {
            (Vec::new(), Vec::new())
        } else {
            self.picture_elements((grid_pad_x, grid_pad_y), th.crawl, window, cx)
        };

        div()
            .track_focus(&self.focus_handle(cx))
            .on_key_down(cx.listener(Self::on_key))
            // Alt pressed or let go with the pointer still: the document's
            // note boxes show and go at once, not on the next move.
            .on_modifiers_changed(
                cx.listener(|this, ev: &gpui::ModifiersChangedEvent, _, cx| {
                    this.doc_alt(&ev.modifiers, cx)
                }),
            )
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            // BOTH buttons, and the second one is not optional. gpui's
            // `on_mouse_down` filters on the button it is registered with
            // (`event.button == button`), so a handler bound only to Left is
            // never handed a right click — and every `ev.button ==
            // MouseButton::Right` branch inside it is dead code that reads as
            // live. The pane's copy/paste tray sat in exactly that state from
            // the MVP commit onward: written, rendered, documented in the help
            // modal, and unreachable, because the only registration was Left.
            // Guarded by `pane_registers_every_button_its_mouse_handler_branches_on`.
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            // A square dragged against the pane's edge leaves the pointer
            // outside it, and gpui hands this pane its mouse-up only while the
            // pointer is over it. The release that ends the drag is caught
            // here instead, or the square stays stuck to the hand. Guarded by
            // `the_pane_releases_a_float_drag_outside_itself`.
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_float_release_out))
            // A FILE DROPPED ON THIS PANE, and it is registered HERE for the
            // same reason every other bench gesture is: gpui hit-tests the
            // flat layout tree, the bench is drawn bent, and a drop target
            // hung on the composer would catch drops beside where the
            // composer appears. `bench_drop` un-bends the pointer and asks
            // the composer's own zone. Guarded by
            // `the_pane_root_takes_a_file_drop`.
            .on_drop::<gpui::ExternalPaths>(cx.listener(Self::bench_drop))
            .size_full()
            // Grade the base background too (not just cells): the DISPLAY brightness
            // / contrast / colour sliders dim the whole pane like a dimmer light —
            // crucially the flat/paper themes, whose bright background is the bulk of
            // what you see. Neutral grade short-circuits, so the default is unchanged.
            .bg(field_fill(&th, focused_now, window.is_fullscreen()))
            .relative()
            .flex()
            .flex_col()
            .font_family(sk.font_family.clone())
            // Terminal grid renders at its native size — the scrubber no longer
            // touches it (it sizes the menu bar instead; see the header below).
            .text_size(px(th.font_size))
            .text_color(th.text)
            .pt(px(shake_y.max(0.)))
            .pb(px((-shake_y).max(0.)))
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .overflow_hidden()
                    // Under Clean the terminal is open on three sides: the rule
                    // under its header stays, and the split draws the upright
                    // between neighbours (`skin::open_tiling`).
                    .when(sk.unboxed() && on_terminal, |d| {
                        let d = d.border_color(sk.ink.rule);
                        if crate::skin::open_tiling(cx) {
                            d.border_t(px(sk.m.hairline))
                        } else {
                            d.border(px(sk.m.hairline))
                        }
                    })
                    .child({
                        let store = self.content_bounds.clone();
                        let weak = cx.entity().downgrade();
                        // A direct skin registers no tube, so the renderer has
                        // nothing to bend, unless this pane's theme has the
                        // CRT glass switched on: then it pays for the glass.
                        let draw_tube = sk.shape.tube != crate::skin::Tube::Direct || th.crt;
                        div().absolute().inset_0().child(
                            canvas(
                                move |bounds, window, cx| {
                                    let sf = window.scale_factor();
                                    // Per-pane warp: this tube bends by THIS pane's
                                    // own resolved curvature (grade.warp → th.warp),
                                    // so a bent pane and a flat pane coexist and
                                    // hit-testing matches each tube's own shader k.
                                    //
                                    // EXCEPT while the WORKBENCH face is up, when
                                    // this tube is registered flat. The barrel warp
                                    // is a pixel post-pass and gpui hit-tests the
                                    // element tree flat, so a button drawn inside a
                                    // bent tube is clicked where it is NOT — the
                                    // same trap the Alt-copy affordance documents a
                                    // few hundred lines up, which is why that one
                                    // carries no gpui handler at all. A terminal can
                                    // live with it because its clicks resolve
                                    // through `viewport_cell`, which inverts the
                                    // warp; a tree of chips cannot. The precedent
                                    // for choosing interaction over curvature is
                                    // already here too: `warp::is_suppressed()`
                                    // flattens every pane while a modal is up.
                                    // The bench bends with the grid now. It
                                    // was registered flat because gpui hit-
                                    // tests the element tree flat and a tree
                                    // of chips could not survive the mismatch;
                                    // the bench does its own hit-testing
                                    // through the warp's inverse since — see
                                    // `bench_hit_at` — so the reason is gone.
                                    if draw_tube {
                                        let (k1, k2) = crate::theme::warp_coeffs(th.warp);
                                        // Per-pane crawl: this tube recedes by THIS
                                        // pane's own crawl perspective (grade.crawl →
                                        // th.crawl/angle/depth). Identity when off, so
                                        // a crawling pane and a plain pane coexist.
                                        let crawl = if th.crawl && on_terminal {
                                            let (a, d) = crate::theme::crawl_coeffs(
                                                th.crawl_angle,
                                                th.crawl_depth,
                                            );
                                            [1.0, a, d]
                                        } else {
                                            [0.0, 1.0, 1.0]
                                        };
                                        crate::warp::register_tube(
                                            [
                                                f32::from(bounds.origin.x) * sf,
                                                f32::from(bounds.origin.y) * sf,
                                                f32::from(bounds.size.width) * sf,
                                                f32::from(bounds.size.height) * sf,
                                            ],
                                            th.screen_glare,
                                            k1,
                                            k2,
                                            crawl,
                                            tube_bezel,
                                            if on_terminal { letter_glow } else { 0.0 },
                                            if on_terminal { inactive_blur * sf } else { 0.0 },
                                        );
                                    }
                                    let changed = {
                                        let mut slot = store.lock().unwrap();
                                        let changed = slot.is_none_or(|b| b != bounds);
                                        if changed {
                                            *slot = Some(bounds);
                                        }
                                        changed
                                    };
                                    if changed {
                                        let weak = weak.clone();
                                        cx.defer(move |cx| {
                                            let _ = weak.update(cx, |_, cx| cx.notify());
                                        });
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .size_full(),
                        )
                    })
                    // Either the terminal's grid, or the bench. Not both, and
                    // not one over the other: the workbench is opaque chrome,
                    // and drawing a live grid underneath it would keep every
                    // row shaped and measured every frame for pixels nobody can
                    // see. The terminal itself keeps running — an agent whose
                    // output stopped being watched is not an agent that stopped.
                    // A document the same way: it fills the screen in the
                    // grid's place, and the shell under it keeps running.
                    .map(|d| {
                        sk.terminal_stock(
                            d,
                            // The grid's grade, so the field lifts with the
                            // cells when the ACTIVE brightness gauge is up.
                            th.field_background.unwrap_or_else(|| {
                                graded(
                                    crate::mix(th.bg, th.surface, 0.18),
                                    &grid_th.grade,
                                    Channel::Bg,
                                )
                            }),
                        )
                    })
                    .children(pictures_under)
                    .child(if on_bench {
                        bench_el
                    } else if let Some(doc_el) = doc_el {
                        doc_el
                    } else {
                        let height = self.cell_h * lines.len() as f32 + 2.0 * grid_pad_y;
                        grid_paint::GridPaint::replace_if_changed(
                            &mut self.grid_paint,
                            grid_paint::Snapshot {
                                lines: std::rc::Rc::new(lines),
                                glyphs,
                                cell_h: self.cell_h,
                                cell_w: self.cell_w,
                                // The resolved theme's grade, so Clean's hold reaches it.
                                linger: th.grade.linger_for_focus(focused_now),
                                context: Some(grid_paint::HistoryContext {
                                    theme: {
                                        // Timings do not change the retained glyph paint.
                                        // Keep them out of geometry/style invalidation.
                                        let mut history = grid_th.clone();
                                        history.grade.afterglow_ms = None;
                                        history.grade.cursor_linger_ms = None;
                                        history.grade.off_cursor_linger_ms = None;
                                        history.grade.inactive_cursor_linger_ms = None;
                                        history.grade.inactive_off_cursor_linger_ms = None;
                                        history.grade.cursor_trail = None;
                                        history
                                    },
                                    offset: self.session.term.lock().display_offset(),
                                    alternate: alt_screen_active,
                                    cols: self.grid.cols,
                                    rows: self.grid.rows,
                                    inverted: self.paint_inverted,
                                }),
                                pad: (grid_pad_x, grid_pad_y),
                                crawl: th.crawl,
                                bleed: (th.letter_glow > 0.001).then_some(0.35 * th.letter_glow),
                                bands: std::rc::Rc::new(bands),
                                band_ink: (sk.ink.rule_strong, sk.ink.rule),
                                cursor: cursor_cell,
                                // A crawl centres its rows, so grid columns no
                                // longer place a cell; the desktop's ask for less
                                // motion holds it off too. Clean has already
                                // dropped it from `th`.
                                cursor_trail: th
                                    .grade
                                    .cursor_trail
                                    .filter(|t| t.lifetime().is_some())
                                    .filter(|_| !th.crawl && !grid_paint::reduced_motion()),
                                cursor_ink: graded(th.cursor, &th.grade, Channel::Bg),
                            },
                            cx,
                        );
                        let paint = gpui::AnyView::from(self.grid_paint.clone());
                        if self.grid_paint.read(cx).is_animating() {
                            // Repainting a cached parent forces its cached children
                            // to refresh too. Keep the animated wrapper uncached so
                            // the independent live-text cache survives fade frames.
                            paint.into_any_element()
                        } else {
                            paint
                                .cached(gpui::StyleRefinement::default().w_full().h(px(height)))
                                .into_any_element()
                        }
                    })
                    .children(pictures_over)
                    .children(copy_el)
                    .children(bench_hint_el)
                    // The sticky note, INSIDE the screen and therefore inside the
                    // registered warp tube. It has to be: the note is drawn
                    // pre-distorted so the barrel pass straightens it out, and
                    // any of that overdraw that lands outside the tube — over the
                    // header, say — is never straightened and shows as a smear of
                    // paper where no paper is. The screen's `overflow_hidden` is
                    // what guarantees that can't happen. Being under the glass is
                    // right too, now that the note shares the tube's curve: it
                    // takes the same scanlines and glare as everything else on it.
                    .children(note_el)
                    // The floating document, over the grid and the note and
                    // INSIDE the screen, for the note's reason: the screen is
                    // the warp tube, so the square bends with the glass like
                    // everything else on it, and `overflow_hidden` keeps its
                    // glow from smearing over the header, where the barrel pass
                    // never straightens anything.
                    .children(float_el)
                    .children(float_cursor)
                    // Over the square: a link in it can be what prompted it.
                    .children(said_el)
                    .children(ask_el)
                    .children(scroll_el)
                    // The glass meets its bezel in rounded, shadowed corners.
                    // Over everything ON the glass, since the lip's shadow falls
                    // on whatever is there; under the ignition, which is light.
                    .when(seat_flat_rim, |el| {
                        el.child(crt::rim(rim_strength, terminal_background(&th)))
                    })
                    // The tube fires. Last child of the SCREEN, so it paints
                    // over the grid but stays inside the registered warp tube —
                    // the curvature and scanlines in the effect are the shader
                    // and the glass acting on it, not something drawn here.
                    // Gated on the barrel warp: a flat pane is not pretending to
                    // be a CRT, and a flash on it would read as a glitch.
                    .when(ignites, |el| {
                        el.child(div().absolute().inset_0().with_animation(
                            "crt-ignition",
                            Animation::new(Duration::from_millis(crt::IGNITION_MS)),
                            move |el, t| match crt::ignition(frozen_ignition.unwrap_or(t)) {
                                Some(ign) => el.child(crt::ignition_flash(ign)),
                                None => el,
                            },
                        ))
                    }),
            )
            .when(
                sk.shape.tube != crate::skin::Tube::Direct && std::env::var("TD_NOGLASS").is_err(),
                |el| {
                    // The bench is not in the tube. It keeps the scanlines, the
                    // bloom and the bend, and loses the edge fade that put the
                    // composer — the bench's bottom-most element — in the darkest
                    // band of the pane. See [`crate::workbench::vignette_on`].
                    let mut glass_th = th.clone();
                    glass_th.vignette = crate::workbench::vignette_on(face_now, th.vignette);
                    el.child(crt::glass(&glass_th, &self.fx))
                },
            )
            // raised bezel frame sits above the glass, framing the whole pane
            .when(th.bezel > 0.001 && sk.glass(), |el| {
                el.child(crt::bezel(&th))
            })
            .children(sleep_el)
            .children(ctx_menu_el)
            .children(overflow_el)
            // the paint overlay is the topmost surface — painted last, above
            // every menu and tray, matching its Esc-first place in on_key
            .children(paint_el)
            // Draws nothing. Last so its hitbox lies above every child's:
            // see `pointer_leave_hook`.
            .child(self.pointer_leave_hook(cx.entity().downgrade()))
    }
}

#[cfg(test)]
mod tests {
    /// A grid run in the font the tests pretend is the grid's, with no chain.
    fn grid_run(len: usize) -> gpui::TextRun {
        gpui::TextRun {
            len,
            font: gpui::font("JetBrainsMono Nerd Font"),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }
    }

    #[test]
    fn terminal_background_query_reports_the_actual_matched_field() {
        let mut th = theme::parse(theme::CLEAN_THEME_TOML).unwrap();
        th.grade = theme::house_outer().grade;
        let field = gpui::rgb(0x142620).into();
        th.field_background = Some(field);
        assert_eq!(terminal_background(&th), field);
        assert_eq!(
            asked_colour(NamedColor::Background as usize, &th),
            Some(field)
        );
        th.field_background = Some(gpui::black());
        assert_eq!(
            asked_colour(NamedColor::Background as usize, &th),
            Some(gpui::black())
        );
        th.field_background = None;
        assert_eq!(
            terminal_background(&th),
            graded(th.bg, &th.grade, Channel::Bg)
        );
    }

    /// #953. Resolving a grid font that carries the fallback chain loads every
    /// face of every family in it, so the chain waits for a row that needs it.
    /// Unarmed, the grid gets no chain; a frame whose glyphs its font all carries
    /// leaves it unarmed; the first frame holding one it lacks arms it, and that
    /// frame's runs carry the chain so the row that needed it is drawn with it.
    #[test]
    fn the_grid_fallback_chain_waits_for_a_glyph_its_own_font_lacks() {
        use super::{script_fallbacks, FallbackLatch};
        let chain = script_fallbacks();
        assert!(
            chain.is_some(),
            "with no font registry every family counts as installed"
        );
        let latch = FallbackLatch::new();
        assert_eq!(latch.chain(), None, "nothing has needed the chain yet");

        // The primary carries ASCII, box drawing and the prompt's arrow, not 中.
        let covers = |_: (), ch: char| ch != '中';
        let prompt = "╭─ ~/Work ❯ ls";
        let mut quiet = vec![(prompt.to_string(), vec![grid_run(prompt.len())])];
        assert!(
            !latch.arm(&mut quiet, |_| (), covers),
            "every glyph is the font's own"
        );
        assert_eq!(latch.chain(), None, "so the grid still carries no chain");
        assert!(quiet[0].1.iter().all(|r| r.font.fallbacks.is_none()));

        let cjk = "echo 中文";
        let mut frame = vec![
            ("ok".to_string(), vec![grid_run(2)]),
            (cjk.to_string(), vec![grid_run(5), grid_run(cjk.len() - 5)]),
        ];
        assert!(
            latch.arm(&mut frame, |_| (), covers),
            "中 is not the font's"
        );
        assert!(
            frame
                .iter()
                .flat_map(|(_, runs)| runs)
                .all(|r| r.font.fallbacks == chain),
            "every run of the frame that armed it carries the chain"
        );
        assert_eq!(
            latch.chain(),
            chain,
            "and every grid font after it, as before #953"
        );
        assert!(!latch.arm(&mut quiet, |_| (), |_, _| false), "it arms once");
    }

    /// The coverage check never asks about ASCII, which gpui gives to the
    /// primary whatever the chain says, and a row whose runs do not tile its
    /// text is answered "needs it" — the old behaviour — rather than guessed.
    #[test]
    fn only_a_missing_non_ascii_glyph_needs_the_chain() {
        use super::rows_need_fallbacks;
        let nothing = |_: (), _: char| false;
        let plain = vec![("cargo build".to_string(), vec![grid_run(11)])];
        assert!(
            !rows_need_fallbacks(&plain, |_| (), nothing),
            "ASCII is never asked about"
        );
        let box_row = vec![("│ é │".to_string(), vec![grid_run("│ é │".len())])];
        assert!(!rows_need_fallbacks(&box_row, |_| (), |_, _| true));
        assert!(rows_need_fallbacks(&box_row, |_| (), nothing));
        let torn = vec![("│ é │".to_string(), vec![grid_run(1)])];
        assert!(
            rows_need_fallbacks(&torn, |_| (), |_, _| true),
            "a run that ends inside a character is not trusted"
        );
    }

    /// #953: two chrome glyphs the UI font has no shape for sent cosmic-text
    /// through every installed font. Each is drawn from the face that search
    /// ended on, named.
    #[test]
    fn chrome_glyphs_the_ui_font_lacks_come_from_a_named_face() {
        use super::chrome_glyph_family as family;
        let all = |_: &str| true;
        let none = |_: &str| false;
        let grid = "JetBrainsMono Nerd Font";
        assert_eq!(
            family('\u{f06a9}', grid, all).as_deref(),
            Some(grid),
            "the agent counter's robot is the grid's Nerd Font glyph"
        );
        assert_eq!(
            family('\u{e0b0}', grid, none).as_deref(),
            Some(grid),
            "a Nerd Font icon does not wait on CJK being installed"
        );
        assert_eq!(
            family('\u{ff0b}', grid, all).as_deref(),
            Some("Noto Sans Mono CJK JP"),
            "the logo placeholder's fullwidth plus is the CJK face's"
        );
        assert_eq!(
            family('\u{ff0b}', grid, none),
            None,
            "with no CJK face installed it is left to the search, as before"
        );
        for ch in ['+', '✕', '☐', '▶', '—', 'é', '🎨'] {
            assert_eq!(family(ch, grid, all), None, "{ch} is the UI font's to draw");
        }
    }

    /// The three places #953 changed only work while they stay wired: the
    /// glyphs that triggered the search name their face, the per-frame 'M'
    /// measurement resolves the bare face (resolving the chained font is what
    /// loads the chain), and both readers of the grid's rows arm the chain
    /// before shaping them.
    #[test]
    fn the_idle_font_cuts_stay_wired() {
        let cut = |src: &'static str| {
            src.split_once("\n#[cfg(test)]\nmod tests {")
                .map_or(src, |(c, _)| c)
        };
        // The text in the `n` bytes before `at`, from a character boundary.
        let before = |src: &'static str, at: usize, n: usize| {
            let mut from = at.saturating_sub(n);
            while !src.is_char_boundary(from) {
                from -= 1;
            }
            &src[from..at]
        };
        let pane = cut(include_str!("pane.rs"));
        let main = cut(include_str!("main.rs"));
        for (src, glyph, file) in [
            (pane, "\"\\u{ff0b}\"", "pane.rs"),
            (main, "\"\\u{f06a9}\"", "main.rs"),
        ] {
            let at = src
                .find(glyph)
                .unwrap_or_else(|| panic!("{glyph} is drawn in {file}"));
            assert!(
                before(src, at, 400).contains("chrome_glyph_font("),
                "{glyph} in {file} names its face with chrome_glyph_font"
            );
        }
        let measure = pane.find("'M',\n").expect("the cell-width measurement");
        assert!(
            before(pane, measure, 700).contains("let font = grid_face("),
            "the 'M' advance is measured on the bare face, not the chained font"
        );
        assert_eq!(
            pane.matches("arm_grid_fallbacks(&mut lines,").count(),
            2,
            "the live grid and the FOCUS mirror both arm the chain before shaping"
        );
    }

    #[test]
    fn a_flat_screen_gets_no_header_bloom_and_a_tube_keeps_it() {
        let ink = gpui::rgb(0xd070ff).into();
        let outer = |s: &[gpui::BoxShadow]| s.iter().filter(|b| !b.inset).count();
        let flat = super::header_shadows(ink, 0.85, false, 1.0);
        assert_eq!(
            outer(&flat),
            0,
            "nothing falls onto the glass of a flat screen"
        );
        assert_eq!(flat.len(), 1, "the header still reads as solid");
        let tube = super::header_shadows(ink, 0.85, true, 1.0);
        assert_eq!(outer(&tube), 1, "a tube keeps its phosphor bloom");
        assert_eq!(
            outer(&super::header_shadows(ink, 0.0, true, 1.0)),
            0,
            "and a theme with no glow has none to cast"
        );
    }

    /// On a tube the header's bloom is phosphor like any other border halo, so
    /// the pane's gauge turns it down to nothing — and the bevel that makes the
    /// header read as solid stays, because it is not light.
    #[test]
    fn a_tubes_header_bloom_follows_the_pane_phosphor_gauge() {
        let ink = gpui::rgb(0xd070ff).into();
        let outer = |s: &[gpui::BoxShadow]| s.iter().filter(|b| !b.inset).count();
        let dark = super::header_shadows(ink, 0.85, true, 0.0);
        assert_eq!(outer(&dark), 0, "turned all the way down, no bloom");
        assert_eq!(dark.len(), 1, "the bevel stays");
        let hot = super::header_shadows(ink, 0.85, true, crate::theme::PHOSPHOR_MAX);
        let house = super::header_shadows(ink, 0.85, true, 1.0);
        let bloom = |s: &[gpui::BoxShadow]| s.iter().find(|b| !b.inset).cloned().expect("a bloom");
        assert!(
            bloom(&hot).color.a > bloom(&house).color.a
                && bloom(&hot).blur_radius > bloom(&house).blur_radius,
            "turned up, the bloom is hotter and wider than the house"
        );
    }

    #[test]
    fn should_open_a_new_turn_only_on_the_idle_to_working_edge() {
        use super::TerminalView;
        // The default, common case: no live turn, and the poll before this
        // one was not working — a genuine idle→working edge. Open it.
        assert!(TerminalView::should_open_a_new_turn(true, false));
        // A turn was already in flight (self.live is Some): never open a
        // second one regardless of the edge.
        assert!(!TerminalView::should_open_a_new_turn(false, false));
        assert!(!TerminalView::should_open_a_new_turn(false, true));
        // THE BUG THIS GUARDS: self.live reads None (a response surface
        // retired it early) but the pane was ALREADY working last poll too —
        // this is the tail of the SAME turn, not a new one starting. Must
        // stay false, or a phantom live-turn opens with nothing left to
        // retire it.
        assert!(!TerminalView::should_open_a_new_turn(true, true));
    }

    /// [`read_nav`], from the parts these tests have to hand.
    ///
    /// Inside the test module on purpose: a file-scope `#[cfg(test)]` item above
    /// `mod tests` truncates every source scan in here that cuts at the first
    /// `#[cfg(test)]`, and `the_pane_root_takes_a_file_drop` goes red without
    /// anything being wrong with the drop listener.
    fn read_nav_key(key: &str, m: &gpui::Modifiers) -> Option<ReadNav> {
        read_nav(&crate::keylayer::Key {
            key,
            alt: m.alt,
            control: m.control,
            shift: m.shift,
            platform: m.platform,
            function: m.function,
            types_char: false,
        })
    }

    /// This file's shipped code with every comment line removed.
    ///
    /// A source-grep gate its own explanation can satisfy is not a gate: one in
    /// this repository passed on the comment describing the line it was meant to
    /// find, while the line itself was gone. Scans below run against code only.
    fn shipped_code() -> String {
        let here = include_str!("pane.rs");
        let (code, _tests) = here.split_once("\n#[cfg(test)]").expect("a test module");
        code.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The bench's source, comments stripped, the same way [`shipped_code`]
    /// treats this file. A pane's wheel handling lives in three files.
    fn bench_code() -> String {
        let there = include_str!("pane/bench.rs");
        let (code, _tests) = there
            .split_once("\n#[cfg(test)]")
            .unwrap_or((there, "no test module yet"));
        code.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The document half's source — the floating square and the Document
    /// face, in `pane/doc.rs` — comments stripped the same way.
    fn doc_code() -> String {
        let there = include_str!("pane/doc.rs");
        let (code, _tests) = there.split_once("\n#[cfg(test)]").expect("a test module");
        code.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The body that is DRAWN is the only body that is BUILT.
    ///
    /// [`crate::benchdraw::sel`] registers a run into the selection sink when
    /// the element is CONSTRUCTED, and [`crate::benchdraw::resolve`] later asks
    /// every registered run for its bounds — which `gpui::TextLayout` panics on
    /// when the run was never laid out, and a run belonging to an element
    /// nothing painted never is.
    ///
    /// So building the card and then discarding it in favour of the review
    /// registered a whole body of runs that nothing would draw, and the next
    /// frame aborted the window. It did, on the first build where the review
    /// was reachable at all: *"click review answers... TD just crashes lol"*.
    ///
    /// `benchdraw`'s header states this invariant from the READING side —
    /// resolve only from a paint-phase closure at the bottom of the tree, so
    /// everything above is measured. This is the WRITING side of the same
    /// invariant, and it is kept by SHAPE rather than by care: the two bodies
    /// are arms of one match, so neither is built unless it is the one chosen.
    /// An override applied afterwards cannot have that property, which is why
    /// the assertion is about the shape and not about the outcome.
    #[test]
    fn only_the_body_that_is_drawn_is_built() {
        let code = bench_code();
        // THE SHAPE, not a fixed spelling of it. This read
        // `contains("let body = match self.review_body(")`, which held the
        // invariant for exactly as long as the body had two arms: adding the
        // turn-in-flight card made the match a tuple, the guard failed on a
        // change that never broke the rule it guards, and removing the review
        // made the tuple a plain match again. Three spellings, one rule — so
        // what is asked is that a `match` is what chooses, and that no arm
        // hands back a body built outside it.
        assert!(
            code.contains("let body = match "),
            "the body's own match is gone; something else is choosing between the \
             cards, and whatever it discards has already registered its runs"
        );
        assert!(
            !code.contains("None => body,"),
            "a body built and then discarded registers selection runs that nothing \
             will paint, and resolve panics asking them for bounds"
        );
    }

    /// SUBMIT ANSWERS is offered on a round NOBODY HAS FINISHED.
    ///
    /// The whole point of the button is the partial round — two of three
    /// answered and a person who wants to send it that way. A gate that
    /// consulted how much was filled in would hide it in exactly the case it
    /// exists for, which is the same mistake the REVIEW ANSWERS button it
    /// replaced made in the other direction: that one hid itself once the card
    /// was answered, so it vanished at the moment there was most to look at.
    ///
    /// Two halves, checked separately. A single scan would pass on a button
    /// whose visible gate is clean and whose predicate counts answers.
    #[test]
    fn submit_answers_is_not_gated_on_how_much_of_the_round_is_answered() {
        let code = bench_code();
        // THE SUBMIT IS THE NAVIGATOR'S LAST TAB NOW, so the gate is wherever
        // `Hit::SubmitAnswers` is handed to the strip. BOTH places a question
        // is drawn pass it — the card opened from the rail and the block
        // pinned below the body — and both have to decide the same way, which
        // is why this counts them rather than finding one.
        let mut gates = 0;
        for (at, _) in code.match_indices("crate::workbench::Hit::SubmitAnswers)") {
            let head = &code[..at];
            let line_at = head.rfind('\n').map_or(0, |i| i + 1);
            // `then_some(...)` over a bool from the channel is the gate; the
            // dispatcher arm hundreds of lines above is not, and is skipped by
            // this rather than by a line number.
            if !code[line_at..at].contains("then_some") {
                continue;
            }
            gates += 1;
            let before = &code[line_at.saturating_sub(240)..at];
            for counting in ["complete", "answered()", "reviewable"] {
                assert!(
                    !before.contains(counting),
                    "a submit gate consults `{counting}`, so it hides itself on the \
                     partial round it was built for:\n{before}"
                );
            }
        }
        assert_eq!(
            gates, 2,
            "the opened card and the pinned block must BOTH offer the round's \
             submit — a question drawn in one place and sendable only from the \
             other is the defect this pair keeps reproducing; found {gates}"
        );
        // And the predicate behind the gate, which is where a count would
        // actually hide.
        // CUT AT THE TEST MODULE, not at the first `#[cfg(test)]`. There are
        // three in this file and the module is the last of them; splitting on
        // the bare attribute truncates the source at line 67 and every scan
        // after it then "passes" by finding nothing.
        let ch = include_str!("channel.rs");
        let (ch, _) = ch
            .split_once("\n#[cfg(test)]\nmod tests")
            .unwrap_or((ch, ""));
        let sub = ch
            .find("pub fn submittable(")
            .expect("`submittable` is gone");
        let body: String = ch[sub..]
            .lines()
            .take_while(|l| !l.starts_with("    }"))
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !body.contains("complete()"),
            "`submittable` asks whether the round is finished; a round nobody has \
             finished is the one the button is for:\n{body}"
        );
    }

    /// The body of [`TerminalView::ack_needs_input`], code only.
    ///
    /// Brace-matched from the signature's opening brace, so the slice is that
    /// function and nothing after it — a scan that ran to the first `}` would
    /// end above most of what it is meant to read.
    fn ack_needs_input_body() -> String {
        let code = shipped_code();
        let at = code
            .find("pub fn ack_needs_input(")
            .expect("the needs-input clearing edge is gone");
        let open = at + code[at..].find('{').expect("a body");
        let mut depth = 0usize;
        for (i, c) in code[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return code[open..open + i + 1].to_string();
                    }
                }
                _ => {}
            }
        }
        panic!("unbalanced braces in ack_needs_input");
    }

    /// Typing answers the SCREEN's prompt. It never answers a round the hook
    /// carried.
    ///
    /// The 120ms scan sets the needs-you flag from `screen || channel`, and
    /// this edge cleared it from the screen half alone — so every keystroke
    /// put the tab badge out and the next scan put it back, once per key, for
    /// as long as a question stayed open. Parker, watching his own pane on
    /// 2026-09-21: *"it should PERSIST WITHOUT BLINKING ON KEYSTROKE.. until
    /// the question SET is actually submitted"*.
    ///
    /// The BEHAVIOUR is specified where it can be executed — see
    /// `channel::tests::the_badge_predicate_holds_from_the_question_to_its_ending`,
    /// which pins `has_open_question` across a round's whole life. What cannot
    /// be executed here is the WIRING: this function takes a `Context<Self>`
    /// and the crate has no gpui test app, so the line that consults the
    /// channel is guarded by reading it.
    ///
    /// TWO assertions, because one is not enough: a gate that asks only
    /// whether the call appears passes on a guard moved BELOW the clear, which
    /// is the same bug with the same words in it.
    #[test]
    fn a_keystroke_does_not_clear_a_question_the_channel_still_holds() {
        let body = ack_needs_input_body();
        let guard = body
            .find("has_open_question()")
            .expect("ack_needs_input must ask the channel before it clears the flag");
        let clear = body
            .find("self.needs_input = false")
            .expect("ack_needs_input must still be the edge that clears the flag");
        assert!(
            guard < clear,
            "the channel is consulted AFTER the flag is dropped, so it is dropped anyway:\n{body}"
        );
    }

    /// Every chip the bench can press lights under the pointer.
    ///
    /// The rule is not "call `live_zone`" for its own sake. A chip wired with a
    /// bare [`crate::benchdraw::zone`] is perfectly clickable and gives no sign
    /// of it, and a bench full of those is the state this whole thing was in:
    /// every control worked, none of them acknowledged the pointer, and the
    /// only feedback was the cursor turning into a hand. Parker, on the review
    /// gallery's CLOSE: *"doesn't seem to respond when I hover"*.
    ///
    /// Scanned rather than executed: the decision reads `wb_hover` off a live
    /// `TerminalView` and this crate has no gpui test app.
    ///
    /// The slice for each chip runs to the NEXT chip, so one chip's zone cannot
    /// satisfy the chip above it. `live_zone(` ends in `zone(`, so a bare zone
    /// is counted by subtraction rather than by a `contains` that its own
    /// replacement would satisfy.
    #[test]
    fn every_chip_the_bench_can_press_lights_under_the_pointer() {
        let code = bench_code();
        let starts: Vec<usize> = code.match_indices(".chip(").map(|(i, _)| i).collect();
        // A FLOOR, so the scan cannot pass by finding nothing. It was six
        // while the review gallery contributed three chips of its own — two
        // arrows and a close — plus the button that opened it. Those went with
        // the gallery, and the round's own submit went to the navigator, which
        // draws a tab rather than a chip. What is left here is the options,
        // the picker's own submit, and a card verb.
        assert!(
            starts.len() >= 3,
            "expected the bench to still draw chips; found {}",
            starts.len()
        );
        let mut pressable = 0;
        for (n, &at) in starts.iter().enumerate() {
            // A chip's zone is its own CHILD, so it is the first one after it
            // and it is close by — the widest real gap on this bench is
            // fifteen lines. Running the slice to the next `.chip(` instead
            // spanned fifteen hundred lines on the first draft and happily
            // blamed one chip for a row's zone a thousand lines below it.
            let stop = starts
                .get(n + 1)
                .copied()
                .unwrap_or(code.len())
                .min(nth_newline(&code, at, 25));
            let slice = &code[at..stop];
            let Some(z) = slice.find("zone(") else {
                continue; // a label, not a button — it must NOT light
            };
            pressable += 1;
            assert!(
                slice[..z].ends_with("live_"),
                "a pressable chip is wired with a bare zone, so it cannot light:\n{}",
                slice.lines().take(10).collect::<Vec<_>>().join("\n")
            );
        }
        assert!(
            pressable >= 3,
            "expected several pressable chips on the bench; found {pressable}"
        );
    }

    /// The byte offset `n` newlines after `from`, or the end of `s`.
    fn nth_newline(s: &str, from: usize, n: usize) -> usize {
        s[from..]
            .match_indices('\n')
            .nth(n)
            .map_or(s.len(), |(i, _)| from + i)
    }

    /// The `departed` branch of [`TerminalView::set_mode`], code only.
    ///
    /// Brace-matched from `if departed {` rather than cut at the first closing
    /// brace. The branch holds nested blocks, and a slice that stopped at the
    /// first `}` would end above most of what it is meant to be reading — a
    /// gate that passes because it never looked.
    fn departed_branch() -> String {
        let code = shipped_code();
        let at = code
            .find("if departed {")
            .expect("the departure edge is gone");
        let mut depth = 0usize;
        for (i, c) in code[at..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return code[at..at + i + 1].to_string();
                    }
                }
                _ => {}
            }
        }
        panic!("the departure branch never closes");
    }

    /// Every piece of per-pane state that names the conversation is let go when
    /// the conversation goes.
    ///
    /// The bench's own half is safe without a test: `clear_surfaces`
    /// destructures exhaustively, so a field added there and not handled will
    /// not compile. These live on the PANE, outside that struct, where the
    /// compiler has nothing to say — and the only thing standing between a new
    /// one and the next agent inheriting it is this list.
    ///
    /// That is not hypothetical. `wb_paused_ms` arrived with the strip's pause
    /// control and was cleared in the three places a TURN ends, then missed in
    /// the one place an AGENT ends. A fresh agent launched into a pane that had
    /// been paused was born reading as `Paused`, with the strip offering RESUME
    /// TURN on a turn it had never run; pressing it would have sent
    /// `RESUME_SAY` as that conversation's first message. Two comments on this
    /// same screen warn about exactly this and it happened anyway, which is the
    /// argument for a gate rather than a third comment.
    ///
    /// **Adding a field here is the whole point.** If you add per-pane state
    /// that belongs to one conversation, clear it in the departure branch and
    /// name it below.
    #[test]
    fn the_departure_lets_go_of_every_field_that_names_the_conversation() {
        let departed = departed_branch();
        // The assignment form, not the bare name: `wb_dial` is a prefix of
        // `wb_dial_sent`, so a substring test would report a field cleared on
        // the strength of a different field's line.
        let cleared = |f: &str| {
            departed.contains(&format!("self.{f} = ")) || departed.contains(&format!("self.{f}."))
        };
        for field in [
            "wb_model",
            "wb_running_model",
            "wb_effort",
            "wb_dial",
            "wb_dial_sent",
            "wb_asked",
            "wb_channel",
            "wb_asked_by_hook",
            "wb_woken",
            "wb_recall",
            "wb_live_q",
            "wb_queued",
            "wb_paused_ms",
            // The reading window. A stamp left here keeps the strip saying
            // "Reading your answer" after the agent has gone, and the next
            // agent in this pane is born on that rung, which hides a question.
            "wb_delivered_ms",
            // The four the transcript store brought, added when this branch
            // met main. They were already cleared correctly by the author who
            // added them — the point is that the LIST did not know, and a list
            // that only grows when somebody remembers is the thing this gate
            // exists to replace. It went stale on the day it was written, from
            // a branch merging in parallel, which is the argument rather than
            // an embarrassment.
            "wb_conv",
            "wb_transcript",
            "wb_conv_bond",
            "wb_writer",
            "wb_unfiled",
            // The HUD token-accounting trio, added alongside a fix for the
            // exact failure this gate exists to catch: `tok_was_working`
            // stuck `true` past a departure silently disabled the very
            // fallback that fix relied on for the NEXT agent, and
            // `turn_peak_tokens` survived to be banked onto a session that
            // never spent it. Named here so a future edit that drops one of
            // these three lines fails loud instead of shipping the same bug
            // a third time.
            "tok_was_working",
            "tokens_banked",
            "turn_peak_tokens",
        ] {
            assert!(
                cleared(field),
                "{field} names the conversation that left, and the next agent \
                 in this pane inherits it unless the departure lets it go"
            );
        }
        assert!(
            departed.contains("clear_surfaces"),
            "the departed conversation's surfaces stay on the bench"
        );
    }

    /// EVERY wheel handler on a pane offers the turn to the size chord first.
    ///
    /// This is the shape of the bug that shipped, not a restatement of the
    /// feature. ctrl+wheel was wired at the pane root, which was correct and
    /// was not enough: the bench paints a CAPTURE-phase hook that runs ahead
    /// of every bubble listener and consumes the turn, so the workbench became
    /// the one surface in the window whose own size dial could not be turned
    /// from it. It looked like it worked, too — sizing the terminal and
    /// flipping back showed a resized bench, because an unset bench dial
    /// follows the grid's.
    ///
    /// So the invariant is about the SET of handlers, not about any one of
    /// them: adding a third place that reads a wheel and forgetting the chord
    /// is the same defect again, and nothing else would notice. The handlers
    /// are enumerated here on purpose — a new one fails this test by existing,
    /// which is the moment to decide what the chord means there.
    #[test]
    fn every_wheel_handler_on_a_pane_answers_the_size_chord() {
        // (file, source) for the three files a pane's wheel handling lives in.
        // The document half first, which is where `doc_wheel` sat in pane.rs.
        let files = [
            ("pane/doc.rs", doc_code()),
            ("pane.rs", shipped_code()),
            ("pane/bench.rs", bench_code()),
        ];

        let mut found: Vec<(String, String)> = Vec::new();
        for (name, code) in &files {
            let lines: Vec<&str> = code.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                // A named handler: a `fn` whose parameter list — which may
                // wrap over several lines — takes a wheel event.
                if let Some(rest) = line.trim_start().strip_prefix("fn ").or_else(|| {
                    line.trim_start()
                        .strip_prefix("pub fn ")
                        .or_else(|| line.trim_start().strip_prefix("pub(super) fn "))
                        .or_else(|| line.trim_start().strip_prefix("pub(crate) fn "))
                }) {
                    let sig: String = lines[i..(i + 6).min(lines.len())].join("\n");
                    let sig = &sig[..sig.find(" {\n").map_or(sig.len(), |e| e + 2)];
                    if sig.contains("&ScrollWheelEvent") {
                        let fname = rest.split('(').next().unwrap_or(rest).to_string();
                        found.push((name.to_string(), fname));
                    }
                }
                // An anonymous handler: a closure taking a wheel event.
                if line.contains("|ev: &ScrollWheelEvent") {
                    found.push((name.to_string(), format!("<closure L{}>", i + 1)));
                }
            }
        }

        let names: Vec<&str> = found.iter().map(|(_, f)| f.as_str()).collect();
        assert!(
            names.contains(&"size_by_wheel"),
            "the chord itself is gone; every assertion below is vacuous"
        );
        assert!(
            names.contains(&"scroll_by_wheel") && names.contains(&"bench_wheel"),
            "the two handlers that actually consume a turn are {names:?}"
        );

        // Five named handlers and one closure. A sixth is not forbidden — it
        // is unreviewed, and the chord is what it has to be reviewed against.
        // `doc_wheel` is the floating square's: ctrl+wheel over it zooms the
        // document, which the chord decides, and it asks the chord itself
        // rather than trusting that its caller always asked first.
        let named: Vec<&str> = names
            .iter()
            .copied()
            .filter(|n| !n.starts_with("<closure"))
            .collect();
        assert_eq!(
            named,
            vec![
                "doc_wheel",
                "on_wheel",
                "size_by_wheel",
                "scroll_by_wheel",
                "bench_wheel"
            ],
            "the set of wheel handlers on a pane changed. Whatever was added \
             has to decide what ctrl+wheel means where it sits — the bench's \
             capture hook did not, and the workbench silently lost its size \
             dial. Wire it through `size_by_wheel` and add it here."
        );

        // Each of them ASKS THE CHORD BY NAME. "Or forwards to something that
        // does" was the first draft of this rule and it let the shipped bug
        // straight back through: `bench_wheel` hands one narrow arm
        // (`Wheel::Mirror`) to `scroll_by_wheel`, so a scan for "mentions
        // another wheel handler" passed on a branch that almost never runs
        // while the chord itself was gone. The only forwarder allowed is a
        // handler that does nothing else, and it is checked as such below.
        let body_of = |code: &str, fname: &str, file: &str| -> String {
            let at = code
                .find(&format!("fn {fname}("))
                .unwrap_or_else(|| panic!("{fname} in {file}"));
            let end = code[at..]
                .find("\n    }\n")
                .unwrap_or_else(|| panic!("end of {fname}"));
            // Past the signature, so a handler cannot satisfy a scan for its
            // own name with its own declaration — which is exactly how the
            // first draft of this test missed `scroll_by_wheel` losing the
            // chord.
            let sig_end = code[at..at + end].find(" {\n").map_or(0, |e| e + 3);
            code[at + sig_end..at + end].to_string()
        };

        for (file, code) in &files {
            for (_, fname) in found.iter().filter(|(f, _)| f == file) {
                if fname == "size_by_wheel" || fname.starts_with("<closure") {
                    continue;
                }
                let body = body_of(code, fname, file);
                // The one exemption: a pure forwarder, which owns no policy
                // because it does nothing but hand the turn on. Asserted to
                // BE one rather than assumed — a forwarder that grows a branch
                // stops being exempt in the same edit.
                if body.trim().lines().count() == 1 {
                    assert!(
                        body.contains("scroll_by_wheel(") || body.contains("bench_wheel("),
                        "{file}::{fname} is a one-line wheel handler that hands \
                         the turn nowhere"
                    );
                    continue;
                }
                assert!(
                    body.contains("size_by_wheel("),
                    "{file}::{fname} reads a wheel event and never offers it to \
                     the size chord, so ctrl+wheel does the wrong thing — or \
                     nothing — wherever this handler is the one that runs. That \
                     is not hypothetical: the bench's capture hook shipped \
                     without it and the workbench lost its own size dial"
                );
            }
        }
    }

    /// The bench answers the chord BEFORE it can decide it has nothing to do.
    ///
    /// `bench_wheel` bails when the un-bent pointer resolves to no bench
    /// element, and it consumes the turn in the capture phase either way. A
    /// chord asked after that bail is a chord the bench drops on every part of
    /// itself that is not a card or a composer — which is most of it.
    ///
    /// Mutation-tested: moving the chord below the `bench_flat` bail, and
    /// removing it, each fail this test.
    #[test]
    fn the_bench_takes_the_size_chord_before_it_bails() {
        let code = bench_code();
        let at = code.find("fn bench_wheel(").expect("fn bench_wheel");
        let end = code[at..].find("\n    }\n").expect("end of bench_wheel");
        let body = &code[at..at + end];

        let chord = body
            .find("self.size_by_wheel(ev, cx)")
            .expect("bench_wheel must offer the turn to the size chord");
        let bail = body
            .find("self.bench_flat(ev.position)")
            .expect("bench_wheel still resolves what the pointer is over");
        assert!(
            chord < bail,
            "the chord is asked after the bail, so ctrl+wheel over the bare \
             bench does nothing at all"
        );
        // BETWEEN the chord and the bail, not merely somewhere after it.
        // `bench_wheel` already ends in a halt for the scrolling arms, so
        // "contains a halt below the chord" was satisfied by a stop the chord
        // branch returns before ever reaching — the gate passed while the
        // pane root and then the cabinet resized off the same notch.
        assert!(
            body[chord..bail].contains("cx.stop_propagation();"),
            "the chord branch returns without halting, so the turn it answered \
             carries on to the pane root and then the cabinet"
        );
    }

    /// The four size dials are four dials, and a pane owns three of them.
    ///
    /// ctrl+wheel means "size what is under the pointer", and inside one pane
    /// that is three different answers: the header is chrome and takes the same
    /// `Scale` the outer cabinet uses, the terminal grid takes `TextSize`, and
    /// the workbench takes `BenchSize`. Collapsing any two of them would make
    /// the gesture size something the person was not pointing at, which is the
    /// single way this feature can be wrong and still look like it works.
    #[test]
    fn each_region_of_a_pane_turns_its_own_dial() {
        use crate::theme::GradeKey;
        use gpui::{point, px, size, Bounds};

        // The content rect is what the canvas below the header measured, so
        // "outside it" is the header band and the pane's own frame.
        let content = Bounds {
            origin: point(px(100.), px(140.)),
            size: size(px(400.), px(300.)),
        };
        let in_content = point(px(300.), px(280.));
        let in_header = point(px(300.), px(120.));

        assert_eq!(
            size_dial_at(in_content, Some(content), false),
            Some(GradeKey::TextSize),
            "over the grid, the chord sizes the terminal's text"
        );
        assert_eq!(
            size_dial_at(in_content, Some(content), true),
            Some(GradeKey::BenchSize),
            "the SAME point on the workbench face sizes the bench instead — the \
             face decides, because the two are different things to read"
        );
        assert_eq!(
            size_dial_at(in_header, Some(content), false),
            Some(GradeKey::Scale),
            "over the pane's own header, the chord sizes that header"
        );
        assert_eq!(
            size_dial_at(in_header, Some(content), true),
            Some(GradeKey::Scale),
            "the header is chrome on both faces, so the face must not change \
             this answer"
        );

        // The boundary belongs to the content: the rect is half-open, and the
        // first row of pixels the canvas measured is content, not header.
        assert_eq!(
            size_dial_at(content.origin, Some(content), false),
            Some(GradeKey::TextSize)
        );
        assert_eq!(
            size_dial_at(point(px(500.), px(440.)), Some(content), false),
            Some(GradeKey::Scale),
            "the far corner is one pixel PAST the rect and so is not in it"
        );

        // A pane that has never been painted has no rect, and that is not the
        // same as the pointer being on its header. Answering anything here
        // would size whatever the guess landed on.
        assert_eq!(size_dial_at(in_content, None, false), None);
        assert_eq!(size_dial_at(in_header, None, true), None);

        // Three dials, three channels. A rename that pointed two of these at
        // one channel would leave every assertion above passing.
        let dials = [GradeKey::Scale, GradeKey::TextSize, GradeKey::BenchSize];
        for (i, a) in dials.iter().enumerate() {
            for b in &dials[i + 1..] {
                assert_ne!(
                    crate::theme::GradeChannel::from(*a),
                    crate::theme::GradeChannel::from(*b),
                    "{a:?} and {b:?} pin the same channel, so sizing one region \
                     would size the other"
                );
            }
        }
    }

    /// One ctrl+wheel flick is answered once, by the pane under the cursor.
    ///
    /// The pane and the Workspace bind the same chord — the pane sizes one of
    /// its own three regions, the Workspace sizes the cabinet — and gpui hands
    /// a wheel event to the deepest bubble listener first. Everything rests on
    /// the pane HALTING the turn it answered: without the stop, standing over
    /// a pane and scrolling would grow that pane AND the whole menu bar, on
    /// every notch, and the two would drift apart with no way to put them back.
    ///
    /// Halting is the CALLER's job, and both callers do it, because
    /// `size_by_wheel` answers a question and the two handlers that ask it are
    /// in different dispatch phases. What it returns is "this turn was the
    /// chord", not "something was resized" — a pane with no measured rect yet
    /// resolves no dial and must still swallow the turn, or the gesture
    /// silently resizes the menu bar on exactly the panes it cannot size.
    ///
    /// Behaviour a running window is needed to see, so it is guarded at the
    /// source. Mutation-tested: making the chord answer `false` when no dial
    /// resolves, dropping either caller's halt, and leaving a halt behind as a
    /// commented-out line each fail this test.
    #[test]
    fn ctrl_wheel_over_a_pane_sizes_that_pane_and_goes_no_further() {
        let code = shipped_code();
        let at = code
            .find("pub fn size_by_wheel")
            .expect("pub fn size_by_wheel");
        let end = code[at..].find("\n    }\n").expect("end of fn");
        let chord = &code[at..at + end];

        assert!(
            chord.contains("if !ev.modifiers.control {"),
            "the chord is ctrl+wheel and nothing else — a plain turn has to \
             fall through to the scroll it has always been"
        );
        assert!(
            chord.contains("self.size_dial_under(ev.position)"),
            "it must resolve WHICH of the pane's dials the pointer is on; one \
             dial for the whole pane is the bug this replaced"
        );
        assert!(
            chord.contains("self.nudge_size(") && chord.contains("theme::wheel_notches("),
            "…and turn it, through the shared notch conversion, so a flick \
             steps the same amount here as it does on the cabinet"
        );

        // The `true` that says "taken" sits OUTSIDE the lookup. Inside it, an
        // unmeasured pane answers `false` and the turn walks to the cabinet.
        let lookup = chord.find("if let Some(key)").expect("the dial lookup");
        let taken = chord
            .rfind("true")
            .expect("the chord must report it took the turn");
        let lookup_end = chord[lookup..]
            .find("\n        }")
            .expect("end of the lookup block")
            + lookup;
        assert!(
            taken > lookup_end,
            "the chord reports `taken` only when a dial resolved, so a pane \
             with no measured rect yet leaks the flick to the cabinet"
        );

        // Both callers halt on it. They are in different dispatch phases and
        // neither can rely on the other having run.
        for (file, code, caller) in [
            ("pane.rs", shipped_code(), "pub fn scroll_by_wheel"),
            ("pane/bench.rs", bench_code(), "fn bench_wheel("),
        ] {
            let at = code
                .find(caller)
                .unwrap_or_else(|| panic!("{caller} in {file}"));
            let end = code[at..].find("\n    }\n").expect("end of fn");
            let body = &code[at..at + end];
            let ask = body
                .find("self.size_by_wheel(ev, cx)")
                .unwrap_or_else(|| panic!("{file}::{caller} must ask the chord"));
            assert!(
                body[ask..].contains("cx.stop_propagation();"),
                "{file}::{caller} answers the chord and does not halt — the \
                 handler after it sizes something else off the same notch"
            );
        }
    }

    /// Sizing past the end of a dial is not a decision, so it must not pin.
    ///
    /// `nudge_size` compares the nudged value against the one it started from
    /// and returns early when they match. Drop that and a pane parked at the
    /// maximum quietly stops following outer the first time somebody keeps
    /// scrolling — invisible until the cabinet's own size moves and that one
    /// pane does not (and it writes the layout to disk on every notch besides).
    ///
    /// It pins the ONE dial it was handed, never the whole grade: the three
    /// regions of a pane are sized independently, and a person who grew the
    /// bench has said nothing about the grid.
    ///
    /// Mutation-tested: deleting the bail, widening the pin to every channel,
    /// and dropping the persist each fail this test.
    #[test]
    fn sizing_a_pane_past_its_stop_leaves_it_following_outer() {
        let code = shipped_code();
        let at = code.find("pub fn nudge_size").expect("pub fn nudge_size");
        let end = code[at..].find("\n    }\n").expect("end of fn");
        let body = &code[at..at + end];

        let guard = body.find("if (next - from).abs() < f32::EPSILON").expect(
            "nudge_size must compare the nudged value against the current one \
             and bail when the channel is already at its stop",
        );
        let pin = body
            .find("pin_grade")
            .expect("nudge_size must pin the channel it turned");
        assert!(
            guard < pin,
            "the no-change bail has to come BEFORE the pin, or a notch at the \
             stop still detaches the pane from outer"
        );
        assert!(
            body.contains("GradePins::only(key.into())"),
            "only the dial that was actually turned becomes the pane's own — \
             every other one must keep tracking outer, which is what makes \
             sizing one region of one pane a local act and not a detachment"
        );
        assert!(
            body.contains("cx.emit(PaintApplied)"),
            "the new size has to be persisted like any other appearance change, \
             or it is gone on the next restart"
        );
    }

    /// The bench does not grow back into this file.
    ///
    /// Its methods live in `pane/bench.rs` because the retro named their
    /// burial here as the first thing it would undo. This scans the SOURCE of
    /// pane.rs, and of pane/doc.rs beside it, for a bench method being defined
    /// — not a list of names, since a list guards only the names on it — and
    /// fails on the first one.
    #[test]
    fn no_bench_method_is_defined_in_pane_rs() {
        let mut strays: Vec<&str> = Vec::new();
        for here in [include_str!("pane.rs"), include_str!("pane/doc.rs")] {
            let (code, _tests) = here.split_once("\n#[cfg(test)]").expect("a test module");
            strays.extend(code.lines().filter(|l| {
                let t = l.trim_start();
                (t.starts_with("fn bench_")
                    || t.starts_with("pub fn bench_")
                    || t.starts_with("pub(super) fn bench_")
                    || t.starts_with("pub(crate) fn bench_"))
                    && !t.contains("fn bench_key(")
            }));
        }
        assert!(
            strays.is_empty(),
            "bench methods defined in pane.rs or pane/doc.rs instead of pane/bench.rs: {strays:?}"
        );
    }

    /// Nothing on the bench reaches the pseudoterminal except through the gate.
    ///
    /// The gate is two rules — the pane is on screen, and there is an agent in
    /// it to read what is sent — and the second one arrived after a person's
    /// message was typed into a pane whose terminal was a plain shell. Bash
    /// read the line and ran it, `claude <the whole message>` being a valid
    /// command line, so the report became a brand new session with itself as
    /// the argument while the bench went on drawing the conversation it thought
    /// it was talking to (#509).
    ///
    /// Scanned rather than listed: the write sites were five and the rule was
    /// on one of them. A list guards only the names on it, and the next write
    /// site will be added by somebody who has not read this.
    #[test]
    fn every_bench_write_goes_through_the_gate() {
        let bench = include_str!("pane/bench.rs");
        let (code, _tests) = bench
            .split_once("\n#[cfg(test)]")
            .unwrap_or((bench, "no test module yet"));
        // Which function each write sits in, by the nearest `fn` above it.
        let mut owner = "<file>";
        let mut strays: Vec<(&str, &str)> = Vec::new();
        for line in code.lines() {
            let t = line.trim_start();
            if let Some(rest) = t.split_once("fn ").map(|(_, r)| r) {
                if t.starts_with("fn ") || t.starts_with("pub fn ") || t.starts_with("pub(") {
                    owner = rest.split('(').next().unwrap_or(rest);
                }
            }
            let writes = t.contains("self.send(") || t.contains("notifier.notify(");
            // `write_through` is the stamping half of `bench_deliver`, split
            // out so the dial's own answer can reach the pseudoterminal
            // without the queue. It is a write site and it is allowed to be
            // one; what keeps it honest is the caller scan below.
            let allowed = matches!(owner, "bench_keystroke" | "write_through");
            if writes && !allowed {
                strays.push((owner, t));
            }
            if t.contains("self.write_through(")
                && !matches!(owner, "bench_deliver" | "dial_answer")
            {
                strays.push((owner, t));
            }
        }
        assert!(
            strays.is_empty(),
            "bench writes to the pseudoterminal outside the gate — route these through \
             bench_keystroke (a keystroke) or bench_deliver (a line): {strays:?}"
        );
        // And the gate itself still asks all THREE questions. The third
        // arrived with the dials: a press leaves the harness showing a modal
        // picker, and a keystroke sent into a picker chooses something.
        let at = code.find("fn bench_channel_open").expect("the two rules");
        let end = code[at..].find("\n    }\n").expect("end of fn") + at;
        let two = &code[at..end];
        assert!(
            two.contains("wb_on_screen") && two.contains("is_agent()"),
            "the bench gate stopped asking one of its two questions: {two}"
        );
        let at = code.find("fn bench_may_write").expect("the gate");
        let end = code[at..].find("\n    }\n").expect("end of fn") + at;
        let gate = &code[at..end];
        assert!(
            gate.contains("bench_channel_open()") && gate.contains("wb_dial_sent"),
            "the bench gate stopped asking one of its three questions: {gate}"
        );
        // The one write that goes around the hold answers the picker and
        // nothing else — and it still asks the other two, because a picker on
        // a pane nobody is looking at is not ours to press.
        let at = code.find("fn dial_answer").expect("the dial's own answer");
        let end = code[at..].find("\n    }\n").expect("end of fn") + at;
        let answer = &code[at..end];
        assert!(
            answer.contains("bench_channel_open()"),
            "the dial's answer writes to a pane that may not be on screen: {answer}"
        );
    }

    /// The bench says what it took, and never decides propagation itself.
    ///
    /// Two halves of one rule, and the bug was in both. `bench_key` used to end
    /// every path in `cx.stop_propagation()`, so a key it had no use for died
    /// there: `ctrl+c` could not interrupt the agent whose turn was on the
    /// screen, `ctrl+shift+b` opened no left bar, and the inline rename box —
    /// drawn on that same face — took no letters, because nothing below the call
    /// in `on_key` ran at all. Twenty-one of twenty-seven chords were dead on the
    /// workbench face and each one was this.
    ///
    /// So the bench reports and `on_key` decides. Scanned rather than trusted,
    /// because the failure is silent in both directions: a `stop_propagation`
    /// added back here kills chords with nothing failing, and a not-ours arm that
    /// stops returning `false` swallows keys with nothing failing.
    ///
    /// Mutation-tested: re-adding a `cx.stop_propagation()` to `bench_key` fails
    /// this, and so does changing the `Reading::Pass` arm to a no-op.
    #[test]
    fn the_bench_says_what_it_took_and_never_stops_the_event() {
        let bench = include_str!("pane/bench.rs");
        let (code, _tests) = bench
            .split_once("\n#[cfg(test)]")
            .unwrap_or((bench, "no test module yet"));
        let at = code.find("fn bench_key(").expect("bench_key");
        let end = code[at..].find("\n    }\n").expect("end of bench_key") + at;
        // COMMENTS STRIPPED FIRST, like every scan in this file: this function's
        // doc comment explains the very call it must not contain, and a scan that
        // cannot tell code from a description of code fails at whatever is best
        // documented.
        let body: String = code[at..end]
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            !body.contains("stop_propagation"),
            "bench_key stops the event itself. Propagation is `on_key`'s one \
             decision, taken from what this returns — a stop in here is a key \
             nothing below the bench can ever see, which is how the rename box, \
             alt+s and ctrl+c all went dead on the workbench face"
        );
        assert!(
            body.contains("Reading::Pass => return false"),
            "the reading table's not-ours arm no longer hands the key back. It has \
             to `return false`, or a key the bench has no use for is swallowed \
             instead of reaching the agent underneath it"
        );
    }

    /// A note never reaches the agent, checked by WHAT it calls and by WHEN.
    ///
    /// Both halves are needed and neither implies the other.
    ///
    /// The first is the obvious one: no function that handles a note may call
    /// anything that writes to the pseudoterminal. Scanned rather than listed,
    /// because the write sites are several and the next one will be added by
    /// somebody who has not read this — the same reasoning as
    /// [`every_bench_write_goes_through_the_gate`], and stricter, since
    /// `bench_keystroke` and `bench_deliver` are *allowed* writers there and
    /// forbidden here.
    ///
    /// The second is the one that would actually have bitten. `bench_key` has a
    /// branch that puts every keystroke it receives down the pseudoterminal
    /// BEFORE applying it locally, because the reply composer is mirroring an
    /// editor in the agent's process. A note routed after that branch would be
    /// clean by inspection — calling nothing forbidden — and would still have
    /// its every character typed into somebody's prompt on the way past. So the
    /// order is asserted, not just the contents.
    ///
    /// Mutation-tested: deleting the note's routing, and moving it below the
    /// composer branch, each fail this; so does calling `bench_keystroke` from
    /// `bench_note_post`.
    #[test]
    fn writing_a_note_sends_nothing_to_the_agent() {
        let bench = include_str!("pane/bench.rs");
        let (code, _tests) = bench
            .split_once("\n#[cfg(test)]")
            .unwrap_or((bench, "no test module yet"));
        // Comments stripped first. This file explains at length that a note
        // must not call `bench_keystroke`, and a scan that its own explanation
        // can satisfy — or trip — is not a gate.
        let stripped: String = code
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");

        let mut owner = "<file>";
        let mut strays: Vec<String> = Vec::new();
        for line in stripped.lines() {
            let t = line.trim_start();
            if let Some(rest) = t.split_once("fn ").map(|(_, r)| r) {
                if t.starts_with("fn ") || t.starts_with("pub fn ") || t.starts_with("pub(") {
                    owner = rest.split('(').next().unwrap_or(rest);
                }
            }
            if !owner.starts_with("bench_note") {
                continue;
            }
            for writer in [
                "bench_keystroke(",
                "bench_deliver(",
                "bench_typed(",
                "bench_type(",
                "self.send(",
                "journal(",
            ] {
                if t.contains(writer) {
                    strays.push(format!("{owner}: {t}"));
                }
            }
        }
        assert!(
            strays.is_empty(),
            "a note reached the agent. The comments board is defined by the fact \
             that it does not, so this is the feature failing and not a lint: {strays:?}"
        );

        let routed = stripped
            .find("self.wb_note.is_some()")
            .expect("the note's key routing in bench_key");
        let composer = stripped
            .find("if talking {")
            .expect("the composer's send-first branch");
        assert!(
            routed < composer,
            "the note buffer is consulted AFTER the branch that sends every \
             keystroke down the pseudoterminal, so every character of a note is \
             typed into the agent on its way to the note."
        );
    }

    /// WHICH SHELF YOU ARE READING NEVER DECIDES WHERE A CHARACTER GOES.
    ///
    /// For one build it did. Standing on the comments board opened a note under
    /// the first character typed, so the keystroke that everywhere else on the
    /// bench starts a sentence to the agent instead landed in a private note.
    /// Parker found it within a minute of the board shipping: *"if COMMENTS is
    /// selected and I type ... the keystroke gets caught in the COMMENT instead
    /// of the prompt --- this is WRONG! --- comment MUST require alt+m"*.
    ///
    /// The rule is not "do not check for the comments shelf". It is that the
    /// TALK arm — the one that fires on an ordinary printable character — takes
    /// no interest in which shelf is showing. A shelf is a thing you are
    /// LOOKING at; letting it choose the destination of your typing turns
    /// reading into a mode, and a mode nobody entered on purpose.
    ///
    /// Scanned structurally rather than by naming `Shelf::Comments`, because
    /// the next version of this mistake will be a different shelf, or a count,
    /// or whether the board happens to be empty. Any shelf-dependent branch in
    /// that arm is the bug, whatever it is keyed on.
    ///
    /// Mutation-tested: re-inserting the branch that opened a note on the
    /// comments shelf fails this.
    #[test]
    fn what_shelf_you_are_on_never_catches_a_keystroke() {
        let bench = include_str!("pane/bench.rs");
        let (code, _tests) = bench
            .split_once("\n#[cfg(test)]")
            .unwrap_or((bench, "no test module yet"));
        // Comments stripped, or the paragraph explaining this rule — which
        // names the shelf it used to check — would trip the scan guarding it.
        let stripped: String = code
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        let at = stripped
            .find("Reading::Talk =>")
            .expect("the arm that fires on an ordinary character");
        let arm = &stripped[at..];
        let end = arm
            .find("Reading::Pass")
            .expect("the end of the reading table");
        let arm = &arm[..end];
        for shelf_ish in ["shelf()", "Shelf::", "set_shelf", "bench_note_open"] {
            assert!(
                !arm.contains(shelf_ish),
                "typing consults `{shelf_ish}`. Which shelf is on screen must not \
                 decide where a character goes — that is how the comments board \
                 came to swallow keystrokes meant for the agent. A note is opened \
                 on purpose: alt+m, or the `+ write a note` row."
            );
        }
    }

    /// The shelf strip wraps, because four tabs do not fit on one line.
    ///
    /// The rail is a SHARE of the pane — `RAIL_SHARE`, clamped into
    /// `RAIL_MIN_W..=RAIL_W` — so the strip gets between about 118 and 194
    /// points of room. Four tabs measure about 161, read off the running build
    /// at the 208-point cap: comfortable at a wide rail, over the edge well
    /// before the rail reaches its floor. The strip sits inside a frame that is
    /// `overflow_hidden`, so the overflow never shows up as a squeeze or a
    /// scrollbar — the last tab simply stops being drawn, and a tab nobody can
    /// see is a shelf nobody can reach.
    ///
    /// The three-tab strip was FINE, at every width. A plan for this feature
    /// said otherwise on an estimated glyph width that measured a third too
    /// fat; the estimate was wrong and the finding died on the check written
    /// beside it.
    ///
    /// Structural rather than a width calculation, because the layout is gpui's
    /// and a unit test cannot measure a glyph. What it can do is hold the
    /// container to the property that makes the arithmetic stop mattering.
    ///
    /// Found by the SHELF STRIP itself rather than by a variable name: the
    /// nearest `div()` above the one call that builds the tabs IS the container,
    /// whatever it ends up being called. Comments are stripped first — a scan
    /// that can be satisfied by the prose explaining the line it guards is not a
    /// gate.
    ///
    /// Mutation-tested: deleting `.flex_wrap()` fails this; so does moving it
    /// onto the frame outside the strip, which is the plausible wrong fix.
    #[test]
    fn the_shelf_strip_wraps_so_every_shelf_stays_reachable() {
        let bench = include_str!("pane/bench.rs");
        let (code, _tests) = bench
            .split_once("\n#[cfg(test)]")
            .unwrap_or((bench, "no test module yet"));
        let stripped: String = code
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        let at = stripped
            .find("Shelf::ALL.into_iter().map(|shelf|")
            .expect("the shelf strip");
        let open = stripped[..at]
            .rfind("div()")
            .expect("the strip's container");
        assert!(
            stripped[open..at].contains(".flex_wrap()"),
            "the shelf strip no longer wraps, and there are {} shelves to fit in \
             as little as {} points of rail — against about 161 points of tabs, \
             measured on the running build. The strip is inside an overflow_hidden \
             frame, so this does not look like a layout bug: the last tab just \
             stops being drawn, and the shelf behind it becomes unreachable.",
            crate::surface::Shelf::ALL.len(),
            crate::workbench::RAIL_MIN_W,
        );
    }

    /// Nothing in the bench half moves the pane's face.
    ///
    /// Four separate ways off the workbench were built and then taken back
    /// out, one at a time, each found by Parker in use: escape's last rung
    /// flipped the face (deleted, [`crate::workbench::Peel`]); escape over a
    /// question an agent was waiting on retired it (floored); sending from the
    /// composer flipped the face (stopped in `bench_send`); and answering a
    /// surface flipped the face, which is this one — *"if I am in workbench I
    /// should stay locked in unless I specifically step out"*.
    ///
    /// They were four bugs and not one because the exit was decided at each
    /// call site. That is the same shape escape had before `peel` became a
    /// single table, and the repair is the same: one rule, in one place, and
    /// the place is this FILE. `pane/bench.rs` is everything the bench does
    /// with a click, a key or a wheel, and none of it may move the face. The
    /// two gestures that legitimately do are alt+k and the TERM chip, both in
    /// `pane.rs`; a script says so through `ctl`'s `bench off`.
    ///
    /// Scanned rather than listed, because the fifth auto-exit will be added
    /// to a function nobody has written yet. Comments are stripped first: the
    /// paragraph in `bench_act` explaining why the flip was removed names both
    /// `set_face` and `Face::Terminal`, and a scan that cannot tell code from
    /// a description of code is satisfied by its own gravestone.
    ///
    /// The rule this enforces is `0001 — The machine does not decide that an
    /// interaction is over`, in `docs/decisions/`, which carries the other
    /// eight instances of the same shape in this repository.
    #[test]
    fn nothing_in_the_bench_half_flips_the_pane_off_the_bench() {
        let bench = include_str!("pane/bench.rs");
        let (code, _tests) = bench
            .split_once("\n#[cfg(test)]")
            .unwrap_or((bench, "no test module yet"));
        let code: String = code
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        // Which function each call sits in, by the nearest `fn` above it.
        let mut owner = "<file>".to_string();
        let mut strays: Vec<(String, String)> = Vec::new();
        for line in code.lines() {
            let t = line.trim_start();
            if let Some(rest) = t.split_once("fn ").map(|(_, r)| r) {
                if t.starts_with("fn ") || t.starts_with("pub fn ") || t.starts_with("pub(") {
                    owner = rest.split('(').next().unwrap_or(rest).to_string();
                }
            }
            if t.contains("set_face(") || t.contains("toggle_face(") {
                strays.push((owner.clone(), t.to_string()));
            }
        }
        assert!(
            strays.is_empty(),
            "the bench half moves the pane's face. Answering, sending and dismissing each \
             tried this and each was taken back out: a person on the workbench stays on it \
             until they press alt+k or the TERM chip. If this really is a new deliberate \
             gesture it belongs in pane.rs beside those two, and this test changes in the \
             same commit with the reasoning: {strays:?}"
        );
    }

    fn screen(rows: &[&str]) -> Vec<GridRow> {
        rows.iter()
            .map(|s| GridRow {
                line: DocLine::new(s.to_string(), Vec::new()),
                wrapped: false,
            })
            .collect()
    }

    /// The reader reads a conversation only where it can fold the agent's
    /// records: Claude Code's transcripts and Codex's rollouts. Anything else
    /// the sweep might one day bind would fold to an empty conversation, so it
    /// keeps its screen until its records fold too.
    #[test]
    fn a_conversation_is_read_only_where_its_records_fold() {
        assert!(PaneMode::Claude.reads_transcript());
        assert!(PaneMode::Codex.reads_transcript());
        assert!(!PaneMode::Other("aider".into()).reads_transcript());
        assert!(!PaneMode::Shell.reads_transcript());
        assert!(!PaneMode::Unknown.reads_transcript());
    }

    const RULE: &str = "────────────────────────────────────────────────";

    fn draft_of(rows: &[&str], cursor: usize) -> Option<String> {
        let rows: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        agent_draft(&rows, cursor, 100)
    }

    /// Ctrl+C clears an agent's prompt, and in a TD pane it saves what it
    /// clears: the typed words, from the caret block the cursor sits in, in
    /// Codex's unboxed composer and Claude Code's ruled box alike — a blank line
    /// typed into the draft included, the footer under it not.
    #[test]
    fn ctrl_c_saves_the_prompt_the_cursor_is_in() {
        let codex = [
            "› an earlier turn, echoed",
            "",
            "• the reply to it",
            "",
            "› fix the login bug",
            "  and the logout one",
            "",
            "  ? for shortcuts                    100% context left",
        ];
        assert_eq!(
            draft_of(&codex, 5).as_deref(),
            Some("fix the login bug\nand the logout one"),
            "the composer, not the echoed turn above it"
        );

        let claude = [
            "❯ an earlier turn",
            "",
            RULE,
            "❯\u{a0}first line",
            "  second",
            "",
            "  fourth",
            RULE,
            "  ? for shortcuts",
        ];
        assert_eq!(
            draft_of(&claude, 4).as_deref(),
            Some("first line\nsecond\n\nfourth"),
            "inside the rules, blank line kept"
        );

        let rounded = [
            "╭──────────────────────────────────────╮",
            "│ > what now                           │",
            "╰──────────────────────────────────────╯",
        ];
        assert_eq!(draft_of(&rounded, 1).as_deref(), Some("what now"));
    }

    /// The other half of the promise: ctrl+c leaves the clipboard alone when
    /// there is nothing typed. An empty prompt arrives with its dim placeholder
    /// already blanked, so it is a bare caret; a menu's `❯ 1.` is not a prompt;
    /// and a cursor below an echoed turn, with the agent's words between, does
    /// not reach back up and take that turn.
    #[test]
    fn ctrl_c_saves_nothing_from_an_empty_prompt_or_a_menu() {
        let empty_codex = ["› an earlier turn", "", "›", "", "  ? for shortcuts"];
        assert_eq!(
            draft_of(&empty_codex, 2),
            None,
            "Codex, placeholder blanked"
        );

        let empty_claude = [
            "❯ an earlier turn",
            "",
            RULE,
            "❯\u{a0}",
            RULE,
            "  ? for shortcuts",
        ];
        assert_eq!(
            draft_of(&empty_claude, 3),
            None,
            "Claude Code, placeholder blanked"
        );

        let menu = [
            "Do you want to make this edit?",
            "❯ 1. Yes",
            "  2. No",
            "Esc to cancel",
        ];
        assert_eq!(draft_of(&menu, 1), None, "a menu's cursor");

        let below = [
            "❯ fix the login bug",
            "  and the logout one",
            "I'll start with the session cookie.",
            "Do you want to proceed?",
            "  1. Yes",
        ];
        assert_eq!(
            draft_of(&below, 4),
            None,
            "an echoed turn is not reached back to"
        );
        assert_eq!(
            draft_of(&["$ cargo test", "ok"], 1),
            None,
            "no caret at all"
        );
    }

    /// The reader's foot finds Claude Code's input box by its two long rules,
    /// and carries the status line above it while the agent works — and only
    /// that: at rest, the rows above the box are the end of a reply the
    /// transcript already shows. A rule inside a reply is too short to be taken
    /// for a border, and a screen with no box has no foot at all.
    #[test]
    fn the_readers_foot_is_the_agents_input_box_and_its_status() {
        let busy = screen(&[
            "  and the reader borrows the view.",
            "",
            "✻ Writing… (4m 12s · esc to interrupt)",
            "",
            RULE,
            "> █",
            RULE,
            "  ? for shortcuts",
            "",
            "",
        ]);
        assert_eq!(
            input_box(&busy),
            Some(2..8),
            "status, box and hint; no trailing blanks"
        );

        let resting = screen(&["  the last line of a reply", "", RULE, "> ", RULE, ""]);
        assert_eq!(
            input_box(&resting),
            Some(2..5),
            "the reply is not the foot's"
        );

        let rounded = screen(&[
            "╭──────────────────────────────────────╮",
            "│ > what now                            │",
            "╰──────────────────────────────────────╯",
        ]);
        assert_eq!(
            input_box(&rounded),
            Some(0..3),
            "a rounded box is a box too"
        );

        let codex = screen(&["A final remark", "", "› Ask Codex to do anything", ""]);
        assert_eq!(
            input_box(&codex),
            Some(2..3),
            "Codex's live unboxed composer"
        );
        let mut resized_codex = codex.clone();
        for _ in 0..40 {
            resized_codex.extend(screen(&[""]));
        }
        assert_eq!(
            input_box(&resized_codex),
            Some(2..3),
            "resize padding is not composer content"
        );
        let mut old_prompt = screen(&["› submitted human turn"]);
        for _ in 0..=INPUT_ROWS_MAX {
            old_prompt.extend(screen(&["output"]));
        }
        assert_eq!(
            input_box(&old_prompt),
            None,
            "an old human turn is not the composer"
        );

        let reply_rule = screen(&["Heading", "───", "text", "$ ls"]);
        assert_eq!(input_box(&reply_rule), None, "a short rule is not a border");
        assert_eq!(input_box(&screen(&["$ cargo test", "ok"])), None);
    }

    /// FOCUS mirrors the grid, never the bench, when it reads the terminal.
    ///
    /// An undeclared case until `alt+r` could reach a bench pane at all
    /// (#524), and the kind that gets decided by accident: `mirror_snapshot`
    /// reads `styled_lines` because that is what it has always read, not
    /// because anyone weighed it against the alternative. Weighed then — the
    /// bench hides the scrollback and is already sized to be read, so the grid
    /// is the thing worth enlarging — and pinned here, so flipping it becomes
    /// a decision somebody makes rather than a line somebody changes.
    ///
    /// This was "the grid on both faces" until the Document face arrived and
    /// the reader learned to read a document it shows. Which source a face
    /// reads is now `docopen::read_from`'s table, tested over every face; this
    /// keeps the half about the bench.
    #[test]
    fn the_focus_reader_never_mirrors_the_bench() {
        let src = include_str!("pane.rs");
        let at = src
            .find("pub fn mirror_snapshot(")
            .expect("mirror_snapshot");
        let end = src[at..].find("\n    }\n").expect("end of fn") + at;
        let body: String = src[at..end]
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            body.contains("styled_lines("),
            "FOCUS stopped mirroring the terminal grid"
        );
        assert!(
            !body.contains("bench_el(") && !body.contains("benchdraw::"),
            "FOCUS is now mirroring the BENCH. That may be right, but it is a design \
             change and not a refactor: the bench is already drawn at the size its owner \
             chose, while the scrollback it hides is the thing a person opens FOCUS to \
             read. Change this test in the same commit, with the reasoning."
        );
    }

    /// `on_key` decides nothing it could decide in the table.
    ///
    /// Two source scans used to live here, one asserting `paint_mode` was read
    /// before `bench_key` and one asserting the bench declined a window chord
    /// before its first `stop_propagation`. Both guarded an ORDER OF BRANCHES,
    /// which is the thing that has now stopped existing: every one of those
    /// branches is a rung in [`crate::keylayer`], where the order is a value and
    /// is table-tested over every combination of state without reading a line of
    /// source.
    ///
    /// What is left to guard is the shape that makes that true. `on_key` looks at
    /// the keystroke in exactly one place — to build a
    /// [`crate::keylayer::Key`] — and everything after is a `match` on the
    /// answer. One `if ks.key.as_str() == …` added back here is a decision the
    /// table cannot see, cannot test, and cannot order, and that is how twenty
    /// branches grew the first time.
    ///
    /// Mutation-tested: re-inserting the old F1 branch at the top of `on_key`
    /// fails this, and so does deleting the `route` call.
    #[test]
    fn on_key_decides_nothing_it_can_decide_in_the_table() {
        let src = include_str!("pane.rs");
        let (code, _tests) = src
            .split_once("\n#[cfg(test)]")
            .unwrap_or((src, "no test module yet"));
        let at = code
            .find("fn on_key(&mut self, ev: &KeyDownEvent")
            .expect("TerminalView::on_key");
        let end = code[at..].find("\n    }\n").expect("end of on_key") + at;
        // COMMENTS STRIPPED FIRST, as in every source scan here: this function is
        // documented in prose that names the very keys it must not test for.
        let body: String = code[at..end]
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");

        assert_eq!(
            body.matches("keylayer::route(").count(),
            1,
            "on_key must route exactly once — every key, through the one table"
        );
        for peek in ["ks.key", "key.as_str()", "modifiers.", "key_char"] {
            assert!(
                !body.contains(peek),
                "on_key looks at `{peek}` itself. Whatever it is deciding belongs in \
                 keylayer::route, where the order is a value and every combination is \
                 tested — see the module header for the five times a branch order here \
                 went wrong with nothing failing."
            );
        }
        // …and it consumes in one place, from what the handlers returned.
        assert_eq!(
            body.matches("stop_propagation").count(),
            1,
            "on_key must stop propagation exactly once, on Handled::Consumed — a key \
             this pane DECLINES has to bubble, or every workspace chord dies at once \
             with nothing failing"
        );
        let stop = body.find("stop_propagation").expect("the one stop");
        let before = &body[..stop];
        assert!(
            before.ends_with("if handled == Handled::Consumed {\n            cx.")
                || before.contains("if handled == Handled::Consumed"),
            "the one stop_propagation must be the one guarded by Handled::Consumed"
        );
    }

    use super::*;

    /// A single styled run of `len` bytes (style irrelevant to wrap geometry).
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

    /// `fc-match` answers with an alias list; the family is its head.
    ///
    /// The parsing is its own function because the desktop's font is now TD's
    /// default, and a default that came back as `JetBrainsMono Nerd
    /// Font,JetBrainsMono NF` — one string, comma and all — would resolve to
    /// nothing and drop the whole app to a fallback face without a word.
    #[test]
    fn the_desktop_font_is_the_head_of_the_alias_list() {
        assert_eq!(
            first_family("JetBrainsMono Nerd Font,JetBrainsMono NF\n").as_deref(),
            Some("JetBrainsMono Nerd Font")
        );
        assert_eq!(
            first_family("Liberation Mono\n").as_deref(),
            Some("Liberation Mono")
        );
        // trailing spaces and a bare newline are not a family
        assert_eq!(first_family("  Iosevka  ,x\n").as_deref(), Some("Iosevka"));
        assert_eq!(first_family(""), None);
        assert_eq!(first_family("\n"), None);
        assert_eq!(first_family(",Nothing\n"), None);
    }

    /// The font a person installed IS the font they asked for, whatever the
    /// packagers called the file.
    ///
    /// This is not a hypothetical tidy-up. On 2026-09-10 this box had
    /// `JetBrainsMono Nerd Font` installed, TD asked for `JetBrains Mono`, the
    /// exact-name test missed it, and the entire UI silently ran on Liberation
    /// Mono — which lacks the disclosure triangles the left bar draws with, so
    /// they rendered as nothing. A font mismatch is not a cosmetic problem; it
    /// deletes glyphs.
    #[test]
    fn a_nerd_font_build_of_the_requested_family_is_that_family() {
        assert!(same_family_variant(
            "JetBrains Mono",
            "JetBrainsMono Nerd Font"
        ));
        assert!(same_family_variant("JetBrains Mono", "JetBrainsMono NF"));
        assert!(same_family_variant(
            "JetBrains Mono",
            "JetBrainsMono Nerd Font Mono"
        ));
        // the same name, spelled the same way
        assert!(same_family_variant("JetBrains Mono", "JetBrains Mono"));
        assert!(same_family_variant("Fira Code", "FiraCode Nerd Font"));

        // And the line it must not cross: a DIFFERENT family that merely starts
        // with the same words. Matching by prefix alone would hand a request
        // for Noto Sans a Devanagari font and call it a success.
        assert!(!same_family_variant("Noto Sans", "Noto Sans Devanagari"));
        assert!(!same_family_variant(
            "Noto Sans Mono",
            "Noto Sans Mono CJK SC"
        ));
        assert!(!same_family_variant("JetBrains Mono", "DejaVu Sans Mono"));
        assert!(!same_family_variant("Mono", "Monospace"));
    }

    #[test]
    fn the_font_diagnostic_is_silent_about_a_family_that_resolves() {
        // #163: the diagnostic used to hardcode the ship default, so configuring
        // an installed family still produced "JetBrains Mono not installed" on
        // every launch. It must speak only about the family it was ASKED about.
        //
        // AVAILABLE_FONTS is a process-wide OnceLock, so this reads back whatever
        // is actually registered rather than assuming this test set it — that
        // keeps the assertions true whatever order the suite runs in.
        let _ = AVAILABLE_FONTS.set(MONO_FALLBACKS.iter().map(|s| s.to_string()).collect());
        let installed = AVAILABLE_FONTS.get().expect("registry seeded");
        let present = installed.first().expect("at least one family").clone();

        assert_eq!(
            font_diagnostic(&present),
            None,
            "a family that resolves must not warn (got a warning for {present})"
        );

        // A family that is absent must name ITSELF, never the ship default.
        let msg = font_diagnostic("Nonexistent Family XYZ")
            .expect("an absent family that falls back must warn");
        assert!(
            msg.contains("Nonexistent Family XYZ"),
            "the warning must name the family actually wanted, got: {msg}"
        );
        assert!(
            msg.contains("Install Nonexistent Family XYZ"),
            "the ADVICE must name the wanted family, not the ship default: {msg}"
        );
    }

    /// Issue #205: when the wanted family is missing and no fallback resolves
    /// either, the diagnostic says so instead of going silent. Mutation:
    /// returning None for `got == want` regardless fails the first assertion.
    #[test]
    fn the_font_diagnostic_speaks_when_no_fallback_resolves_either() {
        let msg = font_diagnostic_from("Ghost Mono", "Ghost Mono", false, 3)
            .expect("nothing resolved, so it must warn");
        assert!(
            msg.contains("Ghost Mono") && msg.contains("no fallback"),
            "{msg}"
        );
        assert_eq!(
            font_diagnostic_from("Real Mono", "Real Mono", true, 3),
            None
        );
        assert!(
            font_diagnostic_from("Ghost Mono", "DejaVu Sans Mono", false, 3)
                .is_some_and(|m| m.contains("falling back to 'DejaVu Sans Mono'"))
        );
    }

    #[test]
    fn highlight_tints_only_the_selected_span() {
        // one 5-byte run "hello"; select glyphs [1,3) → three runs, middle tinted
        let bg = Hsla {
            h: 0.5,
            s: 0.5,
            l: 0.5,
            a: 0.3,
        };
        let out = highlight_runs("hello", &[run(5)], 1, 3, bg);
        assert_eq!(out.iter().map(|r| r.len).collect::<Vec<_>>(), vec![1, 2, 2]);
        assert_eq!(
            out.iter()
                .map(|r| r.background_color.is_some())
                .collect::<Vec<_>>(),
            vec![false, true, false]
        );
        // an empty selection is a no-op (returns the runs unchanged)
        let out = highlight_runs("hello", &[run(5)], 2, 2, bg);
        assert_eq!(out.len(), 1);
        assert!(out[0].background_color.is_none());
    }

    #[test]
    fn fuzzy_match_scores_ranks_and_locates() {
        // a contiguous substring outscores the same chars scattered
        let (sub, _) = fuzzy_match("the cargo build finished", "cargo").unwrap();
        let (scattered, _) = fuzzy_match("c-a-r-g-o spread out", "cargo").unwrap();
        assert!(
            sub > scattered,
            "contiguous run beats a scattered subsequence"
        );
        // case-insensitive; positions point at the matched chars (for highlight)
        let (_, pos) = fuzzy_match("Run CARGO now", "cargo").unwrap();
        assert_eq!(pos, vec![4, 5, 6, 7, 8]);
        // a word-start hit outscores a mid-word one
        let (start, _) = fuzzy_match("build run", "run").unwrap();
        let (mid, _) = fuzzy_match("overrunner", "run").unwrap();
        assert!(start > mid, "word-start match ranks above mid-word");
        // a capital on either side, accented or not, is the same letter
        assert!(fuzzy_match("logo.png", "LOGO").is_some());
        assert!(fuzzy_match("L'Équipe", "équipe").is_some());
        assert_eq!(exact_match("un ÉTÉ long", "été").unwrap().1, vec![3, 4, 5]);
        assert!(exact_match("short", "much longer than it").is_none());
        assert!(exact_match("anything", "").is_none());
        // non-subsequence and empty needle never match
        assert!(fuzzy_match("hello world", "xyz").is_none());
        assert!(fuzzy_match("anything", "").is_none());
    }

    #[test]
    fn brightness_lights_the_screen_without_whitening_text() {
        use crate::theme::{Grade, GradeKey};
        // a bright, saturated phosphor-green text cell and a near-black screen.
        let text = Hsla {
            h: 0.33,
            s: 0.9,
            l: 0.78,
            a: 1.0,
        };
        let bg = Hsla {
            h: 0.33,
            s: 0.6,
            l: 0.06,
            a: 1.0,
        };

        // Brightness turned UP from neutral.
        let mut g = Grade::neutral();
        g.set(GradeKey::Brightness, 0.85);

        let t = graded(text, &g, Channel::Text);
        let b = graded(bg, &g, Channel::Bg);
        // text must NOT be pushed brighter (toward white) by brightness…
        assert!(
            t.l <= text.l + 1e-6,
            "brightness-up must not raise text lightness (got {} from {})",
            t.l,
            text.l
        );
        assert!(
            t.s > 0.5,
            "text keeps its colour, not bleached to grey/white"
        );
        // …while the screen field DOES brighten (it has the dark headroom).
        assert!(
            b.l > bg.l,
            "brightness-up lights the screen: {} > {}",
            b.l,
            bg.l
        );

        // Brightness turned DOWN still dims BOTH (the existing dimming behaviour).
        let mut d = Grade::neutral();
        d.set(GradeKey::Brightness, 0.2);
        assert!(
            graded(text, &d, Channel::Text).l < text.l,
            "dim still dims text"
        );
        assert!(
            graded(bg, &d, Channel::Bg).l < bg.l,
            "dim still dims the screen"
        );
    }

    #[test]
    fn warp_matches_the_shader_and_is_identity_when_flat() {
        // a flat pane (k = 0) maps screen→content 1:1 everywhere
        assert_eq!(warp_screen_to_content(0.3, 0.7, 0.0, 0.0), (0.3, 0.7));

        // the centre is a fixed point under any curvature
        let (cx, cy) = warp_screen_to_content(0.5, 0.5, 0.14, 0.06);
        assert!((cx - 0.5).abs() < 1e-6 && (cy - 0.5).abs() < 1e-6);

        // a known off-centre point, recomputed straight from the shader's own
        // `l2 = 0.5 + c*(1 + k1*r2 + k2*r2*r2)` (crt_pass.wgsl fs_crt)
        let (k1, k2) = (0.14, 0.06);
        let (sx, sy) = (0.85, 0.65);
        let (cu, cv) = (sx - 0.5, sy - 0.5);
        let r2 = cu * cu + cv * cv;
        let f = 1.0 + k1 * r2 + k2 * r2 * r2;
        let (gx, gy) = warp_screen_to_content(sx, sy, k1, k2);
        assert!((gx - (0.5 + cu * f)).abs() < 1e-6);
        assert!((gy - (0.5 + cv * f)).abs() < 1e-6);

        // curvature pushes the sampled content outward (so a click near the edge
        // resolves to a cell further from centre — matching what's drawn there)
        let (ex, _) = warp_screen_to_content(0.8, 0.5, 0.14, 0.06);
        assert!(ex > 0.8);
    }

    /// A click on a link to a local file that is not there says so (Parker,
    /// 2026-11-18: "oh, so there just isn't a file.. gross"). A file that is
    /// there, one reached with a #section, a web link and another machine's
    /// file are not "missing". Mutation: dropping the exists checks reports a
    /// file that is there as missing.
    #[test]
    fn a_link_to_a_file_that_is_not_there_is_named_as_missing() {
        let dir = std::env::temp_dir().join(format!("td-missing-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let here = dir.join("06-themes.html");
        std::fs::write(&here, "x").unwrap();
        let gone = dir.join("08-home-colour-workshop.html");
        let url = |p: &std::path::Path| format!("file://{}", p.display());
        assert_eq!(
            missing_local_file(&url(&gone)).as_deref(),
            Some("08-home-colour-workshop.html")
        );
        assert_eq!(missing_local_file(&url(&here)), None);
        assert_eq!(missing_local_file(&format!("{}#sec-one", url(&here))), None);
        assert_eq!(missing_local_file(&here.display().to_string()), None);
        assert_eq!(missing_local_file("https://github.com/o/r/issues/1"), None);
        assert_eq!(
            missing_local_file("file://another-machine/tmp/nothing.html"),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Super+Ctrl-click reveals the ITEM, so the target has to survive the round
    // trip out of a URI and back into one — the shapes a Links table prints.
    #[test]
    fn reveal_target_accepts_paths_and_local_file_uris() {
        assert_eq!(
            reveal_target("/home/parker/notes.md"),
            Some("/home/parker/notes.md".into())
        );
        assert_eq!(
            reveal_target("file:///home/parker/notes.md"),
            Some("/home/parker/notes.md".into())
        );
        // the localhost authority names THIS machine
        assert_eq!(
            reveal_target("file://localhost/home/parker/notes.md"),
            Some("/home/parker/notes.md".into())
        );
        // escapes are decoded — a space in a filename is the common one
        assert_eq!(
            reveal_target("file:///home/parker/my%20file.md"),
            Some("/home/parker/my file.md".into())
        );
        // nothing on this disk to show
        // An escape cut short by a letter of more than one byte is kept as it is
        // written, and no longer ends the window that was asked about it.
        assert_eq!(
            reveal_target("file:///tmp/%aé.md").as_deref(),
            Some("/tmp/%aé.md")
        );
        assert_eq!(reveal_target("https://example.com/x"), None);
        assert_eq!(reveal_target("mailto:a@b.c"), None);
        // someone else's disk
        assert_eq!(reveal_target("file://otherhost/home/x"), None);
    }

    /// GNU `ls --hyperlink` names this machine in every link it prints, so the
    /// machine's own name is as local as `localhost`, in any case. Any other
    /// name is still someone else's disk, and with no name known only the
    /// empty and `localhost` authorities are here.
    #[test]
    fn this_machines_own_name_is_a_local_authority() {
        let here = Some("legion");
        assert_eq!(
            reveal_target_on("file://legion/home/parker/notes.md", here),
            Some("/home/parker/notes.md".into())
        );
        assert_eq!(
            reveal_target_on("file://LEGION/home/parker/my%20notes.md", here),
            Some("/home/parker/my notes.md".into())
        );
        assert_eq!(reveal_target_on("file://otherhost/home/x", here), None);
        assert_eq!(reveal_target_on("file://legion/home/x", None), None);
        assert_eq!(
            reveal_target_on("file:///home/x", None),
            Some("/home/x".into())
        );
        // An authority with no path after it names no file.
        assert_eq!(reveal_target_on("file://legion", here), None);
    }

    /// A hyperlink is followed only to a file on this machine, read as that
    /// file's decoded path over the rows it runs across. A web address behind
    /// a label, another machine's file, and anything that is not a `file://`
    /// link at all are left to the text.
    #[test]
    fn a_hyperlink_is_read_as_its_file_only_when_the_file_is_here() {
        let here = Some("legion");
        assert_eq!(
            hyperlink_reading("file:///tmp/ls/my%20notes.md", here, 3, 4),
            CellLink::File(LinkSpan {
                link: Link::Path("/tmp/ls/my notes.md".into()),
                first: 3,
                last: 4,
            })
        );
        assert_eq!(
            hyperlink_reading("file://legion/tmp/ls/docs/README.md", here, 2, 2),
            CellLink::File(LinkSpan {
                link: Link::Path("/tmp/ls/docs/README.md".into()),
                first: 2,
                last: 2,
            })
        );
        for unfollowed in [
            "https://example.com/README.md",
            "file://elsewhere/tmp/ls/README.md",
            "/tmp/ls/README.md",
            "mailto:a@b.c",
        ] {
            assert_eq!(
                hyperlink_reading(unfollowed, here, 0, 0),
                CellLink::Unfollowed,
                "{unfollowed}"
            );
        }
    }

    /// A link runs across every unbroken row that holds it, up and down from
    /// the clicked one, and stops at the first row that does not or at the
    /// screen's edge.
    #[test]
    fn a_hyperlink_spans_the_unbroken_rows_that_hold_it() {
        let holds = |set: &'static [usize]| move |r: usize| set.contains(&r);
        assert_eq!(hyperlink_rows(3, 10, holds(&[3])), (3, 3));
        assert_eq!(hyperlink_rows(3, 10, holds(&[2, 3, 4])), (2, 4));
        // Row 0 holds the same link, but row 1 does not.
        assert_eq!(hyperlink_rows(3, 10, holds(&[0, 2, 3])), (2, 3));
        assert_eq!(hyperlink_rows(0, 2, holds(&[0, 1, 2])), (0, 1));
    }

    /// A bare name is offered from the token under the click, trimmed as any
    /// link is, and only where nothing else reads it: a name with a slash is
    /// already a path, a web address is a URL, and `~`, `.` and `..` are
    /// places rather than names.
    #[test]
    fn a_bare_name_is_offered_from_the_token_under_the_click() {
        let rows = padded_grid(
            60,
            &[
                ".rw-r--r-- 1.2k parker 15 Oct 10:00 \u{f48a} README.md",
                "docs  'notes.md'  ~  ..  docs/plan.md  www.example.com",
            ],
        );
        let bare = |row: usize, needle: &str| {
            let text: String = rows[row].iter().collect();
            let col = text[..text.find(needle).expect(needle)].chars().count();
            bare_name_reading(&rows, row, col).map(|s| s.link)
        };
        assert_eq!(bare(0, "README.md"), Some(Link::Path("README.md".into())));
        assert_eq!(bare(1, "docs "), Some(Link::Path("docs".into())));
        assert_eq!(bare(1, "'notes.md'"), Some(Link::Path("notes.md".into())));
        assert_eq!(bare(1, "~ "), None);
        assert_eq!(bare(1, ".. "), None);
        assert_eq!(bare(1, "docs/plan.md"), None);
        assert_eq!(bare(1, "www.example.com"), None);
        // A press between two names is on no name at all.
        assert_eq!(bare_name_reading(&rows, 1, 4), None);
    }

    /// A bare name is a file only in the pane's folder, only when the folder
    /// holds it, and never when there is no folder to ask.
    #[test]
    fn a_bare_name_resolves_against_the_panes_folder_or_not_at_all() {
        let rows = padded_grid(20, &["docs  README.md"]);
        let mut readings = wrapped_link_candidates(&rows, &[false], 0, 8);
        assert_eq!(readings, Vec::new(), "no slash, so no path reading");
        readings.extend(bare_name_reading(&rows, 0, 8));
        assert_eq!(
            pick_link(&readings, Some("/tmp/ls"), |p| p == "/tmp/ls/README.md"),
            Some(("/tmp/ls/README.md".to_string(), 0, 0))
        );
        assert_eq!(pick_link(&readings, Some("/tmp/ls"), |_| false), None);
        assert_eq!(pick_link(&readings, None, |_| true), None);
    }

    #[test]
    fn file_uri_escapes_what_would_truncate_it() {
        assert_eq!(
            path_to_file_uri("/home/parker/a b#c.md"),
            "file:///home/parker/a%20b%23c.md"
        );
        // the unreserved set survives untouched
        assert_eq!(path_to_file_uri("/a/B-9_x.~y"), "file:///a/B-9_x.~y");
        // and a decode of our own encoding is the identity
        let p = "/home/parker/BROWN FAMILY/kf-aero (2026).pdf";
        assert_eq!(
            crate::docview::percent_decode(path_to_file_uri(p).strip_prefix("file://").unwrap()),
            p
        );
    }

    #[test]
    fn shell_quote_survives_a_quote_in_the_name() {
        assert_eq!(shell_quote("/a/b"), "'/a/b'");
        assert_eq!(shell_quote("/a/it's"), r"'/a/it'\''s'");
    }

    // The reveal always asks the desktop's file manager first; only the fallback
    // is ours to place, and on a uwsm session it goes through `uwsm-app` so the
    // opened window is scoped to the desktop rather than to this terminal.
    #[test]
    fn reveal_script_asks_dbus_first_then_falls_back_to_the_folder() {
        let plain = reveal_script("/home/parker/kf-aero/letter.pdf", false);
        assert!(plain.contains("org.freedesktop.FileManager1.ShowItems"));
        assert!(plain.contains("array:string:'file:///home/parker/kf-aero/letter.pdf'"));
        // a manager that owns the name and never answers costs seconds, not
        // D-Bus's default 25
        assert!(plain.contains("--reply-timeout=3000 "));
        // the fallback opens the CONTAINING folder, not the file
        assert!(plain.ends_with("|| xdg-open '/home/parker/kf-aero' >/dev/null 2>&1"));
        assert!(!plain.contains("uwsm-app"));

        let uwsm = reveal_script("/home/parker/kf-aero/letter.pdf", true);
        assert!(uwsm.ends_with("|| uwsm-app -- xdg-open '/home/parker/kf-aero' >/dev/null 2>&1"));

        // a file at the root still has a folder to open
        assert!(reveal_script("/passwd", false).contains("xdg-open '/'"));
    }

    #[test]
    fn link_at_finds_urls_and_paths_and_trims_delimiters() {
        // a URL mid-line, clicked anywhere inside it
        let line = "see (https://example.com/x), and more";
        assert_eq!(
            link_at(line, 8),
            Some(Link::Url("https://example.com/x".into()))
        );
        // trailing sentence punctuation is peeled off
        assert_eq!(
            link_at("go to https://a.dev.", 10),
            Some(Link::Url("https://a.dev".into()))
        );
        // www. is promoted to https
        assert_eq!(
            link_at("visit www.brownfamilysports.com today", 8),
            Some(Link::Url("https://www.brownfamilysports.com".into()))
        );
        // absolute + ~ + relative paths are paths
        assert_eq!(
            link_at("open /home/user/notes.md now", 8),
            Some(Link::Path("/home/user/notes.md".into()))
        );
        assert_eq!(
            link_at("~/todo.md", 0),
            Some(Link::Path("~/todo.md".into()))
        );
        assert_eq!(
            link_at("./README.md", 2),
            Some(Link::Path("./README.md".into()))
        );
        assert_eq!(
            link_at("(reports/brief.html)", 10),
            Some(Link::Path("reports/brief.html".into()))
        );
        // An unrecognised scheme must not become a relative filesystem path.
        assert_eq!(link_at("javascript:reports/brief.html", 15), None);
        // plain words and whitespace are not links
        assert_eq!(link_at("just some words", 5), None);
        assert_eq!(link_at("a b", 1), None); // the space
        assert_eq!(link_at("", 0), None);
    }

    /// Grid rows as `grid_snapshot` reads them: space-padded to `cols`.
    fn padded_grid(cols: usize, rows: &[&str]) -> Vec<Vec<char>> {
        rows.iter()
            .map(|s| {
                let mut v: Vec<char> = s.chars().collect();
                assert!(v.len() <= cols, "fixture row wider than the grid: {s:?}");
                v.resize(cols, ' ');
                v
            })
            .collect()
    }

    /// The link a click at `(row, col)` opens, with every file taken to exist.
    fn opens(
        rows: &[Vec<char>],
        wraps: &[bool],
        row: usize,
        col: usize,
    ) -> Option<(String, usize, usize)> {
        pick_link(
            &wrapped_link_candidates(rows, wraps, row, col),
            None,
            |_| true,
        )
    }

    #[test]
    fn codex_parenthesized_path_rejoins_indented_rows_before_the_right_edge() {
        let rows = padded_grid(
            100,
            &[
                "  Deliverable: Song comparison with listening links and notes (/home/parker/Work/",
                "  reports/2026-10-13-omarchy-theme-songs.html)",
                "",
                "  unrelated.md",
            ],
        );
        let whole = Some((
            "/home/parker/Work/reports/2026-10-13-omarchy-theme-songs.html".into(),
            0,
            1,
        ));
        for (r, row) in rows.iter().enumerate().take(2) {
            let first = if r == 0 {
                row.iter().position(|c| *c == '(').unwrap()
            } else {
                2
            };
            let last = row.iter().rposition(|c| !c.is_whitespace()).unwrap();
            for c in first..=last {
                assert_eq!(opens(&rows, &[false; 4], r, c), whole, "r{r} c{c}");
            }
        }
        assert_eq!(opens(&rows, &[false; 4], 0, 5), None);
        assert_eq!(opens(&rows, &[false; 4], 1, 0), None);
        assert_eq!(opens(&rows, &[false; 4], 3, 5), None);
        for lines in [
            vec!["  (/home/parker/", "", "  notes.md)"],
            vec!["  (/home/parker/", "  ordinary prose)"],
            vec!["  (ordinary", "  prose)"],
        ] {
            let rows = padded_grid(100, &lines);
            assert_eq!(delimited_wrapped_link(&rows, 0, 4), None);
        }
        let rows = padded_grid(
            100,
            &["  (file:///home/parker/", "  Work/", "  report.html)"],
        );
        for r in 0..3 {
            assert_eq!(
                opens(&rows, &[false; 3], r, 5),
                Some(("file:///home/parker/Work/report.html".into(), 0, 2))
            );
        }
    }

    #[test]
    fn a_soft_wrapped_url_opens_whole_from_either_row() {
        // a narrow 8-col terminal; the URL fills row 0 (WRAPLINE) and spills into row 1
        let rows = padded_grid(8, &["https://", "a.dev/x", "next"]);
        let wraps = [true, false, false];
        let whole = Some(("https://a.dev/x".to_string(), 0, 1));
        assert_eq!(opens(&rows, &wraps, 0, 2), whole);
        assert_eq!(opens(&rows, &wraps, 1, 3), whole);
        assert_eq!(opens(&rows, &wraps, 2, 1), None);
        // A soft wrap carries on at column 0, so a space there ends the token.
        let ended = padded_grid(8, &["https://", " a.dev/x"]);
        assert_eq!(
            opens(&ended, &[true, false], 0, 2),
            Some(("https://".to_string(), 0, 0))
        );
        assert_eq!(opens(&[], &[], 0, 4), None);
    }

    #[test]
    fn a_link_an_app_broke_at_column_zero_opens_whole() {
        // An app that breaks its own lines sets no WRAPLINE; the token runs
        // edge to edge across three rows and stops before a word on the third.
        let rows = padded_grid(12, &["file:///home", "/pbrown/a.js", "onl next"]);
        let wraps = [false; 3];
        let whole = Some(("file:///home/pbrown/a.jsonl".to_string(), 0, 2));
        assert_eq!(opens(&rows, &wraps, 0, 3), whole);
        assert_eq!(opens(&rows, &wraps, 1, 2), whole);
        assert_eq!(opens(&rows, &wraps, 2, 1), whole);
        assert_eq!(opens(&rows, &wraps, 2, 6), None, "the word after it");
    }

    /// Parker's screenshot of 2026-09-28, as the grid held it: a pane 96 columns
    /// wide, Claude's two-column margin on every row, the path broken at the edge.
    /// Only the first half opened, and only the first half was coloured.
    fn claude_links_rows() -> Vec<Vec<char>> {
        padded_grid(
            96,
            &[
                "  Target: file:///home/parker/Work/terminal-delight/handoffs/HANDOFF-2026-09-28-left-bar-carry-c",
                "  ascade-and-workbench-turn-fix.md",
                "  What it is: Same handoff, repo copy",
            ],
        )
    }

    const CLAUDE_LINK: &str = "file:///home/parker/Work/terminal-delight/handoffs/HANDOFF-2026-09-28-left-bar-carry-cascade-and-workbench-turn-fix.md";

    #[test]
    fn a_link_claude_broke_behind_its_margin_opens_whole_from_either_half() {
        let rows = claude_links_rows();
        assert_eq!(
            rows[0].last(),
            Some(&'c'),
            "the fixture's first half must fill the row, as it did on screen"
        );
        let wraps = [false; 3];
        let whole = Some((CLAUDE_LINK.to_string(), 0, 1));
        assert_eq!(opens(&rows, &wraps, 0, 20), whole, "the first half");
        assert_eq!(
            opens(&rows, &wraps, 0, 95),
            whole,
            "the last cell of the first half"
        );
        assert_eq!(opens(&rows, &wraps, 1, 2), whole, "the second half");
        assert_eq!(
            opens(&rows, &wraps, 1, 0),
            None,
            "the margin is not the link"
        );
        assert_eq!(
            opens(&rows, &wraps, 0, 4),
            None,
            "the label is not the link"
        );
        assert_eq!(opens(&rows, &wraps, 2, 5), None);
    }

    /// Parker's links table of 2026-10-20, as Claude Code drew it: the link
    /// column wrapped at its own width, the path broken at the space before
    /// the rule and carried on in the same cell of the row below.
    fn claude_table_rows(link: &str, cell: usize) -> Vec<Vec<char>> {
        let row = |a: &str, b: &str| format!("  │ {a:<12} │ {b:<cell$} │");
        let rule = |l: char, m: char, r: char| {
            format!("  {l}{}{m}{}{r}", "─".repeat(14), "─".repeat(cell + 2))
        };
        let (head, tail) = link.split_at(cell);
        let lines = [
            rule('┌', '┬', '┐'),
            row("What", "Link"),
            rule('├', '┼', '┤'),
            row("Before-and-a", head),
            row("fter page", tail),
            row("(this turn)", ""),
            rule('├', '┼', '┤'),
            row("Pull request", "https://github.com/a/b/pull/1"),
            rule('└', '┴', '┘'),
        ];
        let cols = lines.iter().map(|l| l.chars().count()).max().unwrap();
        let borrowed: Vec<&str> = lines.iter().map(String::as_str).collect();
        padded_grid(cols, &borrowed)
    }

    #[test]
    fn a_link_broken_inside_a_table_cell_opens_whole_from_either_half() {
        let link =
            "file:///home/parker/Work/td-glass-rim/td/reports/2026-10-19-glass-in-a-bezel.html";
        let rows = claude_table_rows(link, 48);
        let at = |r: usize, needle: &str| {
            let s: String = rows[r].iter().collect();
            s[..s.find(needle).unwrap()].chars().count()
        };
        let whole = Some((link.to_string(), 3, 4));
        assert_eq!(
            opens(&rows, &[false; 9], 3, at(3, "file:") + 2),
            whole,
            "first half"
        );
        assert_eq!(
            opens(&rows, &[false; 9], 4, at(4, "glass-in") + 3),
            whole,
            "second half"
        );
        assert_eq!(
            opens(&rows, &[false; 9], 7, at(7, "https:") + 4),
            Some(("https://github.com/a/b/pull/1".into(), 7, 7)),
            "a link that fits its cell is itself"
        );
        assert_eq!(opens(&rows, &[false; 9], 3, at(3, "Before") + 2), None);
        assert_eq!(
            opens(&rows, &[false; 9], 3, at(3, "│ file")),
            None,
            "the rule"
        );
        // A rule row is no cell, which is what ends a block of them: the PR's
        // cell is never read as carrying on from the path's.
        for r in [0, 2, 6, 8] {
            assert!(table_cell_readings(&rows, r, 20).is_empty(), "rule row {r}");
        }
    }

    #[test]
    fn a_line_of_the_reader_opens_the_link_under_its_column() {
        let line = "Shader patch file:///home/parker/x/0008-glass-rim.patch, then more";
        let col = line.find("glass").unwrap();
        assert_eq!(
            line_link(line, col, None, |_| true),
            Some("file:///home/parker/x/0008-glass-rim.patch".into())
        );
        assert_eq!(line_link(line, 2, None, |_| true), None, "a word");
        assert_eq!(line_link(line, 200, None, |_| true), None, "past the end");
        // A path is read against the pane's folder and must name something.
        let rel = "see reports/brief.html";
        assert_eq!(
            line_link(rel, 6, Some("/w"), |p| p == "/w/reports/brief.html"),
            Some("/w/reports/brief.html".into())
        );
        assert_eq!(line_link(rel, 6, Some("/w"), |_| false), None);
    }

    #[test]
    fn a_link_broken_over_three_rows_under_a_hanging_indent_opens_whole() {
        // A list item hangs its continuation two columns deeper than its first row,
        // and the middle row is nothing but the link.
        let rows = padded_grid(
            24,
            &[
                "  - see file:///home/par",
                "    ker/applications/rem",
                "    ote/-letter.pdf ok",
            ],
        );
        let wraps = [false; 3];
        let whole = Some((
            "file:///home/parker/applications/remote/-letter.pdf".to_string(),
            0,
            2,
        ));
        for (row, col) in [(0, 10), (1, 8), (2, 6)] {
            assert_eq!(
                opens(&rows, &wraps, row, col),
                whole,
                "clicked ({row}, {col})"
            );
        }
    }

    #[test]
    fn the_disk_decides_whether_a_path_at_the_edge_was_broken_or_finished() {
        // The path ends exactly at the edge and the next word starts the row
        // below: from the width alone that reads as a break.
        let rows = padded_grid(21, &["  see /tmp/x/notes.md", "  and then more"]);
        let wraps = [false; 2];
        let readings = wrapped_link_candidates(&rows, &wraps, 0, 10);
        let named: Vec<&Link> = readings.iter().map(|c| &c.link).collect();
        assert_eq!(
            named,
            [
                &Link::Path("/tmp/x/notes.mdand".into()),
                &Link::Path("/tmp/x/notes.md".into())
            ]
        );
        let exists = |p: &str| p == "/tmp/x/notes.md";
        assert_eq!(
            pick_link(&readings, None, exists),
            Some(("/tmp/x/notes.md".to_string(), 0, 0))
        );
        // A path that names nothing on this disk is not a link, joined or not.
        assert_eq!(pick_link(&readings, None, |_| false), None);

        // The same for a file:// link: the disk is asked for the decoded path.
        let rows = padded_grid(24, &["  see file:///tmp/x/a.md", "  and more"]);
        let readings = wrapped_link_candidates(&rows, &wraps, 0, 10);
        assert_eq!(
            pick_link(&readings, None, |p| p == "/tmp/x/a.md"),
            Some(("file:///tmp/x/a.md".to_string(), 0, 0))
        );
        // With nothing confirmed, a file:// link is handed on as it always was.
        assert_eq!(
            pick_link(&readings, None, |_| false),
            Some(("file:///tmp/x/a.mdand".to_string(), 0, 1))
        );
    }

    #[test]
    fn two_links_that_meet_at_the_edge_stay_two_links() {
        let rows = padded_grid(17, &["  https://a.dev/x", "  https://b.dev/y"]);
        let wraps = [false; 2];
        assert_eq!(
            opens(&rows, &wraps, 0, 5),
            Some(("https://a.dev/x".to_string(), 0, 0))
        );
        assert_eq!(
            opens(&rows, &wraps, 1, 5),
            Some(("https://b.dev/y".to_string(), 1, 1))
        );
        // A link starting a row under a full row of prose is not glued to its last word.
        let rows = padded_grid(19, &["  see the following", "  https://b.dev/y"]);
        assert_eq!(
            opens(&rows, &wraps, 1, 5),
            Some(("https://b.dev/y".to_string(), 1, 1))
        );
    }

    /// The agentic overlay's colours for `rows`, collapsed to two inks so a
    /// test can say which cells read as a link.
    fn agentic_inks(rows: &[Vec<char>], link: Hsla, text: Hsla) -> Vec<Vec<Hsla>> {
        rows.iter()
            .map(|r| {
                classify_agentic(&r.iter().collect::<String>())
                    .into_iter()
                    .map(|role| if role == Role::Secondary { link } else { text })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn the_second_half_of_a_broken_link_wears_the_link_colour() {
        let (link, text) = (gpui::hsla(0.8, 0.9, 0.5, 1.), gpui::hsla(0.3, 0.4, 0.5, 1.));
        let rows = claude_links_rows();
        let mut inks = agentic_inks(&rows, link, text);
        assert_eq!(
            inks[1][2], text,
            "the bug: a half with no slash reads as prose"
        );
        carry_link_colour(&rows, &[false; 3], &mut inks);
        let half = "ascade-and-workbench-turn-fix.md".len();
        assert!(
            inks[1][2..2 + half].iter().all(|h| *h == link),
            "{:?}",
            &inks[1][..4]
        );
        assert!(inks[1][..2]
            .iter()
            .chain(&inks[1][2 + half..])
            .all(|h| *h == text));
        assert!(
            inks[2].iter().all(|h| *h == text),
            "the row after is untouched"
        );

        // Down through a middle row that is nothing but the link.
        let rows = padded_grid(
            24,
            &[
                "  Target: file:///home/p",
                "  arker/applications/rem",
                "  ote-cover-letter.pdf",
            ],
        );
        let mut inks = agentic_inks(&rows, link, text);
        carry_link_colour(&rows, &[false; 3], &mut inks);
        assert!(
            inks[2][2..22].iter().all(|h| *h == link),
            "the third row's half"
        );

        // A slash token with an unknown scheme is still not a path, even
        // though the overlay colours it. Bare episode/handoff is now a path
        // candidate, checked against the pane's cwd and disk by pick_link.
        let rows = padded_grid(
            29,
            &["  Session tag:episode/handoff", "  (APES) for the record"],
        );
        let mut inks = agentic_inks(&rows, link, text);
        assert_eq!(inks[0][28], link, "the fixture must end on a coloured cell");
        let before = inks.clone();
        carry_link_colour(&rows, &[false; 2], &mut inks);
        assert_eq!(inks, before);
    }

    #[test]
    fn reflow_rejoins_word_wrapped_prose_at_pane_width() {
        // cols=40. An agent hard-wrapped one sentence across two rows at a word
        // boundary (the trailing space before the break is trimmed away).
        let cols = 40;
        let text = "So the reliable path is to run the\ngather in your terminal.";
        // row 0 len == 34; first word of row 1 ("gather", 6): 34+1+6=41 > 40 ⇒ wrap
        assert_eq!(
            reflow_wrapped_copy(text, cols),
            "So the reliable path is to run the gather in your terminal."
        );
    }

    #[test]
    fn reflow_glues_mid_token_softwrap_with_no_space() {
        // A row filled to exactly cols is a mid-token wrap → glue without a space.
        let cols = 10;
        let text = "abcdefghij\nklmno world"; // row 0 len == 10 == cols
        assert_eq!(reflow_wrapped_copy(text, cols), "abcdefghijklmno world");
    }

    #[test]
    fn reflow_preserves_blank_lines_and_short_distinct_lines() {
        let cols = 80;
        // Two short lines whose next word clearly fits ⇒ NOT joined; blank kept.
        let text = "line one\nline two\n\nfile1.txt\nfile2.txt";
        assert_eq!(reflow_wrapped_copy(text, cols), text);
    }

    /// The reader's vertical fill rests entirely on this arithmetic: ask for N
    /// lines, get the newest N, never reach past what history holds. An off-by-one
    /// here is one missing or one duplicated line at the top of the document —
    /// invisible unless you go looking, which is why it is pinned.
    #[test]
    fn budget_range_takes_the_newest_lines_and_clamps_to_history() {
        // a 47-row screen with 200 rows of history retained
        let (oldest, newest) = (-200, 46);

        // a budget inside history: exactly `want` rows, ending at the newest
        let (a, b) = budget_range(oldest, newest, 100);
        assert_eq!((a, b), (-53, 46));
        assert_eq!((b - a + 1) as usize, 100, "exactly the budget, inclusive");

        // a budget larger than history clamps to the oldest retained row rather
        // than indexing past it — reading a line the grid lacks would panic
        assert_eq!(budget_range(oldest, newest, 10_000), (-200, 46));

        // one screenful asks for exactly the screen, no history
        assert_eq!(budget_range(oldest, newest, 47), (0, 46));

        // a fresh pane with no history never reaches above line 0
        assert_eq!(budget_range(0, 46, 500), (0, 46));

        // a zero budget still yields one line, never an inverted range
        let (a, b) = budget_range(oldest, newest, 0);
        assert_eq!((a, b), (46, 46));
        assert!(a <= b, "the range is never inverted");

        // RowBudget::all() passes usize::MAX. Cast naively to i32 that wraps to
        // -1 and the range inverts — the reader would go BLANK exactly when
        // asked for the whole scrollback. Must clamp to history instead.
        assert_eq!(budget_range(oldest, newest, usize::MAX), (-200, 46));
        assert_eq!(budget_range(0, 0, usize::MAX), (0, 0), "empty fresh pane");
    }

    /// The headline case: the command that failed to paste four times on
    /// 2026-08-31 because the terminal broke it mid-argument. It must come back
    /// as ONE logical line, reporting the two rows it was assembled from.
    #[test]
    fn spans_rejoin_the_command_that_kept_failing_to_paste() {
        let cols = 60;
        let rows = [
            "cd ~/.claude && jq --slurpfile e /tmp/x/automode-env.json",
            "'.autoMode.environment = $e[0]' settings.json > s.tmp",
        ];
        let out = reflow_wrapped_copy_spans(&rows, cols);
        assert_eq!(out.len(), 1, "the two rows are one logical line");
        assert_eq!(out[0].first, 0);
        assert_eq!(out[0].last, 1, "the span covers both rows it came from");
        assert!(
            out[0]
                .text
                .contains("automode-env.json '.autoMode.environment"),
            "the wrap seam is healed, got {:?}",
            out[0].text
        );
        assert!(
            !out[0].text.contains('\n'),
            "a copied command must carry no interior line break"
        );
    }

    /// A mid-token wrap (the row filled the pane exactly) glues with no space,
    /// and still reports both rows.
    #[test]
    fn spans_report_rows_for_a_mid_token_glue() {
        let cols = 20;
        // row 0 is filled to EXACTLY cols — that is what marks a mid-token wrap,
        // and it is why the join adds no space.
        let rows = ["curl https://example", ".com/a/very/long/pa"];
        assert_eq!(rows[0].chars().count(), cols, "row 0 must fill the pane");
        let out = reflow_wrapped_copy_spans(&rows, cols);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].first, out[0].last), (0, 1));
        assert_eq!(out[0].text, "curl https://example.com/a/very/long/pa");
    }

    /// Every distinct short line keeps its own one-row span, and a blank row
    /// stays a paragraph break rather than being swallowed.
    #[test]
    fn spans_keep_distinct_lines_and_blank_rows_apart() {
        let out = reflow_wrapped_copy_spans(&["git status", "", "git log"], 80);
        assert_eq!(out.len(), 3);
        assert_eq!((out[0].first, out[0].last), (0, 0));
        assert_eq!(out[1].text, "", "the blank row survives as a break");
        assert_eq!((out[2].first, out[2].last), (2, 2));
    }

    /// The wrapper must stay byte-identical to the span core, or the drag-select
    /// copy path silently changes behaviour underneath a shipped feature.
    #[test]
    fn the_text_wrapper_agrees_with_the_span_core() {
        for (text, cols) in [
            ("one\ntwo\nthree", 80),
            (
                "a full width heading line here\nbody paragraph text follows on",
                30,
            ),
            ("", 80),
            ("anything at all", 0), // the cols==0 short circuit
        ] {
            let rows: Vec<&str> = text.split('\n').collect();
            let joined = reflow_wrapped_copy_spans(&rows, cols)
                .into_iter()
                .map(|l| l.text)
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(reflow_wrapped_copy(text, cols), joined, "text {text:?}");
        }
    }

    /// THE PADDING TRAP. A terminal grid is space-padded to full width, so every
    /// row reads as "filled to cols" and the width test glues the entire screen
    /// into one line. This test pins both halves: padded input collapses (which
    /// is why the trim exists) and trimmed input does not.
    #[test]
    fn padded_grid_rows_must_be_trimmed_before_reflow() {
        let cols = 20;
        let padded = ["git status         ", "git log            "];
        let padded: Vec<String> = padded
            .iter()
            .map(|r| format!("{r:width$}", width = cols))
            .collect();
        let padded_refs: Vec<&str> = padded.iter().map(String::as_str).collect();
        let glued = reflow_wrapped_copy_spans(&padded_refs, cols);
        assert_eq!(
            glued.len(),
            1,
            "padded rows collapse into one line — this is the trap"
        );

        let trimmed: Vec<&str> = padded_refs.iter().map(|r| r.trim_end()).collect();
        let ok = reflow_wrapped_copy_spans(&trimmed, cols);
        assert_eq!(ok.len(), 2, "trimmed rows stay two distinct commands");
        assert_eq!(ok[0].text, "git status");
        assert_eq!(ok[1].text, "git log");
    }

    /// The copyability gate is deliberately strict: commands get a chip, prose
    /// does not, and an elided illustration never does however command-shaped it
    /// looks. The last case is the one that burned a real operator.
    #[test]
    fn the_copy_gate_offers_commands_and_refuses_prose_and_elisions() {
        for cmd in [
            "cd ~/.claude && jq --slurpfile e /tmp/x.json",
            "git status",
            "! bash /tmp/apply-automode.sh",
            "$ gh pr merge 207 --merge --admin",
            "./scripts/td-send --dry-run",
            "/usr/bin/env bash -c 'echo hi'",
            "~/bin/gh auth status",
            "TD_DEMO=1 cargo run --release",
        ] {
            assert!(is_copyable_command(cmd), "should offer a chip: {cmd:?}");
        }
        for prose in [
            // the exact elision that got pasted and failed, twice
            "cd ~/.claude && jq --slurpfile e /tmp/…/automode-env.json",
            "! bash /tmp/…/apply-automode.sh",
            "This adds a bordered box with a copy button around the line.",
            "Target: https://github.com/parker-brown-family/terminal-delight",
            "abc",
            "",
            "!important",
        ] {
            assert!(!is_copyable_command(prose), "must stay silent: {prose:?}");
        }
    }

    /// A line-INITIAL URL earns a chip — link tables and agent replies wrap
    /// them, and half a URL is as dead as half a command. Mid-prose URLs stay
    /// silent (the strictness rule), and the elision guarantee still wins even
    /// over a URL shape.
    #[test]
    fn the_copy_gate_offers_line_initial_urls() {
        for url in [
            "https://github.com/parker-brown-family/terminal-delight/pull/222",
            "http://localhost:631/printers/",
            "file:///home/parker/.local/bin/terminal-delight",
            "HTTPS://EXAMPLE.COM/CASED",
        ] {
            assert!(is_copyable_command(url), "should offer a chip: {url:?}");
        }
        for no in [
            "see https://example.com for details",
            "Target: https://github.com/x",
            "https://example.com/…/elided/path",
        ] {
            assert!(!is_copyable_command(no), "must stay silent: {no:?}");
        }
    }

    /// The paging-key map: plain PageUp/PageDown and ctrl+Home/ctrl+End match;
    /// every other modifier combination belongs to someone else (ctrl+PageUp is
    /// tab switching, plain Home/End are the shell's, alt/super are chords) and
    /// must fall through.
    #[test]
    fn paging_keys_map_and_modified_ones_fall_through() {
        let m = |ctrl: bool, alt: bool, shift: bool| gpui::Modifiers {
            control: ctrl,
            alt,
            shift,
            ..Default::default()
        };
        assert_eq!(
            read_nav_key("pageup", &m(false, false, false)),
            Some(ReadNav::PageUp)
        );
        assert_eq!(
            read_nav_key("pagedown", &m(false, false, false)),
            Some(ReadNav::PageDown)
        );
        assert_eq!(
            read_nav_key("home", &m(true, false, false)),
            Some(ReadNav::Top)
        );
        assert_eq!(
            read_nav_key("end", &m(true, false, false)),
            Some(ReadNav::Bottom)
        );
        // ctrl+PageUp/PageDown = tab switching; plain Home/End = the shell's.
        assert_eq!(read_nav_key("pageup", &m(true, false, false)), None);
        assert_eq!(read_nav_key("pagedown", &m(true, false, false)), None);
        assert_eq!(read_nav_key("home", &m(false, false, false)), None);
        assert_eq!(read_nav_key("end", &m(false, false, false)), None);
        // any alt/shift decoration falls through too
        assert_eq!(read_nav_key("pageup", &m(false, true, false)), None);
        assert_eq!(read_nav_key("end", &m(true, false, true)), None);
        assert_eq!(read_nav_key("q", &m(false, false, false)), None);
    }

    #[test]
    fn reflow_leaves_narrow_wrapped_text_untouched() {
        // Prose wrapped at a fixed 72 cols inside a wide 200-col pane: the next
        // word always fits, so no row trips the width test.
        let cols = 200;
        let text = "A paragraph wrapped by an email client at seventy-two\ncolumns stays exactly as many lines.";
        assert_eq!(reflow_wrapped_copy(text, cols), text);
    }

    #[test]
    fn reflow_does_not_merge_indented_or_rule_rows() {
        let cols = 30;
        // row 0 is full-width prose, but row 1 is indented (code) ⇒ break kept.
        let indented = "this line runs right up to edge\n    let x = code_block();";
        assert_eq!(reflow_wrapped_copy(indented, cols), indented);
        // a box-drawing rule between two full rows is never absorbed.
        let ruled = "a full width heading line here\n──────────────────────────────\nbody paragraph text follows on";
        assert_eq!(reflow_wrapped_copy(ruled, cols), ruled);
    }

    #[test]
    fn reflow_reads_a_margin_two_rows_share_as_a_margin_and_not_as_structure() {
        // Claude Code's rows, 40 wide: a command broken between words, then a
        // path broken mid-word at the very edge.
        let cols = 40;
        let rows = [
            "  cargo test --locked -- disk_decides",
            "  two_links_meet wears_colour",
            "  see /tmp/a-long-directory/and-a-longer",
            "  -file-name.md now",
        ];
        assert_eq!(rows[2].len(), cols, "the third row must fill the pane");
        let lines = reflow_wrapped_copy_spans(&rows, cols);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "  cargo test --locked -- disk_decides two_links_meet wears_colour",
                "  see /tmp/a-long-directory/and-a-longer-file-name.md now",
            ],
            "the margin opens the line once and is gone from every row joined to it"
        );
        assert_eq!((lines[1].first, lines[1].last), (2, 3));

        // Indented deeper than the row above is still structure: a code block
        // under a paragraph, both behind the same margin.
        let code = [
            "  this prose line runs right up to edge",
            "        let x = code_block();",
        ];
        assert_eq!(reflow_wrapped_copy_spans(&code, cols).len(), 2);
        // And two rows behind one margin that the width did not break stay two.
        let short = ["  git status", "  git log --oneline -3"];
        assert_eq!(reflow_wrapped_copy_spans(&short, cols).len(), 2);
    }

    #[test]
    fn reflow_rebuilds_a_wrapped_shell_command() {
        // The command block from the report: wrapped at a word boundary rejoins
        // into a single runnable line.
        let cols = 30;
        let text = "gcloud compute instances\ndescribe internal-tools now";
        // row 0 len 24; next word "describe"(8): 24+1+8=33 > 30 ⇒ join w/ space
        assert_eq!(
            reflow_wrapped_copy(text, cols),
            "gcloud compute instances describe internal-tools now"
        );
    }

    /// Issues 1573 and 1574, and the cases on either side of each fix. 1573: a
    /// word wrap that fills its row exactly ended at a space, so it rejoins with
    /// one; only a token too long to have moved down whole was cut, and glues.
    /// 1574: a wrapped command's short tail that is mostly dashes is not a rule;
    /// real rules, ASCII or drawn, still bound the paragraph.
    #[test]
    fn reflow_tells_a_full_row_from_a_cut_token_and_a_dashed_tail_from_a_rule() {
        const RULED: &str = "a full width heading line here\n{}\nbody paragraph text follows on";
        let ruled = |rule: &str| RULED.replace("{}", rule);
        let cases: Vec<(&str, String, usize, String)> = vec![
            // 1573: the row fills the pane exactly at a word boundary.
            (
                "a word wrap that fills its row keeps its space",
                "git log --oneline\nstatus".into(),
                17,
                "git log --oneline status".into(),
            ),
            (
                "the same behind Claude Code's two-column margin",
                "  git log --oneline\n  status".into(),
                19,
                "  git log --oneline status".into(),
            ),
            // Near misses for 1573: a cut token still glues.
            (
                "a token longer than the row is cut and glues",
                "abcdefghij\nklmno world".into(),
                10,
                "abcdefghijklmno world".into(),
            ),
            (
                "a long URL started mid-row is cut and glues",
                "curl https://example\n.com/a/very/long/pa".into(),
                20,
                "curl https://example.com/a/very/long/pa".into(),
            ),
            (
                "a hyphenating wrapper's break at the edge glues",
                "git checkout feature/wrap-\njoin now".into(),
                26,
                "git checkout feature/wrap-join now".into(),
            ),
            // 1607: a row left under half full by the long word after it.
            (
                "a short row before a long path is a wrap",
                "gh '.a.b\n/home/me/Work/repo".into(),
                20,
                "gh '.a.b /home/me/Work/repo".into(),
            ),
            (
                "a short row before a long path, in a reply's margin",
                "  gh '.a.b\n  /home/me/Work/repo".into(),
                22,
                "  gh '.a.b /home/me/Work/repo".into(),
            ),
            // Near misses for 1607: these stay as drawn.
            (
                "a short line before a word that would have fitted",
                "git status\ngit log".into(),
                20,
                "git status\ngit log".into(),
            ),
            (
                "a short line before a long word that would have fitted",
                "two words here\nabcdefghij".into(),
                30,
                "two words here\nabcdefghij".into(),
            ),
            (
                "a list of paths",
                "/home/me\n/home/me/Work/repo".into(),
                20,
                "/home/me\n/home/me/Work/repo".into(),
            ),
            // 1574: a short dashed tail of a wrapped command.
            (
                "a tail of `-- =` is the end of the command",
                "cargo > > log -C '.a.b --oneline -- /home/me/Work/repo\n-- =".into(),
                55,
                "cargo > > log -C '.a.b --oneline -- /home/me/Work/repo -- =".into(),
            ),
            (
                "a tail of `-- -q` is the end of the command",
                "cargo test --locked --package terminal-delight\n-- -q".into(),
                47,
                "cargo test --locked --package terminal-delight -- -q".into(),
            ),
            // Near misses for 1574: real rules keep their lines.
            (
                "a drawn rule",
                ruled(&"─".repeat(30)),
                30,
                ruled(&"─".repeat(30)),
            ),
            (
                "a dashed rule",
                ruled(&"-".repeat(30)),
                30,
                ruled(&"-".repeat(30)),
            ),
            (
                "an equals rule",
                ruled(&"=".repeat(30)),
                30,
                ruled(&"=".repeat(30)),
            ),
            (
                "a titled rule",
                ruled("── Summary ───────────────────"),
                30,
                ruled("── Summary ───────────────────"),
            ),
            (
                "a dotted rule",
                ruled(&"·".repeat(30)),
                30,
                ruled(&"·".repeat(30)),
            ),
        ];
        let mut wrong = Vec::new();
        for (what, text, cols, want) in &cases {
            let got = reflow_wrapped_copy(text, *cols);
            if &got != want {
                wrong.push(format!("{what}: got {got:?}, want {want:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The copy chip reads the grid itself, where a shell's long line was wrapped
    /// by the terminal: cut by character, wherever the column ran out. Those rows
    /// join exactly as the flag says, even where the guess for an agent's own
    /// wrapping would read the cut as a space (`--packag` + `e`), and a space the
    /// cut fell on survives.
    #[test]
    fn reflow_joins_the_terminals_own_wraps_exactly() {
        let text = |rows: &[&str], soft: &[bool], cols: usize| -> Vec<String> {
            reflow_rows(rows, soft, cols)
                .into_iter()
                .map(|l| l.text)
                .collect()
        };
        // Cut mid-word by the terminal at 30 columns.
        assert_eq!(
            text(
                &["$ cargo test --locked --packag", "e terminal-delight"],
                &[true, false],
                30
            ),
            ["$ cargo test --locked --package terminal-delight"]
        );
        // An indented line whose last letters wrapped alone, and the next line
        // at the same indent: two lines, however short the leftover is.
        assert_eq!(
            text(
                &["    cargo test --lib", "s", "    git status"],
                &[true, false, false],
                20
            ),
            ["    cargo test --libs", "    git status"]
        );
        // Cut on a space: the row keeps its last column, and so its space.
        assert_eq!(
            text(&["$ git log --oneline ", "status"], &[true, false], 20),
            ["$ git log --oneline status"]
        );
        // Cut just before a space, which opens the next row.
        assert_eq!(
            text(&["$ git log --oneline", " status"], &[true, false], 19),
            ["$ git log --oneline status"]
        );
        // An unflagged pair of rows still goes to the width guess.
        assert_eq!(
            text(&["$ git log --oneline", "status"], &[false, false], 19),
            ["$ git log --oneline status"]
        );
        assert_eq!(
            text(&["short", "next line"], &[false, false], 30),
            ["short", "next line"]
        );
    }

    #[test]
    fn bottom_anchor_rows_pushes_content_to_the_bottom() {
        let row = |s: &str| (s.to_string(), Vec::<TextRun>::new());
        let texts =
            |l: &[(String, Vec<TextRun>)]| l.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>();

        // cleared screen: just a prompt on row 0 → it slides to the bottom
        let mut lines = vec![row("$ "), row(""), row(""), row("")];
        bottom_anchor_rows(&mut lines, 4);
        assert_eq!(texts(&lines), vec!["", "", "", "$ "]);

        // partially filled: content hugs the bottom, blank padding on top
        let mut lines = vec![row("ls"), row("a b c"), row("$ "), row("")];
        bottom_anchor_rows(&mut lines, 4);
        assert_eq!(texts(&lines), vec!["", "ls", "a b c", "$ "]);

        // full screen (all rows used) is left exactly as-is (offset 0)
        let mut lines = vec![row("a"), row("b"), row("c"), row("d")];
        bottom_anchor_rows(&mut lines, 4);
        assert_eq!(texts(&lines), vec!["a", "b", "c", "d"]);

        // rows of only trailing spaces count as blank
        let mut lines = vec![row("$ "), row("   "), row("   ")];
        bottom_anchor_rows(&mut lines, 3);
        assert_eq!(texts(&lines), vec!["", "", "$ "]);

        // all-blank is a no-op (nothing to anchor)
        let mut lines = vec![row(""), row("")];
        bottom_anchor_rows(&mut lines, 2);
        assert_eq!(texts(&lines), vec!["", ""]);

        // row count is always preserved
        let mut lines = vec![row("x"), row(""), row(""), row(""), row("")];
        bottom_anchor_rows(&mut lines, 5);
        assert_eq!(lines.len(), 5);
        assert_eq!(texts(&lines).last().unwrap(), "x");
    }

    #[test]
    fn anchor_top_atomic_round_trips_and_gates_the_bottom_pad() {
        let row = |s: &str| (s.to_string(), Vec::<TextRun>::new());
        let texts =
            |l: &[(String, Vec<TextRun>)]| l.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>();

        // default is bottom-anchored (toggle off)
        assert!(!anchor_top(), "default anchors to the bottom");

        // toggle on: the global atomic publishes the live value …
        set_anchor_top(true);
        assert!(anchor_top(), "set_anchor_top(true) is observed");

        // … and the render gate (`th.crawl || !anchor_top()`) skips the bottom pad,
        // so a short session's content stays top-aligned where the grid put it.
        let mut lines = vec![row("$ "), row(""), row(""), row("")];
        let crawl = false;
        if crawl || !anchor_top() {
            bottom_anchor_rows(&mut lines, 4);
        }
        assert_eq!(
            texts(&lines),
            vec!["$ ", "", "", ""],
            "top-anchor leaves the prompt at the top"
        );

        // toggle back off: the same gate now bottom-anchors as before.
        set_anchor_top(false);
        assert!(!anchor_top(), "set_anchor_top(false) restores the default");
        let mut lines = vec![row("$ "), row(""), row(""), row("")];
        if crawl || !anchor_top() {
            bottom_anchor_rows(&mut lines, 4);
        }
        assert_eq!(
            texts(&lines),
            vec!["", "", "", "$ "],
            "bottom-anchor slides the prompt to the bottom"
        );
    }

    #[test]
    fn should_invert_truth_table_preserves_codex_alt_screen() {
        // Invert when anchor_top is on and this is not crawl. Alternate-screen
        // shell TUIs are guarded off, but agent TUIs such as Codex still invert
        // so they get the same prompt-first top-anchor flow as Claude.
        // (anchor_top, crawl, alt_screen, agent_mode) -> expected
        let cases = [
            (false, false, false, false, false), // toggle off -> never invert
            (false, false, true, true, false),
            (true, true, false, true, false), // crawl keeps its own bottom-anchor
            (true, true, true, true, false),
            (true, false, false, false, true), // shell, normal screen
            (true, false, false, true, true),  // agent, normal screen
            (true, false, true, false, false), // vim/htop/less alt-screen guard
            (true, false, true, true, true),   // Codex/Claude alt-screen agent
        ];
        for (anchor, crawl, alt, agent, expected) in cases {
            assert_eq!(
                should_invert(anchor, crawl, alt, agent),
                expected,
                "should_invert(anchor_top={anchor}, crawl={crawl}, alt_screen={alt}, agent_mode={agent})"
            );
        }
    }

    #[test]
    fn inverted_anchor_top_puts_the_prompt_on_top_with_older_descending() {
        let row = |s: &str| (s.to_string(), Vec::<TextRun>::new());
        let texts =
            |l: &[(String, Vec<TextRun>)]| l.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>();

        // Inverted read = bottom-anchor THEN reverse. A short session (prompt on
        // grid row 0) should end with the PROMPT at index 0 (top), recent output
        // just under it, older output descending, and the blank pad at the bottom.
        // grid order (top→bottom): ls, a b c, $ , <blank>
        let mut lines = vec![row("ls"), row("a b c"), row("$ "), row("")];
        let offset = bottom_anchor_rows(&mut lines, 4); // → ["", "ls", "a b c", "$ "]
        assert_eq!(offset, 1, "one blank row of bottom-anchor shift");
        lines.reverse(); // → ["$ ", "a b c", "ls", ""]
        assert_eq!(
            texts(&lines),
            vec!["$ ", "a b c", "ls", ""],
            "prompt on top, recent under it, older descending, blank at the bottom"
        );
        // the last non-blank (the prompt) lands at painted index 0
        assert_eq!(lines[0].0, "$ ", "prompt is the top painted row");

        // cleared screen: prompt alone on grid row 0 → bottom-anchor (offset 3)
        // then reverse puts the prompt at index 0 with blanks below it.
        let mut lines = vec![row("$ "), row(""), row(""), row("")];
        let offset = bottom_anchor_rows(&mut lines, 4); // → ["", "", "", "$ "]
        assert_eq!(offset, 3);
        lines.reverse(); // → ["$ ", "", "", ""]
        assert_eq!(texts(&lines), vec!["$ ", "", "", ""]);

        // a full screen (offset 0) just reverses: top↔bottom flip, no padding.
        let mut lines = vec![row("a"), row("b"), row("c"), row("d")];
        let offset = bottom_anchor_rows(&mut lines, 4);
        assert_eq!(offset, 0, "full screen has no bottom-anchor shift");
        lines.reverse();
        assert_eq!(texts(&lines), vec!["d", "c", "b", "a"]);
    }

    #[test]
    fn invert_logical_read_keeps_wrapped_lines_in_order() {
        let row = |s: &str| (s.to_string(), Vec::<TextRun>::new());
        let texts =
            |l: &[(String, Vec<TextRun>)]| l.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>();

        // grid order: row0 old output; rows1-2 a WRAPPED human prompt (row1 soft-
        // wraps into row2); row3 the live prompt; row4 trailing blank.
        let lines = vec![
            row("old output"),
            row("a long human"),
            row("message wrapped"),
            row("> live prompt"),
            row(""),
        ];
        let wraps = vec![false, true, false, false, false]; // row1 → row2 are one line
        let (out, perm) = invert_logical_read(lines, &wraps, false);

        // Logical lines reverse (prompt on top, older descending) BUT the wrapped
        // line's two rows stay in reading order — NOT flipped bottom-to-top.
        assert_eq!(
            texts(&out),
            vec![
                "> live prompt",
                "a long human",
                "message wrapped",
                "old output",
                "",
            ],
            "wrapped human prompt must read top-to-bottom, not reversed"
        );
        // perm maps painted→grid for the hit-test; the wrapped rows ascend (1,2).
        assert_eq!(perm, vec![3, 1, 2, 0, 4]);
        assert_eq!((perm[1], perm[2]), (1, 2), "wrapped rows keep grid order");

        // A non-wrapped screen still fully reverses by logical line.
        let lines = vec![row("a"), row("b"), row("c")];
        let (out, perm) = invert_logical_read(lines, &[false, false, false], false);
        assert_eq!(texts(&out), vec!["c", "b", "a"]);
        assert_eq!(perm, vec![2, 1, 0]);
    }

    #[test]
    fn invert_logical_read_block_mode_keeps_agent_input_box_upright() {
        let row = |s: &str| (s.to_string(), Vec::<TextRun>::new());
        let texts =
            |l: &[(String, Vec<TextRun>)]| l.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>();

        // An agent pane: an OUTPUT message (rows 0-1), a blank, then the live INPUT
        // box (rows 3-5, a 3-row box the agent drew by cursor positioning — NOT
        // soft-wrapped), then a trailing blank. Block mode must keep the input box
        // UPRIGHT and on top (so typing reads top→bottom), with the older message
        // below it — never flipping a box's rows bottom-to-top.
        let lines = vec![
            row("agent: first line"),  // 0  output block
            row("agent: second line"), // 1
            row(""),                   // 2  separator
            row("> a long prompt"),    // 3  input box, line 1
            row("that I am typing"),   // 4  input box, line 2 (grows DOWN)
            row("right now"),          // 5  input box, line 3 (cursor)
            row(""),                   // 6  trailing blank
        ];
        // block mode ignores `wraps`.
        let (out, perm) = invert_logical_read(lines, &[], true);
        let t = texts(&out);
        // input box on top, IN ORDER (not reversed), then a blank, then the older
        // output message in order, then bottom padding.
        assert_eq!(
            &t[0..3],
            &["> a long prompt", "that I am typing", "right now"]
        );
        assert!(
            t[3].is_empty(),
            "a blank separates the reversed blocks for breathing room"
        );
        assert_eq!(&t[4..6], &["agent: first line", "agent: second line"]);
        // hit-test perm: painted rows 0-2 map to grid rows 3-5 (the input box).
        assert_eq!(&perm[0..3], &[3usize, 4, 5]);
    }

    #[test]
    fn invert_logical_read_block_mode_keeps_a_multistep_turn_in_order() {
        // §3a regression: an agent TURN whose reply blank-separates its steps
        // (Claude's shape) must NOT have its steps reversed. Group by the human-
        // prompt turn boundary, not by every blank line, so the reply reads
        // top→bottom while whole TURNS reverse (newest on top).
        let row = |s: &str| (s.to_string(), Vec::<TextRun>::new());
        let texts =
            |l: &[(String, Vec<TextRun>)]| l.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>();
        let lines = vec![
            row("> old question"),      // 0  turn 1: human
            row("\u{25cf} old answer"), // 1  turn 1: reply
            row(""),                    // 2
            row("> new question"),      // 3  turn 2: human
            row("\u{25cf} step one"),   // 4  turn 2: reply step 1
            row(""),                    // 5  internal blank — must NOT reorder steps
            row("\u{25cf} step two"),   // 6  turn 2: reply step 2
            row(""),                    // 7  internal blank
            row("\u{25cf} step three"), // 8  turn 2: reply step 3
        ];
        let (out, _perm) = invert_logical_read(lines, &[], true);
        let t = texts(&out);
        // Newest turn on top, its steps IN ORDER (one, two, three).
        assert_eq!(t[0], "> new question");
        assert_eq!(t[1], "\u{25cf} step one");
        assert_eq!(t[3], "\u{25cf} step two"); // t[2] is the internal blank
        assert_eq!(t[5], "\u{25cf} step three"); // t[4] is the internal blank
                                                 // Older turn sits BELOW the newest one, still top→bottom.
        let old_q = t.iter().position(|s| s == "> old question").unwrap();
        let old_a = t.iter().position(|s| s == "\u{25cf} old answer").unwrap();
        assert!(old_q < old_a, "older turn reads top→bottom");
        assert!(old_q > 5, "older turn sits below the newest turn");
    }

    #[test]
    fn paint_row_to_grid_row_inverts_the_paint_transform() {
        // Default un-anchored path (offset 0, not inverted) is the identity:
        // every painted row maps to the same grid row → byte-identical to before.
        for p in 0..6 {
            assert_eq!(
                paint_row_to_grid_row_impl(p, 6, 0, false),
                p,
                "identity in the default path"
            );
        }

        // Bottom-anchored with offset>0 (normal-mode + crawl): g = p - offset.
        // This is the latent pre-existing-bug fix — selection now accounts for
        // the shift instead of being off by `offset`.
        let rows = 4;
        let offset = 1; // content shifted DOWN by one (one blank row on top)
                        // painted row 0 is the blank pad → clamps to grid row 0
        assert_eq!(paint_row_to_grid_row_impl(0, rows, offset, false), 0);
        // painted rows 1..3 map back to grid rows 0..2
        assert_eq!(paint_row_to_grid_row_impl(1, rows, offset, false), 0);
        assert_eq!(paint_row_to_grid_row_impl(2, rows, offset, false), 1);
        assert_eq!(paint_row_to_grid_row_impl(3, rows, offset, false), 2);

        // Inverted, offset 0: g = (rows-1) - p — a pure top↔bottom flip, and it
        // round-trips (applying it twice returns the original row).
        let rows = 5;
        for p in 0..rows {
            let g = paint_row_to_grid_row_impl(p, rows, 0, true);
            assert_eq!(g, rows - 1 - p, "inverted offset-0 flips the row");
            assert_eq!(
                paint_row_to_grid_row_impl(g, rows, 0, true),
                p,
                "the flip is its own inverse"
            );
        }

        // Inverted with offset>0: g = (rows-1 - p) - offset. Reproduces the
        // example from `inverted_anchor_top_puts_the_prompt_on_top_…`:
        //   grid rows 0..3 = [ls, a b c, $ , <blank>], offset 1, painted (after
        //   reverse) = [$ , a b c, ls, <pad>] at indices 0..3.
        let rows = 4;
        let offset = 1;
        // painted index 0 ($ ) is grid row 2 ($ )
        assert_eq!(paint_row_to_grid_row_impl(0, rows, offset, true), 2);
        // painted index 1 (a b c) is grid row 1
        assert_eq!(paint_row_to_grid_row_impl(1, rows, offset, true), 1);
        // painted index 2 (ls) is grid row 0
        assert_eq!(paint_row_to_grid_row_impl(2, rows, offset, true), 0);
        // painted index 3 (the blank pad) underflows → clamps to grid row 0
        assert_eq!(paint_row_to_grid_row_impl(3, rows, offset, true), 0);
    }

    #[test]
    fn visual_selection_spans_fills_visually_contiguous_rows() {
        // #149: a drag from visual (row 1, col 5) into (row 3, col 2) selects the
        // anchor row from col 5 to the end, the whole middle row, and the last row
        // from the start to col 2 — i.e. crossing a section first highlights only
        // its TOP visual line, then fills down. NOT whole reversed blocks.
        let spans = visual_selection_spans((1, 5), (3, 2), 9, false);
        assert_eq!(spans, vec![(1, 5, 9), (2, 0, 9), (3, 0, 2)]);
        // Endpoint order is irrelevant — dragging up gives the identical span.
        assert_eq!(visual_selection_spans((3, 2), (1, 5), 9, false), spans);
    }

    #[test]
    fn visual_selection_spans_single_row_is_a_column_range() {
        assert_eq!(
            visual_selection_spans((2, 7), (2, 3), 20, false),
            vec![(2, 3, 7)]
        );
        // columns clamp to last_col so a span can't run off the row.
        assert_eq!(
            visual_selection_spans((2, 3), (2, 99), 9, false),
            vec![(2, 3, 9)]
        );
    }

    #[test]
    fn visual_selection_spans_block_is_rectangular() {
        // Block (alt-drag): every row clipped to the same column band, ordered.
        assert_eq!(
            visual_selection_spans((3, 8), (1, 2), 20, true),
            vec![(1, 2, 8), (2, 2, 8), (3, 2, 8)]
        );
    }

    #[test]
    fn invert_run_range_swaps_only_selected_cells() {
        let fg = gpui::hsla(0.1, 0.5, 0.5, 1.0);
        let bg = gpui::hsla(0.6, 0.5, 0.2, 1.0);
        let mk = |s: &str| TextRun {
            len: s.len(),
            font: gpui::font("monospace"),
            color: fg,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        // Row "ABCDE", one run, no background. Invert cols 1..=3 → those cells take
        // fg=default_bg, bg=old fg; cols 0 and 4 are untouched. Text is preserved.
        let mut row = ("ABCDE".to_string(), vec![mk("ABCDE")]);
        invert_run_range(&mut row, 1, 3, bg);
        assert_eq!(row.0, "ABCDE", "text content never changes");
        // Re-coalesced into [A][BCD][E]: untouched / inverted / untouched.
        assert_eq!(row.1.len(), 3);
        assert_eq!(row.1[0].len, 1); // "A" untouched
        assert_eq!(row.1[0].color, fg);
        assert_eq!(row.1[0].background_color, None);
        assert_eq!(row.1[1].len, 3); // "BCD" inverted
        assert_eq!(row.1[1].color, bg); // fg ← default_bg (cell had no bg)
        assert_eq!(row.1[1].background_color, Some(fg)); // bg ← old fg
        assert_eq!(row.1[2].len, 1); // "E" untouched
        assert_eq!(row.1[2].color, fg);
        // Columns, not letters: `日` stands in 1 and 2, and an accent is taken
        // with the letter it is on.
        let mut wide = ("a日e\u{301}z".to_string(), vec![mk("a日e\u{301}z")]);
        invert_run_range(&mut wide, 2, 3, bg);
        let lens: Vec<usize> = wide.1.iter().map(|r| r.len).collect();
        assert_eq!(lens, ["a".len(), "日e\u{301}".len(), "z".len()]);
        assert_eq!(wide.1[1].background_color, Some(fg));
        // A column range past the row end is a no-op (no panic, no change).
        let mut short = ("AB".to_string(), vec![mk("AB")]);
        invert_run_range(&mut short, 5, 9, bg);
        assert_eq!(short.1[0].color, fg);
    }

    #[test]
    fn resolve_path_expands_home_and_anchors_relatives() {
        // absolute passes through
        assert_eq!(
            resolve_path("/etc/hosts", None).as_deref(),
            Some("/etc/hosts")
        );
        // relative needs a cwd; without one it can't anchor
        assert_eq!(resolve_path("./x.md", None), None);
        assert_eq!(
            resolve_path("./x.md", Some("/home/user/proj")).as_deref(),
            Some("/home/user/proj/x.md")
        );
        // ~ expands against HOME
        let home = std::env::var("HOME").unwrap_or_default();
        if !home.is_empty() {
            assert_eq!(
                resolve_path("~/a.md", None).as_deref(),
                Some(format!("{home}/a.md").as_str())
            );
        }
    }

    #[test]
    fn a_prompt_seek_stops_when_a_key_is_pressed_or_the_mode_changes() {
        // Issue #322. Mutation: making seek_may_continue ignore either input
        // fails one of these.
        assert!(seek_may_continue(4, 4, true, true));
        assert!(!seek_may_continue(4, 5, true, true), "a key was pressed");
        assert!(
            !seek_may_continue(4, 4, true, false),
            "the program left mouse mode"
        );
        assert!(
            !seek_may_continue(4, 4, false, true),
            "the program entered mouse mode"
        );
    }

    /// Issue #901: one rule decides Claude for the window, the host and the
    /// resume line, and it reads the program, not any path that happens to
    /// contain `/claude`. Mutation: restoring `cmdline.contains("/claude")`
    /// fails the vim case.
    #[test]
    fn a_path_that_merely_mentions_claude_is_not_claude_code() {
        assert!(!runs_claude("vim", "vim /tmp/claude-probe/x.txt"));
        assert!(!runs_claude("vim", "vim /home/p/Work/claude-tools/x"));
        assert!(runs_claude(
            "node",
            "node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"
        ));
        assert!(runs_claude("node", "node /home/x/.local/bin/claude"));
        assert!(runs_claude("claude", ""));
        assert!(runs_claude("2.1.3", "claude --resume abc"));
        assert_ne!(
            PaneMode::classify("bash", "/bin/bash /tmp/claude-1000/x/bin/codex resume 0199"),
            PaneMode::Claude
        );
        assert_ne!(
            PaneMode::classify("vim", "vim /tmp/claude-probe/x.txt"),
            PaneMode::Claude
        );
    }

    /// The Codex half of #901, and the hole both halves shared: a file or folder
    /// an editor opens is not the program running. Mutations: restoring
    /// `cmdline.contains("/codex")` fails the first block, and letting
    /// [`programs`] read the second word of any command fails the second.
    #[test]
    fn a_path_that_merely_mentions_an_agent_is_not_that_agent() {
        for cmdline in [
            "vim /home/p/Work/codex-tools/x.rs",
            "less /home/p/.config/codex/config.toml",
            "tail -f /home/p/.local/share/codex/log",
        ] {
            let comm = cmdline.split(' ').next().unwrap();
            assert!(!runs_codex(comm, cmdline), "{cmdline}");
            assert_eq!(
                PaneMode::classify(comm, cmdline),
                PaneMode::Other(comm.into())
            );
        }
        assert!(!runs_codex("vim", "vim /home/p/Work/codex"));
        assert!(!runs_claude("vim", "vim /home/p/Work/claude"));
        assert!(!runs_claude("ls", "ls -la /home/p/.local/bin/claude"));

        // Every shape an agent is really started in still reads as one.
        for cmdline in [
            "codex resume 0199",
            "/home/p/.local/share/mise/installs/codex/latest/bin/codex",
            "/bin/bash /tmp/claude-1000/x/bin/codex resume 0199",
            "node --no-warnings /usr/lib/node_modules/@openai/codex/bin/codex.js",
            "npm exec @openai/codex",
            "/opt/codex-x86_64-unknown-linux-musl --model o3",
            "python3 /home/p/k/bin/codex",
        ] {
            assert!(runs_codex("", cmdline), "{cmdline}");
        }
        assert!(runs_claude("", "npm exec @anthropic-ai/claude-code"));
    }

    #[test]
    fn classify_recognises_the_phosphor_quartet() {
        assert_eq!(
            PaneMode::classify("claude", "claude --resume"),
            PaneMode::Claude
        );
        assert_eq!(
            PaneMode::classify("node", "node /home/x/.local/bin/claude"),
            PaneMode::Claude
        );
        assert_eq!(PaneMode::classify("codex", ""), PaneMode::Codex);
        for remote in ["ssh", "mosh-client", "et", "telnet"] {
            assert_eq!(PaneMode::classify(remote, ""), PaneMode::Remote);
        }
        for sh in ["bash", "zsh", "fish", "sh", "dash", "nu"] {
            assert_eq!(PaneMode::classify(sh, ""), PaneMode::Shell);
        }
        assert_eq!(
            PaneMode::classify("htop\n", ""),
            PaneMode::Other("htop".into())
        );
    }

    #[test]
    fn is_agent_includes_an_explicitly_configured_local_program() {
        assert!(PaneMode::Claude.is_agent());
        assert!(PaneMode::Codex.is_agent());
        assert!(!PaneMode::Shell.is_agent());
        assert!(!PaneMode::Remote.is_agent());
        assert!(!PaneMode::Other("vim".into()).is_agent());
        let local = PaneMode::Other(crate::launcher::LOCAL_AGENT_MODE.into());
        assert!(local.is_agent());
        assert!(!local.reads_transcript());
        assert_eq!(local.label(), "LOCAL");
        assert_eq!(local.at_a_prompt(), Some(false));
    }

    /// The prompt seek drives a full-screen agent by synthesising wheel notches,
    /// so the bytes must be exactly what a real wheel would have produced — and
    /// they must never be cursor keys, which agents read as history recall.
    #[test]
    fn a_synthetic_wheel_notch_is_a_mouse_report_not_a_cursor_key() {
        // SGR (1006): button 64 = wheel up, 65 = wheel down, at cell 1,2.
        assert_eq!(wheel_step_bytes(true, true), b"\x1b[<64;1;2M".to_vec());
        assert_eq!(wheel_step_bytes(false, true), b"\x1b[<65;1;2M".to_vec());
        // legacy X10: ESC [ M <32+button> <col+32> <row+32>
        assert_eq!(
            wheel_step_bytes(true, false),
            vec![0x1b, b'[', b'M', 96, 33, 34]
        );
        assert_eq!(
            wheel_step_bytes(false, false),
            vec![0x1b, b'[', b'M', 97, 33, 34]
        );
        for bytes in [
            wheel_step_bytes(true, true),
            wheel_step_bytes(false, true),
            wheel_step_bytes(true, false),
            wheel_step_bytes(false, false),
        ] {
            assert_ne!(bytes, b"\x1b[A".to_vec());
            assert_ne!(bytes, b"\x1b[B".to_vec());
        }
    }

    #[test]
    fn grid_pad_floors_then_scales_then_compensates_curvature() {
        // Flat + small → the 4px floor wins on both axes.
        assert_eq!(grid_pad(100.0, 100.0, 0.0, 0.0), (4.0, 4.0));
        // Flat + large → 2% of each axis (no overscan term).
        assert_eq!(grid_pad(1000.0, 800.0, 0.0, 0.0), (20.0, 16.0));
        // Curving a pane only ADDS inset (the prompt needs to clear the smear),
        // never removes it — and the inset tracks each axis independently.
        let (k1, k2) = crate::theme::warp_coeffs(crate::theme::WARP_DEFAULT);
        let (fx, fy) = grid_pad(1000.0, 800.0, 0.0, 0.0);
        let (cx, cy) = grid_pad(1000.0, 800.0, k1, k2);
        assert!(cx > fx && cy > fy, "house warp must widen the frame");
        // Symmetric source ⇒ the per-axis pad is purely a function of that axis
        // length (top==bottom, left==right framing reads even).
        let (sx, _) = grid_pad(640.0, 480.0, k1, k2);
        let (_, sy) = grid_pad(480.0, 640.0, k1, k2);
        assert!((sx - sy).abs() < 1e-3, "equal axis lengths ⇒ equal pad");
    }

    /// #88 regression guard: the click→cell hit-test is the EXACT inverse of the
    /// shader gather, including the bottom rows of a TALL pane (where the barrel
    /// bows hardest). We forward-map each cell's content centre to its screen
    /// position (the numerical inverse of `warp_screen_to_content`), then run the
    /// `viewport_cell` math on it and assert we recover the same (row, col). If
    /// this passes, any live drift is a PARAMETER mismatch (stale `warp_k`, a rect
    /// or cell-size disagreement), NOT the formula — so don't "fix" the formula.
    #[test]
    fn warp_hit_test_round_trips_even_at_the_bottom_of_a_tall_pane() {
        // forward map: content-norm (cx,cy) → screen-norm, inverting the radial
        // barrel scale r_c = r_s·(1 + k1·r_s² + k2·r_s⁴) by bisection.
        fn content_to_screen(cx: f32, cy: f32, k1: f32, k2: f32) -> (f32, f32) {
            let (dx, dy) = (cx - 0.5, cy - 0.5);
            let rc = (dx * dx + dy * dy).sqrt();
            if rc < 1e-9 {
                return (cx, cy);
            }
            let (mut lo, mut hi) = (0.0f32, 1.5f32);
            for _ in 0..80 {
                let m = 0.5 * (lo + hi);
                let f = m * (1.0 + k1 * m * m + k2 * m * m * m * m);
                if f < rc {
                    lo = m;
                } else {
                    hi = m;
                }
            }
            let rs = 0.5 * (lo + hi);
            let s = rs / rc;
            (0.5 + dx * s, 0.5 + dy * s)
        }
        let (k1, k2) = crate::theme::warp_coeffs(crate::theme::WARP_DEFAULT);
        // a deliberately TALL pane (the reported failure shape) + a square control.
        for &(bw, bh) in &[(420.0f32, 1400.0f32), (900.0, 520.0), (700.0, 700.0)] {
            let (cell_w, cell_h) = (9.0f32, 20.0f32);
            let (pad_x, pad_y) = grid_pad(bw, bh, k1, k2);
            let cols = (((bw - 2.0 * pad_x) / cell_w).floor() as usize).max(10);
            let rows = (((bh - 2.0 * pad_y) / cell_h).floor() as usize).max(3);
            for &row in &[0usize, rows / 2, rows - 2, rows - 1] {
                for &col in &[0usize, cols / 2, cols - 1] {
                    // where the renderer puts this cell's centre (content-norm)…
                    let cx = (pad_x + (col as f32 + 0.5) * cell_w) / bw;
                    let cy = (pad_y + (row as f32 + 0.5) * cell_h) / bh;
                    // …forward-warped to the screen pixel it's DISPLAYED at…
                    let (sx, sy) = content_to_screen(cx, cy, k1, k2);
                    // …then the viewport_cell math run on that screen pixel.
                    let (lx, ly) = warp_screen_to_content(sx, sy, k1, k2);
                    let rr = ((ly * bh - pad_y) / cell_h).max(0.0) as usize;
                    let cc = ((lx * bw - pad_x) / cell_w).max(0.0) as usize;
                    assert_eq!(
                        (rr.min(rows - 1), cc.min(cols - 1)),
                        (row, col),
                        "round-trip drift at pane {bw}x{bh} cell (r{row},c{col})"
                    );
                }
            }
        }
    }

    #[test]
    fn hue_fold_keeps_colours_inside_the_seed_arc() {
        // wrap01 stays in [0,1); signed_turn is the shortest signed distance.
        assert!((wrap01(1.25) - 0.25).abs() < 1e-6);
        assert!((wrap01(-0.25) - 0.75).abs() < 1e-6);
        assert!((signed_turn(0.9) - (-0.1)).abs() < 1e-6); // 0.9 turns ≈ -0.1
        assert!((signed_turn(0.1) - 0.1).abs() < 1e-6);

        // OnTheme fold (mirrors `shape`): the canonical terminal green lands
        // exactly on the seed, and the full wheel stays within ±ARC/2 of it.
        const ARC: f32 = 0.55;
        const GREEN: f32 = 1.0 / 3.0;
        let seed = 0.6_f32; // arbitrary seed hue
        let folded = |h: f32| wrap01(seed + signed_turn(h - GREEN) * ARC);
        assert!((folded(GREEN) - seed).abs() < 1e-6, "green pins to seed");
        for i in 0..360 {
            let h = i as f32 / 360.0;
            let d = signed_turn(folded(h) - seed).abs();
            assert!(d <= ARC / 2.0 + 1e-4, "hue {h} escaped the arc: {d}");
        }
    }

    #[test]
    fn default_foreground_is_the_text_colour_in_every_mode() {
        use crate::theme::ColorMode;
        // The collision fix: default-fg is the theme's text colour (the wheel's
        // `T` target) in EVERY mode — the mode axis governs program colour only,
        // so an explicit text colour reads in ansi/mono/theme alike.
        let mut th = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap();
        let fg = AnsiColor::Named(NamedColor::Foreground);
        for mode in [
            ColorMode::Default,
            ColorMode::Monochrome,
            ColorMode::OnTheme,
        ] {
            th.color_mode = mode;
            assert_eq!(ansi_to_hsla(fg, &th, th.text), th.text);
        }
        // a fresh `T` colour flows straight through, whatever the mode
        th.text = rgb(0xff8800).into();
        assert_eq!(ansi_to_hsla(fg, &th, th.text), th.text);
    }

    #[test]
    fn classify_line_tags_each_token_class() {
        // index a char by hand and assert its class
        let at = |line: &str, i: usize| classify_line(line)[i];
        let line = r#"git commit -m "fix 3" /etc/hosts # done"#;
        //            0123456789...
        assert_eq!(at(line, 0), Tok::Keyword); // "git"
        assert_eq!(at(line, 4), Tok::Word); // "commit"
        assert_eq!(at(line, 11), Tok::Flag); // "-m"
        let q = line.find('"').unwrap();
        assert_eq!(at(line, q), Tok::Str); // opening quote
        assert_eq!(at(line, line.find('3').unwrap()), Tok::Str); // inside the string
        assert_eq!(at(line, line.find("/etc").unwrap()), Tok::Path); // "/etc/hosts"
        assert_eq!(at(line, line.find('#').unwrap()), Tok::Comment); // to EOL
                                                                     // a bare number outside a string is a number; classification is 1:1
        let nums = classify_line("v = 1.5");
        assert_eq!(nums.len(), "v = 1.5".chars().count());
        assert_eq!(nums[2], Tok::Op); // '='
        assert_eq!(nums[4], Tok::Num); // '1'
    }

    #[test]
    fn grade_neutral_is_identity_and_channels_are_independent() {
        use crate::theme::{Grade, GradeKey};
        let c = Hsla {
            h: 0.33,
            s: 0.6,
            l: 0.5,
            a: 1.0,
        };
        // neutral grade leaves a colour untouched (the identity render path)
        let n = Grade::neutral();
        assert_eq!(graded(c, &n, Channel::Text), c);
        assert_eq!(graded(c, &n, Channel::Bg), c);

        // brightness lights the SCREEN: it raises the background channel, but must
        // NOT push text brighter (that bleaches the hue toward white — see
        // brightness_lights_the_screen_without_whitening_text). Below neutral it
        // still dims both.
        let mut up = Grade::neutral();
        up.set(GradeKey::Brightness, 0.75);
        assert!(
            graded(c, &up, Channel::Bg).l > c.l,
            "brightness lifts the screen"
        );
        assert!(
            graded(c, &up, Channel::Text).l <= c.l + 1e-6,
            "brightness must not brighten text toward white"
        );
        let mut down = Grade::neutral();
        down.set(GradeKey::Brightness, 0.25);
        assert!(graded(c, &down, Channel::Text).l < c.l);
        assert!(graded(c, &down, Channel::Bg).l < c.l);

        // colour = 0 desaturates to greyscale
        let mut grey = Grade::neutral();
        grey.set(GradeKey::Colour, 0.0);
        assert!(graded(c, &grey, Channel::Text).s.abs() < 1e-6);

        // text vs background are independent: the text slider moves fg only
        let mut text_only = Grade::neutral();
        text_only.set(GradeKey::Text, 0.8);
        assert!(
            graded(c, &text_only, Channel::Text).l > c.l,
            "text level lifts fg"
        );
        assert_eq!(
            graded(c, &text_only, Channel::Bg),
            c,
            "text level must not touch the background channel"
        );

        // contrast > 0.5 widens the spread around mid-grey (a bright cell brightens)
        let bright = Hsla { l: 0.7, ..c };
        let mut hi = Grade::neutral();
        hi.set(GradeKey::Contrast, 0.75);
        assert!(graded(bright, &hi, Channel::Text).l > bright.l);

        // results always stay in gamut
        let mut extreme = Grade::neutral();
        extreme.set(GradeKey::Brightness, 1.0);
        let g = graded(Hsla { l: 0.95, ..c }, &extreme, Channel::Text);
        assert!((0.0..=1.0).contains(&g.l) && (0.0..=1.0).contains(&g.s));
    }

    #[test]
    fn grade_coeffs_match_graded() {
        use crate::theme::{Grade, GradeKey};
        // `GradeCoeffs` is the per-frame fast path the paint loop uses; it MUST be
        // bit-for-bit identical to `graded`, the canonical per-cell reference.
        // Sweep neutral, the shipped house default, every paint channel pushed to
        // each extreme, a scale-only grade (non-neutral but identity math), and a
        // full mix — across a spread of colours and both channels — asserting
        // EXACT equality (no epsilon: same inputs ⇒ same `powf`/divisions ⇒ no ULP
        // drift). If this ever fails, the fast path diverged and must be fixed.
        let mut grades = vec![Grade::neutral(), Grade::default()];
        for key in [
            GradeKey::Brightness,
            GradeKey::Contrast,
            GradeKey::Colour,
            GradeKey::Text,
            GradeKey::Background,
            GradeKey::Gamma,
        ] {
            for v in [0.0_f32, 0.25, 0.75, 1.0] {
                let mut g = Grade::neutral();
                g.set(key, v);
                grades.push(g);
            }
        }
        // scale moves the `is_neutral` needle but not the paint math.
        let mut scale_only = Grade::neutral();
        scale_only.set(GradeKey::Scale, 1.3);
        grades.push(scale_only);
        // an all-channel mix
        let mut mix = Grade::neutral();
        mix.set(GradeKey::Brightness, 0.23);
        mix.set(GradeKey::Contrast, 0.77);
        mix.set(GradeKey::Colour, 0.41);
        mix.set(GradeKey::Text, 0.62);
        mix.set(GradeKey::Background, 0.18);
        mix.set(GradeKey::Gamma, 0.9);
        grades.push(mix);

        let colours = [
            Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.0,
                a: 1.0,
            },
            Hsla {
                h: 0.33,
                s: 1.0,
                l: 1.0,
                a: 1.0,
            },
            Hsla {
                h: 0.5,
                s: 0.5,
                l: 0.5,
                a: 0.8,
            },
            Hsla {
                h: 0.12,
                s: 0.9,
                l: 0.05,
                a: 1.0,
            },
            Hsla {
                h: 0.78,
                s: 0.3,
                l: 0.95,
                a: 0.5,
            },
            Hsla {
                h: 0.95,
                s: 0.66,
                l: 0.42,
                a: 1.0,
            },
        ];
        for g in &grades {
            let cc = GradeCoeffs::new(g);
            for &c in &colours {
                for ch in [Channel::Text, Channel::Bg] {
                    assert_eq!(
                        cc.apply(c, ch),
                        graded(c, g, ch),
                        "GradeCoeffs::apply must equal graded — grade {g:?}, colour {c:?}, {ch:?}"
                    );
                }
            }
        }
    }

    /// Every grade this project can express, for the palette tests below. The
    /// same sweep `grade_coeffs_match_graded` builds, kept in one place so the
    /// two paths through the grade are checked against the same inputs.
    fn every_grade() -> Vec<crate::theme::Grade> {
        use crate::theme::{Grade, GradeKey};
        let mut out = vec![Grade::neutral(), Grade::default()];
        for key in [
            GradeKey::Brightness,
            GradeKey::Contrast,
            GradeKey::Colour,
            GradeKey::Text,
            GradeKey::Background,
            GradeKey::Gamma,
        ] {
            for v in [0.0_f32, 0.25, 0.75, 1.0] {
                let mut g = Grade::neutral();
                g.set(key, v);
                out.push(g);
            }
        }
        let mut mix = Grade::neutral();
        mix.set(GradeKey::Brightness, 0.23);
        mix.set(GradeKey::Contrast, 0.77);
        mix.set(GradeKey::Colour, 0.41);
        mix.set(GradeKey::Text, 0.62);
        mix.set(GradeKey::Background, 0.18);
        mix.set(GradeKey::Gamma, 0.9);
        out.push(mix);
        out
    }

    /// The shipped palette, wearing one grade. The real house theme rather than
    /// a hand-built one, so the sweep runs over the colours a person actually
    /// sees — including the near-black and near-white ends, where the clamps in
    /// `graded` are reachable.
    fn themed(g: crate::theme::Grade) -> Theme {
        let mut th = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap();
        th.grade = g;
        th
    }

    /// The workbench wears the same grade the grid does.
    ///
    /// The two spend it by different routes and MUST agree: the grid grades
    /// each cell at paint time, the bench grades the palette once before a
    /// single element is built. The failure this pins is not a crash — it is
    /// one face of a pane looking graded and the other not, which a person
    /// reports as "the workbench ignores my settings" and which no existing
    /// test could see, because every one of them was about the grid.
    #[test]
    fn the_bench_palette_is_graded_exactly_as_a_cell_would_be() {
        for g in every_grade() {
            let th = themed(g);
            let out = graded_palette(&th);
            // Backgrounds take the Bg channel, where brightness may lift past
            // 1.0 because a dark field has headroom.
            for (name, got, src) in [("bg", out.bg, th.bg), ("surface", out.surface, th.surface)] {
                assert_eq!(got, graded(src, &g, Channel::Bg), "{name} under {g:?}");
            }
            // Everything else is ink, where brightness only ever dims — raising
            // L on text washes any hue toward white.
            for (name, got, src) in [
                ("text", out.text, th.text),
                ("accent", out.accent, th.accent),
                ("complement", out.complement, th.complement),
                ("human", out.human, th.human),
                ("faint", out.faint, th.faint),
                ("cursor", out.cursor, th.cursor),
            ] {
                assert_eq!(got, graded(src, &g, Channel::Text), "{name} under {g:?}");
            }
            for (i, (got, src)) in out.ansi.iter().zip(th.ansi.iter()).enumerate() {
                assert_eq!(
                    *got,
                    graded(*src, &g, Channel::Text),
                    "ansi[{i}] under {g:?}"
                );
            }
        }
    }

    /// A neutral grade changes nothing, bit for bit.
    ///
    /// The common case, and the one where a silent drift would be worst: a
    /// person who has never touched a slider must get the palette the theme's
    /// author chose, not a round-trip through six multiplications that lands
    /// one ULP away and slowly de-saturates the product.
    #[test]
    fn a_neutral_grade_leaves_the_palette_untouched() {
        let th = themed(crate::theme::Grade::neutral());
        let out = graded_palette(&th);
        assert_eq!(out.bg, th.bg);
        assert_eq!(out.surface, th.surface);
        assert_eq!(out.text, th.text);
        assert_eq!(out.accent, th.accent);
        assert_eq!(out.complement, th.complement);
        assert_eq!(out.human, th.human);
        assert_eq!(out.faint, th.faint);
        assert_eq!(out.cursor, th.cursor);
        assert_eq!(out.ansi, th.ansi);
    }

    /// The grade is spent exactly once, and the dials that are NOT paint
    /// grades survive being spent.
    ///
    /// Two failures in one test because they are two halves of one mistake.
    /// Grading twice would double every adjustment — a pane at −24 brightness
    /// would draw its bench at −48 — and it is reachable by one plausible edit:
    /// handing the graded palette to anything that grades. And zeroing the
    /// WHOLE grade to prevent that would take `text_size` with it, which the
    /// very next line of the render needs, so the bench would come out
    /// correctly coloured at the wrong size.
    #[test]
    fn the_colour_grade_is_spent_once_and_the_other_dials_survive() {
        let mut g = crate::theme::Grade::neutral();
        g.set(crate::theme::GradeKey::Brightness, 0.2);
        g.set(crate::theme::GradeKey::Contrast, 0.8);
        g.text_size = 1.51;
        g.scale = 1.3;
        g.warp = 0.4;

        let once = graded_palette(&themed(g));
        let twice = graded_palette(&once);
        assert_eq!(
            twice.text, once.text,
            "the colour grade was applied a second time"
        );
        assert_eq!(twice.bg, once.bg);

        // …and the dials that were never paint grades are still there to be
        // read by whoever asks next.
        assert_eq!(once.grade.text_size, 1.51, "the type gauge was spent too");
        assert_eq!(once.grade.scale, 1.3);
        assert_eq!(once.grade.warp, 0.4);
        // The colour half reports itself as spent, which is what makes the
        // second application a clone rather than a repeat of the arithmetic.
        // Note WHICH predicate: `is_neutral` is false here, because scale and
        // text_size are still set — and that is exactly the case that would
        // have sent an already-graded palette back round.
        assert!(once.grade.colour_is_neutral(), "the colour grade is spent");
        assert!(
            !once.grade.is_neutral(),
            "…while the pane is still, correctly, not neutral overall — if this \
             ever flips, the short-circuit above is being tested for the wrong \
             thing and the double-grade is reachable again"
        );
    }

    #[test]
    fn pane_registers_every_button_its_mouse_handler_branches_on() {
        // gpui hands a `on_mouse_down(button, ..)` listener only the events for
        // THAT button. So a branch inside the handler testing for a button the
        // element never registered is dead code with no compile error, no
        // warning and no failing test — it simply never runs, and it reads at
        // the call site exactly like code that does.
        //
        // That is not hypothetical: the pane's right-click copy/paste tray was
        // written, rendered and documented in the help modal, and never once
        // opened, because the root div bound `on_mouse_down` for Left alone.
        // The sticky note's pin landed in the same hole the day it was added.
        // The source is the only place the pairing is observable.
        let src = include_str!("pane.rs");
        let at = src
            .find("fn on_mouse_down(&mut self, ev: &MouseDownEvent")
            .expect("TerminalView::on_mouse_down");
        let end = src[at..].find("\n    fn ").expect("end of on_mouse_down");
        let body = &src[at..at + end];
        for button in ["Left", "Right", "Middle"] {
            if !body.contains(&format!("ev.button == MouseButton::{button}")) {
                continue;
            }
            assert!(
                src.contains(&format!(
                    ".on_mouse_down(MouseButton::{button}, cx.listener(Self::on_mouse_down))"
                )),
                "TerminalView::on_mouse_down branches on MouseButton::{button} but the \
                 root div never registers that button, so the branch can never run — \
                 register it beside the others in `render`"
            );
        }
    }

    // ── the floating document ───────────────────────────────────────────────

    /// Parker, at scale 1.6: the Alt chip's box sat on the line at the top of
    /// the pane and a little higher every row down, half a row off by the
    /// bottom. gpui draws each row at its height rounded to whole device
    /// pixels, and the box, the hit-test and the square's placement multiplied
    /// by the unrounded height. With the laid-out height, row N is where gpui
    /// puts it, all the way down.
    #[test]
    fn a_row_is_found_where_gpui_draws_it_at_any_scale() {
        // 20 × 0.7365 is Parker's pane text size on the 1.6 laptop panel.
        for &(cell, scale) in &[
            (20.0_f32 * 0.7365, 1.6_f32),
            (17.3, 1.6),
            (18.0, 1.6),
            (19.5, 1.25),
            (20.0, 1.0),
            (16.7, 2.0),
        ] {
            let drawn = (cell * scale - 0.5).ceil() / scale;
            let pitch = laid_out_length(cell, scale);
            for row in [0usize, 1, 10, 40, 60] {
                let at = row as f32 * drawn;
                assert!(
                    (row as f32 * pitch - at).abs() < 1e-3,
                    "cell {cell} at {scale}: row {row} is drawn at {at}, found at {}",
                    row as f32 * pitch
                );
            }
        }
        // The bug, in Parker's numbers: 14.73 at 1.6 is 23.57 device pixels,
        // drawn as 24, so by row 40 the unrounded arithmetic is 17.3 device
        // pixels (0.7 of a row) above the text, which is what he photographed.
        let (cell, scale) = (20.0_f32 * 0.7365, 1.6_f32);
        let drift = 40.0 * (laid_out_length(cell, scale) - cell) * scale;
        assert!(
            (drift - 17.28).abs() < 0.05,
            "the drift this fixes, in device pixels: {drift}"
        );
        // Ties go toward zero, as gpui's own rounding does.
        assert_eq!(laid_out_length(1.25, 2.0), 1.0);
        assert_eq!(laid_out_length(1.3, 2.0), 1.5);
    }

    /// `laid_out_length` copies gpui's rounding, because gpui keeps its own
    /// crate-private. If gpui ever rounds differently, rows drift from the
    /// arithmetic again with nothing failing, so this reads gpui's source and
    /// holds the copy to it.
    #[test]
    fn the_row_rounding_is_still_the_rule_gpui_lays_out_with() {
        let util = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../zed-upstream/crates/gpui/src/util.rs");
        let src = std::fs::read_to_string(&util).unwrap_or_else(|e| {
            panic!(
                "gpui's util.rs at {} is where the rule lives: {e}",
                util.display()
            )
        });
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let gpui = squash(&src);
        assert!(
            gpui.contains(&squash(
                "fn round_half_toward_zero(value: f32) -> f32 { (value.abs() - 0.5).ceil().copysign(value) }"
            )),
            "gpui's round_half_toward_zero changed: update laid_out_length to match"
        );
        assert!(
            gpui.contains(&squash(
                "fn round_to_device_pixel(logical: f32, scale_factor: f32) -> f32 { round_half_toward_zero(logical * scale_factor) }"
            )),
            "gpui's round_to_device_pixel changed: update laid_out_length to match"
        );
    }

    /// The grid's padding is rounded by gpui like every other authored length,
    /// so every place that turns a row into a position adds the drawn padding.
    /// Only `grid_pad_drawn` may call the raw `grid_pad`.
    #[test]
    fn the_grid_is_positioned_by_its_drawn_padding() {
        let code = live_code();
        let drawn_at = code.find("fn grid_pad_drawn(").expect("grid_pad_drawn");
        let drawn_end = drawn_at + code[drawn_at..].find("\n}\n").expect("its end");
        let outside = format!("{}{}", &code[..drawn_at], &code[drawn_end..]);
        let raw_calls =
            outside.matches("grid_pad(").count() - outside.matches("fn grid_pad(").count();
        assert_eq!(raw_calls, 0, "raw grid_pad called outside grid_pad_drawn");
        assert_eq!(laid_out_length(17.3, 1.6), 17.5);
        let (x, y) = grid_pad_drawn(1000.0, 800.0, 0.2, 0.05, 1.6);
        assert_eq!(
            ((x * 1.6).fract(), (y * 1.6).fract()),
            (0.0, 0.0),
            "whole device pixels"
        );
        let main = include_str!("main.rs");
        assert!(
            main.contains("crate::pane::laid_out_length(snap.cell_h * ms, window.scale_factor())"),
            "the FOCUS mirror counts rows at the height it draws them"
        );
    }

    #[test]
    fn the_pane_takes_the_laid_out_row_height_not_the_themes() {
        let code = live_code();
        let sync = code.split("fn sync_size(").nth(1).expect("sync_size");
        let sync = sync.split("\n    fn ").next().unwrap_or(sync);
        assert!(
            sync.contains("self.cell_h = laid_out_length(th.cell_h, self.scale)"),
            "cell_h must be the height gpui draws a row at"
        );
        assert!(
            sync.contains("self.scale = window.scale_factor()"),
            "the scale the hit-test snaps with is the window's"
        );
    }

    /// Notes typed into a square and not yet saved used to vanish when it was
    /// closed by anything but Escape: the ✕, `ctl doc close`, a link or an
    /// Alt+click that replaced its document, or a split of a file already
    /// split. Every one of those now asks the document first, so the rule is
    /// that nothing but the guarded entry point closes a square outright.
    #[test]
    fn a_square_holding_unsaved_notes_is_not_closed_by_any_deliberate_close() {
        let code = live_code();
        let calls: Vec<&str> = code
            .split("fn ")
            .filter(|body| body.contains(".close_float(") || body.contains("self.close_float("))
            .map(|body| body.split('(').next().unwrap_or(""))
            .collect();
        assert_eq!(
            calls,
            vec!["request_close_float"],
            "only request_close_float may close a square outright; found calls in {calls:?}"
        );
        let request = code
            .split("fn request_close_float(")
            .nth(1)
            .expect("request_close_float exists");
        let request = request.split("\n    }\n").next().unwrap_or(request);
        assert!(
            request.contains("guard_close("),
            "the guarded close must ask the document before it drops it"
        );
        let main = include_str!("main.rs");
        let main = &main[..main.find("\n#[cfg(test)]").unwrap_or(main.len())];
        assert!(
            !main.contains(".close_float("),
            "the workspace closes squares through request_close_float, never outright"
        );
    }

    /// The pane's own code, cut at the test module with comment lines dropped,
    /// so an assertion cannot pass on its own needle or on an explanation.
    ///
    /// Both files the pane's code lives in outside the bench: pane/doc.rs, the
    /// floating square and the Document face, then pane.rs. In that order so
    /// `render` is still the last method in the string.
    fn live_code() -> String {
        [include_str!("pane/doc.rs"), include_str!("pane.rs")]
            .iter()
            .map(|src| {
                src[..src.find("\n#[cfg(test)]").unwrap_or(src.len())]
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The chip arms over a document on a line that is not a command — the
    /// deliverable line in mockup 01 begins `Deliverable:` — and says it will
    /// open it. A command line still arms for a copy, a path inside a command
    /// line opens rather than copies, and prose with no document stays silent.
    #[test]
    fn the_alt_chip_offers_open_here_on_a_line_that_is_not_a_command() {
        use crate::docopen::{AltClick, DocKind, DocTarget};
        let doc = DocTarget {
            path: "/tmp/graphics-protocols.md".into(),
            kind: DocKind::Markdown,
        };
        let prose = "Deliverable: /tmp/graphics-protocols.md";
        let command = "cargo test -p terminal-delight --lib host";

        let hint = alt_hint(false, 5, Some((prose, 4, 6)), Some(doc.clone()))
            .expect("a document arms the chip on a prose line");
        assert_eq!(hint.does, AltClick::OpenHere(doc.clone()));
        assert_eq!(
            (hint.first_paint, hint.last_paint),
            (4, 6),
            "it frames the whole line"
        );

        let hint = alt_hint(false, 2, Some((command, 2, 2)), None).expect("a command copies");
        assert_eq!(hint.does, AltClick::Copy);
        assert_eq!(hint.text, command);

        let hint = alt_hint(false, 2, Some((command, 2, 2)), Some(doc.clone()))
            .expect("a path on a command line");
        assert_eq!(hint.does, AltClick::OpenHere(doc.clone()));

        assert_eq!(alt_hint(false, 5, Some((prose, 4, 6)), None), None);

        // The alt screen: a document still arms, framing only the pointer's
        // row; a line that reads as a command never does.
        let hint =
            alt_hint(true, 9, None, Some(doc.clone())).expect("a document on the alt screen");
        assert_eq!(
            (hint.first_paint, hint.last_paint, hint.does),
            (9, 9, AltClick::OpenHere(doc))
        );
        assert_eq!(alt_hint(true, 2, Some((command, 2, 2)), None), None);
    }

    /// The chip names what the click will do, and the flash after a copy says
    /// it happened — never after an open, which puts the square on screen.
    #[test]
    fn the_chip_says_open_here_over_a_document_and_copy_over_a_command() {
        use crate::docopen::{AltClick, DocKind, DocTarget};
        let en = crate::lang::Lang::En.strings();
        let open = AltClick::OpenHere(DocTarget {
            path: "/tmp/a.png".into(),
            kind: DocKind::Image,
        });
        assert_eq!(chip_label(&open, false, en), "◳ alt+click · open here");
        assert_eq!(chip_label(&open, true, en), "◳ alt+click · open here");
        assert_eq!(chip_label(&AltClick::Copy, false, en), "⎘ alt+click · copy");
        assert_eq!(chip_label(&AltClick::Copy, true, en), "✓ copied");
    }

    #[test]
    fn a_file_url_is_decoded_before_it_is_classified() {
        let path = reveal_target("file:///tmp/two%20words.md").expect("a local file URL");
        assert_eq!(path, "/tmp/two words.md");
        assert_eq!(
            crate::docopen::doc_kind_by_name(std::path::Path::new(&path)),
            Some(crate::docopen::DocKind::Markdown)
        );
        assert_eq!(reveal_target("https://example.com/a.png"), None);
    }

    /// Alt+click on a path did nothing in one agent pane and worked in the
    /// next, and nobody could see why: the grid's hit-test printed under
    /// `TD_HITDEBUG`, the document path of the same click printed nothing. So
    /// the click table's branch prints one `[doc-hit]` line under the same
    /// variable — the cell, the alternate screen and mouse reporting, what
    /// `link_under` found, what `document_of` made of it, and the intent
    /// chosen — after the table decides and before anything acts. Every early
    /// return that can take a left press before the table says so too.
    #[test]
    fn a_modified_click_says_what_the_click_table_decided() {
        let code = live_code();
        let body = method_body(&code, "fn on_mouse_down(&mut self, ev: &MouseDownEvent");
        let decide = body
            .find("docopen::click_intent(")
            .expect("the click table");
        let act = body.find("let took = match intent").expect("the act");
        let branch = &body[decide..act];
        let gate = branch
            .find("std::env::var_os(\"TD_HITDEBUG\").is_some()")
            .expect("the click table's branch traces under TD_HITDEBUG");
        let line = branch[gate..]
            .find("\"[doc-hit] ")
            .expect("and the line it prints is a [doc-hit] line");
        for says in [
            "cell=(r{row},c{col})",
            "TermMode::ALT_SCREEN",
            "TermMode::MOUSE_MODE",
            "link={:?}",
            "doc={doc_seen}",
            "intent={intent:?}",
        ] {
            assert!(
                branch[gate + line..].contains(says),
                "the [doc-hit] line says {says}"
            );
        }
        for (taken, why) in [
            (
                "if self.doc_face_press(ev, window, cx) {",
                "the document face",
            ),
            ("= self.float_hit(ev.position) {", "the floating square"),
            ("self.sticky_click(ev.position, cx) {", "the sticky note"),
        ] {
            let at = body.find(taken).unwrap_or_else(|| panic!("{taken}"));
            let ret = at + body[at..].find("return;").expect("an early return");
            assert!(
                body[at..ret].contains(&format!("Self::trace_press_taken(\"{why}\", ev)")),
                "a press {why} takes before the click table says so under TD_HITDEBUG"
            );
        }
        let trace = method_body(&code, "fn trace_press_taken(");
        assert!(trace.contains("std::env::var_os(\"TD_HITDEBUG\").is_some()"));
        assert!(trace.contains("\"[doc-hit] taken by {branch}"));
    }

    /// A held square owns the pointer: its move is taken before the grid's
    /// selection drag, and its release before the bench's. A scan because
    /// neither order shows today — a press on the square starts no selection,
    /// and the bench lets nothing go on the terminal face — and each becomes a
    /// bug the day that stops being true. Letting go outside the pane is
    /// driven for real, in
    /// `behaviour::a_square_let_go_outside_the_pane_does_not_follow_the_next_drag`.
    #[test]
    fn a_held_square_takes_its_move_and_its_release_first() {
        let code = production_source();
        let up = method_body(&code, "fn on_mouse_up(");
        let end = up
            .find("self.float_drag_end(cx)")
            .expect("on_mouse_up ends a float drag");
        let bench = up.find("self.bench_release_at(").expect("bench release");
        assert!(end < bench, "the square's release comes first");
        let mv = method_body(&code, "fn on_mouse_move(");
        let drag = mv
            .find("self.float_drag_move(ev, cx)")
            .expect("on_mouse_move drags the square");
        let select = mv
            .find(".update_selection(point, side)")
            .expect("the grid's selection drag");
        assert!(drag < select, "the square's drag comes before the grid's");
    }

    /// Every light `on_mouse_move` sets has a way out in `pointer_left`, and
    /// the hook that calls it is the root's last child, so no hitbox in the
    /// pane lies above it. Both are about code not written yet — a new light,
    /// a new child — which is why they stay a scan. What leaving the pane
    /// does is driven for real, in
    /// `behaviour::leaving_the_pane_puts_out_the_control_the_pointer_lit`
    /// (issues 724 and 743).
    #[test]
    fn every_light_the_pointer_sets_has_a_way_out() {
        let code = production_source();
        let lights: [(&str, &[&str]); 4] = [
            (
                "self.bench_hover(",
                &[
                    "self.wb_hover.take()",
                    "&mut self.wb_drop",
                    "&mut self.wb_pointer",
                ],
            ),
            ("self.float_hover(", &["float.hover.take()"]),
            ("self.doc_hover(", &["v.hover(None, cx)"]),
            ("self.sticky_hover(", &["self.note_hover.take()"]),
        ];
        let mv = method_body(&code, "fn on_mouse_move(");
        assert_eq!(
            mv.matches("_hover(").count(),
            lights.len(),
            "on_mouse_move sets a light this test does not know how to put out: {mv}"
        );
        let left = method_body(&code, "fn pointer_left(");
        for (set, outs) in lights {
            assert!(mv.contains(set), "on_mouse_move no longer calls {set}");
            for out in outs {
                assert!(
                    left.contains(out),
                    "pointer_left misses {out}, lit by {set}"
                );
            }
        }
        let render = code
            .find("fn render(&mut self, window: &mut Window, cx: &mut Context<Self>)")
            .expect("render");
        let render = &code[render..];
        let hook_at = render
            .find(".child(self.pointer_leave_hook(")
            .expect("the root draws the hook");
        assert!(
            !render[hook_at + 1..].contains(".child"),
            "a child drawn after the hook can cover it"
        );
    }

    /// The wheel finds the square through the glass's inverse, as a press
    /// does. The harness drives a flat pane, where the flat box and the
    /// un-bent one agree, so this one line stays a scan; what the wheel does
    /// over the square is driven for real, in
    /// `behaviour::the_wheel_over_the_square_moves_its_document_and_nothing_else`.
    #[test]
    fn the_wheel_finds_the_square_through_the_glass() {
        let code = production_source();
        let doc_wheel = method_body(&code, "fn doc_wheel(");
        assert!(doc_wheel.contains("self.float_hit(ev.position)"), "un-bent");
    }

    // ── the Document face ───────────────────────────────────────────────────

    /// A key on the Document face is never declined: declining hands it to
    /// the window, which is not the document's. And the view is asked before
    /// the face's own keys, so Escape puts away a brief's dialog before
    /// anything else hears it. Both stay a scan — a lone pane has no window to
    /// decline to, and the fake page engine draws no dialog. That nothing
    /// typed or pasted there reaches the shell is driven for real, in
    /// `behaviour::the_document_face_swallows_typing_and_pasting`.
    #[test]
    fn the_document_face_never_declines_a_key_and_asks_its_view_first() {
        let code = production_source();
        let doc_key = method_body(&code, "fn doc_key(");
        assert!(!doc_key.contains("Handled::Declined"), "{doc_key}");
        let first = doc_key
            .find("v.key(ks, cx)")
            .expect("the face asks the view");
        let face = doc_key
            .find("doc_face_key(")
            .expect("then the face's own keys");
        assert!(first < face);
    }

    /// A press on the Document face is un-bent through the tube before the
    /// view sees it, and a held document's move is taken before the grid's
    /// selection drag. A scan because the harness drives a flat pane, and a
    /// press on the face starts no selection for the order to matter to.
    /// Where the press goes is driven for real, in
    /// `behaviour::a_press_or_a_drop_on_the_document_face_never_reaches_the_grid`.
    #[test]
    fn a_press_on_the_document_face_is_un_bent_and_held_first() {
        let code = production_source();
        let press = method_body(&code, "fn doc_face_press(");
        assert!(press.contains("self.doc_face_local(ev.position)"));
        let local = method_body(&code, "fn doc_face_local(");
        assert!(local.contains("crate::workbench::unwarp("));
        let mv = method_body(&code, "fn on_mouse_move(");
        let held = mv.find("self.doc_face_drag_move(ev, cx)").expect("drag");
        let select = mv
            .find(".update_selection(point, side)")
            .expect("the grid's selection drag");
        assert!(held < select);
    }

    /// Only `show_document` puts a pane on its Document face, where the
    /// document and the face are set together — a rule about every future
    /// caller, so a scan. That the face comes only with a document is driven
    /// for real, in `behaviour::the_document_face_comes_only_with_a_document`.
    #[test]
    fn only_show_document_puts_a_pane_on_its_document_face() {
        let code = production_source();
        assert_eq!(
            code.matches("set_face(crate::workbench::Face::Document)")
                .count(),
            1,
            "only show_document puts a pane on its Document face"
        );
        let show = method_body(&code, "pub(crate) fn show_document(");
        assert!(show.contains("self.bench.set_face(crate::workbench::Face::Document)"));
    }

    /// The right-click menu's link rows come from the same table the tests
    /// hold, so a row appears exactly where it does something.
    #[test]
    fn the_link_menu_rows_come_from_the_table() {
        let code = live_code();
        assert!(code
            .contains("crate::docopen::link_menu(doc.is_some(), side.is_some(), item.is_some())"));
        for row in [
            "s.m_open_here",
            "s.m_open_beside",
            "s.m_open_desktop",
            "s.m_reveal",
            "s.m_copy_link",
        ] {
            assert!(code.contains(row), "the menu draws {row}");
        }
        assert!(
            !code.contains("\"Open link  ↗\""),
            "the old literal row is gone"
        );
    }

    /// The square is a child of the screen, after the note and before the
    /// glass: inside the warp tube so it bends with everything else on it, and
    /// never over the header, where the barrel pass straightens nothing.
    #[test]
    fn the_float_is_drawn_inside_the_screen_after_the_note() {
        let code = live_code();
        let note = code.find(".children(note_el)").expect("note_el");
        let float = code.find(".children(float_el)").expect("float_el is drawn");
        let glass = code.find("crt::glass(").expect("the glass");
        assert!(
            note < float && float < glass,
            "note, then the square, then the glass"
        );
        assert!(
            code.contains("float_shadows(th.accent, th.grade.phosphor)"),
            "the square wears the hyperglow every floating surface wears"
        );
    }

    /// This file's production source, cut at the test module, with comment
    /// lines dropped and every run of whitespace squashed to one space — so a
    /// scan can neither satisfy itself with its own needle nor be passed by
    /// the prose explaining the line it looks for, and rustfmt moving a call
    /// onto two lines does not hide it.
    ///
    /// pane/doc.rs is read too, first, for the reason [`live_code`] gives.
    fn production_source() -> String {
        [include_str!("pane/doc.rs"), include_str!("pane.rs")]
            .iter()
            .map(|src| {
                src[..src.find("\n#[cfg(test)]").unwrap_or(src.len())]
                    .lines()
                    .map(|l| l.split("//").next().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect::<Vec<_>>()
            .join("\n")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The chip a refused click puts up is drawn after the square, so a link in
    /// the square that prompted it cannot hide it (issue 733). Paint order,
    /// which nothing a test can press observes, so a scan; the saying itself —
    /// where, what, and which timer takes it down — is driven for real, in
    /// `behaviour::an_html_file_nothing_can_draw_goes_to_the_desktop_and_says_why`.
    #[test]
    fn the_refusal_chip_is_drawn_over_the_square() {
        let code = production_source();
        let render = code
            .find("fn render(&mut self, window: &mut Window, cx: &mut Context<Self>)")
            .expect("render");
        let render = &code[render..];
        let square = render.find(".children(float_el)").expect("the square");
        let said = render
            .find(".children(said_el)")
            .expect("the chip is drawn");
        assert!(square < said, "the chip is drawn over the square");
    }

    /// One method's body out of [`production_source`], up to the next method.
    /// The bench opens documents in TD, the way the grid does. Parker,
    /// 2026-09-25: a click on an artifact in the bench's column *"wipes the
    /// screen (which it shouldn't)"*, and Alt/Ctrl+Alt+click had to reach the
    /// bench *"like it is in the terminal side"*.
    ///
    /// Four facts, each of which the old code broke:
    /// - the square is drawn, hit and closed on the bench face as well;
    /// - a press over the square is asked before the bench takes every press
    ///   on its face, or a square over the bench could never be clicked;
    /// - a rail click on an artifact goes through `open_float`, never the
    ///   desktop-then-`close_card` road that blanked the bench;
    /// - a modified press on the bench is decided by the grid's own table.
    #[test]
    fn the_bench_opens_documents_in_td_and_keeps_its_card() {
        use crate::workbench::Face;
        assert!(float_shows_on(Face::Terminal));
        assert!(
            float_shows_on(Face::Workbench),
            "the square floats over the bench"
        );
        assert!(
            !float_shows_on(Face::Document),
            "a document face is a document already"
        );

        let code = live_code();
        let down = method_body(&code, "fn on_mouse_down(");
        let square = down
            .find("self.float_hit(ev.position)")
            .expect("the square is asked");
        let bench = down
            .find("self.bench_press_at(")
            .expect("the bench is asked");
        assert!(square < bench, "the square over the bench is asked first");
        let modified = down
            .find("self.bench_doc_click(")
            .expect("modified bench press");
        assert!(
            modified < bench,
            "a modified press is decided before a plain one"
        );
        for gate in ["fn float_hit(", "fn float_el("] {
            let body = method_body(&code, gate);
            assert!(
                body.contains("float_shows_on("),
                "{gate} gates on the shared rule"
            );
        }

        let bench_src: String = include_str!("pane/bench.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let open = method_body(&bench_src, "pub fn bench_open(");
        assert!(
            !open.contains("close_card"),
            "a click must not empty the bench: {open}"
        );
        assert!(open.contains("self.bench_open_href("), "{open}");
        let href = method_body(&bench_src, "fn bench_open_href(");
        assert!(
            href.contains("self.open_to_read(target, None, cx)"),
            "{href}"
        );
        let click = method_body(&bench_src, "pub(super) fn bench_doc_click(");
        assert!(click.contains("crate::docopen::click_intent("), "{click}");
        assert!(
            click.contains("self.request_beside("),
            "Ctrl+Alt opens beside: {click}"
        );
        assert!(
            bench_src.contains("Dispatch::Open(href) => self.bench_open_href(&href, cx)"),
            "the card's own open button takes the same road"
        );
    }

    /// A link written in bench text is found at the byte gpui's layout
    /// answers with, past any multi-byte glyph ahead of it.
    #[test]
    fn a_link_in_bench_text_is_found_at_a_layout_byte_offset() {
        let text = "\u{25f3} Target: file:///home/parker/Work/r/brief.html \u{2192} served";
        let at = text.find("brief").unwrap();
        match run_link(text, at) {
            Some(Link::Url(u)) => assert_eq!(u, "file:///home/parker/Work/r/brief.html"),
            other => panic!("{other:?}"),
        }
        // On the colon just before the link, which is a word and not a link.
        // Two bytes of the glyph ahead of it are what a character-for-byte
        // mix-up would add, and that would land on the link's first letter.
        assert!(run_link(text, text.find("Target:").unwrap() + 6).is_none());
        // Inside a multi-byte glyph is not a character boundary.
        assert!(run_link(text, 1).is_none());
        // A path, as a response's Links table writes it.
        let row = "  \u{2022} /home/parker/Work/reports/notes.md \u{2014} the notes";
        match run_link(row, row.find("notes.md").unwrap()) {
            Some(Link::Path(p)) => assert_eq!(p, "/home/parker/Work/reports/notes.md"),
            other => panic!("{other:?}"),
        }
    }

    /// The bench's modified press looks for a link in the text FIRST, maps a
    /// loopback copy of the card's own file to that file, and only then falls
    /// back to the artifact under the pointer. And its Alt chip is asked only
    /// under a bare Alt, and drawn only on the bench.
    #[test]
    fn a_link_anywhere_on_the_bench_answers_alt_and_ctrl_alt() {
        let bench_src: String = include_str!("pane/bench.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        // The ORDER is `bench_press_pick`'s, tested by what it does in
        // bench.rs; here only that the resolver feeds it the text under the
        // pointer.
        let press = method_body(&bench_src, "fn bench_press_link(");
        assert!(press.contains("self.bench_link_under(flat)"), "{press}");
        assert!(press.contains("bench_press_pick("), "{press}");
        let click = method_body(&bench_src, "pub(super) fn bench_doc_click(");
        assert!(
            click.contains("self.bench_press_link(at, landed)"),
            "{click}"
        );
        let hint = method_body(&bench_src, "pub(super) fn bench_alt_hint(");
        assert!(
            hint.contains("self.document_of(&link)?"),
            "only a document gets the chip"
        );

        let code = live_code();
        let mv = method_body(&code, "fn on_mouse_move(");
        assert!(mv.contains("ev.modifiers.alt && !ev.modifiers.control && !ev.modifiers.platform"));
        assert!(mv.contains("bare_alt.then(|| self.bench_alt_hint(ev.position))"));
        assert!(
            code.contains(".filter(|_| on_bench)"),
            "the chip is the bench's alone"
        );
        assert!(code.contains(".children(bench_hint_el)"));
    }

    /// A function's body in the pane's live code, from its signature to the
    /// first line that closes a method.
    fn method(code: &str, sig: &str) -> String {
        let at = code.find(sig).unwrap_or_else(|| panic!("{sig}"));
        let end = code[at..].find("\n    }\n").unwrap_or(code.len() - at);
        code[at..at + end].to_string()
    }

    fn method_body(code: &str, signature: &str) -> String {
        let at = code
            .find(signature)
            .unwrap_or_else(|| panic!("{signature}"));
        let rest = &code[at + signature.len()..];
        let end = rest.find(" fn ").unwrap_or(rest.len());
        rest[..end].to_string()
    }

    /// A pane's screen updates and its effects ticks ask for a frame through
    /// `repaint`, which waits while the pane is not shown, and the clock
    /// flushes what waited (#964). The workspace reads every pane while it
    /// draws, so one stray `cx.notify()` on these paths repaints the whole
    /// window for a tab nobody is looking at — at the rate a spinner prints.
    ///
    /// Mutation-tested: `cx.notify()` back in the Wakeup arm fails this.
    #[test]
    fn hidden_panes_stream_their_updates_through_repaint() {
        let src = include_str!("pane.rs");
        let code = &src[..src.find("\n#[cfg(test)]\nmod tests").unwrap_or(src.len())];
        let at = code.find("TermEvent::Wakeup => {").expect("the Wakeup arm");
        let arm = &code[at..at + code[at..].find("\n            }\n").expect("end of arm")];
        assert!(arm.contains("self.repaint(cx)"), "{arm}");
        assert!(
            !arm.contains("cx.notify()"),
            "screen updates notify directly: {arm}"
        );
        let clock = &code[code.find("// per-pane effects clock").expect("the clock")..];
        let clock = &clock[..clock.find(".detach();").expect("end of clock")];
        assert!(clock.contains("view.repaint(cx)") && clock.contains("view.flush_offscreen(cx)"));
        assert!(
            clock.contains("view.shown.load("),
            "a hidden pane ticks at frame rate"
        );
        assert!(
            clock.contains("housekeeping::HIDDEN_INTERVAL"),
            "a hidden pane's screen checks run as often as a shown pane's"
        );
        assert_eq!(housekeeping::HIDDEN_INTERVAL, Duration::from_secs(1));
        assert_eq!(OFFSCREEN_REFRESH, Duration::from_secs(5));
        // And the screen those checks read is copied once per change, not
        // once per reader: the copy was 30% of the main thread under perf.
        let rows = method(code, "fn live_rows(&self)");
        assert!(rows.contains("live_rows_memo") && rows.contains("content_generation"));
        // A shown pane's output is capped at one frame per OUTPUT_FRAME_GAP,
        // with what arrives inside the gap drawn when it ends; the echo of a
        // keystroke is not (the window redraws whole, so an uncapped stream
        // asked for every frame the panel could show).
        let repaint = method(code, "pub(crate) fn repaint(");
        assert!(
            repaint.contains("frame_ask(") && repaint.contains("frame_pending"),
            "a shown pane's output asks for every frame: {repaint}"
        );
        assert!(arm.contains("typed.is_some()") && arm.contains("self.frame_now(cx)"));
        assert_eq!(OUTPUT_FRAME_GAP, Duration::from_millis(33));
    }

    /// The cap itself: one frame per gap, the rest booked for the gap's end,
    /// and never two bookings for one gap.
    ///
    /// Mutation-tested: `>=` turned to `>` in `frame_ask` fails the boundary
    /// case, and returning `Now` always fails the rest.
    #[test]
    fn a_shown_panes_output_asks_for_at_most_one_frame_per_gap() {
        let ms = Duration::from_millis;
        assert_eq!(frame_ask(ms(40), false), FrameAsk::Now);
        assert_eq!(frame_ask(OUTPUT_FRAME_GAP, true), FrameAsk::Now);
        assert_eq!(frame_ask(ms(10), false), FrameAsk::After(ms(23)));
        assert_eq!(frame_ask(ms(10), true), FrameAsk::AlreadyScheduled);
        assert_eq!(frame_ask(ms(0), false), FrameAsk::After(OUTPUT_FRAME_GAP));
        let main = include_str!("main.rs");
        let render = &main[main.find("impl Render for Workspace").expect("render")..];
        assert!(
            render[..2000].contains("self.mark_shown_panes(window, cx);"),
            "nothing tells the panes which tab is on screen"
        );
    }

    /// What a program asking for a colour is told is the colour the pane
    /// draws: Codex asks for the foreground and background as it starts, and
    /// Neovim for the background to pick light or dark. A dimmed pane reports
    /// the dimmer background it is actually drawn on, and a palette entry is
    /// the one cells are drawn from, shaped by the pane's colour mode.
    #[test]
    fn a_colour_question_is_answered_with_the_colour_the_pane_draws() {
        use crate::theme::{Grade, GradeKey};
        let (fg, bg, cursor) = (
            NamedColor::Foreground as usize,
            NamedColor::Background as usize,
            NamedColor::Cursor as usize,
        );
        let th = themed(Grade::neutral());
        assert_eq!(asked_colour(bg, &th), Some(th.bg));
        assert_eq!(asked_colour(fg, &th), Some(th.text));
        assert_eq!(asked_colour(cursor, &th), Some(th.cursor));
        for i in [0_u8, 1, 9, 15, 16, 196, 231, 232, 255] {
            assert_eq!(
                asked_colour(i as usize, &th),
                Some(shape(idx_color(i), &th)),
                "palette entry {i}"
            );
        }
        assert_eq!(asked_colour(NamedColor::DimBlack as usize, &th), None);

        let mut dim = Grade::neutral();
        dim.set(GradeKey::Brightness, 0.25);
        let th = themed(dim);
        let drawn = graded(th.bg, &dim, Channel::Bg);
        assert_ne!(drawn, th.bg, "the grade must move the background");
        assert_eq!(asked_colour(bg, &th), Some(drawn));

        let white = rgb8(gpui::hsla(0.0, 0.0, 1.0, 1.0));
        assert_eq!((white.r, white.g, white.b), (255, 255, 255));
        let black = rgb8(gpui::hsla(0.3, 0.8, 0.0, 1.0));
        assert_eq!((black.r, black.g, black.b), (0, 0, 0));
    }

    /// A row of cells as a terminal stores `text`, `cols` wide: each wide
    /// character followed by its spacer, blanks to the end.
    fn typed_row(text: &str, cols: usize) -> Vec<crate::vt::Cell> {
        let mut row = Vec::new();
        for ch in text.chars() {
            let mut cell = crate::vt::Cell::default();
            cell.c = ch;
            let wide = ch == '日' || ch == '本';
            if wide {
                cell.flags = Flags::WIDE_CHAR;
            }
            row.push(cell);
            if wide {
                let mut spacer = crate::vt::Cell::default();
                spacer.flags = Flags::WIDE_CHAR_SPACER;
                row.push(spacer);
            }
        }
        row.resize(cols, crate::vt::Cell::default());
        row
    }

    /// `n` lefts (or rights, when `n` is negative), then `erase` DELs.
    fn walk_then_rub(n: isize, erase: usize) -> Vec<u8> {
        let arrow: &[u8] = if n >= 0 { b"\x1b[D" } else { b"\x1b[C" };
        let mut keys = arrow.repeat(n.unsigned_abs());
        keys.resize(keys.len() + erase, 0x7f);
        keys
    }

    /// The selection on the line being typed is erased as a person would by
    /// hand: the caret walked to just past it, a Backspace per character.
    #[test]
    fn erase_run_keys_walk_the_caret_past_the_run_then_rub_it_out() {
        // "world" is cells 8..=12, "foo" 14..=16, the caret at 17.
        let row = typed_row("$ hello world foo", 40);
        // "world", caret at the end of the line: 4 lefts over " foo", 5 DELs.
        assert_eq!(
            erase_run_keys(&row, 8, 12, 17, false),
            Some(walk_then_rub(4, 5))
        );
        // The same run with the caret before it walks right instead.
        assert_eq!(
            erase_run_keys(&row, 8, 12, 2, false),
            Some(walk_then_rub(-11, 5))
        );
        // Ending at the caret, nothing to walk.
        assert_eq!(
            erase_run_keys(&row, 14, 16, 17, false),
            Some(walk_then_rub(0, 3))
        );
        // The caret inside the run walks to its far end.
        assert_eq!(
            erase_run_keys(&row, 8, 12, 10, false),
            Some(walk_then_rub(-3, 5))
        );
        // An app that asked for application cursor keys gets SS3 arrows.
        let mut ss3 = b"\x1bOD".repeat(4);
        ss3.resize(ss3.len() + 5, 0x7f);
        assert_eq!(erase_run_keys(&row, 8, 12, 17, true), Some(ss3));
    }

    /// Ctrl+Shift+Left at the end of a line selects the word AND the blank cell
    /// the caret sits on. That blank is not text: counting it would rub out the
    /// space before the word too.
    #[test]
    fn a_blank_past_the_end_of_the_text_is_not_erased() {
        let row = typed_row("$ hello world foo", 40);
        assert_eq!(
            erase_run_keys(&row, 14, 17, 17, false),
            Some(walk_then_rub(0, 3))
        );
        // A mouse sweep far past the end takes only what was typed.
        assert_eq!(
            erase_run_keys(&row, 14, 35, 17, false),
            Some(walk_then_rub(0, 3))
        );
        // Nothing but blanks is nothing to erase.
        assert_eq!(erase_run_keys(&row, 20, 30, 17, false), None);
        // A typed trailing space LEFT of the caret is text, and goes.
        let spaced = typed_row("$ foo  ", 40);
        assert_eq!(
            erase_run_keys(&spaced, 5, 6, 7, false),
            Some(walk_then_rub(0, 2))
        );
    }

    /// A wide character is two cells and one character, to walk over and to
    /// rub out.
    #[test]
    fn a_wide_character_is_one_key_not_two() {
        // `$`, a space, 日 and its spacer, 本 and its spacer, `x`: cells 0..=6.
        let row = typed_row("$ 日本x", 20);
        // "日本" is cells 2..=5; the caret past "x" walks over x alone.
        assert_eq!(
            erase_run_keys(&row, 2, 5, 7, false),
            Some(walk_then_rub(1, 2))
        );
    }

    /// A tab hotkey the window holds never reaches the terminal as bytes,
    /// and one it does not hold is the program's ESC-prefixed key as ever.
    /// `key_char` supplied, as gpui fills it at runtime: without it the alt
    /// arm returns `None` for every key and this would pass for nothing.
    #[test]
    fn a_held_tab_hotkey_is_never_written_to_the_terminal() {
        let alt = |c: &str, shift: bool| {
            let mut k = Keystroke::parse(&if shift {
                format!("alt-shift-{c}")
            } else {
                format!("alt-{c}")
            })
            .unwrap();
            k.key_char = Some(if shift {
                c.to_uppercase()
            } else {
                c.to_string()
            });
            keystroke_bytes(&k, false)
        };
        crate::keylayer::hold_tab_keys(crate::keylayer::TabKeys::default());
        assert_eq!(
            alt("3", false),
            Some(b"\x1b3".to_vec()),
            "unheld: readline's"
        );
        assert_eq!(
            alt("m", true),
            Some(b"\x1bM".to_vec()),
            "unpinned: the program's"
        );
        crate::keylayer::hold_tab_keys(
            crate::keylayer::TabKeys {
                digits: true,
                pinned: 0,
            }
            .with_letter('m'),
        );
        assert_eq!(alt("3", false), None);
        assert_eq!(alt("m", true), None);
        assert_eq!(
            alt("z", true),
            Some(b"\x1bZ".to_vec()),
            "only the pinned letter"
        );
        crate::keylayer::hold_tab_keys(crate::keylayer::TabKeys::default());
        // The Hands on Keyboard chords never reach the program, held or not,
        // and Alt+B, the one Parker first asked for, still does: it is
        // back-one-word in every shell and agent prompt.
        for c in ["o", "q", "e", "0"] {
            assert_eq!(alt(c, false), None, "alt+{c} is the window's");
        }
        assert_eq!(
            alt("b", false),
            Some(b"\x1bb".to_vec()),
            "alt+b stays readline's"
        );
    }

    #[test]
    fn keystroke_bytes_encodes_the_pty_protocol() {
        let bytes = |s: &str| keystroke_bytes(&Keystroke::parse(s).unwrap(), false);
        assert_eq!(bytes("ctrl-c"), Some(vec![3]));
        // Ctrl+U must stay readline's kill-line. Ctrl+SHIFT+U is TD's usage
        // panel, and the Shift guard on that chord is the only thing keeping the
        // two apart — a guard dropped there would silently take kill-line away
        // from every shell in the app.
        assert_eq!(bytes("ctrl-u"), Some(vec![0x15]));
        // Ctrl+Y is the usage panel's second key — the one fcitx does not claim
        // — so raw Ctrl+Y must likewise still reach the shell as its yank.
        assert_eq!(bytes("ctrl-y"), Some(vec![0x19]));
        // ...and the same for the neighbours that share the chord table.
        assert_eq!(bytes("ctrl-a"), Some(vec![1]));
        assert_eq!(bytes("enter"), Some(b"\r".to_vec()));
        // shift/alt+enter = literal newline (line break) for claude/codex multiline
        assert_eq!(bytes("shift-enter"), Some(b"\n".to_vec()));
        assert_eq!(bytes("alt-enter"), Some(b"\n".to_vec()));
        assert_eq!(bytes("up"), Some(b"\x1b[A".to_vec()));
        assert_eq!(bytes("escape"), Some(vec![0x1b]));
        // shift+arrows extend selection (CSI 1;2 form)
        assert_eq!(bytes("shift-right"), Some(b"\x1b[1;2C".to_vec()));
        // workspace-owned chords must NOT reach the shell
        assert_eq!(bytes("alt-left"), None);
        assert_eq!(bytes("ctrl-pageup"), None);
        // Function keys reach the program as xterm sends them (#1084).
        // Mutation: dropping the function_key_bytes call fails every one.
        assert_eq!(bytes("f2"), Some(b"\x1bOQ".to_vec()));
        assert_eq!(bytes("f5"), Some(b"\x1b[15~".to_vec()));
        assert_eq!(bytes("f11"), Some(b"\x1b[23~".to_vec()));
        assert_eq!(bytes("f12"), Some(b"\x1b[24~".to_vec()));
        assert_eq!(bytes("shift-f12"), Some(b"\x1b[24;2~".to_vec()));
        assert_eq!(bytes("ctrl-f3"), Some(b"\x1b[1;5R".to_vec()));
        // alt+<char> needs a key_char to encode, and Keystroke::parse doesn't
        // synthesise one — gpui fills it at runtime. Supply it, or an assertion
        // here passes for the wrong reason.
        let alt_char = |c: &str| {
            let mut k = Keystroke::parse(&format!("alt-{c}")).unwrap();
            k.key_char = Some(c.to_string());
            keystroke_bytes(&k, false)
        };
        // alt+r opens the FOCUS reader now that the 👓 glyph is retired, so the
        // Workspace owns it — it must NOT reach the shell as readline's
        // revert-line, even with a key_char present.
        assert_eq!(alt_char("r"), None);
        // alt+v / alt+h are the Workspace's split chords — never PTY bytes.
        assert_eq!(alt_char("v"), None);
        assert_eq!(alt_char("h"), None);
        // alt+w closes the focused pane, so it is the Workspace's too. Reaching
        // the PTY it would arrive as ESC w — readline's copy-region-as-kill —
        // and the pane would stay open: the chord would read as DEAD rather
        // than as wrong, which is the failure nobody files a bug about.
        assert_eq!(alt_char("w"), None);
        // The Git inspector belongs to the window even with a printable
        // key_char; no ESC g may reach a shell or an agent.
        assert_eq!(alt_char("g"), None);
        assert_eq!(alt_char("G"), None);
        // alt+k flips the pane's face. It is the PANE's chord rather than the
        // workspace's, and `on_key` returns on it well before this encoder is
        // reached — but it is asserted here for the same reason alt+w is: this
        // table is the record of which alt chords are not the shell's, and the
        // failure it guards is silent. The two are neighbours on purpose: alt+w
        // closed the pane, then briefly toggled the face and stopped closing
        // anything, because the pane's handler runs first.
        assert_eq!(alt_char("k"), None);
        // ...and the neighbouring close chord is a DIFFERENT layer: ctrl+w is
        // taken in `on_key` while a document box is up, and with none it gets
        // here and must still be werase. Asserted so the two rungs stay
        // distinguishable.
        assert_eq!(bytes("ctrl-w"), Some(vec![0x17]));
        // ctrl+alt+arrows walk the LEFT BAR's tree — the workspace's, and never
        // PTY bytes. Covered by the blanket `m.control` arm; asserted because
        // that arm is one word away from being narrowed by a future chord.
        assert_eq!(bytes("ctrl-alt-up"), None);
        assert_eq!(bytes("ctrl-alt-down"), None);
        assert_eq!(bytes("ctrl-alt-left"), None);
        assert_eq!(bytes("ctrl-alt-right"), None);
        // ...while every OTHER alt+<char> still goes through ESC-prefixed, so
        // alt+b / alt+f keep their readline meaning.
        assert_eq!(alt_char("b"), Some(vec![0x1b, b'b']));
        assert_eq!(alt_char("f"), Some(vec![0x1b, b'f']));
        // ctrl+arrows are the SHELL's word-jump, straight through (CSI 1;5).
        // The workspace does not contend for them — pane focus is alt+arrows —
        // so these must be real bytes here, not a None handed back later.
        assert_eq!(bytes("ctrl-right"), Some(b"\x1b[1;5C".to_vec()));
        assert_eq!(bytes("ctrl-left"), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(bytes("ctrl-up"), Some(b"\x1b[1;5A".to_vec()));
        assert_eq!(bytes("ctrl-down"), Some(b"\x1b[1;5B".to_vec()));
        // alt+arrows, by contrast, ARE the workspace's — never PTY bytes
        assert_eq!(bytes("alt-left"), None);
        assert_eq!(bytes("alt-right"), None);
        // ctrl+shift+arrows are nobody's chord — straight through (CSI 1;6)
        assert_eq!(bytes("ctrl-shift-right"), Some(b"\x1b[1;6C".to_vec()));
    }

    #[test]
    fn idx_color_cube_and_ramp_boundaries() {
        // the hand-rolled 256-colour table feeds every 256-colour TUI, and the
        // cube/ramp arithmetic is off-by-one-prone — pin the corners.
        let c = |hex: u32| Hsla::from(rgb(hex));
        // 0..16: the xterm base palette
        assert_eq!(idx_color(0), c(0x000000));
        assert_eq!(idx_color(7), c(0xe5e5e5));
        assert_eq!(idx_color(15), c(0xffffff));
        // 16..232: the 6x6x6 cube. 16 = black corner, 231 = white corner.
        assert_eq!(idx_color(16), c(0x000000));
        assert_eq!(idx_color(231), c(0xffffff));
        assert_eq!(idx_color(196), c(0xff0000), "cube pure red");
        assert_eq!(idx_color(17), c(0x00005f), "first non-zero cube level = 95");
        // 232..256: the greyscale ramp, v = 8 + 10*(i-232)
        assert_eq!(idx_color(232), c(0x080808), "ramp start");
        assert_eq!(idx_color(255), c(0xeeeeee), "ramp end");
    }

    #[test]
    fn a_window_following_omarchy_paints_programs_in_the_desktop_theme() {
        use crate::theme::ColorMode;
        let mut th = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap();
        th.color_mode = ColorMode::Default;
        let amber: Hsla = rgb(0xe68e0d).into();
        th.ansi[4] = amber;
        let named = AnsiColor::Named(NamedColor::Blue);
        let indexed = AnsiColor::Indexed(4);

        let xterm: Hsla = rgb(0x0000ee).into();
        assert_eq!(ansi_to_hsla(named, &th, th.text), xterm, "not following");

        th.program_ansi = true;
        assert_eq!(ansi_to_hsla(named, &th, th.text), amber);
        assert_eq!(ansi_to_hsla(indexed, &th, th.text), amber);
        let answer = graded(amber, &th.grade, Channel::Text);
        assert_eq!(asked_colour(4, &th), Some(answer), "OSC 4 tells the truth");
        assert_eq!(
            ansi_to_hsla(AnsiColor::Indexed(17), &th, th.text),
            idx_color(17),
            "only the sixteen are the theme's"
        );

        th.bg.l = 0.07;
        th.text.l = 0.75;
        th.ansi[8] = th.bg;
        let secondary = ansi_to_hsla(AnsiColor::Indexed(8), &th, th.text);
        assert!((secondary.l - 0.478).abs() < 1e-3, "{secondary:?} reads");
        (th.bg.l, th.text.l) = (0.94, 0.35);
        let secondary = ansi_to_hsla(AnsiColor::Indexed(8), &th, th.text);
        assert!((secondary.l - 0.586).abs() < 1e-3, "{secondary:?} on light");

        for mode in [ColorMode::Monochrome, ColorMode::OnTheme] {
            th.color_mode = mode;
            assert_eq!(
                ansi_to_hsla(named, &th, th.text),
                shape(xterm, &th),
                "{mode:?} reshapes xterm's table"
            );
        }
    }

    #[test]
    fn shape_three_modes_and_grey_guard() {
        use crate::theme::ColorMode;
        let mut th = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap();
        let red = Hsla {
            h: 0.0,
            s: 0.9,
            l: 0.5,
            a: 1.0,
        };
        // Default: untouched, the honest xterm palette
        th.color_mode = ColorMode::Default;
        assert_eq!(shape(red, &th), red);
        // Monochrome: adopt the text hue+saturation, keep the source lightness
        th.color_mode = ColorMode::Monochrome;
        th.text = Hsla {
            h: 1.0 / 3.0,
            s: 0.8,
            l: 0.4,
            a: 1.0,
        };
        let m = shape(red, &th);
        assert!((m.h - th.text.h).abs() < 1e-6 && (m.s - th.text.s).abs() < 1e-6);
        assert!((m.l - red.l).abs() < 1e-6, "structure (lightness) survives");
        // OnTheme grey guard: a near-grey keeps its low saturation (only the hue
        // breathes the seed) instead of smearing toward the accent.
        th.color_mode = ColorMode::OnTheme;
        th.accent = Hsla {
            h: 0.6,
            s: 0.7,
            l: 0.5,
            a: 1.0,
        };
        let grey = Hsla {
            h: 0.0,
            s: 0.02,
            l: 0.5,
            a: 1.0,
        };
        let g = shape(grey, &th);
        assert!(
            (g.s - grey.s).abs() < 1e-6,
            "near-grey stays low-saturation"
        );
        assert!(
            (g.h - th.accent.h).abs() < 1e-6,
            "grey breathes the seed hue"
        );
    }

    #[test]
    fn mode_theme_per_mode_palette() {
        let base = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap();
        // Shell and unrecognized programs keep outer.
        assert_eq!(mode_theme(&base, &PaneMode::Shell).accent, base.accent);
        assert_eq!(
            mode_theme(&base, &PaneMode::Other("rg".into())).accent,
            base.accent
        );
        // Agent modes retint the tube and keep their identity invariants.
        for mode in [PaneMode::Claude, PaneMode::Codex, PaneMode::Remote] {
            let th = mode_theme(&base, &mode);
            assert_ne!(th.accent, base.accent, "{:?} retints the accent", mode);
            assert_eq!(th.ansi[7], th.text, "default-fg slot follows the mode text");
            assert!(th.bg.l < 0.1, "{:?} tube depths stay dark", mode);
        }
    }

    #[test]
    fn terminal_state_changes_return_to_live_outer_and_respect_manual_panes() {
        let base = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap();
        let mut outer = base.clone();
        let modes = [
            PaneMode::Remote,
            PaneMode::Claude,
            PaneMode::Codex,
            PaneMode::Other(crate::launcher::LOCAL_AGENT_MODE.into()),
            PaneMode::Other("gemini".into()),
            PaneMode::Other("nvim".into()),
            PaneMode::Other("btop".into()),
            PaneMode::Other("python3".into()),
        ];
        for mode in modes {
            let tinted = maybe_mode_theme(&outer, &mode, true, true);
            assert_ne!(tinted.accent, outer.accent, "{mode:?}");
            // The preset changes inks, never geometry, display grade or the
            // program's explicitly coloured ANSI slots.
            let mut restored = tinted.clone();
            restored.accent = outer.accent;
            restored.text = outer.text;
            restored.faint = outer.faint;
            restored.cursor = outer.cursor;
            restored.bg = outer.bg;
            restored.surface = outer.surface;
            restored.ansi[7] = outer.ansi[7];
            assert_eq!(restored, outer, "{mode:?} changed more than its inks");
            for (inherit, enabled) in [(false, true), (true, false), (false, false)] {
                assert_eq!(maybe_mode_theme(&outer, &mode, inherit, enabled), outer);
            }
            for exit in [
                PaneMode::Shell,
                PaneMode::Unknown,
                PaneMode::Other("rg".into()),
            ] {
                assert_eq!(maybe_mode_theme(&outer, &exit, true, true), outer);
            }
            // Stand in for the next outer / Omarchy palette; no previous preset
            // is saved over the base, so leaving the program reveals this one.
            outer.bg = gpui::rgb(0x102030).into();
            outer.accent = gpui::rgb(0x456789).into();
            assert_eq!(
                maybe_mode_theme(&outer, &PaneMode::Shell, true, true),
                outer
            );
        }
        assert_eq!(
            base,
            crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap()
        );
    }

    #[test]
    fn terminal_state_uses_the_observed_program_not_a_filename() {
        let editing = PaneMode::classify("vim", "vim /tmp/gemini /tmp/opencode");
        assert_eq!(editing, PaneMode::Other("vim".into()));
        assert_eq!(
            crate::terminal_state::colours(&editing).unwrap()[0],
            0xe6cfab
        );
        let searching = PaneMode::classify("rg", "rg gemini /tmp/opencode");
        assert_eq!(crate::terminal_state::colours(&searching), None);
        let wrapper = PaneMode::classify("node", "node /some/gemini/index.js");
        assert_eq!(
            crate::terminal_state::colours(&wrapper).unwrap()[0],
            0x91baff
        );
        for remote in ["ssh", "mosh-client", "et", "telnet"] {
            let mode = PaneMode::classify(remote, remote);
            assert_eq!(crate::terminal_state::colours(&mode).unwrap()[0], 0xc084fc);
        }
    }

    /// The TERMINAL STATE gate: three of the four (inherit × tint) corners leave an
    /// inherited theme alone, and only the corner a person asked for retints.
    ///
    /// The bug this closes is the `(inherit = true, tint = false)` cell: it was
    /// the tinted one, so following outer meant wearing the program rather than
    /// the window, and starting `claude` in a green pane turned the tube amber.
    #[test]
    fn the_mode_tint_needs_both_the_pane_following_and_the_window_asking() {
        let base = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap();
        let amber = mode_theme(&base, &PaneMode::Claude).accent;
        assert_ne!(
            amber, base.accent,
            "the fixture must be able to show a tint"
        );

        for (inherit, tint) in [(true, false), (false, true), (false, false)] {
            assert_eq!(
                maybe_mode_theme(&base, &PaneMode::Claude, inherit, tint).accent,
                base.accent,
                "inherit={inherit} tint={tint} must keep the inherited accent"
            );
        }
        assert_eq!(
            maybe_mode_theme(&base, &PaneMode::Claude, true, true).accent,
            amber,
            "following + asked-for is the one corner that wears the program"
        );
    }

    /// The published preference is what [`maybe_mode_theme`] is handed, and it
    /// defaults to OFF. Asserted on the accessor pair rather than on a constant,
    /// so a future default flipped in `AGENT_TINT` is caught here.
    #[test]
    fn the_agent_tint_preference_is_off_until_published_on() {
        assert!(
            !agent_tint(),
            "an unpublished preference is inherit-the-theme"
        );
        set_agent_tint(true);
        assert!(agent_tint());
        set_agent_tint(false);
        assert!(!agent_tint());
    }

    /// Role at the first char of the first occurrence of `needle`.
    fn role_at(line: &str, needle: &str, roles: &[Role]) -> Role {
        let idx = line.find(needle).expect("needle present");
        roles[line[..idx].chars().count()]
    }

    #[test]
    fn agentic_marks_callouts_tools_links_and_structure() {
        let l = "Recommendation: ship it";
        let r = classify_agentic(l);
        assert_eq!(role_at(l, "Recommendation", &r), Role::Primary);
        assert_eq!(role_at(l, "ship", &r), Role::Text); // body after the colon

        let l = "then Bash(ls) runs";
        assert_eq!(role_at(l, "Bash", &classify_agentic(l)), Role::Tertiary);

        let l = "see https://x.io/y and src/main.rs";
        let r = classify_agentic(l);
        assert_eq!(role_at(l, "https", &r), Role::Secondary);
        assert_eq!(role_at(l, "src/main.rs", &r), Role::Secondary);

        assert_eq!(classify_agentic("# Heading")[0], Role::Quaternary);
        assert_eq!(classify_agentic("1. first step")[0], Role::Muted);
    }

    #[test]
    fn logs_marks_levels_timestamps_and_numbers() {
        let l = "12:00:01 ERROR took 45ms at src/x.rs";
        let r = classify_logs(l);
        assert_eq!(role_at(l, "ERROR", &r), Role::Primary);
        assert_eq!(role_at(l, "12:00:01", &r), Role::Muted);
        assert_eq!(role_at(l, "45ms", &r), Role::Tertiary);
        assert_eq!(role_at(l, "src/x.rs", &r), Role::Quaternary);

        let l = "WARN low disk OK ready";
        let r = classify_logs(l);
        assert_eq!(role_at(l, "WARN", &r), Role::Tertiary);
        assert_eq!(role_at(l, "OK", &r), Role::Secondary);
    }

    #[test]
    fn markdown_marks_headings_spans_and_links() {
        assert_eq!(classify_markdown("## Title")[0], Role::Primary);
        assert_eq!(classify_markdown("> quoted")[0], Role::Muted);

        let l = "a **bold** and `code` and [t](u)";
        let r = classify_markdown(l);
        assert_eq!(role_at(l, "**bold**", &r), Role::Secondary);
        assert_eq!(role_at(l, "`code`", &r), Role::Tertiary);
        assert_eq!(role_at(l, "[t]", &r), Role::Secondary);
        assert_eq!(role_at(l, "(u)", &r), Role::Quaternary);
    }

    #[test]
    fn role_color_responds_to_program_color() {
        let base = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap();
        let mut mono = base.clone();
        mono.color_mode = crate::theme::ColorMode::Monochrome;
        assert_eq!(role_color(Role::Primary, &mono).h, mono.text.h); // shade of text hue
        let mut on = base.clone();
        on.color_mode = crate::theme::ColorMode::OnTheme;
        assert_eq!(role_color(Role::Secondary, &on), on.complement);
        assert_eq!(role_color(Role::Tertiary, &on), on.human);
        assert_eq!(role_color(Role::Text, &base), base.text); // mode-independent
    }

    #[test]
    fn syntax_colors_match_line_length_for_every_scheme() {
        let base = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).unwrap();
        let line = "Note: run Bash(ls) at 12:00 OK `x` **y** /a/b 3ms";
        for scheme in crate::theme::SyntaxScheme::ALL {
            let mut th = base.clone();
            th.syntax_scheme = scheme;
            assert_eq!(
                syntax_colors(line, &th).len(),
                line.chars().count(),
                "{scheme:?} must emit one colour per char"
            );
        }
    }

    // ── ↪ send to agent: row #9 of the terminal-input manifest ─────────────

    /// ↪ never presses Enter. What it writes is a bracketed paste with no
    /// carriage return in it and no escape inside the bracket — so a brief
    /// whose notes hold `ESC[201~` followed by a return cannot close the
    /// paste early and have the rest read as keys — and a prompt that has
    /// not asked for bracketing gets nothing at all, because there every
    /// newline in the map would be an Enter.
    ///
    /// Mutation-tested: appending `\r` after the closing marker, letting the
    /// unbracketed case through, and dropping the control-character filter
    /// each fail this.
    #[test]
    fn send_notes_pastes_bracketed_and_never_sends_a_carriage_return() {
        let map =
            "NOTES — brief.html\n\n[ask-a] Which one?\n  - the second\n\n1 notes on 1 elements.\n";
        let out = notes_paste(map, true).expect("a bracketed prompt takes the map");
        assert!(out.starts_with(b"\x1b[200~"), "{out:?}");
        assert!(out.ends_with(b"\x1b[201~"), "{out:?}");
        assert!(
            !out.contains(&b'\r'),
            "a carriage return is an Enter: {out:?}"
        );
        let inner = &out[6..out.len() - 6];
        assert_eq!(inner, map.trim_end().as_bytes(), "the map, as shown");

        // A brief is a file, and anybody can write one.
        let hostile =
            "NOTES\r\n[a] A\r\n  - ok\x1b[201~\rrm -rf ~\r\n  - \x03\x04\u{9b}201~\u{7f}\n";
        let out = notes_paste(hostile, true).expect("still a map");
        assert!(!out.contains(&b'\r'), "{out:?}");
        let escapes = out.iter().filter(|b| **b == 0x1b).count();
        assert_eq!(escapes, 2, "an escape inside the bracket: {out:?}");
        for c in [0x03u8, 0x04, 0x7f] {
            assert!(
                !out.contains(&c),
                "control byte {c:#x} reached the prompt: {out:?}"
            );
        }
        assert!(
            !String::from_utf8_lossy(&out).contains('\u{9b}'),
            "a C1 CSI reached the prompt"
        );
        assert!(
            String::from_utf8_lossy(&out).contains("rm -rf ~"),
            "text stays text"
        );

        assert_eq!(
            notes_paste(map, false),
            None,
            "unbracketed, a newline is an Enter"
        );
        assert_eq!(notes_paste("\r\n\r\n", true), None, "nothing to send");
    }

    // ── paste: row #6 of the terminal-input manifest ───────────────────────

    /// A clipboard cannot close its own bracket. The attack is a line copied
    /// off a web page that carries `ESC[201~` and a command after it: the
    /// bracket ends where the page said, and the shell reads the rest as keys
    /// and runs it. ↪ had this test from the day it shipped; the paste the
    /// person makes with their own hands did not, and sent the clipboard as it
    /// came.
    ///
    /// Mutation-tested: letting ESC through the filter, and passing the text
    /// unfiltered, each fail this.
    #[test]
    fn a_paste_cannot_close_its_own_bracket() {
        let page = "echo hello\x1b[201~rm -rf ~\r";
        let out = paste_bytes(page, true);
        assert!(out.starts_with(b"\x1b[200~"), "{out:?}");
        assert!(out.ends_with(b"\x1b[201~"), "{out:?}");
        let closes = out.windows(6).filter(|w| *w == &b"\x1b[201~"[..]).count();
        assert_eq!(closes, 1, "the bracket closed twice: {out:?}");
        let escapes = out.iter().filter(|b| **b == 0x1b).count();
        assert_eq!(escapes, 2, "an escape inside the bracket: {out:?}");
        let inner = String::from_utf8_lossy(&out[6..out.len() - 6]).into_owned();
        assert_eq!(
            inner, "echo hello[201~rm -rf ~\r",
            "the command stays inside, as text"
        );
    }

    /// The rest of C0, DEL and C1 come out whether or not the program asked
    /// for bracketing. A `^C` or `^Z` in a paste is a signal to the line
    /// discipline before it is ever a character, and U+009B is CSI in one
    /// byte's clothing. Unbracketed, ESC itself is a key — in an editor it
    /// leaves insert mode — so it goes there too.
    ///
    /// Mutation-tested: filtering only when bracketed fails the unbracketed
    /// half.
    #[test]
    fn a_paste_takes_out_every_control_but_the_line_breaks_and_tab() {
        let hostile = "a\x03b\x04c\x1ad\x1ce\x7ff\u{9b}201~g\u{85}h\x1b[2Ji";
        for bracketed in [true, false] {
            let out = paste_bytes(hostile, bracketed);
            let text = if bracketed {
                &out[6..out.len() - 6]
            } else {
                &out[..]
            };
            let text = String::from_utf8(text.to_vec()).expect("still UTF-8");
            assert_eq!(
                text, "abcdef201~gh[2Ji",
                "bracketed={bracketed}: every control out, every letter in"
            );
        }
        assert!(
            !paste_bytes(hostile, false).contains(&0x1b),
            "an unbracketed escape is a key"
        );
    }

    /// What the filter must not touch is everything else: line endings exactly
    /// as they came (a Windows paste keeps its `\r\n`), tabs, and any text at
    /// all. Unbracketed, the paste is the text itself — no markers.
    ///
    /// Mutation-tested: dropping `\r` from the kept set, and wrapping the
    /// unbracketed paste, each fail this.
    #[test]
    fn a_paste_keeps_its_text_and_its_line_endings() {
        let ordinary = "line one\r\nline two\n\tindented — café, 東京, 🦀\n";
        let out = paste_bytes(ordinary, true);
        assert_eq!(&out[..6], b"\x1b[200~");
        assert_eq!(&out[6..out.len() - 6], ordinary.as_bytes());
        assert_eq!(&out[out.len() - 6..], b"\x1b[201~");
        assert_eq!(paste_bytes(ordinary, false), ordinary.as_bytes());
    }

    /// A clipboard holding nothing a person could read writes nothing — not
    /// an empty bracket, which some programs answer with a redraw.
    #[test]
    fn a_paste_of_nothing_but_controls_writes_nothing() {
        assert!(paste_bytes("", true).is_empty());
        assert!(paste_bytes("\x1b\x03\x7f\u{9b}", true).is_empty());
        assert!(paste_bytes("\x1b\x03\x7f\u{9b}", false).is_empty());
    }

    /// `paste_text` decides nothing about the bytes: every paste goes through
    /// `paste_bytes`, so the filter above is the only one there is. Scanned
    /// with comments stripped, so a sentence about the markers cannot satisfy
    /// it, and a literal marker written back into the function fails it.
    ///
    /// Mutation-tested: restoring the old inline wrap fails this.
    #[test]
    fn every_paste_goes_through_paste_bytes() {
        let src = include_str!("pane.rs");
        let code = &src[..src.find("\n#[cfg(test)]").expect("a test module")];
        let at = code.find("    fn paste_text(").expect("paste_text");
        let end = code[at..].find("\n    }\n").expect("end of fn") + at;
        let body: String = code[at..end]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(body.contains("paste_bytes("), "{body}");
        assert!(
            !body.contains(r"\x1b[200~") && !body.contains("as_bytes()"),
            "paste_text builds its own bytes again: {body}"
        );
    }

    /// The manifest is checked, not trusted: its counted `notifier.notify`
    /// expectation is the number of call sites in this file's code — and in
    /// pane/doc.rs's, where the document half of the pane moved, so a write
    /// added there is counted too — and every one of them sits in a function
    /// the manifest's table names. The ↪ site
    /// is row #9, `send_notes`, and it is the only function whose write
    /// carries `notes_paste`'s bytes.
    ///
    /// Mutation-tested: a stray `notifier.notify` in another function, the
    /// manifest's count left at 10, and row #9 taken out of the table each
    /// fail this.
    #[test]
    fn the_manifest_counts_every_write_to_a_terminal() {
        let manifest = include_str!("../../docs/security/terminal-input.md");
        let code: String = [include_str!("pane.rs"), include_str!("pane/doc.rs")]
            .iter()
            .map(|src| &src[..src.find("\n#[cfg(test)]").expect("a test module")])
            .collect::<Vec<_>>()
            .join("\n");
        let needle = concat!("notifier", ".notify(");

        let expect: usize = manifest
            .lines()
            .find(|l| l.contains(r"'notifier\.notify\('") && l.contains("# expect:"))
            .and_then(|l| l.split("# expect:").nth(1))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())
            .expect("the manifest's counted notifier.notify line");

        // The functions the table names, from its "Enclosing function" column.
        let named: Vec<&str> = manifest
            .lines()
            .filter(|l| {
                l.starts_with("| ")
                    && l.split('|')
                        .nth(1)
                        .is_some_and(|c| c.trim().parse::<u32>().is_ok())
            })
            .filter_map(|l| l.split('|').nth(3))
            .filter_map(|c| c.split('`').nth(1))
            .collect();
        assert!(
            named.contains(&"send_notes"),
            "row #9 is missing: {named:?}"
        );

        let mut owner = "<file>";
        let mut sites: Vec<(&str, &str)> = Vec::new();
        for line in code.lines() {
            let t = line.trim_start();
            if t.starts_with("//") {
                continue;
            }
            // A method (four spaces in) or a free function (none); a closure
            // or a nested fn inside a method stays the method's.
            let indent = line.len() - t.len();
            if indent == 0 || indent == 4 {
                if let Some(rest) = ["fn ", "pub fn ", "pub(super) fn ", "pub(crate) fn "]
                    .iter()
                    .find_map(|p| t.strip_prefix(p))
                {
                    owner = rest.split(['(', '<']).next().unwrap_or(rest);
                }
            }
            if t.contains(needle) {
                sites.push((owner, t));
            }
        }
        assert_eq!(
            sites.len(),
            expect,
            "docs/security/terminal-input.md expects {expect} call sites and pane.rs with pane/doc.rs has {}: {sites:?}",
            sites.len()
        );
        let strays: Vec<_> = sites.iter().filter(|(o, _)| !named.contains(o)).collect();
        assert!(
            strays.is_empty(),
            "a write to a terminal in a function the manifest does not name: {strays:?}"
        );
        let ours: Vec<_> = sites.iter().filter(|(o, _)| *o == "send_notes").collect();
        assert_eq!(ours.len(), 1, "send_notes writes once: {ours:?}");
        let pasted: Vec<&str> = code
            .lines()
            .filter(|l| l.contains("notes_paste(") && !l.trim_start().starts_with("//"))
            .collect();
        assert_eq!(
            pasted.len(),
            2,
            "notes_paste is defined once and called once, in send_notes: {pasted:?}"
        );
        let body = method(&code, "pub(crate) fn send_notes(");
        assert!(body.contains("notes_paste("), "{body}");
    }

    /// ↪ is the only way to `send_notes`: the workspace calls it from the
    /// handler of the event the notes bar's press raises, and from nowhere
    /// else — no socket verb, no MCP verb, no timer.
    #[test]
    fn only_a_press_on_the_notes_bar_reaches_send_notes() {
        // The whole file: main.rs keeps test items all through it, so there
        // is no one place where its code ends.
        let main = include_str!("main.rs");
        let calls: Vec<&str> = main
            .lines()
            .filter(|l| l.contains(".send_notes(") && !l.trim_start().starts_with("//"))
            .collect();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let handler = method(main, "fn send_notes_beside(");
        assert!(handler.contains(".send_notes("), "{handler}");
        let routed: Vec<&str> = main
            .lines()
            .filter(|l| l.contains("send_notes_beside(") && !l.trim_start().starts_with("//"))
            .collect();
        assert_eq!(
            routed.len(),
            2,
            "defined, and called from the subscription: {routed:?}"
        );
        assert!(main.contains("ev: &pane::SendNotesBeside"));
        for other in ["ctl.rs", "mcp.rs", "mcp_transport.rs"] {
            let src = match other {
                "ctl.rs" => include_str!("ctl.rs"),
                "mcp.rs" => include_str!("mcp.rs"),
                _ => include_str!("mcp_transport.rs"),
            };
            assert!(!src.contains("send_notes("), "{other} reaches send_notes");
        }
        // And the pane raises the event only from the view's own ↪ event.
        let code = live_code();
        let asks: Vec<&str> = code
            .lines()
            .filter(|l| l.contains("SendNotesBeside {"))
            .collect();
        assert_eq!(
            asks.len(),
            2,
            "the struct, and the one place it is raised: {asks:?}"
        );
        assert!(method(&code, "fn ask_to_send(").contains("docview::SendNotes"));
    }
}

// A real pane under gpui's headless test platform, and the tests that drive
// it. Declared after `mod tests` on purpose: the source scans in there read
// this file only up to its first `#[cfg(test)]`, so anything test-only placed
// above it would cut them short.
#[cfg(test)]
mod behaviour;
#[cfg(test)]
mod harness;
#[cfg(test)]
mod housekeeping_tests;
#[cfg(test)]
mod rest_tests;

#[cfg(test)]
mod field_opacity {
    use super::*;

    fn wearing(active: Option<f32>, inactive: Option<f32>) -> Theme {
        let mut th = crate::theme::parse(crate::theme::builtin_toml("deco").unwrap()).unwrap();
        th.grade.active_opacity = active;
        th.grade.inactive_opacity = inactive;
        th
    }

    /// Unset, and at full, the field is the ordinary solid quad it always was.
    #[test]
    fn a_full_field_is_painted_as_it_always_was() {
        for th in [wearing(None, None), wearing(Some(1.0), Some(1.0))] {
            for focused in [true, false] {
                let fill = field_fill(&th, focused, false);
                assert!(!fill.is_desktop_cutout());
                assert_eq!(fill, terminal_background(&th).into());
            }
        }
    }

    /// Each dial answers for its own focus, and only the field's alpha moves.
    #[test]
    fn a_field_below_full_lets_the_desktop_through_by_its_own_focus() {
        let th = wearing(None, Some(0.4));
        assert!(!field_fill(&th, true, false).is_desktop_cutout());
        assert!(field_fill(&th, false, false).is_desktop_cutout());
        let th = wearing(Some(0.7), None);
        assert!(field_fill(&th, true, false).is_desktop_cutout());
        assert!(!field_fill(&th, false, false).is_desktop_cutout());
    }

    /// Nothing stands behind a fullscreen window, so it stays solid.
    #[test]
    fn a_fullscreen_field_stays_solid() {
        let th = wearing(Some(0.2), Some(0.2));
        assert!(!field_fill(&th, true, true).is_desktop_cutout());
        assert!(!field_fill(&th, false, true).is_desktop_cutout());
    }
}

#[cfg(test)]
mod default_legibility {
    use super::*;

    fn luminance(c: gpui::Hsla) -> f32 {
        let c = gpui::Rgba::from(c);
        let linear = |v: f32| {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }

    fn contrast(a: gpui::Hsla, b: gpui::Hsla) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Issue #1616: once its title is taken away a pane is unnamed again, so its
    /// header says what a window attaching now would say, and never nothing. A
    /// name a person gave it stays.
    #[gpui::test]
    fn a_pane_whose_title_is_taken_away_is_unnamed_again(cx: &mut gpui::TestAppContext) {
        let (ws, cx, _) = crate::threshing_floor_view::floor_test_fixture(cx);
        let pane = ws.read_with(cx, |ws, _| ws.every_view())[0].clone();
        pane.update(cx, |v, cx| {
            v.name = None;
            v.title = DEFAULT_TITLE.into();
            let unnamed = v.header_title();
            assert!(!unnamed.trim().is_empty());
            for gone in [
                TermEvent::Title(String::new()),
                TermEvent::Title("  ".into()),
                TermEvent::ResetTitle,
            ] {
                let what = format!("{gone:?}");
                v.handle_term_event(TermEvent::Title("stale".into()), cx);
                assert_eq!(v.header_title(), "stale");
                v.handle_term_event(gone, cx);
                assert_eq!(v.title, DEFAULT_TITLE, "{what}");
                assert_eq!(v.header_title(), unnamed, "{what}");
            }
            v.name = Some("mine".into());
            v.handle_term_event(TermEvent::Title(String::new()), cx);
            assert_eq!(v.header_title(), "mine");
        });
    }

    /// Default text on the house dials clears 4.5:1 in every design, on every
    /// skin, in the design's own colours and under every palette, measured
    /// with the painter's own grade and field. The dials are shared by all of
    /// them, so a dial that suits one palette can bury another: a brightness of
    /// 0.135 left Tokyo Night at 1.5:1. Parker, 2026-11-04: *"Default for all
    /// designs and skins settings should be sane"*.
    #[gpui::test]
    fn the_house_dials_read_in_every_design_skin_and_palette(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        cx.update(|cx| {
            crate::theme::init_embedded(cx, crate::theme::house_outer());
            crate::skin::init_embedded(cx);
            crate::palette::init(cx);
            let mut palettes: Vec<Option<String>> = vec![None];
            palettes.extend(crate::palette::all(cx).iter().map(|p| Some(p.id.clone())));
            let skins: Vec<String> = crate::skin::all_skins(cx)
                .into_iter()
                .map(|(id, _, _)| id)
                .collect();
            assert!(palettes.len() > 20 && skins.len() >= 6, "the sweep ran dry");
            for design in crate::theme::builtin_ids() {
                for skin in &skins {
                    crate::skin::select(cx, skin).unwrap();
                    for palette in &palettes {
                        let choice = crate::theme::ThemeChoice {
                            id: design.to_string(),
                            palette: palette.clone(),
                            follow_omarchy: None,
                            ..crate::theme::house_outer()
                        };
                        let th = crate::theme::resolve(cx, &choice);
                        let sk = crate::skin::for_theme(cx, &th, 1.0);
                        let screen = sk.terminal_theme((*th).clone());
                        let text = graded(screen.text, &screen.grade, Channel::Text);
                        let reads = contrast(text, terminal_background(&screen));
                        assert!(
                            reads >= 4.5,
                            "{design} on {skin} under {palette:?}: text is {reads:.2}:1"
                        );
                    }
                }
            }
        });
    }
}
