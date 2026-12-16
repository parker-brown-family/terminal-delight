//! What a page engine is asked, and what it answers.
//!
//! An engine turns an HTML file into pixels and geometry. It never writes the
//! file and never owns the notes: TD's notes layer sits on top of whatever
//! engine drew the page, so swapping the engine cannot break a brief. The
//! first engine is a snapshot of the page taken by headless Chromium
//! ([`super::snapshot`]); a live engine later answers the same calls.
//!
//! Every call blocks. The view makes them from gpui's background pool, never
//! from the foreground, and everything returned by one [`PageEngine::open`]
//! comes from one page instance and one layout pass: a brief can lay out 17–29
//! CSS px taller on a later load, so anchors from one load and pixels from
//! another would disagree at the seams.
//!
//! **Absent is not zero.** A rect the browser reports as 0 × 0 — an element
//! inside a closed dialog — arrives here as `None`, never as a rectangle at the
//! origin.
//!
//! No `crate::` paths, so the engine tests can compile this file on its own.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Dependency {
    pub path: PathBuf,
    /// None is a measured missing file; failure to inspect is an error.
    pub hash: Option<u64>,
}

impl Dependency {
    pub fn read(path: PathBuf) -> std::io::Result<Self> {
        use std::io::Read;
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self { path, hash: None })
            }
            Err(e) => return Err(e),
        };
        if file.metadata()?.len() > 128 << 20 {
            return Err(std::io::Error::other(
                "resource exceeds cache admission limit",
            ));
        }
        let mut hash = 0xcbf29ce484222325u64;
        let mut buf = [0u8; 65536];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            for &b in &buf[..n] {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x100000001b3);
            }
        }
        Ok(Self {
            path,
            hash: Some(hash),
        })
    }

    pub fn unchanged(&self) -> bool {
        Self::read(self.path.clone()).is_ok_and(|now| now == *self)
    }
}

/// Pixels and geometry for an HTML page.
pub trait PageEngine: Send + Sync {
    fn name(&self) -> &'static str;
    /// Load and lay out once. Everything returned comes from that one pass.
    fn open(&self, req: &PageRequest) -> Result<PageLayout, EngineError>;
    /// A band of the page as laid out by `open`, full layout width, as PNG.
    /// `Err(Stale)` when `generation` is not the page's current one.
    fn tile(&self, page: PageId, generation: u64, band: Band) -> Result<Tile, EngineError>;
    /// One of the page's own `<dialog>`s, opened by id rather than through
    /// the page's wiring: six briefs ship dialog buttons with no script
    /// behind them, and the button-to-dialog mapping is plain markup.
    fn dialog(&self, page: PageId, generation: u64, id: &str) -> Result<DialogRender, EngineError>;
    fn close(&self, page: PageId);
    /// Whether a press or a hover TD does not answer itself may reach the
    /// page's own script (`interactive` in `documents.toml`). An engine with
    /// no live page has nothing to hand it to.
    fn interactive(&self) -> bool {
        false
    }
    /// Hand a press or a hover to the page, as a real pointer event its own
    /// script answers, and say what came of it. `Err(Stale)` when
    /// `generation` is not the page's current one, `Err(Closed)` when the
    /// page is gone; see [`PageInput`] and [`InputAnswer`].
    fn input(
        &self,
        _page: PageId,
        _generation: u64,
        _input: PageInput,
    ) -> Result<InputAnswer, EngineError> {
        Err(EngineError::Closed)
    }
    /// The pointer left: whatever a hover opened shuts, and the page goes
    /// back to how it is photographed. Harmless on a page never hovered.
    fn leave(&self, _page: PageId) {}

    /// A choice card was picked (or, with `None`, the pick taken back): show
    /// it on the page kept for presses as the page's own notes script would
    /// draw it, and photograph the choice, so the reader can draw the pick at
    /// once while the brief is drawn again from the saved file. The page is
    /// put back as it was afterwards. `Ok(None)` when the page has no such
    /// choice.
    fn show_pick(
        &self,
        _page: PageId,
        _generation: u64,
        _nid: &str,
        _option: Option<&str>,
    ) -> Result<Option<Patch>, EngineError> {
        Err(EngineError::Closed)
    }

