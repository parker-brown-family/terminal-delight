//! The gpui half of a brief's notes: the buttons, the concur stamps, the note
//! box and the notes bar TD draws over a page, and the notes a reader adds
//! there until they are saved into the file.
//!
//! # TD's layer over the page, the page's own hidden
//!
//! The page engine hides the brief's own notes chrome before it takes the
//! picture (`extract.js`), because a picture of it would be a picture of
//! buttons that do nothing and badges that go stale. What the brief would draw
//! there, TD draws here instead, from the file's islands: a button on every
//! anchor, where the brief's own hidden button keeps its box, with the count
//! of its notes, shown while the pointer is over the anchor or always once it
//! has a note; the rule down an anchor's left edge that the brief's stylesheet
//! gives an anchor with notes; the dashed space that takes a CONCUR stamp,
//! and the stamp at the angle the brief's own notes.js would give it; and a
//! bar that counts them and copies or sends the map.
//!
//! # What a browser shows
//!
//! The layer shows what a browser opened fresh shows from the same file (the
//! pure rules are in [`super::notes`] and held to the skill's fixtures). A
//! file with no notes island takes no notes, and the bar says so in those
//! words rather than counting nothing: read-only is not empty.
//!
//! # Submitted annotations are saved immediately
//!
//! Each submitted note, deletion and concurrence is applied to the original
//! HTML before its input handler returns. The writer reads the file fresh,
//! preserving annotations another writer added. A failed write leaves the
//! edits here, reports the reason and keeps the close guard active.
//!
//! # No handlers
//!
//! Like everything under `docview`, this registers no mouse handler. The pane
//! un-bends a press and hands it to the view, which asks [`hit`] and
//! [`NotesLayer::press`]; the bar and the note box are laid out by gpui, so
//! where they landed is recorded at paint by canvases that listen to nothing.
//! Keys reach the note box through the pane too, which hands every key to the
//! view while [`NotesLayer::has_caret`] says a draft is being written.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::SystemTime;

use gpui::{
    canvas, div, hsla, prelude::*, px, radians, rgb, svg, AnyElement, App, Bounds, ClipboardEntry,
    ClipboardItem, FontWeight, Hsla, Keystroke, Pixels, Point, SharedString, Transformation,
};

use super::doc_images::{self, Attached, DocImage, DocImages};
use super::engine::{Anchor, ConcurSupport, RectCss};
use super::notes::{
    apply, build_map_with, stamp_pose, utc_minute, ConcurMap, NoteEdit, NoteMap, NotesRead,
    PictureLines, Refusal, FORMAT,
};
use super::page::{place, PageToView};
use crate::keylayer::GlowMove;
use crate::lang::fill;
use crate::theme::Theme;
use crate::EditBuffer;

/// notes.css: the brief's note button is 26 × 26 CSS px, 8 px in from its
/// anchor's top-right corner. A Markdown block's is the same size, in the
/// column's gutter.
pub const BUTTON_CSS: f32 = 26.0;
const BUTTON_INSET_CSS: f32 = 8.0;
/// notes.css: the rule down the left edge of an anchor with notes.
const RULE_CSS: f32 = 3.0;
/// notes.css: a stamp overhangs its concur space by 12 CSS px on every side.
const STAMP_OVERHANG_CSS: f32 = 12.0;
/// notes.js: the stamp's ink.
const STAMP_INK: u32 = 0x35c27a;
/// A note longer than this is a paste gone wrong, not a note.
pub const MAX_NOTE_CHARS: usize = 20_000;

const STAMP_SVG: &[u8] = include_bytes!("../../assets/img/concur-stamp.svg");

/// What a paste into a note found on the clipboard. The view that can reach
/// the clipboard reads it once and hands this to the layer, which owns the
/// note and never touches the clipboard itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Pasted {
    /// Words: the clipboard's text, and any copied files as their paths.
    Words(String),
    /// A picture, and nothing on the clipboard that reads as words.
    Picture(PastedPicture),
    /// An empty clipboard, or one holding nothing a note takes.
    Nothing,
}

/// A picture on the clipboard, which a paste attaches to the element whose
/// note box is open.
#[derive(Clone, Debug, PartialEq)]
pub enum PastedPicture {
    /// A picture's bytes, and the extension its format is kept under.
    Bytes { bytes: Vec<u8>, ext: &'static str },
    /// Picture files copied in a file manager, each kept as a copy.
    Files(Vec<std::path::PathBuf>),
}

/// The extensions a copied file is taken as a picture by. Anything else
/// pastes as its path.
const PICTURE_EXTS: [&str; 9] = [
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "svg",
];

/// A copied file's extension, when it names a picture, lower-cased.
pub fn picture_ext(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    PICTURE_EXTS.contains(&ext.as_str()).then_some(ext)
}

impl Pasted {
    /// Sort a clipboard item into what a note takes from it. Text first, as
    /// gpui's own read puts it; copied files as their paths, one word each and
    /// quoted where a path holds a space, as the bench pastes them
    /// ([`crate::workbench::paths_as_words`]) — gpui's own `text()` runs two
    /// paths together with nothing between them — unless every one of them is
    /// a picture, when they are pictures; a picture alone is a picture.
    pub fn from_clipboard(item: Option<&ClipboardItem>) -> Pasted {
        let Some(item) = item else {
            return Pasted::Nothing;
        };
        let mut words: Vec<String> = Vec::new();
        let mut picture = None;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::String(s) => words.push(s.text().to_string()),
                ClipboardEntry::ExternalPaths(paths) => {
                    let paths = paths.paths();
                    if !paths.is_empty() && paths.iter().all(|p| picture_ext(p).is_some()) {
                        picture.get_or_insert(PastedPicture::Files(paths.to_vec()));
                        continue;
                    }
                    let w = crate::workbench::paths_as_words(paths);
                    if !w.is_empty() {
                        words.push(w);
                    }
                }
                ClipboardEntry::Image(image) => {
                    picture.get_or_insert(PastedPicture::Bytes {
                        bytes: image.bytes.clone(),
                        ext: crate::workbench::ext_of_image_format(image.format),
                    });
                }
            }
        }
        let words = words.join(" ");
        match picture {
            _ if !words.is_empty() => Pasted::Words(words),
            Some(p) => Pasted::Picture(p),
            None => Pasted::Nothing,
        }
    }
}

/// Pure. Pasted text as a note keeps it: every line break a newline, and
/// every other control character gone but the tab. The rule ↪ applies to the
/// map on the way out (`pane::notes_paste`), applied where the text comes in,
/// so a note never holds an escape that would have to be cleaned out of it
/// later, and the draft never draws one.
pub fn pasted_words(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .chars()
        .map(|c| if c == '\r' { '\n' } else { c })
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

/// Pure. A count as a person reads it: `20,000`, not `20000`.
fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// What the layer can show of a brief's notes, from the file as a browser
/// opened fresh would show them.
#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    /// The file has no notes island: it takes no notes. Read-only, which is
    /// a different thing from a brief with none.
    NoIsland,
    /// The island sits after the page's notes script, which reads it before
    /// the parser gets there: no browser ever shows what it holds.
    AfterScript,
    /// The page has an island and no notes script ran, so nothing on it is
    /// annotatable in a browser either.
    NoScript,
    /// The island is there and cannot be read.
    Unreadable(String),
    Notes {
        notes: NoteMap,
        concurs: ConcurMap,
    },
}

/// The note box: one anchor's notes, open over the page, and the note being
/// written there.
#[derive(Clone, Debug)]
pub struct NoteBox {
    pub nid: String,
    pub title: String,
    pub draft: EditBuffer,
    /// Open on notes whose words a Markdown file no longer has: they can be
    /// read and deleted, and nothing can be added to them.
    pub gone: bool,
    /// How far the notes are turned back from the newest, in pixels: 0 shows
    /// the newest above the draft, which is where a note just added lands.
    /// Parker, 2026-10-21: *"trying to add more comments just has them not
    /// show up! needs to be scrollable for infinite comments!"*
    pub back: f32,
}

/// A part of the bar or the note box, as the last paint laid it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    CopyMap,
    /// ↪: the map, into the prompt of the agent the brief sits beside.
    Send,
    /// Notes on words a Markdown file no longer has: opens them.
    Gone,
    /// Anywhere on the bar that is not a button.
    Bar,
    /// The first-time line drawn above an empty bar. A press on it is the
    /// bar's: taken, and never passed to the page underneath.
    Cue,
    /// Anywhere inside the note box.
    Box,
    /// The draft being written, inside the box. Pressing it does what
    /// pressing the box does; it is recorded so the report can say how large
    /// the draft was drawn, which is how a test sees that it wraps.
    Draft,
    CloseBox,
    AddNote,
    /// The delete on the note box's `n`th note.
    Delete(usize),
    /// The delete on the note box's `n`th picture.
    DeletePicture(usize),
}

/// Something the layer draws for one anchor, in the view's own flat
/// coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    /// While Alt is held over the document: the anchor's whole box, outlined,
    /// so everything that takes a note shows at once and a press anywhere in
    /// it opens the note box.
    Target {
        nid: String,
        title: String,
        at: Bounds<Pixels>,
    },
    /// The rule down the left edge of an anchor with notes.
    Rule { at: Bounds<Pixels> },
    /// The note button: the count on it, or none while it only shows because
    /// the pointer is over its anchor.
    Button {
        nid: String,
        title: String,
        at: Bounds<Pixels>,
        count: usize,
        open: bool,
    },
    /// An empty space on a decision that takes a CONCUR stamp.
    ConcurSpace { nid: String, at: Bounds<Pixels> },
    /// A stamp: its box before it is turned, and how far it is turned.
    Stamp {
        nid: String,
        at: Bounds<Pixels>,
        degrees: f32,
    },
    /// The anchor the keyboard is on: a ring round its whole box.
    Selected { at: Bounds<Pixels> },
}

/// Which way the keyboard moves the selection over a document's anchors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// The next (`1`) or previous section, figure or decision.
    Target(i8),
    /// The next or previous decision that takes a CONCUR stamp and has none.
    Decision(i8),
}

/// Pure. The anchor the keyboard moves to, as an index into `anchors`, which
/// are in document order. From the selection while it is on screen, wrapping
/// at either end. With none, or with one the reader has scrolled away from,
/// from the screen (`view`, top and bottom in the anchors' own units): Tab
/// takes the first thing on it and Shift+Tab the last, so the key lands on
/// what is being read, never back where the reader was five pages ago.
/// Parker, 2026-11-03: *"if they have something selected up 5 pages ... read
/// read read... TAB. the FIRST item on screen gets selected!"* An anchor with
/// no place (inside a closed dialog, or not painted yet) is never picked.
/// `None` when nothing fits: no decisions left to stamp says so by moving
/// nowhere.
pub fn pick(
    anchors: &[Anchor],
    from: Option<&str>,
    pick: Pick,
    stamped: &dyn Fn(&str) -> bool,
    view: (f32, f32),
) -> Option<usize> {
    let (view_top, view_bottom) = view;
    let (dir, decisions) = match pick {
        Pick::Target(d) => (d, false),
        Pick::Decision(d) => (d, true),
    };
    let fits = |a: &Anchor| {
        a.rect.is_some() && (!decisions || (a.concur_zone.is_some() && !stamped(&a.nid)))
    };
    let cands: Vec<usize> = (0..anchors.len()).filter(|&i| fits(&anchors[i])).collect();
    let y = |i: usize| anchors[i].rect.map_or(0.0, |r| r.y);
    let on_screen = |i: usize| {
        anchors[i]
            .rect
            .is_some_and(|r| r.y + r.h > view_top && r.y < view_bottom)
    };
    let cur = from
        .and_then(|nid| anchors.iter().position(|a| a.nid == nid))
        .filter(|&i| on_screen(i));
    let found = match cur {
        Some(cur) if dir > 0 => cands.iter().find(|&&i| i > cur).or(cands.first()),
        Some(cur) => cands.iter().rev().find(|&&i| i < cur).or(cands.last()),
        None if dir > 0 => cands
            .iter()
            .find(|&&i| y(i) >= view_top - 1.0)
            .or(cands.first()),
        None => cands
            .iter()
            .rev()
            .find(|&&i| y(i) < view_bottom)
            .or(cands.last()),
    };
    found.copied()
}

/// How long a new selection shows its wash in full, and then how long the
/// wash takes to fade; the ring stays after it. Parker, 2026-11-03: *"FULL
/// highlight lasts 1 second, then FADED over 1 second.. border persists"*.
pub const SELECTION_FULL: std::time::Duration = std::time::Duration::from_millis(1000);
pub const SELECTION_FADE: std::time::Duration = std::time::Duration::from_millis(1000);

/// Pure. How strong a selection's wash is `since` it was made: 1 for
/// [`SELECTION_FULL`], falling evenly to 0 over [`SELECTION_FADE`], and 0
/// from then on.
pub fn selection_glow(since: std::time::Duration) -> f32 {
    if since <= SELECTION_FULL {
        return 1.0;
    }
    let fading = (since - SELECTION_FULL).as_secs_f32() / SELECTION_FADE.as_secs_f32();
    (1.0 - fading).clamp(0.0, 1.0)
}

/// Pure. Where to scroll so `rect` reads comfortably: its top a sixth of the
/// way down the view. In view pixels from the document's top, or `None` when
/// it is already wholly in the middle four fifths of the view and moving
/// would only lose the reader's place.
pub fn into_view(rect: RectCss, map: &PageToView) -> Option<f32> {
    let k = map.px_per_css;
    let view_h = f32::from(map.clip.size.height);
    let scroll = f32::from(map.scroll);
    let top = rect.y * k - scroll;
    let bottom = top + rect.h * k;
    if top >= view_h * 0.1 && bottom <= view_h * 0.9 {
        return None;
    }
    Some((rect.y * k - view_h / 6.0).max(0.0))
}

/// What a press on the marks landed on.
#[derive(Clone, Debug, PartialEq)]
pub enum MarkHit {
    Open { nid: String, title: String },
    Concur(String),
}

/// Words the notes bar says, held twice: as the reader reads them on the bar,
/// and in English for the report the control socket hands to CLIs and
/// agents. Both are made when the words are said, because what they say (a
/// file that failed, an error the disk gave) cannot be asked again later.
#[derive(Clone, Debug, PartialEq)]
pub struct Words {
    shown: String,
    english: String,
}

impl Words {
    /// What `say` says in the reader's language, and again in English.
    pub fn said(say: impl Fn(crate::lang::Lang) -> String) -> Words {
        Words::said_in(crate::lang::current(), say)
    }

    /// [`Self::said`] for a reader of `shown`: the tests' way in, since the
    /// window's language is one process-wide value they must not move.
    fn said_in(shown: crate::lang::Lang, say: impl Fn(crate::lang::Lang) -> String) -> Words {
        Words {
            shown: say(shown),
            english: say(crate::lang::Lang::En),
        }
    }

    /// Words that read the same in every language: an error the system gave,
    /// or a sentence that stays English at its source.
    pub fn as_is(words: impl Into<String>) -> Words {
        let english = words.into();
        Words {
            shown: english.clone(),
            english,
        }
    }

    /// These words inside a sentence of their own, said in each language with
    /// the inner words in that same language.
    pub fn within(&self, say: impl Fn(crate::lang::Lang, &str) -> String) -> Words {
        Words {
            shown: say(crate::lang::current(), &self.shown),
            english: say(crate::lang::Lang::En, &self.english),
        }
    }

    /// As the bar draws them.
    pub fn shown(&self) -> &str {
        &self.shown
    }

    /// As the report carries them.
    pub fn english(&self) -> &str {
        &self.english
    }
}

/// What the bar last said, and in which voice.
#[derive(Clone, Debug, PartialEq)]
pub enum Said {
    /// Something happened as asked.
    Done(Words),
    /// Something is under way.
    Working(Words),
    /// Something was refused or failed: nothing was written.
    Refused(Words),
    /// A save going or gone as asked: in the report, never on the bar. The
    /// thing saved already shows it, and a status line that came and went
    /// on every save made the bar jump. Parker, 2026-12-11: *"the saved into
    /// html note is not sueful and causes an important persisten element ot
    /// jump around … the element being highlighted should be enough"*.
    Quiet(Words),
}

impl Said {
    fn words(&self) -> &Words {
        match self {
            Said::Done(w) | Said::Working(w) | Said::Refused(w) | Said::Quiet(w) => w,
        }
    }

    /// What the bar draws: the reader's language.
    pub fn text(&self) -> &str {
        self.words().shown()
    }

    /// What the report carries: English, because a CLI or an agent reads it.
    pub fn english(&self) -> &str {
        self.words().english()
    }
}

/// Where each part of the bar and the note box was painted, by the canvases
/// that recorded it.
type Zones = Rc<RefCell<Vec<(Bounds<Pixels>, Zone)>>>;

/// The note box's list as the last paint measured it: the height it was
/// given and the height its notes needed. `None` until a paint has said,
/// which is not the same as a list that fits.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ListRoom {
    pub view: Option<f32>,
    pub content: Option<f32>,
}

impl ListRoom {
    /// How far the list can turn back from its newest note, when known.
    pub fn back_max(&self) -> Option<f32> {
        Some((self.content? - self.view?).max(0.0))
    }
}

/// Where a layer's notes are written.
#[derive(Clone, Debug, PartialEq)]
pub enum Keeping {
    /// Into the brief itself, by 💾 save into file (and by ↪).
    File,
    /// Into TD's own store as each is written, for a Markdown document whose
    /// notes never go into it (see `md_notes.rs`). There is nothing to save,
    /// so the bar has no 💾, and the map names this path and lines.
    Store(std::path::PathBuf),
}

/// The pictures pasted onto a document's elements, as the layer knows them
/// (see `doc_images.rs`). Kept by TD for a brief and a Markdown file alike,
/// and kept at once: there is nothing to save.
#[derive(Clone, Debug, PartialEq)]
pub enum Pictures {
    /// Not read yet. Nothing is claimed about them, and a picture pasted now
    /// is refused in words rather than numbered against a list nobody read.
    Unread,
    /// The list, as read from or written to `folder`.
    Kept {
        folder: std::path::PathBuf,
        list: DocImages,
    },
    /// The list cannot be read. Said in the box; nothing is written over it.
    Unreadable(Words),
}

/// A picture pasted into a note box, for the view to keep: its bytes or files
/// go to `folder`, onto the element `nid`, off the main thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Attaching {
    pub folder: std::path::PathBuf,
    pub doc: std::path::PathBuf,
    pub nid: String,
    pub picture: PastedPicture,
    pub ts: String,
}

/// A picture's delete, pressed in the note box, for the view to carry out.
#[derive(Clone, Debug, PartialEq)]
pub struct Unattaching {
    pub folder: std::path::PathBuf,
    pub doc: std::path::PathBuf,
    pub nid: String,
    pub n: u32,
}

/// What a paste into a note box did.
#[derive(Clone, Debug, PartialEq)]
pub enum Pasting {
    /// Not the layer's: no note is being written.
    Pass,
    /// Taken, with nothing more for the view to do.
    Took,
    /// A picture, for the view to keep.
    Attach(Attaching),
}

