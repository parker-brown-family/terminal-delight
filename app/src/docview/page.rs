//! The HTML backend's view side: a page drawn as tiles, scrolled by TD, with
//! the brief's own links and dialog buttons routed through the pane.
//!
//! # Tiles
//!
//! The engine renders the page at the view's own width and the window's scale
//! and hands back PNG bands 2,048 device rows tall. Every band's PNG is kept
//! on the CPU side (0.4–5.2 MB for a whole brief); at most five are on the GPU
//! at once — the visible ones and one either side — so scrolling moves
//! textures already uploaded, and a band coming back costs a ~20 ms decode
//! rather than a render. Bands are captured nearest the viewport first, so the
//! first pixels arrive after one capture rather than after the whole page.
//!
//! # Every texture is given back
//!
//! A tile is an `Arc<RenderImage>` that gpui never frees on its own. Each one
//! lives in exactly one slot here, and leaving that slot — scrolled out of
//! residency, replaced by a re-render, the view closed — hands it to
//! [`give_back`], which removes it from every window's atlas. Eviction happens
//! inside a window's own event handling, where gpui has taken that window out
//! of its list, so the drop is deferred to the end of the effect cycle, when
//! every window is back and one call reaches them all. A decode that lands
//! for a slot nobody wants any more was never painted, so it was never in an
//! atlas, and it is simply dropped.
//!
//! # Coordinates
//!
//! Scroll is held in page CSS px. A band is placed at whole device pixels:
//! its top is `(top_dev − scroll_dev) / scale`, and the view's own origin is
//! snapped to the device grid first, so on a flat pane two bands meet without
//! a blurred seam. [`place`] maps a page rect into the view the same way, for
//! the links and dialog buttons a press can land on.
//!
//! # Zoom
//!
//! A zoom is laid out the way a browser zooms: the page is given the view's
//! width over the zoom, in CSS px, and drawn at the window's scale times the
//! zoom. So zooming in re-flows the brief into a narrower column of larger
//! text, and a band's device pixels still land on the screen's one for one —
//! its width in device pixels is the view's, whatever the zoom. Until the
//! re-layout lands, the render already up is drawn scaled by the zoom
//! ([`px_per_css`]), soft for a moment, so a turn of the wheel shows at once.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    div, hsla, img, point, prelude::*, px, size, App, Bounds, Context, ImageSource, Keystroke,
    ObjectFit, Pixels, Point, RenderImage, ScrollDelta, Size, Task, Window,
};

use super::backend::{Backend, Drawn};
use super::cache::{self, CacheKey};
use super::engine::ConcurSupport;
use super::engine::{
    layout_hash, read_layout, Anchor, Band, DialogRender, EngineError, Geometry, InputAnswer, Link,
    Opener, PageEngine, PageId, PageInput, PageLayout, PageRequest, PageVideo, RectCss,
    Unavailable, TILE_DEV,
};
use super::notes::{self, NotesRead};
use super::notes_ui::{self, LayerPress, Mark, MarkHit, NotesLayer, Pasting, Said, Words};
use super::progress::Reading;
use super::reading;
use super::sections;
use super::snapshot::EXTRACT_VERSION;
use super::{resolve_link, DocumentView, FileStamp, FollowLink, LinkTarget};
use crate::docopen::DocScroll;
use crate::theme::Theme;

/// Visible tiles and one either side: 61 MiB at 1,549 wide (spike §3).
pub const MAX_RESIDENT: usize = 5;
/// A resize waits this long to settle before the page is laid out again.
const SETTLE: Duration = Duration::from_millis(250);
/// One wheel line, in logical px.
const LINE: f32 = 54.0;

#[derive(Debug, Default, PartialEq)]
pub struct Residency {
    /// Bands to put on the GPU, nearest the viewport first.
    pub decode: Vec<u32>,
    /// Bands to take off it.
    pub drop: Vec<u32>,
    /// Bands with no PNG yet, nearest the viewport first.
    pub fetch: Vec<u32>,
}

/// How far a band starting at `top` lies from the viewport, and on which
/// side: 0 inside it. Ties go below first, the way a page is read.
fn band_distance(band: Band, view_top: u32, view_h: u32) -> (u32, bool) {
    let top = band.top_dev;
    let bottom = top.saturating_add(band.height_dev);
    let view_bottom = view_top.saturating_add(view_h.max(1));
    if bottom <= view_top {
        (view_top - bottom + 1, true)
    } else if top >= view_bottom {
        (top - view_bottom + 1, false)
    } else {
        (0, false)
    }
}

#[cfg(test)]
fn distance(top: u32, view_top: u32, view_h: u32) -> (u32, bool) {
    band_distance(
        Band {
            top_dev: top,
            height_dev: TILE_DEV,
        },
        view_top,
        view_h,
    )
}

/// Pure. Which bands belong on the GPU for a viewport, and what to fetch.
///
/// `all` is every band's top (in device rows); `resident` the tops on the GPU
/// or on their way there; `have_png` the tops whose PNG is in hand. The
/// visible bands are always wanted; one above and one below join them while
/// the total stays within [`MAX_RESIDENT`].
#[cfg(test)]
pub fn plan_residency(
    all: &[u32],
    resident: &[u32],
    have_png: &[u32],
    view_top_dev: u32,
    view_h_dev: u32,
) -> Residency {
    let bands: Vec<Band> = all
        .iter()
        .map(|&top_dev| Band {
            top_dev,
            height_dev: TILE_DEV,
        })
        .collect();
    plan_bands(&bands, resident, have_png, view_top_dev, view_h_dev)
}

fn plan_bands(
    bands: &[Band],
    resident: &[u32],
    have_png: &[u32],
    view_top_dev: u32,
    view_h_dev: u32,
) -> Residency {
    let all: Vec<u32> = bands.iter().map(|b| b.top_dev).collect();
    let distance = |top, view_top, view_h| {
        band_distance(
            *bands.iter().find(|b| b.top_dev == top).expect("known band"),
            view_top,
            view_h,
        )
    };
    let mut order: Vec<u32> = all.clone();
    order.sort_by_key(|&t| {
        let (d, above) = distance(t, view_top_dev, view_h_dev);
        (d, above, t)
    });
    let visible: Vec<u32> = order
        .iter()
        .copied()
        .filter(|&t| distance(t, view_top_dev, view_h_dev).0 == 0)
        .collect();
    let mut wanted = visible.clone();
    let first = visible.iter().min().copied();
    let last = visible.iter().max().copied();
    let above = first.and_then(|f| all.iter().copied().filter(|&t| t < f).max());
    let below = last.and_then(|l| all.iter().copied().filter(|&t| t > l).min());
    let neighbours = above.into_iter().chain(below);
    let mut neighbours: Vec<u32> = neighbours.collect();
    neighbours.sort_by_key(|&t| distance(t, view_top_dev, view_h_dev));
    for t in neighbours {
        if wanted.len() >= MAX_RESIDENT.max(visible.len()) {
            break;
        }
        wanted.push(t);
    }
    let decode = order
        .iter()
        .copied()
        .filter(|t| wanted.contains(t) && !resident.contains(t) && have_png.contains(t))
        .collect();
    let drop = resident
        .iter()
        .copied()
        .filter(|t| !wanted.contains(t))
        .collect();
    let fetch = order
        .iter()
        .copied()
        .filter(|t| !have_png.contains(t))
        .collect();
    Residency {
        decode,
        drop,
        fetch,
    }
}

/// Page CSS coordinates to the view's own flat coordinates.
#[derive(Clone, Copy, Debug)]
pub struct PageToView {
    /// Where the page's top-left would be at scroll 0, in view coordinates.
    pub origin: Point<Pixels>,
    /// Logical px per CSS px: the zoom, once the page is laid out at the
    /// view's width over the zoom; while a resize settles, the stretch.
    pub px_per_css: f32,
    /// How far the page is scrolled, in logical px.
    pub scroll: Pixels,
    /// The part of the view the page shows through.
    pub clip: Bounds<Pixels>,
}

/// Pure. Where a page rect lands in the view, or `None` when it is scrolled
/// or clipped out of sight.
pub fn place(rect: RectCss, map: &PageToView) -> Option<Bounds<Pixels>> {
    let b = Bounds {
        origin: point(
            map.origin.x + px(rect.x * map.px_per_css),
            map.origin.y + px(rect.y * map.px_per_css) - map.scroll,
        ),
        size: size(px(rect.w * map.px_per_css), px(rect.h * map.px_per_css)),
    };
    let c = map.clip;
    let inside = b.origin.x < c.origin.x + c.size.width
        && b.origin.x + b.size.width > c.origin.x
        && b.origin.y < c.origin.y + c.size.height
        && b.origin.y + b.size.height > c.origin.y;
    inside.then_some(b)
}

/// Pure. A view-local point in the page's CSS px, through the mapping the
/// page was drawn with: the inverse of [`place`]. `None` outside the part of
/// the view the page shows through.
pub fn page_point(map: &PageToView, at: Point<Pixels>) -> Option<(f32, f32)> {
    if !map.clip.contains(&at) || map.px_per_css <= 0.0 {
        return None;
    }
    let x = f32::from(at.x - map.origin.x) / map.px_per_css;
    let y = (f32::from(at.y - map.origin.y) + f32::from(map.scroll)) / map.px_per_css;
    Some((x, y))
}

/// Pure. Which of `rects` holds a point in page CSS px: the smallest, when
/// they nest, since that is the one the pointer is most precisely on.
pub fn rect_at(rects: &[RectCss], (x, y): (f32, f32)) -> Option<usize> {
    rects
        .iter()
        .enumerate()
        .filter(|(_, r)| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
        .min_by(|(_, a), (_, b)| (a.w * a.h).total_cmp(&(b.w * b.h)))
        .map(|(i, _)| i)
}

/// What a press on a page, or on one of its dialogs, landed on.
#[derive(Clone, Debug, PartialEq)]
pub enum PageHit {
    /// A dialog's own close button.
    Closer,
    /// A `[data-dlg]` button, and the dialog it names.
    Opener(String),
    Link(Link),
    Choice {
        nid: String,
        title: String,
        option: super::engine::ChoiceOption,
    },
}

/// Pure. The thing under a view-local point, through the same mapping the
/// page was drawn with: a close button first, then a dialog button, then a
/// link, then its enclosing choice card. Something with no rect (inside a closed dialog) is never under it.
pub fn hit_at(
    anchors: &[Anchor],
    openers: &[Opener],
    links: &[Link],
    closers: &[RectCss],
    map: &PageToView,
    at: Point<Pixels>,
) -> Option<PageHit> {
    let under = |rect: Option<RectCss>| {
        rect.and_then(|rc| place(rc, map))
            .is_some_and(|b| b.contains(&at))
    };
    if closers.iter().any(|c| under(Some(*c))) {
        return Some(PageHit::Closer);
    }
    if let Some(o) = openers.iter().find(|o| under(o.rect)) {
        return Some(PageHit::Opener(o.dialog.clone()));
    }
    links
        .iter()
        .find(|l| under(l.rect))
        .cloned()
        .map(PageHit::Link)
        .or_else(|| {
            anchors.iter().find_map(|anchor| {
                let option = anchor.choices.as_ref()?.iter().find(|o| {
                    !o.name.is_empty()
                        && under(o.rect)
                        && !o.controls.iter().any(|c| under(Some(*c)))
                })?;
                Some(PageHit::Choice {
                    nid: anchor.nid.clone(),
                    title: anchor.title.clone(),
                    option: option.clone(),
                })
            })
        })
}

/// Pure. The file a `<video>` under a view-local point plays, through the
/// same mapping the page was drawn with. Asked before the page's buttons and
/// links: the photograph's ▶ is where a person presses to play, and it is
/// part of the video. A video that names no file is not under anything, so a
/// press there falls through to what is behind it.
pub fn video_at(videos: &[PageVideo], map: &PageToView, at: Point<Pixels>) -> Option<String> {
    videos
        .iter()
        .filter(|v| {
            v.rect
                .and_then(|rc| place(rc, map))
                .is_some_and(|b| b.contains(&at))
        })
        .find_map(|v| v.src.clone())
}

/// Pure. Why a video under a view-local point that names no file cannot be
/// opened, in words for the bar: a press there would otherwise do nothing
/// at all, which reads as a press that never landed, in the reader's
/// language. `None` when no such video is under the point.
pub fn unplayable_at(
    videos: &[PageVideo],
    map: &PageToView,
    at: Point<Pixels>,
    l: crate::lang::Lang,
) -> Option<String> {
    let v = videos.iter().find(|v| {
        v.src.is_none()
            && v.rect
                .and_then(|rc| place(rc, map))
                .is_some_and(|b| b.contains(&at))
    })?;
    // Whole sentences, one per kind: "this sound" and "this video's film"
    // do not decline alike in every language.
    let t = &l.strings().parts;
    Some(match (&v.unkept, v.sound) {
        (Some(why), true) => crate::lang::fill(t.doc_page_sound_unkept, &[("why", why)]),
        (Some(why), false) => crate::lang::fill(t.doc_page_video_unkept, &[("why", why)]),
        (None, true) => t.doc_page_sound_scripted.into(),
        (None, false) => t.doc_page_video_scripted.into(),
    })
}

/// Pure. How far to move the view's content so its origin sits on a whole
/// device pixel.
pub fn snap_offset(origin: f32, scale: f32) -> f32 {
    let (o, s) = (f64::from(origin), f64::from(scale.max(0.01)));
    ((o * s).round() / s - o) as f32
}

/// Pure. Logical px per CSS px, for a render laid out `laid_css_width` wide at
/// `laid_zoom`, drawn in a view `view_w` wide that is now at `zoom`.
///
/// A render laid out for this view's width at this zoom is drawn at exactly
/// the zoom, so its device pixels are the screen's. Any other is one still up
/// while its replacement is drawn — asked for before a resize, or before a
/// zoom — and is stretched to the width it now has to fill, then scaled by
/// however far the zoom has moved since.
pub fn px_per_css(view_w: f32, zoom: f32, laid_css_width: u32, laid_zoom: f32) -> f32 {
    let wanted = (view_w / zoom.max(0.01)).round().max(1.0) as u32;
    if laid_css_width == wanted && (laid_zoom - zoom).abs() < 1e-3 {
        return zoom;
    }
    view_w / laid_css_width.max(1) as f32 * zoom / laid_zoom.max(0.01)
}

/// Pure. A band's top in the view, in logical px, before the snap: its device
/// row less the scroll, over the layout's scale, times the stretch.
pub fn tile_top(top_dev: u32, scroll_dev: u32, layout_scale: f32, stretch: f32) -> f32 {
    ((f64::from(top_dev) - f64::from(scroll_dev)) / f64::from(layout_scale.max(0.01))
        * f64::from(stretch)) as f32
}

/// Hand textures back to every window's atlas once the current effect cycle
/// ends. Deferred because a window busy handling its own event is out of
/// gpui's list while it does, and a drop made then would miss it.
/// Where a choice's cards are in a render, in order.
fn choice_cards(r: &Rendered, nid: &str) -> Option<Vec<Option<RectCss>>> {
    let a = r.layout.anchors.iter().find(|a| a.nid == nid)?;
    Some(a.choices.as_ref()?.iter().map(|o| o.rect).collect())
}

pub fn give_back(images: Vec<Arc<RenderImage>>, cx: &mut App) {
    if images.is_empty() {
        return;
    }
    cx.defer(move |cx| {
        for image in images {
            cx.drop_image(image, None);
        }
    });
}

/// Up while someone still wants what a task is fetching; lowered when the
/// task holding it is dropped, so work finishing on the background pool can
/// tell it arrived for nobody. A PDF's tiles hold one each, and poppler is
/// stopped mid-page when it drops.
pub(super) struct Wanted(Arc<AtomicBool>);

impl Wanted {
    pub(super) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }

    pub(super) fn flag(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }
}

impl Drop for Wanted {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Open a page, and close it again at once if nobody wants it by the time
/// the browser has it open. The call blocks for a load, and a square can be
/// closed in the middle of one; without this, that page would live on in
/// Chromium until the idle shutdown.
fn open_if_wanted(
    engine: &dyn PageEngine,
    req: &PageRequest,
    still: &AtomicBool,
) -> Result<PageLayout, EngineError> {
    let out = engine.open(req);
    if !still.load(Ordering::SeqCst) {
        if let Ok(PageLayout {
            page: Some(page), ..
        }) = &out
        {
            engine.close(*page);
        }
        return Err(EngineError::Closed);
    }
    out
}

/// A page the engine opened for a view, which closes it if it is dropped
/// before the view adopts it. The task that would adopt it can be dropped at
/// any await (the view closed, or a newer render replaced it), and a page
/// nobody adopted lived on in Chromium until the browser idled out.
struct Unadopted {
    engine: Arc<dyn PageEngine>,
    page: Option<PageId>,
}

impl Unadopted {
    fn new(engine: &Arc<dyn PageEngine>, layout: &PageLayout) -> Self {
        Self {
            engine: engine.clone(),
            page: layout.page,
        }
    }

    /// The view holds the page now: closing it is the view's.
    fn adopted(mut self) {
        self.page = None;
    }
}

impl Drop for Unadopted {
    fn drop(&mut self) {
        if let Some(page) = self.page.take() {
            // Off whatever thread dropped it: closing talks to the browser.
            let engine = self.engine.clone();
            let spawned = std::thread::Builder::new()
                .name("td-page-close".into())
                .spawn(move || engine.close(page));
            if spawned.is_err() {
                // No thread to spare: closed here, which only blocks.
                self.engine.close(page);
            }
        }
    }
}

/// Every `Arc<RenderImage>` of one render lives in exactly one slot here.
#[derive(Default)]
struct TileSet {
    generation: u64,
    bands: Vec<Band>,
    png: BTreeMap<u32, Arc<[u8]>>,
    gpu: BTreeMap<u32, Arc<RenderImage>>,
    decoding: BTreeSet<u32>,
    /// Bands being captured now, so the fetch loop never asks twice.
    fetching: BTreeSet<u32>,
}

impl TileSet {
    fn new(layout: &PageLayout) -> Self {
        Self {
            generation: layout.generation,
            bands: layout.bands(),
            ..Default::default()
        }
    }

    fn take_gpu(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.gpu).into_values().collect()
    }
}

struct Rendered {
    stale_scroll: Option<f32>,
    layout: PageLayout,
    tiles: TileSet,
    /// The zoom this render was laid out at, which may no longer be the
    /// view's: see [`px_per_css`].
    zoom: f32,
}

enum Status {
    /// No size yet: nothing can be laid out until the view has been measured.
    Waiting,
    Drawing,
    Ready,
    Failed(String),
}

struct OpenDialog {
    id: String,
    render: Option<DialogRender>,
    image: Option<Arc<RenderImage>>,
    /// Logical px, for a dialog taller than the view.
    scroll: f32,
    failed: Option<String>,
    _work: Task<()>,
}

/// How long the redraw after a pick waits for the pick's own picture.
const PICK_FIRST: std::time::Duration = std::time::Duration::from_millis(400);

/// A choice and one of its outcomes: an option's name, or `None` for no pick.
type PickKey = (String, Option<String>);

/// A choice photographed with one outcome, ahead of any press, so a pick
/// draws from memory in the next frame. Parker, 2026-12-11, on choice cards:
/// *"exxactly - we just cache the cards"*.
struct PickShot {
    /// Where the choice's cards were when it was photographed. A layout that
    /// moved them makes the picture wrong, and it is taken again.
    cards: Vec<Option<RectCss>>,
    /// The picture and the page area it covers; `None` when the page had no
    /// such choice, so it is not asked again for this layout.
    shot: Option<(RectCss, Arc<RenderImage>)>,
}

/// At most this many choice pictures are kept; the farthest from the view go.
const PICKS_KEPT: usize = 24;

/// A picture of what a hover opened on the page, drawn over the bands.
struct HoverPatch {
    rect: RectCss,
    image: Arc<RenderImage>,
    generation: u64,
}

/// What a press or a hover handed to the page came back as, decoded off the
/// foreground.
enum Handed {
    Nothing,
    Relaid(Box<PageLayout>),
    Patch(RectCss, Option<Arc<RenderImage>>),
}

/// The page that answered a press or a hover, and its answer.
type HandedBack = Result<
    (
        (PageId, u64),
        Result<Handed, EngineError>,
        Option<Unadopted>,
    ),
    EngineError,
>;

/// What a press asked the view to do next.
pub enum Pressed {
    Nothing,
    Took,
    /// A link out of this page, for the pane to route.
    Follow(FollowLink),
    /// The bar's ↪, for the pane to route to the agent beside it.
    Send(super::SendNotes),
}

/// What the last paint measured, flat and in the view's own terms.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Measured {
    /// The view's flat top-left in window pixels, once a paint has placed it.
    /// `None` before that: an origin nobody has measured is not the window's
    /// corner, and only the tile snapping reads it.
    pub origin: Option<Point<Pixels>>,
    pub size: Size<Pixels>,
    pub scale: f32,
}

pub struct PageDoc {
    timing: OpenTiming,
    path: PathBuf,
    engine: Result<Arc<dyn PageEngine>, Unavailable>,
    status: Status,
    view: Option<Measured>,
    /// The reader's zoom: 1 lays the page out at the view's own width. See
    /// "Zoom" in the module notes.
    zoom: f32,
    /// What the current render was asked for, or is being, and the zoom
    /// that geometry was worked out at.
    asked: Option<(Geometry, f32)>,
    current: Option<Rendered>,
    /// The render being replaced: drawn until the new one covers the view.
    old: Option<Rendered>,
    key: Option<CacheKey>,
    /// A live page for dialogs: its id and generation.
    live: Option<(PageId, u64)>,
    /// Page CSS px from the top.
    scroll_css: f32,
    dialog: Option<OpenDialog>,
    work: Option<Task<()>>,
    settle: Option<Task<()>>,
    drew: bool,
    /// The file has gone to the desktop; this view only says why now.
    handed_over: bool,
    /// A saved place to restore once the page is laid out: a fraction of
    /// its height.
    pending_top: Option<f32>,
    /// A fragment a link from another document named, to land on once the
    /// page is laid out.
    pending_fragment: Option<String>,
    /// The bands the last frame drew, for `TD_DOCDEBUG`.
    last_frame: Vec<u32>,
    /// The brief's notes, read from the bytes the current render was made
    /// from. `None` until a render is adopted.
    notes: Option<NotesLayer>,
    /// Where the pointer is over the view, flat and view-local; `None` when
    /// it is elsewhere. Note buttons show under it, as a browser shows them.
    pointer: Option<Point<Pixels>>,
    /// Who the bar's ↪ would send to — "agent", or a pane's name when the
    /// tab holds more than one — as the pane last said. `None`: nobody, and
    /// no button.
    beside: Option<String>,
    /// A save into the file, running: the write, then the read-back.
    saving: Option<Task<()>>,
    /// The file read again after it changed on disk.
    rereading: Option<Task<()>>,
    /// How many times this view has written the notes. What was read from the
    /// file before the last of them does not have it.
    saves: u64,
    /// [`Self::saves`] when the drawing now being made was begun.
    drawing_since: u64,
    hidden: bool,
    epoch: u64,
    exposure_clock: Option<reading::Clock>,
    exposure_start: Instant,
    exposure_saved: Duration,
    exposure_record: Option<reading::Record>,
    exposure_error: Option<String>,
    exposure_saving: bool,
    exposure_sent: Option<reading::Session>,
    exposure_on: bool,
    /// What a press goes to a passage from, as last drawn: each section's
    /// pip on the rail, then the list's rows while it is open.
    reading_zones: Vec<(Bounds<Pixels>, String)>,
    /// How many of those are pips.
    reading_pips: usize,
    /// Whether the pointer holds the sections list open; see
    /// [`sections::opens`].
    reading_open: bool,
    /// The list as last drawn. `None` while it is shut.
    reading_list: Option<sections::List>,
    /// Which zone the pointer is on, to repaint when that changes.
    reading_hot: Option<usize>,
    reading_offset: Option<usize>,
    reading_active_anchor: Option<String>,
    reading_cover: Option<Bounds<Pixels>>,
    /// The page kept open in the engine for presses and hovers handed through
    /// to it (docs/plans/html-press-through): its id and generation.
    touch: Option<(PageId, u64)>,
    /// The bands show the page as a press left it, not as the file is: they
    /// are never cached, and the page is drawn from the file again if the
    /// engine loses it.
    touched: bool,
    /// A press or hover with the engine now; one more waits behind it, the
    /// latest kept, a press before a hover.
    handing: bool,
    queued: Option<PageInput>,
    /// Which of the layout's hover marks the pointer is on.
    hover_on: Option<usize>,
    /// What each hover mark opened, photographed once per layout: `None`
    /// when the mark opened nothing. Filled ahead of the pointer once it is
    /// over the page ([`Self::prefetch_next`]), so resting on a mark draws its
    /// card at once rather than after the page's own rest and a photograph.
    cards: HashMap<usize, Option<HoverPatch>>,
    /// The mark the hover with the engine now, and the one queued, are for.
    handing_mark: Option<usize>,
    queued_mark: Option<usize>,
    /// The pointer has been over this document, so photographing its cards
    /// ahead is worth a page in the browser.
    prefetch_ok: bool,
    /// A page is being opened ahead of the first press or hover.
    warming: bool,
    /// A pick on a choice card, photographed on the kept page and drawn over
    /// the bands of the render it was made on, until the brief drawn again
    /// from the saved file covers it. Bumped `pick_seq` drops a late one.
    picks_ahead: HashMap<PickKey, PickShot>,
    /// The picks drawn over the brief, by choice: the outcome shown, and the
    /// render count when it was picked. Each stays on top until a render
    /// started after it has drawn the bands beneath it.
    picks_on: HashMap<String, (Option<String>, u64)>,
    /// A choice is being photographed ahead.
    shooting: bool,
    /// Renders started, and which of them is on screen.
    starts: u64,
    shown_start: u64,
    pick_seq: u64,
    /// A pick's picture is being taken: the redraw from the saved file waits
    /// for it (at most [`PICK_FIRST`]), so the two don't share the browser.
    hold_redraw: bool,
    redraw_waiting: bool,
    /// When the press or hover a person made began, for [`Self::timings`].
    clock: Option<(std::time::Instant, &'static str)>,
    /// The last few press and hover times, newest last: `ctl doc page` reads
    /// them, so the latency is measured in a real window.
    timings: Vec<String>,
    /// Re-photographing the bands of a page a press changed.
    pressing: Option<Task<()>>,
}

/// One frame's sections chrome, as [`PageDoc::lay_reading`] placed it.
struct ReadingFrame {
    /// The passage being read: an index into the layout's targets.
    active: usize,
    pips: Vec<(Bounds<Pixels>, sections::Pip)>,
    /// The open list, and each of its rows with the target it shows.
    list: Option<sections::List>,
    rows: Vec<(Bounds<Pixels>, usize)>,
}

/// Elapsed milliseconds from the view's open request. Missing stages remain
/// null. Paint is native command submission, not a monitor presentation claim.
#[derive(serde::Serialize)]
struct OpenTiming {
    #[serde(skip)]
    started: Instant,
    geometry: Option<f64>,
    cache_lookup: Option<f64>,
    cache_hit: Option<bool>,
    layout: Option<f64>,
    first_tile: Option<f64>,
    first_decode: Option<f64>,
    first_paint: Option<f64>,
    viewport_paint: Option<f64>,
}

impl OpenTiming {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            geometry: None,
            cache_lookup: None,
            cache_hit: None,
            layout: None,
            first_tile: None,
            first_decode: None,
            first_paint: None,
            viewport_paint: None,
        }
    }
    fn elapsed(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }
}