    /// Leave a pick on the page kept for presses, as the brief's own script
    /// would show it, with no photograph.
    fn set_pick(
        &self,
        _page: PageId,
        _generation: u64,
        _nid: &str,
        _option: Option<&str>,
    ) -> Result<(), EngineError> {
        Err(EngineError::Closed)
    }
    /// Complete local resource inventory after capture. Unknown means this
    /// render must not be reused from disk.
    fn dependencies(&self, _page: PageId) -> Option<Vec<Dependency>> {
        None
    }
    /// Stop whatever the engine runs, now: TD is quitting.
    fn shutdown(&self) {}
    /// Load the file as it is on disk now, in a page of its own, and report
    /// what the brief's own script shows: which anchors carry notes and
    /// stamps, and where every anchor is. The page is closed before this
    /// returns. What a save checks itself against.
    fn read_back(&self, path: &Path, geometry: Geometry) -> Result<PageLayout, EngineError> {
        let bytes = std::fs::read(path).map_err(|e| EngineError::Page(e.to_string()))?;
        let layout = self.open(&PageRequest {
            path: path.to_path_buf(),
            geometry,
            expect: layout_hash(&bytes),
        })?;
        if let Some(page) = layout.page {
            self.close(page);
        }
        Ok(layout)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct PageId(pub u64);

/// The page's CSS width and viewport height, and device pixels per CSS pixel.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Geometry {
    pub css_width: u32,
    pub viewport_css_height: u32,
    /// The window's scale factor (times a zoom, when there is one).
    pub scale: f32,
}

impl Geometry {
    /// The scale as the number it was meant to be. A window's 1.6 arrives as
    /// the f32 nearest 1.6, which is 1.60000002; multiplied out to 25,000
    /// rows that is a row too many, and a row too many is a band nobody
    /// captured.
    fn exact_scale(&self) -> f64 {
        (f64::from(self.scale.max(0.01)) * 10_000.0).round() / 10_000.0
    }

    /// A band of `height_dev` device rows starting at `top_dev`, in CSS px.
    pub fn band_css(&self, band: Band) -> (f64, f64) {
        let s = self.exact_scale();
        (f64::from(band.top_dev) / s, f64::from(band.height_dev) / s)
    }

    /// How tall every band but the last is: one screen, bounded so a very
    /// tall window still decodes in manageable pieces.
    pub fn band_step(&self) -> u32 {
        self.height_dev(self.viewport_css_height as f32)
            .clamp(256, 4096)
    }

    /// The page's height in device pixels, rounded up so the last row of
    /// the page is never cut off.
    pub fn height_dev(&self, height_css: f32) -> u32 {
        (f64::from(height_css) * self.exact_scale() - 1e-6)
            .ceil()
            .max(0.0) as u32
    }
}

/// Which bytes the anchors were laid out from.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct LayoutHash {
    /// Document bytes outside the reader-owned islands. Guards writes.
    pub body: u64,
    /// Ordinary pick notes affect the photographed card styles. Guards pixels.
    pub picks: Option<u64>,
}

pub struct PageRequest {
    pub path: PathBuf,
    pub geometry: Geometry,
    /// The hash of the bytes the caller read. The engine re-reads the file
    /// after the load and answers `FileChanged` if they differ, so a render
    /// is never paired with bytes it was not made from.
    pub expect: LayoutHash,
}

/// A horizontal band of the page, in device pixels.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct Band {
    pub top_dev: u32,
    pub height_dev: u32,
}

/// The spike's tile height: 2,048 device rows, 12.1 MiB of BGRA at 1,549 wide.
/// Tall enough that a viewport spans two or three, short enough that five
/// resident stay near 61 MiB.
pub const TILE_DEV: u32 = 2048;

/// Every band of a page `height_dev` rows tall, top to bottom.
pub fn bands(height_dev: u32) -> Vec<Band> {
    let mut out = Vec::new();
    let mut top = 0;
    while top < height_dev {
        out.push(Band {
            top_dev: top,
            height_dev: TILE_DEV.min(height_dev - top),
        });
        top += TILE_DEV;
    }
    out
}