/// A document's notes, as TD shows them over it: a brief's over its page,
/// a Markdown file's over its column.
pub struct NotesLayer {
    /// The page's `NOTES_FILE`, what the map's header names.
    label: String,
    reading_summary: String,
    keeping: Keeping,
    /// The document the notes are on: whose pictures TD keeps.
    doc: std::path::PathBuf,
    pictures: Pictures,
    /// What the file held when it was last read.
    base: Shown,
    concur: ConcurSupport,
    /// The edits made here and not yet saved, oldest first.
    pending: Vec<NoteEdit>,
    md_frame: Option<super::md_notes::Frame>,
    md_contexts: Vec<super::md_notes::evidence::EditContext>,
    /// `base` with `pending` applied: what the page shows. `None` unless the
    /// file's notes can be shown at all.
    applied: Option<(NoteMap, ConcurMap)>,
    /// Whether a save into this file could be made, and in words why not.
    writable: Result<(), Refusal>,
    note_box: Option<NoteBox>,
    /// What was typed on a passage and not yet added, by its anchor, while
    /// the box is shut or on another passage.
    drafts: HashMap<String, EditBuffer>,
    /// The anchor the keyboard is on, by id: Tab and `]` move it, Enter writes
    /// a note on it and `c` stamps it ([`Self::select`]). `None` until a key
    /// has picked one.
    selected: Option<String>,
    /// When the keyboard last moved the selection: its wash shows in full,
    /// then fades, and the ring stays ([`selection_glow`]).
    selected_at: Option<std::time::Instant>,
    said: Option<Said>,
    /// What came of the last ↪, kept apart from persistence status:
    /// the save's own progress would otherwise write over where the notes
    /// landed before anyone had read it.
    sent: Option<Said>,
    /// A save is running: another waits for it.
    saving: bool,
    saving_count: usize,
    /// The file is not on disk any more. The page stays up; saving is off.
    gone: bool,
    /// Escape was pressed once with edits unsaved, and the bar said so: the
    /// next Escape closes the document without them.
    close_warned: bool,
    /// Alt is held: while the pointer is over the document, every anchor is
    /// outlined and takes a press. Parker, 2026-09-25: *"If I hold alt
    /// hovering over the md file ... it will show BOXES where I can click to
    /// add comments to each element"*.
    revealing: bool,
    /// How many outlined boxes and 💬 the last paint drew, for the report:
    /// what reached the screen, which is not always what a press would find.
    drawn: std::cell::Cell<(usize, usize)>,
    zones: Zones,
    /// The open box's list, as the last paint measured it, for the wheel.
    room: Rc<std::cell::Cell<ListRoom>>,
}

/// What a press on the layer did.
#[derive(Debug, PartialEq)]
pub enum LayerPress {
    /// Not the layer's: the page under it may have it.
    Pass,
    /// Taken, with nothing more for the view to do.
    Took,
    /// A submitted annotation changed: the view must persist it now.
    Edited,
    /// The bar's ↪: the map goes to the pane the brief sits beside, which
    /// only the workspace can reach. Sending never writes the file.
    Send(Sending),
    /// A picture's delete in the note box: the view takes it off the list
    /// and deletes its file, off the main thread.
    Unattach(Unattaching),
}

/// What a press on ↪ sends, including any annotations whose write failed.
#[derive(Clone, Debug, PartialEq)]
pub struct Sending {
    /// The map as shown, unsaved edits and all: copy map's text.
    pub map: String,
    /// Edits whose automatic write failed; sending does not retry that write.
    pub unsaved: usize,
    /// Pictures the map lists, or `None` while that is not known.
    pub pictures: Option<usize>,
}

/// What the bar adds to "in the agent's prompt, not sent": the pictures that
/// went, because an agent's prompt folds a long paste into one line and this
/// is where a person sees them go, and the edits a failed write kept out of
/// the file. Pictures not known are not claimed.
pub fn landed_counts(l: crate::lang::Lang, unsaved: usize, pictures: Option<usize>) -> String {
    let ui = l.strings().ui;
    let pictures = match pictures {
        None | Some(0) => String::new(),
        Some(n) => l.count(&ui.doc_pictures, n),
    };
    let unsaved = match unsaved {
        0 => String::new(),
        n => l.count(&ui.doc_unsaved, n),
    };
    format!("{pictures}{unsaved}")
}

fn rect_css(x: f32, y: f32, w: f32, h: f32) -> RectCss {
    RectCss { x, y, w, h }
}

/// Pure. The anchor a pointer is over, by its own box or its button's.
fn hot(anchor: &Anchor, map: &PageToView, at: Option<Point<Pixels>>) -> bool {
    let Some(at) = at else { return false };
    [anchor.rect, button_rect(anchor)]
        .into_iter()
        .flatten()
        .filter_map(|r| place(r, map))
        .any(|b| b.contains(&at))
}

/// The page's own (hidden) button, else where notes.css would put it.
fn button_rect(anchor: &Anchor) -> Option<RectCss> {
    anchor.button.or_else(|| {
        anchor.rect.map(|r| {
            rect_css(
                r.x + r.w - BUTTON_INSET_CSS - BUTTON_CSS,
                r.y + BUTTON_INSET_CSS,
                BUTTON_CSS,
                BUTTON_CSS,
            )
        })
    })
}