fn debug() -> bool {
    std::env::var_os("TD_DOCDEBUG").is_some()
}

/// The view's page, from a task that only holds a weak handle.
fn page_of(view: &mut DocumentView) -> Option<&mut PageDoc> {
    view.backend.downcast_mut::<PageDoc>()
}

impl PageDoc {
    /// Where this frame's sections chrome goes, and what a press on it means:
    /// a pip beside the progress rail where each section starts, and the
    /// list's rows while the pointer holds it open. Worked out apart from the
    /// painting, with no theme, so a test can ask what a pointer would find.
    /// `None` for a page with no passages to list. See [`sections`].
    fn lay_reading(&mut self) -> Option<ReadingFrame> {
        self.reading_zones.clear();
        self.reading_pips = 0;
        self.reading_cover = None;
        self.reading_list = None;
        let (Some(r), Some(m), Some(_)) = (&self.current, self.view, &self.exposure_clock) else {
            return None;
        };
        let layout = r
            .layout
            .reading_layout
            .as_ref()
            .filter(|l| !l.targets.is_empty())?;
        let width: f32 = m.size.width.into();
        let height: f32 = m.size.height.into();
        let active = layout
            .targets
            .iter()
            .enumerate()
            .rfind(|(_, t)| {
                matches!(t.kind.as_str(), "opening" | "section")
                    && t.rect.is_some_and(|rc| rc.y <= self.scroll_css + 120.0)
            })
            .map(|(i, _)| i)
            .unwrap_or(0);
        if self.reading_active_anchor.as_deref() != Some(&layout.targets[active].anchor) {
            self.reading_offset = None;
            self.reading_active_anchor = Some(layout.targets[active].anchor.clone());
        }
        // The pips sit beside the rail, so only where a rail is drawn: a page
        // that fits its view has nowhere to go.
        let view_css = height / self.stretch(r);
        let scrolls = Reading::of(self.scroll_css, view_css, r.layout.height_css)
            .is_some_and(|reading| !reading.fits());
        // The notes bar and its cue, where the last frame painted them: they
        // sit over the end of the rail, and a pip under them is lost.
        let chrome_top = self
            .notes
            .as_ref()
            .zip(m.origin)
            .and_then(|(layer, origin)| Some((layer.obscuring_bounds()?, origin)))
            .and_then(|(bounds, origin)| {
                bounds
                    .iter()
                    .map(|b| f32::from(b.origin.y - origin.y) - 3.0)
                    .reduce(f32::min)
            });
        let pips: Vec<(Bounds<Pixels>, sections::Pip)> = match scrolls {
            true => sections::pips(&layout.targets, r.layout.height_css, height, chrome_top),
            false => Vec::new(),
        }
        .into_iter()
        .map(|pip| {
            let bounds = Bounds {
                origin: point(
                    px(width - super::progress::INSET - sections::PIP_W),
                    px(pip.top),
                ),
                size: size(px(sections::PIP_W), px(sections::PIP_H)),
            };
            (bounds, pip)
        })
        .collect();
        self.reading_zones
            .extend(pips.iter().map(|(b, pip)| (*b, pip.anchor.clone())));
        self.reading_pips = pips.len();
        let list = self
            .reading_open
            .then(|| {
                sections::list(
                    width,
                    height,
                    layout.targets.len(),
                    active,
                    self.reading_offset,
                )
            })
            .flatten();
        let mut rows = Vec::new();
        if let Some(l) = list {
            for offset in 0..l.rows {
                let y = sections::LIST_HEAD + offset as f32 * sections::LIST_ROW;
                let bounds = Bounds {
                    origin: point(px(l.x + 8.0), px(l.y + y)),
                    size: size(px(l.w - 16.0), px(sections::LIST_ROW - 2.0)),
                };
                let target = l.start + offset;
                self.reading_zones
                    .push((bounds, layout.targets[target].anchor.clone()));
                rows.push((bounds, target));
            }
            self.reading_list = Some(l);
            self.reading_cover = Some(Self::list_bounds(l));
        }
        Some(ReadingFrame {
            active,
            pips,
            list,
            rows,
        })
    }

    /// The brief's sections over the page, as [`Self::lay_reading`] placed
    /// them: the pips, and the list of every passage with its visible time
    /// while it is open. Nothing else sits on the page.
    fn draw_reading(&mut self, th: &Theme, sk: &crate::skin::Skin) -> Vec<gpui::AnyElement> {
        let Some(frame) = self.lay_reading() else {
            return vec![];
        };
        let (Some(r), Some(clock)) = (&self.current, &self.exposure_clock) else {
            return vec![];
        };
        let Some(layout) = &r.layout.reading_layout else {
            return vec![];
        };
        let totals = self
            .exposure_record
            .as_ref()
            .map(|record| record.totals(&layout.revision, Some(&clock.session)));
        let (label, saved, waiting, paused) = match crate::lang::current() {
            crate::lang::Lang::En => ("Visible time", "Active", "Waiting to save", "Paused"),
            crate::lang::Lang::Es => (
                "Tiempo visible",
                "Activo",
                "Pendiente de guardar",
                "En pausa",
            ),
            crate::lang::Lang::De => (
                "Sichtbare Zeit",
                "Aktiv",
                "Speichern ausstehend",
                "Pausiert",
            ),
            crate::lang::Lang::Fr => ("Temps visible", "Actif", "En attente", "En pause"),
            crate::lang::Lang::Ru => ("Время на экране", "Активно", "Ожидает сохранения", "Пауза"),
            crate::lang::Lang::Zh => ("可见时长", "活动中", "等待保存", "已暂停"),
            crate::lang::Lang::Ja => ("表示時間", "計測中", "保存待ち", "一時停止"),
            crate::lang::Lang::Ko => ("표시 시간", "기록 중", "저장 대기", "일시 중지"),
            crate::lang::Lang::Hi => ("दिखाई देने का समय", "सक्रिय", "सहेजने की प्रतीक्षा", "रुका हुआ"),
        };
        let status = if self.exposure_error.is_some() || self.exposure_saving {
            waiting
        } else if !self.exposure_on {
            paused
        } else {
            saved
        };
        let family = gpui::SharedString::from(sk.font_family.clone());
        let pointer = self.pointer;
        let reading_at = &layout.targets[frame.active].anchor;
        let mut out: Vec<gpui::AnyElement> = Vec::new();

        let ink = th.complement;
        for (bounds, pip) in &frame.pips {
            let here = &pip.anchor == reading_at;
            let hot = pointer.is_some_and(|at| bounds.contains(&at));
            let (fill, text) = match (here, hot) {
                (true, _) => (ink, th.bg),
                (false, true) => (ink.alpha(0.34), th.text),
                (false, false) => (ink.alpha(0.12), ink),
            };
            out.push(
                div()
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .rounded(sk.rad_raw(4.))
                    .bg(th.bg.alpha(0.94))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(sk.rad_raw(4.))
                            .bg(fill)
                            .border_1()
                            .border_color(ink.alpha(if hot || here { 1.0 } else { 0.7 }))
                            // The label keeps clear of the rail, which is
                            // drawn over the pip's right end.
                            .pr(px(super::progress::GUTTER - super::progress::INSET))
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(family.clone())
                            .text_size(sk.text_px(11.))
                            .text_color(text)
                            .child(format!("§{}", pip.label)),
                    )
                    .into_any_element(),
            );
        }

        if let Some(l) = frame.list {
            let mut children: Vec<gpui::AnyElement> = vec![div()
                .absolute()
                .left(px(10.0))
                .top(px(7.0))
                .text_size(sk.text_px(11.))
                .text_color(th.text.alpha(0.8))
                .child(format!("{label} · {status}"))
                .into_any_element()];
            for (bounds, index) in &frame.rows {
                let target = &layout.targets[*index];
                let time = totals
                    .as_ref()
                    .and_then(|totals| totals.get(&target.anchor))
                    .map(|ms| format!("{}:{:02}", ms / 60000, ms / 1000 % 60))
                    .unwrap_or_else(|| "—".into());
                let prefix = if target.parent.is_some() { "  " } else { "" };
                let here = &target.anchor == reading_at;
                let hot = pointer.is_some_and(|at| bounds.contains(&at));
                children.push(
                    div()
                        .absolute()
                        .left(bounds.origin.x - px(l.x))
                        .top(bounds.origin.y - px(l.y))
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .overflow_hidden()
                        .rounded(sk.rad_raw(4.))
                        .text_size(sk.text_px(12.))
                        .text_color(th.text)
                        .bg(match (here, hot) {
                            (true, _) => th.accent.alpha(0.2),
                            (false, true) => th.text.alpha(0.12),
                            (false, false) => th.text.alpha(0.04),
                        })
                        .child(
                            // Two lines and no sliver of a third.
                            div()
                                .absolute()
                                .left(px(6.0))
                                .top(px(2.0))
                                .w(px((l.w - 86.0).max(1.0)))
                                .h(px(30.0))
                                .line_height(px(15.0))
                                .overflow_hidden()
                                .child(format!("{prefix}{}", target.title)),
                        )
                        .child(div().absolute().right(px(6.0)).top(px(8.0)).child(time))
                        .into_any_element(),
                );
            }
            let bounds = Self::list_bounds(l);
            out.push(
                div()
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .rounded(sk.rad_raw(6.))
                    .bg(th.bg.alpha(0.95))
                    .border_1()
                    .border_color(th.accent.alpha(0.4))
                    .font_family(family)
                    .children(children)
                    .into_any_element(),
            );
        }