pub struct Tile {
    pub band: Band,
    pub png: Vec<u8>,
    pub width_dev: u32,
    pub height_dev: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PageLayout {
    /// `None` when read from the cache: no live page behind it.
    pub page: Option<PageId>,
    pub generation: u64,
    pub rendered: LayoutHash,
    pub geometry: Geometry,
    pub height_css: f32,
    /// notes.js's FILE: `window.NOTES_FILE`, else the location's basename.
    /// `None` when no notes.js ran.
    pub notes_file: Option<String>,
    /// Explicit target geometry from a brief's reading script; absent is unsupported/unknown.
    #[serde(default)]
    pub reading_layout: Option<ReadingLayout>,
    pub capability: NotesCapability,
    /// Document order, as notes.js tags them. Collected in the same pass as
    /// the tiles for the notes layer, which reads them; this slice draws none.
    pub anchors: Vec<Anchor>,
    pub links: Vec<Link>,
    /// Every name a fragment arriving from another document can use: each
    /// id on the page and each `<a name>`, once, in document order. `None`
    /// from a probe too old to report them, which is unknown, not "names
    /// nothing".
    #[serde(default)]
    pub targets: Option<Vec<Target>>,
    pub openers: Vec<Opener>,
    /// Every content `<dialog>` by id: all but notes.js's own `#d-note` and
    /// `#d-export`.
    pub dialogs: Vec<String>,
    /// Page errors, dead openers, dialogs that overflowed.
    pub diagnostics: Vec<String>,
    /// Every `<video>` and `<audio>` outside a dialog, in document order.
    /// `None` from a probe too old to report them, which is unknown, not
    /// "has none".
    #[serde(default)]
    pub videos: Option<Vec<PageVideo>>,
    /// Everything on the page a press does something to that TD does not
    /// answer itself: buttons, expandable sections, tabs, anything the page
    /// marks pressable. A press there goes to the page's own script. `None`
    /// from a probe too old to report them, which is unknown, not "none".
    #[serde(default)]
    pub controls: Option<Vec<RectCss>>,
    /// Everything that opens a hover card when the pointer rests on it.
    /// `None` is unknown, as above.
    #[serde(default)]
    pub hovers: Option<Vec<RectCss>>,
}

/// A `<video>` or `<audio>` on a page. The page is a photograph, so the
/// player in it is a picture of a player; a press on its box opens the file
/// it plays as a clip over the page instead.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageVideo {
    /// An `<audio>`: a sound, not a film. Absent in a layout from a probe
    /// that reported only `<video>`s, where every one is a film, so false
    /// there is what the probe saw rather than a guess.
    #[serde(default)]
    pub sound: bool,
    /// The file it plays, as the browser resolved it against the page:
    /// the source it chose, else its first `<source>`, else its `src`.
    /// A film the page carries inside itself arrives as its `data:` address,
    /// and the page cache swaps that for a file it keeps
    /// (`cache::keep_clips`) before a view adopts the layout. `None` for a
    /// video a script feeds (a blob, a stream), which names no file anything
    /// else could open.
    #[serde(default)]
    pub src: Option<String>,
    #[serde(default, deserialize_with = "rect_or_none")]
    pub rect: Option<RectCss>,
    /// Why a film the page carried was not kept, when it was not: with no
    /// `src`, this is what a press on it says. Absent, a video with no `src`
    /// is one a script feeds.
    #[serde(default)]
    pub unkept: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadingLayout {
    pub document: String,
    pub revision: String,
    pub targets: Vec<ReadingTarget>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadingTarget {
    pub anchor: String,
    pub title: String,
    pub kind: String,
    pub parent: Option<String>,
    /// Words in the passage the clock measures, from the page's `describe()`.
    /// Absent on a page built before it sent them: unknown, never zero.
    #[serde(default)]
    pub words: Option<u32>,
    #[serde(default, deserialize_with = "rect_or_none")]
    pub rect: Option<RectCss>,
}

impl PageLayout {
    /// Match the first capture to the viewport instead of photographing an
    /// extra almost-full band before the reader can see a complete screen.
    /// Bound very tall windows to keep individual decodes manageable.
    pub fn bands(&self) -> Vec<Band> {
        let height = self.geometry.height_dev(self.height_css);
        let step = self.geometry.band_step();
        if step == TILE_DEV {
            return bands(height);
        }
        (0..height)
            .step_by(step as usize)
            .map(|top_dev| Band {
                top_dev,
                height_dev: step.min(height - top_dev),
            })
            .collect()
    }

    /// Keep the same uniquely named passage at the same offset after a
    /// revision. An absent or duplicated name falls back to page fraction.
    pub fn reading_top(&self, previous: &Self, top: f32) -> f32 {
        let anchor = previous
            .anchors
            .iter()
            .filter(|a| a.dialog.is_none())
            .filter_map(|a| {
                a.rect
                    .filter(|r| r.y <= top && top < r.y + r.h)
                    .map(|r| (a, r))
            })
            .max_by(|(_, a), (_, b)| a.y.total_cmp(&b.y));
        if let Some((anchor, rect)) = anchor {
            let mut before = previous.anchors.iter().filter(|a| a.nid == anchor.nid);
            let mut after = self
                .anchors
                .iter()
                .filter(|a| a.nid == anchor.nid && a.dialog.is_none());
            if before.next().is_some() && before.next().is_none() {
                if let Some(next) = after.next().and_then(|a| a.rect) {
                    if after.next().is_none() {
                        return next.y + (top - rect.y).min(next.h.max(0.0));
                    }
                }
            }
        }
        if previous.height_css > 0.0 {
            top * self.height_css / previous.height_css
        } else {
            top
        }
    }

    /// Where a fragment lands on this page, in page CSS px: on the element it
    /// names, which the probe found the way a browser does (the first with
    /// that id, else the first `<a>` with that name), or at the top for an
    /// empty fragment or a `top` that names nothing. `None` leaves the page
    /// where it is, as a browser does: the fragment names nothing, or an
    /// element that is not laid out, or the probe did not say.
    pub fn fragment_top_css(&self, fragment: &str) -> Option<f32> {
        if fragment.is_empty() {
            return Some(0.0);
        }
        let targets = self.targets.as_ref()?;
        match targets.iter().find(|t| t.id == fragment) {
            Some(t) => t.top,
            None if fragment.eq_ignore_ascii_case("top") => Some(0.0),
            None => None,
        }
    }
}

/// A page with nothing on it but its height and its targets, for the tests
/// of what reads them.
#[cfg(test)]
impl PageLayout {
    pub(crate) fn bare(height_css: f32, targets: Option<Vec<Target>>) -> Self {
        PageLayout {
            page: None,
            generation: 1,
            rendered: LayoutHash {
                body: 1,
                picks: None,
            },
            geometry: Geometry {
                css_width: 600,
                viewport_css_height: 800,
                scale: 1.0,
            },
            height_css,
            notes_file: None,
            reading_layout: None,
            capability: NotesCapability {
                notes_islands: 0,
                concurs_island: false,
                tagged: 0,
                concur: ConcurSupport::Unknown,
            },
            anchors: vec![],
            links: vec![],
            targets,
            openers: vec![],
            dialogs: vec![],
            diagnostics: vec![],
            videos: Some(vec![]),
            controls: Some(vec![]),
            hovers: Some(vec![]),
        }
    }
}

/// A name a fragment can use, and where the element it picks starts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub id: String,
    /// Page CSS px. `None` when the element is not laid out: inside a
    /// closed dialog, or `display: none`.
    #[serde(default)]
    pub top: Option<f32>,
}

/// A press or a hover handed through to the page, at a point in its CSS px
/// (page coordinates, scroll added back).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageInput {
    Press { x: f32, y: f32 },
    Hover { x: f32, y: f32 },
}