/// notes.js's `ta.value.trim()`.
fn trimmed(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

impl NotesLayer {
    /// What the page's own notes would show, read from the bytes the page
    /// was drawn from. `notes_file` and `concur` come from the brief's own
    /// notes.js as it ran in the engine; `tagged` is how many anchors it made.
    pub fn new(
        read: NotesRead,
        notes_file: Option<String>,
        concur: ConcurSupport,
        tagged: u32,
        path: &Path,
    ) -> NotesLayer {
        let label = notes_file.unwrap_or_else(|| {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        let (base, writable) = Self::judge(read, tagged, path);
        let mut layer = NotesLayer {
            label,
            reading_summary: String::new(),
            keeping: Keeping::File,
            doc: path.to_path_buf(),
            pictures: Pictures::Unread,
            base,
            concur,
            pending: Vec::new(),
            md_frame: None,
            md_contexts: Vec::new(),
            applied: None,
            writable,
            note_box: None,
            drafts: HashMap::new(),
            selected: None,
            selected_at: None,
            said: None,
            sent: None,
            saving: false,
            saving_count: 0,
            gone: false,
            close_warned: false,
            revealing: false,
            drawn: std::cell::Cell::new((0, 0)),
            zones: Rc::new(RefCell::new(Vec::new())),
            room: Rc::new(std::cell::Cell::new(ListRoom::default())),
        };
        layer.refresh();
        layer
    }

    /// A Markdown document's notes, as TD's store holds them for `doc`. A
    /// store that cannot be read shows its reason and takes no notes: writing
    /// over it would lose whatever it holds.
    pub fn for_markdown(doc: &Path, read: Result<NoteMap, String>) -> NotesLayer {
        let label = doc
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (base, writable) = match read {
            Ok(notes) => (
                Shown::Notes {
                    notes,
                    concurs: ConcurMap::default(),
                },
                Ok(()),
            ),
            Err(why) => (
                Shown::Unreadable(why.clone()),
                Err(Refusal::Unreadable(why)),
            ),
        };
        let mut layer = NotesLayer {
            label,
            reading_summary: String::new(),
            keeping: Keeping::Store(doc.to_path_buf()),
            doc: doc.to_path_buf(),
            pictures: Pictures::Unread,
            base,
            concur: ConcurSupport::NotSupported,
            pending: Vec::new(),
            md_frame: None,
            md_contexts: Vec::new(),
            applied: None,
            writable,
            note_box: None,
            drafts: HashMap::new(),
            selected: None,
            selected_at: None,
            said: None,
            sent: None,
            saving: false,
            saving_count: 0,
            gone: false,
            close_warned: false,
            revealing: false,
            drawn: std::cell::Cell::new((0, 0)),
            zones: Rc::new(RefCell::new(Vec::new())),
            room: Rc::new(std::cell::Cell::new(ListRoom::default())),
        };
        layer.refresh();
        layer
    }

    /// Alt held, or let go. Answers whether that changed anything, for the
    /// view to repaint only then.
    pub fn reveal(&mut self, on: bool) -> bool {
        let changed = self.revealing != on;
        self.revealing = on;
        changed
    }

    /// Whether Alt is held.
    pub fn revealing(&self) -> bool {
        self.revealing
    }

    /// Whether the notes go into TD's store rather than the file.
    pub fn in_store(&self) -> bool {
        matches!(self.keeping, Keeping::Store(_))
    }

    /// The document whose notes TD's store keeps, when it does.
    pub fn store_doc(&self) -> Option<&Path> {
        match &self.keeping {
            Keeping::Store(doc) => Some(doc),
            Keeping::File => None,
        }
    }

    /// TD's store, read again with the document: what it holds is what the
    /// edits still waiting are shown on top of, as a brief's are rebased. A
    /// keep in flight is left to land, since it read the store after this did
    /// or will.
    pub fn rekept(&mut self, read: Result<NoteMap, String>) {
        if self.saving {
            return;
        }
        match read {
            Ok(notes) => {
                self.base = Shown::Notes {
                    notes,
                    concurs: ConcurMap::default(),
                };
                self.writable = Ok(());
            }
            Err(why) => {
                self.base = Shown::Unreadable(why.clone());
                self.writable = Err(Refusal::Unreadable(why));
            }
        }
        self.refresh();
    }

    /// What the bytes show, and whether a save could be made into them.
    fn judge(read: NotesRead, tagged: u32, path: &Path) -> (Shown, Result<(), Refusal>) {
        let hidden = read.regions.island_after_script();
        let no_script = read.regions.notes_js.is_none() && tagged == 0;
        let torn = read.regions.notes.is_some_and(|i| i.close_end.is_none());
        let base = match read.notes {
            None => Shown::NoIsland,
            Some(_) if hidden => Shown::AfterScript,
            Some(_) if no_script => Shown::NoScript,
            Some(Err(e)) => Shown::Unreadable(e.0),
            // A concurs island a browser cannot read is an empty one to it.
            Some(Ok(notes)) => Shown::Notes {
                notes,
                concurs: read.concurs.unwrap_or_default(),
            },
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let writable = match &base {
            Shown::NoIsland => Err(Refusal::NoIsland),
            Shown::AfterScript => Err(Refusal::IslandAfterScript),
            Shown::NoScript => Err(Refusal::NoScript),
            Shown::Unreadable(why) => Err(Refusal::Unreadable(why.clone())),
            Shown::Notes { .. } => match read.format {
                Some(f) if f != FORMAT => Err(Refusal::UnknownFormat(f)),
                _ if name.starts_with('_') => Err(Refusal::BuildInput(name)),
                _ if torn => Err(Refusal::TornIsland),
                _ => Ok(()),
            },
        };
        (base, writable)
    }

    /// A new render of the same brief took this one's place: what was being
    /// written here comes along, the waiting edits, the open note box and
    /// its draft, and what the bar last said.
    pub fn carry_from(&mut self, old: NotesLayer) {
        self.pending = old.pending;
        self.md_contexts = old.md_contexts;
        self.said = old.said;
        self.sent = old.sent;
        self.saving = old.saving;
        self.saving_count = old.saving_count;
        self.note_box = old.note_box;
        self.drafts = old.drafts;
        // The pictures are TD's, not the page's: a new render of the same
        // brief has the same ones.
        self.pictures = old.pictures;
        self.refresh();
    }

    // ── pictures ─────────────────────────────────────────────────────────────

    /// The document's list of pictures, read from `folder`, or why it cannot
    /// be. From now on a picture pasted here is numbered against it.
    pub fn pictures_read(&mut self, folder: std::path::PathBuf, read: Result<DocImages, Words>) {
        self.pictures = match read {
            Ok(list) => Pictures::Kept { folder, list },
            Err(why) => Pictures::Unreadable(why),
        };
    }

    /// Whether the document's list of pictures has been read, or found
    /// unreadable: until then there is nothing to say about them.
    pub fn pictures_known(&self) -> bool {
        !matches!(self.pictures, Pictures::Unread)
    }

    /// The pictures on one anchor, oldest first; none until the list is read.
    fn pictures_on(&self, nid: &str) -> &[DocImage] {
        match &self.pictures {
            Pictures::Kept { list, .. } => list.on(nid),
            _ => &[],
        }
    }

    /// The open box's `i`th picture's delete, for the view to carry out.
    fn unattaching(&self, i: usize) -> Option<Unattaching> {
        let nid = self.note_box.as_ref()?.nid.clone();
        let Pictures::Kept { folder, list } = &self.pictures else {
            return None;
        };
        let n = list.on(&nid).get(i)?.n;
        Some(Unattaching {
            folder: folder.clone(),
            doc: self.doc.clone(),
            nid,
            n,
        })
    }

    /// What a picture paste came to, once the view has kept it: the list as
    /// it is now, and which number the picture has, or why it was not kept.
    pub fn attached(&mut self, kept: Result<(DocImages, Vec<Attached>), Words>) {
        match kept {
            Ok((list, attached)) => {
                if let Pictures::Kept { list: have, .. } = &mut self.pictures {
                    *have = list;
                }
                let named = |already: bool| -> Vec<String> {
                    attached
                        .iter()
                        .filter_map(|a| match *a {
                            Attached::New(n) if !already => Some(format!("[doc-image #{n}]")),
                            Attached::Already(n) if already => Some(format!("[doc-image #{n}]")),
                            _ => None,
                        })
                        .collect()
                };
                let (new, old) = (named(false), named(true));
                let labels = |l: &[String]| l.join(", ");
                let words = Words::said(|l| {
                    let t = &l.strings().parts;
                    let mut said = Vec::new();
                    if !new.is_empty() {
                        said.push(fill(t.notes_attached_as, &[("labels", &labels(&new))]));
                    }
                    if !old.is_empty() {
                        said.push(fill(
                            t.notes_already_attached_as,
                            &[("labels", &labels(&old))],
                        ));
                    }
                    said.join(" · ")
                });
                self.said = (!new.is_empty() || !old.is_empty()).then_some(Said::Done(words));
            }
            Err(why) => self.said = Some(Said::Refused(why)),
        }
    }

    /// A picture's delete, once the view has carried it out: the list as it
    /// is now, or why the picture is still there.
    pub fn unattached(&mut self, kept: Result<DocImages, Words>) {
        match kept {
            Ok(list) => {
                if let Pictures::Kept { list: have, .. } = &mut self.pictures {
                    *have = list;
                }
                self.said = None;
            }
            Err(why) => self.said = Some(Said::Refused(why)),
        }
    }

    /// Each anchor's pictures as the map lists them: the label and the full
    /// path, and a picture whose file is not on this disk says so rather than
    /// sending an agent to open nothing.
    ///
    /// The path is in brackets because a bare one does not reach the agent.
    /// Claude Code cuts a paste at every space before a `/` and at every line
    /// break, and any piece ending in `.png`, `.jpg`, `.jpeg`, `.gif` or
    /// `.webp` is lifted out as an attachment. Measured on 2.1.296: two
    /// pictures arrived as `[Image #1] [Image #2]` above the map, each
    /// `[doc-image #n]` left with no path, nothing to say which picture was on
    /// which element, and every note holding a path cut in two. In brackets no
    /// piece ends in a picture's extension, so the map arrives as written.
    fn picture_lines(&self) -> PictureLines {
        let Pictures::Kept { folder, list } = &self.pictures else {
            return PictureLines::new();
        };
        list.on
            .iter()
            .filter(|(_, imgs)| !imgs.is_empty())
            .map(|(nid, imgs)| {
                let lines = imgs
                    .iter()
                    .map(|img| {
                        let path = doc_images::path_of(folder, img);
                        let gone = if img.here {
                            ""
                        } else {
                            " (not on this machine)"
                        };
                        format!("{} ({}){gone}", img.label(), path.display())
                    })
                    .collect();
                (nid.clone(), lines)
            })
            .collect()
    }

    /// The file changed on disk and its layout did not: another writer
    /// changed only its notes. They become what the page is shown on top
    /// of; the edits waiting here stay, because they are deltas.
    pub fn rebase(&mut self, read: NotesRead, tagged: u32, path: &Path) {
        let (base, writable) = Self::judge(read, tagged, path);
        self.base = base;
        self.writable = writable;
        self.gone = false;
        self.refresh();
    }

    /// The file is gone from disk, or back.
    pub fn set_gone(&mut self, gone: bool) {
        self.gone = gone;
    }

    /// Recompute what the page shows: the file's notes with the waiting
    /// edits on top, leniently — an edit the next save would refuse still
    /// shows here, so the words are there to read and copy.
    fn refresh(&mut self) {
        self.close_warned = false;
        self.applied = match &self.base {
            Shown::Notes { notes, concurs } => {
                let (mut n, mut c) = (notes.clone(), concurs.clone());
                let supported = self.concur == ConcurSupport::Supported;
                for (i, e) in self.pending.iter().enumerate() {
                    let _ = apply(
                        &mut n,
                        &mut c,
                        std::slice::from_ref(e),
                        &[nid_of(e)],
                        supported,
                    );
                    if let Some(context) = self.md_contexts.get(i) {
                        super::md_notes::evidence::enrich_last(&mut n, e, context);
                    }
                }
                Some((n, c))
            }
            _ => None,
        };
    }

    #[cfg(test)]
    pub fn shown(&self) -> &Shown {
        &self.base
    }

    pub fn note_box(&self) -> Option<&NoteBox> {
        self.note_box.as_ref()
    }

    fn notes(&self) -> Option<&NoteMap> {
        self.applied.as_ref().map(|(n, _)| n)
    }

    /// The concurs a browser draws: none on a brief whose notes.js predates
    /// them, whatever an island holds.
    fn concurs(&self) -> Option<&ConcurMap> {
        match (&self.applied, self.concur) {
            (Some((_, c)), ConcurSupport::Supported) => Some(c),
            _ => None,
        }
    }

    pub fn set_markdown_frame(&mut self, frame: super::md_notes::Frame) {
        self.md_frame = Some(frame);
    }

    pub fn markdown_contexts(&self) -> Vec<super::md_notes::evidence::EditContext> {
        self.md_contexts.clone()
    }

    /// The notes on one anchor, saved and waiting.
    pub fn count_on(&self, nid: &str) -> usize {
        self.notes().map_or(0, |n| n.on(nid).len())
    }

    /// Edits made here and not yet in the file.
    pub fn unsaved(&self) -> usize {
        self.pending.len()
    }

    /// Why this page takes no notes, in words, or `None` when it shows them.
    /// English: the report's field; the bar says [`Self::read_only_in`].
    pub fn read_only(&self) -> Option<String> {
        self.read_only_in(crate::lang::Lang::En)
    }

    /// [`Self::read_only`] in `l`. An unreadable island's reason stays in
    /// the English it was written in (see [`Refusal::say`]).
    pub fn read_only_in(&self, l: crate::lang::Lang) -> Option<String> {
        let t = &l.strings().parts;
        match &self.base {
            Shown::NoIsland => Some(t.notes_ro_no_island.into()),
            Shown::AfterScript => Some(t.notes_ro_after_script.into()),
            Shown::NoScript => Some(t.notes_ro_no_script.into()),
            Shown::Unreadable(why) => Some(fill(t.notes_ro_why, &[("why", why)])),
            Shown::Notes { .. } => None,
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// Why no note can be added or taken away here, in words, or `Ok`. In
    /// English, because the control socket answers with it.
    pub fn can_edit(&self) -> Result<(), String> {
        self.can_edit_in(crate::lang::Lang::En)
    }

    /// [`Self::can_edit`], in `l`.
    pub fn can_edit_in(&self, l: crate::lang::Lang) -> Result<(), String> {
        if let Err(r) = &self.writable {
            return Err(r.say(l));
        }
        if self.gone {
            return Err(l.strings().parts.notes_file_gone_sentence.into());
        }
        Ok(())
    }

    /// Why a save cannot be made now, in words, or `Ok` when it can. In
    /// English, because the control socket answers with it; a save pressed
    /// in the bar is refused in [`Self::can_save_in`]'s words.
    pub fn can_save(&self) -> Result<(), String> {
        self.can_save_in(crate::lang::Lang::En)
    }

    /// [`Self::can_save`], in `l`.
    pub fn can_save_in(&self, l: crate::lang::Lang) -> Result<(), String> {
        let t = &l.strings().parts;
        self.can_edit_in(l)?;
        if self.saving {
            return Err(t.notes_save_running.into());
        }
        if self.pending.is_empty() {
            return Err(t.notes_nothing_to_save.into());
        }
        Ok(())
    }

    /// Whether a draft is open to type into: every key goes to it.
    pub fn has_caret(&self) -> bool {
        self.note_box.as_ref().is_some_and(|b| !b.gone) && self.can_delete()
    }

    /// Whether the open box's notes can be deleted: an edit can be made, on
    /// words still in the file or gone from it.
    fn can_delete(&self) -> bool {
        self.note_box.is_some() && self.writable.is_ok() && !self.gone
    }

    /// The bar's counts, as a browser's notebar counts them: notes on the
    /// page's anchors, and every concur, where the brief takes concurs. A
    /// Markdown document counts every note it keeps, those on words the file
    /// no longer has included, because its map carries them too.
    pub fn counts(&self, anchors: &[Anchor]) -> (usize, Option<usize>) {
        let notes = match (&self.keeping, self.notes()) {
            (Keeping::Store(_), Some(n)) => n.count(),
            _ => anchors.iter().map(|a| self.count_on(&a.nid)).sum(),
        };
        (notes, self.concurs().map(ConcurMap::count))
    }

    /// The map notes.js's copy map would give for this page, unsaved notes
    /// included as the brief's own copy map includes them. `None` when the
    /// page shows no notes; empty of blocks when it has none yet.
    pub fn set_reading_summary(&mut self, summary: String) {
        self.reading_summary = summary;
    }

    pub fn map(&self, anchors: &[Anchor]) -> Option<String> {
        let notes = self.notes()?;
        let pictures = self.picture_lines();
        let mut map = if let Keeping::Store(doc) = &self.keeping {
            let lines: Vec<(&str, &str, Option<u32>)> = anchors
                .iter()
                .map(|a| (a.nid.as_str(), a.title.as_str(), a.line))
                .collect();
            super::md_notes::build_map(doc, notes, &lines, &pictures)
        } else {
            let empty = ConcurMap::default();
            let pairs: Vec<(&str, &str)> = anchors
                .iter()
                .map(|a| (a.nid.as_str(), a.title.as_str()))
                .collect();
            build_map_with(
                &self.label,
                notes,
                self.concurs().unwrap_or(&empty),
                &pairs,
                &pictures,
            )
        };
        // A list that cannot be read is not a document with no pictures.
        if let Pictures::Unreadable(why) = &self.pictures {
            map.push_str(&format!("\nPictures not listed here: {}\n", why.english()));
        }
        map.push_str(&self.reading_summary);
        Some(map)
    }

    /// How many pictures are pasted onto this document's elements, or
    /// `None` while that is not known: unread is not none.
    pub fn picture_count(&self) -> Option<usize> {
        match &self.pictures {
            Pictures::Kept { list, .. } => Some(list.count()),
            _ => None,
        }
    }

    /// Whether there is anything to copy: the brief disables its own copy
    /// map until a note or a concur exists, and a picture is something too.
    fn mappable(&self, anchors: &[Anchor]) -> bool {
        let (notes, concurs) = self.counts(anchors);
        let pictures = self.picture_count().unwrap_or(0);
        self.notes().is_some()
            && (notes + concurs.unwrap_or(0) + pictures > 0 || !self.reading_summary.is_empty())
    }

    /// The bar's ↪, when it is drawn: its words, and whether it can be
    /// pressed. `beside` names the agent pane the brief sits beside — "agent",
    /// or that pane's name when the tab holds more than one — and `None`
    /// means there is none, so there is no button: a brief with nobody beside
    /// it has nobody to send to. A page that shows no notes has no map to
    /// send, and draws none either.
    ///
    /// In English, as the report's `send_to`; the bar draws
    /// [`Self::send_button_in`].
    pub fn send_button(&self, anchors: &[Anchor], beside: Option<&str>) -> Option<(String, bool)> {
        self.send_button_in(anchors, beside, crate::lang::Lang::En)
    }

    /// [`Self::send_button`]'s words in `l`: one whole sentence for each
    /// verb, so a language puts the name where its grammar wants it.
    pub fn send_button_in(
        &self,
        anchors: &[Anchor],
        beside: Option<&str>,
        l: crate::lang::Lang,
    ) -> Option<(String, bool)> {
        let who = beside?;
        self.notes()?;
        let t = &l.strings().parts;
        Some((
            fill(t.notes_send_button_send, &[("who", who)]),
            self.mappable(anchors),
        ))
    }

    /// The first-time line drawn above the bar, in `l`: how to note, how to
    /// see what takes a note, how to stamp and how to send, for somebody
    /// opening their first brief. `None` once there is anything on the page
    /// (a note, orphans included, a concur, a picture or an edit waiting),
    /// on a page that takes no notes or cannot be edited, and while the
    /// pictures are not yet read: unread is not none, and a line that
    /// appears late is better than one that tells a person with pictures
    /// on the page how to begin. The stamp clause needs a page that takes
    /// concurs; the send clause needs somebody beside the document, named
    /// as ↪ names them.
    pub fn first_time_line_in(&self, beside: Option<&str>, l: crate::lang::Lang) -> Option<String> {
        let notes = self.notes()?;
        if self.read_only_in(l).is_some() || self.can_edit_in(l).is_err() {
            return None;
        }
        let concurs = self.concurs().map_or(0, ConcurMap::count);
        if notes.count() + concurs > 0 || !self.pending.is_empty() {
            return None;
        }
        if self.picture_count() != Some(0) {
            return None;
        }
        let t = &l.strings().parts;
        let mut clauses = vec![
            t.notes_first_note.to_string(),
            t.notes_first_alt.to_string(),
        ];
        if self.concurs().is_some() {
            clauses.push(t.notes_first_stamp.to_string());
        }
        if let Some(who) = beside {
            clauses.push(fill(t.notes_first_send, &[("who", who)]));
        }
        Some(clauses.join(" · "))
    }

    /// The same map as copy map, with the count of edits whose write failed.
    /// Sending is independent of persistence: submitting an annotation saves it.
    pub fn send(&self, anchors: &[Anchor]) -> Option<Sending> {
        if !self.mappable(anchors) {
            return None;
        }
        Some(Sending {
            map: self.map(anchors)?,
            unsaved: self.unsaved(),
            pictures: self.picture_count(),
        })
    }

    /// What came of a ↪, said on its own line of the bar.
    pub fn say_sent(&mut self, said: Said) {
        self.sent = Some(said);
    }

    /// Pure. Everything the layer draws for these anchors through this
    /// mapping, and which of them the pointer lights. Nothing for an anchor
    /// with no place (inside a closed dialog), nothing scrolled out of the
    /// view, and nothing at all on a page that shows no notes.
    pub fn marks(
        &self,
        anchors: &[Anchor],
        map: &PageToView,
        pointer: Option<Point<Pixels>>,
    ) -> Vec<Mark> {
        let mut out = Vec::new();
        if let Some(a) = self.selected(anchors) {
            if let Some(at) = a.rect.and_then(|r| place(r, map)) {
                out.push(Mark::Selected { at });
            }
        }
        if self.notes().is_none() {
            return out;
        }
        // Only while the pointer is over the document: Alt held over the
        // terminal beside it is the terminal's.
        let reveal = self.revealing && pointer.is_some();
        if reveal {
            for a in anchors {
                if let Some(at) = a.rect.and_then(|r| place(r, map)) {
                    out.push(Mark::Target {
                        nid: a.nid.clone(),
                        title: a.title.clone(),
                        at,
                    });
                }
            }
        }
        for a in anchors {
            let Some(rect) = a.rect else { continue };
            // A picture is something on the element as much as a note is: an
            // element holding only a screenshot shows it holds something.
            let count = self.count_on(&a.nid) + self.pictures_on(&a.nid).len();
            if count > 0 {
                if let Some(at) = place(rect_css(rect.x, rect.y, RULE_CSS, rect.h), map) {
                    out.push(Mark::Rule { at });
                }
            }
            if let (Some(zone), Some(concurs)) = (a.concur_zone, self.concurs()) {
                if concurs.has(&a.nid) {
                    let pose = stamp_pose(&a.nid);
                    let o = STAMP_OVERHANG_CSS;
                    let r = rect_css(
                        zone.x - o + pose.dx,
                        zone.y - o + pose.dy,
                        zone.w + 2.0 * o,
                        zone.h + 2.0 * o,
                    );
                    if let Some(at) = place(r, map) {
                        out.push(Mark::Stamp {
                            nid: a.nid.clone(),
                            at,
                            degrees: pose.degrees,
                        });
                    }
                } else if let Some(at) = place(zone, map) {
                    out.push(Mark::ConcurSpace {
                        nid: a.nid.clone(),
                        at,
                    });
                }
            }
            let open = self.note_box.as_ref().is_some_and(|b| b.nid == a.nid);
            let typed = self.drafts.contains_key(&a.nid);
            if count > 0 || open || typed || reveal || hot(a, map, pointer) {
                if let Some(at) = button_rect(a).and_then(|r| place(r, map)) {
                    out.push(Mark::Button {
                        nid: a.nid.clone(),
                        title: a.title.clone(),
                        at,
                        count,
                        open,
                    });
                }
            }
        }
        out
    }

    /// The nids the pointer lights: a change here is a change in what is
    /// drawn, and nothing else about a move is.
    pub fn lit(
        anchors: &[Anchor],
        map: &PageToView,
        pointer: Option<Point<Pixels>>,
    ) -> Vec<String> {
        anchors
            .iter()
            .filter(|a| hot(a, map, pointer))
            .map(|a| a.nid.clone())
            .collect()
    }

    // ── notes, added and taken away ─────────────────────────────────────────

    /// A wheel turn while the note box is open turns its notes, never the
    /// page under it. `dy` is the turn in pixels, positive towards the top.
    /// `None` when no box is open; otherwise whether the notes moved.
    pub fn wheel_box(&mut self, dy: f32) -> Option<bool> {
        let b = self.note_box.as_mut()?;
        let was = b.back;
        let next = (b.back + dy).max(0.0);
        b.back = match self.room.get().back_max() {
            Some(max) => next.min(max),
            None => next,
        };
        Some((b.back - was).abs() > f32::EPSILON)
    }

    /// The open box's notes, turned from the keyboard: a step is an arrow's
    /// worth, and a page is nine tenths of the list as last measured. Before
    /// it has been measured a page is a step, the least that can be wrong.
    fn turn_box(&mut self, mv: GlowMove) {
        let step = crate::docopen::DOC_ARROW_STEP;
        let (dir, by) = match mv {
            GlowMove::Step(dir) => (dir, step),
            GlowMove::Page(dir) => (dir, self.room.get().view.map_or(step, |h| h * 0.9)),
        };
        self.wheel_box(-f32::from(dir) * by);
    }

    /// Open the note box on an anchor, with what was last typed on it and not
    /// added.
    pub fn open(&mut self, nid: String, title: String) {
        if self.note_box.as_ref().is_some_and(|b| b.nid == nid) {
            return;
        }
        self.shut_box();
        let draft = self.drafts.remove(&nid).unwrap_or_default();
        self.note_box = Some(NoteBox {
            nid,
            title,
            draft,
            gone: false,
            back: 0.0,
        });
    }

    /// Shut the note box and keep what was typed in it: Escape, or a press
    /// beside the box, is easy to do by accident. Answers whether it was open.
    fn shut_box(&mut self) -> bool {
        let Some(b) = self.note_box.take() else {
            return false;
        };
        if !trimmed(&b.draft.text()).is_empty() {
            self.drafts.insert(b.nid, b.draft);
        }
        true
    }

    /// The notes typed and not added, the open box's among them.
    fn unadded(&self) -> usize {
        let open = self.note_box.as_ref();
        self.drafts.len() + usize::from(open.is_some_and(|b| !trimmed(&b.draft.text()).is_empty()))
    }

    /// Move the keyboard's selection ([`pick`]) and answer the box it landed
    /// on, for the view to bring into sight. `None` leaves the selection
    /// where it was.
    pub fn select(&mut self, anchors: &[Anchor], how: Pick, view: (f32, f32)) -> Option<RectCss> {
        let stamped = |nid: &str| self.concurs().is_some_and(|c| c.has(nid));
        let i = pick(anchors, self.selected.as_deref(), how, &stamped, view)?;
        self.selected = Some(anchors[i].nid.clone());
        self.selected_at = Some(std::time::Instant::now());
        anchors[i].rect
    }

    /// Escape, with no note box open: let go of the selection. Answers
    /// whether there was one.
    pub fn unselect(&mut self) -> bool {
        self.selected.take().is_some()
    }

    /// The anchor the keyboard is on, while it is still on the page.
    pub fn selected<'a>(&self, anchors: &'a [Anchor]) -> Option<&'a Anchor> {
        let nid = self.selected.as_deref()?;
        anchors.iter().find(|a| a.nid == nid)
    }

    /// Enter: open the note box on the selected anchor. Answers whether there
    /// was one to open it on.
    pub fn open_selected(&mut self, anchors: &[Anchor]) -> bool {
        let Some(a) = self.selected(anchors) else {
            return false;
        };
        let (nid, title) = (a.nid.clone(), a.title.clone());
        self.open(nid, title);
        true
    }

    /// Open the note box on notes whose words the file no longer has, to
    /// read them and delete them.
    pub fn open_gone(&mut self, nid: String, title: String) {
        self.shut_box();
        self.note_box = Some(NoteBox {
            nid,
            title,
            draft: EditBuffer::default(),
            gone: true,
            back: 0.0,
        });
    }

    /// Notes kept on words a Markdown file no longer has, by id, with the
    /// title each was written against: none on a brief, whose notes on a
    /// missing anchor are the page's business.
    pub fn orphans(&self, anchors: &[Anchor]) -> Vec<(String, String)> {
        let (Keeping::Store(_), Some(notes)) = (&self.keeping, self.notes()) else {
            return Vec::new();
        };
        notes
            .0
            .iter()
            .map(|(nid, _)| nid)
            .filter(|nid| !anchors.iter().any(|a| a.nid == *nid))
            .filter_map(|nid| {
                let list = notes.on(nid);
                let first = list.first()?;
                Some((nid.to_string(), first.title.unwrap_or(nid).to_string()))
            })
            .collect()
    }

    /// A close asked for with edits not saved, or a note typed and not added — Escape, the ✕, the control
    /// socket, a link or a click that would put another document in its
    /// place: the first says so and keeps the document open, the second lets
    /// it go. A habit of closing is not a decision to throw notes away.
    /// Answers whether it kept the document open.
    pub fn guard_close(&mut self) -> bool {
        let n = self.pending.len() + self.unadded();
        if n == 0 || self.close_warned {
            return false;
        }
        self.close_warned = true;
        self.said = Some(Said::Refused(Words::said(|l| {
            l.count(&l.strings().parts.notes_close_not_kept_n, n)
        })));
        true
    }

    /// Escape: the note box closes before anything else does. Answers
    /// whether it was open.
    pub fn escape(&mut self) -> bool {
        self.shut_box()
    }

    /// A key, while the note box is open. Escape closes it; Ctrl+Enter adds
    /// the draft as a note, as the brief's own dialog does; Enter starts a
    /// new line; anything else edits the draft. Answers whether the layer
    /// took the key, which it always does while the box is open.
    pub fn key(&mut self, ks: &Keystroke, now: SystemTime) -> bool {
        if self.note_box.is_none() {
            return false;
        }
        let m = &ks.modifiers;
        if ks.key == "escape" {
            return self.shut_box();
        }
        self.close_warned = false;
        // The square's chords turn the notes while the box is over it, and
        // plain PageUp/PageDown do too: the draft has no use for them.
        let plain = !m.control && !m.alt && !m.shift && !m.platform;
        let turn = match ks.key.as_str() {
            "pageup" if plain => Some(GlowMove::Page(-1)),
            "pagedown" if plain => Some(GlowMove::Page(1)),
            _ => crate::keylayer::glow_chord(&ks.key, m.control, m.shift, m.alt),
        };
        if let Some(mv) = turn {
            self.turn_box(mv);
            return true;
        }
        if !self.has_caret() {
            return true;
        }
        if ks.key == "enter" && (m.control || m.platform) {
            self.add(now);
            return true;
        }
        let Some(b) = self.note_box.as_mut() else {
            return true;
        };
        if ks.key == "enter" && !m.alt {
            b.draft.insert("\n");
        } else {
            b.draft
                .apply(&ks.key, m, ks.key_char.as_deref(), MAX_NOTE_CHARS);
        }
        true
    }

    /// A paste, while a note is being written. Words go in at the caret, over
    /// any selection, as typing would put them, line breaks and all. A paste
    /// that would take the note past [`MAX_NOTE_CHARS`] is cut there and the
    /// bar says how much went in: a quietly shortened paste reads as a whole
    /// one. A picture is attached to the element the box is open on, not
    /// written into the note: it goes back to the view to keep, since keeping
    /// it writes a file. Until the document's list of pictures has been read,
    /// or when it cannot be, a picture is refused in words rather than
    /// numbered against a list nobody read.
    pub fn paste(&mut self, pasted: Pasted, now: SystemTime) -> Pasting {
        if !self.has_caret() {
            return Pasting::Pass;
        }
        let Some(b) = self.note_box.as_mut() else {
            return Pasting::Pass;
        };
        let nid = b.nid.clone();
        match pasted {
            Pasted::Words(raw) => {
                let words = pasted_words(&raw);
                let offered = words.chars().count();
                let took = b.draft.insert_capped(&words, MAX_NOTE_CHARS);
                if took < offered {
                    self.said = Some(Said::Refused(Words::said(|l| {
                        fill(
                            l.strings().parts.notes_paste_truncated,
                            &[
                                ("took", &grouped(took)),
                                ("offered", &grouped(offered)),
                                ("max", &grouped(MAX_NOTE_CHARS)),
                            ],
                        )
                    })));
                }
                Pasting::Took
            }
            Pasted::Picture(picture) => match &self.pictures {
                Pictures::Kept { folder, .. } => {
                    let attaching = Attaching {
                        folder: folder.clone(),
                        doc: self.doc.clone(),
                        nid,
                        picture,
                        ts: utc_minute(now),
                    };
                    self.said = Some(Said::Working(Words::said(|l| {
                        l.strings().parts.notes_attaching.into()
                    })));
                    Pasting::Attach(attaching)
                }
                Pictures::Unread => {
                    self.said = Some(Said::Refused(Words::said(|l| {
                        l.strings().parts.notes_pictures_unread.into()
                    })));
                    Pasting::Took
                }
                Pictures::Unreadable(why) => {
                    self.said = Some(Said::Refused(why.within(|l, why| {
                        fill(l.strings().parts.notes_picture_refused, &[("why", why)])
                    })));
                    Pasting::Took
                }
            },
            Pasted::Nothing => Pasting::Took,
        }
    }

    /// Add the draft as a note on the open anchor, stamped with the time as
    /// notes.js stamps it. Nothing is added for a draft of only whitespace.
    pub fn add(&mut self, now: SystemTime) -> bool {
        let Some(b) = self.note_box.as_mut() else {
            return false;
        };
        let text = trimmed(&b.draft.text()).to_string();
        if text.is_empty() || b.gone || self.writable.is_err() {
            return false;
        }
        b.draft = EditBuffer::default();
        b.back = 0.0;
        let (nid, title) = (b.nid.clone(), b.title.clone());
        self.add_note(nid, title, text, utc_minute(now));
        true
    }

    /// Add a note to an anchor, open or not: the control socket's way in.
    pub fn add_note(&mut self, nid: String, title: String, text: String, ts: String) {
        let edit = NoteEdit::Add {
            nid,
            title,
            text,
            ts,
        };
        if self.in_store() {
            self.md_contexts
                .push(super::md_notes::evidence::edit_context(
                    self.md_frame.as_ref(),
                    self.notes(),
                    &edit,
                ));
        }
        self.pending.push(edit);
        self.said = None;
        self.sent = None;
        self.refresh();
    }

    /// Delete the open anchor's `i`th note as the box lists it. One that was
    /// added here and never saved simply goes; one the file holds becomes a
    /// delete the next save makes.
    pub fn delete_shown(&mut self, i: usize) {
        let Some(nid) = self.note_box.as_ref().map(|b| b.nid.clone()) else {
            return;
        };
        let Some(note) = self.notes().and_then(|n| n.on(&nid).get(i).copied()) else {
            return;
        };
        let (text, ts) = (note.text.to_string(), note.ts.map(str::to_string));
        self.delete_note(nid, text, ts);
    }

    /// Whether `nid` has a note with these words, or what to say when not: a
    /// delete that finds nothing is no delete.
    pub fn holds_note(&self, nid: &str, text: &str) -> Result<(), String> {
        let held = self
            .notes()
            .is_some_and(|n| n.on(nid).iter().any(|note| note.text == text));
        held.then_some(())
            .ok_or_else(|| format!("There is no note with those words on [{nid}]."))
    }

    /// Delete a note by its words: the control socket's way in.
    pub fn delete_note(&mut self, nid: String, text: String, ts: Option<String>) {
        let unsaved = self
            .pending
            .iter()
            .rposition(|e| {
                matches!(e, NoteEdit::Add { nid: n, text: t, ts: s, .. }
                if *n == nid && *t == text && ts.as_ref().is_none_or(|ts| ts == s))
            })
            .filter(|i| !self.saving || *i >= self.saving_count);
        match unsaved {
            Some(i) => {
                self.pending.remove(i);
                if self.in_store() && i < self.md_contexts.len() {
                    self.md_contexts.remove(i);
                }
            }
            None => {
                let edit = NoteEdit::Delete { nid, text, ts };
                if self.in_store() {
                    self.md_contexts
                        .push(super::md_notes::evidence::edit_context(
                            self.md_frame.as_ref(),
                            self.notes(),
                            &edit,
                        ));
                }
                self.pending.push(edit);
            }
        }
        self.said = None;
        self.sent = None;
        self.refresh();
    }

    pub fn pick(
        &mut self,
        nid: String,
        title: String,
        option: &super::engine::ChoiceOption,
        now: SystemTime,
    ) -> Result<(), String> {
        self.can_edit()?;
        let picked = self
            .notes()
            .and_then(|n| n.picks().get(nid.as_str()).copied());
        let text = (picked != Some(option.name.as_str())).then(|| {
            let suffix = if option.recommended {
                " (recommended)"
            } else {
                ""
            };
            format!("Picked: {}{suffix}", option.name)
        });
        self.pending.push(NoteEdit::SetPick {
            nid,
            title,
            text,
            ts: utc_minute(now),
        });
        self.said = None;
        self.sent = None;
        self.refresh();
        Ok(())
    }

    /// The option picked on a decision, as the page now shows it: what was
    /// saved with what is waiting to be.
    pub fn picked(&self, nid: &str) -> Option<String> {
        self.notes()
            .and_then(|n| n.picks().get(nid).map(|s| (*s).to_string()))
    }

    pub fn saved_pick_hash(&self) -> Option<u64> {
        match &self.base {
            Shown::Notes { notes, .. } => notes.pick_hash(),
            _ => None,
        }
    }

    /// Put a stamp down on a decision, or peel it off. Only where the brief
    /// takes concurs; undoing an unsaved one takes it back rather than
    /// saving a pair of edits that cancel.
    pub fn toggle_concur(&mut self, nid: &str, now: SystemTime) -> Result<(), String> {
        if let Err(r) = &self.writable {
            return Err(r.sentence());
        }
        if self.concur != ConcurSupport::Supported {
            return Err(Refusal::ConcursUnsupported(nid.into()).sentence());
        }
        let on = self.concurs().is_some_and(|c| c.has(nid));
        let undo = self
            .pending
            .iter()
            .rposition(|e| match e {
                NoteEdit::Concur { nid: n, .. } => on && n == nid,
                NoteEdit::Unconcur { nid: n } => !on && n == nid,
                _ => false,
            })
            .filter(|i| !self.saving || *i >= self.saving_count);
        match (undo, on) {
            (Some(i), _) => {
                self.pending.remove(i);
            }
            (None, true) => self.pending.push(NoteEdit::Unconcur { nid: nid.into() }),
            (None, false) => self.pending.push(NoteEdit::Concur {
                nid: nid.into(),
                ts: utc_minute(now),
            }),
        }
        self.said = None;
        self.sent = None;
        self.refresh();
        Ok(())
    }

    // ── saving ──────────────────────────────────────────────────────────────

    /// The edits a save starts with: everything waiting now. What is added
    /// while it runs waits for the next one.
    pub fn begin_save(&mut self) -> Vec<NoteEdit> {
        self.saving_count = self.pending.len();
        self.saving = true;
        // A note kept as it is written says nothing while it is kept.
        if !self.in_store() {
            let file = &self.label;
            self.said = Some(Said::Quiet(Words::said(|l| {
                fill(l.strings().parts.notes_saving_into, &[("file", file)])
            })));
        }
        self.pending.clone()
    }

    /// A Markdown document's notes were kept: the store now holds `notes`,
    /// and the first `made` edits are in it. Nothing is said: keeping is
    /// what writing a note does, and only a failure is news.
    pub fn kept(&mut self, made: usize, notes: NoteMap) {
        self.saving = false;
        self.pending.drain(..made.min(self.pending.len()));
        self.md_contexts.drain(..made.min(self.md_contexts.len()));
        self.base = Shown::Notes {
            notes,
            concurs: ConcurMap::default(),
        };
        self.refresh();
    }

    /// Whether edits are waiting to be kept and none is being kept now: a
    /// Markdown document keeps them at once.
    pub fn wants_keeping(&self) -> bool {
        self.in_store() && !self.pending.is_empty() && !self.saving && self.can_edit().is_ok()
    }

    /// What was written while a save ran, for a view that goes before that
    /// save lands: the document, those edits and where each was made.
    #[allow(clippy::type_complexity)]
    pub fn left_waiting(
        &self,
    ) -> Option<(
        std::path::PathBuf,
        Vec<NoteEdit>,
        Vec<super::md_notes::evidence::EditContext>,
    )> {
        let doc = self.store_doc().filter(|_| self.saving)?;
        let edits = self.pending.get(self.saving_count..)?;
        let contexts = self.md_contexts.get(self.saving_count..).unwrap_or(&[]);
        (!edits.is_empty()).then(|| (doc.to_path_buf(), edits.to_vec(), contexts.to_vec()))
    }

    /// Every picture kept for the document, in element order then number
    /// order: its label, the element it is on, its file's full path and
    /// whether that file was here when last looked for. `null` while the list
    /// is unread or unreadable, which is not a document with none.
    fn picture_files(&self) -> serde_json::Value {
        let Pictures::Kept { folder, list } = &self.pictures else {
            return serde_json::Value::Null;
        };
        list.on
            .iter()
            .flat_map(|(nid, imgs)| {
                imgs.iter().map(move |img| {
                    serde_json::json!({
                        "nid": nid,
                        "label": img.label(),
                        "path": doc_images::path_of(folder, img).display().to_string(),
                        "here": img.here,
                    })
                })
            })
            .collect()
    }

    /// The save landed. The file now holds `notes` and `concurs`, the first
    /// `made` edits are in it, and the page is being read back.
    pub fn saved(&mut self, made: usize, notes: NoteMap, concurs: Option<ConcurMap>, file: &str) {
        self.saving = false;
        self.pending.drain(..made.min(self.pending.len()));
        let concurs = match (concurs, &self.base) {
            (Some(c), _) => c,
            (None, Shown::Notes { concurs, .. }) => concurs.clone(),
            (None, _) => ConcurMap::default(),
        };
        self.base = Shown::Notes { notes, concurs };
        self.said = Some(Said::Quiet(Words::said(|l| {
            fill(
                l.strings().parts.notes_saved_reading_back,
                &[("file", file)],
            )
        })));
        self.refresh();
    }

    /// The written file, reopened fresh, shows what was written.
    pub fn confirmed(&mut self, file: &str) {
        self.said = Some(Said::Quiet(Words::said(|l| {
            fill(l.strings().parts.notes_saved_ok, &[("file", file)])
        })));
    }

    /// The written file, reopened fresh, does not show what was written; it
    /// stays written, and the bar says where the copy from before is.
    pub fn unconfirmed(&mut self, why: Words) {
        self.said = Some(Said::Refused(why));
    }

    /// The save did not happen: nothing was written, the edits wait.
    pub fn refused(&mut self, why: Words) {
        self.saving = false;
        self.said = Some(Said::Refused(why));
    }

    pub fn say(&mut self, said: Said) {
        self.said = Some(said);
    }

    /// A press, `at` in window pixels as the last paint laid things out.
    /// The note box first, which takes every press while it is open — one
    /// outside it puts it away, as a click on a browser dialog's backdrop
    /// does — then the bar. `beside` is whether an agent pane is beside the
    /// brief now: ↪ is only ever a press while it is drawn.
    pub fn press(
        &mut self,
        at: Point<Pixels>,
        anchors: &[Anchor],
        now: SystemTime,
        beside: bool,
        cx: &mut App,
    ) -> LayerPress {
        let zones = self.zones.borrow().clone();
        let under = |z: Zone| zones.iter().any(|(b, k)| *k == z && b.contains(&at));
        let hit = zones
            .iter()
            .rev()
            .find(|(b, z)| {
                b.contains(&at) && !matches!(z, Zone::Box | Zone::Draft | Zone::Bar | Zone::Cue)
            })
            .map(|(_, z)| *z);
        if self.note_box.is_some() {
            match hit {
                Some(Zone::CloseBox) => {
                    self.shut_box();
                }
                Some(Zone::AddNote) if self.add(now) => return LayerPress::Edited,
                Some(Zone::Delete(i)) if self.can_delete() => {
                    self.delete_shown(i);
                    return LayerPress::Edited;
                }
                Some(Zone::DeletePicture(i)) if self.can_delete() => {
                    if let Some(u) = self.unattaching(i) {
                        return LayerPress::Unattach(u);
                    }
                }
                _ if !under(Zone::Box) => {
                    self.shut_box();
                }
                _ => {}
            }
            return LayerPress::Took;
        }
        match hit {
            Some(Zone::CopyMap) => {
                self.copy_map(anchors, cx);
                LayerPress::Took
            }
            Some(Zone::Send) if beside => match self.send(anchors) {
                Some(sending) => LayerPress::Send(sending),
                None => LayerPress::Took,
            },
            Some(Zone::Gone) => {
                if let Some((nid, title)) = self.orphans(anchors).into_iter().next() {
                    self.open_gone(nid, title);
                }
                LayerPress::Took
            }
            _ if under(Zone::Bar) || under(Zone::Cue) => LayerPress::Took,
            _ => LayerPress::Pass,
        }
    }

    /// Put the map on the clipboard, exactly as notes.js builds it.
    pub fn copy_map(&mut self, anchors: &[Anchor], cx: &mut App) {
        if !self.mappable(anchors) {
            return;
        }
        let Some(map) = self.map(anchors) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(map.clone()));
        cx.write_to_primary(ClipboardItem::new_string(map.clone()));
        let (chars, tokens) = (
            map.chars().count().to_string(),
            map.len().div_ceil(4).to_string(),
        );
        self.said = Some(Said::Done(Words::said(|l| {
            fill(
                l.strings().parts.notes_map_copied,
                &[("chars", &chars), ("tokens", &tokens)],
            )
        })));
    }

    /// What the bar says, for the control socket and the tests.
    pub fn report(&self, anchors: &[Anchor]) -> serde_json::Value {
        let (notes, concurs) = self.counts(anchors);
        let state = match &self.base {
            Shown::NoIsland => "no-island",
            Shown::AfterScript => "after-script",
            Shown::NoScript => "no-script",
            Shown::Unreadable(_) => "unreadable",
            Shown::Notes { .. } => "notes",
        };
        serde_json::json!({
            "state": state,
            "label": self.label,
            "notes": notes,
            "concurs": concurs,
            "anchors": anchors.len(),
            "read_only": self.read_only(),
            "writable": self.writable.as_ref().err().map(Refusal::sentence),
            "refusal": self.writable.as_ref().err().map(Refusal::kind),
            "unsaved": self.unsaved(),
            "saving": self.saving,
            "gone": self.gone,
            // What the bar says, in English whatever language the bar is
            // drawn in: a CLI or an agent reads this, and compares it.
            "said": self.said.as_ref().map(|s| s.english().to_string()),
            "sent": self.sent.as_ref().map(|s| s.english().to_string()),
            "map": self.map(anchors),
            "open": self.note_box.as_ref().map(|b| b.nid.clone()),
            "selected": self.selected.clone(),
            // The words being written in the open note box, which is where a
            // paste lands; null with no box open. The control socket reads the
            // whole report, and `document_notes` takes only its named fields,
            // so an unfinished note never reaches an agent through this.
            "draft_text": self.note_box.as_ref().map(|b| b.draft.text()),
            // The pictures pasted onto this document's elements: how many,
            // null until the list is read (unread is not none), and the
            // labels the open box lists, which is all the box ever shows.
            "pictures": self.picture_count(),
            "pictures_state": match &self.pictures {
                Pictures::Unread => "unread",
                Pictures::Kept { .. } => "kept",
                Pictures::Unreadable(_) => "unreadable",
            },
            "pictures_open": self.note_box.as_ref().map(|b| {
                self.pictures_on(&b.nid).iter().map(DocImage::label).collect::<Vec<_>>()
            }),
            // Every picture with its file, for `document_notes`, which hands
            // an agent the pictures themselves: never shown to a person.
            "picture_files": self.picture_files(),
            // The draft's drawn width and height in logical pixels, as the
            // last paint laid it out; null when no draft was drawn.
            "draft": self.zones.borrow().iter().find(|(_, z)| *z == Zone::Draft).map(|(b, _)| {
                [f32::from(b.size.width).round(), f32::from(b.size.height).round()]
            }),
            // Whether the last paint drew the bar: a script can see the way
            // in is on screen without anybody looking.
            "bar": self.zones.borrow().iter().any(|(_, z)| *z == Zone::Bar),
            // And whether it drew the first-time line above the bar, which a
            // newcomer reads before anything else in the square.
            "cue": self.zones.borrow().iter().any(|(_, z)| *z == Zone::Cue),
            // And how many elements it outlined, which only Alt does, and
            // how many 💬 it drew.
            "boxes": self.drawn.get().0,
            "buttons": self.drawn.get().1,
            "kept": match &self.keeping {
                Keeping::File => "file",
                Keeping::Store(_) => "store",
            },
        })
    }

    // ── drawing ─────────────────────────────────────────────────────────────

    /// Forget where things were drawn: called at the top of every render,
    /// before the canvases below record the new places.
    pub fn clear_zones(&self) {
        self.zones.borrow_mut().clear();
        self.drawn.set((0, 0));
    }

    /// Actual painted bar/cue bounds; unread before a bar has been painted.
    pub fn obscuring_bounds(&self) -> Option<Vec<Bounds<Pixels>>> {
        let zones = self.zones.borrow();
        zones.iter().any(|(_, z)| *z == Zone::Bar).then(|| {
            zones
                .iter()
                .filter(|(_, z)| matches!(z, Zone::Bar | Zone::Cue))
                .map(|(b, _)| *b)
                .collect()
        })
    }

    /// A canvas that records where its parent was painted as `zone`.
    fn record(&self, zone: Zone) -> impl IntoElement {
        let zones = self.zones.clone();
        // Only what shows takes a press: a note turned out of the list keeps
        // its delete's place, under the title or the draft, and a press there
        // must not reach it.
        canvas(
            move |bounds, window, _| {
                let shown = bounds.intersect(&window.content_mask().bounds);
                if !shown.is_empty() {
                    zones.borrow_mut().push((shown, zone));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    /// The marks, drawn: under the bar and the note box.
    pub fn draw_marks(
        &self,
        marks: &[Mark],
        th: &Theme,
        sk: &crate::skin::Skin,
    ) -> Vec<AnyElement> {
        let count = |f: fn(&Mark) -> bool| marks.iter().filter(|m| f(m)).count();
        let (boxes, buttons) = self.drawn.get();
        self.drawn.set((
            boxes + count(|m| matches!(m, Mark::Target { .. })),
            buttons + count(|m| matches!(m, Mark::Button { .. })),
        ));
        let accent = th.accent;
        marks
            .iter()
            .map(|m| match m {
                Mark::Target { at, .. } => at_rect(div(), *at)
                    .rounded(px(4.))
                    .border_1()
                    .border_color(accent.alpha(0.75))
                    .bg(accent.alpha(0.07))
                    .into_any_element(),
                Mark::Rule { at } => at_rect(div(), *at).bg(accent).into_any_element(),
                // The ring always; the wash and its glow only while they
                // last, so a selection lands loud and then reads quietly.
                Mark::Selected { at } => {
                    let glow = self
                        .selected_at
                        .map_or(0.0, |t| selection_glow(t.elapsed()));
                    let ring = at_rect(div(), *at)
                        .rounded(px(6.))
                        .border_2()
                        .border_color(accent);
                    if glow > 0.0 {
                        ring.bg(accent.alpha(0.12 * glow))
                            .shadow(vec![gpui::BoxShadow {
                                color: accent.alpha(0.45 * glow),
                                offset: gpui::point(px(0.), px(0.)),
                                blur_radius: px(14.),
                                spread_radius: px(1.),
                                inset: false,
                            }])
                            .into_any_element()
                    } else {
                        ring.into_any_element()
                    }
                }
                Mark::Button {
                    at, count, open, ..
                } => {
                    let side = f32::from(at.size.height);
                    let (bg, fg, label): (Hsla, Hsla, SharedString) = if *count > 0 {
                        (accent, th.bg, count.to_string().into())
                    } else {
                        (
                            th.surface,
                            th.text.alpha(0.8),
                            sk.control("💬", crate::lang::current().strings().parts.ctl_add)
                                .into(),
                        )
                    };
                    at_rect(div(), *at)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(sk.capped(side * 0.23))
                        .bg(bg)
                        .border_1()
                        .border_color(if *open { th.text } else { accent })
                        .text_color(fg)
                        .text_size(px((side * 0.5).max(8.0)))
                        .font_weight(FontWeight::BOLD)
                        .child(label)
                        .into_any_element()
                }
                Mark::ConcurSpace { at, .. } => {
                    let side = f32::from(at.size.width);
                    let ink = th.text.alpha(0.38);
                    at_rect(div(), *at)
                        .rounded(px(side * 0.117))
                        .border_1()
                        .border_dashed()
                        .border_color(ink)
                        .text_color(ink)
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .child(div().text_size(px(side * 0.38)).child("?"))
                        .child(
                            div().text_size(px((side * 0.085).max(7.0))).child(
                                crate::lang::current()
                                    .strings()
                                    .parts
                                    .notes_concur_stamp_empty,
                            ),
                        )
                        .into_any_element()
                }
                Mark::Stamp { at, degrees, .. } => svg()
                    .external_path(stamp_path())
                    .absolute()
                    .left(at.origin.x)
                    .top(at.origin.y)
                    .w(at.size.width)
                    .h(at.size.height)
                    .text_color(rgb(STAMP_INK))
                    .with_transformation(Transformation::rotate(radians(degrees.to_radians())))
                    .into_any_element(),
            })
            .collect()
    }

    /// A bar button: a word in a thin border, lit when it can be pressed.
    fn button(
        &self,
        label: &str,
        zone: Zone,
        live: bool,
        th: &Theme,
        sk: &crate::skin::Skin,
    ) -> gpui::Div {
        sk.action(div(), false)
            .relative()
            .px(px(7.))
            .py(px(1.))
            .rounded(sk.radius())
            .border_1()
            .border_color(th.accent.alpha(if live { 1.0 } else { 0.3 }))
            .text_color(th.accent.alpha(if live { 1.0 } else { 0.4 }))
            .child(sk.control_text(label))
            .child(self.record(zone))
    }

    /// What the bar draws besides its counts: delivery, then persistence,
    /// never a quiet save.
    fn on_bar(&self) -> impl Iterator<Item = &Said> {
        [&self.sent, &self.said]
            .into_iter()
            .flatten()
            .filter(|s| !matches!(s, Said::Quiet(_)))
    }

    fn said_colour(said: &Said, th: &Theme) -> Hsla {
        match said {
            Said::Refused(_) => th.ansi[9],
            Said::Working(_) | Said::Quiet(_) => th.text.alpha(0.7),
            Said::Done(_) => th.accent,
        }
    }

    /// The bar, bottom-right and fixed in the view. `beside` names the agent
    /// pane ↪ would send to; see [`Self::send_button`].
    pub fn draw_bar(
        &self,
        anchors: &[Anchor],
        th: &Theme,
        beside: Option<&str>,
        sk: &crate::skin::Skin,
    ) -> AnyElement {
        let text = f32::from(sk.text_px(th.font_size * 0.85));
        let (notes, concurs) = self.counts(anchors);
        let l = crate::lang::current();
        let t = &l.strings().parts;
        let mut row = sk
            .chrome(sk.sheet())
            .relative()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .py(px(5.))
            .rounded(sk.rad_raw(6.))
            .bg(th.surface.alpha(0.96))
            .border_1()
            .border_color(th.accent.alpha(0.45))
            .shadow(crate::float_shadows(th.accent, th.grade.phosphor))
            .font_family(SharedString::from(sk.font_family.clone()))
            .text_size(px(text))
            .text_color(th.text.alpha(0.8))
            .max_w(px(900.))
            .child(self.record(Zone::Bar));
        match self.read_only_in(l) {
            Some(why) => row = row.child(div().child(why)),
            None => {
                row = row.child(
                    div()
                        .flex()
                        .gap(px(4.))
                        .child(div().text_color(th.accent).child(notes.to_string()))
                        .child(l.count(&t.notes_count, notes)),
                );
                if let Some(c) = concurs {
                    let said = l.count(&t.notes_concur_count, c);
                    row = row.child(fill(&said, &[("c", &c.to_string())]));
                }
                row = row.child(self.button(
                    t.notes_copy_map,
                    Zone::CopyMap,
                    self.mappable(anchors),
                    th,
                    sk,
                ));
                if let Some((label, live)) = self.send_button_in(anchors, beside, l) {
                    row = row.child(self.button(&label, Zone::Send, live, th, sk));
                }
                let gone: usize = self
                    .orphans(anchors)
                    .iter()
                    .map(|(nid, _)| self.count_on(nid))
                    .sum();
                if gone > 0 {
                    let label = l.count(&t.notes_orphans_button_n, gone);
                    row = row.child(self.button(&label, Zone::Gone, true, th, sk));
                }
                match &self.writable {
                    // Kept as written: nothing to save, and nothing to say
                    // unless keeping failed, which `said` carries.
                    Ok(()) if self.in_store() => {}
                    Ok(()) if !self.gone => {
                        if !self.pending.is_empty() {
                            row = row.child(
                                div()
                                    .text_color(th.accent)
                                    .child(l.count(&t.notes_unsaved_count_n, self.pending.len())),
                            );
                        }
                    }
                    Ok(()) => row = row.child(t.notes_file_gone_bar),
                    Err(r) => row = row.child(fill(t.notes_ro_why, &[("why", &r.say(l))])),
                }
            }
        }
        // Delivery and persistence have separate status messages.
        for said in self.on_bar() {
            row = row.child(
                div()
                    .text_color(Self::said_colour(said, th))
                    .child(said.text().to_string()),
            );
        }
        // Clear of the reading rail down the right edge, with the first-time
        // line, when there is one, stacked above the bar rather than inside
        // it, so the bar keeps its own width. The stack spans the view from
        // a 10 px margin on the left, so the line wraps inside a narrow
        // square instead of running off its left edge (a square floating
        // over a bench is about 480 px wide); each child keeps its own width
        // and sits on the right.
        let mut stack = div()
            .absolute()
            .left(px(10.))
            .right(px(super::progress::GUTTER))
            .bottom(px(10.))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(4.));
        if let Some(line) = self.first_time_line_in(beside, l) {
            stack = stack.child(
                sk.chrome(sk.sheet())
                    .relative()
                    .max_w(px(620.))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(sk.rad_raw(6.))
                    .bg(th.surface.alpha(0.96))
                    .border_1()
                    .border_color(th.accent.alpha(0.3))
                    .font_family(SharedString::from(sk.font_family.clone()))
                    .text_size(px(text))
                    .text_color(th.accent)
                    .child(self.record(Zone::Cue))
                    .child(line),
            );
        }
        stack.child(row).into_any_element()
    }

    /// The draft, a run of text for each line the note has, split where it
    /// has a newline. Each run wraps at the box's width, whatever the pane's
    /// size and the text size.
    ///
    /// The caret rides IN the run, as a highlight on the character it is on,
    /// the way the bench composer draws its own (`benchdraw::composer`). It
    /// used to be a bar between the text before it and the text after it, in
    /// a row of three: text in a row is measured at its full length, so each
    /// half ran on as one line past the box, and the only break was the one
    /// the caret made.
    fn draw_draft(draft: &EditBuffer, th: &Theme) -> gpui::Div {
        let text = draft.text();
        let caret_at = draft.caret();
        let caret = gpui::HighlightStyle {
            background_color: Some(th.accent),
            color: Some(th.bg),
            ..Default::default()
        };
        let mut col = div().flex().flex_col().min_h(px(th.font_size * 4.5));
        let mut start = 0usize;
        for line in text.split('\n') {
            let len = line.chars().count();
            let row = div().w_full().min_h(px(th.font_size * 1.3));
            let row = match caret_at.checked_sub(start).filter(|at| *at <= len) {
                Some(at) => {
                    let (shown, span) = caret_span(line, at);
                    row.child(gpui::StyledText::new(shown).with_highlights(vec![(span, caret)]))
                }
                None => row.child(line.to_string()),
            };
            col = col.child(row);
            start += len + 1;
        }
        col
    }

    /// The pictures on the open box's element, under its notes: one row each,
    /// its label, when it was pasted, and its delete. Never the picture, and
    /// never where it is kept: *"a one-way pass of a screenshot"*, with the
    /// path masked. A picture whose file is gone says so in its row; a list
    /// that cannot be read says why. `None` when there is nothing to list.
    fn draw_pictures(
        &self,
        nid: &str,
        deletable: bool,
        th: &Theme,
        sk: &crate::skin::Skin,
    ) -> Option<gpui::Div> {
        let body = th.font_size;
        let t = &crate::lang::current().strings().parts;
        let pictures = self.pictures_on(nid);
        let unreadable = match &self.pictures {
            Pictures::Unreadable(why) => Some(why.shown()),
            _ => None,
        };
        if pictures.is_empty() && unreadable.is_none() {
            return None;
        }
        let mut col = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(3.))
            .text_size(px(body * 0.85));
        if let Some(why) = unreadable {
            col = col.child(
                div()
                    .text_color(th.text.alpha(0.6))
                    .child(fill(t.notes_pictures_unlisted, &[("why", why)])),
            );
        }
        for (i, img) in pictures.iter().enumerate() {
            let when = if img.here {
                img.ts.clone()
            } else {
                fill(t.notes_picture_not_here, &[("timestamp", &img.ts)])
            };
            let mut row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .font_family(SharedString::from(sk.font_family.clone()))
                        .child(img.label()),
                )
                .child(
                    div()
                        .text_size(px(body * 0.72))
                        .text_color(th.faint)
                        .child(when),
                );
            if deletable {
                row = row.child(
                    div()
                        .ml_auto()
                        .relative()
                        .text_size(px(body * 0.72))
                        .text_color(th.text.alpha(0.6))
                        .child(t.notes_delete)
                        .child(self.record(Zone::DeletePicture(i))),
                );
            }
            col = col.child(row);
        }
        Some(col)
    }

    /// The note box, over everything, when it is open: the anchor's title,
    /// its id, its notes oldest first (each with its delete), its pictures,
    /// the draft, and Add note, Close and the hint, as the brief's own dialog
    /// lays them out.
    pub fn draw_box(
        &self,
        view: gpui::Size<Pixels>,
        th: &Theme,
        sk: &crate::skin::Skin,
    ) -> Option<AnyElement> {
        let b = self.note_box.as_ref()?;
        let editable = self.has_caret();
        let deletable = self.can_delete();
        let notes = self.notes().map(|n| n.on(&b.nid)).unwrap_or_default();
        let (vw, vh) = (f32::from(view.width), f32::from(view.height));
        let w = (vw * 0.76).clamp(220.0_f32.min(vw), 620.0);
        let body = th.font_size;
        let l = crate::lang::current();
        let t = &l.strings().parts;
        let mut list = div().flex().flex_col().gap(px(8.));
        if notes.is_empty() {
            list = list.child(div().text_color(th.text.alpha(0.6)).child(t.notes_empty));
        }
        for (i, n) in notes.iter().enumerate() {
            let evidence = self
                .in_store()
                .then(|| {
                    self.notes()
                        .and_then(|map| super::md_notes::evidence::summary_at(map, &b.nid, i))
                })
                .flatten();
            let mut head = div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(body * 0.72))
                .text_color(th.faint)
                .child(n.ts.unwrap_or("").to_string());
            if deletable {
                head = head.child(
                    div()
                        .relative()
                        .text_color(th.text.alpha(0.6))
                        .child(t.notes_delete)
                        .child(self.record(Zone::Delete(i))),
                );
            }
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .pl(px(9.))
                    .pr(px(9.))
                    .py(px(6.))
                    .border_l_2()
                    .border_color(th.accent)
                    .bg(th.bg.alpha(0.5))
                    .child(head)
                    .child(div().child(n.text.to_string()))
                    .when_some(evidence, |d, evidence| {
                        d.child(
                            div()
                                .text_size(px(body * 0.72))
                                .text_color(th.faint)
                                .child(evidence),
                        )
                    }),
            );
        }
        let pill = |label: &str, zone: Zone, primary: bool| {
            div()
                .relative()
                .px(px(9.))
                .py(px(2.))
                .rounded(px(4.))
                .border_1()
                .border_color(th.accent)
                .when(primary, |d| d.bg(th.accent).text_color(th.bg))
                .when(!primary, |d| d.text_color(th.accent))
                .child(label.to_string())
                .child(self.record(zone))
        };
        let mut actions = div().flex().flex_row().items_center().gap(px(8.));
        if editable {
            actions = actions.child(pill(t.notes_add_note, Zone::AddNote, true));
        }
        actions = actions.child(pill(t.notes_close, Zone::CloseBox, false));
        if editable {
            let hint = match self.pictures {
                Pictures::Kept { .. } => t.notes_hint_add_paste,
                _ => t.notes_hint_add,
            };
            actions = actions.child(
                div()
                    .ml_auto()
                    .text_size(px(body * 0.72))
                    .text_color(th.faint)
                    .child(hint),
            );
        }
        // A draft that wraps grows downward, and the box stops at eight
        // tenths of the view. The notes already written give up their room
        // first, so the draft and Add note stay on screen as it grows. What
        // they gave up is turned back to by the wheel: the list sits on its
        // newest note, and `back` lowers it from there: an offset, never a
        // margin, which would take the height the notes are seen through.
        let room = self.room.get();
        let back = room.back_max().map_or(b.back, |max| b.back.min(max));
        let (seen, needed) = (self.room.clone(), self.room.clone());
        let mut scroller = div()
            .relative()
            .flex()
            .flex_col()
            .justify_end()
            .min_h(px(0.))
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| {
                        let mut r = seen.get();
                        r.view = Some(f32::from(bounds.size.height));
                        seen.set(r);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(
                list.flex_none().relative().top(px(back)).child(
                    canvas(
                        move |bounds, _, _| {
                            let mut r = needed.get();
                            r.content = Some(f32::from(bounds.size.height));
                            needed.set(r);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
            );
        // A thumb on the right edge, only when there is more than shows: as
        // last measured, so it trails a frame behind a note added or deleted.
        if let (Some(view_h), Some(content_h), Some(max)) =
            (room.view, room.content, room.back_max())
        {
            if max > 0.5 && content_h > 0.0 {
                let thumb = (view_h * view_h / content_h).max(16.0).min(view_h);
                let top = (max - back) / max * (view_h - thumb);
                scroller = scroller.child(
                    div()
                        .absolute()
                        .right(px(0.))
                        .top(px(top))
                        .w(px(3.))
                        .h(px(thumb))
                        .rounded(px(2.))
                        .bg(th.accent.alpha(0.55)),
                );
            }
        }
        let mut content = div()
            .flex()
            .flex_col()
            .min_h(px(0.))
            .gap(px(10.))
            .px(px(12.))
            .py(px(10.))
            .child(scroller);
        if let Some(pictures) = self.draw_pictures(&b.nid, deletable, th, sk) {
            content = content.child(pictures);
        }
        if editable {
            content = content.child(
                div()
                    .relative()
                    .flex_none()
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(th.accent)
                    .bg(th.bg.alpha(0.6))
                    .child(Self::draw_draft(&b.draft, th))
                    .child(self.record(Zone::Draft)),
            );
        } else if let Some(why) = self.writable.as_ref().err() {
            content = content.child(
                div()
                    .text_size(px(body * 0.8))
                    .text_color(th.text.alpha(0.6))
                    .child(why.say(l)),
            );
        } else if b.gone {
            content = content.child(
                div()
                    .text_size(px(body * 0.8))
                    .text_color(th.text.alpha(0.6))
                    .child(t.notes_orphans_header),
            );
        }
        content = content.child(actions.flex_none());
        let panel = sk
            .chrome(sk.panel())
            .absolute()
            .left(px(((vw - w) / 2.0).max(0.0)))
            .top(px((vh * 0.1).min(110.0)))
            .w(px(w))
            .max_h(px(vh * 0.8))
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(th.surface)
            .border_2()
            .border_color(th.accent)
            .rounded(sk.radius_lg())
            .shadow(crate::float_shadows(th.accent, th.grade.phosphor))
            .text_size(px(body))
            .text_color(th.text)
            .child(self.record(Zone::Box))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(th.faint)
                    // The element's title only. Its id is a machine name,
                    // grown from the first words of its text, and it reads
                    // as noise: Parker, 2026-11-03, *"HUMAN SHOULDN'T SEE
                    // THE ELEMENT title! machine names will get too long!"*
                    // The map an agent is handed still names it by id.
                    .child(div().font_weight(FontWeight::BOLD).child(b.title.clone())),
            )
            .child(content);
        Some(
            div()
                .absolute()
                .inset_0()
                .bg(hsla(0., 0., 0., 0.45))
                .child(panel)
                .into_any_element(),
        )
    }
}

/// Pure. A draft line as drawn with its caret at character `at`: the line
/// with a space after it, which holds the caret when it sits past the last
/// character (there is nothing else there to highlight), and the byte range
/// of the character the caret is on.
pub fn caret_span(line: &str, at: usize) -> (String, std::ops::Range<usize>) {
    let shown = format!("{line} ");
    let start = shown.char_indices().nth(at).map_or(line.len(), |(i, _)| i);
    let end = shown[start..]
        .chars()
        .next()
        .map_or(shown.len(), |c| start + c.len_utf8());
    (shown, start..end)
}

/// The anchor an edit is about.
fn nid_of(e: &NoteEdit) -> &str {
    match e {
        NoteEdit::Add { nid, .. }
        | NoteEdit::SetPick { nid, .. }
        | NoteEdit::Delete { nid, .. }
        | NoteEdit::Concur { nid, .. }
        | NoteEdit::Unconcur { nid } => nid,
    }
}

/// Pure. What a press on the marks lands on: a button first, which the
/// brief draws above everything in its anchor, then a concur space or stamp.
pub fn hit(marks: &[Mark], at: Point<Pixels>) -> Option<MarkHit> {
    let button = marks.iter().rev().find_map(|m| match m {
        Mark::Button {
            nid, title, at: b, ..
        } if b.contains(&at) => Some(MarkHit::Open {
            nid: nid.clone(),
            title: title.clone(),
        }),
        _ => None,
    });
    let concur = || {
        marks.iter().rev().find_map(|m| match m {
            Mark::ConcurSpace { nid, at: b } | Mark::Stamp { nid, at: b, .. }
                if b.contains(&at) =>
            {
                Some(MarkHit::Concur(nid.clone()))
            }
            _ => None,
        })
    };
    // An outlined box last, so a 💬 or a stamp inside it keeps its own press.
    // The innermost box wins where boxes nest, as a list item's does in a
    // brief's section.
    let target = || {
        marks
            .iter()
            .filter_map(|m| match m {
                Mark::Target { nid, title, at: b } if b.contains(&at) => Some((nid, title, b)),
                _ => None,
            })
            .min_by(|x, y| {
                let area = |b: &Bounds<Pixels>| f32::from(b.size.width) * f32::from(b.size.height);
                area(x.2).total_cmp(&area(y.2))
            })
            .map(|(nid, title, _)| MarkHit::Open {
                nid: nid.clone(),
                title: title.clone(),
            })
    };
    button.or_else(concur).or_else(target)
}

fn at_rect(d: gpui::Div, at: Bounds<Pixels>) -> gpui::Div {
    d.absolute()
        .left(at.origin.x)
        .top(at.origin.y)
        .w(at.size.width)
        .h(at.size.height)
}

/// The stamp's drawing, written once to the runtime directory: gpui draws an
/// SVG from a path.
fn stamp_path() -> SharedString {
    static PATH: OnceLock<SharedString> = OnceLock::new();
    PATH.get_or_init(|| {
        crate::art::runtime_asset("terminal-delight-concur-stamp.svg", STAMP_SVG)
            .to_string_lossy()
            .into_owned()
            .into()
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docview::notes;
    use gpui::{point, size, Modifiers};

    /// The caret sits on the character it is before, and past the last one on
    /// the space added to hold it; a character of several bytes is covered
    /// whole, never split.
    #[test]
    fn the_caret_covers_the_character_it_is_on() {
        assert_eq!(caret_span("hello", 0), ("hello ".into(), 0..1));
        assert_eq!(caret_span("hello", 2), ("hello ".into(), 2..3));
        assert_eq!(
            caret_span("hello", 5),
            ("hello ".into(), 5..6),
            "at the end"
        );
        assert_eq!(caret_span("", 0), (" ".into(), 0..1), "an empty line");
        let (shown, span) = caret_span("né x", 1);
        assert_eq!(&shown[span], "é", "two bytes, one character");
    }

    fn anchor(nid: &str, rect: Option<RectCss>, concur: bool) -> Anchor {
        Anchor {
            nid: nid.into(),
            title: format!("{nid} title"),
            tag: "div".into(),
            dialog: None,
            rect,
            button: rect.map(|r| rect_css(r.x + r.w - 34.0, r.y + 8.0, 26.0, 26.0)),
            choices: None,
            concur_zone: (concur && rect.is_some()).then(|| {
                let r = rect.unwrap();
                rect_css(r.x + r.w - 134.0, r.y + 42.0, 120.0, 120.0)
            }),
            has_note: None,
            has_concur: None,
            line: None,
        }
    }

    /// A new selection shows in full for a second, fades over the next, and
    /// is plain ring from then on.
    #[test]
    fn a_selection_glows_for_a_second_then_fades_over_a_second() {
        let ms = std::time::Duration::from_millis;
        assert_eq!(selection_glow(ms(0)), 1.0);
        assert_eq!(
            selection_glow(ms(1000)),
            1.0,
            "full for the whole first second"
        );
        assert!(
            (selection_glow(ms(1500)) - 0.5).abs() < 1e-3,
            "half way through the fade"
        );
        assert_eq!(selection_glow(ms(2000)), 0.0, "gone at two seconds");
        assert_eq!(
            selection_glow(ms(60_000)),
            0.0,
            "and stays gone; the ring is what is left"
        );
    }

    /// Tab walks from the selection while it is on screen. Once the reader
    /// has scrolled away from it, Tab lands on the first thing on the screen
    /// and Shift+Tab on the last, never back where the selection was.
    #[test]
    fn tab_starts_from_the_screen_once_the_selection_is_scrolled_away() {
        let at = |y: f32| Some(rect_css(0.0, y, 400.0, 100.0));
        let anchors: Vec<Anchor> = (0..8)
            .map(|i| anchor(&format!("a{i}"), at(i as f32 * 500.0), false))
            .collect();
        let none = |_: &str| false;
        let next = Pick::Target(1);
        // Reading the top of the page: from a0, Tab goes to a1.
        assert_eq!(
            pick(&anchors, Some("a0"), next, &none, (0.0, 800.0)),
            Some(1)
        );
        // Five pages on, a0 is far above the screen (2400..3200, which shows
        // a5 and a6): Tab takes a5, the first on screen, not a1.
        assert_eq!(
            pick(&anchors, Some("a0"), next, &none, (2400.0, 3200.0)),
            Some(5)
        );
        // Shift+Tab takes the last on screen, a6.
        assert_eq!(
            pick(
                &anchors,
                Some("a0"),
                Pick::Target(-1),
                &none,
                (2400.0, 3200.0)
            ),
            Some(6)
        );
        // From a selection on screen, the walk goes on from it.
        assert_eq!(
            pick(&anchors, Some("a5"), next, &none, (2400.0, 3200.0)),
            Some(6)
        );
    }

    fn view() -> PageToView {
        PageToView {
            origin: point(px(0.), px(0.)),
            px_per_css: 1.0,
            scroll: px(0.),
            clip: Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(800.), px(2000.)),
            },
        }
    }

    fn layer(island: &str, concurs: &str, support: ConcurSupport) -> NotesLayer {
        let html = format!(
            "<script type=\"application/json\" id=\"report-notes\">{island}</script>\
             <script type=\"application/json\" id=\"report-concurs\">{concurs}</script>\
             <script>function tag() {{}} // reader notes</script>"
        );
        NotesLayer::new(
            notes::read(html.as_bytes()),
            Some("b.html".into()),
            support,
            3,
            Path::new("/r/b.html"),
        )
    }

    const ONE_NOTE: &str = r#"{"a":[{"text":"hello","title":"a title","ts":"2026-09-24 10:00"}]}"#;

    #[test]
    fn time_only_feedback_uses_the_existing_copy_and_send_controls() {
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        assert!(!l.mappable(&[]));
        l.set_reading_summary("\nVISIBLE TIME\n[a] 1200 ms\n".into());
        assert!(l.mappable(&[]));
        assert!(l.send(&[]).unwrap().map.contains("[a] 1200 ms"));
        assert!(l.send_button(&[], Some("agent")).unwrap().1);
        l.set_reading_summary(String::new());
        assert!(!l.mappable(&[]));
    }

    #[test]
    fn concur_is_offered_only_where_the_brief_offers_it() {
        let r = |y| Some(rect_css(0.0, y, 700.0, 200.0));
        let anchors = vec![anchor("a", r(0.0), false), anchor("ask-b", r(300.0), true)];
        let l = layer(ONE_NOTE, r#"{}"#, ConcurSupport::Supported);
        let marks = l.marks(&anchors, &view(), None);
        let spaces: Vec<&str> = marks
            .iter()
            .filter_map(|m| match m {
                Mark::ConcurSpace { nid, .. } => Some(nid.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            spaces,
            ["ask-b"],
            "only the decision the page made a space on"
        );
        let inside = point(px(700. - 134. + 60.), px(300. + 42. + 60.));
        assert_eq!(hit(&marks, inside), Some(MarkHit::Concur("ask-b".into())));
        assert_eq!(hit(&marks, point(px(600.), px(100.))), None);
        // A brief whose notes.js predates concurs draws no space and no
        // stamp, even with a concurs island holding one, and takes none.
        let mut old = layer(
            ONE_NOTE,
            r#"{"ask-b":"2026-09-24 10:00"}"#,
            ConcurSupport::NotSupported,
        );
        let marks = old.marks(&anchors, &view(), None);
        assert!(!marks
            .iter()
            .any(|m| matches!(m, Mark::ConcurSpace { .. } | Mark::Stamp { .. })));
        assert_eq!(old.counts(&anchors), (1, None), "no concur count at all");
        assert!(old.toggle_concur("ask-b", SystemTime::now()).is_err());
        assert_eq!(old.unsaved(), 0);
        // Where it offers them, a concurred decision shows its stamp at the
        // browser's angle instead of the empty space.
        let stamped = layer(
            ONE_NOTE,
            r#"{"ask-b":"2026-09-24 10:00"}"#,
            ConcurSupport::Supported,
        );
        let marks = stamped.marks(&anchors, &view(), None);
        let pose = notes::stamp_pose("ask-b");
        assert!(marks.iter().any(|m| matches!(m,
            Mark::Stamp { nid, degrees, at } if nid == "ask-b" && *degrees == pose.degrees
                && at.size == size(px(144.), px(144.)))));
        assert_eq!(stamped.counts(&anchors), (1, Some(1)));
    }

    #[test]
    fn an_anchor_in_a_closed_dialog_has_no_button() {
        let anchors = vec![anchor("a", None, true)];
        let l = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        let marks = l.marks(&anchors, &view(), Some(point(px(0.), px(0.))));
        assert!(marks.is_empty(), "{marks:?}");
        // Its notes still count, as they do in the browser's notebar.
        assert_eq!(l.counts(&anchors), (1, Some(0)));
    }

    /// A button shows always once its anchor has a note, and otherwise only
    /// while the pointer is over the anchor, as notes.css shows it.
    #[test]
    fn a_note_button_shows_its_count_and_otherwise_only_under_the_pointer() {
        let r = |y| Some(rect_css(10.0, y, 600.0, 100.0));
        let anchors = vec![anchor("a", r(0.0), false), anchor("b", r(200.0), false)];
        let l = layer(ONE_NOTE, "{}", ConcurSupport::NotSupported);
        let buttons = |p: Option<Point<Pixels>>| {
            l.marks(&anchors, &view(), p)
                .into_iter()
                .filter_map(|m| match m {
                    Mark::Button { nid, count, .. } => Some((nid, count)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(buttons(None), [("a".to_string(), 1)]);
        assert_eq!(
            buttons(Some(point(px(50.), px(250.)))),
            [("a".to_string(), 1), ("b".to_string(), 0)]
        );
        let marks = l.marks(&anchors, &view(), None);
        assert!(
            marks.iter().any(|m| matches!(m, Mark::Rule { .. })),
            "a has a note"
        );
        let on_a = point(px(10. + 600. - 34. + 5.), px(8. + 5.));
        assert_eq!(
            hit(&marks, on_a),
            Some(MarkHit::Open {
                nid: "a".into(),
                title: "a title".into()
            })
        );
    }

    fn ks(key: &str, ctrl: bool, ch: Option<&str>) -> Keystroke {
        Keystroke {
            modifiers: Modifiers {
                control: ctrl,
                ..Default::default()
            },
            key: key.into(),
            key_char: ch.map(str::to_string),
        }
    }

    /// Parker, 2026-10-21: *"trying to add more comments just has them not
    /// show up! needs to be scrollable for infinite comments!"* Thirty notes
    /// in a short view: the newest shows above the draft, the wheel turns
    /// back to the oldest, and only a delete that shows takes a press.
    #[gpui::test]
    fn a_long_thread_of_notes_turns_under_the_wheel(cx: &mut gpui::TestAppContext) {
        let notes: Vec<String> = (0..30)
            .map(|i| {
                format!(r#"{{"text":"note {i}","title":"a title","ts":"2026-10-21 18:{i:02}"}}"#)
            })
            .collect();
        let island = format!(r#"{{"a":[{}]}}"#, notes.join(","));
        let mut l = layer(&island, "{}", ConcurSupport::Supported);
        l.open("a".into(), "a title".into());
        let th = crate::theme::parse(crate::theme::DEFAULT_THEME_TOML).expect("the embedded theme");
        let sk = crate::skin::parse(crate::skin::DEFAULT_SKIN_TOML)
            .expect("the embedded skin")
            .bake(&th, 1.0);
        let view = gpui::size(px(600.), px(400.));
        let cx = cx.add_empty_window();
        let deletes = |l: &NotesLayer, cx: &mut gpui::VisualTestContext| {
            l.clear_zones();
            cx.draw(Point::default(), view, |_, _| {
                l.draw_box(view, &th, &sk).expect("open")
            });
            let zones = l.zones.borrow();
            let shown: Vec<usize> = zones
                .iter()
                .filter_map(|(_, z)| match z {
                    Zone::Delete(i) => Some(*i),
                    _ => None,
                })
                .collect();
            let add = zones.iter().any(|(_, z)| *z == Zone::AddNote);
            (shown, add)
        };
        let (shown, add) = deletes(&l, cx);
        assert!(add, "Add note stays on screen");
        assert!(shown.contains(&29), "the newest shows: {shown:?}");
        assert!(
            !shown.contains(&0),
            "the oldest is turned out, and takes no press: {shown:?}"
        );
        assert!(shown.len() < 30, "thirty do not fit in four hundred pixels");
        let max = l
            .room
            .get()
            .back_max()
            .expect("the paint measured the list");
        assert!(max > 0.0);
        assert_eq!(l.wheel_box(1e6), Some(true), "the wheel turns the notes");
        assert_eq!(
            l.note_box().map(|b| b.back),
            Some(max),
            "and stops at the oldest"
        );
        assert_eq!(l.wheel_box(10.), Some(false), "past it nothing moves");
        // The keyboard turns it as the wheel does: ctrl+↓ a step towards the
        // newest, ctrl+shift+↓ and plain PageDown nine tenths of the list.
        let press = |l: &mut NotesLayer, chord: &str| {
            let k = Keystroke::parse(chord).expect("a chord");
            assert!(l.key(&k, SystemTime::now()), "{chord} is the box's");
            l.note_box().map(|b| b.back).expect("open")
        };
        let view_h = l.room.get().view.expect("measured");
        let step = crate::docopen::DOC_ARROW_STEP;
        assert_eq!(press(&mut l, "ctrl-down"), max - step);
        assert_eq!(press(&mut l, "ctrl-up"), max);
        assert_eq!(press(&mut l, "ctrl-shift-down"), max - view_h * 0.9);
        assert_eq!(press(&mut l, "pageup"), max);
        assert!(
            l.note_box().is_some_and(|b| b.draft.text().is_empty()),
            "none of it typed"
        );
        let (shown, add) = deletes(&l, cx);
        assert!(add);
        assert!(shown.contains(&0), "the oldest shows: {shown:?}");
        assert!(!shown.contains(&29), "the newest is turned out: {shown:?}");
        // A note added lands in view.
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_790_278_680);
        for c in ["h", "i"] {
            assert!(l.key(&ks(c, false, Some(c)), now));
        }
        assert!(l.add(now));
        assert_eq!(l.note_box().map(|b| b.back), Some(0.0));
        let (shown, _) = deletes(&l, cx);
        assert!(shown.contains(&30), "the note just added shows: {shown:?}");
        l.note_box = None;
        assert_eq!(l.wheel_box(5.), None, "no box: the page takes the turn");
    }

    #[test]
    fn escape_closes_the_note_box_before_anything_else() {
        let mut l = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        assert!(!l.escape(), "nothing open: Escape is not the layer's");
        assert!(!l.key(&ks("escape", false, None), SystemTime::now()));
        l.open("a".into(), "a title".into());
        assert_eq!(l.note_box().map(|b| b.nid.as_str()), Some("a"));
        assert!(
            l.key(&ks("escape", false, None), SystemTime::now()),
            "the note box takes Escape"
        );
        assert!(l.note_box().is_none());
        assert!(!l.escape());
    }

    /// Escape and a press beside the box are easy to do by accident, so the
    /// words typed are there when the box opens on that passage again, and a
    /// close that would lose them says so once.
    #[test]
    fn a_note_typed_and_not_added_is_kept_when_its_box_shuts() {
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        let now = SystemTime::now();
        let shown = |l: &NotesLayer| l.note_box().map(|b| b.draft.text());
        l.open("a".into(), "a title".into());
        l.key(&ks("w", false, Some("w")), now);
        assert!(l.key(&ks("escape", false, None), now));
        assert_eq!(shown(&l), None);
        l.open("b".into(), "another".into());
        assert_eq!(shown(&l).as_deref(), Some(""), "each passage has its own");
        l.open("a".into(), "a title".into());
        assert_eq!(shown(&l).as_deref(), Some("w"));
        assert!(l.escape());
        let mut next = layer("{}", "{}", ConcurSupport::Supported);
        next.carry_from(l);
        assert!(next.guard_close(), "closing would lose it");
        assert!(!next.guard_close(), "the second close goes");
        next.open("a".into(), "a title".into());
        assert_eq!(shown(&next).as_deref(), Some("w"));
        assert!(next.add(now));
        assert_eq!(next.pending.len(), 1);
        assert!(next.escape());
        next.pending.clear();
        next.refresh();
        assert!(!next.guard_close(), "added: nothing is left to lose");
    }

    /// Enter is a new line in the note; Ctrl+Enter adds it, as the brief's
    /// own dialog does, stamped with the time as notes.js stamps it.
    #[test]
    fn ctrl_enter_adds_and_enter_starts_a_new_line() {
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        l.open("a".into(), "a title".into());
        assert!(l.has_caret());
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_790_278_680);
        for c in ["o", "n", "e"] {
            assert!(l.key(&ks(c, false, Some(c)), now));
        }
        assert!(l.key(&ks("enter", false, None), now));
        assert!(l.key(&ks("t", false, Some("t")), now));
        assert_eq!(l.note_box().unwrap().draft.text(), "one\nt");
        assert_eq!(l.unsaved(), 0, "Enter added nothing");
        assert!(l.key(&ks("enter", true, None), now));
        assert_eq!(
            l.note_box().unwrap().draft.text(),
            "",
            "the draft is emptied"
        );
        assert_eq!(
            l.pending,
            [NoteEdit::Add {
                nid: "a".into(),
                title: "a title".into(),
                text: "one\nt".into(),
                ts: "2026-09-24 19:38".into()
            }]
        );
        assert_eq!(l.count_on("a"), 1, "shown before it is saved");
        // Whitespace alone is not a note.
        l.key(&ks("space", false, Some(" ")), now);
        l.key(&ks("enter", true, None), now);
        assert_eq!(l.unsaved(), 1);
    }

    /// A paste goes in at the caret with its line breaks, every kind of line
    /// break a newline and every other control character gone, then waits in
    /// the draft like typed words until Ctrl+Enter adds it. Over a selection
    /// it replaces the selection. With no box open it is not the layer's.
    #[test]
    fn a_paste_goes_in_at_the_caret_with_its_line_breaks() {
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_790_278_680);
        assert_eq!(
            l.paste(Pasted::Words("x".into()), now),
            Pasting::Pass,
            "no box open: not the layer's"
        );
        l.open("a".into(), "a title".into());
        for c in ["o", "k"] {
            l.key(&ks(c, false, Some(c)), now);
        }
        l.key(&ks("left", false, None), now);
        assert_eq!(
            l.paste(
                Pasted::Words("first\r\nsecond\rthird\u{1b}[201~\ttab".into()),
                now
            ),
            Pasting::Took
        );
        assert_eq!(
            l.note_box().unwrap().draft.text(),
            "ofirst\nsecond\nthird[201~\ttabk",
            "in at the caret, between the o and the k"
        );
        assert_eq!(l.unsaved(), 0, "a paste adds no note by itself");
        assert_eq!(l.said, None, "a whole paste says nothing");
        l.key(&ks("a", true, Some("a")), now);
        assert_eq!(l.paste(Pasted::Words("over it".into()), now), Pasting::Took);
        assert_eq!(
            l.note_box().unwrap().draft.text(),
            "over it",
            "ctrl+a then a paste replaces the lot"
        );
        l.key(&ks("enter", true, None), now);
        assert_eq!(
            l.pending,
            [NoteEdit::Add {
                nid: "a".into(),
                title: "a title".into(),
                text: "over it".into(),
                ts: "2026-09-24 19:38".into()
            }]
        );
    }

    /// A paste that would take a note past its limit is cut at the limit, and
    /// the bar says how much of it went in, in numbers a person reads; into a
    /// full draft nothing more goes, and the bar says that too.
    #[test]
    fn a_paste_past_the_limit_is_cut_and_the_bar_says_how_much_went_in() {
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        let now = SystemTime::now();
        l.open("a".into(), "a title".into());
        assert_eq!(
            l.paste(Pasted::Words("x".repeat(31_402)), now),
            Pasting::Took
        );
        let len = |l: &NotesLayer| l.note_box().unwrap().draft.text().chars().count();
        assert_eq!(len(&l), MAX_NOTE_CHARS);
        assert_eq!(
            l.said.as_ref().map(Said::text),
            Some("pasted 20,000 of 31,402 characters · a note holds 20,000")
        );
        assert_eq!(l.paste(Pasted::Words("more".into()), now), Pasting::Took);
        assert_eq!(len(&l), MAX_NOTE_CHARS);
        assert_eq!(
            l.said.as_ref().map(Said::text),
            Some("pasted 0 of 4 characters · a note holds 20,000")
        );
    }

    fn png() -> PastedPicture {
        PastedPicture::Bytes {
            bytes: vec![0x89, b'P', b'N', b'G'],
            ext: "png",
        }
    }

    /// A picture pasted into a note box goes back to the view to keep, onto
    /// the element the box is open on, stamped with the time; the draft is
    /// untouched, because a picture is attached, never written into a note.
    /// Before the document's list of pictures is read, and when it cannot be,
    /// a picture is refused in words. An empty clipboard is taken and does
    /// nothing, as in any text box.
    #[test]
    fn a_picture_goes_to_the_view_to_keep_on_the_open_element() {
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_790_278_680);
        l.open("a".into(), "a title".into());
        assert_eq!(l.paste(Pasted::Picture(png()), now), Pasting::Took);
        assert!(l
            .said
            .as_ref()
            .is_some_and(|s| s.text().contains("still being read")));
        assert_eq!(
            l.report(&[])["pictures"],
            serde_json::Value::Null,
            "unread is not none"
        );

        l.pictures_read("/state/pictures/b".into(), Err(Words::as_is("broken list")));
        assert_eq!(l.paste(Pasted::Picture(png()), now), Pasting::Took);
        assert!(l
            .said
            .as_ref()
            .is_some_and(|s| s.text().ends_with("broken list")));

        l.pictures_read(
            "/state/pictures/b".into(),
            Ok(DocImages::empty(Path::new("/r/b.html"))),
        );
        assert_eq!(
            l.paste(Pasted::Picture(png()), now),
            Pasting::Attach(Attaching {
                folder: "/state/pictures/b".into(),
                doc: "/r/b.html".into(),
                nid: "a".into(),
                picture: png(),
                ts: "2026-09-24 19:38".into(),
            })
        );
        assert_eq!(
            l.note_box().unwrap().draft.text(),
            "",
            "nothing in the note"
        );
        l.said = None;
        assert_eq!(l.paste(Pasted::Nothing, now), Pasting::Took);
        assert_eq!(l.said, None);
    }

    /// A picture kept is listed on its element by its label and never by its
    /// path, counts on the element's button, and follows the element's notes
    /// in the map with its full path. A map with no pictures is the one it
    /// always was.
    #[test]
    fn a_kept_picture_is_listed_by_label_and_mapped_by_path() {
        let root = std::env::temp_dir().join(format!(
            "td-notes-ui-pictures-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let doc = Path::new("/r/b.html");
        let folder = doc_images::folder(&root, doc);
        let r = |y| Some(rect_css(0.0, y, 700.0, 100.0));
        let anchors = vec![anchor("a", r(0.0), false), anchor("b", r(200.0), false)];
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        let before = l.map(&anchors).expect("a map");
        l.pictures_read(folder.clone(), doc_images::read(&folder, doc));
        assert_eq!(
            l.map(&anchors).expect("a map"),
            before,
            "no pictures, no change"
        );
        assert!(l.send(&anchors).is_none(), "nothing to send yet");

        let kept = doc_images::attach(&folder, doc, "b", b"shot", "png", "2026-09-29 11:02")
            .map(|(list, one)| (list, vec![one]));
        l.attached(kept);
        assert_eq!(
            l.said.as_ref().map(Said::text),
            Some("attached as [doc-image #1]")
        );
        l.open("b".into(), "b title".into());
        let report = l.report(&anchors);
        assert_eq!(report["pictures"], 1);
        assert_eq!(
            report["pictures_open"],
            serde_json::json!(["[doc-image #1]"])
        );
        let map = l.map(&anchors).expect("a map");
        let file = folder.join("doc-image-1.png");
        assert_eq!(
            report["picture_files"],
            serde_json::json!([{
                "nid": "b",
                "label": "[doc-image #1]",
                "path": file.display().to_string(),
                "here": true,
            }]),
            "what document_notes reads the pictures from"
        );
        assert!(map.contains("0 notes on 0 elements · 1 picture."), "{map}");
        assert!(map.contains(notes::PICTURES_LEGEND), "{map}");
        assert!(
            map.contains(&format!(
                "[b] b title\n  · [doc-image #1] ({})\n",
                file.display()
            )),
            "an element with only a picture still gets its line: {map}"
        );
        let marks = l.marks(&anchors, &view(), None);
        assert!(
            marks
                .iter()
                .any(|m| matches!(m, Mark::Button { nid, count: 1, .. } if nid == "b")),
            "the picture counts on its element's button: {marks:?}"
        );
        assert!(l.send(&anchors).is_some(), "a picture is something to send");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The pieces of a paste Claude Code lifts out as attachments, by the rule
    /// measured on 2.1.296: it cuts at every space before a `/` and at every
    /// line break, and takes any piece ending in a picture's extension. A
    /// lifted path leaves the map, and the picture leaves its element.
    fn lifted_from_a_paste(map: &str) -> Vec<String> {
        map.split('\n')
            .flat_map(|line| line.split(" /"))
            .map(|piece| piece.trim().to_lowercase())
            .filter(|piece| {
                [".png", ".jpg", ".jpeg", ".gif", ".webp"]
                    .iter()
                    .any(|ext| piece.ends_with(ext))
            })
            .collect()
    }

    /// Every picture keeps its path on its own element through an agent's
    /// paste, whatever its format, and one whose file went says so too.
    #[test]
    fn a_pictures_path_stays_on_its_element_through_an_agents_paste() {
        assert_eq!(
            lifted_from_a_paste("  · [doc-image #1] /s/doc-image-1.png").len(),
            1,
            "the rule finds the line as it used to be written"
        );
        let root = std::env::temp_dir().join(format!(
            "td-notes-ui-paste-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let doc = Path::new("/r/b.html");
        let folder = doc_images::folder(&root, doc);
        let r = |y| Some(rect_css(0.0, y, 700.0, 100.0));
        let anchors = vec![anchor("a", r(0.0), false), anchor("b", r(200.0), false)];
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        l.pictures_read(folder.clone(), doc_images::read(&folder, doc));
        for (nid, bytes, ext) in [
            ("a", &b"one"[..], "png"),
            ("b", b"two", "jpeg"),
            ("b", b"three", "webp"),
        ] {
            let kept = doc_images::attach(&folder, doc, nid, bytes, ext, "2026-11-04 22:40")
                .map(|(list, one)| (list, vec![one]));
            l.attached(kept);
        }
        std::fs::remove_file(folder.join("doc-image-3.webp")).unwrap();
        l.pictures_read(folder.clone(), doc_images::read(&folder, doc));
        let map = l.map(&anchors).expect("a map");
        assert_eq!(lifted_from_a_paste(&map), Vec::<String>::new(), "{map}");
        let one = folder.join("doc-image-1.png");
        let two = folder.join("doc-image-2.jpeg");
        let three = folder.join("doc-image-3.webp");
        assert!(
            map.contains(&format!(
                "[a] a title\n  · [doc-image #1] ({})\n",
                one.display()
            )),
            "{map}"
        );
        assert!(
            map.contains(&format!(
                "[b] b title\n  · [doc-image #2] ({})\n  · [doc-image #3] ({}) (not on this machine)\n",
                two.display(),
                three.display()
            )),
            "{map}"
        );
        assert_eq!(l.send(&anchors).expect("a send").pictures, Some(3));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The bar counts the pictures that went, in the reader's language, and
    /// says nothing of pictures it could not count.
    #[test]
    fn the_bar_counts_the_pictures_a_send_carried() {
        use crate::lang::Lang;
        assert_eq!(landed_counts(Lang::En, 0, None), "");
        assert_eq!(landed_counts(Lang::En, 0, Some(0)), "");
        assert_eq!(landed_counts(Lang::En, 0, Some(1)), " · 1 picture");
        assert_eq!(landed_counts(Lang::De, 0, Some(2)), " · 2 Bilder");
        assert_eq!(
            landed_counts(Lang::En, 1, Some(2)),
            " · 2 pictures · it includes 1 edit not saved into the file"
        );
    }

    /// A list that cannot be read is not a document with no pictures, so the
    /// map says so, and a send does not claim a count nobody read.
    #[test]
    fn a_list_of_pictures_that_cannot_be_read_is_said_in_the_map() {
        let r = |y| Some(rect_css(0.0, y, 700.0, 100.0));
        let anchors = vec![anchor("a", r(0.0), false)];
        let mut l = layer(r#"{"a":[{"text":"hi"}]}"#, "{}", ConcurSupport::Supported);
        l.pictures_read("/state/pictures/b".into(), Err(Words::as_is("broken list")));
        let map = l.map(&anchors).expect("a map");
        assert!(
            map.ends_with("\nPictures not listed here: broken list\n"),
            "{map}"
        );
        assert_eq!(l.send(&anchors).expect("a note to send").pictures, None);
    }

    /// What is on the clipboard, sorted: text is words; copied files are their
    /// paths, one word each, quoted where a path holds a space, never run
    /// together the way gpui's own `text()` joins them; a picture alone is a
    /// picture; words win over a picture beside them; nothing is nothing.
    #[test]
    fn a_clipboard_is_sorted_into_words_a_picture_or_nothing() {
        use gpui::{ExternalPaths, Image, ImageFormat};
        assert_eq!(Pasted::from_clipboard(None), Pasted::Nothing);
        let text = ClipboardItem::new_string("hello".into());
        assert_eq!(
            Pasted::from_clipboard(Some(&text)),
            Pasted::Words("hello".into())
        );
        let picture = Image::from_bytes(ImageFormat::Png, vec![0x89, b'P', b'N', b'G']);
        assert_eq!(
            Pasted::from_clipboard(Some(&ClipboardItem::new_image(&picture))),
            Pasted::Picture(png())
        );
        let files = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec!["/tmp/a.txt".into(), "/tmp/Screen shot.png".into()].into(),
            ))],
        };
        assert_eq!(
            Pasted::from_clipboard(Some(&files)),
            Pasted::Words("/tmp/a.txt '/tmp/Screen shot.png'".into()),
            "not every file is a picture: their paths"
        );
        let shots = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec!["/tmp/one.PNG".into(), "/tmp/Screen shot.jpeg".into()].into(),
            ))],
        };
        assert_eq!(
            Pasted::from_clipboard(Some(&shots)),
            Pasted::Picture(PastedPicture::Files(vec![
                "/tmp/one.PNG".into(),
                "/tmp/Screen shot.jpeg".into()
            ])),
            "every file a picture: pictures"
        );
        let both = ClipboardItem {
            entries: vec![
                ClipboardEntry::Image(picture),
                ClipboardEntry::String(gpui::ClipboardString::new("words".into())),
            ],
        };
        assert_eq!(
            Pasted::from_clipboard(Some(&both)),
            Pasted::Words("words".into())
        );
        assert_eq!(
            Pasted::from_clipboard(Some(&ClipboardItem { entries: vec![] })),
            Pasted::Nothing
        );
    }

    #[test]
    fn a_count_is_grouped_by_thousands() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(20_000), "20,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }

    /// Unsaved edits are deltas: deleting a note added here takes the add
    /// back, deleting one the file holds is a delete to save, and a stamp put
    /// down and peeled off again leaves nothing to save.
    #[test]
    fn unsaved_edits_are_deltas_that_cancel_where_they_should() {
        let mut l = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        let now = SystemTime::now();
        l.open("a".into(), "a title".into());
        l.add_note(
            "a".into(),
            "a title".into(),
            "mine".into(),
            "2026-09-24 11:00".into(),
        );
        assert_eq!(l.count_on("a"), 2);
        l.delete_shown(1);
        assert_eq!(l.unsaved(), 0, "an unsaved note deleted leaves nothing");
        l.delete_shown(0);
        assert_eq!(l.count_on("a"), 0);
        assert!(matches!(&l.pending[..], [NoteEdit::Delete { text, .. }] if text == "hello"));
        l.toggle_concur("ask-b", now).unwrap();
        assert_eq!(l.unsaved(), 2);
        l.toggle_concur("ask-b", now).unwrap();
        assert_eq!(l.unsaved(), 1, "put down and peeled off: nothing to save");
        assert!(l.can_save().is_ok());
    }

    /// Escape out of a square holding unsaved notes is kept once, with the
    /// bar saying what the next one throws away; with nothing unsaved, or on
    /// the second press, it is not the layer's.
    #[test]
    fn escape_with_unsaved_notes_keeps_the_square_open_once() {
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        assert!(!l.guard_close(), "nothing unsaved: Escape closes");
        l.add_note(
            "a".into(),
            "t".into(),
            "kept".into(),
            "2026-09-24 11:00".into(),
        );
        assert!(l.guard_close(), "the first Escape is kept");
        assert!(l.report(&[])["said"]
            .as_str()
            .unwrap()
            .contains("1 not kept"));
        assert!(!l.guard_close(), "the second closes");
        l.add_note(
            "a".into(),
            "t".into(),
            "more".into(),
            "2026-09-24 11:01".into(),
        );
        assert!(l.guard_close(), "a new edit asks again");
    }

    /// A save takes what is waiting; what is added while it runs waits for
    /// the next; a refusal keeps every edit.
    #[test]
    fn a_save_keeps_what_was_added_while_it_ran() {
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        l.add_note(
            "a".into(),
            "t".into(),
            "first".into(),
            "2026-09-24 11:00".into(),
        );
        let edits = l.begin_save();
        assert_eq!(edits.len(), 1);
        assert!(l.can_save().is_err(), "one save at a time");
        l.add_note(
            "a".into(),
            "t".into(),
            "second".into(),
            "2026-09-24 11:01".into(),
        );
        l.refused(Words::as_is("the disk said no"));
        assert_eq!(l.unsaved(), 2, "a refusal keeps every edit");
        let edits = l.begin_save();
        let mut written = NoteMap::default();
        let mut c = ConcurMap::default();
        apply(&mut written, &mut c, &edits[..1], &["a"], true).unwrap();
        l.saved(1, written, Some(c), "b.html");
        assert_eq!(l.unsaved(), 1, "the second waits for the next save");
        assert_eq!(l.count_on("a"), 2, "one in the file, one on top of it");
        l.confirmed("b.html");
        assert_eq!(l.report(&[])["said"], "saved into b.html ✓");
    }

    /// A save that works says so to an agent reading the report, and puts
    /// nothing on the bar: the line came and went on every pick and made the
    /// bar jump. A refusal is still drawn.
    #[test]
    fn a_save_that_works_draws_nothing_on_the_bar() {
        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        l.add_note(
            "a".into(),
            "t".into(),
            "x".into(),
            "2026-12-11 08:00".into(),
        );
        let edits = l.begin_save();
        assert_eq!(l.on_bar().count(), 0, "saving: nothing drawn");
        let mut written = NoteMap::default();
        let mut c = ConcurMap::default();
        apply(&mut written, &mut c, &edits, &["a"], true).unwrap();
        l.saved(edits.len(), written, Some(c), "b.html");
        assert_eq!(l.on_bar().count(), 0, "reading back: nothing drawn");
        l.confirmed("b.html");
        assert_eq!(l.on_bar().count(), 0, "confirmed: nothing drawn");
        assert_eq!(l.report(&[])["said"], "saved into b.html ✓");
        l.unconfirmed(Words::as_is("the file reads back different"));
        assert_eq!(l.on_bar().count(), 1, "a save that did not hold is drawn");
    }

    /// No island is read-only and says so; it never reads as "0 notes".
    #[test]
    fn a_page_without_an_island_says_it_is_read_only() {
        let none = NotesLayer::new(
            notes::read(b"<html><body><p>just a page</p></body></html>"),
            None,
            ConcurSupport::Unknown,
            0,
            Path::new("/r/page.html"),
        );
        assert_eq!(none.shown(), &Shown::NoIsland);
        let why = none.read_only().expect("read-only");
        assert!(why.contains("no notes island"), "{why}");
        assert_eq!(none.map(&[]), None, "nothing to map, not an empty map");
        assert!(none
            .marks(
                &[anchor("a", Some(rect_css(0., 0., 9., 9.)), true)],
                &view(),
                None
            )
            .is_empty());
        assert_eq!(none.report(&[])["state"], "no-island");
        assert_eq!(none.report(&[])["label"], "page.html");
        assert!(none.can_save().unwrap_err().contains("no notes island"));
        // An island whose script never ran is read-only too, and so is one
        // the browser cannot read.
        let unread = layer("{\"a\":", "{}", ConcurSupport::Supported);
        assert!(matches!(unread.shown(), Shown::Unreadable(_)));
        assert!(unread.read_only().is_some());
        let script_less = NotesLayer::new(
            notes::read(b"<script id=\"report-notes\">{}</script>"),
            None,
            ConcurSupport::Unknown,
            0,
            Path::new("/r/p.html"),
        );
        assert_eq!(script_less.shown(), &Shown::NoScript);
    }

    /// ↪ is drawn only when an agent pane is beside the brief, names it when
    /// the pane says there is a choice, and never on a page with no notes to
    /// send. It can be pressed once there is something in the map.
    ///
    /// Mutation-tested: drawing the button whenever the page shows notes
    /// fails this.
    #[test]
    fn the_send_button_is_absent_when_no_agent_pane_is_beside_the_brief() {
        let anchors = vec![anchor("a", Some(rect_css(0.0, 0.0, 700.0, 200.0)), false)];
        let l = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        assert_eq!(
            l.send_button(&anchors, None),
            None,
            "nobody beside: no button"
        );
        assert_eq!(
            l.send_button(&anchors, Some("agent")),
            Some(("↪ send to agent".to_string(), true))
        );
        assert_eq!(
            l.send_button(&anchors, Some("CLAUDE")).map(|b| b.0),
            Some("↪ send to CLAUDE".to_string())
        );
        let empty = layer("{}", "{}", ConcurSupport::Supported);
        assert_eq!(
            empty.send_button(&anchors, Some("agent")),
            Some(("↪ send to agent".to_string(), false)),
            "drawn, and dim until there is a note"
        );
        assert_eq!(empty.send(&anchors), None);
        let read_only = NotesLayer::new(
            notes::read(b"<html><body><p>just a page</p></body></html>"),
            None,
            ConcurSupport::Unknown,
            0,
            Path::new("/r/page.html"),
        );
        assert_eq!(read_only.send_button(&anchors, Some("agent")), None);
    }

    /// Somebody opening their first brief is told, above the bar, how to
    /// note, how to see what takes a note, how to stamp and how to send. The
    /// line goes at the first mark of any kind, is never drawn on a page that
    /// takes no notes, waits for the pictures to be read, and says only what
    /// the page and the pane can do: no stamp on a page without concurs, no
    /// send with nobody beside. Every language draws all four clauses and
    /// keeps the name ↪ sends to.
    ///
    /// Mutation-tested: dropping the concur, picture or pending checks, or
    /// adding the stamp clause unconditionally, fails this.
    #[test]
    fn the_first_time_line_is_drawn_on_an_empty_brief_until_its_first_mark() {
        use crate::lang::Lang;
        let read = |l: &mut NotesLayer| {
            l.pictures_read(
                "/state/pictures/b".into(),
                Ok(DocImages::empty(Path::new("/r/b.html"))),
            )
        };
        let full = "click anything to note it · hold Alt to see what takes one \
                    · ✓ stamps a decision · ↪ sends your notes to agent";

        let mut l = layer("{}", "{}", ConcurSupport::Supported);
        assert_eq!(
            l.first_time_line_in(Some("agent"), Lang::En),
            None,
            "pictures unread: unread is not none"
        );
        read(&mut l);
        assert_eq!(
            l.first_time_line_in(Some("agent"), Lang::En).as_deref(),
            Some(full)
        );
        assert_eq!(
            l.first_time_line_in(None, Lang::En).as_deref(),
            Some(
                "click anything to note it · hold Alt to see what takes one · ✓ stamps a decision"
            ),
            "nobody beside: no send clause"
        );
        l.add_note(
            "a".into(),
            "a title".into(),
            "mine".into(),
            "2026-10-21 18:00".into(),
        );
        assert_eq!(
            l.first_time_line_in(Some("agent"), Lang::En),
            None,
            "gone at the first note"
        );

        let mut stamped = layer("{}", "{}", ConcurSupport::Supported);
        read(&mut stamped);
        stamped.toggle_concur("ask-b", SystemTime::now()).unwrap();
        assert_eq!(
            stamped.first_time_line_in(Some("agent"), Lang::En),
            None,
            "gone at the first stamp"
        );
        let mut kept = layer(
            "{}",
            r#"{"ask-b":"2026-10-21 18:00"}"#,
            ConcurSupport::Supported,
        );
        read(&mut kept);
        assert_eq!(
            kept.first_time_line_in(Some("agent"), Lang::En),
            None,
            "a stamp in the file"
        );
        let mut noted = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        read(&mut noted);
        assert_eq!(
            noted.first_time_line_in(Some("agent"), Lang::En),
            None,
            "a note in the file"
        );
        noted.open("a".into(), "a title".into());
        noted.delete_shown(0);
        assert_eq!(noted.count_on("a"), 0);
        assert_eq!(
            noted.first_time_line_in(Some("agent"), Lang::En),
            None,
            "nothing left on the page, but a deletion waiting to be saved"
        );

        let mut pictured = layer("{}", "{}", ConcurSupport::Supported);
        let root = std::env::temp_dir().join(format!("td-first-line-{}", std::process::id()));
        let doc = Path::new("/r/b.html");
        let folder = doc_images::folder(&root, doc);
        pictured.pictures_read(folder.clone(), doc_images::read(&folder, doc));
        assert!(
            pictured.first_time_line_in(None, Lang::En).is_some(),
            "an empty folder is none"
        );
        let kept = doc_images::attach(&folder, doc, "b", b"shot", "png", "2026-10-21 18:00")
            .map(|(list, one)| (list, vec![one]));
        pictured.attached(kept);
        assert_eq!(
            pictured.first_time_line_in(None, Lang::En),
            None,
            "gone at the first picture"
        );
        let _ = std::fs::remove_dir_all(&root);

        let mut old = layer("{}", "{}", ConcurSupport::NotSupported);
        read(&mut old);
        assert_eq!(
            old.first_time_line_in(Some("agent"), Lang::En).as_deref(),
            Some("click anything to note it · hold Alt to see what takes one · ↪ sends your notes to agent"),
            "a page that takes no concurs is not told to stamp"
        );

        let mut read_only = NotesLayer::new(
            notes::read(b"<html><body><p>just a page</p></body></html>"),
            None,
            ConcurSupport::Unknown,
            0,
            Path::new("/r/page.html"),
        );
        read(&mut read_only);
        assert_eq!(read_only.first_time_line_in(Some("agent"), Lang::En), None);

        let mut fresh = layer("{}", "{}", ConcurSupport::Supported);
        read(&mut fresh);
        for lang in Lang::ALL {
            let line = fresh.first_time_line_in(Some("CLAUDE"), lang).unwrap();
            assert_eq!(
                line.matches(" · ").count(),
                3,
                "{lang:?}: four clauses in {line}"
            );
            assert!(line.contains("CLAUDE"), "{lang:?} keeps the name: {line}");
            assert!(line.contains('✓') && line.contains('↪'), "{lang:?}: {line}");
            if lang != Lang::En {
                assert_ne!(
                    line,
                    full.replace("agent", "CLAUDE"),
                    "{lang:?} is translated"
                );
            }
        }
    }

    /// What the report and the control socket carry is the English; the bar
    /// draws the same thing through the `_in` twin, in the reader's language.
    /// English through the twin is the report, word for word, and every
    /// language keeps the name of the pane ↪ sends to.
    #[test]
    fn the_report_words_stay_english_and_the_bar_draws_them_in_the_readers_language() {
        use crate::lang::Lang;
        let anchors = vec![anchor("a", Some(rect_css(0.0, 0.0, 700.0, 200.0)), false)];
        let l = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        assert_eq!(
            l.send_button(&anchors, Some("CLAUDE")),
            l.send_button_in(&anchors, Some("CLAUDE"), Lang::En)
        );
        assert_eq!(l.can_save(), l.can_save_in(Lang::En));
        assert_eq!(
            l.can_save().unwrap_err(),
            "Nothing to save: every note here is already in the file."
        );
        let read_only = NotesLayer::new(
            notes::read(b"<html><body><p>just a page</p></body></html>"),
            None,
            ConcurSupport::Unknown,
            0,
            Path::new("/r/page.html"),
        );
        assert_eq!(read_only.read_only(), read_only.read_only_in(Lang::En));
        assert_eq!(read_only.can_edit(), read_only.can_edit_in(Lang::En));
        for lang in Lang::ALL {
            let (label, _) = l.send_button_in(&anchors, Some("CLAUDE"), lang).unwrap();
            assert!(label.contains("CLAUDE"), "{lang:?}: {label}");
            assert!(read_only.read_only_in(lang).is_some(), "{lang:?}");
        }
    }

    /// The bar says its words in the reader's language, and the report the
    /// control socket hands to CLIs and agents carries the same words in
    /// English — for what the bar said and for what the last ↪ said. A
    /// report that read the bar's text instead says `de`/`ja` here and fails.
    #[test]
    fn the_report_says_in_english_what_the_bar_says_in_the_readers_language() {
        use crate::lang::Lang;
        let mut l = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        let unsaved = |lang: Lang| lang.count(&lang.strings().parts.notes_close_not_kept_n, 2);
        l.say(Said::Refused(Words::said_in(Lang::De, |lang| {
            format!("{} · {}", lang.code(), unsaved(lang))
        })));
        l.say_sent(Said::Done(Words::said_in(Lang::Ja, |lang| {
            format!("{} sent", lang.code())
        })));
        assert_eq!(
            l.said.as_ref().map(Said::text),
            Some(format!("de · {}", unsaved(Lang::De)).as_str()),
            "the bar draws the reader's language"
        );
        assert_eq!(l.sent.as_ref().map(Said::text), Some("ja sent"));
        let report = l.report(&[]);
        assert_eq!(report["said"], format!("en · {}", unsaved(Lang::En)));
        assert_eq!(report["sent"], "en sent");
        // Words from outside the table (an OS error) sit inside a sentence
        // in each language, English in the report.
        let why = Words::as_is("disk full").within(|lang, why| format!("{}: {why}", lang.code()));
        assert_eq!(why.english(), "en: disk full");
    }

    /// A send never retries or claims persistence, even with edits waiting.
    #[test]
    fn send_carries_the_map_without_saving() {
        let anchors = vec![anchor("a", Some(rect_css(0.0, 0.0, 700.0, 200.0)), false)];
        let mut l = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        let clean = l.send(&anchors).expect("a saved note is a map");
        assert_eq!(clean.unsaved, 0);
        l.add_note(
            "a".into(),
            "a title".into(),
            "not saved yet".into(),
            "2026-09-25 09:00".into(),
        );
        let s = l.send(&anchors).expect("a map to send");
        assert!(
            s.map.contains("hello") && s.map.contains("not saved yet"),
            "{}",
            s.map
        );
        assert_eq!(s.map, l.map(&anchors).unwrap(), "the copy map's text");
        assert_eq!(
            s.unsaved, 1,
            "sending does not claim a failed write succeeded"
        );
        assert_eq!(l.unsaved(), 1, "sending does not mutate the pending edits");
        assert_eq!(
            l.send_button(&anchors, Some("agent")).map(|b| b.0),
            Some("↪ send to agent".to_string())
        );
    }

    /// Where the file cannot be saved into, ↪ still sends and counts what
    /// the file will not hold; and what the send said stays on the bar
    /// through the save's own progress, until the next edit.
    #[test]
    fn send_without_a_save_counts_the_unsaved_and_its_answer_outlives_the_save() {
        let anchors = vec![anchor("a", Some(rect_css(0.0, 0.0, 700.0, 200.0)), false)];
        let mut l = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        l.add_note(
            "a".into(),
            "t".into(),
            "one".into(),
            "2026-09-25 09:00".into(),
        );
        l.set_gone(true);
        let s = l.send(&anchors).expect("still a map");
        assert_eq!(s.unsaved, 1);
        assert_eq!(
            l.send_button(&anchors, Some("agent")).map(|b| b.0),
            Some("↪ send to agent".to_string())
        );
        l.set_gone(false);
        let _ = l.begin_save();
        l.say_sent(Said::Done(Words::as_is("in the agent's prompt, not sent")));
        l.confirmed("brief.html");
        let bar = l.report(&anchors);
        assert_eq!(bar["sent"], "in the agent's prompt, not sent");
        assert_eq!(bar["said"], "saved into brief.html ✓");
        l.add_note(
            "a".into(),
            "t".into(),
            "two".into(),
            "2026-09-25 09:01".into(),
        );
        assert_eq!(l.report(&anchors)["sent"], serde_json::Value::Null);
    }

    /// Every way a page cannot be saved into is said in words before
    /// anyone presses save: a format newer than TD, a build input.
    #[test]
    fn a_page_says_why_it_cannot_be_saved_into() {
        let future = NotesLayer::new(
            notes::read(
                b"<script id=\"report-notes\" data-format=\"2\">{}</script><script>function tag() {} // reader notes</script>",
            ),
            Some("f.html".into()),
            ConcurSupport::Supported,
            3,
            Path::new("/r/f.html"),
        );
        let mut future = future;
        assert!(future.can_save().unwrap_err().contains("format 2"));
        future.open("a".into(), "t".into());
        assert!(!future.has_caret(), "no draft to type into");
        assert!(!future.add(SystemTime::now()));
        let build = NotesLayer::new(
            notes::read(b"<script id=\"report-notes\">{}</script><script>function tag() {} // reader notes</script>"),
            None,
            ConcurSupport::Supported,
            3,
            Path::new("/r/_x_body.html"),
        );
        assert!(build.can_save().unwrap_err().contains("build input"));
    }

    fn kept_map(json: &str) -> NoteMap {
        match notes::parse_json(json.as_bytes()).expect("a map") {
            notes::Json::Obj(o) => NoteMap(o),
            _ => panic!("an object"),
        }
    }

    fn md_anchor(nid: &str, title: &str, line: u32) -> Anchor {
        let mut a = anchor(nid, Some(rect_css(0.0, 0.0, 700.0, 40.0)), false);
        a.title = title.into();
        a.line = Some(line);
        a
    }

    /// A Markdown document's layer counts every note TD keeps for it, one on
    /// words the file no longer has included, and its map names lines; and
    /// keeping a note says nothing.
    ///
    /// Mutation-tested: counting only the notes on present anchors fails this.
    #[test]
    fn a_markdown_layer_counts_every_kept_note_and_maps_lines() {
        let anchors = vec![md_anchor("h-a", "# A", 7)];
        let doc = Path::new("/r/plan.md");
        let mut l = NotesLayer::for_markdown(
            doc,
            Ok(kept_map(
                r##"{"h-a":[{"text":"one","title":"# A","ts":"2026-09-25 10:00"}],"p-gone":[{"text":"two","title":"Gone words","ts":"2026-09-25 10:01"}]}"##,
            )),
        );
        assert_eq!(
            l.counts(&anchors),
            (2, None),
            "the one on gone words counts"
        );
        let map = l.map(&anchors).expect("a map");
        assert!(map.starts_with("NOTES — /r/plan.md\n"), "{map}");
        assert!(map.contains("[L7] # A\n  · one"), "{map}");
        assert!(
            map.contains("On words no longer in the file:\n\n[p-gone] Gone words\n  · two"),
            "{map}"
        );
        assert_eq!(l.report(&anchors)["kept"], "store");
        assert_eq!(l.store_doc(), Some(doc));

        let empty = NotesLayer::for_markdown(doc, Ok(NoteMap::default()));
        assert_eq!(
            empty.send(&anchors),
            None,
            "nothing written, nothing to send"
        );
        let unreadable =
            NotesLayer::for_markdown(doc, Err("its notes were kept by a newer TD".into()));
        assert!(
            unreadable.read_only().is_some(),
            "the bar says why it takes none"
        );
        assert!(
            unreadable.can_edit().is_err(),
            "and nothing is written over it"
        );

        l.add_note(
            "h-a".into(),
            "# A".into(),
            "three".into(),
            "2026-09-25 10:02".into(),
        );
        assert!(l.wants_keeping());
        let edits = l.begin_save();
        assert_eq!(edits.len(), 1);
        assert_eq!(
            l.report(&anchors)["said"],
            serde_json::Value::Null,
            "keeping says nothing"
        );
        assert!(!l.wants_keeping(), "one keep at a time");
        let mut after = l.notes().cloned().expect("notes");
        let mut c = ConcurMap::default();
        apply(&mut after, &mut c, &[], &[], false).unwrap();
        l.kept(1, after);
        assert_eq!(l.unsaved(), 0);
        assert_eq!(l.counts(&anchors).0, 3);
    }

    /// Closing over a note not yet kept is held once, in the words of a
    /// store rather than a file.
    #[test]
    fn a_markdown_note_not_yet_kept_holds_a_close_once() {
        let mut l = NotesLayer::for_markdown(Path::new("/r/plan.md"), Ok(NoteMap::default()));
        l.add_note(
            "h-a".into(),
            "# A".into(),
            "x".into(),
            "2026-09-25 10:00".into(),
        );
        assert!(l.guard_close());
        let said = l.report(&[])["said"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(said.contains("not kept"), "{said}");
        assert!(!l.guard_close(), "the second close goes");
    }

    /// Notes on words a Markdown file no longer has are found, open to be
    /// read and deleted, and take no new note: there is nothing left to
    /// hang one on.
    ///
    /// Mutation-tested: letting a box on gone words take a caret fails this.
    #[test]
    fn notes_on_gone_words_can_be_deleted_and_not_added_to() {
        let anchors = vec![md_anchor("h-a", "# A", 7)];
        let mut l = NotesLayer::for_markdown(
            Path::new("/r/plan.md"),
            Ok(kept_map(
                r##"{"h-a":[{"text":"one","title":"# A","ts":"2026-09-25 10:00"}],"p-gone":[{"text":"two","title":"Gone words","ts":"2026-09-25 10:01"}]}"##,
            )),
        );
        assert_eq!(
            l.orphans(&anchors),
            vec![("p-gone".to_string(), "Gone words".to_string())]
        );
        l.open_gone("p-gone".into(), "Gone words".into());
        assert!(!l.has_caret(), "no draft on gone words");
        assert!(!l.add(SystemTime::now()), "and nothing added");
        l.delete_shown(0);
        assert_eq!(
            l.orphans(&anchors),
            Vec::<(String, String)>::new(),
            "deleted"
        );
        assert_eq!(l.unsaved(), 1, "a delete waiting to be kept");
        let brief = layer(ONE_NOTE, "{}", ConcurSupport::Supported);
        assert!(brief.orphans(&[]).is_empty(), "a brief has no such notes");
    }
    #[test]
    fn deleting_a_note_during_its_save_does_not_discard_the_next_review() {
        let scratch = crate::testsync::Scratch::new("markdown-inflight-delete");
        let doc = scratch.path().join("plan.md");
        let store = scratch.path().join("notes.json");
        let source = "The reviewed paragraph has these exact original words.";
        let frame = super::super::md_notes::Frame {
            revision: Some(crate::artifact_archive::digest(source.as_bytes())),
            anchors: super::super::md_notes::anchors(&super::super::markdown::parse(source, None)),
        };
        let anchor = frame.anchors[0].clone();
        let mut layer = NotesLayer::for_markdown(&doc, Ok(NoteMap::default()));
        layer.set_markdown_frame(frame.clone());
        layer.add_note(
            anchor.nid.clone(),
            anchor.title.clone(),
            "First note".into(),
            "first".into(),
        );
        let first = layer.begin_save();
        let first_context = layer.markdown_contexts();
        assert!(layer.left_waiting().is_none(), "nothing written since");
        layer.add_note(
            anchor.nid.clone(),
            anchor.title,
            "Second note".into(),
            "second".into(),
        );
        layer.delete_note(
            anchor.nid.clone(),
            "First note".into(),
            Some("first".into()),
        );
        // The view may go before the first save lands: what was written since is
        // what it still has to keep, each with where it was made.
        let (whose, edits, contexts) = layer.left_waiting().unwrap();
        assert_eq!((whose, edits.len(), contexts.len()), (doc.clone(), 2, 2));
        assert!(!edits.contains(&first[0]));
        let saved =
            super::super::md_notes::keep_with_evidence(&store, &doc, &first, &first_context)
                .unwrap();
        layer.kept(1, super::super::md_notes::evidence::display(&saved, &frame));
        assert_eq!(
            layer.unsaved(),
            2,
            "the second add and the queued delete both remain"
        );
        assert_eq!(
            layer.notes().unwrap().on(&anchor.nid)[0].text,
            "Second note"
        );
        let edits = layer.begin_save();
        let kept = super::super::md_notes::keep_with_evidence(
            &store,
            &doc,
            &edits,
            &layer.markdown_contexts(),
        )
        .unwrap();
        assert_eq!(kept.count(), 1);
        assert_eq!(kept.on(&anchor.nid)[0].text, "Second note");
    }
}