        let mut summary = super::reading::summary(layout, totals.as_ref());
        let pending = self
            .exposure_record
            .as_ref()
            .and_then(|r| {
                r.sessions
                    .iter()
                    .find(|s| s.session == clock.session.session)
            })
            .is_none_or(|s| s != &clock.session);
        if pending {
            summary.push_str("Live time includes a checkpoint not yet saved into the file.\n");
        }
        if let Some(error) = &self.exposure_error {
            summary.push_str(&format!("Save is pending: {error}\n"));
        }
        if let Some(notes) = &mut self.notes {
            let measured = clock.started
                || self
                    .exposure_record
                    .as_ref()
                    .is_some_and(|r| r.sessions.iter().any(|s| s.revision == layout.revision));
            notes.set_reading_summary(if measured { summary } else { String::new() });
        }
        out
    }

    /// Where an open sections list is, as a press and the visible-time clock
    /// see it.
    fn list_bounds(l: sections::List) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(l.x), px(l.y)),
            size: size(px(l.w), px(l.h)),
        }
    }

    /// Whether the pointer holds the sections list open, and which pip or row
    /// it is on, from where they were last drawn.
    fn reading_pointer(&self, at: Option<Point<Pixels>>) -> (bool, Option<usize>) {
        let listed = self.dialog.is_none()
            && self.exposure_clock.is_some()
            && self
                .current
                .as_ref()
                .and_then(|r| r.layout.reading_layout.as_ref())
                .is_some_and(|l| !l.targets.is_empty());
        let open = listed
            && self.view.is_some_and(|m| {
                sections::opens(
                    at.map(|p| (p.x.into(), p.y.into())),
                    m.size.width.into(),
                    self.reading_list.filter(|_| self.reading_open),
                )
            });
        let hot = at
            .filter(|_| listed)
            .and_then(|p| self.reading_zones.iter().position(|(b, _)| b.contains(&p)));
        (open, hot)
    }

    fn exposure_tick(&mut self, active: bool, cx: &mut Context<DocumentView>) {
        if std::env::var("TD_READING_RECORDING").as_deref() == Ok("0") {
            return;
        }
        let Some(r) = &self.current else { return };
        let Some(layout) = &r.layout.reading_layout else {
            return;
        };
        if layout.targets.is_empty() {
            return;
        }
        let map = self.map_for(r);
        let rect = |b: Bounds<Pixels>| RectCss {
            x: b.origin.x.into(),
            y: b.origin.y.into(),
            w: b.size.width.into(),
            h: b.size.height.into(),
        };
        let mut covers = match &self.notes {
            Some(layer) => self.view.and_then(|m| m.origin).and_then(|origin| {
                layer.obscuring_bounds().map(|bounds| {
                    bounds
                        .into_iter()
                        .map(|mut b| {
                            b.origin -= origin;
                            rect(b)
                        })
                        .collect::<Vec<_>>()
                })
            }),
            None => Some(vec![]),
        };
        if let (Some(covers), Some(rail)) = (&mut covers, self.reading_cover) {
            covers.push(rect(rail));
        }
        let eligible: Vec<String> = layout
            .targets
            .iter()
            .filter(|t| t.rect.is_some())
            .map(|t| t.anchor.clone())
            .collect();
        let visible: Vec<String> = layout
            .targets
            .iter()
            .filter(|t| {
                map.as_ref().zip(t.rect).is_some_and(|(m, rc)| {
                    covers
                        .as_ref()
                        .zip(place(rc, m))
                        .is_some_and(|(covers, b)| reading::exposed(rect(b), rect(m.clip), covers))
                })
            })
            .map(|t| t.anchor.clone())
            .collect();
        let now = self.exposure_start.elapsed();
        let on = active
            && !self.hidden
            && self.dialog.is_none()
            && self.notes.as_ref().is_none_or(|n| n.note_box().is_none());
        let state = if !on {
            reading::Activity::Inactive
        } else if map.is_none() || covers.is_none() || !self.covers_view() {
            reading::Activity::Unknown
        } else {
            reading::Activity::Active
        };
        let Some(clock) = &mut self.exposure_clock else {
            return;
        };
        let before: Vec<_> = clock
            .session
            .targets
            .iter()
            .map(|t| t.visible_ms.map(|ms| ms / 1000))
            .collect();
        if let Err(e) = clock.sample(now, state, &visible, &eligible) {
            self.exposure_error = Some(e);
            return;
        }
        let measuring = state == reading::Activity::Active;
        let transitioned = self.exposure_on != measuring;
        self.exposure_on = measuring;
        let after: Vec<_> = clock
            .session
            .targets
            .iter()
            .map(|t| t.visible_ms.map(|ms| ms / 1000))
            .collect();
        if transitioned || before != after {
            cx.notify();
        }
        let session = clock.checkpoint();
        if !self.exposure_saving
            && (now.saturating_sub(self.exposure_saved) >= Duration::from_secs(5)
                || transitioned
                || (!on && self.exposure_error.is_none()))
        {
            if let Some(session) = session
                .filter(|s| self.exposure_sent.as_ref() != Some(s) || self.exposure_error.is_some())
            {
                // The detached write outlives a view being closed. The journal is
                // retained on failure and retried on the next active checkpoint.
                self.exposure_sent = Some(session.clone());
                let path = self.path.clone();
                let expected = r.layout.rendered;
                self.exposure_saving = true;
                self.exposure_saved = now;
                let session_id = session.session.clone();
                cx.spawn(async move |this, cx| {
                    let saved = cx
                        .background_spawn(
                            async move { reading::persist(&path, expected, &session) },
                        )
                        .await;
                    this.update(cx, |view, cx| {
                        if let Ok((_, written)) = &saved {
                            view.own_write = Some(FileStamp {
                                mtime: written.mtime,
                                len: written.len,
                            });
                        }
                        let Some(p) = page_of(view) else { return };
                        p.exposure_saving = false;
                        if p.exposure_clock
                            .as_ref()
                            .is_none_or(|c| c.session.session != session_id)
                        {
                            return;
                        }
                        match saved {
                            Ok((record, _)) => {
                                p.exposure_record = Some(record);
                                p.exposure_error = None;
                            }
                            Err(e) => p.exposure_error = Some(e),
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    pub fn new(path: &Path, engine: Result<Arc<dyn PageEngine>, Unavailable>) -> Self {
        Self {
            timing: OpenTiming::new(),
            path: path.to_path_buf(),
            engine,
            status: Status::Waiting,
            view: None,
            zoom: 1.0,
            asked: None,
            current: None,
            old: None,
            key: None,
            live: None,
            scroll_css: 0.0,
            dialog: None,
            work: None,
            settle: None,
            drew: false,
            handed_over: false,
            pending_top: None,
            pending_fragment: None,
            last_frame: Vec::new(),
            notes: None,
            pointer: None,
            beside: None,
            saving: None,
            rereading: None,
            saves: 0,
            drawing_since: 0,
            hidden: false,
            epoch: 0,
            exposure_clock: None,
            exposure_start: Instant::now(),
            exposure_saved: Duration::ZERO,
            exposure_record: None,
            exposure_error: None,
            exposure_saving: false,
            exposure_sent: None,
            exposure_on: false,
            reading_zones: Vec::new(),
            reading_pips: 0,
            reading_open: false,
            reading_list: None,
            reading_hot: None,
            reading_offset: None,
            reading_active_anchor: None,
            reading_cover: None,
            touch: None,
            touched: false,
            handing: false,
            queued: None,
            hover_on: None,
            cards: HashMap::new(),
            handing_mark: None,
            queued_mark: None,
            prefetch_ok: false,
            warming: false,
            picks_ahead: HashMap::new(),
            picks_on: HashMap::new(),
            shooting: false,
            starts: 0,
            shown_start: 0,
            pick_seq: 0,
            hold_redraw: false,
            redraw_waiting: false,
            clock: None,
            timings: Vec::new(),
            pressing: None,
        }
    }

    /// Who the bar's ↪ sends to. Answers whether that changed what the bar
    /// draws, so the view repaints only then.
    pub fn set_beside(&mut self, beside: Option<String>) -> bool {
        if self.beside == beside {
            return false;
        }
        self.beside = beside;
        self.notes.is_some()
    }

    /// Put words in the notes bar: what came of a ↪, which is answered
    /// outside the view. It goes on the send's own line, beside the save
    /// the press started rather than over it.
    pub fn notes_said(&mut self, said: Said) {
        if let Some(layer) = self.notes.as_mut() {
            layer.say_sent(said);
        }
    }

    /// The page's geometry in a view measured `m`, at `zoom`: the view's size
    /// over the zoom in CSS px, at the window's scale times the zoom.
    fn geometry_for(m: Measured, zoom: f32) -> Geometry {
        let zoom = zoom.max(0.01);
        Geometry {
            css_width: (f32::from(m.size.width) / zoom).round().max(1.0) as u32,
            viewport_css_height: (f32::from(m.size.height) / zoom).ceil().max(1.0) as u32,
            scale: m.scale * zoom,
        }
    }

    /// The view was measured. The first measurement starts the render; a
    /// later size waits [`SETTLE`] and then lays the page out again, keeping
    /// the old picture up meanwhile.
    pub fn measured(&mut self, m: Measured, cx: &mut Context<DocumentView>) {
        if m.size.width <= px(1.) || m.size.height <= px(1.) {
            return;
        }
        self.view = Some(m);
        self.lay_out(cx);
        self.plan(cx);
    }

    /// Ask for the page at the view's size and zoom, if that is not what was
    /// last asked for. The first ask starts at once; any later one waits
    /// [`SETTLE`], so a drag of the square's edge or a run of wheel notches is
    /// laid out once, at the size and zoom it ends on.
    fn lay_out(&mut self, cx: &mut Context<DocumentView>) {
        let Some(m) = self.view else { return };
        let zoom = self.zoom;
        let g = Self::geometry_for(m, zoom);
        match self.asked {
            None => self.start(g, zoom, cx),
            Some((asked, _)) if asked != g => {
                self.settle = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SETTLE).await;
                    this.update(cx, |view, cx| {
                        let Some(page) = page_of(view) else { return };
                        let now = page.view.map(|m| Self::geometry_for(m, page.zoom));
                        if now == Some(g) && page.asked.map(|(a, _)| a) != Some(g) {
                            page.start(g, zoom, cx);
                        }
                    })
                    .ok();
                }));
            }
            Some(_) => {}
        }
    }

    /// The layout currently on screen, including its geometry and render hash. `None` before the first render lands.
    #[cfg(test)]
    pub(crate) fn laid_out(&self) -> Option<&PageLayout> {
        self.current.as_ref().map(|r| &r.layout)
    }

    /// One press of a zoom control, or a notch of ctrl+wheel: the reader's
    /// zoom steps, the render already up is drawn at it at once, and the page
    /// is laid out again at it once the notches stop.
    fn zoom_to(&mut self, step: super::ZoomStep, cx: &mut Context<DocumentView>) -> bool {
        let next = super::step_reading_zoom(self.zoom, step);
        self.set_zoom(next, cx)
    }

    /// Draw at `next` and lay the page out again at it, as [`Self::zoom_to`]
    /// does for a step. Answers whether it was a change.
    fn set_zoom(&mut self, next: f32, cx: &mut Context<DocumentView>) -> bool {
        if (next - self.zoom).abs() < 1e-3 {
            return false;
        }
        self.zoom = next;
        self.clamp_scroll();
        self.lay_out(cx);
        self.plan(cx);
        cx.notify();
        true
    }

    /// `why` is what the square says, in the reader's language; `english`
    /// the same in English, for the log and the pane that hands the file on.
    fn fail(
        &mut self,
        why: String,
        english: String,
        desktop: bool,
        cx: &mut Context<DocumentView>,
    ) {
        if debug() {
            eprintln!("[doc] page failed {}: {english}", self.path.display());
        }
        self.status = Status::Failed(why);
        self.work = None;
        if let (Some((page, _)), Ok(engine)) = (self.live.take(), &self.engine) {
            let engine = engine.clone();
            cx.background_spawn(async move { engine.close(page) })
                .detach();
        }
        // Once, however the view is resized afterwards: a file handed to the
        // desktop on every resize would open a browser window each time.
        if desktop && !self.handed_over {
            self.handed_over = true;
            cx.emit(super::CannotShow { reason: english });
        }
        cx.notify();
    }

    /// Whether a failure means the engine itself cannot draw, so the file is
    /// better off with the desktop.
    fn engine_broken(e: &EngineError) -> bool {
        matches!(
            e,
            EngineError::Launch(_) | EngineError::Timeout(_) | EngineError::Protocol(_)
        )
    }

    fn start(&mut self, g: Geometry, zoom: f32, cx: &mut Context<DocumentView>) {
        self.drawing_since = self.saves;
        self.starts = self.starts.wrapping_add(1);
        if self.hidden {
            return;
        }
        if self.asked.is_some() {
            self.timing = OpenTiming::new();
        }
        self.timing.geometry = Some(self.timing.elapsed());
        self.asked = Some((g, zoom));
        // Handed to the desktop already: this view only says why from now on.
        if self.handed_over {
            return;
        }
        let engine = match &self.engine {
            Ok(e) => e.clone(),
            Err(u) => {
                // The reason alone: whether the file then goes to the desktop
                // is the pane's call, and it says so in its own words.
                let why = u.reason_in(crate::lang::current());
                self.fail(why, u.reason(), true, cx);
                return;
            }
        };
        if matches!(self.status, Status::Waiting | Status::Failed(_)) {
            self.status = Status::Drawing;
        }
        let path = self.path.clone();
        // Lowered when this render's task is dropped — the view closed, or a
        // newer render replaced it — so a page the browser finishes opening
        // after that is closed at once instead of living on in Chromium.
        let wanted = Wanted::new();
        let foreground = super::prepare::foreground(cx);
        // A page opened for the first time, with no place in it asked for,
        // is read from the top: its first band is the one wanted first.
        let top_first =
            self.current.is_none() && self.pending_top.is_none() && self.pending_fragment.is_none();
        let started = self.timing.started;
        let svg = cx.svg_renderer();
        self.work = Some(cx.spawn(async move |this, cx| {
            let _foreground = foreground;
            let wanted = wanted;
            let root = cache::root();
            let name = engine.name();
            // Read, hash and look the render up, off the foreground. The
            // notes are read from these same bytes, so what the layer shows
            // belongs to the render it is drawn over.
            //
            // A render the cache does not have is opened right here, and a
            // page read from the top has its first band photographed here
            // too: each trip back to the foreground in between waited for the
            // window's next frame, and bought nothing.
            let found = cx
                .background_spawn({
                    let (path, root, engine, still) =
                        (path.clone(), root.clone(), engine.clone(), wanted.flag());
                    async move {
                        let bytes = std::fs::read(&path).map_err(|e| (path.display().to_string(), e.to_string()))?;
                        let (hash, read) = read_layout(&bytes);
                        let key = cache::key(&path, hash, g, name, EXTRACT_VERSION);
                        let cached = cache::lookup(&root, key);
                        let looked = started.elapsed().as_secs_f64() * 1000.0;
                        let opened = cached.is_none().then(|| {
                            let req = PageRequest { path: path.clone(), geometry: g, expect: hash };
                            open_if_wanted(&*engine, &req, &still).map(|mut l| {
                                let owned = Unadopted::new(&engine, &l);
                                let why = l.videos.as_deref_mut().map(|v| cache::keep_clips(&root, v));
                                l.diagnostics.extend(why.into_iter().flatten());
                                // Decoded here too: the first screen arrives
                                // ready to draw.
                                let first = l
                                    .page
                                    .zip(l.bands().first().copied())
                                    .filter(|_| top_first)
                                    .and_then(|(id, band)| engine.tile(id, l.generation, band).ok())
                                    .map(|t| {
                                        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, t.png.clone())
                                            .to_image_data(svg)
                                            .ok();
                                        (t, image)
                                    });
                                (l, first, owned)
                            })
                        });
                        Ok::<_, (String, String)>((hash, read, key, cached, looked, opened))
                    }
                })
                .await;
            let (mut hash, mut read, key, cached, looked, mut opened) = match found {
                Ok(f) => f,
                Err((at, e)) => {
                    let t = &crate::lang::current().strings().parts;
                    let why = crate::lang::fill(t.doc_md_unreadable, &[("path", &at), ("error", &e)]);
                    this.update(cx, |view, cx| {
                        if let Some(p) = page_of(view) {
                            p.fail(why, format!("Could not read {at}: {e}"), false, cx);
                        }
                    })
                    .ok();
                    return;
                }
            };
            this.update(cx, |view, _| {
                if let Some(p) = page_of(view) {
                    p.timing.cache_lookup = Some(looked);
                    p.timing.cache_hit = Some(cached.is_some());
                }
            }).ok();
            if let Some(cached) = cached {
                let generation = cached.layout.generation;
                this.update(cx, |view, cx| {
                    if let Some(p) = page_of(view) {
                        p.adopt(cached.layout, key, None, read, zoom, cx);
                    }
                }).ok();
                loop {
                    let next = this.update(cx, |view, _| page_of(view).and_then(|p| p.next_fetch(generation))).ok().flatten();
                    let Some(band) = next else { break };
                    let Some((_, file)) = cached.tiles.iter().find(|(b, _)| *b == band) else { break };
                    let file = file.clone();
                    let root = root.clone();
                    let png = cx.background_spawn(async move {
                        let read = std::fs::read(file);
                        if read.is_err() { cache::invalidate(&root, key); }
                        read
                    }).await;
                    let keep = this.update(cx, |view, cx| {
                        let Some(p) = page_of(view) else { return false };
                        if !p.is_current(generation) { return false; }
                        match png {
                            Ok(png) => { p.landed(band, Arc::from(png), cx); true }
                            Err(_) => {
                                // Eviction raced the read. Start a fresh render;
                                // never keep a ready page with a missing band.
                                p.asked = None;
                                p.start(g, zoom, cx);
                                false
                            }
                        }
                    }).unwrap_or(false);
                    if !keep { return; }
                }
                this.update(cx, |view, _| {
                    if let Some(p) = page_of(view) { p.status = Status::Ready; }
                }).ok();
                return;
            }
            // Render. A file that changed between the read and the load is
            // read again, once.
            let mut layout = None;
            let mut first_tile = None;
            let mut owned = None;
            for attempt in 0..2 {
                let req = PageRequest {
                    path: path.clone(),
                    geometry: g,
                    expect: hash,
                };
                let (engine, still, root) = (engine.clone(), wanted.flag(), root.clone());
                // A film the page carries inside itself is kept as a file
                // here, off the foreground, before anything can press it.
                let result = match opened.take() {
                    Some(done) => done,
                    None => cx
                        .background_spawn(async move {
                            let mut l = open_if_wanted(&*engine, &req, &still)?;
                            let owned = Unadopted::new(&engine, &l);
                            let why = l.videos.as_deref_mut().map(|v| cache::keep_clips(&root, v));
                            l.diagnostics.extend(why.into_iter().flatten());
                            Ok((l, None, owned))
                        })
                        .await,
                };
                match result {
                    Ok((l, first, page)) => {
                        layout = Some(Ok(l));
                        first_tile = first;
                        owned = Some(page);
                        break;
                    }
                    Err(EngineError::FileChanged) if attempt == 0 => {
                        let p = path.clone();
                        let reread = cx.background_spawn(async move {
                            std::fs::read(&p).map(|bytes| read_layout(&bytes))
                        });
                        match reread.await {
                            Ok((h, r)) => (hash, read) = (h, r),
                            Err(e) => {
                                layout = Some(Err(EngineError::Page(e.to_string())));
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        layout = Some(Err(e));
                        break;
                    }
                }
            }
            let layout = match layout {
                Some(Ok(l)) => l,
                other => {
                    let e = match other {
                        Some(Err(e)) => e,
                        _ => EngineError::FileChanged,
                    };
                    this.update(cx, |view, cx| {
                        if let Some(p) = page_of(view) {
                            let desktop = Self::engine_broken(&e);
                            p.fail(e.say(crate::lang::current()), e.to_string(), desktop, cx);
                        }
                    })
                    .ok();
                    return;
                }
            };
            // A key for the bytes actually rendered, which may be a re-read.
            let key = if layout.rendered == hash { cache::key(&path, hash, g, name, EXTRACT_VERSION) } else { key };
            let (page, generation) = (layout.page, layout.generation);
            if debug() {
                eprintln!(
                    "[doc] page laid out {} {}x{} css, {} links, {} openers, {} dialogs, {} anchors",
                    path.display(),
                    layout.geometry.css_width,
                    layout.height_css,
                    layout.links.len(),
                    layout.openers.len(),
                    layout.dialogs.len(),
                    layout.anchors.len()
                );
            }
            let adopted = this
                .update(cx, |view, cx| {
                    page_of(view).map(|p| {
                        p.adopt(layout, key, page.map(|id| (id, generation)), read, zoom, cx);
                        // In the same update: the view closes it from here on.
                        if let Some(owned) = owned.take() {
                            owned.adopted();
                        }
                        // The first band came with the layout, decoded: it lands
                        // in the same update, and is neither asked for nor
                        // decoded again. One that would not decode lands as a
                        // PNG, and the usual decode says why.
                        if let Some((t, image)) = first_tile {
                            if p.is_current(generation) {
                                let top = t.band.top_dev;
                                if image.is_some() {
                                    if let Some(r) = p.current.as_mut() {
                                        r.tiles.decoding.insert(top);
                                    }
                                }
                                p.landed(t.band, Arc::from(t.png), cx);
                                if image.is_some() {
                                    p.decoded(generation, top, image, cx);
                                }
                            }
                        }
                    })
                })
                .ok()
                .flatten();
            if adopted.is_none() {
                // The view went while the page was loading: dropping what
                // it never adopted closes the page.
                drop(owned);
                return;
            }
            let Some(page) = page else { return };
            // Tiles, in whatever order the view wants them now: a scroll
            // while this runs changes what is nearest.
            loop {
                let next = this
                    .update(cx, |view, _| page_of(view).and_then(|p| p.next_fetch(generation)))
                    .ok()
                    .flatten();
                let Some(band) = next else { break };
                let capturing = engine.clone();
                let got = cx.background_spawn(async move { capturing.tile(page, generation, band) }).await;
                let ok = this
                    .update(cx, |view, cx| {
                        let Some(p) = page_of(view) else { return false };
                        match got {
                            Ok(t) if p.is_current(generation) => {
                                if debug() {
                                    eprintln!("[doc] tile at {} is {}x{}", t.band.top_dev, t.width_dev, t.height_dev);
                                }
                                p.landed(t.band, Arc::from(t.png), cx);
                                true
                            }
                            Ok(_) | Err(EngineError::Stale) => false,
                            Err(e) => {
                                let desktop = Self::engine_broken(&e);
                                p.fail(e.say(crate::lang::current()), e.to_string(), desktop, cx);
                                false
                            }
                        }
                    })
                    .unwrap_or(false);
                if !ok {
                    let closing = engine.clone();
                    cx.background_spawn(async move { closing.close(page) }).detach();
                    this.update(cx, |view, _| {
                        if let Some(p) = page_of(view) {
                            if p.live == Some((page, generation)) { p.live = None; }
                        }
                    }).ok();
                    return;
                }
            }
            this.update(cx, |view, _| {
                if let Some(p) = page_of(view) {
                    if p.live == Some((page, generation)) { p.live = None; }
                }
            }).ok();
            let closing = engine.clone();
            let dependencies = cx.background_spawn(async move {
                let dependencies = closing.dependencies(page);
                closing.close(page);
                dependencies
            }).await;
            // Every band landed: keep the render whole on disk.
            let whole = this
                .update(cx, |view, cx| {
                    let p = page_of(view)?;
                    p.status = Status::Ready;
                    cx.notify();
                    // A pick or a press closed the kept page when it changed
                    // the brief: with the pointer still over it, the next
                    // one gets a page ready too.
                    if p.prefetch_ok {
                        p.warm(cx);
                    }
                    let r = p.current.as_ref()?;
                    let tiles: Vec<(Band, Arc<[u8]>)> = r
                        .tiles
                        .bands
                        .iter()
                        .filter_map(|b| r.tiles.png.get(&b.top_dev).map(|png| (*b, png.clone())))
                        .collect();
                    Some((r.layout.clone(), tiles))
                })
                .ok()
                .flatten();
            if let (Some((layout, tiles)), Some(dependencies)) = (whole, dependencies) {
                cx.background_spawn(async move {
                    let borrowed: Vec<(Band, &[u8])> = tiles.iter().map(|(b, p)| (*b, &p[..])).collect();
                    if let Err(e) = cache::store_validated(&root, key, &layout, &borrowed, &dependencies) {
                        if debug() {
                            eprintln!("[doc] page cache store failed: {e}");
                        }
                    }
                    let _ = cache::sweep(&root, cache::CAP_BYTES);
                })
                .await;
            }
        }));
    }

    fn is_current(&self, generation: u64) -> bool {
        self.current
            .as_ref()
            .is_some_and(|r| r.tiles.generation == generation)
    }

    /// A new layout becomes current. The one it replaces stays drawn, with
    /// only its visible tiles kept, until the new one covers the view.
    fn adopt(
        &mut self,
        layout: PageLayout,
        key: CacheKey,
        live: Option<(PageId, u64)>,
        read: NotesRead,
        zoom: f32,
        cx: &mut Context<DocumentView>,
    ) {
        self.epoch = self.epoch.wrapping_add(1);
        self.timing.layout = Some(self.timing.elapsed());
        if let Some(geometry) = &layout.reading_layout {
            let same = self.exposure_clock.as_ref().is_some_and(|c| {
                c.session.document == geometry.document && c.session.revision == geometry.revision
            });
            if !same {
                self.exposure_clock = reading::Clock::new(geometry).ok();
                self.exposure_record = None;
                self.exposure_sent = None;
                self.exposure_start = Instant::now();
                self.exposure_saved = Duration::ZERO;
                let path = self.path.clone();
                let identity = (geometry.document.clone(), geometry.revision.clone());
                cx.spawn(async move |this, cx| {
                    let got = cx
                        .background_spawn(async move {
                            std::fs::read(path)
                                .map_err(|e| e.to_string())
                                .and_then(|b| reading::read(&b))
                        })
                        .await;
                    this.update(cx, |v, cx| {
                        let Some(p) = page_of(v) else { return };
                        if p.exposure_clock.as_ref().is_some_and(|c| {
                            (c.session.document.clone(), c.session.revision.clone()) == identity
                        }) {
                            match got {
                                Ok(record) => p.exposure_record = Some(record),
                                Err(e) => p.exposure_error = Some(e),
                            }
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
        } else {
            self.exposure_clock = None;
        }
        // The notes the new render's bytes hold, read as its own page reads
        // them. A note box open on an anchor the new render still has stays
        // open: a resize re-lays the page out and moves nothing it says.
        //
        // What was being written comes along too: the edits waiting to be
        // saved are deltas, so they apply to the new bytes as they did to
        // the old, and one on a passage the new render lacks is refused at
        // save with its words still in the note box.
        let mut layer = NotesLayer::new(
            read,
            layout.notes_file.clone(),
            layout.capability.concur,
            layout.capability.tagged,
            &self.path,
        );
        if let Some(old) = self.notes.take() {
            layer.carry_from(old);
        }
        // The pictures pasted onto this brief are TD's, read once and carried
        // from layer to layer after that.
        let unread = !layer.pictures_known();
        self.notes = Some(layer);
        if unread {
            super::read_pictures::<PageDoc>(self.path.clone(), cx, |p| p.notes.as_mut());
        }
        let previous_scroll = self.scroll_css;
        self.land(&layout);
        // Drawn from the file again: whatever a press left on the page kept
        // for presses is not what this render shows.
        self.forget_touch(cx);
        let previous_live = self.live.take();
        if let (Some((old_page, _)), Ok(engine)) = (previous_live, &self.engine) {
            let engine = engine.clone();
            cx.background_spawn(async move { engine.close(old_page) })
                .detach();
        }
        self.live = live;
        let refresh_dialog = self
            .current
            .as_ref()
            .is_some_and(|old| old.layout.rendered.picks != layout.rendered.picks);
        self.key = Some(key);
        self.swap_render(layout, zoom, previous_scroll, cx);
        if refresh_dialog {
            if let Some(id) = self.dialog.as_ref().map(|d| d.id.clone()) {
                self.open_dialog(id, cx);
            }
        }
        if self.saves != self.drawing_since {
            self.drawing_since = self.saves;
            self.changed_on_disk(cx);
        }
        self.save_waiting(cx);
        cx.notify();
    }

    /// Save the edits an earlier save refused because the file had changed:
    /// the page is of the file as it is now, so they can go in.
    fn save_waiting(&mut self, cx: &mut Context<DocumentView>) {
        if self.notes.as_ref().is_some_and(|l| l.can_save().is_ok()) {
            self.save(cx);
        }
    }

    /// `layout` becomes the render drawn; the one it replaces stays drawn,
    /// with only its visible tiles kept, until the new one covers the view.
    fn swap_render(
        &mut self,
        layout: PageLayout,
        zoom: f32,
        previous_scroll: f32,
        cx: &mut Context<DocumentView>,
    ) {
        let incoming = Rendered {
            stale_scroll: None,
            tiles: TileSet::new(&layout),
            layout,
            zoom,
        };
        if let Some(mut outgoing) = self.current.replace(incoming) {
            outgoing.stale_scroll = Some(previous_scroll);
            let visible = self.visible_tops(&outgoing);
            let mut spare = Vec::new();
            outgoing.tiles.gpu.retain(|top, image| {
                let keep = visible.contains(top);
                if !keep {
                    spare.push(image.clone());
                }
                keep
            });
            outgoing.tiles.png.clear();
            give_back(spare, cx);
            if !outgoing.tiles.gpu.is_empty() {
                if let Some(mut older) = self.old.replace(outgoing) {
                    give_back(older.tiles.take_gpu(), cx);
                }
            }
        }
        self.shown_start = self.starts;
        self.clamp_scroll();
        self.retire_picks();
    }

    /// Whether a press or a hover the reader does not answer itself may go to
    /// the page now: the engine takes them, the page is drawn and settled,
    /// and nothing of the reader's own (a dialog, the note box) is open.
    fn can_hand_through(&self) -> bool {
        self.engine.as_ref().is_ok_and(|e| e.interactive())
            && !self.hidden
            && self.current.is_some()
            && self.live.is_none()
            && self.dialog.is_none()
            && !matches!(self.status, Status::Failed(_))
            && !self.notes.as_ref().is_some_and(|l| l.note_box().is_some())
    }

    /// The point under the pointer, in page CSS px, and which of `rects` of
    /// the current layout it is on.
    fn on_rect(
        &self,
        at: Point<Pixels>,
        rects: impl Fn(&PageLayout) -> Option<&[RectCss]>,
    ) -> Option<(usize, (f32, f32))> {
        if !self.can_hand_through() {
            return None;
        }
        let r = self.current.as_ref()?;
        let point = page_point(&self.map_for(r)?, at)?;
        Some((rect_at(rects(&r.layout)?, point)?, point))
    }

    /// Hand `input` to the page, or keep it for when the one with the
    /// engine now comes back.
    fn hand(&mut self, input: PageInput, mark: Option<usize>, cx: &mut Context<DocumentView>) {
        if self.handing {
            let press_waiting = matches!(self.queued, Some(PageInput::Press { .. }));
            if matches!(input, PageInput::Press { .. }) || !press_waiting {
                self.queued = Some(input);
                self.queued_mark = mark;
            }
            return;
        }
        let (Ok(engine), Some(r)) = (self.engine.clone(), self.current.as_ref()) else {
            return;
        };
        let req = PageRequest {
            path: self.path.clone(),
            geometry: r.layout.geometry,
            expect: r.layout.rendered,
        };
        let touch = self.touch;
        let epoch = self.epoch;
        let svg = cx.svg_renderer();
        self.handing = true;
        self.handing_mark = mark;
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(async move {
                    // The page kept for presses, or one opened from the file:
                    // the bands show the file until a press changes them.
                    let ((page, generation), owned) = match touch {
                        Some(t) => (t, None),
                        None => {
                            let l = engine.open(&req)?;
                            let owned = Unadopted::new(&engine, &l);
                            let page = l.page.ok_or(EngineError::Closed)?;
                            ((page, l.generation), Some(owned))
                        }
                    };
                    let answer = match engine.input(page, generation, input) {
                        Ok(InputAnswer::Nothing) => Ok(Handed::Nothing),
                        Ok(InputAnswer::Relaid(l)) => Ok(Handed::Relaid(l)),
                        Ok(InputAnswer::Patch(patch)) => {
                            let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, patch.png)
                                .to_image_data(svg)
                                .ok();
                            Ok(Handed::Patch(patch.rect, image))
                        }
                        Err(e) => Err(e),
                    };
                    Ok::<_, EngineError>(((page, generation), answer, owned))
                })
                .await;
            this.update(cx, |view, cx| {
                if let Some(p) = page_of(view) {
                    p.handed(epoch, done, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// A press or a hover, handed over at `epoch`, came back from the page.
    fn handed(&mut self, epoch: u64, done: HandedBack, cx: &mut Context<DocumentView>) {
        self.handing = false;
        let mark = self.handing_mark.take();
        if epoch != self.epoch {
            // The page was drawn again, or put away, while this one was out:
            // the answer is about what it said before, and a page opened to
            // get it closes here.
            drop(done);
            self.hand_next(cx);
            return;
        }
        let (page, answer) = match done {
            Ok((page, answer, owned)) => {
                if let Some(owned) = owned {
                    owned.adopted();
                }
                (Some(page), answer)
            }
            Err(e) => (None, Err(e)),
        };
        // The page that answered is the one kept from now on.
        if let Some((id, generation)) = page {
            match self.touch {
                Some((kept, _)) if kept != id => {
                    if let Ok(engine) = self.engine.clone() {
                        cx.background_spawn(async move { engine.close(kept) })
                            .detach();
                    }
                    self.touch = Some((id, generation));
                }
                _ => self.touch = Some((id, generation)),
            }
        }
        match answer {
            Ok(Handed::Nothing) => {
                if let Some(i) = mark {
                    self.cards.insert(i, None);
                } else if self.clock.is_some_and(|(_, k)| k == "press") {
                    self.timed("press changed nothing");
                }
            }
            Ok(Handed::Relaid(layout)) => {
                if self.clock.is_some_and(|(_, k)| k == "press") {
                    self.timings_push("press answered");
                }
                self.touch = layout.page.map(|id| (id, layout.generation));
                self.adopt_touched(*layout, cx);
            }
            Ok(Handed::Patch(rect, image)) => {
                let generation = self.current.as_ref().map(|r| r.tiles.generation);
                match (image, generation, mark) {
                    (Some(image), Some(generation), Some(i)) => {
                        let card = HoverPatch {
                            rect,
                            image,
                            generation,
                        };
                        if let Some(Some(old)) = self.cards.insert(i, Some(card)) {
                            give_back(vec![old.image], cx);
                        }
                        if self.hover_on == Some(i) {
                            self.timed("hover card");
                            cx.notify();
                        }
                    }
                    (Some(image), _, _) => give_back(vec![image], cx),
                    _ => {}
                }
            }
            Err(EngineError::Closed) | Err(EngineError::Stale) => self.lost_touch(cx),
            Err(e) => {
                if debug() {
                    eprintln!("[doc] a press handed to the page failed: {e}");
                }
                if let Some(layer) = self.notes.as_mut() {
                    layer.say(Said::Refused(Words::as_is(e.say(crate::lang::current()))));
                }
                cx.notify();
            }
        }
        self.hand_next(cx);
    }

    /// What waited for the page to be free: a press or a hover, else a card
    /// to photograph ahead.
    fn hand_next(&mut self, cx: &mut Context<DocumentView>) {
        if let Some(next) = self.queued.take() {
            let mark = self.queued_mark.take();
            self.hand(next, mark, cx);
        } else {
            self.prefetch_next(cx);
        }
    }

    /// The press or hover a person made is answered: how long it took.
    fn timed(&mut self, what: &str) {
        if self.clock.is_some() {
            self.timings_push(what);
            self.clock = None;
        }
    }

    /// Note the time since the person's press or hover, keeping the clock.
    fn timings_push(&mut self, what: &str) {
        if let Some((t, _)) = self.clock {
            self.timings
                .push(format!("{what} {} ms", t.elapsed().as_millis()));
            let over = self.timings.len().saturating_sub(12);
            self.timings.drain(..over);
        }
    }

    /// Photograph the next hover card ahead of the pointer: the nearest mark
    /// to the middle of the view, within a view above and two below, that
    /// has not been. Only when nothing else is with the engine, the page's
    /// own bands are all in, and the pointer has been over this document.
    fn prefetch_next(&mut self, cx: &mut Context<DocumentView>) {
        if !self.prefetch_ok
            || self.warming
            || self.handing
            || self.shooting
            || self.queued.is_some()
            || !self.can_hand_through()
        {
            return;
        }
        let Some(r) = self.current.as_ref() else {
            return;
        };
        // Bands still to photograph come first: a card is never worth a
        // band's wait.
        if !r.tiles.fetching.is_empty() || !self.residency(r).fetch.is_empty() {
            return;
        }
        // Choices before hover cards: a pick is a press, and a press is
        // what someone is waiting on.
        if self.prefetch_pick(cx) {
            return;
        }
        let Some(r) = self.current.as_ref() else {
            return;
        };
        let Some(hovers) = r.layout.hovers.as_deref() else {
            return;
        };
        let Some((top_dev, h_dev)) = self.view_dev(r) else {
            return;
        };
        let scale = r.layout.geometry.scale.max(0.01);
        let (top, h) = (top_dev as f32 / scale, h_dev as f32 / scale);
        let middle = top + h / 2.0;
        let near = |m: &RectCss| (m.y + m.h / 2.0 - middle).abs();
        let next = hovers
            .iter()
            .enumerate()
            .filter(|(i, m)| {
                !self.cards.contains_key(i) && m.y + m.h >= top - h && m.y <= top + 3.0 * h
            })
            .min_by(|a, b| near(a.1).total_cmp(&near(b.1)))
            .map(|(i, m)| (i, *m));
        let Some((i, m)) = next else {
            return;
        };
        // At most this many cards are kept; the farthest from the view go.
        const KEPT: usize = 32;
        if self.cards.len() >= KEPT {
            let mut far: Vec<(usize, f32)> = self
                .cards
                .keys()
                .filter_map(|k| hovers.get(*k).map(|m| (*k, near(m))))
                .collect();
            far.sort_by(|a, b| b.1.total_cmp(&a.1));
            let (gone, _) = far[0];
            if far[0].1 <= near(&m) {
                return;
            }
            if let Some(Some(old)) = self.cards.remove(&gone) {
                give_back(vec![old.image], cx);
            }
        }
        let (x, y) = (m.x + (m.w / 2.0).min(4.0), m.y + m.h / 2.0);
        self.hand(PageInput::Hover { x, y }, Some(i), cx);
    }

    /// The pointer came over a page with controls or hover marks: open the
    /// page they are handed to now, in the background, so the first press
    /// or hover does not wait for a page to load (measured: 1.9 s for the
    /// first press without this, 0.2 s for the ones after it).
    fn warm(&mut self, cx: &mut Context<DocumentView>) {
        if self.touch.is_some() || self.warming || self.handing || !self.can_hand_through() {
            return;
        }
        let (Ok(engine), Some(r)) = (self.engine.clone(), self.current.as_ref()) else {
            return;
        };
        let has = |v: &Option<Vec<RectCss>>| v.as_ref().is_some_and(|v| !v.is_empty());
        let choices = r.layout.anchors.iter().any(|a| a.choices.is_some());
        if !has(&r.layout.controls) && !has(&r.layout.hovers) && !choices {
            return;
        }
        let req = PageRequest {
            path: self.path.clone(),
            geometry: r.layout.geometry,
            expect: r.layout.rendered,
        };
        self.warming = true;
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let opening = engine.clone();
            let opened = cx
                .background_spawn(async move {
                    let l = opening.open(&req)?;
                    let owned = Unadopted::new(&opening, &l);
                    Ok::<_, EngineError>((l, owned))
                })
                .await;
            this.update(cx, |view, cx| {
                let Some(p) = page_of(view) else { return };
                p.warming = false;
                let Ok((l, owned)) = opened else { return };
                let Some(id) = l.page else { return };
                if p.epoch != epoch {
                    // This one is of the page as it was before it was drawn
                    // again.
                    drop(owned);
                    p.warm(cx);
                } else if p.touch.is_none() && !p.handing {
                    owned.adopted();
                    p.touch = Some((id, l.generation));
                    p.prefetch_next(cx);
                }
                // Else a press or a hover opened its own meanwhile.
            })
            .ok();
        })
        .detach();
    }

    /// Give back every card photographed for this layout.
    fn clear_cards(&mut self, cx: &mut Context<DocumentView>) {
        let images: Vec<_> = self
            .cards
            .drain()
            .filter_map(|(_, c)| c.map(|c| c.image))
            .collect();
        if !images.is_empty() {
            give_back(images, cx);
        }
    }

    /// Where a point on the page, in CSS pixels, is drawn in the view, if it
    /// is in view: for `ctl doc press` and `ctl doc hover`.
    pub fn view_point(&self, x: f32, y: f32) -> Option<Point<Pixels>> {
        let r = self.current.as_ref()?;
        let map = self.map_for(r)?;
        place(
            RectCss {
                x,
                y,
                w: 1.0,
                h: 1.0,
            },
            &map,
        )
        .map(|b| b.origin)
    }

    /// What `ctl doc page` reads: the page's controls and hover marks, where
    /// the view is, how many cards are photographed, and the last press and
    /// hover times. Measurements only; nothing of the page's words.
    pub fn page_probe(&self) -> Option<String> {
        let r = self.current.as_ref()?;
        let rects = |v: Option<&[RectCss]>| {
            v.unwrap_or(&[])
                .iter()
                .map(|m| [m.x, m.y, m.w, m.h])
                .collect::<Vec<_>>()
        };
        let view_h = self
            .view_dev(r)
            .map(|(_, h)| h as f32 / r.layout.geometry.scale.max(0.01));
        Some(
            serde_json::json!({
                "generation": r.tiles.generation,
                "height_css": r.layout.height_css,
                "scroll_css": self.scroll_css,
                "view_h_css": view_h,
                "interactive": self.engine.as_ref().is_ok_and(|e| e.interactive()),
                "touched": self.touched,
                "handing": self.handing,
                "fetching": r.tiles.fetching.len(),
                "cards": self.cards.values().filter(|c| c.is_some()).count(),
                "hover_on": self.hover_on,
                "controls": rects(r.layout.controls.as_deref()),
                "hovers": rects(r.layout.hovers.as_deref()),
                "choices": r
                    .layout
                    .anchors
                    .iter()
                    .flat_map(|a| a.choices.iter().flatten())
                    .filter_map(|o| o.rect.map(|m| [m.x, m.y, m.w, m.h]))
                    .collect::<Vec<_>>(),
                "picks_on": self.picks_on.len(),
                "picks_ahead": self.picks_ahead.values().filter(|p| p.shot.is_some()).count(),
                "timings": self.timings,
            })
            .to_string(),
        )
    }

    /// The page kept for presses is gone (the browser idled out). If the
    /// bands show what a press left, they are drawn from the file again,
    /// since a fresh page starts as the file is.
    fn lost_touch(&mut self, cx: &mut Context<DocumentView>) {
        self.close_touch(cx);
        cx.notify();
        self.clear_cards(cx);
        if std::mem::take(&mut self.touched) {
            if let Some((g, zoom)) = self.asked {
                self.start(g, zoom, cx);
            }
        }
    }

    /// Close the page kept for presses, and draw nothing a hover opened.
    fn forget_touch(&mut self, cx: &mut Context<DocumentView>) {
        self.touched = false;
        self.pressing = None;
        self.hover_on = None;
        cx.notify();
        self.clear_cards(cx);
        self.queued = None;
        self.queued_mark = None;
        self.close_touch(cx);
    }

    fn close_touch(&mut self, cx: &mut Context<DocumentView>) {
        if let (Some((page, _)), Ok(engine)) = (self.touch.take(), self.engine.clone()) {
            cx.background_spawn(async move { engine.close(page) })
                .detach();
        }
    }

    /// A press changed the page: its new layout is drawn, and its bands are
    /// photographed again from the page kept for presses. None of it goes to
    /// the cache, which holds pictures of the file.
    fn adopt_touched(&mut self, layout: PageLayout, cx: &mut Context<DocumentView>) {
        let Some((page, generation)) = layout.page.zip(Some(layout.generation)) else {
            return;
        };
        self.touched = true;
        self.hover_on = None;
        cx.notify();
        self.clear_cards(cx);
        // The kept page has every pick on it, so its bands show them.
        self.picks_on.clear();
        self.epoch = self.epoch.wrapping_add(1);
        let zoom = self.current.as_ref().map_or(self.zoom, |r| r.zoom);
        let previous_scroll = self.scroll_css;
        self.swap_render(layout, zoom, previous_scroll, cx);
        cx.notify();
        let Ok(engine) = self.engine.clone() else {
            return;
        };
        self.pressing = Some(cx.spawn(async move |this, cx| loop {
            let next = this
                .update(cx, |view, _| {
                    page_of(view).and_then(|p| p.next_fetch(generation))
                })
                .ok()
                .flatten();
            let Some(band) = next else { return };
            let capturing = engine.clone();
            let got = cx
                .background_spawn(async move { capturing.tile(page, generation, band) })
                .await;
            let more = this
                .update(cx, |view, cx| {
                    let Some(p) = page_of(view) else { return false };
                    match got {
                        Ok(t) if p.is_current(generation) => {
                            p.landed(t.band, Arc::from(t.png), cx);
                            true
                        }
                        Ok(_) | Err(EngineError::Stale) => false,
                        Err(EngineError::Closed) => {
                            p.lost_touch(cx);
                            false
                        }
                        Err(e) => {
                            let desktop = Self::engine_broken(&e);
                            p.fail(e.say(crate::lang::current()), e.to_string(), desktop, cx);
                            false
                        }
                    }
                })
                .unwrap_or(false);
            if !more {
                return;
            }
        }));
    }

    /// The pointer moved: if it came onto a hover mark, or off one, the page
    /// is told, and what it opens is drawn over the bands.
    fn hover_through(&mut self, cx: &mut Context<DocumentView>) {
        let on = self
            .pointer
            .and_then(|at| self.on_rect(at, |l| l.hovers.as_deref()));
        if on.map(|(i, _)| i) == self.hover_on {
            return;
        }
        self.hover_on = on.map(|(i, _)| i);
        cx.notify();
        match on {
            Some((i, (x, y))) => {
                self.clock = Some((std::time::Instant::now(), "hover"));
                match self.cards.get(&i) {
                    // Photographed ahead: drawn on this frame.
                    Some(Some(_)) => self.timed("hover card, photographed ahead,"),
                    Some(None) => self.clock = None,
                    // Already on its way: drawn when it lands.
                    None if self.handing_mark == Some(i) => {}
                    None => self.hand(PageInput::Hover { x, y }, Some(i), cx),
                }
            }
            None => {
                if let (Some((page, _)), Ok(engine)) = (self.touch, self.engine.clone()) {
                    cx.background_spawn(async move { engine.leave(page) })
                        .detach();
                }
            }
        }
    }

    /// Where the page is scrolled when `layout` becomes current. The reader's
    /// place is kept as the same fraction of the page, or the one a saved
    /// layout asked for before there was a page to scroll. A fragment a link
    /// named before then wins over both: a link into the middle of a brief
    /// lands where it points, and one naming nothing leaves the page where it
    /// was. Apart from `adopt` so a test can reach it without a window.
    fn land(&mut self, layout: &PageLayout) {
        if let Some(top) = self.pending_top.take() {
            self.scroll_css = top * layout.height_css;
        } else if let Some(prev) = &self.current {
            self.scroll_css = layout.reading_top(&prev.layout, self.scroll_css);
        }
        let fragment = self.pending_fragment.take();
        if let Some(top) = fragment.and_then(|f| layout.fragment_top_css(&f)) {
            self.scroll_css = top;
        }
    }

    /// The next band to capture for `generation`, nearest the view first.
    fn next_fetch(&mut self, generation: u64) -> Option<Band> {
        let (plan, bands) = {
            let r = self
                .current
                .as_ref()
                .filter(|r| r.tiles.generation == generation)?;
            (self.residency(r), r.tiles.bands.clone())
        };
        let r = self.current.as_mut()?;
        let top = plan
            .fetch
            .into_iter()
            .find(|t| !r.tiles.fetching.contains(t))?;
        r.tiles.fetching.insert(top);
        bands.into_iter().find(|b| b.top_dev == top)
    }

    /// A band's PNG is in hand.
    fn landed(&mut self, band: Band, png: Arc<[u8]>, cx: &mut Context<DocumentView>) {
        if self.timing.first_tile.is_none() {
            self.timing.first_tile = Some(self.timing.elapsed());
        }
        if let Some(r) = self.current.as_mut() {
            r.tiles.fetching.remove(&band.top_dev);
            r.tiles.png.insert(band.top_dev, png);
        }
        if self.clock.is_some_and(|(_, k)| k == "press") {
            self.timed("press first band");
        }
        self.plan(cx);
        self.retire_picks();
        if self.prefetch_ok {
            self.warm(cx);
        }
        self.prefetch_next(cx);
    }

    fn view_dev(&self, r: &Rendered) -> Option<(u32, u32)> {
        let m = self.view?;
        let g = r.layout.geometry;
        let stretch = self.stretch(r);
        let top = (f64::from(r.stale_scroll.unwrap_or(self.scroll_css)) * f64::from(g.scale))
            .round()
            .max(0.0) as u32;
        let h = g.height_dev(f32::from(m.size.height) / stretch);
        Some((top, h))
    }

    fn residency(&self, r: &Rendered) -> Residency {
        let resident: Vec<u32> = r
            .tiles
            .gpu
            .keys()
            .chain(r.tiles.decoding.iter())
            .copied()
            .collect();
        let have: Vec<u32> = r.tiles.png.keys().copied().collect();
        let (top, h) = self.view_dev(r).unwrap_or((0, TILE_DEV));
        plan_bands(&r.tiles.bands, &resident, &have, top, h)
    }

    fn visible_tops(&self, r: &Rendered) -> Vec<u32> {
        let Some((top, h)) = self.view_dev(r) else {
            return Vec::new();
        };
        r.tiles
            .bands
            .iter()
            .filter(|&&b| band_distance(b, top, h).0 == 0)
            .map(|b| b.top_dev)
            .collect()
    }

    /// Bring the GPU in line with the viewport: evict what is out of reach,
    /// decode what is wanted and in hand.
    fn plan(&mut self, cx: &mut Context<DocumentView>) {
        if self.hidden {
            return;
        }
        let epoch = self.epoch;
        let Some(r) = self.current.as_ref() else {
            return;
        };
        let plan = self.residency(r);
        let generation = r.tiles.generation;
        let svg = cx.svg_renderer();
        let Some(r) = self.current.as_mut() else {
            return;
        };
        let mut evicted = Vec::new();
        for top in &plan.drop {
            if let Some(image) = r.tiles.gpu.remove(top) {
                evicted.push(image);
            }
        }
        give_back(evicted, cx);
        for top in plan.decode {
            let Some(png) = r.tiles.png.get(&top).cloned() else {
                continue;
            };
            r.tiles.decoding.insert(top);
            let svg = svg.clone();
            cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_spawn(async move {
                        gpui::Image::from_bytes(gpui::ImageFormat::Png, png.to_vec())
                            .to_image_data(svg)
                    })
                    .await;
                this.update(cx, |view, cx| {
                    if let Some(p) = page_of(view) {
                        if p.epoch == epoch && !p.hidden {
                            p.decoded(generation, top, decoded.ok(), cx);
                        }
                    }
                })
                .ok();
            })
            .detach();
        }
        // The outgoing render goes once the new one covers the view.
        if self.old.is_some() && self.covers_view() {
            if let Some(mut old) = self.old.take() {
                give_back(old.tiles.take_gpu(), cx);
            }
        }
    }

    fn decoded(
        &mut self,
        generation: u64,
        top: u32,
        image: Option<Arc<RenderImage>>,
        cx: &mut Context<DocumentView>,
    ) {
        if image.is_none() && self.is_current(generation) {
            // Do not retry the same corrupt PNG on every frame. A cached
            // image gets one fresh render; a bad capture reports its failure.
            if self.timing.cache_hit == Some(true) {
                if let (Some(key), Some((g, zoom))) = (self.key, self.asked) {
                    self.work = Some(cx.spawn(async move |this, cx| {
                        cx.background_spawn(async move { cache::invalidate(&cache::root(), key) })
                            .await;
                        this.update(cx, |view, cx| {
                            if let Some(p) = page_of(view) {
                                p.start(g, zoom, cx);
                            }
                        })
                        .ok();
                    }));
                    return;
                }
            }
            let error = EngineError::Page("Could not decode the captured page image".into());
            self.fail(
                error.say(crate::lang::current()),
                error.to_string(),
                false,
                cx,
            );
            return;
        }
        let wanted = {
            let Some(r) = self
                .current
                .as_ref()
                .filter(|r| r.tiles.generation == generation)
            else {
                // A decode for a render that is gone was never painted, so it
                // was never in an atlas: dropping the Arc frees it.
                return;
            };
            let plan = self.residency(r);
            !plan.drop.contains(&top)
        };
        let Some(r) = self.current.as_mut() else {
            return;
        };
        r.tiles.decoding.remove(&top);
        match image {
            Some(image) if wanted && !r.tiles.gpu.contains_key(&top) => {
                if self.timing.first_decode.is_none() {
                    self.timing.first_decode = Some(self.timing.elapsed());
                }
                r.tiles.gpu.insert(top, image);
            }
            _ => {}
        }
        self.plan(cx);
        cx.notify();
    }

    fn covers_view(&self) -> bool {
        let Some(r) = self.current.as_ref() else {
            return false;
        };
        let visible = self.visible_tops(r);
        !visible.is_empty() && visible.iter().all(|t| r.tiles.gpu.contains_key(t))
    }

    /// Logical px per CSS px for a render: the zoom when it was laid out at
    /// this view's width and zoom, else the stretch until the re-render lands.
    /// See [`px_per_css`].
    fn stretch(&self, r: &Rendered) -> f32 {
        let Some(m) = self.view else { return 1.0 };
        px_per_css(
            f32::from(m.size.width),
            self.zoom,
            r.layout.geometry.css_width,
            r.zoom,
        )
    }

    fn max_scroll_css(&self) -> f32 {
        let (Some(r), Some(m)) = (self.current.as_ref(), self.view) else {
            return 0.0;
        };
        let view_css = f32::from(m.size.height) / self.stretch(r);
        (r.layout.height_css - view_css).max(0.0)
    }

    fn clamp_scroll(&mut self) {
        self.scroll_css = self.scroll_css.clamp(0.0, self.max_scroll_css());
    }

    pub fn wheel(&mut self, delta: ScrollDelta, cx: &mut Context<DocumentView>) {
        let dy = f32::from(delta.pixel_delta(px(LINE)).y);
        // The note box sits over everything, the page's own dialog too.
        if let Some(moved) = self.notes.as_mut().and_then(|l| l.wheel_box(dy)) {
            if moved {
                cx.notify();
            }
            return;
        }
        let room = self.dialog_room();
        if let Some(d) = self.dialog.as_mut() {
            d.scroll = (d.scroll - dy).clamp(0.0, room);
            cx.notify();
            return;
        }
        // Over the open list the wheel moves the list, a row a notch, and
        // never the page beneath it.
        if let Some(l) = self.reading_list.filter(|l| {
            self.reading_open
                && self
                    .pointer
                    .is_some_and(|at| Self::list_bounds(*l).contains(&at))
        }) {
            let targets = self
                .current
                .as_ref()
                .and_then(|r| r.layout.reading_layout.as_ref())
                .map_or(0, |layout| layout.targets.len());
            let next = if dy < 0.0 {
                l.start.saturating_add(1)
            } else {
                l.start.saturating_sub(1)
            };
            self.reading_offset = Some(next.min(targets.saturating_sub(l.rows)));
            cx.notify();
            return;
        }
        let stretch = self
            .current
            .as_ref()
            .map(|r| self.stretch(r))
            .unwrap_or(1.0);
        self.scroll_css -= dy / stretch;
        self.clamp_scroll();
        self.plan(cx);
        // The page moved under a still pointer: it may be on another hover
        // mark now, or off the one it was on. A patch stays with its mark.
        self.hover_through(cx);
        cx.notify();
    }

    /// Scroll so a page CSS offset is at the top of the view.
    fn scroll_to(&mut self, top_css: f32, cx: &mut Context<DocumentView>) {
        self.scroll_css = top_css;
        self.clamp_scroll();
        self.plan(cx);
        cx.notify();
    }

    fn map_for(&self, r: &Rendered) -> Option<PageToView> {
        let m = self.view?;
        let stretch = self.stretch(r);
        Some(PageToView {
            origin: point(px(0.), px(0.)),
            px_per_css: stretch,
            scroll: px(self.scroll_css * stretch),
            clip: Bounds {
                origin: point(px(0.), px(0.)),
                size: m.size,
            },
        })
    }

    /// The marks the notes layer draws on the page itself: none while one of
    /// the brief's own dialogs covers it.
    fn page_marks(&self) -> Vec<Mark> {
        if self.old.is_some() && !self.covers_view() {
            return Vec::new();
        }
        let (Some(layer), Some(r)) = (self.notes.as_ref(), self.current.as_ref()) else {
            return Vec::new();
        };
        match (self.dialog.is_some(), self.map_for(r)) {
            (false, Some(map)) => layer.marks(&r.layout.anchors, &map, self.pointer),
            _ => Vec::new(),
        }
    }

    /// The open dialog's anchors, relative to its picture, and the mapping
    /// its picture is drawn through.
    fn dialog_anchors(&self) -> Option<(&[Anchor], PageToView)> {
        let (frame, per_css) = self.dialog_frame()?;
        let render = self.dialog.as_ref()?.render.as_ref()?;
        Some((
            &render.anchors,
            PageToView {
                origin: frame.origin,
                px_per_css: per_css,
                scroll: px(0.),
                clip: frame,
            },
        ))
    }

    /// The marks on the open dialog's own anchors, drawn over its picture.
    fn dialog_marks(&self) -> Vec<Mark> {
        let (Some(layer), Some((anchors, map))) = (self.notes.as_ref(), self.dialog_anchors())
        else {
            return Vec::new();
        };
        layer.marks(anchors, &map, self.pointer)
    }

    /// Which anchors the pointer lights, on the dialog when one is open.
    fn lit(&self) -> Vec<String> {
        if self.dialog.is_some() {
            return self
                .dialog_anchors()
                .map(|(a, map)| NotesLayer::lit(a, &map, self.pointer))
                .unwrap_or_default();
        }
        match self
            .current
            .as_ref()
            .and_then(|r| Some((r, self.map_for(r)?)))
        {
            Some((r, map)) => NotesLayer::lit(&r.layout.anchors, &map, self.pointer),
            None => Vec::new(),
        }
    }

    /// The pointer moved over the view, or left it. Repaints only when that
    /// changes which note buttons show, opens or shuts the sections list, or
    /// moves onto another pip or row of it.
    pub fn hover(&mut self, at: Option<Point<Pixels>>, cx: &mut Context<DocumentView>) {
        if self.pointer == at {
            return;
        }
        let before = self.lit();
        let entered = self.pointer.is_some() != at.is_some();
        self.pointer = at;
        let (open, hot) = self.reading_pointer(at);
        let sections = open != self.reading_open || hot != self.reading_hot;
        if self.reading_open && !open {
            // Shut, the list forgets where the wheel left it.
            self.reading_offset = None;
        }
        self.reading_open = open;
        self.reading_hot = hot;
        // Coming onto the page or leaving it changes what Alt shows.
        let revealing = self.notes.as_ref().is_some_and(NotesLayer::revealing);
        if self.lit() != before || (entered && revealing) || sections {
            cx.notify();
        }
        self.hover_through(cx);
        if at.is_some() && !self.prefetch_ok {
            self.prefetch_ok = true;
            self.warm(cx);
            self.prefetch_next(cx);
        }
    }

    /// The notes, for the control socket: what the bar says and the map.
    /// `None` until the page has been laid out.
    pub fn notes_report(&self) -> Option<serde_json::Value> {
        let layer = self.notes.as_ref()?;
        let r = self.current.as_ref()?;
        let mut report = layer.report(&r.layout.anchors);
        // Who the bar's ↪ would send to, as the button says it: a script can
        // check the button is drawn beside an agent and absent otherwise
        // without anybody pressing it.
        report["send_to"] = serde_json::json!(layer
            .send_button(&r.layout.anchors, self.beside.as_deref())
            .map(|(label, _)| label));
        report["reading"] = serde_json::json!({
            "active": self.exposure_on,
            "session": self.exposure_clock.as_ref().and_then(|c| c.checkpoint()),
            "saved": self.exposure_record,
            "saving": self.exposure_saving,
            "pending_error": self.exposure_error,
            "rail_targets": self.reading_zones.len(),
            "rail_pips": self.reading_pips,
            "rail_open": self.reading_open
        });
        Some(report)
    }

    /// Save the waiting edits into the file.
    ///
    /// Commit before returning from submission, so closing the document cannot
    /// cancel a queued write. Browser read-back remains off the main thread.
    /// Read the
    /// file fresh; refuse if its layout changed since the page was drawn;
    /// apply the edits to the islands it holds now, never to a map kept in
    /// memory; check in memory that only the notes regions moved; commit —
    /// the backup ring, a temporary file, a rename, the bytes on disk read
    /// back and compared; then open the written file in a fresh page and
    /// check that a browser shows a note and a stamp exactly where they were
    /// written. Every refusal is said in the bar, and the edits wait.
    pub fn save(&mut self, cx: &mut Context<DocumentView>) {
        let (Some(layer), Some(r)) = (self.notes.as_mut(), self.current.as_ref()) else {
            return;
        };
        if layer.can_save_in(crate::lang::Lang::En).is_err() {
            let why = Words::said(|l| layer.can_save_in(l).err().unwrap_or_default());
            layer.say(Said::Refused(why));
            cx.notify();
            return;
        }
        let engine = match &self.engine {
            Ok(e) => e.clone(),
            Err(u) => {
                layer.say(Said::Refused(Words::said(|l| u.reason_in(l))));
                cx.notify();
                return;
            }
        };
        // A previous read-back must not overwrite this submission's result,
        // including a failed write. Dropping its UI task cancels confirmation;
        // the previous disk commit has already completed.
        self.saving = None;
        let edits = layer.begin_save();
        let label = layer.label().to_string();
        let concurs = r.layout.capability.concur == ConcurSupport::Supported;
        let anchors: Vec<(String, String)> = r
            .layout
            .anchors
            .iter()
            .map(|a| (a.nid.clone(), a.title.clone()))
            .collect();
        let drawn: Vec<(String, Option<RectCss>)> = r
            .layout
            .anchors
            .iter()
            .map(|a| (a.nid.clone(), a.rect))
            .collect();
        let (rendered, geometry) = (r.layout.rendered, r.layout.geometry);
        let path = self.path.clone();
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let made = edits.len();
        // This is the durability boundary of Submit: no Task owned by the
        // view may be the only thing keeping a submitted comment alive.
        let (plan, written) = match write_notes(&path, &edits, &anchors, &label, concurs, rendered)
        {
            Ok(w) => w,
            Err(why) => {
                layer.refused(why);
                cx.notify();
                return;
            }
        };
        let picks = plan.notes.pick_hash();
        let repaint = picks != layer.saved_pick_hash() || picks != rendered.picks;
        layer.saved(made, plan.notes.clone(), plan.concurs.clone(), &file);
        self.saves += 1;
        cx.notify();
        if repaint {
            if self.hold_redraw {
                self.redraw_waiting = true;
            } else if let Some((g, zoom)) = self.asked {
                self.start(g, zoom, cx);
            }
        }
        self.saving = Some(cx.spawn(async move |this, cx| {
            this.update(cx, |view, _| {
                view.own_write = Some(super::FileStamp {
                    mtime: written.mtime,
                    len: written.len,
                });
            })
            .ok();
            let back = cx
                .background_spawn({
                    let path = path.clone();
                    async move { engine.read_back(&path, geometry) }
                })
                .await;
            this.update(cx, |view, cx| {
                let Some(p) = page_of(view) else { return };
                let backup = written.backup.display().to_string();
                let verdict = match &back {
                    Ok(layout) => notes::confirm(&plan, &layout.anchors).map_err(|why| {
                        Words::said(|l| {
                            crate::lang::fill(
                                l.strings().parts.notes_saved_unconfirmed,
                                &[("file", &file), ("why", &why), ("backup", &backup)],
                            )
                        })
                    }),
                    Err(e) => Err(Words::said(|l| {
                        crate::lang::fill(
                            l.strings().parts.notes_saved_unchecked,
                            &[("file", &file), ("error", &e.say(l)), ("backup", &backup)],
                        )
                    })),
                };
                if let Some(l) = p.notes.as_mut() {
                    match verdict {
                        Ok(()) => l.confirmed(&file),
                        Err(why) => l.unconfirmed(why),
                    }
                }
                // Least-confident decision 2, checked on every save: a note
                // is data, not layout, so the written file lays out as the
                // one on screen. If it ever does not, the render on screen
                // and in the cache is stale, and both are made again.
                if let Ok(layout) = &back {
                    let moved = moved_anchors(&drawn, &layout.anchors);
                    if !moved.is_empty() {
                        if debug() {
                            eprintln!("[doc] a saved note moved anchors: {moved:?}");
                        }
                        p.redraw_from_scratch(cx);
                    }
                }
                if let Some(t) = p.saving.take() {
                    t.detach();
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Forget this render in the cache and draw the page again.
    fn redraw_from_scratch(&mut self, cx: &mut Context<DocumentView>) {
        if let Some(key) = self.key {
            let root = cache::root();
            cx.background_spawn(async move { cache::forget(&root, key) })
                .detach();
        }
        if let Some((g, zoom)) = self.asked {
            self.start(g, zoom, cx);
        }
    }

    /// The file changed on disk, and not by this view. Only its notes
    /// changed, so ordinary comments rebase in place. Changed picks or authored
    /// content need fresh pixels, with waiting edits carried into the new view.
    pub fn changed_on_disk(&mut self, cx: &mut Context<DocumentView>) {
        // The commit finished before submission returned. A pending browser
        // confirmation must not hide an agent's subsequent edit to the body.
        let Some((g, zoom)) = self.asked else {
            return;
        };
        // Nothing drawn yet: the first drawing failed, or is being made from
        // the bytes that just changed.
        let Some(r) = self.current.as_ref() else {
            self.start(g, zoom, cx);
            return;
        };
        let (rendered, tagged) = (r.layout.rendered, r.layout.capability.tagged);
        let path = self.path.clone();
        let saves = self.saves;
        self.rereading = Some(cx.spawn(async move |this, cx| {
            let got = cx
                .background_spawn(async move { std::fs::read(&path).map(|b| read_layout(&b)) })
                .await;
            this.update(cx, |view, cx| {
                let Some(p) = page_of(view) else { return };
                if let Some(t) = p.rereading.take() {
                    t.detach();
                }
                // A note was added or deleted while the file was being read:
                // shown as it was read, the page would take that back.
                if p.saves != saves {
                    p.changed_on_disk(cx);
                    return;
                }
                match got {
                    Ok((hash, read))
                        if hash == rendered
                            && p.notes.as_ref().and_then(NotesLayer::saved_pick_hash)
                                == hash.picks =>
                    {
                        let path = p.path.clone();
                        if let Some(l) = p.notes.as_mut() {
                            l.rebase(read, tagged, &path);
                        }
                        p.save_waiting(cx);
                    }
                    Ok(_) => p.start(g, zoom, cx),
                    Err(_) => {
                        if let Some(l) = p.notes.as_mut() {
                            l.set_gone(true);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// The file went missing, or came back.
    pub fn gone(&mut self, gone: bool, cx: &mut Context<DocumentView>) {
        if let Some(l) = self.notes.as_mut() {
            l.set_gone(gone);
        }
        cx.notify();
    }

    /// A notes command from the control socket: the note box's and the
    /// bar's gestures, for a caller with no pointer.
    pub fn notes_command(
        &mut self,
        cmd: super::NotesCommand,
        cx: &mut Context<DocumentView>,
    ) -> Result<(), String> {
        use super::NotesCommand;
        let (Some(layer), Some(r)) = (self.notes.as_mut(), self.current.as_ref()) else {
            return Err("the document is not a laid-out HTML page yet".into());
        };
        let anchor = |nid: &str| r.layout.anchors.iter().find(|a| a.nid == nid);
        let now = SystemTime::now();
        match cmd {
            NotesCommand::Save => {
                layer.can_save()?;
                self.save(cx);
                return Ok(());
            }
            NotesCommand::Add { nid, text } => {
                layer.can_edit()?;
                let a = anchor(&nid).ok_or(format!("There is no anchor [{nid}] on this page."))?;
                let text = text.trim().to_string();
                if text.is_empty() {
                    return Err("A note needs some words.".into());
                }
                layer.add_note(nid, a.title.clone(), text, notes::utc_minute(now));
            }
            NotesCommand::Delete { nid, text } => {
                layer.can_edit()?;
                layer.holds_note(&nid, &text)?;
                layer.delete_note(nid, text, None);
            }
            NotesCommand::Concur { nid } => {
                let takes = anchor(&nid).is_some_and(|a| a.concur_zone.is_some());
                if !takes {
                    return Err(format!(
                        "[{nid}] is not a decision that takes a CONCUR stamp."
                    ));
                }
                layer.toggle_concur(&nid, now)?;
            }
        }
        self.save(cx);
        cx.notify();
        Ok(())
    }

    /// Whether the note box holds a draft being written: while it does,
    /// every key is the view's.
    pub fn has_caret(&self) -> bool {
        self.notes.as_ref().is_some_and(NotesLayer::has_caret)
    }

    /// A reading key's ask of the notes ([`super::ReadAct`]): the selection
    /// moves and is scrolled into sight, Enter opens the note box on it, `c`
    /// stamps it through the same edit the control socket makes, and `y`
    /// copies the map. Answers whether anything changed.
    pub fn read_act(&mut self, act: super::ReadAct, cx: &mut Context<DocumentView>) -> bool {
        use super::ReadAct;
        if self.old.is_some() && !self.covers_view() {
            return false;
        }
        let Some(r) = self.current.as_ref() else {
            return false;
        };
        let map = self.map_for(r);
        let Some(layer) = self.notes.as_mut() else {
            return false;
        };
        let anchors = &r.layout.anchors;
        let (scroll_to, concur) = match act {
            ReadAct::Pick(how) => {
                let Some(map) = map else {
                    return false;
                };
                let top = f32::from(map.scroll) / map.px_per_css;
                let bottom = top + f32::from(map.clip.size.height) / map.px_per_css;
                let Some(rect) = layer.select(anchors, how, (top, bottom)) else {
                    return false;
                };
                (
                    notes_ui::into_view(rect, &map).map(|y| y / map.px_per_css),
                    None,
                )
            }
            ReadAct::Note => return layer.open_selected(anchors),
            ReadAct::Unselect => return layer.unselect(),
            ReadAct::CopyMap => {
                layer.copy_map(anchors, cx);
                return true;
            }
            ReadAct::Concur => {
                let Some(a) = layer.selected(anchors).filter(|a| a.concur_zone.is_some()) else {
                    return false;
                };
                (None, Some(a.nid.clone()))
            }
        };
        if let Some(nid) = concur {
            return self
                .notes_command(super::NotesCommand::Concur { nid }, cx)
                .is_ok();
        }
        if let Some(css) = scroll_to {
            self.scroll_to(css, cx);
        }
        true
    }

    /// A paste into the note being written: see [`NotesLayer::paste`]. Words
    /// wait in the draft like typed ones, so nothing is saved here; a picture
    /// is kept at once, in TD's folder, never in the brief.
    pub fn paste(&mut self, pasted: notes_ui::Pasted, cx: &mut Context<DocumentView>) -> bool {
        let Some(layer) = self.notes.as_mut() else {
            return false;
        };
        let took = match layer.paste(pasted, SystemTime::now()) {
            Pasting::Pass => false,
            Pasting::Took => true,
            Pasting::Attach(a) => {
                super::attach_picture::<PageDoc>(a, cx, |p| p.notes.as_mut());
                true
            }
        };
        if took {
            cx.notify();
        }
        took
    }

    /// Whether the notes bar draws ↪: the brief takes notes and the pane has
    /// said who it sits beside.
    pub fn sends(&self) -> bool {
        self.notes.is_some() && self.beside.is_some()
    }

    /// A key the view was handed. The note box takes every key while it is
    /// open; otherwise ctrl+shift+enter is ↪, the same send as a press on the
    /// bar's button, and Escape puts away one of the brief's own dialogs, and,
    /// in a floating square that the next Escape would close, keeps it open
    /// once to say that edits are unsaved.
    pub fn key(
        &mut self,
        ks: &gpui::Keystroke,
        floating: bool,
        cx: &mut Context<DocumentView>,
    ) -> bool {
        if let Some(layer) = self.notes.as_mut() {
            let before = layer.unsaved();
            if layer.key(ks, SystemTime::now()) {
                if layer.unsaved() != before {
                    self.save(cx);
                }
                cx.notify();
                return true;
            }
        }
        let m = &ks.modifiers;
        if crate::keylayer::send_chord(&ks.key, m.control, m.shift, m.alt) {
            if let Some(notes) = self.send_by_key() {
                cx.emit(notes);
            }
            return true;
        }
        if ks.key != "escape" {
            return false;
        }
        if self.escape(cx) {
            return true;
        }
        // Nothing open over the page: Escape would close the document, and
        // with it every edit not yet saved.
        floating && self.guard_close(cx)
    }

    /// ↪ by its chord: sends the map without writing the document.
    fn send_by_key(&self) -> Option<super::SendNotes> {
        self.beside.as_ref()?;
        let anchors = &self.current.as_ref()?.layout.anchors;
        let sending = self.notes.as_ref()?.send(anchors)?;
        Some(super::SendNotes {
            map: sending.map,
            unsaved: sending.unsaved,
            pictures: sending.pictures,
        })
    }

    /// Keep the document open once if closing it would lose edits not yet
    /// saved, and say so. See [`NotesLayer::guard_close`].
    pub fn guard_close(&mut self, cx: &mut Context<DocumentView>) -> bool {
        if self.notes.as_mut().is_some_and(NotesLayer::guard_close) {
            cx.notify();
            return true;
        }
        false
    }

    /// Escape puts away the note box first, then one of the brief's own
    /// dialogs, and nothing else here.
    pub fn escape(&mut self, cx: &mut Context<DocumentView>) -> bool {
        if self.notes.as_mut().is_some_and(NotesLayer::escape) {
            cx.notify();
            return true;
        }
        match self.dialog.take() {
            Some(d) => {
                give_back(d.image.into_iter().collect(), cx);
                cx.notify();
                true
            }
            None => false,
        }
    }

    /// A press, flat and relative to the view's top-left. `origin` is where
    /// the view was last painted, in window pixels: the notes bar and the
    /// note box were laid out by gpui and recorded there.
    ///
    /// In the order they are drawn, top first: the note box, which takes
    /// every press while it is open; the bar; a note button or concur space;
    /// then the brief's own dialog, buttons and links.
    pub fn press(
        &mut self,
        at: Point<Pixels>,
        origin: Option<Point<Pixels>>,
        cx: &mut Context<DocumentView>,
    ) -> Pressed {
        if let (Some(layer), Some(origin), Some(r)) =
            (self.notes.as_mut(), origin, self.current.as_ref())
        {
            let beside = self.beside.is_some();
            match layer.press(
                origin + at,
                &r.layout.anchors,
                SystemTime::now(),
                beside,
                cx,
            ) {
                LayerPress::Edited => {
                    self.save(cx);
                    cx.notify();
                    return Pressed::Took;
                }
                LayerPress::Took => {
                    cx.notify();
                    return Pressed::Took;
                }
                LayerPress::Send(sending) => {
                    return Pressed::Send(super::SendNotes {
                        map: sending.map,
                        unsaved: sending.unsaved,
                        pictures: sending.pictures,
                    });
                }
                LayerPress::Unattach(u) => {
                    super::unattach_picture::<PageDoc>(u, cx, |p| p.notes.as_mut());
                    cx.notify();
                    return Pressed::Took;
                }
                LayerPress::Pass => {}
            }
        }
        if self.old.is_some() && self.dialog.is_none() && !self.covers_view() {
            return Pressed::Took;
        }
        if self.dialog.is_none() {
            if let Some((_, anchor)) = self
                .reading_zones
                .iter()
                .find(|(bounds, _)| bounds.contains(&at))
            {
                let anchor = anchor.clone();
                self.show_fragment(anchor, cx);
                return Pressed::Took;
            }
            // The list's own ground is the list's: a press between its rows
            // does not fall through to a note button under it.
            if self
                .reading_list
                .is_some_and(|l| Self::list_bounds(l).contains(&at))
            {
                return Pressed::Took;
            }
        }
        let marks = match self.dialog.is_some() {
            true => self.dialog_marks(),
            false => self.page_marks(),
        };
        match notes_ui::hit(&marks, at) {
            Some(MarkHit::Open { nid, title }) => {
                if let Some(layer) = self.notes.as_mut() {
                    layer.open(nid, title);
                }
                cx.notify();
                return Pressed::Took;
            }
            // A stamp put down, or peeled off; saved with the notes.
            Some(MarkHit::Concur(nid)) => {
                if let Some(layer) = self.notes.as_mut() {
                    // English at its source, so the bar and the report
                    // carry the same sentence.
                    if let Err(why) = layer.toggle_concur(&nid, SystemTime::now()) {
                        layer.say(Said::Refused(Words::as_is(why)));
                    }
                }
                if self.notes.as_ref().is_some_and(|l| l.can_save().is_ok()) {
                    self.save(cx);
                }
                cx.notify();
                return Pressed::Took;
            }
            None => {}
        }
        if self.dialog.is_some() {
            return self.press_dialog(at, cx);
        }
        let Some(r) = self.current.as_ref() else {
            return Pressed::Nothing;
        };
        let Some(map) = self.map_for(r) else {
            return Pressed::Nothing;
        };
        let videos = r.layout.videos.as_deref().unwrap_or_default();
        if let Some(src) = video_at(videos, &map, at) {
            return self.play(&src);
        }
        // A control the page's own script answers: a button, an expandable
        // section, a tab. Asked after everything the reader answers itself.
        let control = self.on_rect(at, |l| l.controls.as_deref());
        match (
            hit_at(
                &r.layout.anchors,
                &r.layout.openers,
                &r.layout.links,
                &[],
                &map,
                at,
            ),
            control,
        ) {
            (Some(PageHit::Opener(id)), _) => {
                self.open_dialog(id, cx);
                Pressed::Took
            }
            (Some(PageHit::Link(l)), _) => self.follow(&l, cx),
            (Some(PageHit::Choice { nid, title, option }), _) => self.pick(nid, title, &option, cx),
            (Some(PageHit::Closer), _) => Pressed::Nothing,
            (None, Some((_, (x, y)))) => {
                self.hover_on = None;
                cx.notify();
                self.clock = Some((std::time::Instant::now(), "press"));
                self.hand(PageInput::Press { x, y }, None, cx);
                Pressed::Took
            }
            // Nothing under the press but a video that names no file: say
            // so in the bar, where a refused save says why.
            (None, None) => {
                let why = unplayable_at(videos, &map, at, crate::lang::Lang::En).map(|_| {
                    Words::said(|l| unplayable_at(videos, &map, at, l).unwrap_or_default())
                });
                match (why, self.notes.as_mut()) {
                    (Some(why), Some(layer)) => {
                        layer.say(Said::Refused(why));
                        cx.notify();
                        Pressed::Took
                    }
                    _ => Pressed::Nothing,
                }
            }
        }
    }

    fn pick(
        &mut self,
        nid: String,
        title: String,
        option: &super::engine::ChoiceOption,
        cx: &mut Context<DocumentView>,
    ) -> Pressed {
        let Some(layer) = self.notes.as_mut() else {
            return Pressed::Nothing;
        };
        match layer.pick(nid.clone(), title, option, SystemTime::now()) {
            Ok(()) => {
                let now = layer.picked(&nid);
                self.clock = Some((std::time::Instant::now(), "pick"));
                self.hold_redraw = false;
                if self.pick_from_ahead(&nid, &now, cx) {
                    self.timed("pick drawn, photographed ahead");
                    self.keep_pick(nid, now, cx);
                } else {
                    self.hold_redraw = self.show_pick(nid, now, cx);
                }
                self.save(cx);
            }
            Err(why) => layer.say(Said::Refused(Words::as_is(why))),
        }
        cx.notify();
        Pressed::Took
    }

    /// Draw a pick at once: the kept page shows it as the brief's own script
    /// would, the choice is photographed, and the picture is laid over the
    /// bands until the brief drawn again from the saved file is in. Measured
    /// on 2026-12-10: the redraw alone took about 750 ms to show a pick.
    /// Answers whether a picture is on its way.
    fn show_pick(
        &mut self,
        nid: String,
        option: Option<String>,
        cx: &mut Context<DocumentView>,
    ) -> bool {
        self.pick_seq = self.pick_seq.wrapping_add(1);
        let (Some((page, generation)), Ok(engine), Some(r)) =
            (self.touch, self.engine.clone(), self.current.as_ref())
        else {
            return false;
        };
        if self.touched || !engine.interactive() {
            // A pressed page is not the file's: the redraw shows the pick.
            return false;
        }
        // However long the picture takes, the redraw waits no longer than this.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PICK_FIRST).await;
            this.update(cx, |view, cx| {
                if let Some(p) = page_of(view) {
                    p.release_redraw(cx);
                }
            })
            .ok();
        })
        .detach();
        let (seq, at) = (self.pick_seq, self.starts);
        let cards = choice_cards(r, &nid);
        let key: PickKey = (nid.clone(), option.clone());
        let svg = cx.svg_renderer();
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_spawn(async move {
                    let patch = engine
                        .show_pick(page, generation, &nid, option.as_deref())
                        .ok()??;
                    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, patch.png)
                        .to_image_data(svg)
                        .ok()?;
                    Some((patch.rect, image))
                })
                .await;
            this.update(cx, |view, cx| {
                let Some(p) = page_of(view) else { return };
                let (Some((rect, image)), Some(cards)) = (got, cards) else {
                    p.release_redraw(cx);
                    return;
                };
                let nid = key.0.clone();
                p.store_pick(key.clone(), cards, Some((rect, image)), cx);
                if seq == p.pick_seq {
                    p.picks_on.insert(nid, (key.1, at));
                    p.timed("pick drawn");
                    cx.notify();
                }
                p.release_redraw(cx);
            })
            .ok();
        })
        .detach();
        true
    }

    /// The pick's picture is drawn, or took too long: the brief is drawn
    /// again from the saved file now, if a save asked for it.
    fn release_redraw(&mut self, cx: &mut Context<DocumentView>) {
        self.hold_redraw = false;
        if std::mem::take(&mut self.redraw_waiting) {
            if let Some((g, zoom)) = self.asked {
                self.start(g, zoom, cx);
            }
        }
    }

    /// Draw a pick from a picture taken ahead, if one fits the layout on
    /// screen. Answers whether it did.
    fn pick_from_ahead(
        &mut self,
        nid: &str,
        option: &Option<String>,
        cx: &mut Context<DocumentView>,
    ) -> bool {
        if self.touched {
            return false;
        }
        let Some(r) = self.current.as_ref() else {
            return false;
        };
        let cards = choice_cards(r, nid);
        let key: PickKey = (nid.to_string(), option.clone());
        let fits = self
            .picks_ahead
            .get(&key)
            .is_some_and(|p| p.shot.is_some() && Some(&p.cards) == cards.as_ref());
        if fits {
            self.pick_seq = self.pick_seq.wrapping_add(1);
            self.picks_on
                .insert(nid.to_string(), (option.clone(), self.starts));
            cx.notify();
        }
        fits
    }

    /// Put a pick drawn from memory on the page kept for presses too, so a
    /// press photographed from that page before the redraw shows it.
    fn keep_pick(&self, nid: String, option: Option<String>, cx: &mut Context<DocumentView>) {
        let (Some((page, generation)), Ok(engine)) = (self.touch, self.engine.clone()) else {
            return;
        };
        cx.background_spawn(async move {
            let _ = engine.set_pick(page, generation, &nid, option.as_deref());
        })
        .detach();
    }

    /// Keep a choice's picture, giving back the one it replaces unless the
    /// same picture is still in use.
    fn store_pick(
        &mut self,
        key: PickKey,
        cards: Vec<Option<RectCss>>,
        shot: Option<(RectCss, Arc<RenderImage>)>,
        cx: &mut Context<DocumentView>,
    ) {
        if let Some(old) = self.picks_ahead.insert(key, PickShot { cards, shot }) {
            give_back(old.shot.map(|(_, i)| i).into_iter().collect(), cx);
        }
    }

    /// Photograph the next outcome of the nearest choice not yet taken, on
    /// the page kept for presses. Answers whether it started one.
    fn prefetch_pick(&mut self, cx: &mut Context<DocumentView>) -> bool {
        let (Some((page, generation)), Ok(engine), Some(r)) =
            (self.touch, self.engine.clone(), self.current.as_ref())
        else {
            return false;
        };
        if self.touched {
            return false;
        }
        let Some((top_dev, h_dev)) = self.view_dev(r) else {
            return false;
        };
        let scale = r.layout.geometry.scale.max(0.01);
        let (top, h) = (top_dev as f32 / scale, h_dev as f32 / scale);
        let middle = top + h / 2.0;
        let near = |y: f32, hh: f32| (y + hh / 2.0 - middle).abs();
        // Each choice in reach, nearest first, with its outcomes not yet taken.
        let mut next: Option<(f32, PickKey, Vec<Option<RectCss>>)> = None;
        for a in &r.layout.anchors {
            let Some(options) = a.choices.as_ref() else {
                continue;
            };
            let rects: Vec<RectCss> = options.iter().filter_map(|o| o.rect).collect();
            let (Some(y0), Some(y1)) = (
                rects.iter().map(|m| m.y).reduce(f32::min),
                rects.iter().map(|m| m.y + m.h).reduce(f32::max),
            ) else {
                continue;
            };
            if y1 < top - h || y0 > top + 3.0 * h {
                continue;
            }
            let d = near(y0, y1 - y0);
            if next.as_ref().is_some_and(|(best, ..)| *best <= d) {
                continue;
            }
            let cards: Vec<Option<RectCss>> = options.iter().map(|o| o.rect).collect();
            let outcomes =
                std::iter::once(None).chain(options.iter().map(|o| Some(o.name.clone())));
            for option in outcomes {
                let key: PickKey = (a.nid.clone(), option);
                let done = self.picks_ahead.get(&key).is_some_and(|p| p.cards == cards);
                if !done {
                    next = Some((d, key, cards.clone()));
                    break;
                }
            }
        }
        let Some((d, key, cards)) = next else {
            return false;
        };
        let held = self
            .picks_ahead
            .values()
            .filter(|p| p.shot.is_some())
            .count();
        if held >= PICKS_KEPT {
            let on: std::collections::HashSet<PickKey> = self
                .picks_on
                .iter()
                .map(|(n, (o, _))| (n.clone(), o.clone()))
                .collect();
            let far = self
                .picks_ahead
                .iter()
                .filter(|(k, p)| p.shot.is_some() && !on.contains(*k))
                .map(|(k, p)| {
                    let m = p.shot.as_ref().map(|(m, _)| *m).unwrap_or(RectCss {
                        x: 0.0,
                        y: 0.0,
                        w: 0.0,
                        h: 0.0,
                    });
                    (k.clone(), near(m.y, m.h))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1));
            match far {
                Some((gone, fd)) if fd > d => {
                    if let Some(old) = self.picks_ahead.remove(&gone) {
                        give_back(old.shot.map(|(_, i)| i).into_iter().collect(), cx);
                    }
                }
                _ => return false,
            }
        }
        self.shooting = true;
        let svg = cx.svg_renderer();
        cx.spawn(async move |this, cx| {
            let (nid, option) = key.clone();
            let got = cx
                .background_spawn(async move {
                    match engine.show_pick(page, generation, &nid, option.as_deref()) {
                        Ok(Some(patch)) => {
                            let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, patch.png)
                                .to_image_data(svg)
                                .ok()?;
                            Some(Some((patch.rect, image)))
                        }
                        Ok(None) => Some(None),
                        // The page went or changed: asked again when it is back.
                        Err(_) => None,
                    }
                })
                .await;
            this.update(cx, |view, cx| {
                let Some(p) = page_of(view) else { return };
                p.shooting = false;
                let Some(shot) = got else { return };
                p.store_pick(key, cards, shot, cx);
                p.prefetch_next(cx);
            })
            .ok();
        })
        .detach();
        true
    }

    /// A pick drawn over the brief goes once a render started after it has
    /// drawn every band beneath it, so the redraw never shows an older pick.
    fn retire_picks(&mut self) {
        let Some(r) = self.current.as_ref() else {
            return;
        };
        let scale = r.layout.geometry.scale.max(0.01);
        let covered = |m: &RectCss| {
            let (y0, y1) = ((m.y * scale) as u32, ((m.y + m.h) * scale).ceil() as u32);
            r.tiles
                .bands
                .iter()
                .filter(|b| b.top_dev < y1 && b.top_dev + b.height_dev > y0)
                .all(|b| {
                    r.tiles.png.contains_key(&b.top_dev) || r.tiles.gpu.contains_key(&b.top_dev)
                })
        };
        let shown = self.shown_start;
        let ahead = &self.picks_ahead;
        self.picks_on.retain(|nid, (option, at)| {
            let rect = ahead
                .get(&(nid.clone(), option.clone()))
                .and_then(|p| p.shot.as_ref().map(|(m, _)| *m));
            match rect {
                None => false,
                Some(m) => *at >= shown || !covered(&m),
            }
        });
    }

    /// A video on the page was pressed: its file goes to the pane, as a
    /// link's does, and the pane opens it as a clip over this page. A web
    /// address goes the way any web link on a page goes.
    fn play(&self, src: &str) -> Pressed {
        let dir = self.path.parent().unwrap_or(Path::new("/"));
        match resolve_link(dir, src) {
            LinkTarget::Fragment(_) => Pressed::Took,
            LinkTarget::File { path, .. } => Pressed::Follow(FollowLink {
                target: path.to_string_lossy().into_owned(),
                fragment: None,
            }),
            LinkTarget::Url(url) => Pressed::Follow(FollowLink {
                target: url,
                fragment: None,
            }),
        }
    }

    fn follow(&mut self, link: &Link, cx: &mut Context<DocumentView>) -> Pressed {
        if let Some(top) = link.fragment_top_css {
            if let Some(d) = self.dialog.take() {
                give_back(d.image.into_iter().collect(), cx);
            }
            self.scroll_to(top, cx);
            return Pressed::Took;
        }
        let dir = self.path.parent().unwrap_or(Path::new("/"));
        match resolve_link(dir, &link.href) {
            // A fragment naming nothing on this page goes nowhere, as in a browser.
            LinkTarget::Fragment(_) => Pressed::Took,
            LinkTarget::File { path, .. } if path == self.path => Pressed::Took,
            LinkTarget::File { path, fragment } => Pressed::Follow(FollowLink {
                target: path.to_string_lossy().into_owned(),
                fragment,
            }),
            LinkTarget::Url(url) => Pressed::Follow(FollowLink {
                target: url,
                fragment: None,
            }),
        }
    }

    /// Scroll to where a fragment lands, one a link from another document
    /// named: now, if the page has been laid out, else as soon as it is. A
    /// fragment naming nothing leaves the page where it is, as a browser does.
    pub fn show_fragment(&mut self, fragment: String, cx: &mut Context<DocumentView>) {
        let Some(r) = self.current.as_ref() else {
            self.pending_fragment = Some(fragment);
            return;
        };
        if let Some(top) = r.layout.fragment_top_css(&fragment) {
            if let Some(d) = self.dialog.take() {
                give_back(d.image.into_iter().collect(), cx);
            }
            self.scroll_to(top, cx);
        }
    }

    /// Scroll to a fraction of the page's height: now, if it has been laid
    /// out, else as soon as it is.
    pub fn restore_scroll(&mut self, top: f32, cx: &mut Context<DocumentView>) {
        let top = top.clamp(0.0, 1.0);
        match self.current.as_ref().map(|r| r.layout.height_css) {
            Some(height) => self.scroll_to(top * height, cx),
            None => self.pending_top = Some(top),
        }
    }

    /// Where the page is scrolled, as a fraction of its height. `None`
    /// before it has been laid out.
    pub fn scroll(&self) -> Option<DocScroll> {
        let r = self.current.as_ref()?;
        (r.layout.height_css > 0.0).then(|| DocScroll {
            top: (self.scroll_css / r.layout.height_css).clamp(0.0, 1.0),
        })
    }

    /// Which part of the page the view shows, in the page's CSS pixels.
    /// `None` before it has been laid out, and before the view is measured.
    pub fn reading(&self) -> Option<Reading> {
        let r = self.current.as_ref()?;
        let m = self.view?;
        let view_css = f32::from(m.size.height) / self.stretch(r);
        Reading::of(self.scroll_css, view_css, r.layout.height_css)
    }

    /// Where the open dialog's picture sits in the view, and logical px per
    /// dialog CSS px.
    fn dialog_frame(&self) -> Option<(Bounds<Pixels>, f32)> {
        let d = self.dialog.as_ref()?;
        let render = d.render.as_ref()?;
        let m = self.view?;
        let r = self.current.as_ref()?;
        let g = r.layout.geometry;
        let stretch = self.stretch(r);
        let (vw, vh) = (f32::from(m.size.width), f32::from(m.size.height));
        let mut per_css = stretch;
        let mut w = render.width_dev as f32 / g.scale * per_css;
        if w > vw && w > 0.0 {
            per_css *= vw / w;
            w = vw;
        }
        let h = render.height_dev as f32 / g.scale * per_css;
        // Tiles are snapped to whole device pixels against the view's origin.
        // Before the first paint has placed the view, there is nothing to snap
        // against, so they draw unsnapped for that one frame and the next
        // paint, which measures the origin, snaps them.
        let (off_x, off_y) = m.origin.map_or((0.0, 0.0), |o| {
            (
                snap_offset(o.x.into(), m.scale),
                snap_offset(o.y.into(), m.scale),
            )
        });
        let x = ((vw - w) / 2.0).max(0.0);
        let y = if h <= vh {
            (vh - h) / 2.0
        } else {
            -d.scroll.min(h - vh)
        };
        let x = (x * m.scale).round() / m.scale + off_x;
        let y = (y * m.scale).round() / m.scale + off_y;
        Some((
            Bounds {
                origin: point(px(x), px(y)),
                size: size(px(w), px(h)),
            },
            per_css,
        ))
    }

    /// How far the open dialog scrolls: nothing until it is drawn.
    fn dialog_room(&self) -> f32 {
        match (self.dialog_frame(), self.view) {
            (Some((frame, _)), Some(m)) => f32::from(frame.size.height - m.size.height).max(0.0),
            _ => 0.0,
        }
    }

    fn press_dialog(&mut self, at: Point<Pixels>, cx: &mut Context<DocumentView>) -> Pressed {
        let Some((frame, per_css)) = self.dialog_frame() else {
            // Still opening: a press anywhere puts it away.
            self.escape(cx);
            return Pressed::Took;
        };
        if !frame.contains(&at) {
            self.escape(cx);
            return Pressed::Took;
        }
        let Some(render) = self.dialog.as_ref().and_then(|d| d.render.clone()) else {
            return Pressed::Took;
        };
        let map = PageToView {
            origin: frame.origin,
            px_per_css: per_css,
            scroll: px(0.),
            clip: frame,
        };
        match hit_at(
            &render.anchors,
            &render.openers,
            &render.links,
            &render.closers,
            &map,
            at,
        ) {
            Some(PageHit::Closer) => {
                self.escape(cx);
                Pressed::Took
            }
            Some(PageHit::Opener(id)) => {
                self.open_dialog(id, cx);
                Pressed::Took
            }
            Some(PageHit::Link(l)) => self.follow(&l, cx),
            Some(PageHit::Choice { nid, title, option }) => self.pick(nid, title, &option, cx),
            None => Pressed::Took,
        }
    }

    /// Open one of the brief's own dialogs: from the cache if it was drawn
    /// before, else rendered now, in a live page opened for it if the one
    /// the tiles came from has gone.
    fn open_dialog(&mut self, id: String, cx: &mut Context<DocumentView>) {
        self.hover_on = None;
        cx.notify();
        if let Some(old) = self.dialog.take() {
            give_back(old.image.into_iter().collect(), cx);
        }
        let (Ok(engine), Some(key), Some(r)) =
            (self.engine.clone(), self.key, self.current.as_ref())
        else {
            return;
        };
        let geometry = r.layout.geometry;
        let expect = r.layout.rendered;
        let live = self.live;
        let path = self.path.clone();
        let svg = cx.svg_renderer();
        let wanted = id.clone();
        let alive = Wanted::new();
        let work = cx.spawn(async move |this, cx| {
            let alive = alive;
            let root = cache::root();
            let cached = cx
                .background_spawn({
                    let (root, id) = (root.clone(), wanted.clone());
                    async move { cache::load_dialog(&root, key, &id) }
                })
                .await;
            let render = match cached {
                Some(r) => Ok((r, None)),
                None => {
                    let (engine, id, still) = (engine.clone(), wanted.clone(), alive.flag());
                    cx.background_spawn(async move {
                        let try_live =
                            |page: PageId, generation: u64| engine.dialog(page, generation, &id);
                        let first = match live {
                            Some((page, generation)) => try_live(page, generation),
                            None => Err(EngineError::Closed),
                        };
                        // The page the tiles came from is gone (closed, or the
                        // browser idled out): a fresh one serves the dialog,
                        // and is closed again if the dialog is not drawn or
                        // nobody is waiting for it any more.
                        let (out, fresh) = match first {
                            Err(EngineError::Closed) | Err(EngineError::Stale) => {
                                let req = PageRequest {
                                    path,
                                    geometry,
                                    expect,
                                };
                                let l = open_if_wanted(&*engine, &req, &still)?;
                                let page = l.page.ok_or(EngineError::Closed)?;
                                let drawn = try_live(page, l.generation);
                                engine.close(page);
                                (drawn?, None)
                            }
                            other => (other?, None),
                        };
                        if let Err(e) = cache::store_dialog(&root, key, &out) {
                            if debug() {
                                eprintln!("[doc] dialog cache store failed: {e}");
                            }
                        }
                        Ok::<_, EngineError>((out, fresh))
                    })
                    .await
                }
            };
            let (render, fresh) = match render {
                Ok(r) => r,
                Err(e) => {
                    this.update(cx, |view, cx| {
                        if let Some(d) = page_of(view)
                            .and_then(|p| p.dialog.as_mut())
                            .filter(|d| d.id == wanted)
                        {
                            d.failed = Some(e.say(crate::lang::current()));
                        }
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let png = render.png.clone();
            let image = cx
                .background_spawn(async move {
                    gpui::Image::from_bytes(gpui::ImageFormat::Png, png).to_image_data(svg)
                })
                .await
                .ok();
            this.update(cx, |view, cx| {
                let Some(p) = page_of(view) else { return };
                if let Some(fresh) = fresh {
                    // The page opened for this dialog serves the next one too.
                    if let (Some((gone, _)), Ok(engine)) = (p.live.replace(fresh), &p.engine) {
                        let engine = engine.clone();
                        cx.background_spawn(async move { engine.close(gone) })
                            .detach();
                    }
                }
                // Closed, or another opened, while this one rendered: then it
                // was never painted, so it holds no atlas space and just goes.
                if let Some(d) = p.dialog.as_mut().filter(|d| d.id == wanted) {
                    d.render = Some(render);
                    d.image = image;
                }
                cx.notify();
            })
            .ok();
        });
        if debug() {
            eprintln!("[doc] page dialog {id}");
        }
        self.dialog = Some(OpenDialog {
            id,
            render: None,
            image: None,
            scroll: 0.0,
            failed: None,
            _work: work,
        });
        cx.notify();
    }

    /// Everything this page holds on the GPU, and the live page, given back.
    /// Runs from the view's release hook, when every window is in gpui's list,
    /// so the textures are dropped at once rather than deferred.
    fn visibility(&mut self, shown: bool, cx: &mut Context<DocumentView>) {
        if self.hidden == !shown {
            return;
        }
        self.hidden = !shown;
        if shown {
            self.timing = OpenTiming::new();
            self.asked = None;
            self.lay_out(cx);
        } else {
            self.epoch = self.epoch.wrapping_add(1);
            self.work = None;
            self.settle = None;
            self.asked = None;
            let mut images = Vec::new();
            if let Some(r) = &mut self.current {
                images.extend(r.tiles.take_gpu());
                r.tiles.png.clear();
                r.tiles.decoding.clear();
                r.tiles.fetching.clear();
            }
            if let Some(mut r) = self.old.take() {
                images.extend(r.tiles.take_gpu());
            }
            if let Some(d) = self.dialog.take() {
                images.extend(d.image);
            }
            self.picks_on.clear();
            images.extend(
                self.picks_ahead
                    .drain()
                    .filter_map(|(_, p)| p.shot.map(|(_, image)| image)),
            );
            give_back(images, cx);
            // Shown again, it is drawn from its file, so a page kept for
            // presses would only hold a browser tab open until then.
            self.forget_touch(cx);
            if let (Some((page, _)), Ok(engine)) = (self.live.take(), &self.engine) {
                let engine = engine.clone();
                cx.background_spawn(async move { engine.close(page) })
                    .detach();
            }
            if debug() {
                eprintln!(
                    "[doc-hidden] {}",
                    serde_json::json!({
                        "path": self.path, "resident_tiles": self.current.as_ref().map(|r| r.tiles.gpu.len()),
                        "png_bytes": self.current.as_ref().map(|r| r.tiles.png.values().map(|p| p.len()).sum::<usize>()),
                        "browser_page": self.live.is_some(), "scroll_css": self.scroll_css,
                    })
                );
            }
        }
        cx.notify();
    }

    pub fn release(&mut self, cx: &mut App) -> usize {
        let mut images = Vec::new();
        if let Some(mut r) = self.current.take() {
            images.extend(r.tiles.take_gpu());
        }
        if let Some(mut r) = self.old.take() {
            images.extend(r.tiles.take_gpu());
        }
        if let Some(d) = self.dialog.take() {
            images.extend(d.image);
        }
        images.extend(self.cards.drain().filter_map(|(_, c)| c.map(|c| c.image)));
        images.extend(
            self.picks_ahead
                .drain()
                .filter_map(|(_, p)| p.shot.map(|(_, image)| image)),
        );
        self.picks_on.clear();
        self.pressing = None;
        if let (Some((page, _)), Ok(engine)) = (self.touch.take(), &self.engine) {
            let engine = engine.clone();
            cx.background_spawn(async move { engine.close(page) })
                .detach();
        }
        self.work = None;
        self.settle = None;
        let n = images.len();
        for image in images {
            cx.drop_image(image, None);
        }
        if let (Some((page, _)), Ok(engine)) = (self.live.take(), &self.engine) {
            let engine = engine.clone();
            cx.background_spawn(async move { engine.close(page) })
                .detach();
        }
        n
    }

    fn tiles_of(&self, r: &Rendered, m: Measured) -> Vec<gpui::AnyElement> {
        let g = r.layout.geometry;
        let stretch = self.stretch(r);
        let scroll_dev = (f64::from(r.stale_scroll.unwrap_or(self.scroll_css)) * f64::from(g.scale))
            .round()
            .max(0.0) as u32;
        // Tiles are snapped to whole device pixels against the view's origin.
        // Before the first paint has placed the view, there is nothing to snap
        // against, so they draw unsnapped for that one frame and the next
        // paint, which measures the origin, snaps them.
        let (off_x, off_y) = m.origin.map_or((0.0, 0.0), |o| {
            (
                snap_offset(o.x.into(), m.scale),
                snap_offset(o.y.into(), m.scale),
            )
        });
        let width = g.css_width as f32 * stretch;
        r.tiles
            .bands
            .iter()
            .filter_map(|b| {
                let image = r.tiles.gpu.get(&b.top_dev)?.clone();
                let top = off_y + tile_top(b.top_dev, scroll_dev, g.scale, stretch);
                // The PNG's own height, not the band's: where a page ends on
                // a fractional device row, Chromium stops a row short, and a
                // stretched last row would blur the whole band.
                let rows = image.size(0).height.0.max(0) as f32;
                let height = rows / g.scale * stretch;
                Some(
                    img(ImageSource::Render(image))
                        .absolute()
                        .left(px(off_x))
                        .top(px(top))
                        .w(px(width))
                        .h(px(height))
                        .object_fit(ObjectFit::Fill)
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// The page as drawn this frame. `origin` is where the view was last
    /// painted, which moves when the square is dragged without resizing, so
    /// the tiles are snapped against it rather than against the origin they
    /// were first measured at.
    pub fn element(
        &mut self,
        th: &Theme,
        origin: Option<Point<Pixels>>,
        sk: &crate::skin::Skin,
    ) -> gpui::AnyElement {
        let note = |s: String| {
            div()
                .absolute()
                .left(px(14.))
                .top(px(14.))
                .right(px(14.))
                .text_color(th.text.alpha(0.75))
                .child(s)
                .into_any_element()
        };
        let mut layers: Vec<gpui::AnyElement> = Vec::new();
        let Some(mut m) = self.view else {
            return div().into_any_element();
        };
        if origin.is_some() {
            m.origin = origin;
        }
        self.view = Some(m);
        // The picks drawn from memory, over every band, until a render made
        // after them is in beneath ([`Self::retire_picks`]).
        let mut picks: Option<Vec<gpui::AnyElement>> = self
            .current
            .as_ref()
            .or(self.old.as_ref())
            .and_then(|r| self.map_for(r))
            .map(|map| {
                self.picks_on
                    .iter()
                    .filter_map(|(nid, (option, _))| {
                        let key: PickKey = (nid.clone(), option.clone());
                        let (rect, image) = self.picks_ahead.get(&key)?.shot.as_ref()?;
                        let b = place(*rect, &map)?;
                        Some(
                            img(ImageSource::Render(image.clone()))
                                .absolute()
                                .left(b.origin.x)
                                .top(b.origin.y)
                                .w(b.size.width)
                                .h(b.size.height)
                                .object_fit(ObjectFit::Fill)
                                .into_any_element(),
                        )
                    })
                    .collect()
            });
        if let Some(old) = self.old.as_ref() {
            layers.extend(self.tiles_of(old, m));
            if self.current.is_none() {
                layers.extend(picks.take().into_iter().flatten());
            }
        }
        if let Some(r) = self.current.as_ref() {
            layers.extend(self.tiles_of(r, m));
            layers.extend(picks.take().into_iter().flatten());
            // What a hover opened, over the bands it was opened on.
            let card = self
                .hover_on
                .and_then(|i| self.cards.get(&i))
                .and_then(Option::as_ref);
            if let (Some(patch), Some(map)) = (card, self.map_for(r)) {
                let at = place(patch.rect, &map).filter(|_| patch.generation == r.tiles.generation);
                if let Some(b) = at {
                    layers.push(
                        img(ImageSource::Render(patch.image.clone()))
                            .absolute()
                            .left(b.origin.x)
                            .top(b.origin.y)
                            .w(b.size.width)
                            .h(b.size.height)
                            .object_fit(ObjectFit::Fill)
                            .into_any_element(),
                    );
                }
            }
            if debug() {
                // What this frame hands the GPU, each time it changes: the
                // soak's evidence that no more than five are ever resident.
                let now: Vec<u32> = r.tiles.gpu.keys().copied().collect();
                if now != self.last_frame {
                    eprintln!("[doc] frame resident={} {now:?}", now.len());
                    self.last_frame = now;
                }
            }
            let covered = self.covers_view();
            if covered && !self.drew {
                self.drew = true;
                if debug() {
                    let r = self
                        .current
                        .as_ref()
                        .map(|r| r.tiles.gpu.len())
                        .unwrap_or(0);
                    eprintln!("[doc] drew {} tiles={r}", self.path.display());
                }
            }
        }
        if self.dialog.is_none() {
            layers.extend(self.draw_reading(th, sk));
        }
        // Forget where the bar and the note box were; the canvases below
        // record where they land this frame.
        if let Some(layer) = &self.notes {
            layer.clear_zones();
            layers.extend(layer.draw_marks(&self.page_marks(), th, sk));
        }
        let t = &crate::lang::current().strings().parts;
        match &self.status {
            Status::Failed(why) => layers.push(note(why.clone())),
            Status::Waiting | Status::Drawing if layers.is_empty() => {
                layers.push(note(t.doc_drawing_page.into()))
            }
            _ => {}
        }
        if let Some(d) = &self.dialog {
            layers.push(
                div()
                    .absolute()
                    .inset_0()
                    .bg(hsla(0., 0., 0., 0.62))
                    .into_any_element(),
            );
            match (&d.image, self.dialog_frame(), &d.failed) {
                (_, _, Some(why)) => layers.push(note(crate::lang::fill(
                    t.doc_dialog_failed,
                    &[("why", why)],
                ))),
                (Some(image), Some((frame, _)), None) => layers.push(
                    img(ImageSource::Render(image.clone()))
                        .absolute()
                        .left(frame.origin.x)
                        .top(frame.origin.y)
                        .w(frame.size.width)
                        .h(frame.size.height)
                        .object_fit(ObjectFit::Fill)
                        .into_any_element(),
                ),
                _ => layers.push(note(t.doc_opening.into())),
            }
            if let Some(layer) = &self.notes {
                layers.extend(layer.draw_marks(&self.dialog_marks(), th, sk));
            }
        }
        // TD's own chrome over the page: the bar, then the note box above
        // everything, as a browser's dialog sits above its notebar.
        if let (Some(layer), Some(r)) = (&self.notes, &self.current) {
            layers.push(layer.draw_bar(&r.layout.anchors, th, self.beside.as_deref(), sk));
            layers.extend(layer.draw_box(m.size, th, sk));
        }
        div()
            .absolute()
            .inset_0()
            .children(layers)
            .into_any_element()
    }
}

/// The durable write: read fresh, check the layout, plan, verify,
/// commit. The error is the sentence the bar says; nothing was written.
fn write_notes(
    path: &Path,
    edits: &[notes::NoteEdit],
    anchors: &[(String, String)],
    label: &str,
    concurs: bool,
    rendered: super::engine::LayoutHash,
) -> Result<(notes::WritePlan, notes::Written), Words> {
    let _lock = reading::review_lock(path).map_err(Words::as_is)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let fill = crate::lang::fill;
    let bytes = std::fs::read(path).map_err(|e| {
        let error = e.to_string();
        Words::said(|l| {
            fill(
                l.strings().parts.notes_save_read_failed,
                &[("name", &name), ("error", &error)],
            )
        })
    })?;
    if layout_hash(&bytes).body != rendered.body {
        return Err(Words::said(|l| {
            fill(l.strings().parts.notes_save_changed, &[("name", &name)])
        }));
    }
    let pairs: Vec<(&str, &str)> = anchors
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();
    let rev = notes::iso_millis(SystemTime::now());
    let plan = notes::plan_write(
        &bytes,
        edits,
        &notes::WriteArgs {
            anchors: &pairs,
            label,
            concurs,
            rev: &rev,
            path,
        },
    )
    .map_err(|r| Words::said(|l| r.say(l)))?;
    notes::verify(&bytes, &plan).map_err(|why| {
        Words::said(|l| fill(l.strings().parts.notes_save_check_failed, &[("why", &why)]))
    })?;
    let written = notes::commit(path, &bytes, &plan, &notes::backups_for(path))
        .map_err(|e| Words::as_is(e.sentence()))?;
    Ok((plan, written))
}

/// Pure. The anchors whose place differs between two layouts of one page,
/// by more than half a CSS pixel, or that one has and the other lacks.
pub fn moved_anchors(drawn: &[(String, Option<RectCss>)], now: &[Anchor]) -> Vec<String> {
    let mut out = Vec::new();
    for (nid, rect) in drawn {
        let there = now.iter().find(|a| a.nid == *nid).map(|a| a.rect);
        let same = match (rect, there) {
            (_, None) => false,
            (None, Some(None)) => true,
            (Some(a), Some(Some(b))) => {
                (a.x - b.x).abs() <= 0.5
                    && (a.y - b.y).abs() <= 0.5
                    && (a.w - b.w).abs() <= 0.5
                    && (a.h - b.h).abs() <= 0.5
            }
            _ => false,
        };
        if !same {
            out.push(nid.clone());
        }
    }
    if now.len() != drawn.len() {
        out.extend(
            now.iter()
                .filter(|a| !drawn.iter().any(|(n, _)| *n == a.nid))
                .map(|a| a.nid.clone()),
        );
    }
    out
}

// The view's calls, handed to the page's own methods above. Where one of those
// has the trait method's name it is named with its type
// (`PageDoc::press(self, …)`): Rust finds an inherent method before a trait's,
// so that is the page's own and not this one calling itself.
//
// A page does nearly everything a document can: it scrolls, lands on a
// fragment, follows its file and carries a brief's notes. It does not zoom or
// follow a drag, so those are the trait's defaults.
impl Backend for PageDoc {
    fn exposure(&mut self, active: bool, cx: &mut Context<DocumentView>) {
        self.exposure_tick(active, cx);
    }
    fn painted(&mut self) {
        if self.hidden {
            return;
        }
        let any = self
            .current
            .as_ref()
            .is_some_and(|r| !r.tiles.gpu.is_empty());
        let mut changed = false;
        if any && self.timing.first_paint.is_none() {
            self.timing.first_paint = Some(self.timing.elapsed());
            changed = true;
        }
        if self.covers_view() && self.timing.viewport_paint.is_none() {
            self.timing.viewport_paint = Some(self.timing.elapsed());
            changed = true;
        }
        if changed && debug() {
            eprintln!(
                "[doc-timing] {}",
                serde_json::json!({"path": self.path, "geometry": self.asked.map(|(g, _)| g), "ms": self.timing})
            );
        }
    }

    fn visible(&mut self, shown: bool, cx: &mut Context<DocumentView>) {
        self.visibility(shown, cx);
    }

    fn read_act(&mut self, act: super::ReadAct, cx: &mut Context<DocumentView>) -> bool {
        PageDoc::read_act(self, act, cx)
    }

    fn element(
        &mut self,
        view: &Drawn,
        _window: &mut Window,
        th: &Theme,
        sk: &crate::skin::Skin,
    ) -> gpui::AnyElement {
        PageDoc::element(self, th, view.placed, sk)
    }

    fn give_back(&mut self, path: &Path, cx: &mut App) {
        // The release hook also covers tab/window destruction, where no close
        // gesture gets a chance to run. Settle and save outside the dropped view.
        if let (Some(clock), Some(r)) = (&mut self.exposure_clock, &self.current) {
            let _ = clock.sample(
                self.exposure_start.elapsed(),
                reading::Activity::Inactive,
                &[],
                &[],
            );
            if let Some(session) = clock.checkpoint() {
                let path = self.path.clone();
                let expected = r.layout.rendered;
                cx.background_executor()
                    .spawn(async move {
                        let _ = reading::persist(&path, expected, &session);
                    })
                    .detach();
            }
        }
        let n = self.release(cx);
        if debug() {
            eprintln!("[doc] released {} textures={n}", path.display());
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    /// The note box, the bar, a note button, a dialog, a link: see
    /// [`PageDoc::press`]. A link out and the bar's ↪ are the pane's to
    /// route, so they are emitted.
    fn press(&mut self, at: Point<Pixels>, view: &Drawn, cx: &mut Context<DocumentView>) -> bool {
        match PageDoc::press(self, at, view.placed, cx) {
            Pressed::Follow(link) => {
                cx.emit(link);
                true
            }
            Pressed::Send(notes) => {
                cx.emit(notes);
                true
            }
            Pressed::Took => true,
            Pressed::Nothing => false,
        }
    }

    /// The page notifies for itself: a turn also moves tiles on and off the
    /// GPU.
    fn wheel(
        &mut self,
        delta: ScrollDelta,
        _line: f32,
        _view: Size<Pixels>,
        _sf: f32,
        cx: &mut Context<DocumentView>,
    ) -> bool {
        PageDoc::wheel(self, delta, cx);
        false
    }

    fn zoom(
        &mut self,
        step: super::ZoomStep,
        _view: Size<Pixels>,
        _sf: f32,
        cx: &mut Context<DocumentView>,
    ) -> bool {
        self.zoom_to(step, cx)
    }

    /// No controls once the file has gone to the desktop: this view only
    /// says why now, and there is no page to zoom.
    fn zoom_now(&self) -> Option<super::ImageZoom> {
        (!self.handed_over).then_some(super::ImageZoom::Scale(self.zoom))
    }

    fn zoom_back(&mut self, was: super::ImageZoom, cx: &mut Context<DocumentView>) -> bool {
        match was {
            super::ImageZoom::Scale(z) => self.set_zoom(z, cx),
            super::ImageZoom::Fit => false,
        }
    }

    fn hover(&mut self, at: Option<Point<Pixels>>, cx: &mut Context<DocumentView>) {
        PageDoc::hover(self, at, cx);
    }

    fn view_point(&self, x: f32, y: f32) -> Option<Point<Pixels>> {
        PageDoc::view_point(self, x, y)
    }

    fn page_probe(&self) -> Option<String> {
        PageDoc::page_probe(self)
    }

    fn key(&mut self, ks: &Keystroke, floating: bool, cx: &mut Context<DocumentView>) -> bool {
        PageDoc::key(self, ks, floating, cx)
    }

    fn has_caret(&self) -> bool {
        PageDoc::has_caret(self)
    }

    fn paste(&mut self, pasted: notes_ui::Pasted, cx: &mut Context<DocumentView>) -> bool {
        PageDoc::paste(self, pasted, cx)
    }

    fn sends(&self) -> bool {
        PageDoc::sends(self)
    }

    fn scroll(&self) -> Option<DocScroll> {
        PageDoc::scroll(self)
    }

    fn reading(&self) -> Option<Reading> {
        PageDoc::reading(self)
    }

    fn restore_scroll(&mut self, at: DocScroll, cx: &mut Context<DocumentView>) {
        PageDoc::restore_scroll(self, at.top, cx);
    }

    fn show_fragment(
        &mut self,
        fragment: String,
        _view_h: Option<f32>,
        cx: &mut Context<DocumentView>,
    ) {
        PageDoc::show_fragment(self, fragment, cx);
    }

    fn measured(&mut self, m: Measured, cx: &mut Context<DocumentView>) {
        PageDoc::measured(self, m, cx);
    }

    /// A brief is re-read when it changes, and a save of its own notes is
    /// told apart from anyone else's write by the view's `own_write`.
    fn follows_its_file(&self) -> bool {
        true
    }

    /// Stamped as it opens, so the watcher's first tick finds the file as it
    /// was rather than new. The page reads the file itself only once the view
    /// has been measured, which is later.
    fn opened(&mut self, path: &Path, _cx: &mut Context<DocumentView>) -> Option<FileStamp> {
        FileStamp::of(path)
    }

    fn file_changed(&mut self, _path: &Path, came_back: bool, cx: &mut Context<DocumentView>) {
        if came_back {
            self.gone(false, cx);
        }
        self.changed_on_disk(cx);
    }

    fn file_gone(&mut self, cx: &mut Context<DocumentView>) {
        self.gone(true, cx);
    }

    fn set_beside(&mut self, beside: Option<String>) -> bool {
        PageDoc::set_beside(self, beside)
    }

    fn reveal(&mut self, on: bool) -> bool {
        self.notes.as_mut().is_some_and(|l| l.reveal(on))
    }

    fn notes_said(&mut self, said: Said, cx: &mut Context<DocumentView>) {
        PageDoc::notes_said(self, said);
        cx.notify();
    }

    fn notes_report(&self) -> Option<serde_json::Value> {
        PageDoc::notes_report(self)
    }

    fn notes_command(
        &mut self,
        cmd: super::NotesCommand,
        cx: &mut Context<DocumentView>,
    ) -> Result<serde_json::Value, String> {
        PageDoc::notes_command(self, cmd, cx)?;
        PageDoc::notes_report(self)
            .ok_or_else(|| "the document is not a laid-out HTML page yet".into())
    }

    fn guard_close(&mut self, cx: &mut Context<DocumentView>) -> bool {
        PageDoc::guard_close(self, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn hiding_a_document_cancels_work_and_releases_pixels_but_keeps_its_place(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::engine::{ConcurSupport, LayoutHash, NotesCapability};
        cx.update(|cx| super::super::set_engine(cx, Err(Unavailable::Off)));
        let view = cx.new(|cx| {
            DocumentView::new(
                crate::docopen::DocTarget {
                    path: "/missing/visibility-test.html".into(),
                    kind: crate::docopen::DocKind::Html,
                },
                cx,
            )
        });
        let image = Arc::new(RenderImage::new(vec![::image::Frame::new(
            ::image::RgbaImage::new(8, 8),
        )]));
        let wanted = Wanted::new();
        let flag = wanted.flag();
        view.update(cx, |v, cx| {
            let p = page_of(v).unwrap();
            let layout = PageLayout {
                page: None,
                generation: 7,
                rendered: LayoutHash {
                    body: 1,
                    picks: None,
                },
                geometry: Geometry {
                    css_width: 600,
                    viewport_css_height: 800,
                    scale: 1.6,
                },
                height_css: 4000.,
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
                targets: None,
                openers: vec![],
                dialogs: vec![],
                diagnostics: vec![],
                videos: None,
                controls: None,
                hovers: None,
            };
            let mut tiles = TileSet::new(&layout);
            tiles.gpu.insert(0, image.clone());
            tiles.png.insert(0, Arc::from(&b"cached PNG"[..]));
            tiles.decoding.insert(1280);
            tiles.fetching.insert(2560);
            p.current = Some(Rendered {
                layout,
                tiles,
                stale_scroll: None,
                zoom: 1.,
            });
            p.scroll_css = 1234.;
            p.pending_fragment = Some("the-passage".into());
            p.work = Some(cx.spawn(async move |_, _| {
                let _wanted = wanted;
                std::future::pending::<()>().await;
            }));
            let epoch = p.epoch;
            p.visibility(false, cx);
            assert_ne!(p.epoch, epoch, "late decode results have an obsolete epoch");
            let r = p.current.as_ref().unwrap();
            assert!(r.tiles.gpu.is_empty() && r.tiles.png.is_empty());
            assert!(r.tiles.decoding.is_empty() && r.tiles.fetching.is_empty());
            assert!(p.work.is_none() && p.asked.is_none());
            assert_eq!(p.scroll_css, 1234.);
            assert_eq!(p.pending_fragment.as_deref(), Some("the-passage"));
            assert_eq!(r.layout.height_css, 4000.);
            p.visibility(true, cx);
            assert!(!p.hidden);
            assert_eq!(p.scroll_css, 1234.);
        });
        cx.run_until_parked();
        assert_eq!(
            Arc::strong_count(&image),
            1,
            "the deferred atlas release has run"
        );
        assert!(!flag.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// An engine with no browser: it lays out what the file holds, one screen
    /// tall, and keeps count of the pages it has open.
    #[derive(Default)]
    struct Stand {
        next: std::sync::atomic::AtomicU64,
        open: std::sync::Mutex<BTreeSet<u64>>,
        refuse: AtomicBool,
    }

    impl Stand {
        fn pages(&self) -> usize {
            self.open.lock().unwrap().len()
        }
    }

    impl PageEngine for Stand {
        fn name(&self) -> &'static str {
            "stand-in"
        }
        fn open(&self, req: &PageRequest) -> Result<PageLayout, EngineError> {
            use super::super::engine::NotesCapability;
            if self.refuse.load(Ordering::SeqCst) {
                return Err(EngineError::Page("half written".into()));
            }
            let bytes = std::fs::read(&req.path).map_err(|e| EngineError::Page(e.to_string()))?;
            if layout_hash(&bytes) != req.expect {
                return Err(EngineError::FileChanged);
            }
            let id = self.next.fetch_add(1, Ordering::SeqCst) + 1;
            self.open.lock().unwrap().insert(id);
            let rect = RectCss {
                x: 0.,
                y: 0.,
                w: 50.,
                h: 20.,
            };
            let noted = matches!(notes::read(&bytes).notes, Some(Ok(n)) if n.count() > 0);
            Ok(PageLayout {
                page: Some(PageId(id)),
                generation: id,
                rendered: req.expect,
                geometry: req.geometry,
                height_css: 100.,
                notes_file: None,
                reading_layout: None,
                capability: NotesCapability {
                    notes_islands: 1,
                    concurs_island: false,
                    tagged: 1,
                    concur: ConcurSupport::NotSupported,
                },
                anchors: vec![Anchor {
                    nid: "a".into(),
                    title: "A passage".into(),
                    tag: "p".into(),
                    dialog: None,
                    line: None,
                    rect: Some(rect),
                    button: None,
                    concur_zone: None,
                    has_note: Some(noted),
                    has_concur: None,
                    choices: None,
                }],
                links: vec![],
                targets: None,
                openers: vec![],
                dialogs: vec![],
                diagnostics: vec![],
                videos: None,
                controls: Some(vec![rect]),
                hovers: None,
            })
        }
        fn tile(
            &self,
            _: PageId,
            _: u64,
            band: Band,
        ) -> Result<super::super::engine::Tile, EngineError> {
            let mut png = std::io::Cursor::new(Vec::new());
            ::image::RgbaImage::new(1, 1)
                .write_to(&mut png, ::image::ImageFormat::Png)
                .unwrap();
            Ok(super::super::engine::Tile {
                band,
                png: png.into_inner(),
                width_dev: 1,
                height_dev: 1,
            })
        }
        fn dialog(&self, _: PageId, _: u64, _: &str) -> Result<DialogRender, EngineError> {
            Err(EngineError::Closed)
        }
        fn close(&self, page: PageId) {
            self.open.lock().unwrap().remove(&page.0);
        }
        fn interactive(&self) -> bool {
            true
        }
        fn input(&self, _: PageId, _: u64, _: PageInput) -> Result<InputAnswer, EngineError> {
            Ok(InputAnswer::Nothing)
        }
    }

    fn a_brief(words: &str) -> String {
        format!(
            "<html><body><p>{words}</p>\
             <script type=\"application/json\" id=\"report-notes\">{{}}</script></body></html>"
        )
    }

    /// `path` open in a view 400 by 300, its first drawing asked for.
    fn opened_on(
        path: &Path,
        engine: &Arc<Stand>,
        cx: &mut gpui::TestAppContext,
    ) -> gpui::Entity<DocumentView> {
        let engine: Arc<dyn PageEngine> = engine.clone();
        cx.update(|cx| super::super::set_engine(cx, Ok(engine)));
        let target = crate::docopen::DocTarget {
            path: path.to_path_buf(),
            kind: crate::docopen::DocKind::Html,
        };
        let view = cx.new(|cx| DocumentView::new(target, cx));
        view.update(cx, |v, cx| {
            let m = Measured {
                origin: None,
                size: size(px(400.), px(300.)),
                scale: 1.,
            };
            page_of(v).unwrap().measured(m, cx);
        });
        view
    }

    /// The first drawing of a page an agent is still writing can fail, and the
    /// page used to stay that way: only a page already drawn looked again.
    #[gpui::test]
    fn a_page_that_would_not_draw_is_drawn_when_its_file_changes(cx: &mut gpui::TestAppContext) {
        let dir = crate::testsync::Scratch::new("page-redrawn");
        let path = dir.join("brief.html");
        std::fs::write(&path, a_brief("half")).unwrap();
        let engine = Arc::new(Stand::default());
        engine.refuse.store(true, Ordering::SeqCst);
        let view = opened_on(&path, &engine, cx);
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            let p = page_of(v).unwrap();
            assert!(matches!(p.status, Status::Failed(_)) && p.current.is_none());
            engine.refuse.store(false, Ordering::SeqCst);
            std::fs::write(&path, a_brief("whole")).unwrap();
            p.file_changed(&path, false, cx);
        });
        cx.run_until_parked();
        view.update(cx, |v, _| {
            let p = page_of(v).unwrap();
            assert!(matches!(p.status, Status::Ready) && p.current.is_some());
        });
    }

    /// The bar says a note refused because the file changed will be saved once
    /// the page is drawn again, so it is.
    #[gpui::test]
    fn a_note_refused_by_a_changed_file_is_saved_once_it_is_drawn_again(
        cx: &mut gpui::TestAppContext,
    ) {
        struct Gone(PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = crate::testsync::Scratch::new("page-note-waits");
        let path = dir.join("brief.html");
        let _backups = Gone(notes::backups_for(&path).dir);
        std::fs::write(&path, a_brief("first")).unwrap();
        let engine = Arc::new(Stand::default());
        let view = opened_on(&path, &engine, cx);
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            let p = page_of(v).unwrap();
            std::fs::write(&path, a_brief("second")).unwrap();
            let (nid, text) = ("a".to_string(), "Keep this".to_string());
            p.notes_command(super::super::NotesCommand::Add { nid, text }, cx)
                .unwrap();
            assert_eq!(p.notes.as_ref().unwrap().unsaved(), 1, "refused, and kept");
            p.file_changed(&path, false, cx);
        });
        cx.run_until_parked();
        view.update(cx, |v, _| {
            assert_eq!(page_of(v).unwrap().notes.as_ref().unwrap().unsaved(), 0);
        });
        let now = std::fs::read_to_string(&path).unwrap();
        assert!(now.contains("second") && now.contains("Keep this"), "{now}");
    }

    /// The file is read again behind each save and the page drawn again when it
    /// changes. Whichever step of that a delete falls between, the note deleted
    /// does not come back.
    #[gpui::test(iterations = 10)]
    fn a_deleted_note_does_not_come_back_with_an_older_reading(cx: &mut gpui::TestAppContext) {
        let dir = crate::testsync::Scratch::new("page-note-back");
        let engine = Arc::new(Stand::default());
        for redrawn in [false, true] {
            for steps in 0..12 {
                let path = dir.join(format!("brief-{redrawn}-{steps}.html"));
                std::fs::write(&path, a_brief("words")).unwrap();
                let backups = notes::backups_for(&path).dir;
                let view = opened_on(&path, &engine, cx);
                cx.run_until_parked();
                let (nid, text) = ("a".to_string(), "One".to_string());
                // The first save marks the page as one that holds notes, which
                // draws it again. The race is on a page already so marked.
                view.update(cx, |v, cx| {
                    let p = page_of(v).unwrap();
                    let (nid, text) = (nid.clone(), "Zero".to_string());
                    p.notes_command(super::super::NotesCommand::Add { nid, text }, cx)
                        .unwrap();
                    p.file_changed(&path, false, cx);
                });
                cx.run_until_parked();
                view.update(cx, |v, cx| {
                    let p = page_of(v).unwrap();
                    let add = super::super::NotesCommand::Add {
                        nid: nid.clone(),
                        text: text.clone(),
                    };
                    p.notes_command(add, cx).unwrap();
                    if redrawn {
                        let (g, zoom) = p.asked.unwrap();
                        p.start(g, zoom, cx);
                    } else {
                        p.file_changed(&path, false, cx);
                    }
                });
                for _ in 0..steps {
                    cx.executor().tick();
                }
                view.update(cx, |v, cx| {
                    let p = page_of(v).unwrap();
                    p.notes_command(super::super::NotesCommand::Delete { nid, text }, cx)
                        .unwrap();
                    assert_eq!(p.notes.as_ref().unwrap().unsaved(), 0, "written at once");
                });
                cx.run_until_parked();
                let back = view.update(cx, |v, _| {
                    let layer = page_of(v).unwrap().notes.as_ref().unwrap();
                    layer.holds_note("a", "One").is_ok()
                });
                let _ = std::fs::remove_dir_all(backups);
                assert!(!back, "drawn again: {redrawn}, after {steps} steps");
            }
        }
    }

    /// A page is a tab in the hidden browser. One opened ahead for presses is
    /// closed when the document is put away, and one still opening when the
    /// document closes is closed as it arrives.
    #[gpui::test]
    fn a_document_put_away_leaves_no_page_open(cx: &mut gpui::TestAppContext) {
        let dir = crate::testsync::Scratch::new("page-tabs");
        let path = dir.join("brief.html");
        std::fs::write(&path, a_brief("words")).unwrap();
        let engine = Arc::new(Stand::default());
        let at = Some(point(px(300.), px(200.)));
        let view = opened_on(&path, &engine, cx);
        cx.run_until_parked();
        assert_eq!(engine.pages(), 0, "drawn, and closed");
        view.update(cx, |v, cx| page_of(v).unwrap().hover(at, cx));
        cx.run_until_parked();
        assert_eq!(engine.pages(), 1, "one kept for presses");
        view.update(cx, |v, cx| page_of(v).unwrap().visibility(false, cx));
        cx.run_until_parked();
        assert_eq!(engine.pages(), 0, "hidden");

        for press in [false, true] {
            let view = opened_on(&path, &engine, cx);
            cx.run_until_parked();
            view.update(cx, |v, cx| {
                let p = page_of(v).unwrap();
                match press {
                    true => p.hand(PageInput::Press { x: 1., y: 1. }, None, cx),
                    false => p.hover(at, cx),
                }
                assert!(p.handing || p.warming);
            });
            let before = engine.next.load(Ordering::SeqCst);
            drop(view);
            cx.update(|_| {});
            cx.run_until_parked();
            assert_eq!(engine.next.load(Ordering::SeqCst), before + 1, "it opened");
            assert!(crate::testsync::soon(|| engine.pages() == 0), "{press}");
        }
    }

    /// A press can be out while the page is drawn again from a changed file.
    /// What it brings back is the page as it was, and is not shown.
    #[gpui::test]
    fn an_answer_about_the_page_before_it_was_redrawn_is_dropped(cx: &mut gpui::TestAppContext) {
        let dir = crate::testsync::Scratch::new("page-stale-answer");
        let path = dir.join("brief.html");
        std::fs::write(&path, a_brief("words")).unwrap();
        let engine = Arc::new(Stand::default());
        let view = opened_on(&path, &engine, cx);
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            let p = page_of(v).unwrap();
            let old = p.current.as_ref().unwrap().layout.clone();
            let answer = |page: u64| {
                let mut l = old.clone();
                (l.page, l.generation) = (Some(PageId(page)), page);
                Ok(((PageId(page), page), Ok(Handed::Relaid(Box::new(l))), None))
            };
            let shown = |p: &PageDoc| p.current.as_ref().unwrap().tiles.generation;
            let (was, epoch) = (shown(p), p.epoch);
            p.handed(epoch.wrapping_sub(1), answer(90), cx);
            assert_eq!((shown(p), p.touch), (was, None));
            p.handed(epoch, answer(91), cx);
            assert_eq!((shown(p), p.touch), (91, Some((PageId(91), 91))));
        });
    }

    /// Turning the wheel past the end of a tall dialog used to be counted, and
    /// had to be turned back before the dialog moved again.
    #[gpui::test]
    fn a_dialog_stops_at_its_end(cx: &mut gpui::TestAppContext) {
        let dir = crate::testsync::Scratch::new("page-dialog-end");
        let path = dir.join("brief.html");
        std::fs::write(&path, a_brief("words")).unwrap();
        let view = opened_on(&path, &Arc::new(Stand::default()), cx);
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            let p = page_of(v).unwrap();
            p.dialog = Some(OpenDialog {
                id: "d".into(),
                render: Some(DialogRender {
                    id: "d".into(),
                    width_dev: 200,
                    height_dev: 1000,
                    grew_viewport: false,
                    anchors: vec![],
                    links: vec![],
                    openers: vec![],
                    closers: vec![],
                    png: vec![],
                }),
                image: None,
                scroll: 0.,
                failed: None,
                _work: Task::ready(()),
            });
            let turn = |p: &mut PageDoc, dy: f32, cx: &mut Context<DocumentView>| {
                p.wheel(ScrollDelta::Pixels(point(px(0.), px(dy))), cx);
                p.dialog.as_ref().unwrap().scroll
            };
            assert_eq!(turn(p, -5000., cx), 700., "1,000 tall in a view of 300");
            assert_eq!(turn(p, 100., cx), 600.);
        });
    }

    /// A brief of three sections and a figure, 6,000 CSS px tall, open in a
    /// view 1,200 by 900 at one logical px per CSS px.
    fn a_brief_with_sections(p: &mut PageDoc) {
        use super::super::engine::{
            ConcurSupport, LayoutHash, NotesCapability, ReadingLayout, ReadingTarget,
        };
        let target = |anchor: &str, title: &str, kind: &str, y: f32| ReadingTarget {
            anchor: anchor.into(),
            title: title.into(),
            kind: kind.into(),
            parent: None,
            words: Some(120),
            rect: Some(RectCss {
                x: 40.,
                y,
                w: 900.,
                h: 400.,
            }),
        };
        let reading = ReadingLayout {
            document: "sections-test".into(),
            revision: format!("sha256:{}", "0".repeat(64)),
            targets: vec![
                target("top", "The brief", "opening", 0.),
                target("sec-why", "01 Why", "section", 600.),
                target("fig-today", "01 · Today", "figure", 900.),
                target("sec-how", "02 How", "section", 2400.),
                target("sec-next", "03 Next", "section", 4800.),
            ],
        };
        p.exposure_clock = reading::Clock::new(&reading).ok();
        assert!(p.exposure_clock.is_some());
        let layout = PageLayout {
            page: None,
            generation: 1,
            rendered: LayoutHash {
                body: 1,
                picks: None,
            },
            geometry: Geometry {
                css_width: 1200,
                viewport_css_height: 900,
                scale: 1.,
            },
            height_css: 6000.,
            notes_file: None,
            reading_layout: Some(reading),
            capability: NotesCapability {
                notes_islands: 0,
                concurs_island: false,
                tagged: 0,
                concur: ConcurSupport::Unknown,
            },
            anchors: vec![],
            links: vec![],
            targets: Some(
                [("sec-why", 600.), ("sec-how", 2400.), ("sec-next", 4800.)]
                    .into_iter()
                    .map(|(id, top)| super::super::engine::Target {
                        id: id.into(),
                        top: Some(top),
                    })
                    .collect(),
            ),
            openers: vec![],
            dialogs: vec![],
            diagnostics: vec![],
            videos: None,
            controls: None,
            hovers: None,
        };
        let tiles = TileSet::new(&layout);
        p.current = Some(Rendered {
            layout,
            tiles,
            stale_scroll: None,
            zoom: 1.,
        });
        p.view = Some(Measured {
            origin: None,
            size: size(px(1200.), px(900.)),
            scale: 1.,
        });
    }

    /// At rest the page carries a pip for each section and nothing else: no
    /// list, nothing kept out of visible time. The pointer on the right edge
    /// opens the list, the pointer on the list keeps it, and anywhere else
    /// shuts it. The old panel was drawn at every width whether or not the
    /// reader wanted it.
    #[gpui::test]
    fn the_sections_list_opens_only_under_the_pointer_and_pips_stay(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| super::super::set_engine(cx, Err(Unavailable::Off)));
        let view = cx.new(|cx| {
            DocumentView::new(
                crate::docopen::DocTarget {
                    path: "/missing/sections-test.html".into(),
                    kind: crate::docopen::DocKind::Html,
                },
                cx,
            )
        });
        view.update(cx, |v, cx| {
            let p = page_of(v).unwrap();
            a_brief_with_sections(p);
            let frame = p.lay_reading().expect("a brief with passages");
            let labels: Vec<_> = frame.pips.iter().map(|(_, p)| p.label.clone()).collect();
            assert_eq!(labels, ["01", "02", "03"], "the figure gets no pip");
            assert_eq!((p.reading_pips, p.reading_zones.len()), (3, 3));
            assert!(frame.list.is_none() && p.reading_cover.is_none());
            // Every pip is inside the strip that holds an open list, so the
            // pointer crosses them from the rail to the list without it
            // shutting; and outside the rail, so a pip alone does not open it.
            for (b, _) in &frame.pips {
                assert!(f32::from(b.origin.x) >= 1200. - sections::EDGE, "{b:?}");
                assert!(f32::from(b.origin.x) < 1200. - sections::OPEN_EDGE, "{b:?}");
            }

            // Mid-page: still shut.
            p.hover(Some(point(px(600.), px(450.))), cx);
            assert!(!p.reading_open);
            // On a pip: lit, but the list stays shut, so whatever sits beside
            // the pips (a note button, in a narrow pane) is still reachable.
            let pip = frame.pips[0].0;
            p.hover(Some(pip.center()), cx);
            assert!(!p.reading_open);
            assert_eq!(p.reading_hot, Some(0));
            // The right edge: open, with a row for every passage.
            p.hover(Some(point(px(1196.), px(450.))), cx);
            assert!(p.reading_open);
            let frame = p.lay_reading().unwrap();
            let list = frame.list.expect("open under the pointer");
            assert_eq!(frame.rows.len(), 5);
            assert_eq!(p.reading_zones.len(), 3 + 5);
            assert_eq!(
                p.reading_cover,
                Some(PageDoc::list_bounds(list)),
                "what the list covers is kept out of visible time"
            );
            // Onto the list itself: held. Off both: shut, and nothing covered.
            p.hover(Some(point(px(list.x + 20.), px(list.y + 40.))), cx);
            assert!(p.reading_open);
            p.lay_reading();
            p.hover(Some(point(px(300.), px(450.))), cx);
            assert!(!p.reading_open);
            assert!(p.lay_reading().unwrap().list.is_none());
            assert!(p.reading_cover.is_none() && p.reading_list.is_none());
            // Leaving the view shuts it too.
            p.hover(Some(point(px(1196.), px(450.))), cx);
            p.lay_reading();
            p.hover(None, cx);
            assert!(!p.reading_open);
        });
    }

    /// A press on a pip goes to its section, and so does a press on a row of
    /// the open list; a press on the list's own ground goes nowhere and is
    /// not handed on to whatever is under it.
    #[gpui::test]
    fn a_press_on_a_pip_or_a_row_goes_to_that_section(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| super::super::set_engine(cx, Err(Unavailable::Off)));
        let view = cx.new(|cx| {
            DocumentView::new(
                crate::docopen::DocTarget {
                    path: "/missing/sections-press.html".into(),
                    kind: crate::docopen::DocKind::Html,
                },
                cx,
            )
        });
        view.update(cx, |v, cx| {
            let p = page_of(v).unwrap();
            a_brief_with_sections(p);
            let frame = p.lay_reading().unwrap();
            let (second, _) = frame.pips[1].clone();
            assert!(matches!(p.press(second.center(), None, cx), Pressed::Took));
            assert_eq!(p.scroll_css, 2400., "§02 starts 2,400 px down");

            p.hover(Some(point(px(1196.), px(450.))), cx);
            let frame = p.lay_reading().unwrap();
            let list = frame.list.unwrap();
            let (row, target) = frame.rows[4];
            assert_eq!(target, 4);
            assert!(matches!(p.press(row.center(), None, cx), Pressed::Took));
            assert_eq!(p.scroll_css, 4800.);
            let heading = point(px(list.x + 20.), px(list.y + 10.));
            assert!(matches!(p.press(heading, None, cx), Pressed::Took));
            assert_eq!(p.scroll_css, 4800., "the list's ground goes nowhere");
        });
    }

    /// Over the open list the wheel moves the list a row and leaves the page
    /// where it is; anywhere else it scrolls the page.
    #[gpui::test]
    fn the_wheel_over_the_list_moves_the_list_and_not_the_page(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| super::super::set_engine(cx, Err(Unavailable::Off)));
        let view = cx.new(|cx| {
            DocumentView::new(
                crate::docopen::DocTarget {
                    path: "/missing/sections-wheel.html".into(),
                    kind: crate::docopen::DocKind::Html,
                },
                cx,
            )
        });
        view.update(cx, |v, cx| {
            let p = page_of(v).unwrap();
            a_brief_with_sections(p);
            // A view too short for five rows, so the list has somewhere to go.
            p.view.as_mut().unwrap().size = size(px(1200.), px(240.));
            p.hover(Some(point(px(1196.), px(100.))), cx);
            let list = p.lay_reading().unwrap().list.unwrap();
            assert!(list.rows < 5, "{list:?}");
            p.hover(Some(point(px(list.x + 20.), px(list.y + 40.))), cx);
            let down = ScrollDelta::Pixels(point(px(0.), px(-60.)));
            p.wheel(down, cx);
            assert_eq!(p.scroll_css, 0., "the page stayed");
            assert_eq!(p.lay_reading().unwrap().list.unwrap().start, list.start + 1);

            p.hover(Some(point(px(300.), px(100.))), cx);
            p.lay_reading();
            p.wheel(down, cx);
            assert!(p.scroll_css > 0., "off the list, the page scrolls");
        });
    }

    fn tops(n: u32) -> Vec<u32> {
        (0..n).map(|k| k * TILE_DEV).collect()
    }

    /// A link from another document names a fragment before the brief has
    /// been laid out, so it is held until the layout arrives: the page lands
    /// on the element, over a saved place, and a fragment naming nothing
    /// leaves the page at its top. Issue 734: it used to open at the top
    /// whatever the link said.
    #[test]
    fn a_fragment_named_before_the_layout_is_landed_on_when_it_arrives() {
        use super::super::engine::Target;
        let layout = PageLayout::bare(
            5000.0,
            Some(vec![Target {
                id: "fig-02".into(),
                top: Some(3120.5),
            }]),
        );
        let fresh = || PageDoc::new(Path::new("/r/brief.html"), Err(Unavailable::Off));

        let mut page = fresh();
        page.pending_fragment = Some("fig-02".into());
        page.pending_top = Some(0.25);
        page.land(&layout);
        assert_eq!(page.scroll_css, 3120.5);
        assert_eq!(
            page.pending_fragment, None,
            "landed once, not on every layout"
        );

        let mut page = fresh();
        page.pending_fragment = Some("nowhere".into());
        page.land(&layout);
        assert_eq!(page.scroll_css, 0.0);

        let mut page = fresh();
        page.pending_top = Some(0.25);
        page.land(&layout);
        assert_eq!(page.scroll_css, 1250.0, "no fragment: the saved place");
    }

    /// A press is handed to the page at the CSS point under it: the mapping
    /// back from the view undoes [`place`] exactly, zoomed, scrolled and
    /// offset, and a point outside the view is on no part of the page.
    #[test]
    fn a_view_point_maps_back_to_the_page_point_it_was_drawn_from() {
        let map = PageToView {
            origin: point(px(12.), px(30.)),
            px_per_css: 1.25,
            scroll: px(500.),
            clip: Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(900.), px(700.)),
            },
        };
        let rect = RectCss {
            x: 64.0,
            y: 820.0,
            w: 40.0,
            h: 10.0,
        };
        let drawn = place(rect, &map).expect("on screen");
        let (x, y) = page_point(&map, drawn.origin).expect("inside the view");
        assert!(
            (x - rect.x).abs() < 1e-3 && (y - rect.y).abs() < 1e-3,
            "{x}, {y}"
        );
        assert_eq!(page_point(&map, point(px(950.), px(10.))), None);
    }

    /// Nested controls (a button inside a pressable card) take the press on
    /// the innermost, and a point on none of them is on none.
    #[test]
    fn the_smallest_rect_under_a_point_is_the_one_it_is_on() {
        let card = RectCss {
            x: 0.0,
            y: 0.0,
            w: 300.0,
            h: 200.0,
        };
        let button = RectCss {
            x: 20.0,
            y: 20.0,
            w: 60.0,
            h: 30.0,
        };
        let elsewhere = RectCss {
            x: 400.0,
            y: 0.0,
            w: 50.0,
            h: 50.0,
        };
        let rects = [card, button, elsewhere];
        assert_eq!(rect_at(&rects, (30.0, 30.0)), Some(1));
        assert_eq!(rect_at(&rects, (200.0, 150.0)), Some(0));
        assert_eq!(rect_at(&rects, (350.0, 10.0)), None);
        assert_eq!(
            rect_at(&rects, (80.0, 30.0)),
            Some(0),
            "the right edge is outside"
        );
    }

    #[test]
    fn scrolling_keeps_at_most_five_tiles_resident() {
        // The tallest brief: 13 bands. A viewport of 1,280 device rows, the
        // float's height at scale 1.6, scrolled top to bottom and back.
        let all = tops(13);
        let view_h = 1280;
        let mut resident: Vec<u32> = Vec::new();
        let mut positions: Vec<u32> = (0..=24_000).step_by(500).collect();
        positions.extend((0..=24_000).rev().step_by(700));
        for top in positions {
            let plan = plan_residency(&all, &resident, &all, top, view_h);
            resident.retain(|t| !plan.drop.contains(t));
            resident.extend(&plan.decode);
            assert!(resident.len() <= MAX_RESIDENT, "at {top}: {resident:?}");
            for t in &resident {
                let (d, _) = distance(*t, top, view_h);
                assert!(
                    d <= TILE_DEV,
                    "a band {d} rows from the view was left behind at {top}"
                );
            }
            // Everything on screen is on the GPU.
            for t in &all {
                if distance(*t, top, view_h).0 == 0 {
                    assert!(resident.contains(t), "visible band {t} missing at {top}");
                }
            }
        }
        // A tall split: 4,000 device rows spans three bands; with one either
        // side that is five, and never more.
        let plan = plan_residency(&all, &[], &all, 3000, 4000);
        assert_eq!(plan.decode.len(), 5);
        // Taller still, 6,200 rows spans four bands: all four stay, and only
        // one neighbour joins them — the nearer, here the one above (953 rows
        // off, against 1,041 below).
        let plan = plan_residency(&all, &[], &all, 3000, 6200);
        assert_eq!(plan.decode.len(), MAX_RESIDENT, "{:?}", plan.decode);
        for visible in [2048, 4096, 6144, 8192] {
            assert!(plan.decode.contains(&visible), "{visible} is on screen");
        }
        assert!(plan.decode.contains(&0) && !plan.decode.contains(&10240));
    }

    #[test]
    fn the_viewports_tiles_are_asked_for_first() {
        let all = tops(13);
        // Straddling the seam between bands 5 and 6, as far from 4 as from 7.
        let top = 6 * TILE_DEV - 640;
        let plan = plan_residency(&all, &[], &[], top, 1280);
        assert_eq!(
            &plan.fetch[..2],
            &[5 * TILE_DEV, 6 * TILE_DEV],
            "on screen first"
        );
        // Then outward, nearest first, below before above at equal distance.
        assert_eq!(plan.fetch[2], 7 * TILE_DEV);
        assert_eq!(plan.fetch[3], 4 * TILE_DEV);
        assert_eq!(
            plan.fetch.len(),
            13,
            "every band is fetched, so the render can be cached whole"
        );
        let distances: Vec<u32> = plan
            .fetch
            .iter()
            .map(|t| distance(*t, top, 1280).0)
            .collect();
        assert!(distances.windows(2).all(|w| w[0] <= w[1]), "{distances:?}");
        // Nearer above than below: above comes first.
        let near_top = plan_residency(&all, &[], &[], 5 * TILE_DEV + 100, 1280);
        assert_eq!(&near_top.fetch[..2], &[5 * TILE_DEV, 4 * TILE_DEV]);
        // Nothing in hand: nothing to decode yet.
        assert!(plan.decode.is_empty());
    }

    #[test]
    fn a_note_button_sits_where_the_browser_puts_it_after_scroll_and_zoom() {
        // Scale 1.6 and zoom 1.25: an 800 px view lays the page out at 640
        // CSS px, 1.25 logical px per CSS px, 2.0 device px per CSS px. A
        // scroll of 3,000 device rows is 1,500 CSS px, 1,875 logical px.
        let (s, zoom, scroll_dev) = (1.6f32, 1.25f32, 3000.0f32);
        let map = PageToView {
            origin: point(px(40.), px(100.)),
            px_per_css: 800.0 / (800.0 / zoom),
            scroll: px(scroll_dev / s),
            clip: Bounds {
                origin: point(px(40.), px(100.)),
                size: size(px(800.), px(700.)),
            },
        };
        // notes.css puts the button 26 × 26 at the element's top right.
        let button = RectCss {
            x: 600.0,
            y: 2000.0,
            w: 26.0,
            h: 26.0,
        };
        let b = place(button, &map).expect("on screen");
        assert_eq!(b.origin.x, px(40. + 600. * 1.25));
        assert_eq!(b.origin.y, px(100. + 2000. * 1.25 - 1875.));
        assert_eq!(b.size, size(px(32.5), px(32.5)));
        // Scrolled past, it is not there to press.
        let above = RectCss { y: 100.0, ..button };
        assert!(place(above, &map).is_none());
    }

    /// Zoomed, the page is laid out in a narrower CSS column at a higher
    /// scale, as a browser zooms: text grows and re-flows, and a band is
    /// still the view's width in device pixels, so the render for the zoom
    /// is drawn at exactly the zoom and nothing is resampled. The render
    /// still up from before a zoom is drawn scaled by it at once, and one
    /// from before a resize is stretched to fill, as before there was a zoom.
    #[test]
    fn a_zoom_lays_the_page_out_narrower_at_a_higher_scale() {
        let m = Measured {
            origin: None,
            size: size(px(800.), px(600.)),
            scale: 1.6,
        };
        let at_1 = PageDoc::geometry_for(m, 1.0);
        let at_2 = PageDoc::geometry_for(m, 2.0);
        assert_eq!((at_1.css_width, at_1.viewport_css_height), (800, 600));
        assert_eq!((at_2.css_width, at_2.viewport_css_height), (400, 300));
        assert!((at_2.scale - 3.2).abs() < 1e-6, "{}", at_2.scale);
        let dev = |g: Geometry| g.css_width as f32 * g.scale;
        assert!((dev(at_1) - dev(at_2)).abs() < 1.0, "the same device width");

        assert_eq!(px_per_css(800.0, 2.0, at_2.css_width, 2.0), 2.0);
        assert!(
            (px_per_css(800.0, 2.0, at_1.css_width, 1.0) - 2.0).abs() < 1e-6,
            "the render from before the zoom, drawn at it until its successor lands"
        );
        assert_eq!(px_per_css(800.0, 1.0, 800, 1.0), 1.0);
        assert!(
            (px_per_css(900.0, 1.0, 800, 1.0) - 900.0 / 800.0).abs() < 1e-6,
            "the render from before a resize, stretched to fill"
        );
    }

    #[test]
    fn tile_edges_land_on_whole_device_pixels() {
        for s in [1.0f32, 1.25, 1.6, 2.0] {
            for origin in [0.0f32, 37.3, 211.55] {
                for scroll_dev in [0u32, 1, 3001, 20_479] {
                    let off = snap_offset(origin, s);
                    for k in 0..13 {
                        let top = off + tile_top(k * TILE_DEV, scroll_dev, s, 1.0);
                        let dev = f64::from(origin + top) * f64::from(s);
                        assert!(
                            (dev - dev.round()).abs() < 0.01,
                            "scale {s}, origin {origin}, scroll {scroll_dev}, band {k}: {dev}"
                        );
                    }
                }
            }
        }
    }

    /// A press is found where the page drew the thing pressed: through the
    /// same scroll and scale as the tiles, a dialog's own buttons before
    /// anything under them, and never on something not laid out.
    #[test]
    fn a_press_on_a_dialog_button_opens_its_dialog_and_one_on_a_link_follows_it() {
        let rect = |x, y, w, h| Some(RectCss { x, y, w, h });
        let openers = vec![Opener {
            dialog: "d-evidence".into(),
            rect: rect(20.0, 3000.0, 90.0, 28.0),
            inside: None,
        }];
        let link = |href: &str, r| Link {
            href: href.into(),
            resolved: format!("file:///r/brief.html{href}"),
            rect: r,
            dialog: None,
            fragment_top_css: None,
        };
        let links = vec![
            link("#sec-2", rect(20.0, 3100.0, 120.0, 18.0)),
            // Inside a closed dialog: known, keyed, and not a place.
            link("#inside", None),
        ];
        let view = Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(600.), px(800.)),
        };
        let scrolled = PageToView {
            origin: point(px(0.), px(0.)),
            px_per_css: 1.0,
            scroll: px(2900.),
            clip: view,
        };
        let at = |x: f32, y: f32| point(px(x), px(y));
        assert_eq!(
            hit_at(&[], &openers, &links, &[], &scrolled, at(30., 110.)),
            Some(PageHit::Opener("d-evidence".into()))
        );
        assert_eq!(
            hit_at(&[], &openers, &links, &[], &scrolled, at(30., 205.)),
            Some(PageHit::Link(links[0].clone()))
        );
        assert_eq!(
            hit_at(&[], &openers, &links, &[], &scrolled, at(300., 400.)),
            None
        );
        assert_eq!(
            hit_at(&[], &openers, &links, &[], &scrolled, at(0., 0.)),
            None
        );
        // At the top of the page the button is 3,000 px below the view: a
        // press where it would be at scroll 0 finds nothing.
        let top = PageToView {
            scroll: px(0.),
            ..scrolled
        };
        assert_eq!(
            hit_at(&[], &openers, &links, &[], &top, at(30., 110.)),
            None
        );
        // In an open dialog, drawn at 0.8 px per CSS px from (40, 60): its
        // close button wins over a dialog button under the same point.
        let dialog = PageToView {
            origin: point(px(40.), px(60.)),
            px_per_css: 0.8,
            scroll: px(0.),
            clip: view,
        };
        let closer = RectCss {
            x: 500.0,
            y: 8.0,
            w: 24.0,
            h: 24.0,
        };
        let under = vec![Opener {
            dialog: "d-books".into(),
            rect: Some(closer),
            inside: Some("d-evidence".into()),
        }];
        assert_eq!(
            hit_at(&[], &under, &[], &[closer], &dialog, at(445., 70.)),
            Some(PageHit::Closer)
        );
        assert_eq!(
            hit_at(&[], &under, &[], &[], &dialog, at(445., 70.)),
            Some(PageHit::Opener("d-books".into()))
        );
    }

    /// A press on a video's box, wherever the page is scrolled and zoomed,
    /// finds the file it plays; a press beside it finds nothing; and a video
    /// a script feeds, which names no file, is not under anything, so the
    /// press goes on to whatever is behind it. Modelled on the welcome page:
    /// one film, 1,100 CSS px wide, a third of the way down.
    #[test]
    fn a_press_on_a_videos_box_finds_the_file_it_plays() {
        use crate::lang::Lang::En;
        let film = "file:///r/campaigns/out/welcome-pass-one.mp4";
        let videos = vec![
            PageVideo {
                sound: false,
                src: Some(film.into()),
                rect: Some(RectCss {
                    x: 40.0,
                    y: 1200.0,
                    w: 1100.0,
                    h: 620.0,
                }),
                unkept: None,
            },
            PageVideo {
                sound: false,
                src: None,
                rect: Some(RectCss {
                    x: 40.0,
                    y: 2400.0,
                    w: 600.0,
                    h: 340.0,
                }),
                unkept: None,
            },
        ];
        let view = Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(600.), px(800.)),
        };
        // Zoomed out to half, scrolled 400 logical px: the film's box starts
        // at 600 - 400 = 200 and its left edge at 20.
        let map = PageToView {
            origin: point(px(0.), px(0.)),
            px_per_css: 0.5,
            scroll: px(400.),
            clip: view,
        };
        let at = |x: f32, y: f32| point(px(x), px(y));
        assert_eq!(video_at(&videos, &map, at(300., 350.)), Some(film.into()));
        assert_eq!(video_at(&videos, &map, at(10., 350.)), None, "beside it");
        assert_eq!(video_at(&videos, &map, at(300., 150.)), None, "above it");
        // The fed video's box is at 1200 - 400 = 800: just off the bottom of
        // the view, so scroll it into sight before asking.
        let lower = PageToView {
            scroll: px(900.),
            ..map
        };
        assert_eq!(
            video_at(&videos, &lower, at(100., 400.)),
            None,
            "a video that names no file opens nothing"
        );
        // ...but it is under the press, and says why it opens nothing.
        let said = unplayable_at(&videos, &lower, at(100., 400.), En).expect("the fed one");
        assert!(said.contains("the page's own script"), "{said}");
        assert_eq!(
            unplayable_at(&videos, &map, at(300., 350.), En),
            None,
            "the film"
        );
        assert_eq!(
            unplayable_at(&videos, &lower, at(590., 400.), En),
            None,
            "beside it"
        );
        let refused = vec![PageVideo {
            unkept: Some("\"text/plain\" is not a video or sound TD plays".into()),
            ..videos[1].clone()
        }];
        let said = unplayable_at(&refused, &lower, at(100., 400.), En).expect("the unkept one");
        assert!(
            said.contains("could not be kept") && said.contains("text/plain"),
            "{said}"
        );
        // A sound that names no file says so as a sound, not as a video.
        let fed = vec![PageVideo {
            sound: true,
            ..videos[1].clone()
        }];
        let said = unplayable_at(&fed, &lower, at(100., 400.), En).expect("the fed sound");
        assert!(said.starts_with("this sound "), "{said}");
    }
}