/// What the page did with a [`PageInput`].
#[derive(Debug, Default)]
pub enum InputAnswer {
    /// Nothing on the page changed.
    #[default]
    Nothing,
    /// A press changed the page: it is laid out again under a new
    /// generation, and every band must be photographed again. The page in
    /// the engine now differs from the file, so none of it is for the cache.
    Relaid(Box<PageLayout>),
    /// A hover showed something (a hover card, a hover style): its picture,
    /// to be drawn over the bands until the pointer moves off it.
    Patch(Patch),
}

/// A picture of part of the page, taken while the pointer was over it.
#[derive(Debug)]
pub struct Patch {
    /// Where it goes, in page CSS px.
    pub rect: RectCss,
    pub png: Vec<u8>,
}

/// A rectangle in CSS px: page coordinates, or relative to a dialog's box.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct RectCss {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectCss {
    /// Whether this is a place at all: laid out, with some area.
    pub fn is_place(&self) -> bool {
        self.w > 0.0 && self.h > 0.0 && self.x.is_finite() && self.y.is_finite()
    }
}

/// A 0 × 0 rect is where the browser puts an element it did not lay out —
/// inside a closed dialog, or `display: none`. That is not a place, so it is
/// read as none rather than as a rectangle at the origin.
fn rect_or_none<'de, D: Deserializer<'de>>(d: D) -> Result<Option<RectCss>, D::Error> {
    let raw: Option<RectCss> = Option::deserialize(d)?;
    Ok(raw.filter(RectCss::is_place))
}

/// A choice card on its owning decision anchor, in page or dialog coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChoiceOption {
    #[serde(deserialize_with = "rect_or_none")]
    pub rect: Option<RectCss>,
    pub name: String,
    pub recommended: bool,
    pub controls: Vec<RectCss>,
}

/// One element notes.js made annotatable.
#[derive(Clone, Debug, Serialize, Deserialize)]
// The notes layer reads these; this slice only carries them from the page.
#[allow(dead_code)]
pub struct Anchor {
    pub nid: String,
    pub title: String,
    pub tag: String,
    #[serde(default)]
    pub dialog: Option<String>,
    #[serde(default, deserialize_with = "rect_or_none")]
    pub rect: Option<RectCss>,
    /// The page's own `.note-btn`, hidden with `visibility`, so it keeps its box.
    #[serde(default, deserialize_with = "rect_or_none")]
    pub button: Option<RectCss>,
    /// Only where this brief's notes.js made a concur zone.
    #[serde(default, deserialize_with = "rect_or_none")]
    pub concur_zone: Option<RectCss>,
    #[serde(default)]
    pub choices: Option<Vec<ChoiceOption>>,
    /// Whether the brief's own notes.js marked it as having notes, as the
    /// page shows it. `None` from a probe too old to ask: unknown, not no.
    #[serde(default)]
    pub has_note: Option<bool>,
    /// Whether the brief's own notes.js drew a stamp on it.
    #[serde(default)]
    pub has_concur: Option<bool>,
    /// The line a Markdown block starts on, counted from 1: what the map
    /// names it by. `None` on a page, whose anchors are element ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Link {
    /// The attribute as written.
    pub href: String,
    /// What the browser resolved it to, against the page's own base.
    pub resolved: String,
    #[serde(default, deserialize_with = "rect_or_none")]
    pub rect: Option<RectCss>,
    #[serde(default)]
    pub dialog: Option<String>,
    /// For a link to a fragment of this page: where its target starts, in
    /// page CSS px. `None` when the fragment names nothing.
    #[serde(default)]
    pub fragment_top_css: Option<f32>,
}

/// A `[data-dlg]` button: a press opens the dialog it names.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Opener {
    pub dialog: String,
    #[serde(default, deserialize_with = "rect_or_none")]
    pub rect: Option<RectCss>,
    /// The dialog this button sits in, if it is inside one.
    #[serde(default)]
    pub inside: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
// The notes layer reads these; this slice only carries them from the page.
#[allow(dead_code)]
pub struct NotesCapability {
    /// How many `report-notes` islands the file has. 0 = read-only image.
    pub notes_islands: u32,
    pub concurs_island: bool,
    /// How many elements notes.js tagged.
    pub tagged: u32,
    pub concur: ConcurSupport,
}

/// Never a bare bool: "this brief cannot take a concur" and "nothing ran that
/// could tell" are different answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ConcurSupport {
    Supported,
    NotSupported,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DialogRender {
    pub id: String,
    pub width_dev: u32,
    pub height_dev: u32,
    /// Whether the viewport had to grow before nothing inside scrolled.
    pub grew_viewport: bool,
    /// Rects below are relative to the dialog's own box, in CSS px.
    #[allow(dead_code)] // the notes layer reads these
    pub anchors: Vec<Anchor>,
    pub links: Vec<Link>,
    pub openers: Vec<Opener>,
    /// The dialog's own close buttons (`[data-close]`).
    pub closers: Vec<RectCss>,
    /// Cached as a file beside the JSON, never inside it.
    #[serde(skip)]
    pub png: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EngineError {
    /// The browser would not start, with the tail of what it said.
    Launch(String),
    Timeout(&'static str),
    /// The file changed between the read and the render.
    FileChanged,
    /// The page was re-laid out since this generation.
    Stale,
    /// No live page by that id: it was closed, or the browser was shut down
    /// for being idle. The caller opens a new one.
    Closed,
    Page(String),
    Protocol(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.say(crate::lang::Lang::En))
    }
}

impl EngineError {
    /// The error in `l`'s words, for the square. `Display` is the English
    /// one the log keeps. What a variant carries — Chromium's own words, a
    /// step, a protocol reply — stays as it came; only the frame around it
    /// and a [`EngineError::Timeout`]'s step are the reader's language.
    pub fn say(&self, l: crate::lang::Lang) -> String {
        let t = &l.strings().parts;
        let fill = crate::lang::fill;
        match self {
            EngineError::Launch(why) => fill(t.doc_engine_launch, &[("why", why)]),
            EngineError::Timeout(what) => fill(t.doc_engine_timeout, &[("step", step_in(what, l))]),
            EngineError::FileChanged => t.doc_engine_file_changed.into(),
            EngineError::Stale => t.doc_engine_stale.into(),
            EngineError::Closed => t.doc_engine_closed.into(),
            EngineError::Page(why) => fill(t.doc_engine_page, &[("why", why)]),
            EngineError::Protocol(why) => fill(t.doc_engine_protocol, &[("why", why)]),
        }
    }
}

/// A step the snapshot engine names in English (a bare infinitive, as
/// [`EngineError::Timeout`] carries it) in `l`'s words. A step this table does
/// not know is said as it came.
pub fn step_in(step: &'static str, l: crate::lang::Lang) -> &'static str {
    let t = &l.strings().parts;
    match step {
        "size the page" => t.doc_step_size_page,
        "make a browser context" => t.doc_step_browser_context,
        "open a page" => t.doc_step_open_page,
        "attach to the page" => t.doc_step_attach,
        "enable the page" => t.doc_step_enable_page,
        "enable the network domain" => t.doc_step_enable_network,
        "block the network" => t.doc_step_block_network,
        "ask for reduced motion" => t.doc_step_reduced_motion,
        "hook the page's errors" => t.doc_step_hook_errors,
        "load the file" => t.doc_step_load_file,
        "load the page" => t.doc_step_load_page,
        "wait for fonts" => t.doc_step_wait_fonts,
        "install the probe" => t.doc_step_install_probe,
        "read the page" => t.doc_step_read_page,
        "capture a tile" => t.doc_step_capture_tile,
        "open the dialog" => t.doc_step_open_dialog,
        "measure the dialog" => t.doc_step_measure_dialog,
        "capture the dialog" => t.doc_step_capture_dialog,
        "close the dialog" => t.doc_step_close_dialog,
        other => other,
    }
}

/// Why there is no engine to ask. Each says what happened instead.
#[derive(Debug, Clone, PartialEq)]
pub enum Unavailable {
    /// `documents.toml` says `engine = "off"`.
    Off,
    /// `documents.toml` names an engine this build does not have.
    UnknownEngine(String),
    /// `documents.toml` could not be read.
    Prefs(String),
    NoBrowser {
        /// Every place looked, in order: the configured path, or the four
        /// names on PATH.
        searched: Vec<PathBuf>,
        /// Whether `searched` is the one configured path rather than PATH.
        configured: bool,
    },
}

impl Unavailable {
    /// One sentence for the person who clicked, ending in what happened
    /// instead.
    pub fn sentence(&self) -> String {
        format!("{} Opened with the desktop.", self.reason())
    }

    /// Why, and nothing about what happened instead: what a document pane
    /// says when nobody asked for the file just now, as when a saved pane
    /// comes back after a restart, and no desktop was asked to open it.
    /// English, for the log and a `ctl doc` caller; the square draws
    /// [`Unavailable::reason_in`].
    pub fn reason(&self) -> String {
        self.reason_in(crate::lang::Lang::En)
    }

    /// [`Unavailable::reason`] in `l`'s words, for the square. The setting
    /// names (`engine = "off"`, `documents.toml`) stay as they are written.
    pub fn reason_in(&self, l: crate::lang::Lang) -> String {
        let t = &l.strings().parts;
        let fill = crate::lang::fill;
        match self {
            Unavailable::Off => t.doc_unavailable_off.into(),
            Unavailable::UnknownEngine(name) => {
                fill(t.doc_unavailable_unknown_engine, &[("name", name)])
            }
            Unavailable::Prefs(why) => fill(t.doc_unavailable_prefs, &[("why", why)]),
            Unavailable::NoBrowser {
                searched,
                configured: true,
            } => fill(
                t.doc_unavailable_no_browser_configured,
                &[(
                    "path",
                    &searched
                        .first()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                )],
            ),
            Unavailable::NoBrowser { searched, .. } => fill(
                t.doc_unavailable_no_browser,
                &[(
                    "names",
                    &searched
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                )],
            ),
        }
    }

    /// The reason in a few words, for the chip in the pane that was clicked.
    /// Whole sentences go to the log and to a `ctl doc` caller; a pane can be
    /// narrower than any of them. Only ever drawn, so it is in the reader's
    /// language.
    pub fn short_reason(&self) -> String {
        self.short_reason_in(crate::lang::current())
    }

    /// [`Unavailable::short_reason`] in `l`'s words.
    pub fn short_reason_in(&self, l: crate::lang::Lang) -> String {
        let t = &l.strings().parts;
        match self {
            Unavailable::Off => t.doc_unavailable_short_off.into(),
            Unavailable::UnknownEngine(name) => {
                crate::lang::fill(t.doc_unavailable_short_unknown_engine, &[("name", name)])
            }
            Unavailable::Prefs(_) => t.doc_unavailable_short_prefs.into(),
            Unavailable::NoBrowser {
                configured: true, ..
            } => t.doc_unavailable_short_no_browser_configured.into(),
            Unavailable::NoBrowser { .. } => t.doc_unavailable_short_no_browser.into(),
        }
    }
}

/// The part of a PNG that says how big it is: width and height from IHDR.
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || !png.starts_with(b"\x89PNG\r\n\x1a\n") || &png[12..16] != b"IHDR" {
        return None;
    }
    let be = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    Some((be(&png[16..20]), be(&png[20..24])))
}

/// FNV-1a, 64 bits: stable across runs and builds, which a cache key has to
/// be and `DefaultHasher` does not promise.
pub fn fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A picture depends on the document and on the picks its notes.js paints.
pub fn layout_hash(bytes: &[u8]) -> LayoutHash {
    read_layout(bytes).0
}

pub fn read_layout(bytes: &[u8]) -> (LayoutHash, super::notes::NotesRead) {
    let read = super::notes::read(bytes);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for piece in super::notes::outside_notes(bytes, &read.regions) {
        for &b in piece {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    let picks = read
        .notes
        .as_ref()
        .and_then(|n| n.as_ref().ok())
        .and_then(|n| n.pick_hash());
    (LayoutHash { body: h, picks }, read)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_rect_is_none_not_zero() {
        let a: Anchor = serde_json::from_str(
            r#"{"nid":"sub-x","title":"X","tag":"h4","dialog":"d-evidence",
                "rect":{"x":0,"y":0,"w":0,"h":0},"button":null}"#,
        )
        .unwrap();
        assert_eq!(a.rect, None, "a 0x0 rect is an element nobody laid out");
        assert_eq!(a.button, None);
        assert_eq!(a.concur_zone, None, "an absent key is absent too");
        let b: Anchor = serde_json::from_str(
            r#"{"nid":"fig-1","title":"One","tag":"figure",
                "rect":{"x":10,"y":3000.5,"w":640,"h":0.5}}"#,
        )
        .unwrap();
        assert_eq!(
            b.rect,
            Some(RectCss {
                x: 10.0,
                y: 3000.5,
                w: 640.0,
                h: 0.5
            })
        );
        let l: Link = serde_json::from_str(
            r##"{"href":"#top","resolved":"file:///r.html#top","rect":{"x":5,"y":5,"w":0,"h":14}}"##,
        )
        .unwrap();
        assert_eq!(l.rect, None, "zero width is not a place to click");
        assert_eq!(l.fragment_top_css, None);
    }

    #[test]
    fn a_page_is_cut_into_bands_of_whole_tiles_and_a_short_last_one() {
        assert!(bands(0).is_empty());
        assert_eq!(
            bands(5000),
            vec![
                Band {
                    top_dev: 0,
                    height_dev: 2048
                },
                Band {
                    top_dev: 2048,
                    height_dev: 2048
                },
                Band {
                    top_dev: 4096,
                    height_dev: 904
                },
            ]
        );
        // The tallest brief in the corpus: 25,902 device rows, 13 bands.
        assert_eq!(bands(25_902).len(), 13);
        let g = Geometry {
            css_width: 968,
            viewport_css_height: 1400,
            scale: 1.6,
        };
        assert_eq!(g.height_dev(16_188.7), 25_902);
        // Exact: 3,125 CSS px at 1.6 is 5,000 rows, not the 5,001 an f32
        // scale multiplied out would give.
        assert_eq!(g.height_dev(3125.0), 5000);
        let (top, h) = g.band_css(Band {
            top_dev: 2048,
            height_dev: 2048,
        });
        assert!(
            (top - 1280.0).abs() < 1e-9 && (h - 1280.0).abs() < 1e-9,
            "{top} {h}"
        );
    }

    #[test]
    fn first_capture_covers_exactly_one_screen_and_bands_have_no_gaps() {
        let mut l = PageLayout::bare(10000.0, None);
        l.geometry = Geometry {
            css_width: 968,
            viewport_css_height: 1400,
            scale: 1.6,
        };
        let all = l.bands();
        assert_eq!(
            all[0],
            Band {
                top_dev: 0,
                height_dev: 2240
            }
        );
        assert!(all
            .windows(2)
            .all(|b| b[0].top_dev + b[0].height_dev == b[1].top_dev));
        assert_eq!(all.iter().map(|b| b.height_dev).sum::<u32>(), 16000);
        l.height_css = 200.0;
        assert_eq!(
            l.bands(),
            vec![Band {
                top_dev: 0,
                height_dev: 320
            }]
        );
    }

    #[test]
    fn revisions_keep_a_unique_section_offset_and_ambiguous_names_fall_back() {
        let anchor = |y: f32| {
            serde_json::from_value::<Anchor>(serde_json::json!({
                "nid":"results", "title":"Results", "tag":"section",
                "rect":{"x":0,"y":y,"w":600,"h":500}
            }))
            .unwrap()
        };
        let mut old = PageLayout::bare(2000.0, None);
        old.anchors = vec![anchor(500.)];
        let mut new = PageLayout::bare(3000.0, None);
        new.anchors = vec![anchor(1200.)];
        assert_eq!(new.reading_top(&old, 650.), 1350.);
        new.anchors.push(anchor(1600.));
        assert_eq!(new.reading_top(&old, 650.), 975.);
        new.anchors.clear();
        assert_eq!(new.reading_top(&old, 650.), 975.);
    }

    /// The chip's form of each reason names its cause and fits beside a
    /// line: the longest configured path cannot stretch it, because it
    /// carries no path at all.
    #[test]
    fn every_reason_has_a_form_short_enough_for_a_chip() {
        let long = PathBuf::from(format!("/opt/{}/chromium", "deep/".repeat(40)));
        let cases = [
            (Unavailable::Off, "off"),
            (Unavailable::UnknownEngine("servo".into()), "servo"),
            (Unavailable::Prefs("EACCES".into()), "documents.toml"),
            (
                Unavailable::NoBrowser {
                    searched: vec![PathBuf::from("chromium")],
                    configured: false,
                },
                "Chromium",
            ),
            (
                Unavailable::NoBrowser {
                    searched: vec![long],
                    configured: true,
                },
                "Chromium",
            ),
        ];
        for (why, names) in cases {
            let short = why.short_reason();
            assert!(short.contains(names), "{short} should name {names}");
            assert!(
                short.chars().count() <= 40,
                "{short} is too long for a chip"
            );
        }
    }

    /// The log and a `ctl doc` caller keep English whatever the reader
    /// reads: `Display`, `reason` and `sentence` are the English forms of
    /// what the square says in the reader's language.
    #[test]
    fn the_english_forms_are_what_the_square_says_in_english() {
        let en = crate::lang::Lang::En;
        let errors = [
            EngineError::Launch("no display".into()),
            EngineError::Timeout("load the page"),
            EngineError::FileChanged,
            EngineError::Stale,
            EngineError::Closed,
            EngineError::Page("boom".into()),
            EngineError::Protocol("open a page: eh".into()),
        ];
        for e in errors {
            assert_eq!(e.say(en), e.to_string());
        }
        assert_eq!(
            EngineError::Timeout("load the page").to_string(),
            "Chromium took too long to load the page"
        );
        let why = Unavailable::UnknownEngine("servo".into());
        assert_eq!(why.reason_in(en), why.reason());
        assert_eq!(why.short_reason_in(en), "no HTML engine called \"servo\"");
        // Every step the engine names has its own words, so a timeout never
        // says an English step inside another language's sentence.
        for step in [
            "size the page",
            "make a browser context",
            "open a page",
            "attach to the page",
            "enable the page",
            "enable the network domain",
            "block the network",
            "ask for reduced motion",
            "hook the page's errors",
            "load the file",
            "load the page",
            "wait for fonts",
            "install the probe",
            "read the page",
            "capture a tile",
            "open the dialog",
            "measure the dialog",
            "capture the dialog",
            "close the dialog",
        ] {
            assert_eq!(step_in(step, en), step);
        }
    }

    #[test]
    fn a_png_says_its_own_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&1549u32.to_be_bytes());
        png.extend_from_slice(&2048u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((1549, 2048)));
        assert_eq!(png_size(b"GIF89a"), None);
    }

    #[test]
    fn a_missing_chromium_says_where_it_looked_and_what_happened_instead() {
        let s = Unavailable::NoBrowser {
            searched: [
                "chromium",
                "chromium-browser",
                "google-chrome-stable",
                "google-chrome",
            ]
            .iter()
            .map(PathBuf::from)
            .collect(),
            configured: false,
        }
        .sentence();
        assert_eq!(
            s,
            "No Chromium found (looked for chromium, chromium-browser, google-chrome-stable, google-chrome on PATH). Opened with the desktop."
        );
        let c = Unavailable::NoBrowser {
            searched: vec![PathBuf::from("/opt/chrome/chrome")],
            configured: true,
        }
        .sentence();
        assert!(
            c.contains("/opt/chrome/chrome") && c.ends_with("Opened with the desktop."),
            "{c}"
        );
        // What a pane says when nothing was opened instead — a saved pane
        // back after a restart — claims nothing about the desktop.
        let off = Unavailable::Off;
        assert!(!off.reason().contains("desktop."), "{}", off.reason());
        assert_eq!(
            off.sentence(),
            format!("{} Opened with the desktop.", off.reason())
        );
    }

    fn laid_out(targets: Option<Vec<Target>>) -> PageLayout {
        PageLayout::bare(5000.0, targets)
    }

    /// A fragment from another document lands where a browser would put it,
    /// and one naming nothing leaves the page alone rather than inventing a
    /// place for it.
    #[test]
    fn a_fragment_lands_on_the_element_it_names() {
        let target = |id: &str, top: Option<f32>| Target { id: id.into(), top };
        let page = laid_out(Some(vec![
            target("fig-02", Some(3120.5)),
            // Inside a closed dialog: named, and not a place.
            target("d-evidence", None),
            target("Top", Some(900.0)),
        ]));
        assert_eq!(page.fragment_top_css("fig-02"), Some(3120.5));
        assert_eq!(page.fragment_top_css("d-evidence"), None);
        assert_eq!(page.fragment_top_css("nowhere"), None);
        assert_eq!(page.fragment_top_css("fig-2"), None, "ids match exactly");
        assert_eq!(page.fragment_top_css(""), Some(0.0));
        // `top` is the page's top only when no element answers to it.
        assert_eq!(page.fragment_top_css("Top"), Some(900.0));
        assert_eq!(page.fragment_top_css("TOP"), Some(0.0));

        let unasked = laid_out(None);
        assert_eq!(
            unasked.fragment_top_css("fig-02"),
            None,
            "a probe that did not report targets does not know"
        );
        assert_eq!(unasked.fragment_top_css("top"), None);
        let mut written = serde_json::to_value(laid_out(None)).unwrap();
        written.as_object_mut().unwrap().remove("targets");
        let old: PageLayout = serde_json::from_value(written).unwrap();
        assert_eq!(old.targets, None, "a layout from before targets is unknown");
    }
}
