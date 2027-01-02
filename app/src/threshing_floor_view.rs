//! The Threshing Floor panel: seats a person placed, the lines between them, what
//! each seat is doing, and the window's MCP switches.
//!
//! The rules it draws live in `threshing_floor`; this file only gathers what the
//! window already knows about each seat (the agent counter's state, the size,
//! age and model vitals read from the transcript) and turns a person's gestures
//! into membership and directed lines. Seating
//! and drawing happen here and nowhere else — see
//! `only_the_threshing_floor_and_the_rail_draw_lines`.

use super::*;
use crate::surfacefeed::now_ms;
use gpui::{anchored, deferred, NavigationDirection, PathBuilder};

/// A seat's box at scale 1: place, title, latest message, program and model,
/// state and role, age and tokens, and the newest artifact. Sized for a
/// text-control skin, whose type floor lifts every line to about 11px: at
/// 248 by 156 TERMINIMALIST's artifact line sat on the bottom border.
const SEAT_W: f32 = 264.;
const SEAT_H: f32 = 184.;
const COL_GAP: f32 = 30.;
const ROW_GAP: f32 = 56.;
/// What a two-way line adds to the gap it crosses, so both labels and both
/// arrowheads have room.
const TWO_WAY_GAP: f32 = 28.;
const PAD: f32 = 14.;

/// A view over the chart, never a change to its seats or permissions. Bounds
/// are measured at prepaint; before then the pointer anchor is unavailable.
const MIN_ZOOM: f32 = 0.2;
const MAX_ZOOM: f32 = 2.5;

pub(crate) struct FloorViewport {
    zoom: f32,
    /// A direction press holds the visible card positions until reset or close.
    direction_layout: Option<(threshing_floor::OrgId, Vec<threshing_floor::Placed>)>,
    offset: Point<Pixels>,
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
}

impl Default for FloorViewport {
    fn default() -> Self {
        Self {
            zoom: 1.,
            direction_layout: None,
            offset: point(px(0.), px(0.)),
            drag: None,
            bounds: Default::default(),
        }
    }
}

impl FloorViewport {
    fn reset(&mut self) {
        self.zoom = 1.;
        self.direction_layout = None;
        self.offset = point(px(0.), px(0.));
        self.drag = None;
    }

    /// Zoom out (never in) until a world of `world` map units fits `bounds`,
    /// then put the map point `at` in the middle. `scale` is the grade's UI
    /// scale, the factor between map units and pixels at zoom 1.
    fn center_on(&mut self, bounds: Bounds<Pixels>, at: (f32, f32), world: (f32, f32), scale: f32) {
        let fit = (f32::from(bounds.size.width) / (world.0 * scale))
            .min(f32::from(bounds.size.height) / (world.1 * scale))
            .clamp(MIN_ZOOM, MAX_ZOOM);
        self.zoom = self.zoom.min(fit);
        let s = scale * self.zoom;
        self.offset = point(
            bounds.size.width / 2. - px(at.0 * s),
            bounds.size.height / 2. - px(at.1 * s),
        );
    }

    fn zoom_at(&mut self, anchor: Point<Pixels>, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        let next =
            (self.zoom * 2_f32.powf(delta.clamp(-480., 480.) / 240.)).clamp(MIN_ZOOM, MAX_ZOOM);
        self.offset = anchor - (anchor - self.offset) * (next / self.zoom);
        self.zoom = next;
    }
}

/// Everything one seat shows, gathered from facts the window already has.
#[derive(Clone)]
struct PaneFacts {
    leaf: Entity<TerminalView>,
    seat: Option<threshing_floor::SeatId>,
    name: threshing_floor::PaneName,
    project: String,
    program: String,
    model: Option<String>,
    /// The effort the agent runs at, verbatim from its transcript (`MAX`, `xhigh`).
    effort: Option<String>,
    /// The agent's own latest message on its workbench: its brief, or the
    /// start of its plain reply when it wrote no brief.
    message: Option<String>,
    /// The pane's conversation is only guessed at, so its bench may hold
    /// another conversation's words: the card says so instead of quoting them.
    message_unproven: bool,
    /// Its newest artifact, how many more it has handed over, whether a
    /// person has left feedback on the newest, and what kind of thing the
    /// newest is. `None`: nothing handed over yet.
    artifact: Option<(String, usize, crate::feedback::Feedback, ArtifactKind)>,
    size: Option<u64>,
    started_ms: Option<i64>,
    state: hud::AgentState,
    access: threshing_floor::AgentAccess,
}

/// A wire the canvas is ready to stroke: its polyline, whether it bypasses a
/// copy's press limit (drawn dashed amber), and whether its target is off-limits
/// (drawn faint and dashed, granting nothing).
type Polyline = Vec<(f32, f32)>;
type WireStroke = (Polyline, bool, bool);

/// Someone related to the shown org from beyond its border: a seat in another
/// org by a line to a member, or another org by a whole-org line. Drawn in the
/// lane right of the border, one card per outsider however many lines it has.
struct Outsider {
    end: threshing_floor::End,
    links: Vec<OutLink>,
}

/// One line between an outsider and the org: the member it lands on (`None`
/// lands on the border, the whole org), its rung, and which way it points.
struct OutLink {
    inner: Option<threshing_floor::SeatId>,
    rung: Option<threshing_floor::Rung>,
    /// From inside the org out to the outsider.
    outward: bool,
}

/// One drawn connection: a polyline in chart coordinates, how it is inked,
/// and where its label chip sits.
struct Wire {
    from: threshing_floor::SeatId,
    to: threshing_floor::SeatId,
    points: Vec<(f32, f32)>,
    bypass: bool,
    /// The rung this line grants, when this build can read it — what the label
    /// chip is inked by, so the clearance reads at a glance.
    rung: Option<threshing_floor::Rung>,
    label_at: (f32, f32),
    /// Which side of a two-way line this direction's label sits on, as a unit
    /// step. A one-way line's label sits on the line, at zero.
    beside: (f32, f32),
    label: String,
    direction: &'static str,
    show_label: bool,
}

#[derive(Clone)]
struct PaneDrag {
    leaf: Entity<TerminalView>,
    title: String,
    ink: Hsla,
    bg: Hsla,
    /// Captured when the drag starts, retained through mouse-up capture.
    relation: std::rc::Rc<std::cell::Cell<bool>>,
}

#[derive(Clone)]
struct OrgDrag {
    org: threshing_floor::OrgId,
    at: std::rc::Rc<std::cell::Cell<[i32; 2]>>,
    moved: std::rc::Rc<std::cell::Cell<bool>>,
    cancelled: std::rc::Rc<std::cell::Cell<bool>>,
    rects: Vec<(threshing_floor::OrgId, f32, f32, f32, f32)>,
    title: String,
    ink: Hsla,
    bg: Hsla,
}

#[derive(Clone)]
struct RelationDrag {
    from: threshing_floor::SeatId,
    title: String,
    ink: Hsla,
    bg: Hsla,
}

/// An inexpensive drag representation. The original card keeps its dimensions.
struct DragPreview {
    title: String,
    offset: Point<Pixels>,
    ink: Hsla,
    bg: Hsla,
    tether: Option<Point<Pixels>>,
}

impl Render for DragPreview {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mouse = window.mouse_position();
        let viewport = window.viewport_size();
        if let Some(origin) = self.tether {
            let ink = self.ink;
            return div()
                .id("floor-connection-tether")
                .debug_selector(|| "floor-connection-tether".to_string())
                .relative()
                .left(self.offset.x - mouse.x)
                .top(self.offset.y - mouse.y)
                .child(
                    gpui::canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let mut path = PathBuilder::stroke(px(2.));
                            path.move_to(origin);
                            path.line_to(mouse);
                            if let Ok(path) = path.build() {
                                window.paint_path(path, ink);
                            }
                        },
                    )
                    .w(viewport.width)
                    .h(viewport.height),
                )
                .into_any_element();
        }
        // Flip beside the pointer near the panel edges so the preview remains
        // readable over the bin instead of being clipped or frosted outside it.
        let dx = if mouse.x + px(196.) > viewport.width * 0.975 - px(16.) {
            px(-196.)
        } else {
            px(16.)
        };
        let dy = if mouse.y + px(52.) > viewport.height * 0.95 - px(16.) {
            px(-52.)
        } else {
            px(8.)
        };
        div()
            .child(
                div()
                    .id("floor-drag-preview")
                    .debug_selector(|| "floor-drag-preview".to_string())
                    .relative()
                    .left(self.offset.x + dx)
                    .top(self.offset.y + dy)
                    .w(px(180.))
                    .h(px(44.))
                    .p_2()
                    .border_1()
                    .border_color(self.ink)
                    .rounded(px(5.))
                    .bg(self.bg)
                    .text_color(self.ink)
                    .text_size(px(11.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(SharedString::from(self.title.clone())),
            )
            .into_any_element()
    }
}

/// A restrained phosphor halo: stronger only over the destination under the pointer.
fn drop_glow(ink: Hsla, hovered: bool) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: ink.alpha(if hovered { 0.26 } else { 0.12 }),
        offset: point(px(0.), px(0.)),
        blur_radius: px(if hovered { 16. } else { 10. }),
        spread_radius: px(1.),
        inset: true,
    }]
}

/// Reuse the reader's GPU frosting; no overlay intercepts any drop target.
fn drag_focus() -> impl IntoElement {
    gpui::canvas(
        |bounds, window, _| {
            let sf = window.scale_factor();
            // Include the reserved drag footer below the work area.
            warp::set_focus_blur(
                [
                    f32::from(bounds.origin.x) * sf,
                    f32::from(bounds.origin.y) * sf,
                    f32::from(bounds.size.width) * sf,
                    (f32::from(bounds.size.height) + 68.) * sf,
                ],
                12. * sf,
                6. * sf,
                0.45,
                6. * sf,
            );
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

fn trash_icon(ink: Hsla) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let mut path = PathBuilder::stroke(px(1.6));
            let p = |x, y| b.origin + point(px(x), px(y));
            path.move_to(p(4., 6.));
            path.line_to(p(20., 6.));
            path.move_to(p(9., 6.));
            path.line_to(p(9., 3.));
            path.line_to(p(15., 3.));
            path.line_to(p(15., 6.));
            path.move_to(p(6., 8.));
            path.line_to(p(7., 21.));
            path.line_to(p(17., 21.));
            path.line_to(p(18., 8.));
            path.move_to(p(10., 10.));
            path.line_to(p(10., 18.));
            path.move_to(p(14., 10.));
            path.line_to(p(14., 18.));
            if let Ok(path) = path.build() {
                window.paint_path(path, ink);
            }
        },
    )
    .size(px(24.))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RelationEnd {
    From,
    To,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RelationMember {
    Seat(threshing_floor::SeatId),
    Org(threshing_floor::OrgId),
    // A draft must not keep a closed pane or its process alive.
    Pool(gpui::WeakEntity<TerminalView>),
}

#[derive(Default)]
pub(crate) struct RelationEditor {
    actor: Option<RelationMember>,
    /// Every requested slot exists before a pane is chosen for it.
    targets: Vec<Option<RelationMember>>,
    target_slot: Option<usize>,
    targets_scroll: gpui::ScrollHandle,
    rung: Option<threshing_floor::Rung>,
    choosing: Option<RelationEnd>,
    editing: Option<(threshing_floor::SeatId, threshing_floor::SeatId)>,
    verbs_at: Option<Point<Pixels>>,
    error: Option<String>,
    labels: Vec<(RelationMember, String)>,
}

impl RelationEditor {
    fn select_target_slot(&mut self, index: usize) -> bool {
        if self.editing.is_some() || !matches!(self.targets.get(index), Some(None)) {
            return false;
        }
        self.target_slot = Some(index);
        self.choosing = Some(RelationEnd::To);
        self.targets_scroll.scroll_to_item(index);
        true
    }

    fn remove_target_slot(&mut self, index: usize) {
        if self.editing.is_some() || index >= self.targets.len() {
            return;
        }
        self.targets.remove(index);
        self.target_slot = self
            .target_slot
            .and_then(|active| match active.cmp(&index) {
                std::cmp::Ordering::Less => Some(active),
                std::cmp::Ordering::Equal => self.targets.iter().position(Option::is_none),
                std::cmp::Ordering::Greater => Some(active - 1),
            });
        if let Some(active) = self.target_slot {
            self.targets_scroll.scroll_to_item(active);
        }
        self.error = None;
    }
}

struct PreparedRelationship {
    org: threshing_floor::OrgId,
    staged: Vec<(Entity<TerminalView>, threshing_floor::SeatId)>,
    pairs: Vec<(
        threshing_floor::SeatId,
        threshing_floor::SeatId,
        threshing_floor::Rung,
    )>,
}

/// `Some` means the map is open. Relationship drafts use the same
/// `RelationEditor` as an org chart.
#[derive(Default)]
pub(crate) struct SystemMap {
    /// The drawer listing every cross-org and whole-org line, with Remove.
    /// Closed by default: the canvas draws them, the drawer edits them.
    rels_open: bool,
    from_org: Option<threshing_floor::OrgId>,
    came_from: Option<threshing_floor::OrgId>,
    pending_center: bool,
    drag: Option<MapOrgDrag>,
    suppress_click: bool,
}

struct MapOrg {
    org: threshing_floor::OrgId,
    w: f32,
    h: f32,
    x: f32,
    y: f32,
    placed: Vec<threshing_floor::Placed>,
}

struct MapOrgDrag {
    org: threshing_floor::OrgId,
    start: Point<Pixels>,
    origin: (f32, f32),
    at: [i32; 2],
    active: bool,
    cancelled: std::rc::Rc<std::cell::Cell<bool>>,
}

fn map_grid(value: f32) -> i32 {
    ((value / 20.).round() * 20.).clamp(0., i32::MAX as f32) as i32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MapWireBundle {
    from: threshing_floor::OrgId,
    to: threshing_floor::OrgId,
    count: usize,
    strongest: Option<threshing_floor::Rung>,
}

fn map_wire_bundles(
    chart: &threshing_floor::Chart,
    owner: impl Fn(threshing_floor::SeatId) -> Option<threshing_floor::OrgId>,
) -> Vec<MapWireBundle> {
    use threshing_floor::End;
    let mut bundles = std::collections::BTreeMap::<(u64, u64), MapWireBundle>::new();
    let mut add = |from: threshing_floor::OrgId,
                   to: threshing_floor::OrgId,
                   rung: Option<threshing_floor::Rung>| {
        if from == to {
            return;
        }
        let bundle = bundles.entry((from.0, to.0)).or_insert(MapWireBundle {
            from,
            to,
            count: 0,
            strongest: None,
        });
        bundle.count += 1;
        bundle.strongest = bundle.strongest.max(rung);
    };
    for line in chart.saved() {
        if let (Some(from), Some(to)) = (owner(line.from), owner(line.to)) {
            add(from, to, line.rung.known());
        }
    }
    for line in chart.org_lines() {
        let org_of = |end: End| match end {
            End::Org { org } => Some(org),
            End::Seat(seat) => owner(seat),
        };
        if let (Some(from), Some(to)) = (org_of(line.from), org_of(line.to)) {
            add(from, to, line.rung.known());
        }
    }
    bundles.into_values().collect()
}

fn map_wire_chip(base: String, count: usize) -> String {
    if count > 1 {
        format!("{base} ×{count}")
    } else {
        base
    }
}

fn map_drop_position(
    at: [i32; 2],
    moving: threshing_floor::OrgId,
    rects: &[(threshing_floor::OrgId, f32, f32, f32, f32)],
) -> [i32; 2] {
    let Some((_, _, _, w, h)) = rects.iter().find(|r| r.0 == moving).copied() else {
        return at;
    };
    let mut x = at[0].max(0) as f32;
    let mut y = at[1].max(0) as f32;
    for _ in 0..128 {
        let Some((_, ox, oy, ow, oh)) = rects.iter().find(|(id, ox, oy, ow, oh)| {
            *id != moving
                && x < ox + ow + 24.
                && x + w + 24. > *ox
                && y < oy + oh + 24.
                && y + h + 24. > *oy
        }) else {
            return [x as i32, y as i32];
        };
        let mut choices = vec![
            (((ox + ow + 24.) / 20.).ceil() * 20., y),
            (x, ((oy + oh + 24.) / 20.).ceil() * 20.),
        ];
        let left = ((ox - w - 24.) / 20.).floor() * 20.;
        let above = ((oy - h - 24.) / 20.).floor() * 20.;
        if left >= 0. {
            choices.push((left, y));
        }
        if above >= 0. {
            choices.push((x, above));
        }
        let (next_x, next_y) = choices
            .into_iter()
            .min_by(|a, b| {
                ((a.0 - x).abs() + (a.1 - y).abs()).total_cmp(&((b.0 - x).abs() + (b.1 - y).abs()))
            })
            .unwrap();
        x = next_x;
        y = next_y;
    }
    // A crowded or malformed saved map cannot trap the drag forever.
    [
        x as i32,
        map_grid(rects.iter().map(|r| r.2 + r.4 + 70.).fold(y, f32::max)),
    ]
}

/// What a pane card dropped onto a *different* org can become. Dropping used to
/// move the agent silently; this opens a choice at the drop so the same gesture
/// can build a relationship instead. `seat` is the dragged agent's own seat (it
/// must be seated to relate — a loose pane just moves in); `org` is where it
/// landed. `Some` means the popup is open. Routing only: every route below
/// reuses an existing mutation.
pub(crate) struct DropChoice {
    leaf: Entity<TerminalView>,
    seat: threshing_floor::SeatId,
    org: threshing_floor::OrgId,
    stage: DropStage,
}

/// The drop popup walks three routes. `Choosing` is the fork; the two relate
/// routes each gather a rung — and, for a member, which member of the target
/// org — before the line is drawn.
enum DropStage {
    Choosing,
    RelateOrg {
        rung: Option<threshing_floor::Rung>,
    },
    RelateMember {
        member: Option<threshing_floor::SeatId>,
        rung: Option<threshing_floor::Rung>,
    },
}

/// What an artifact is, as its card says it: the file's own extension
/// (`mp4`, `html`, `md`) when it has one, `file` when it has none, `link` for
/// a web address. Read from the address alone, so a render never touches the
/// disk to say it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ArtifactKind {
    Extension(String),
    File,
    Link,
}

impl ArtifactKind {
    fn of(href: &str) -> Self {
        let Some(path) = crate::handover::file_path(href) else {
            return Self::Link;
        };
        path.extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .map_or(Self::File, |e| Self::Extension(e.to_ascii_lowercase()))
    }

    fn word(&self, ui: &lang::Chrome) -> String {
        match self {
            Self::Extension(ext) => ext.clone(),
            Self::File => ui.floor_artifact_file.to_string(),
            Self::Link => ui.floor_artifact_link.to_string(),
        }
    }
}

/// Spaces match independent words anywhere in the name. Colons address
/// project:tab:pane; empty segments leave that field unrestricted.
fn pane_search_score(project: &str, name: &threshing_floor::PaneName, query: &str) -> Option<i64> {
    let query = query.trim().to_lowercase();
    let score = |hay: &str, query: &str| -> Option<i64> {
        let hay = hay.to_lowercase();
        query.split_whitespace().try_fold(0, |sum, word| {
            pane::fuzzy_match(&hay, word).map(|(n, _)| sum + n)
        })
    };
    if query.contains(':') {
        let header = if name.header.is_empty() {
            &name.tab
        } else {
            &name.header
        };
        let fields = [project, &name.tab, header];
        let parts: Vec<_> = query.split(':').collect();
        if parts.len() > fields.len() {
            return None;
        }
        parts
            .iter()
            .zip(fields)
            .try_fold(0, |sum, (query, hay)| score(hay, query).map(|n| sum + n))
    } else {
        score(
            &format!("{project} {} {} {}", name.outer, name.tab, name.header),
            &query,
        )
    }
}

/// Wall-clock age since the conversation's first recorded timestamp. No
/// timestamp (or one in the future) remains unknown, including after resume.
fn session_age(started_ms: Option<i64>, now_ms: i64) -> Option<String> {
    let seconds = u64::try_from(now_ms.checked_sub(started_ms?)?).ok()? / 1000;
    Some(match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
        _ => format!("{}d {}h", seconds / 86400, seconds % 86400 / 3600),
    })
}

impl Workspace {
    /// The Threshing Floor, when it is open. Drawn flat over the panes (see the
    /// warped-surface table), closed by a click outside it or by Esc.
    pub(crate) fn render_threshing_floor(
        &self,
        th: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if !self.threshing_floor {
            return None;
        }
        let sk = skin::for_theme(cx, th, th.grade.scale);
        let ui = self.lang.strings().ui;
        let lang = self.lang;
        let dragging = self.floor_drag().filter(|_| cx.has_active_drag());
        let removing = self.floor_tether.is_none()
            && dragging.is_some_and(|leaf| leaf.read(cx).seat.is_some());
        let drag_active = dragging.is_some() && self.floor_tether.is_none();
        let chart_active = drag_active && self.floor_org.is_some();

        // ---- gather: seated panes, and every pane off the chart ----
        let mut seats: Vec<PaneFacts> = Vec::new();
        let mut loose: Vec<PaneFacts> = Vec::new();
        let query = self.threshing_floor_query.text();
        let mut total = 0;
        let map_open = self.floor_map.is_some();
        let mut map_facts: Vec<PaneFacts> = Vec::new();
        let mut map_keys: std::collections::HashMap<threshing_floor::SeatId, (String, String)> =
            std::collections::HashMap::new();
        for (ti, tab) in self.tabs.iter().enumerate() {
            let project = self
                .place_of(ti)
                .project
                .and_then(|id| self.project_at(id))
                .and_then(|p| p.name.clone())
                .unwrap_or_default();
            let spine = self.spine_path(ti);
            let mut leaves = vec![];
            tab.root.leaves(&mut leaves);
            for leaf in leaves {
                let v = leaf.read(cx);
                let name = threshing_floor::PaneName::new(&spine, &v.header_title());
                // The search narrows the pool only; the chart always shows the
                // whole org, so typing never hides a member or its lines.
                let org = v.seat.and_then(|seat| self.floor_orgs.owner(seat));
                let charted = org.is_some() && org == self.floor_org;
                // The pool's count is its own: the panes it would list with
                // nothing typed (off every org), or with a query, every pane
                // off this chart, and how many of those the query keeps.
                if !charted && (org.is_none() || !query.trim().is_empty()) {
                    total += 1;
                }
                let matches = pane_search_score(&project, &name, &query).is_some();
                // The System Map draws every seated pane, whatever is typed.
                let on_map = v.seat.filter(|seat| self.floor_orgs.has_membership(*seat));
                if let Some(seat) = on_map {
                    map_keys
                        .entry(seat)
                        .or_insert_with(|| (project.clone(), name.full()));
                }
                let mapped = map_open && on_map.is_some();
                if !charted && !matches && !mapped {
                    continue;
                }
                let vit = v
                    .mode
                    .is_agent()
                    .then(|| v.shell_pid().and_then(|pid| self.agent_vitals.get(&pid)))
                    .flatten();
                let facts = PaneFacts {
                    leaf: leaf.clone(),
                    seat: v.seat,
                    name,
                    project: project.clone(),
                    program: v.program_label(),
                    model: vit.and_then(|x| x.model.clone()).or_else(|| {
                        v.sleep_record().and_then(|a| a.model.as_deref()).map(|m| {
                            crate::vitals::model_name(m).unwrap_or_else(|| m.to_uppercase())
                        })
                    }),
                    effort: vit.and_then(|x| x.effort.clone()),
                    message: v
                        .bench
                        .latest_response()
                        .map(|r| r.brief.clone().unwrap_or_else(|| r.layman.clone())),
                    message_unproven: !v.bench_is_its_own(),
                    artifact: v.handovers().newest().map(|h| {
                        (
                            h.label.clone(),
                            v.handovers().len().saturating_sub(1),
                            crate::feedback::of(&h.href),
                            ArtifactKind::of(&h.href),
                        )
                    }),
                    size: vit.and_then(|x| x.tokens),
                    started_ms: vit.and_then(|x| x.started_ms),
                    state: v.agent_status().state,
                    access: v.agent_access,
                };
                if mapped {
                    map_facts.push(facts.clone());
                }
                if charted {
                    seats.push(facts);
                } else if matches && (org.is_none() || !query.trim().is_empty()) {
                    loose.push(facts);
                }
            }
        }
        loose.sort_by_key(|f| std::cmp::Reverse(pane_search_score(&f.project, &f.name, &query)));
        let shown = loose.len();

        // ---- lay the chart out ----
        let chrome_sk = sk;
        let ui_scale = th.grade.scale.clamp(0.7, 1.6);
        let s = ui_scale * self.floor_view.zoom;
        let mut sk = chrome_sk.clone();
        sk.scale *= self.floor_view.zoom;
        sk.type_scale *= self.floor_view.zoom;
        let (sw, sh, cg, rg, pad) = (SEAT_W * s, SEAT_H * s, COL_GAP * s, ROW_GAP * s, PAD * s);
        let missing: Vec<_> = self
            .floor_org
            .and_then(|id| self.floor_orgs.get(id))
            .into_iter()
            .flat_map(|o| o.seats.iter())
            .copied()
            .filter(|seat| {
                query.trim().is_empty() && self.threshing_floor_seat_leaf(*seat, cx).is_none()
            })
            .collect();
        let mut keys: Vec<(threshing_floor::SeatId, String, String)> = seats
            .iter()
            .filter_map(|f| f.seat.map(|seat| (seat, f.project.clone(), f.name.full())))
            .collect();
        keys.extend(
            missing
                .iter()
                .map(|seat| (*seat, String::new(), ui.floor_unavailable.to_string())),
        );
        let placed = self
            .floor_view
            .direction_layout
            .as_ref()
            .filter(|(org, placed)| {
                Some(*org) == self.floor_org
                    && placed.len() == keys.len()
                    && keys
                        .iter()
                        .all(|(seat, _, _)| placed.iter().any(|p| p.seat == *seat))
            })
            .map(|(_, placed)| placed.clone())
            .unwrap_or_else(|| threshing_floor::layout(&keys, &self.chart));
        // Room above the first row for the border's name.
        let top = pad + 18. * s;
        let rows = placed.iter().map(|p| p.row + 1).max().unwrap_or(0);
        let row_of = |seat| placed.iter().find(|p| p.seat == seat).map(|p| p.row);
        let two_way_rows: Vec<(usize, usize)> = self
            .chart
            .saved()
            .iter()
            .filter(|l| {
                self.chart
                    .line(l.to, l.from)
                    .is_some_and(|back| back.rung != l.rung || back.prompts_left != l.prompts_left)
            })
            .filter_map(|l| Some((row_of(l.from)?, row_of(l.to)?)))
            .collect();
        let row_room = two_way_row_room(rows, &two_way_rows, TWO_WAY_GAP * s);
        // Rows open one gap at a time; columns sit on a shared pitch, so a
        // two-way line along a row opens them all.
        let cg = cg
            + if two_way_rows.iter().any(|(a, b)| a == b) {
                TWO_WAY_GAP * s
            } else {
                0.
            };
        let at = |seat: threshing_floor::SeatId| -> Option<(f32, f32)> {
            placed.iter().find(|p| p.seat == seat).map(|p| {
                (
                    pad + p.col * (sw + cg),
                    top + p.row as f32 * (sh + rg) + row_room[p.row],
                )
            })
        };
        let cols = placed.iter().map(|p| p.col + 1.).fold(0., f32::max);
        let all_room = row_room.last().copied().unwrap_or(0.);
        let chart_w = (pad * 2. + cols * (sw + cg) - cg).max(420. * s);
        let mut chart_h = (top + pad + rows as f32 * (sh + rg) - rg + all_room).max(sh + top + pad);
        let mut chart_w = chart_w;

        // ---- the border, and who stands outside it ----
        // The org is a region: a solid border round its seats, wearing its
        // name. Whoever is related to it from beyond stands in a lane to the
        // right. A line to one member lands on that card; a line to the whole
        // org lands on the border.
        let inside = |seat: threshing_floor::SeatId| at(seat).is_some();
        let mut outsiders: Vec<Outsider> = Vec::new();
        let mut meet = |end: threshing_floor::End, link: OutLink| match outsiders
            .iter_mut()
            .find(|o| o.end == end)
        {
            Some(o) => o.links.push(link),
            None => outsiders.push(Outsider {
                end,
                links: vec![link],
            }),
        };
        if self.floor_org.is_some() {
            for l in self.chart.saved() {
                match (inside(l.from), inside(l.to)) {
                    (true, false) => meet(
                        threshing_floor::End::Seat(l.to),
                        OutLink {
                            inner: Some(l.from),
                            rung: l.rung.known(),
                            outward: true,
                        },
                    ),
                    (false, true) => meet(
                        threshing_floor::End::Seat(l.from),
                        OutLink {
                            inner: Some(l.to),
                            rung: l.rung.known(),
                            outward: false,
                        },
                    ),
                    _ => {}
                }
            }
            let end_in = |e: &threshing_floor::End| match e {
                threshing_floor::End::Seat(seat) => inside(*seat),
                threshing_floor::End::Org { org } => Some(*org) == self.floor_org,
            };
            for l in self.chart.org_lines() {
                let (from_in, to_in) = (end_in(&l.from), end_in(&l.to));
                if from_in == to_in {
                    continue;
                }
                let (inner, outer) = if from_in {
                    (l.from, l.to)
                } else {
                    (l.to, l.from)
                };
                meet(
                    outer,
                    OutLink {
                        inner: match inner {
                            threshing_floor::End::Seat(seat) => Some(seat),
                            threshing_floor::End::Org { .. } => None,
                        },
                        rung: l.rung.known(),
                        outward: from_in,
                    },
                );
            }
        }
        let border = self.floor_org.map(|_| {
            let x0 = pad * 0.4;
            let y0 = pad * 0.4;
            let x1 = (pad + cols * (sw + cg) - cg + pad * 0.6).max(x0 + sw + pad);
            let y1 =
                (top + rows as f32 * (sh + rg) - rg + all_room + pad * 0.6).max(top + sh * 0.5);
            (x0, y0, x1, y1)
        });
        let (ow, oh, og) = (sw * 0.95, 64. * s, 14. * s);
        let lane_x = border.map_or(pad, |(_, _, x1, _)| x1 + 48. * s);
        let out_at = |i: usize| (lane_x, top + i as f32 * (oh + og));
        if !outsiders.is_empty() {
            chart_w = chart_w.max(lane_x + ow + pad);
            let (_, y) = out_at(outsiders.len() - 1);
            chart_h = chart_h.max(y + oh + pad);
        }

        let rung_word = |r: threshing_floor::Rung| match r {
            threshing_floor::Rung::See => ui.floor_rung_see,
            threshing_floor::Rung::Read => ui.floor_rung_read,
            threshing_floor::Rung::Ask => ui.floor_rung_ask,
            threshing_floor::Rung::Prompt => ui.floor_rung_prompt,
        };
        let wires: Vec<Wire> =
            self.chart
                .saved()
                .iter()
                .filter_map(|l| {
                    let (fx, fy) = at(l.from)?;
                    let (tx, ty) = at(l.to)?;
                    // The wire reads as a sentence fragment with a direction — "may
                    // prompt \u{2192}" — so the relationship, not just a bare word,
                    // shows on the line. A bypass keeps its remaining-count; a word
                    // this build cannot read is drawn as "?", granting nothing.
                    let label = match (l.rung.known(), l.prompts_left) {
                        (Some(r), None) => lang::fill(ui.floor_rel_wire, &[("rung", rung_word(r))]),
                        (Some(r), Some(n)) => format!(
                            "{} · {}",
                            lang::fill(ui.floor_rel_wire, &[("rung", rung_word(r))]),
                            lang::fill(ui.floor_bypass, &[("n", &n.to_string())])
                        ),
                        (None, _) => lang::fill(ui.floor_rel_wire, &[("rung", ui.floor_unknown)]),
                    };
                    let two_way = self.chart.line(l.to, l.from).is_some();
                    let route = line_route((fx, fy), (tx, ty), two_way, sw, sh, cg, rg);
                    // Equal grants share one chip; asymmetric grants stay visible.
                    let shared = self.chart.line(l.to, l.from).is_some_and(|back| {
                        back.rung == l.rung && back.prompts_left == l.prompts_left
                    });
                    let direction = if shared {
                        match arrival_arrow(&route.points) {
                            "↑" | "↓" => "↕",
                            _ => "↔",
                        }
                    } else {
                        arrival_arrow(&route.points)
                    };
                    let label = label.replace('\u{2192}', "").trim().to_string();
                    Some(Wire {
                        from: l.from,
                        to: l.to,
                        points: route.points,
                        bypass: l.is_bypass(),
                        rung: l.rung.known(),
                        label_at: route.label_at,
                        beside: if shared { (0., 0.) } else { route.beside },
                        label,
                        direction,
                        show_label: !shared || l.from.0 < l.to.0,
                    })
                })
                .collect();

        // ---- the chart: wires on a canvas, seats and labels over it ----
        let line_ink = th.accent;
        let bypass_ink = th.ansi[3];
        // Off-limits beats every line, so a line INTO an off-limits seat grants
        // nothing — draw it faint and dashed rather than live accent, or the chart
        // reads as a working Read/Ask into a pane the person has walled off.
        let hidden_ink = th.faint;
        let off_limits: std::collections::HashSet<threshing_floor::SeatId> = seats
            .iter()
            .filter(|f| matches!(f.access, threshing_floor::AgentAccess::OffLimits))
            .filter_map(|f| f.seat)
            .collect();
        let mut paths: Vec<WireStroke> = wires
            .iter()
            .map(|w| (w.points.clone(), w.bypass, off_limits.contains(&w.to)))
            .collect();
        // An outsider's lines run down out of the member card into the row
        // gap, along it past the border, then across into the lane; a line to
        // the whole org leaves the border itself. The arrow keeps the line's
        // own direction.
        if let Some((_, by0, bx1, by1)) = border {
            let gutter = bx1 + 22. * s;
            for (i, o) in outsiders.iter().enumerate() {
                let (ox, oy) = out_at(i);
                let mid = oy + oh / 2.;
                for (k, link) in o.links.iter().enumerate() {
                    let lane = gutter + k as f32 * 4. * s;
                    let mut pts = match link.inner.and_then(at) {
                        Some((mx, my)) => {
                            let cx_ = mx + sw / 2.;
                            let ch = my + sh + rg * 0.72;
                            vec![
                                (cx_, my + sh),
                                (cx_, ch),
                                (lane, ch),
                                (lane, mid),
                                (ox, mid),
                            ]
                        }
                        None => {
                            let y = mid.clamp(by0 + 12. * s, by1 - 12. * s);
                            vec![(bx1, y), (lane, y), (lane, mid), (ox, mid)]
                        }
                    };
                    if !link.outward {
                        pts.reverse();
                    }
                    paths.push((pts, false, false));
                }
            }
        }
        let canvas = gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                for (pts, bypass, ineffective) in &paths {
                    let ink = if *ineffective {
                        hidden_ink
                    } else if *bypass {
                        bypass_ink
                    } else {
                        line_ink
                    };
                    // A line to a walled-off pane is drawn dashed, like a bypass,
                    // to read as "not a live grant".
                    stroke_wire(bounds, pts, ink, *bypass || *ineffective, window);
                }
            },
        )
        .absolute()
        .inset_0();

        let pick = self.threshing_floor_pick;
        let mut chart = div()
            .absolute()
            .left(self.floor_view.offset.x)
            .top(self.floor_view.offset.y)
            .flex_none()
            .w(px(chart_w))
            .h(px(chart_h))
            .child(canvas);
        if let (Some((x0, y0, x1, y1)), Some(org)) = (border, self.floor_org) {
            let ink = th.ansi[6];
            chart = chart.child(
                div()
                    .id("floor-org-border")
                    .debug_selector(|| "floor-org-border".to_string())
                    .absolute()
                    .left(px(x0))
                    .top(px(y0))
                    .w(px(x1 - x0))
                    .h(px(y1 - y0))
                    .rounded(sk.rad_raw(8.))
                    .border_1()
                    .border_color(ink.alpha(0.55))
                    .bg(ink.alpha(0.025))
                    .child(
                        div()
                            .absolute()
                            .left(px(10. * s))
                            .top(px(4. * s))
                            .text_size(sk.text_px(8.5))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(ink)
                            .child(SharedString::from(format!(
                                "\u{25a3} {}",
                                self.threshing_floor_org_label(org).to_uppercase()
                            ))),
                    ),
            );
        }
        if !outsiders.is_empty() {
            chart = chart.child(
                div()
                    .absolute()
                    .left(px(lane_x))
                    .top(px(top - 14. * s))
                    .text_size(sk.text_px(8.))
                    .text_color(th.text.alpha(0.55))
                    .child(SharedString::from(ui.floor_outside.to_string())),
            );
        }
        for (i, o) in outsiders.iter().enumerate() {
            let (ox, oy) = out_at(i);
            let (name, home, open) = match o.end {
                threshing_floor::End::Seat(seat) => {
                    let org = self.floor_orgs.owner(seat);
                    (
                        self.threshing_floor_seat_label(seat, cx),
                        org.map_or_else(
                            || ui.floor_unknown.to_string(),
                            |o| self.threshing_floor_org_label(o),
                        ),
                        org,
                    )
                }
                threshing_floor::End::Org { org } => (
                    format!("\u{25c7} {}", self.threshing_floor_org_label(org)),
                    ui.floor_whole_org.to_string(),
                    Some(org),
                ),
            };
            let first = &o.links[0];
            let wire = lang::fill(
                ui.floor_rel_wire,
                &[(
                    "rung",
                    first.rung.map_or(ui.floor_unknown, |r| rung_word(r)),
                )],
            );
            let member = first.inner.map_or_else(
                || {
                    self.floor_org
                        .map(|o| self.threshing_floor_org_label(o))
                        .unwrap_or_default()
                },
                |seat| self.threshing_floor_seat_label(seat, cx),
            );
            let mut sentence = if first.outward {
                format!("{member} {wire}")
            } else {
                format!("{wire} {member}")
            };
            if o.links.len() > 1 {
                sentence.push_str(&format!(" +{}", o.links.len() - 1));
            }
            let id = match o.end {
                threshing_floor::End::Seat(seat) => format!("floor-outside-seat-{}", seat.0),
                threshing_floor::End::Org { org } => format!("floor-outside-org-{}", org.0),
            };
            let sel = id.clone();
            chart = chart.child(
                div()
                    .id(SharedString::from(id))
                    .debug_selector(move || sel.clone())
                    .absolute()
                    .left(px(ox))
                    .top(px(oy))
                    .w(px(ow))
                    .h(px(oh))
                    .px(px(8. * s))
                    .py(px(5. * s))
                    .flex()
                    .flex_col()
                    .gap(px(2. * s))
                    .overflow_hidden()
                    .rounded(sk.rad_raw(4.))
                    .border_1()
                    .border_color(th.ansi[4].alpha(0.6))
                    .bg(darken(th.surface, 0.5))
                    .cursor_pointer()
                    .child(
                        div()
                            .text_size(sk.text_px(8.))
                            .text_color(th.text.alpha(0.55))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(SharedString::from(home)),
                    )
                    .child(
                        div()
                            .text_size(sk.text_px(9.5))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(th.text)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(SharedString::from(name)),
                    )
                    .child(
                        div()
                            .text_size(sk.text_px(8.))
                            .text_color(th.text.alpha(0.7))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(SharedString::from(sentence)),
                    )
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(org) = open {
                            ws.threshing_floor_open_org(org, cx);
                        }
                    })),
            );
        }
        if seats.is_empty() && missing.is_empty() && query.trim().is_empty() {
            chart = chart.child(
                div()
                    .debug_selector(|| "floor-org-empty-hint".to_string())
                    .absolute()
                    .left(px(pad))
                    .top(px(pad))
                    .w(px(chart_w - pad * 2.))
                    .text_color(th.text.alpha(0.6))
                    .child(SharedString::from(
                        if self.floor_org.is_some() {
                            ui.floor_org_drop
                        } else {
                            ui.floor_org_empty
                        }
                        .to_string(),
                    )),
            );
        }
        for f in &seats {
            let Some(seat) = f.seat else { continue };
            let Some((x, y)) = at(seat) else { continue };
            let member = RelationMember::Seat(seat);
            let picked = pick == Some(seat)
                || self.floor_relation.as_ref().is_some_and(|e| {
                    e.actor.as_ref() == Some(&member)
                        || e.targets.iter().flatten().any(|m| m == &member)
                });
            let state_ink = agent_state_glow(th, th.accent, f.state);
            let role = match self.chart.role_of(seat) {
                threshing_floor::Role::Orchestrator => ui.floor_role_orchestrator,
                threshing_floor::Role::Manager => ui.floor_role_manager,
                threshing_floor::Role::Worker => ui.floor_role_worker,
                threshing_floor::Role::Alone => ui.floor_role_alone,
            };
            // A pane a person promoted wears a star before its role: the role
            // word is what its lines make it, the star is what it may do.
            let role = if self.team.orchestrators.contains(&seat) {
                format!("\u{2605} {role}")
            } else {
                role.to_string()
            };
            let second = model_line(
                &f.program,
                f.model.as_deref(),
                f.effort.as_deref(),
                ui.floor_model_unknown,
            );
            // Off-limits is the strongest position and must show on the card,
            // beside the state where the eye already goes: the person set it to
            // hide the pane from every agent, line or no.
            let badge = match f.access {
                threshing_floor::AgentAccess::OffLimits => {
                    Some(self.lang.strings().parts.pane_off_limits_badge)
                }
                threshing_floor::AgentAccess::ReadOnly => {
                    Some(self.lang.strings().parts.pane_read_only_badge)
                }
                _ => None,
            };
            let state_line = match badge {
                Some(b) => format!("\u{25cf} {} · {role} · {b}", f.state.label_in(lang)),
                None => format!("\u{25cf} {} · {role}", f.state.label_in(lang)),
            };
            let produced = f.artifact.is_some();
            // A header that only says "shell", or repeats the tab, adds a line
            // and no information.
            let header = {
                let h = f.name.header.trim();
                (!h.is_empty() && !h.eq_ignore_ascii_case("shell") && h != f.name.tab.trim())
                    .then(|| h.to_string())
            };
            // A guessed binding is said as such, never quoted (Bond::Guess).
            let message = if f.message_unproven {
                Some(ui.floor_conversation_unknown.to_string())
            } else {
                f.message
                    .as_deref()
                    .and_then(|m| m.lines().map(str::trim).find(|l| !l.is_empty()))
                    .map(str::to_string)
            };
            let message_ink = if f.message_unproven {
                th.text.alpha(0.45)
            } else {
                th.text.alpha(0.85)
            };
            let pane_drag = PaneDrag {
                leaf: f.leaf.clone(),
                title: f.name.tab.clone(),
                ink: th.accent,
                bg: th.surface,
                relation: Default::default(),
            };
            let rel_drag = RelationDrag {
                from: seat,
                title: format!("{} →", f.name.tab),
                ink: th.accent,
                bg: th.surface,
            };
            let drop_ink = th.accent;
            chart = chart.child(
                div()
                    .id(SharedString::from(format!("floor-seat-{}", seat.0)))
                    .debug_selector(move || format!("floor-seat-{}", seat.0))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(sw))
                    .h(px(sh))
                    .px(px(12. * s))
                    .py(px(9. * s))
                    .rounded(sk.rad_raw(7.))
                    .border_1()
                    // Nothing handed over yet wears the theme's accent: a fact
                    // about the work, drawn as an accent and never as an alarm.
                    .border_color(if picked {
                        th.complement
                    } else if produced {
                        th.text.alpha(0.28)
                    } else {
                        th.accent.alpha(0.8)
                    })
                    .bg(darken(th.surface, 0.35))
                    .flex()
                    .flex_col()
                    .gap(px(8. * s))
                    .cursor(gpui::CursorStyle::OpenHand)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(
                        dragging == Some(&f.leaf) && self.floor_tether.is_none(),
                        |d| d.opacity(0.35),
                    )
                    .hover(|d| d.border_color(th.accent))
                    .on_drag(pane_drag, {
                        let ws = cx.entity().downgrade();
                        move |d: &PaneDrag, position, window: &mut Window, cx: &mut App| {
                            d.relation.set(window.modifiers().alt);
                            let tether = d.relation.get().then(|| window.mouse_position());
                            let _ = ws.update(cx, |ws, cx| {
                                ws.floor_tether = tether;
                                ws.threshing_floor_begin_drag(&d.leaf, window, cx)
                            });
                            cx.new(|_| DragPreview {
                                title: d.title.clone(),
                                offset: position,
                                ink: d.ink,
                                bg: d.bg,
                                tether,
                            })
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener({
                            let leaf = f.leaf.clone();
                            move |ws, ev: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                ws.floor_context = Some((leaf.clone(), ev.position));
                                window.focus(&ws.focus_handle, cx);
                                cx.notify();
                            }
                        }),
                    )
                    .drag_over::<RelationDrag>(move |style, d, _, _| {
                        if d.from != seat {
                            style.border_color(drop_ink)
                        } else {
                            style
                        }
                    })
                    .on_drop(cx.listener(move |ws, d: &RelationDrag, _, cx| {
                        ws.threshing_floor_begin_relation(Some(d.from), Some(seat), cx);
                    }))
                    .drag_over::<PaneDrag>(move |style, d, _, cx| {
                        if d.leaf.read(cx).seat != Some(seat) {
                            style
                                .border_color(drop_ink)
                                .shadow(drop_glow(drop_ink, true))
                        } else {
                            style
                        }
                    })
                    .on_drop(cx.listener(move |ws, d: &PaneDrag, _, cx| {
                        ws.threshing_floor_drop_member(d, seat, cx)
                    }))
                    // Four groups, read top to bottom: who it is, what it is doing
                    // now, what it runs on, and what it has produced. Lines in a
                    // group sit close and a wider gap falls between groups, so a
                    // sweep of the floor sorts each card before it is read. The
                    // produced row sits at the foot of every card, so it lines up
                    // from card to card.
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2. * s))
                            // Where it sits: the tab's own name is kept whole, and the
                            // levels above it are the part that clips on a narrow box.
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(sk.text_px(10.5))
                                    .when(!f.name.outer.is_empty(), |d| {
                                        // The `›` sits outside the part that clips, so
                                        // a cut group never runs into the tab's name.
                                        d.child(
                                            div()
                                                .min_w(px(0.))
                                                .truncate()
                                                .text_color(th.text.alpha(0.6))
                                                .child(SharedString::from(f.name.outer.clone())),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_color(th.text.alpha(0.6))
                                                .child("\u{a0}\u{203a}\u{a0}"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(th.text)
                                            .child(SharedString::from(f.name.tab.clone())),
                                    ),
                            )
                            .when_some(header, |d, h| {
                                d.child(
                                    div()
                                        .text_size(sk.text_px(8.5))
                                        .text_color(th.text.alpha(0.55))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(SharedString::from(h)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2. * s))
                            .when_some(message, |d, m| {
                                d.child(
                                    div()
                                        .id(SharedString::from(format!("floor-message-{}", seat.0)))
                                        .debug_selector(move || format!("floor-message-{}", seat.0))
                                        .text_size(sk.text_px(8.5))
                                        .text_color(message_ink)
                                        .min_w(px(0.))
                                        .truncate()
                                        .child(SharedString::from(m)),
                                )
                            })
                            .child(
                                div()
                                    .text_size(sk.text_px(8.5))
                                    .text_color(state_ink)
                                    .min_w(px(0.))
                                    .truncate()
                                    .child(SharedString::from(state_line)),
                            ),
                    )
                    // What it runs on sits in a sub-card of its own, gently
                    // bordered, so the model, age and size read as one reading
                    // apart from what the agent is saying and doing.
                    .child(self.threshing_floor_vitals(seat, f, &second, s, &sk, th))
                    .child(
                        div()
                            .mt_auto()
                            .pt(px(4. * s))
                            .mr(px(if sk.text_controls() { 40. } else { 30. } * s))
                            .border_t_1()
                            .border_color(th.text.alpha(0.12))
                            .flex()
                            .flex_col()
                            .gap(px(2. * s))
                            .child(
                                div()
                                    .text_size(sk.text_px(7.))
                                    .text_color(th.text.alpha(0.5))
                                    .child(SharedString::from(ui.floor_artifacts.to_string())),
                            )
                            .child(self.threshing_floor_artifact_row(f, seat, &sk, th, cx)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("floor-connect-{}", seat.0)))
                            .debug_selector(move || format!("floor-connect-{}", seat.0))
                            .absolute()
                            .right(px(7. * s))
                            .bottom(px(5. * s))
                            // The word "off" needs more room than the ring did.
                            .w(px(if sk.text_controls() { 30. } else { 24. } * s))
                            .h(px(20. * s))
                            .rounded(sk.rad_raw(4.))
                            .border_1()
                            .border_color(th.accent.alpha(0.7))
                            .text_color(th.accent)
                            .text_size(sk.text_px(12.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(sk.control("○", crate::lang::current().strings().parts.ctl_off))
                            .cursor_crosshair()
                            .on_drag(rel_drag, |d, position, window, cx| {
                                let tether = Some(window.mouse_position());
                                cx.new(|_| DragPreview {
                                    title: d.title.clone(),
                                    offset: position,
                                    ink: d.ink,
                                    bg: d.bg,
                                    tether,
                                })
                            })
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.threshing_floor_begin_relation(Some(seat), None, cx);
                            })),
                    )
                    .on_click(cx.listener(move |ws, _, _w, cx| {
                        cx.stop_propagation();
                        ws.threshing_floor_click_seat(seat, cx);
                    })),
            );
        }
        for seat in missing {
            let Some((x, y)) = at(seat) else {
                continue;
            };
            chart = chart.child(
                div()
                    .debug_selector(move || format!("floor-unavailable-{}", seat.0))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(sw))
                    .h(px(sh))
                    .px(px(12. * s))
                    .py(px(9. * s))
                    .border_1()
                    .border_color(th.text.alpha(0.3))
                    .rounded(sk.rad_raw(7.))
                    .flex()
                    .flex_col()
                    .gap(px(8. * s))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2. * s))
                            .child(
                                div()
                                    .text_size(sk.text_px(10.5))
                                    .text_color(th.text.alpha(0.75))
                                    .child(SharedString::from(ui.floor_unavailable.to_string())),
                            )
                            .child(
                                div()
                                    .text_size(sk.text_px(8.5))
                                    .text_color(th.text.alpha(0.5))
                                    .child(SharedString::from(
                                        ui.floor_unavailable_why.to_string(),
                                    )),
                            )
                            // Its pane is gone, so what it produced is not known
                            // here: said plainly, never drawn as "nothing yet".
                            .child(
                                div()
                                    .text_size(sk.text_px(8.5))
                                    .text_color(th.text.alpha(0.45))
                                    .child(SharedString::from(
                                        ui.floor_artifacts_unknown.to_string(),
                                    )),
                            ),
                    )
                    // The one thing to do with it, alone at the foot.
                    .child(
                        div().mt_auto().flex().flex_row().child(
                            Self::bezel_btn(&sk, ui.floor_unseat_btn, false)
                                .id(SharedString::from(format!("floor-forget-{}", seat.0)))
                                .on_click(cx.listener(move |ws, _, _, cx| {
                                    cx.stop_propagation();
                                    ws.chart.forget_seat(seat);
                                    ws.floor_orgs.remove(seat);
                                    ws.save(cx);
                                    cx.notify();
                                })),
                        ),
                    ),
            );
        }
        for w in wires.iter().filter(|w| w.show_label) {
            let held_layout = self.floor_org.map(|org| (org, placed.clone()));
            let (from, to) = (w.from, w.to);
            // The chip is inked by the rung, so the clearance reads at a glance:
            // prompt, which writes into the worker, in the action amber; ask in
            // full accent; the quieter rungs fainter; an unreadable word faint.
            // A bypass keeps its amber.
            let rink = if w.bypass {
                bypass_ink
            } else {
                match w.rung {
                    Some(threshing_floor::Rung::Prompt) => th.ansi[3],
                    Some(threshing_floor::Rung::Ask) => line_ink,
                    Some(threshing_floor::Rung::Read) => line_ink,
                    Some(threshing_floor::Rung::See) => line_ink.alpha(0.75),
                    None => hidden_ink,
                }
            };
            // Sized to its words, and kept inside the chart's own edges.
            let lw = (w.label.chars().count() as f32 * 6.4 + 42.) * s;
            let lx = (w.label_at.0 - lw / 2. + w.beside.0 * (lw / 2. + 3. * s))
                .clamp(2., (chart_w - lw - 2.).max(2.));
            chart = chart.child(
                div()
                    .id(SharedString::from(format!(
                        "floor-line-{}-{}",
                        from.0, to.0
                    )))
                    .debug_selector(move || format!("floor-line-{}-{}", from.0, to.0))
                    .absolute()
                    .left(px(lx))
                    .top(px(w.label_at.1 - 9. * s + w.beside.1 * 12. * s))
                    .w(px(lw))
                    .flex()
                    // Beside a line the label leans in towards it.
                    .map(|d| match w.beside.0 {
                        x if x > 0. => d.justify_start(),
                        x if x < 0. => d.justify_end(),
                        _ => d.justify_center(),
                    })
                    .child(
                        div()
                            .px(px(6. * s))
                            .rounded(sk.rad_raw(5.))
                            .bg(darken(th.surface, 0.55))
                            .border_1()
                            .border_color(rink.alpha(0.7))
                            .text_size(sk.text_px(8.))
                            .text_color(rink)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .child(SharedString::from(w.label.clone()))
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "floor-direction-{}-{}",
                                        from.0, to.0
                                    )))
                                    .debug_selector(move || {
                                        format!("floor-direction-{}-{}", from.0, to.0)
                                    })
                                    .ml(px(5. * s))
                                    .px(px(6. * s))
                                    .border_l_1()
                                    .border_color(rink.alpha(0.7))
                                    .child(w.direction)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |ws, _: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            ws.floor_view.direction_layout = held_layout.clone();
                                            ws.threshing_floor_cycle_direction(from, to, cx);
                                        }),
                                    ),
                            ),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            ws.threshing_floor_click_line(from, to, cx);
                        }),
                    ),
            );
        }

        // ---- the pane pool ----
        let sk = chrome_sk;
        let s = ui_scale;
        let sw = SEAT_W * s;
        let mut off = div()
            .w_full()
            .min_w(px(0.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_2();
        for f in &loose {
            let leaf = f.leaf.clone();
            let nav_leaf = leaf.clone();
            let is_agent = leaf.read(cx).hosts_agent();
            let owner = f.seat.and_then(|s| self.floor_orgs.owner(s));
            let pane_drag = PaneDrag {
                leaf: leaf.clone(),
                title: f.name.tab.clone(),
                ink: th.accent,
                bg: th.surface,
                relation: Default::default(),
            };
            off = off.child(
                div()
                    .id(SharedString::from(format!(
                        "floor-pane-{}",
                        leaf.entity_id().as_u64()
                    )))
                    .debug_selector({
                        let id = leaf.entity_id().as_u64();
                        move || format!("floor-pane-{id}")
                    })
                    .w_full()
                    .min_h(px(112. * s))
                    .flex_none()
                    .overflow_hidden()
                    .p_2()
                    .rounded(sk.rad_raw(7.))
                    .border_1()
                    .border_color(th.text.alpha(0.28))
                    .bg(darken(th.surface, 0.35))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(is_agent, |d| {
                        d.cursor(gpui::CursorStyle::OpenHand)
                            .when(
                                dragging == Some(&f.leaf) && self.floor_tether.is_none(),
                                |d| d.opacity(0.35),
                            )
                            .on_drag(pane_drag, {
                                let ws = cx.entity().downgrade();
                                move |d: &PaneDrag, position, window: &mut Window, cx: &mut App| {
                                    d.relation.set(window.modifiers().alt);
                                    let tether = d.relation.get().then(|| window.mouse_position());
                                    let _ = ws.update(cx, |ws, cx| {
                                        ws.floor_tether = tether;
                                        ws.threshing_floor_begin_drag(&d.leaf, window, cx)
                                    });
                                    cx.new(|_| DragPreview {
                                        title: d.title.clone(),
                                        offset: position,
                                        ink: d.ink,
                                        bg: d.bg,
                                        tether,
                                    })
                                }
                            })
                    })
                    .on_click(cx.listener({
                        let leaf = leaf.clone();
                        move |ws, _, _, cx| {
                            cx.stop_propagation();
                            if ws.floor_relation.is_some() {
                                if let Some(member) = ws.threshing_floor_member(&leaf, cx) {
                                    ws.threshing_floor_choose_member(member, cx);
                                }
                            }
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener({
                            let leaf = f.leaf.clone();
                            move |ws, ev: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                ws.floor_context = Some((leaf.clone(), ev.position));
                                window.focus(&ws.focus_handle, cx);
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::BOLD)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(th.text.alpha(0.85))
                            .child(SharedString::from(f.name.place())),
                    )
                    .child(
                        div()
                            .text_size(sk.text_px(8.5))
                            .text_color(th.text.alpha(0.8))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(SharedString::from(f.name.header.clone())),
                    )
                    .child(
                        div()
                            .text_size(sk.text_px(8.5))
                            .text_color(th.text.alpha(0.6))
                            .child(SharedString::from(f.program.clone())),
                    )
                    .when(is_agent, |d| {
                        let glyph = f.state.rail_badge();
                        let id = leaf.entity_id().as_u64();
                        let state = f.state.label();
                        d.child(
                            div()
                                .id(SharedString::from(format!("floor-pool-state-{id}")))
                                .debug_selector(move || format!("floor-pool-state-{id}-{state}"))
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_size(sk.text_px(8.5))
                                .text_color(agent_state_glow(th, th.text.alpha(0.6), f.state))
                                .child(
                                    div()
                                        .when_some(
                                            glyph
                                                .chars()
                                                .next()
                                                .and_then(|c| pane::chrome_glyph_font(c, th)),
                                            |d, family| d.font_family(family),
                                        )
                                        .child(sk.control_text(glyph)),
                                )
                                .child(f.state.label_in(self.lang)),
                        )
                    })
                    .child(self.threshing_floor_metrics(f, &sk, th))
                    .when(f.access.is_off_limits(), |d| {
                        d.child(
                            div()
                                .text_size(sk.text_px(8.5))
                                .text_color(th.faint)
                                .child(self.lang.strings().parts.pane_off_limits_badge),
                        )
                    })
                    .when(f.seat.is_some() && owner.is_none(), |d| {
                        d.child(
                            div()
                                .text_size(sk.text_px(8.5))
                                .text_color(th.text.alpha(0.6))
                                .child(SharedString::from(ui.floor_org_unknown.to_string())),
                        )
                    })
                    .when_some(owner, |d, org| {
                        d.child(
                            div()
                                .text_size(sk.text_px(8.5))
                                .text_color(th.accent)
                                .child(SharedString::from(self.threshing_floor_org_label(org))),
                        )
                    })
                    .when(is_agent && owner.is_some(), |d| {
                        let org = owner.unwrap();
                        d.child(
                            Self::bezel_btn(&sk, ui.floor_org_open, false)
                                .id(SharedString::from(format!(
                                    "floor-open-org-{}",
                                    leaf.entity_id().as_u64()
                                )))
                                .debug_selector(move || format!("floor-open-org-{}", org.0))
                                .on_click(cx.listener(move |ws, _, _, cx| {
                                    cx.stop_propagation();
                                    ws.threshing_floor_open_org(org, cx);
                                })),
                        )
                    })
                    .when(
                        is_agent && owner.is_none() && self.floor_org.is_some(),
                        |d| {
                            d.child(
                                Self::bezel_btn(
                                    &sk,
                                    if self.floor_relation.is_some() {
                                        ui.floor_rel_to
                                    } else {
                                        ui.floor_org_add
                                    },
                                    false,
                                )
                                .id(SharedString::from(format!(
                                    "floor-seat-btn-{}",
                                    leaf.entity_id().as_u64()
                                )))
                                .hover(|d| d.border_color(th.accent))
                                .on_click(cx.listener(
                                    move |ws, _, _w, cx| {
                                        cx.stop_propagation();
                                        if ws.floor_relation.is_some() {
                                            if let Some(member) =
                                                ws.threshing_floor_member(&leaf, cx)
                                            {
                                                ws.threshing_floor_choose_member(member, cx);
                                            }
                                        } else {
                                            ws.threshing_floor_seat(&leaf, cx);
                                        }
                                    },
                                )),
                            )
                        },
                    )
                    .child(
                        Self::bezel_btn(&sk, ui.floor_go_pane, false)
                            .id(SharedString::from(format!(
                                "floor-go-pane-{}",
                                nav_leaf.entity_id().as_u64()
                            )))
                            .debug_selector({
                                let id = nav_leaf.entity_id().as_u64();
                                move || format!("floor-go-pane-{id}")
                            })
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.close_threshing_floor();
                                ws.pending_jump = Some(nav_leaf.entity_id());
                                cx.notify();
                            })),
                    ),
            );
        }

        let switches = self.mcp_switch_buttons(&sk, th, "war", cx);
        // The search narrows the pool and nothing else, so it lives inside the
        // pool, under its heading.
        let search = with_tip(
            div()
                .id("threshing-floor-search")
                .debug_selector(|| "threshing-floor-search".to_string())
                .flex_none()
                .w_full()
                .h(px(24.))
                .px_2()
                .flex()
                .items_center()
                .gap_1()
                .overflow_hidden()
                .rounded(sk.rad_raw(6.))
                .border_1()
                .border_color(th.accent.alpha(0.45))
                .cursor(gpui::CursorStyle::IBeam)
                .child(render_edit_buffer(
                    &self.threshing_floor_query,
                    s,
                    th.text,
                    th.accent,
                    th.accent.alpha(0.3),
                ))
                .when(query.is_empty(), |d| {
                    d.child(
                        div()
                            .text_color(th.text.alpha(0.5))
                            .child(format!("\u{2315} {}", ui.floor_search_short)),
                    )
                })
                .child(div().flex_1())
                .when(!query.is_empty(), |d| {
                    d.child(
                        Self::bezel_btn(&sk, "\u{d7}", false)
                            .id("threshing-floor-clear")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|ws, _: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    ws.threshing_floor_query = EditBuffer::seeded("");
                                    cx.notify()
                                }),
                            ),
                    )
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|ws, _: &MouseDownEvent, w, cx| {
                        cx.stop_propagation();
                        w.focus(&ws.focus_handle, cx)
                    }),
                ),
            vec![ui.floor_tip_search.to_string()],
        );
        // One row: what you are looking at, what edits the org, what agents may
        // do, and the search. No title and no counts: the work surface's own
        // status chip already counts the agents.
        let header = div()
            .id("threshing-floor-header")
            .debug_selector(|| "threshing-floor-header".to_string())
            .flex_none()
            .min_w(px(0.))
            .child(self.threshing_floor_org_controls(&sk, th, switches, cx));
        let drop_chart_ink = th.accent;
        let map_drag_scale = th.grade.scale.clamp(0.7, 1.6) * self.floor_view.zoom;
        let view_bounds = self.floor_view.bounds.clone();
        let nav_layout = self.floor_map_layout(&map_keys);
        let world_w = nav_layout.iter().map(|o| o.x + o.w).fold(0., f32::max) + PAD;
        let world_h = nav_layout.iter().map(|o| o.y + o.h).fold(0., f32::max) + PAD;
        let middle_of = |id: threshing_floor::OrgId| {
            let o = nav_layout.iter().find(|o| o.org == id)?;
            Some((o.x + o.w / 2., o.y + o.h / 2., world_w, world_h))
        };
        let nav_org = self
            .floor_org
            .and_then(|id| middle_of(id).map(|(ox, oy, w, h)| (id, ox, oy, w, h)));
        let pending_nav = self
            .floor_map
            .as_ref()
            .and_then(|m| m.pending_center.then_some(m.came_from?))
            .and_then(middle_of);
        let nav_scale = ui_scale;
        let weak_ws = cx.entity().downgrade();
        let chart_tile = div()
            .id("floor-org-tile")
            .debug_selector(|| "floor-org-tile".to_string())
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_2()
            // The active org titles its own chart, in its own ink — a cool
            // heading distinct from the room's pink header and the green field,
            // so the board reads as "this org's chart" instead of cards adrift
            // in empty space.
            .children(self.floor_org.filter(|_| !map_open).map(|id| {
                div()
                    .id("floor-org-title")
                    .debug_selector(|| "floor-org-title".to_string())
                    .flex_none()
                    .pb_1()
                    .border_b_1()
                    .border_color(th.ansi[6].alpha(0.35))
                    .text_size(sk.text_px(13.))
                    .font_weight(gpui::FontWeight::EXTRA_BOLD)
                    .text_color(th.ansi[6])
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(SharedString::from(self.threshing_floor_org_label(id)))
                    .child(div().flex_1())
                    .child(self.threshing_floor_view_controls(&sk, cx))
            }))
            .when(map_open, |d| {
                d.child(
                    div()
                        .id("floor-map-title")
                        .debug_selector(|| "floor-map-title".to_string())
                        .flex_none()
                        .pb_1()
                        .border_b_1()
                        .border_color(th.complement.alpha(0.35))
                        .text_size(sk.text_px(13.))
                        .font_weight(gpui::FontWeight::EXTRA_BOLD)
                        .text_color(th.complement)
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(SharedString::from(format!("\u{25c7} {}", ui.floor_map)))
                        .child(div().flex_1())
                        .child(self.threshing_floor_view_controls(&sk, cx))
                        .child(with_tip(
                            Self::bezel_btn(&sk, ui.floor_map_arrange, false)
                                .id("floor-map-arrange")
                                .debug_selector(|| "floor-map-arrange".to_string())
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|ws, _, _, cx| {
                                    cx.stop_propagation();
                                    ws.floor_orgs.clear_map_at();
                                    if let Some(map) = ws.floor_map.as_mut() {
                                        map.came_from = None;
                                    }
                                    ws.save(cx);
                                    cx.notify();
                                })),
                            vec![ui.floor_tip_arrange.to_string()],
                        )),
                )
            })
            .child(
                div()
                    .id("threshing-floor-chart")
                    .debug_selector(|| "threshing-floor-chart".to_string())
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .relative()
                    .overflow_hidden()
                    .cursor(if self.floor_view.drag.is_some() {
                        gpui::CursorStyle::ClosedHand
                    } else {
                        gpui::CursorStyle::OpenHand
                    })
                    .on_scroll_wheel(cx.listener(|ws, ev: &ScrollWheelEvent, _, cx| {
                        if cx.has_active_drag() {
                            return;
                        }
                        cx.stop_propagation();
                        let delta = ev.delta.pixel_delta(px(20.));
                        if ev.modifiers.control {
                            if ws.floor_view.drag.is_none() {
                                if let Some(bounds) = ws.floor_view.bounds.get() {
                                    ws.floor_view
                                        .zoom_at(ev.position - bounds.origin, f32::from(delta.y));
                                }
                            }
                        } else {
                            ws.floor_view.offset += delta;
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|ws, ev: &MouseDownEvent, _, cx| {
                            if ev.modifiers.alt || cx.has_active_drag() {
                                return;
                            }
                            cx.stop_propagation();
                            if let Some(map) = ws.floor_map.as_mut() {
                                map.came_from = None;
                            }
                            ws.floor_view.drag = Some((ev.position, ws.floor_view.offset));
                            cx.notify();
                        }),
                    )
                    .rounded(sk.rad_raw(8.))
                    .border_1()
                    .border_color(if chart_active {
                        th.accent.alpha(0.65)
                    } else {
                        th.text.alpha(0.14)
                    })
                    .when(chart_active, |d| {
                        d.bg(th.accent.alpha(0.035))
                            .shadow(drop_glow(th.accent, false))
                    })
                    .drag_over::<PaneDrag>(move |d, _, _, _| {
                        d.border_color(drop_chart_ink)
                            .bg(drop_chart_ink.alpha(0.10))
                            .shadow(drop_glow(drop_chart_ink, true))
                    })
                    .can_drop({
                        let has_org = self.floor_org.is_some();
                        move |_, _, _| has_org
                    })
                    .on_drop(cx.listener(|ws, d: &PaneDrag, _, cx| {
                        if ws.floor_map.is_some() {
                            return;
                        }
                        if d.relation.get() {
                            return;
                        }
                        if ws.floor_relation.is_some() {
                            if let Some(member) = ws.threshing_floor_member(&d.leaf, cx) {
                                ws.threshing_floor_choose_member(member, cx);
                            }
                        } else if let Some(org) = ws.floor_org {
                            ws.threshing_floor_assign(&d.leaf, org, false, cx);
                        }
                    }))
                    .on_drop(cx.listener(|ws, d: &OrgDrag, _, cx| {
                        ws.floor_map_drop_org(d, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |ws, ev: &gpui::DragMoveEvent<OrgDrag>, _, cx| {
                            let drag = ev.drag(cx);
                            let at = drag.at.clone();
                            let moved = drag.moved.clone();
                            if ws.floor_map_move_drag(ev.event.position, map_drag_scale, cx) {
                                if let Some(pending) =
                                    ws.floor_map.as_ref().and_then(|map| map.drag.as_ref())
                                {
                                    at.set(pending.at);
                                    moved.set(pending.active);
                                }
                            }
                        },
                    ))
                    .child(
                        gpui::canvas(
                            move |bounds, _, app| {
                                view_bounds.set(Some(bounds));
                                if let Some((ox, oy, world_w, world_h)) = pending_nav {
                                    let weak_ws = weak_ws.clone();
                                    app.defer(move |app| {
                                        let _ = weak_ws.update(app, |ws, cx| {
                                            if !ws
                                                .floor_map
                                                .as_ref()
                                                .is_some_and(|m| m.pending_center)
                                            {
                                                return;
                                            }
                                            ws.floor_view.center_on(
                                                bounds,
                                                (ox, oy),
                                                (world_w, world_h),
                                                nav_scale,
                                            );
                                            if let Some(map) = ws.floor_map.as_mut() {
                                                map.pending_center = false;
                                            }
                                            cx.notify();
                                        });
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(if map_open {
                        self.floor_map_canvas(&map_facts, &map_keys, &sk, th, cx)
                            .into_any_element()
                    } else {
                        chart.into_any_element()
                    }),
            );
        let pool_tile = div()
            .id("floor-pool-tile")
            .debug_selector(|| "floor-pool-tile".to_string())
            .w(px(sw + 18.))
            .max_w(gpui::relative(0.28))
            .flex_none()
            .min_w(px(0.))
            .min_h(px(0.))
            .p_2()
            .rounded(sk.rad_raw(8.))
            .border_1()
            .border_color(if removing {
                th.accent.alpha(0.65)
            } else {
                th.text.alpha(0.14)
            })
            .when(removing, |d| {
                d.bg(th.accent.alpha(0.035))
                    .shadow(drop_glow(th.accent, false))
            })
            .drag_over::<PaneDrag>(move |style, d, _, cx| {
                if d.leaf.read(cx).seat.is_some() {
                    style
                        .border_color(drop_chart_ink)
                        .bg(drop_chart_ink.alpha(0.10))
                        .shadow(drop_glow(drop_chart_ink, true))
                } else {
                    style
                }
            })
            .on_drop(cx.listener(|ws, d: &PaneDrag, _, cx| {
                if !d.relation.get() {
                    ws.threshing_floor_unseat(&d.leaf, cx)
                }
            }))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("floor-pool-header")
                    .debug_selector(|| "floor-pool-header".to_string())
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(th.text.alpha(0.85))
                            .child(SharedString::from(format!(
                                "{} \u{b7} {}",
                                ui.floor_off_hdr,
                                lang::fill(
                                    ui.floor_results,
                                    &[("shown", &shown.to_string()), ("total", &total.to_string())],
                                )
                            ))),
                    )
                    .when(removing, |d| {
                        d.child(
                            div()
                                .text_size(sk.text_px(8.5))
                                .text_color(th.text.alpha(0.6))
                                .child(SharedString::from(ui.floor_drop_remove.to_string())),
                        )
                    })
                    .child(search),
            )
            .child(
                div()
                    .id("threshing-floor-pool")
                    .debug_selector(|| "threshing-floor-pool".to_string())
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .overflow_x_scroll()
                    .overflow_y_scroll()
                    .child(off),
            )
            // Agents on other machines: not panes of this window, so not in
            // the pool above, and reached along lines of their own.
            .children(self.far_floor_section(th, &sk, cx));
        let panel = div()
            .id("threshing-floor-panel")
            .debug_selector(|| "threshing-floor-panel".to_string())
            .size_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden()
            .p_3()
            .rounded(sk.radius_lg())
            .border_2()
            .border_color(th.accent.alpha(0.85))
            .bg(darken(th.surface, 0.6))
            .shadow(float_shadows(th.accent, th.grade.phosphor))
            .flex()
            .flex_col()
            .gap_2()
            .text_size(sk.text_px(10.))
            .text_color(th.text)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|ws, _: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                    let closed = std::mem::take(&mut ws.floor_settings);
                    if ws.threshing_floor_pick.take().is_some() || closed {
                        cx.notify();
                    }
                }),
            )
            .map(|d| sk.chrome(sk.finish(d)))
            .child(header)
            .child(
                div()
                    .id("threshing-floor-tiles")
                    .debug_selector(|| "threshing-floor-tiles".to_string())
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .relative()
                    .when(drag_active, |d| d.child(drag_focus()))
                    .child(
                        div()
                            .id("floor-workspace-column")
                            .flex_1()
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(if map_open {
                                self.floor_map_builder(&sk, th, cx).into_any_element()
                            } else {
                                self.threshing_floor_relationship_controls(&sk, th, cx)
                                    .into_any_element()
                            })
                            .child(chart_tile),
                    )
                    .child(pool_tile)
                    // The drag footer exists only while a drag is on, floating
                    // over the foot of the work surface, so the panel's bottom
                    // pad matches its top the rest of the time.
                    .when(drag_active || removing, |d| {
                        d.child(div().absolute().left_0().right_0().bottom_0().child(
                            self.threshing_floor_drag_footer(removing, drag_active, &sk, th, cx),
                        ))
                    }),
            );

        // The window frame's own scale, which sizes its bezels.
        let frame_scale = th.grade.scale;
        Some(
            div()
                .occlude()
                .absolute()
                .inset_0()
                .bg(th.bg.alpha(0.70))
                // The scrim spans the whole monitor, bezels included, so the
                // panel keeps clear of the top bar and the bottom bezel by
                // their own heights plus a margin, and fills only what is left.
                // A fraction of the scrim (it was 90 %) runs through the bottom
                // bezel on a short widescreen or a resized window.
                .pt(px((TOP_BAR_H + 10.) * frame_scale))
                .pb(px((CHROME_GLYPH + 14. + 24.) * frame_scale))
                .pl(px(28. * frame_scale))
                // The spine column down the right edge is always drawn.
                .pr(px((RIGHT_COLUMN_W + 28.) * frame_scale))
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .flex()
                .items_center()
                .justify_center()
                .on_drag_move::<PaneDrag>(|_, window, cx| {
                    cx.set_active_drag_cursor_style(gpui::CursorStyle::ClosedHand, window);
                })
                .capture_any_mouse_up(cx.listener(|ws, _, _, cx| {
                    let moved_org = ws
                        .floor_map
                        .as_mut()
                        .is_some_and(|map| map.drag.take().is_some());
                    let panning = ws.floor_view.drag.take().is_some();
                    if ws.take_floor_drag().is_some()
                        || ws.floor_tether.is_some()
                        || panning
                        || moved_org
                    {
                        ws.floor_tether = None;
                        cx.notify();
                    }
                }))
                .on_mouse_move(cx.listener(move |ws, ev: &MouseMoveEvent, _, cx| {
                    if let Some((start, offset)) = ws.floor_view.drag {
                        if ev.pressed_button == Some(MouseButton::Left) {
                            ws.floor_view.offset = offset + ev.position - start;
                        } else {
                            ws.floor_view.drag = None;
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.floor_context = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Navigate(NavigationDirection::Back),
                    cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        if ws.floor_map.is_some() || ws.floor_view.drag.is_some() {
                            return;
                        }
                        let Some((org, ox, oy, world_w, world_h)) = nav_org else {
                            return;
                        };
                        if let Some(bounds) = ws.floor_view.bounds.get() {
                            ws.floor_view.center_on(
                                bounds,
                                (ox, oy),
                                (world_w, world_h),
                                nav_scale,
                            );
                        } else {
                            ws.floor_view.offset = point(px(0.), px(0.));
                        }
                        ws.floor_map = Some(SystemMap {
                            from_org: Some(org),
                            came_from: Some(org),
                            pending_center: true,
                            ..Default::default()
                        });
                        ws.floor_relation = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Navigate(NavigationDirection::Forward),
                    cx.listener(|ws, _, _, cx| {
                        cx.stop_propagation();
                        if ws.floor_view.drag.is_some() {
                            return;
                        }
                        let Some(org) = ws
                            .floor_map
                            .as_ref()
                            .and_then(|m| m.drag.is_none().then_some(m.from_org).flatten())
                        else {
                            return;
                        };
                        if ws.floor_orgs.get(org).is_some() {
                            ws.threshing_floor_open_org(org, cx);
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|ws, _: &MouseDownEvent, window, cx| {
                        ws.close_threshing_floor();
                        ws.focus_active(window, cx);
                        cx.notify();
                    }),
                )
                .child(panel)
                .children(self.threshing_floor_context_menu(&sk, th, cx))
                .children(self.threshing_floor_verb_menu(&sk, th, cx)),
        )
    }

    fn threshing_floor_view_controls(&self, sk: &skin::Skin, cx: &mut Context<Self>) -> gpui::Div {
        let ui = self.lang.strings().ui;
        let mut controls = div().flex().items_center().gap_1().flex_none();
        for (id, glyph, word, delta) in [
            ("floor-zoom-out", "−", ui.floor_zoom_out, -60.),
            ("floor-zoom-in", "+", ui.floor_zoom_in, 60.),
        ] {
            controls = controls.child(with_tip(
                Self::bezel_btn(sk, sk.control(glyph, word), false)
                    .id(id)
                    .debug_selector(move || id.to_string())
                    // A glyph sits in a square; a word takes the width it needs.
                    .when(!sk.text_controls(), |d| d.w(px(26.)))
                    .text_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(bounds) = ws.floor_view.bounds.get() {
                            ws.floor_view.zoom_at(
                                point(bounds.size.width / 2., bounds.size.height / 2.),
                                delta,
                            );
                            cx.notify();
                        }
                    })),
                vec![self.lang.strings().ui.floor_tip_zoom.to_string()],
            ));
        }
        controls.child(with_tip(
            Self::bezel_btn(
                sk,
                &format!(
                    "{:.0}% · {}",
                    self.floor_view.zoom * 100.,
                    self.lang.strings().ui.floor_view_reset
                ),
                false,
            )
            .id("floor-view-reset")
            .debug_selector(|| "floor-view-reset".to_string())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|ws, _, _, cx| {
                cx.stop_propagation();
                ws.floor_view.reset();
                cx.notify();
            })),
            vec![self.lang.strings().ui.floor_tip_zoom.to_string()],
        ))
    }

    fn threshing_floor_begin_drag(
        &mut self,
        leaf: &Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag = Some(Drag::Floor(leaf.clone()));
        self.floor_context = None;
        self.floor_feedback = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn threshing_floor_drag_footer(
        &self,
        removing: bool,
        dragging: bool,
        sk: &skin::Skin,
        th: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let ui = self.lang.strings().ui;
        let ink = th.accent;
        div()
            .h(px(60.))
            .flex_none()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(sk.text_px(9.))
                    .text_color(th.text.alpha(0.8))
                    .child(SharedString::from(if dragging {
                        ui.floor_drag_hint.to_string()
                    } else {
                        String::new()
                    })),
            )
            .when(removing, |d| {
                d.child(
                    div()
                        .id("floor-remove-drop")
                        .debug_selector(|| "floor-remove-drop".to_string())
                        .h_full()
                        .w(px(236.))
                        .flex_none()
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_2()
                        .rounded(sk.rad_raw(8.))
                        .border_1()
                        .border_color(ink.alpha(0.65))
                        .bg(ink.alpha(0.035))
                        .shadow(drop_glow(ink, false))
                        .drag_over::<PaneDrag>(move |d, _, _, _| {
                            d.border_color(ink)
                                .bg(ink.alpha(0.14))
                                .shadow(drop_glow(ink, true))
                        })
                        .on_drop(cx.listener(|ws, d: &PaneDrag, _, cx| {
                            if !d.relation.get() {
                                ws.threshing_floor_unseat(&d.leaf, cx)
                            }
                        }))
                        .when(!sk.text_controls(), |d| d.child(trash_icon(ink)))
                        .child(
                            div()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_color(ink).child(ui.floor_remove))
                                .child(
                                    div()
                                        .text_size(sk.text_px(8.))
                                        .text_color(th.text.alpha(0.7))
                                        .child(ui.floor_access_off),
                                ),
                        ),
                )
            })
    }

    fn threshing_floor_context_menu(
        &self,
        sk: &skin::Skin,
        th: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (leaf, pos) = self.floor_context.as_ref()?;
        let ui = self.lang.strings().ui;
        let parts = self.lang.strings().parts;
        let row = |label: String| {
            div()
                .px_3()
                .py_2()
                .cursor_pointer()
                .child(label)
                .hover(|d| d.bg(th.accent.alpha(0.16)))
        };
        let mut menu = div()
            .id("floor-context-menu")
            .debug_selector(|| "floor-context-menu".to_string())
            .min_w(px(220.))
            .max_w(px(360.))
            .py_1()
            .flex()
            .flex_col()
            .occlude()
            .bg(th.surface)
            .border_1()
            .border_color(th.accent.alpha(0.7))
            .rounded(sk.rad_raw(7.))
            .text_size(sk.text_px(11.))
            .text_color(th.text)
            .shadow_md()
            .on_mouse_down_out(cx.listener(|ws, _, _, cx| {
                ws.floor_context = None;
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px_3()
                    .py_1()
                    .truncate()
                    .text_color(th.faint)
                    .child(SharedString::from(self.pane_name(leaf, cx).place())),
            );
        if leaf.read(cx).seat.is_some() {
            let leaf = leaf.clone();
            menu = menu.child(
                row(ui.floor_remove.to_string())
                    .id("floor-context-remove")
                    .debug_selector(|| "floor-context-remove".to_string())
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.threshing_floor_unseat(&leaf, cx);
                    })),
            );
        }
        for (access, label, id) in [
            (
                threshing_floor::AgentAccess::Open,
                parts.pane_ctx_let_agents_see,
                "floor-context-open",
            ),
            (
                threshing_floor::AgentAccess::ReadOnly,
                parts.pane_ctx_read_only,
                "floor-context-read-only",
            ),
            (
                threshing_floor::AgentAccess::OffLimits,
                parts.pane_ctx_off_limits,
                "floor-context-off-limits",
            ),
        ] {
            let face = sk.choice_label(
                label,
                leaf.read(cx).agent_access == access,
                parts.ctl_selected,
            );
            let leaf = leaf.clone();
            menu = menu.child(
                row(face)
                    .id(id)
                    .debug_selector(move || id.to_string())
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        leaf.update(cx, |v, cx| v.set_agent_access(access, cx));
                        ws.floor_context = None;
                        ws.save(cx);
                        cx.notify();
                    })),
            );
        }
        // Orchestrator: the one row that widens what the agent in this pane
        // may do. Offered for an agent pane only, and it says when the
        // window's own switch is off, since promotion alone starts nothing.
        if leaf.read(cx).hosts_agent() {
            let promoted = leaf
                .read(cx)
                .seat
                .is_some_and(|s| self.team.orchestrators.contains(&s));
            let t = self.lang.strings().team;
            let label = format!(
                "{} {}{}",
                if promoted { "\u{25cf}" } else { "\u{25cb}" },
                t.orch_row,
                if self.mcp.team {
                    String::new()
                } else {
                    format!(" \u{b7} {}", t.orch_needs_switch)
                }
            );
            let leaf = leaf.clone();
            menu = menu.child(
                row(label)
                    .id("floor-context-orchestrator")
                    .debug_selector(|| "floor-context-orchestrator".to_string())
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.team_promote(&leaf, !promoted, cx);
                        ws.floor_context = None;
                    })),
            );
        }
        Some(deferred(anchored().position(*pos).snap_to_window().child(menu)).into_any_element())
    }

    /// A person promotes a pane to orchestrator, or takes that back. Only an
    /// orchestrator may start a team, and only this gesture makes one: no
    /// verb, no socket command and no agent reaches it. A pane nobody has
    /// seated is given a seat, because the promotion is kept by seat so that
    /// it survives the pane's number changing.
    pub(super) fn team_promote(
        &mut self,
        leaf: &Entity<TerminalView>,
        promote: bool,
        cx: &mut Context<Self>,
    ) {
        let seat = match leaf.read(cx).seat {
            Some(seat) => seat,
            None if promote => {
                let seat = threshing_floor::SeatId::mint();
                leaf.update(cx, |v, cx| v.set_seat(Some(seat), cx));
                seat
            }
            None => return,
        };
        if promote {
            self.team.orchestrators.insert(seat);
        } else {
            self.team.orchestrators.remove(&seat);
        }
        self.save(cx);
        cx.notify();
    }

    /// Modal keyboard capture keeps all editing away from the underlying PTY.
    pub(crate) fn threshing_floor_capture_key(
        &mut self,
        key: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.threshing_floor {
            return false;
        }
        if key.key == "escape" {
            if let Some(drag) = self.floor_map.as_mut().and_then(|m| m.drag.take()) {
                drag.cancelled.set(true);
                cx.notify();
                return true;
            }
            if self.floor_view.drag.take().is_some() {
                cx.notify();
                return true;
            }
            if self
                .floor_relation
                .as_mut()
                .is_some_and(|e| e.verbs_at.take().is_some())
            {
                cx.notify();
                return true;
            }
            if cx.stop_active_drag(window) {
                self.take_floor_drag();
                self.floor_tether = None;
                cx.notify();
                return true;
            }
            if self.floor_context.take().is_some() {
                cx.notify();
                return true;
            }
            if std::mem::take(&mut self.floor_settings) {
                cx.notify();
                return true;
            }
            if self.floor_drop.take().is_some()
                || self.floor_move.take().is_some()
                || self.floor_delete_org.take().is_some()
                || self.floor_org_edit.take().is_some()
            {
            } else if !self.threshing_floor_query.text().is_empty() {
                self.threshing_floor_query = EditBuffer::seeded("");
                self.threshing_floor_pick = None;
            } else {
                self.close_threshing_floor();
                self.focus_active(window, cx);
            }
            cx.notify();
            return true;
        }
        if cx.has_active_drag() {
            return true;
        }
        if self.floor_context.is_some() {
            return true;
        }
        if key.key == "delete" && self.floor_relation.is_none() && self.floor_org_edit.is_none() {
            if let Some(leaf) = self
                .threshing_floor_pick
                .and_then(|seat| self.threshing_floor_seat_leaf(seat, cx))
            {
                self.threshing_floor_unseat(&leaf, cx);
                return true;
            }
        }
        if key.key == "enter" {
            if self.floor_org_edit.is_some() {
                self.threshing_floor_save_org(cx);
            } else if self.floor_relation.is_some() {
                self.threshing_floor_save_relation(cx);
            }
            return true;
        }
        if self.floor_move.is_some() {
            return true;
        }
        let editing_org = self.floor_org_edit.is_some();
        let buffer = match &mut self.floor_org_edit {
            Some((_, text)) => text,
            None => &mut self.threshing_floor_query,
        };
        let before = buffer.text();
        let cap = if editing_org { 80 } else { 256 };
        if key.key == "v" && (key.modifiers.control || key.modifiers.platform) {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                let text: String = text
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
                buffer.insert_capped(&text, cap);
            }
        } else {
            buffer.apply(&key.key, &key.modifiers, key.key_char.as_deref(), cap);
        }
        if !editing_org && buffer.text() != before {
            self.threshing_floor_pick = None;
        }
        cx.notify();
        true
    }

    /// The card's last row: the agent's newest artifact by name, how many more
    /// it has handed over, and whether a person has left feedback on it. A click
    /// opens it in that agent's pane, the way the artifact rail does. An agent
    /// that has handed nothing over says so in the accent.
    fn threshing_floor_artifact_row(
        &self,
        f: &PaneFacts,
        seat: threshing_floor::SeatId,
        sk: &skin::Skin,
        th: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let ui = self.lang.strings().ui;
        let s = sk.scale;
        let Some((label, more, feedback, kind)) = &f.artifact else {
            return div()
                .id(SharedString::from(format!("floor-no-artifact-{}", seat.0)))
                .debug_selector(move || format!("floor-no-artifact-{}", seat.0))
                .text_size(sk.text_px(8.5))
                .text_color(th.accent)
                .child(SharedString::from(ui.floor_no_artifact.to_string()))
                .into_any_element();
        };
        let pill = |word: &str, ink: Hsla, ground: Hsla| {
            div()
                .flex_none()
                .px(px(6. * s))
                .py(px(1. * s))
                .rounded(sk.rad_raw(8.))
                .bg(ground)
                .text_color(ink)
                .text_size(sk.text_px(7.5))
                .font_weight(gpui::FontWeight::BOLD)
                .child(SharedString::from(word.to_string()))
        };
        let pill = match feedback {
            crate::feedback::Feedback::Annotated => Some(
                pill(ui.floor_annotated, th.human, th.human.alpha(0.16))
                    .debug_selector(move || format!("floor-annotated-{}", seat.0)),
            ),
            crate::feedback::Feedback::None => Some(
                pill(
                    ui.floor_no_feedback,
                    th.text.alpha(0.6),
                    th.text.alpha(0.08),
                )
                .debug_selector(move || format!("floor-no-feedback-{}", seat.0)),
            ),
            // Nothing is claimed for an artifact that takes no notes here.
            crate::feedback::Feedback::Unknown => None,
        };
        let leaf = f.leaf.clone();
        div()
            .id(SharedString::from(format!("floor-artifact-{}", seat.0)))
            .debug_selector(move || format!("floor-artifact-{}", seat.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5. * s))
            .min_w(px(0.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_size(sk.text_px(8.5))
            .cursor_pointer()
            .child(
                div()
                    .id(SharedString::from(format!(
                        "floor-artifact-kind-{}",
                        seat.0
                    )))
                    .debug_selector(move || format!("floor-artifact-kind-{}", seat.0))
                    .flex_none()
                    .px(px(4. * s))
                    .rounded(sk.rad_raw(3.))
                    .border_1()
                    .border_color(th.text.alpha(0.25))
                    .text_color(th.text.alpha(0.75))
                    .text_size(sk.text_px(7.5))
                    .child(SharedString::from(kind.word(ui))),
            )
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .text_color(th.text)
                    .child(SharedString::from(label.clone())),
            )
            .when(*more > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_color(th.text.alpha(0.55))
                        .child(SharedString::from(format!("+{more}"))),
                )
            })
            .when_some(pill, |d, p| d.child(p))
            .on_click(cx.listener(move |ws, _, _, cx| {
                cx.stop_propagation();
                ws.close_threshing_floor();
                leaf.update(cx, |v, cx| v.open_newest_handover(cx));
                ws.pending_jump = Some(leaf.entity_id());
                cx.notify();
            }))
            .into_any_element()
    }

    fn threshing_floor_metrics(
        &self,
        f: &PaneFacts,
        sk: &skin::Skin,
        th: &theme::Theme,
    ) -> gpui::Div {
        let ui = self.lang.strings().ui;
        let age = session_age(f.started_ms, now_ms() as i64)
            .unwrap_or_else(|| ui.floor_unknown.to_string());
        let tokens = f
            .size
            .map(hud::fmt_tokens)
            .unwrap_or_else(|| ui.floor_unknown.to_string());
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .text_size(sk.text_px(8.5))
            .text_color(th.text.alpha(0.85))
            .child(SharedString::from(format!("{} {age}", ui.floor_age)))
            .child(SharedString::from(format!("{} {tokens}", ui.floor_tokens)))
    }

    fn threshing_floor_vitals(
        &self,
        seat: threshing_floor::SeatId,
        f: &PaneFacts,
        model: &str,
        s: f32,
        sk: &skin::Skin,
        th: &theme::Theme,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(SharedString::from(format!("floor-vitals-{}", seat.0)))
            .debug_selector(move || format!("floor-vitals-{}", seat.0))
            .flex()
            .flex_col()
            .gap(px(2. * s))
            .px(px(6. * s))
            .py(px(4. * s))
            .rounded(sk.rad_raw(4.))
            .border_1()
            .border_color(th.text.alpha(0.12))
            .child(
                div()
                    .text_size(sk.text_px(8.5))
                    .text_color(th.text.alpha(0.6))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(SharedString::from(model.to_string())),
            )
            .child(self.threshing_floor_metrics(f, sk, th))
    }

    fn threshing_floor_org_label(&self, id: threshing_floor::OrgId) -> String {
        self.floor_orgs
            .get(id)
            .and_then(|o| o.name.clone())
            .unwrap_or_else(|| self.lang.strings().ui.floor_org_unnamed.to_string())
    }

    /// Open an org to look at it: a tab, Open org, Forward, an outside card, a
    /// click on the map, a newly named org. From the System Map that leaves
    /// the map, at a fresh view, because the map's zoom and pan are not the
    /// chart's. Seating and moving go through set_org alone and stay put.
    fn threshing_floor_open_org(&mut self, id: threshing_floor::OrgId, cx: &mut Context<Self>) {
        if self.floor_orgs.get(id).is_none() {
            return;
        }
        if self.floor_map.take().is_some() {
            self.floor_view.reset();
        }
        self.threshing_floor_set_org(id, cx);
    }

    fn threshing_floor_set_org(&mut self, id: threshing_floor::OrgId, cx: &mut Context<Self>) {
        if self.floor_orgs.get(id).is_none() {
            return;
        }
        // On the System Map no org is open: seating or moving a pane there
        // (which lands here) keeps the map's view and the builder draft.
        let on_map = self.floor_map.is_some();
        if self.floor_org != Some(id) && !on_map {
            self.floor_view.reset();
        }
        self.floor_org = Some(id);
        // The pane filter is the person's, not the view's: seating or moving a
        // pane (which lands here) must not wipe what they typed. Clearing is
        // theirs to do — the × button and Esc. See also begin_relation/unseat.
        self.threshing_floor_pick = None;
        if !on_map {
            self.floor_relation = None;
        }
        self.floor_org_edit = None;
        self.floor_delete_org = None;
        self.floor_drop = None;
        self.save(cx);
        cx.notify();
    }

    fn threshing_floor_save_org(&mut self, cx: &mut Context<Self>) {
        let Some((id, buffer)) = &self.floor_org_edit else {
            return;
        };
        let text = buffer.text();
        let org = match id {
            Some(id) => self.floor_orgs.rename(*id, &text).then_some(*id),
            None => self.floor_orgs.create(&text),
        };
        if let Some(org) = org {
            self.threshing_floor_open_org(org, cx);
        }
    }

    /// How many relationships deleting `org` would erase: every seat-to-seat
    /// line touching a member, plus every org line that names the org. This is
    /// the count the confirm shows before anything is removed.
    fn threshing_floor_org_relationship_count(&self, org: threshing_floor::OrgId) -> usize {
        let members = self.floor_orgs.get(org).map(|o| o.seats.iter().copied());
        self.chart
            .lines_lost_with(&members.into_iter().flatten().collect(), Some(org))
    }

    /// Hold an org's delete until the person confirms the count. The name editor
    /// steps aside so the two never stack.
    fn threshing_floor_ask_delete_org(
        &mut self,
        org: threshing_floor::OrgId,
        cx: &mut Context<Self>,
    ) {
        self.floor_delete_org = Some(org);
        self.floor_org_edit = None;
        self.floor_settings = false;
        cx.notify();
    }

    /// Delete an org once the person has confirmed the count. Its members become
    /// loose — un-orged but still seated, so the panes stay available — while
    /// every relationship touching a member and every org line naming the org
    /// are erased. Nothing is kept dormant: a deleted org's grants are gone, and
    /// the view falls back to another org (or none).
    fn threshing_floor_delete_org(&mut self, org: threshing_floor::OrgId, cx: &mut Context<Self>) {
        let members = self.floor_orgs.delete(org);
        for seat in members {
            self.chart.forget_seat(seat);
            if let Some(leaf) = self.threshing_floor_seat_leaf(seat, cx) {
                self.threshing_floor_forget_pending(&leaf, seat, cx);
            }
        }
        self.chart.forget_org(org);
        self.floor_delete_org = None;
        if self.floor_org == Some(org) {
            self.floor_org = self.floor_orgs.saved().first().map(|o| o.id);
        }
        self.floor_relation = None;
        self.floor_move = None;
        self.floor_drop = None;
        self.threshing_floor_pick = None;
        self.save(cx);
        cx.notify();
    }

    /// What one System Map endpoint reads as: an agent by its pane name, or a
    /// whole org by its name with the "whole org" tag so the two never blur.
    fn floor_map_end_label(&self, end: threshing_floor::End, cx: &App) -> String {
        let ui = self.lang.strings().ui;
        match end {
            threshing_floor::End::Seat(seat) => self.threshing_floor_seat_label(seat, cx),
            threshing_floor::End::Org { org } => {
                format!(
                    "{} \u{00b7} {}",
                    self.threshing_floor_org_label(org),
                    ui.floor_map_whole_org
                )
            }
        }
    }

    /// Resolve the shared builder on the map without staging pool membership.
    /// The map can name any seated agent or a whole org, whereas an org chart
    /// limits its builder to its own seats.
    fn floor_map_prepare_relation(
        &self,
        cx: &App,
    ) -> Option<
        Vec<(
            threshing_floor::End,
            threshing_floor::End,
            threshing_floor::Rung,
        )>,
    > {
        use threshing_floor::End;
        self.floor_map.as_ref()?;
        let editor = self.floor_relation.as_ref()?;
        if editor.targets.is_empty() || editor.targets.iter().any(Option::is_none) {
            return None;
        }
        let rung = editor.rung?;
        let resolve = |member: &RelationMember| match member {
            RelationMember::Org(org) if self.floor_orgs.get(*org).is_some() => {
                Some(End::Org { org: *org })
            }
            RelationMember::Seat(seat)
                if self.floor_orgs.owner(*seat).is_some()
                    && self.threshing_floor_seat_leaf(*seat, cx).is_some() =>
            {
                Some(End::Seat(*seat))
            }
            _ => None,
        };
        let actor = resolve(editor.actor.as_ref()?)?;
        let mut seen = vec![actor];
        let mut pairs = Vec::new();
        for member in editor.targets.iter().flatten() {
            let target = resolve(member)?;
            if seen.contains(&target) {
                return None;
            }
            seen.push(target);
            pairs.push((actor, target, rung));
        }
        Some(pairs)
    }

    fn floor_map_save_relation(&mut self, cx: &mut Context<Self>) {
        let Some(pairs) = self.floor_map_prepare_relation(cx) else {
            if let Some(editor) = &mut self.floor_relation {
                editor.error = Some(self.lang.strings().ui.floor_rel_invalid.to_string());
                cx.notify();
            }
            return;
        };
        let count = pairs.len();
        for (from, to, rung) in pairs {
            if let (threshing_floor::End::Seat(a), threshing_floor::End::Seat(b)) = (from, to) {
                self.threshing_floor_forget_pair(a, b, cx);
                if self.floor_orgs.owner(a) == self.floor_orgs.owner(b) {
                    self.chart.draw(a, b, rung);
                    continue;
                }
            }
            self.chart.draw_org(from, to, rung);
        }
        self.floor_relation = None;
        self.floor_feedback = Some(lang::fill(
            self.lang.strings().ui.floor_rel_done,
            &[("n", &count.to_string())],
        ));
        self.save(cx);
        cx.notify();
    }

    /// The settings tray behind the header's cog, drawn the way the GAUGES
    /// tray is: a titled sheet, a capital heading over each group, and each
    /// switch with its meaning written under it rather than only in a hover.
    fn floor_settings_tray(
        &self,
        sk: &skin::Skin,
        th: &theme::Theme,
        switches: [gpui::Stateful<gpui::Div>; 5],
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let ui = self.lang.strings().ui;
        let label = |s: &str| {
            div()
                .text_size(sk.text_px(9.))
                .text_color(th.text.alpha(0.55))
                .child(s.to_string())
        };
        let note = |s: String| {
            div()
                .text_size(sk.text_px(8.5))
                .text_color(th.text.alpha(0.6))
                .child(s)
        };
        let mut server = ui.floor_tip_server.to_string();
        if let Some(n) = self.ask_numbers.as_ref() {
            server.push(' ');
            server.push_str(&lang::fill(
                ui.floor_asks,
                &[
                    ("cheap", &n.cheap_answers.to_string()),
                    ("copies", &n.copy_answers.to_string()),
                    ("unlined", &n.unlined_answered.to_string()),
                ],
            ));
        }
        let meanings = [
            server,
            ui.floor_tip_expose.to_string(),
            ui.floor_tip_events.to_string(),
            ui.floor_tip_writes.to_string(),
            ui.floor_tip_images.to_string(),
        ];
        let mut access = div()
            .id("floor-access-controls")
            .debug_selector(|| "floor-access-controls".to_string())
            .flex()
            .flex_col()
            .gap_2()
            .child(label(ui.floor_set_access));
        for (switch, meaning) in switches.into_iter().zip(meanings) {
            access = access.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(div().flex().child(switch))
                    .child(note(meaning)),
            );
        }
        let mut tray = sk
            .sheet()
            .id("floor-settings-tray")
            .debug_selector(|| "floor-settings-tray".to_string())
            .w(px(sk.fit(300., 320.)))
            .p_3()
            .rounded(sk.rad_raw(6.))
            .border_2()
            .border_color(th.accent.alpha(0.85))
            .bg(sk.region_face(darken(th.surface, 0.6)))
            .shadow(float_shadows(th.accent, th.grade.phosphor))
            .map(|d| sk.finish(d))
            .flex()
            .flex_col()
            .gap_3()
            .text_size(sk.text_px(10.))
            .text_color(th.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(label(&format!(
                "{} \u{2014} {}",
                ui.floor_settings, ui.floor_hdr
            )))
            .child(access);
        // The open org's own edits. On the System Map no org is open, so the
        // section is absent rather than aimed at a tab nobody is looking at.
        if let (None, Some(id)) = (self.floor_map.as_ref(), self.floor_org) {
            let org = self.threshing_floor_org_label(id);
            tray = tray.child(
                div()
                    .id("floor-settings-org")
                    .debug_selector(|| "floor-settings-org".to_string())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label(&org.to_uppercase()))
                    .child(
                        div().flex().flex_row().gap_2().child(with_tip(
                            Self::bezel_btn(sk, ui.floor_org_rename, false)
                                .id("floor-org-rename")
                                .debug_selector(|| "floor-org-rename".to_string())
                                .on_click(cx.listener(move |ws, _, w, cx| {
                                    cx.stop_propagation();
                                    let name = ws
                                        .floor_orgs
                                        .get(id)
                                        .and_then(|o| o.name.as_deref())
                                        .unwrap_or("");
                                    ws.floor_org_edit = Some((Some(id), EditBuffer::seeded(name)));
                                    ws.floor_settings = false;
                                    w.focus(&ws.focus_handle, cx);
                                    cx.notify();
                                })),
                            vec![lang::fill(ui.floor_tip_rename, &[("org", &org)])],
                        )),
                    ),
            );
        }
        tray
    }

    fn threshing_floor_org_controls(
        &self,
        sk: &skin::Skin,
        th: &theme::Theme,
        switches: [gpui::Stateful<gpui::Div>; 5],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let ui = self.lang.strings().ui;
        let dragging = self.floor_drag().is_some() && cx.has_active_drag();
        let mut choices = div().flex().flex_row().flex_none().items_center().gap_1();
        for org in self.floor_orgs.saved() {
            let id = org.id;
            let ink = th.accent;
            let org_drag = OrgDrag {
                org: id,
                at: std::rc::Rc::new(std::cell::Cell::new([0, 0])),
                moved: std::rc::Rc::new(std::cell::Cell::new(false)),
                cancelled: std::rc::Rc::new(std::cell::Cell::new(false)),
                rects: Vec::new(),
                title: self.threshing_floor_org_label(id),
                ink,
                bg: th.surface,
            };
            let tip = lang::fill(
                ui.floor_tip_org,
                &[("org", &self.threshing_floor_org_label(id))],
            );
            choices = choices.child(
                with_tip(
                    Self::bezel_btn(
                        sk,
                        &self.threshing_floor_org_label(id),
                        self.floor_map.is_none() && self.floor_org == Some(id),
                    )
                    .id(SharedString::from(format!("floor-org-{}", id.0))),
                    vec![tip],
                )
                .debug_selector(move || format!("floor-org-{}", id.0))
                .flex_none()
                .max_w(px(240.))
                .truncate()
                .when(dragging, |d| {
                    d.border_color(ink.alpha(0.65))
                        .shadow(drop_glow(ink, false))
                })
                .drag_over::<PaneDrag>(move |s, _, _, _| {
                    s.border_color(ink)
                        .bg(ink.alpha(0.14))
                        .shadow(drop_glow(ink, true))
                })
                .on_drop(cx.listener(move |ws, drag: &PaneDrag, _, cx| {
                    if !drag.relation.get() {
                        ws.threshing_floor_drop_on_org(&drag.leaf, id, cx);
                    }
                }))
                .on_drag(org_drag, |drag, position, _window, cx| {
                    cx.new(|_| DragPreview {
                        title: drag.title.clone(),
                        offset: position,
                        ink: drag.ink,
                        bg: drag.bg,
                        tether: None,
                    })
                })
                .on_click(cx.listener(move |ws, _, _, cx| {
                    cx.stop_propagation();
                    ws.threshing_floor_open_org(id, cx);
                })),
            );
        }
        // The System Map is the view over every org, so it leads the row: the
        // whole first, then each org, then the one way to add another.
        let map_btn = with_tip(
            Self::bezel_btn(
                sk,
                &format!("\u{25c7} {}", ui.floor_map),
                self.floor_map.is_some(),
            )
            .id("floor-system-map-toggle")
            .debug_selector(|| "floor-system-map-toggle".to_string())
            .flex_none()
            .on_click(cx.listener(|ws, _, _, cx| {
                cx.stop_propagation();
                // Toggle the higher-level view; its draft lives only
                // while it is open.
                ws.floor_map = match ws.floor_map {
                    Some(_) => None,
                    None => Some(SystemMap::default()),
                };
                ws.floor_relation = None;
                cx.notify();
            })),
            vec![ui.floor_tip_map.to_string()],
        );
        let new_btn = with_tip(
            Self::bezel_btn(sk, ui.floor_org_new, false)
                .id("floor-org-new")
                .debug_selector(|| "floor-org-new".to_string())
                .flex_none()
                .on_click(cx.listener(|ws, _, w, cx| {
                    cx.stop_propagation();
                    ws.floor_settings = false;
                    ws.floor_org_edit = Some((None, EditBuffer::seeded("")));
                    w.focus(&ws.focus_handle, cx);
                    cx.notify();
                })),
            vec![ui.floor_tip_new.to_string()],
        );
        let rule = || {
            div()
                .w(px(1.))
                .h(px(18.))
                .mx_2()
                .flex_none()
                .bg(th.text.alpha(0.22))
        };
        // Deleting an org is a door in plain sight, in the colour of what it
        // does. Parker, 2026-11-04: *"much, much, much more clear how to delete
        // an organization, even dragging them over to a remove organization
        // area or showing a button"*. It is both: a press takes the open org,
        // and any org dragged onto it, from a tab or off the map, is taken
        // instead. Either way the red confirm below still states the count. On
        // the map no org is open, so there a press has nothing to aim at and
        // the door says how it is used.
        let open_org = self.floor_org.filter(|_| self.floor_map.is_none());
        let org_in_hand =
            cx.has_active_drag() && self.floor_drag().is_none() && self.floor_tether.is_none();
        let red = th.ansi[1];
        let delete_door = (!self.floor_orgs.saved().is_empty()).then(|| {
            let (word, tip) = match open_org {
                Some(id) if !org_in_hand => (
                    ui.floor_org_delete,
                    lang::fill(
                        ui.floor_tip_delete,
                        &[("org", &self.threshing_floor_org_label(id))],
                    ),
                ),
                _ => (
                    ui.floor_org_delete_drop,
                    ui.floor_org_delete_drop.to_string(),
                ),
            };
            with_tip(
                Self::bezel_btn(sk, word, false)
                    .id("floor-org-delete")
                    .debug_selector(|| "floor-org-delete".to_string())
                    .flex_none()
                    .text_color(red)
                    .border_color(red.alpha(0.6))
                    .when(org_in_hand, |d| {
                        d.bg(red.alpha(0.14)).shadow(drop_glow(red, false))
                    })
                    .drag_over::<OrgDrag>(move |s, _, _, _| {
                        s.border_color(red)
                            .bg(red.alpha(0.24))
                            .shadow(drop_glow(red, true))
                    })
                    .on_drop(cx.listener(|ws, d: &OrgDrag, _, cx| {
                        if !d.cancelled.get() {
                            ws.threshing_floor_ask_delete_org(d.org, cx);
                        }
                    }))
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(id) = open_org {
                            ws.threshing_floor_ask_delete_org(id, cx);
                        }
                    })),
                vec![tip],
            )
        });
        // The five access switches and the open org's Rename are settings, not
        // views: they fold into one tray behind a cog at the right end, drawn
        // the way the GAUGES tray is.
        let unlined = self.ask_numbers.as_ref().map_or(0, |n| n.unlined_answered);
        let cog = with_tip(
            Self::bezel_btn(sk, "\u{2699}", self.floor_settings)
                .id("floor-settings")
                .debug_selector(|| "floor-settings".to_string())
                .flex_none()
                .when(unlined > 0, |d| {
                    d.child(
                        div()
                            .debug_selector(|| "floor-settings-dot".to_string())
                            .size(px(6.))
                            .rounded(sk.radius_pill())
                            .bg(th.ansi[1])
                            .flex_none(),
                    )
                })
                // The panel folds the tray on any press; the cog's own press
                // must not reach it, or the click that follows reopens it.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|ws, _, _, cx| {
                    cx.stop_propagation();
                    ws.floor_settings = !ws.floor_settings;
                    cx.notify();
                })),
            vec![ui.floor_tip_settings.to_string()],
        );
        let settings = div()
            .id("floor-settings-anchor")
            .flex_none()
            .relative()
            .child(cog)
            .when(self.floor_settings, |d| {
                d.child(
                    deferred(
                        div()
                            .absolute()
                            .top(px(30.))
                            .right_0()
                            .child(self.floor_settings_tray(sk, th, switches, cx)),
                    )
                    .with_priority(1),
                )
            });
        let mut controls = div().min_w(px(0.)).flex().flex_col().gap_2().child(
            div()
                .min_w(px(0.))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                // A narrow window breaks the row in two rather than squeezing
                // the org tabs until a tab disappears behind a scroll.
                .flex_wrap()
                .child(map_btn)
                .child(rule())
                .child(
                    div()
                        .id("floor-org-choices")
                        .debug_selector(|| "floor-org-choices".to_string())
                        .flex_none()
                        .max_w(gpui::relative(0.6))
                        .overflow_x_scroll()
                        .child(choices),
                )
                .child(rule())
                .child(div().when(dragging, |d| d.opacity(0.3)).child(new_btn))
                .child(div().flex_1().min_w(px(8.)))
                .children(delete_door)
                .child(settings),
        );
        if let Some(id) = self.floor_delete_org {
            let n = self.threshing_floor_org_relationship_count(id);
            let text = lang::fill(
                ui.floor_org_delete_confirm,
                &[
                    ("org", &self.threshing_floor_org_label(id)),
                    ("n", &n.to_string()),
                ],
            );
            controls = controls.child(
                div()
                    .p_2()
                    .border_1()
                    // Red, not the move hint's amber: this one erases, and the
                    // colour is the warning (unknown is not on this path).
                    .border_color(th.ansi[1])
                    .rounded(sk.rad_raw(5.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(SharedString::from(text))
                    .child(
                        Self::bezel_btn(sk, ui.floor_org_delete_go, false)
                            .id("floor-org-delete-go")
                            .debug_selector(|| "floor-org-delete-go".to_string())
                            .text_color(th.ansi[1])
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.threshing_floor_delete_org(id, cx);
                            })),
                    )
                    .child(
                        Self::bezel_btn(sk, ui.dlg_cancel, false)
                            .id("floor-org-delete-cancel")
                            .debug_selector(|| "floor-org-delete-cancel".to_string())
                            .on_click(cx.listener(|ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.floor_delete_org = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        if let Some(drop) = &self.floor_drop {
            let org_label = self.threshing_floor_org_label(drop.org);
            let pane = self.pane_name(&drop.leaf, cx).full();
            let rung_word = |rung: threshing_floor::Rung| match rung {
                threshing_floor::Rung::See => ui.floor_rung_see,
                threshing_floor::Rung::Read => ui.floor_rung_read,
                threshing_floor::Rung::Ask => ui.floor_rung_ask,
                threshing_floor::Rung::Prompt => ui.floor_rung_prompt,
            };
            // Amber, like the move hint: these routes build a grant — the colour
            // of "yours to argue with", never the delete confirm's red.
            let mut panel = div()
                .id("floor-drop-choice")
                .debug_selector(|| "floor-drop-choice".to_string())
                .p_2()
                .border_1()
                .border_color(th.ansi[3])
                .rounded(sk.rad_raw(5.))
                .flex()
                .flex_col()
                .gap_1();
            let cancel = Self::bezel_btn(sk, ui.dlg_cancel, false)
                .id("floor-drop-cancel")
                .debug_selector(|| "floor-drop-cancel".to_string())
                .on_click(cx.listener(|ws, _, _, cx| {
                    cx.stop_propagation();
                    ws.floor_drop = None;
                    cx.notify();
                }));
            let back = Self::bezel_btn(sk, ui.floor_drop_back, false)
                .id("floor-drop-back")
                .debug_selector(|| "floor-drop-back".to_string())
                .on_click(cx.listener(|ws, _, _, cx| {
                    cx.stop_propagation();
                    ws.floor_drop_back(cx);
                }));
            match &drop.stage {
                DropStage::Choosing => {
                    let members = self.floor_drop_members(drop);
                    panel = panel
                        .child(SharedString::from(lang::fill(
                            ui.floor_drop_title,
                            &[("pane", &pane), ("org", &org_label)],
                        )))
                        .child(
                            Self::bezel_btn(
                                sk,
                                &lang::fill(ui.floor_drop_move, &[("org", &org_label)]),
                                false,
                            )
                            .id("floor-drop-move")
                            .debug_selector(|| "floor-drop-move".to_string())
                            .on_click(cx.listener(|ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.floor_drop_move(cx);
                            })),
                        )
                        .child(
                            Self::bezel_btn(
                                sk,
                                &lang::fill(ui.floor_drop_relate_org, &[("org", &org_label)]),
                                false,
                            )
                            .id("floor-drop-relate-org")
                            .debug_selector(|| "floor-drop-relate-org".to_string())
                            .on_click(cx.listener(|ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.floor_drop_relate_org(cx);
                            })),
                        );
                    if !members.is_empty() {
                        panel = panel.child(
                            Self::bezel_btn(sk, ui.floor_drop_relate_member, false)
                                .id("floor-drop-relate-member")
                                .debug_selector(|| "floor-drop-relate-member".to_string())
                                .on_click(cx.listener(|ws, _, _, cx| {
                                    cx.stop_propagation();
                                    ws.floor_drop_relate_member(cx);
                                })),
                        );
                    }
                    panel = panel.child(cancel);
                }
                DropStage::RelateOrg { rung } => {
                    let to = format!("{} \u{00b7} {}", org_label, ui.floor_map_whole_org);
                    let sentence = match rung {
                        Some(rung) => lang::fill(
                            ui.floor_rel_sentence,
                            &[("from", &pane), ("to", &to), ("rung", rung_word(*rung))],
                        ),
                        None => ui.floor_rel_choose.to_string(),
                    };
                    let ready = rung.is_some();
                    panel = panel
                        .child(SharedString::from(sentence))
                        .child(self.floor_drop_rung_row(sk, th, *rung, cx))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    Self::bezel_btn(sk, ui.floor_drop_draw, ready)
                                        .id("floor-drop-draw")
                                        .debug_selector(|| "floor-drop-draw".to_string())
                                        .opacity(if ready { 1. } else { 0.4 })
                                        .on_click(cx.listener(|ws, _, _, cx| {
                                            cx.stop_propagation();
                                            ws.floor_drop_draw(cx);
                                        })),
                                )
                                .child(back)
                                .child(cancel),
                        );
                }
                DropStage::RelateMember { member, rung } => match member {
                    None => {
                        let mut list = div()
                            .id("floor-drop-members")
                            .max_h(px(130.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_1();
                        for seat in self.floor_drop_members(drop) {
                            list = list.child(
                                Self::bezel_btn(
                                    sk,
                                    &self.threshing_floor_seat_label(seat, cx),
                                    false,
                                )
                                .id(SharedString::from(format!("floor-drop-member-{}", seat.0)))
                                .on_click(cx.listener(
                                    move |ws, _, _, cx| {
                                        cx.stop_propagation();
                                        ws.floor_drop_pick_member(seat, cx);
                                    },
                                )),
                            );
                        }
                        panel = panel
                            .child(SharedString::from(lang::fill(
                                ui.floor_drop_pick,
                                &[("org", &org_label)],
                            )))
                            .child(list)
                            .child(div().flex().flex_row().gap_2().child(back).child(cancel));
                    }
                    Some(to) => {
                        let to = *to;
                        let to_label = self.threshing_floor_seat_label(to, cx);
                        let sentence = match rung {
                            Some(rung) => lang::fill(
                                ui.floor_rel_sentence,
                                &[
                                    ("from", &pane),
                                    ("to", &to_label),
                                    ("rung", rung_word(*rung)),
                                ],
                            ),
                            None => ui.floor_rel_choose.to_string(),
                        };
                        let ready = rung.is_some();
                        panel = panel
                            .child(SharedString::from(sentence))
                            .child(self.floor_drop_rung_row(sk, th, *rung, cx))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        Self::bezel_btn(sk, ui.floor_drop_draw, ready)
                                            .id("floor-drop-draw")
                                            .debug_selector(|| "floor-drop-draw".to_string())
                                            .opacity(if ready { 1. } else { 0.4 })
                                            .on_click(cx.listener(|ws, _, _, cx| {
                                                cx.stop_propagation();
                                                ws.floor_drop_draw(cx);
                                            })),
                                    )
                                    .child(back)
                                    .child(cancel),
                            );
                    }
                },
            }
            controls = controls.child(panel);
        }
        if let Some((_, buffer)) = &self.floor_org_edit {
            controls = controls.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .border_1()
                    .border_color(th.accent.alpha(0.6))
                    .rounded(sk.rad_raw(5.))
                    .child(render_edit_buffer(
                        buffer,
                        1.,
                        th.text,
                        th.accent,
                        th.accent.alpha(0.3),
                    ))
                    .child(
                        Self::bezel_btn(sk, ui.floor_org_save, false)
                            .id("floor-org-save")
                            .debug_selector(|| "floor-org-save".to_string())
                            .on_click(cx.listener(|ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.threshing_floor_save_org(cx);
                            })),
                    )
                    .child(
                        Self::bezel_btn(sk, ui.dlg_cancel, false)
                            .id("floor-org-cancel")
                            .on_click(cx.listener(|ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.floor_org_edit = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        controls
    }

    /// How many of its lines an agent loses by going to another org.
    fn floor_move_loses(&self, leaf: &Entity<TerminalView>, cx: &App) -> usize {
        let seat = leaf.read(cx).seat;
        self.chart
            .lines_lost_with(&seat.into_iter().collect(), None)
    }

    fn threshing_floor_assign(
        &mut self,
        leaf: &Entity<TerminalView>,
        org: threshing_floor::OrgId,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        if self.floor_orgs.get(org).is_none() || !leaf.read(cx).hosts_agent() {
            return;
        }
        let old = leaf.read(cx).seat;
        if old.is_some_and(|seat| self.floor_orgs.owner(seat) == Some(org)) {
            self.threshing_floor_set_org(org, cx);
            return;
        }
        if self.floor_move_loses(leaf, cx) > 0 && !confirmed {
            self.floor_move = Some((leaf.clone(), org));
            cx.notify();
            return;
        }
        let seat = old.unwrap_or_else(threshing_floor::SeatId::mint);
        if old.is_some() {
            self.chart.forget_seat(seat);
            self.threshing_floor_forget_pending(leaf, seat, cx);
        }
        self.floor_orgs.assign(seat, org);
        leaf.update(cx, |v, cx| v.set_seat(Some(seat), cx));
        self.floor_move = None;
        self.threshing_floor_set_org(org, cx);
    }

    /// Seat the agents a coordinator's `start_team` started, and draw the
    /// coordinator's line to each.
    ///
    /// **The one place an agent's request seats a pane or draws a line.**
    /// Everywhere else on the Floor a seat and a line are a person's gesture.
    /// This runs only for a team `team::decide` allowed, which means a person
    /// switched High trust agentic on for this window, and it draws only
    /// downward: from the coordinator to an agent it has just started, at the
    /// rung it asked for. It draws no line back, none between members, and
    /// none to any pane that was already here. Each line is marked as a team
    /// line ([`threshing_floor::Line::team`]), so nobody mistakes it for one a
    /// person drew.
    ///
    /// The members go in a new org named after the team. A coordinator with
    /// no org of its own joins it, at the top; one a person already seated
    /// somewhere stays where the person put it, and its lines cross.
    pub(super) fn team_seat_and_line(
        &mut self,
        coordinator: &Entity<TerminalView>,
        members: &[Entity<TerminalView>],
        spec: &crate::team::Spec,
        cx: &mut Context<Self>,
    ) -> Vec<threshing_floor::SeatId> {
        let Some(org) = self.floor_orgs.create(&spec.name) else {
            return vec![];
        };
        let from = match coordinator.read(cx).seat {
            Some(seat) => seat,
            None => {
                let seat = threshing_floor::SeatId::mint();
                coordinator.update(cx, |v, cx| v.set_seat(Some(seat), cx));
                seat
            }
        };
        if !self.floor_orgs.has_membership(from) {
            self.floor_orgs.assign(from, org);
        }
        let mut seats = Vec::with_capacity(members.len());
        for (pane, member) in members.iter().zip(&spec.members) {
            let seat = threshing_floor::SeatId::mint();
            pane.update(cx, |v, cx| v.set_seat(Some(seat), cx));
            self.floor_orgs.assign(seat, org);
            self.chart.draw_team(from, seat, member.line);
            seats.push(seat);
        }
        seats
    }

    /// A pane dropped on an org's region on the System Map. A pool agent
    /// (sleeping ones included) is seated in that org on the spot, and the map
    /// keeps its view and any builder draft, because the person is still
    /// arranging the whole. A pane already in the org is left alone. One from
    /// another org takes the same move-or-relate choice as a drop on its tab.
    fn floor_map_drop_pane(
        &mut self,
        leaf: &Entity<TerminalView>,
        org: threshing_floor::OrgId,
        cx: &mut Context<Self>,
    ) {
        if self.floor_orgs.get(org).is_none() || !leaf.read(cx).hosts_agent() {
            return;
        }
        match leaf.read(cx).seat {
            None => {
                let seat = threshing_floor::SeatId::mint();
                self.floor_orgs.assign(seat, org);
                leaf.update(cx, |v, cx| v.set_seat(Some(seat), cx));
                self.save(cx);
                cx.notify();
            }
            Some(seat) if self.floor_orgs.owner(seat) == Some(org) => {}
            Some(_) => self.threshing_floor_drop_on_org(leaf, org, cx),
        }
    }

    /// A pane card was dropped on an org button. If the pane is already in that
    /// org this just opens it; a loose (seatless) pane simply moves in; a seated
    /// pane from a *different* org opens the move/relate choice, so the drop can
    /// build a relationship instead of silently moving. Routing only.
    fn threshing_floor_drop_on_org(
        &mut self,
        leaf: &Entity<TerminalView>,
        org: threshing_floor::OrgId,
        cx: &mut Context<Self>,
    ) {
        if self.floor_orgs.get(org).is_none() || !leaf.read(cx).hosts_agent() {
            return;
        }
        let seat = leaf.read(cx).seat;
        // Already a member of this org: nothing to move or relate — just select.
        if seat.is_some_and(|s| self.floor_orgs.owner(s) == Some(org)) {
            self.threshing_floor_set_org(org, cx);
            return;
        }
        // A loose pane has no seat to relate from; dropping it means "seat here".
        let Some(seat) = seat else {
            self.threshing_floor_assign(leaf, org, false, cx);
            return;
        };
        // Seated, and a different org: offer the choice. Clear the sibling
        // popups so only one is ever open at a time.
        self.floor_delete_org = None;
        self.floor_org_edit = None;
        self.floor_move = None;
        // The map's builder is reserved, not a popup: its draft stays.
        if self.floor_map.is_none() {
            self.floor_relation = None;
        }
        self.floor_drop = Some(DropChoice {
            leaf: leaf.clone(),
            seat,
            org,
            stage: DropStage::Choosing,
        });
        cx.notify();
    }

    /// The MOVE route: hand off to the same assign the drop used to do, which
    /// raises its own confirm when the pane would lose connections.
    fn floor_drop_move(&mut self, cx: &mut Context<Self>) {
        if let Some(drop) = self.floor_drop.take() {
            self.threshing_floor_assign(&drop.leaf, drop.org, false, cx);
        }
    }

    fn floor_drop_relate_org(&mut self, cx: &mut Context<Self>) {
        if let Some(drop) = &mut self.floor_drop {
            drop.stage = DropStage::RelateOrg { rung: None };
            cx.notify();
        }
    }

    fn floor_drop_relate_member(&mut self, cx: &mut Context<Self>) {
        if let Some(drop) = &mut self.floor_drop {
            drop.stage = DropStage::RelateMember {
                member: None,
                rung: None,
            };
            cx.notify();
        }
    }

    fn floor_drop_pick_member(&mut self, member: threshing_floor::SeatId, cx: &mut Context<Self>) {
        if let Some(drop) = &mut self.floor_drop {
            if let DropStage::RelateMember { member: slot, rung } = &mut drop.stage {
                // Re-picking clears a rung chosen for the previous member.
                if *slot != Some(member) {
                    *rung = None;
                }
                *slot = Some(member);
            }
            cx.notify();
        }
    }

    fn floor_drop_set_rung(&mut self, rung: threshing_floor::Rung, cx: &mut Context<Self>) {
        if let Some(drop) = &mut self.floor_drop {
            match &mut drop.stage {
                DropStage::RelateOrg { rung: slot } => *slot = Some(rung),
                DropStage::RelateMember { rung: slot, .. } => *slot = Some(rung),
                DropStage::Choosing => {}
            }
            cx.notify();
        }
    }

    fn floor_drop_back(&mut self, cx: &mut Context<Self>) {
        if let Some(drop) = &mut self.floor_drop {
            drop.stage = DropStage::Choosing;
            cx.notify();
        }
    }

    /// Members of the drop's target org the dragged agent could relate to: every
    /// seat in the org except itself. Empty means the member route is not
    /// offered (nothing to point at).
    fn floor_drop_members(&self, drop: &DropChoice) -> Vec<threshing_floor::SeatId> {
        self.floor_orgs
            .get(drop.org)
            .map(|o| {
                o.seats
                    .iter()
                    .copied()
                    .filter(|s| *s != drop.seat)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Draw the relationship the drop popup composed: a whole-org line from the
    /// agent to the target org, or a seat-to-seat line to a chosen member. The
    /// agent stays where it is — relating is not moving. What it grants is what
    /// the System Map would, and so is what it cancels. The popup can stand open
    /// while an agent closes or an org changes: a line to something that is no
    /// longer there is not drawn, and the person is told.
    fn floor_drop_draw(&mut self, cx: &mut Context<Self>) {
        use threshing_floor::End;
        let Some(drop) = self.floor_drop.as_ref() else {
            return;
        };
        let (from, org) = (drop.seat, drop.org);
        let here = self.threshing_floor_seat_leaf(from, cx).as_ref() == Some(&drop.leaf);
        let drawn = match &drop.stage {
            DropStage::RelateOrg { rung: Some(rung) } => {
                let rung = *rung;
                let there = here && self.floor_orgs.get(org).is_some();
                if there {
                    self.chart.draw_org(End::Seat(from), End::Org { org }, rung);
                }
                there
            }
            DropStage::RelateMember {
                member: Some(to),
                rung: Some(rung),
            } if *to != from => {
                let (to, rung) = (*to, *rung);
                let there = here && self.floor_orgs.owner(to) == Some(org);
                if there {
                    self.threshing_floor_forget_pair(from, to, cx);
                    self.chart.draw(from, to, rung);
                }
                there
            }
            _ => return,
        };
        self.floor_drop = None;
        self.floor_feedback =
            (!drawn).then(|| self.lang.strings().ui.floor_rel_invalid.to_string());
        self.save(cx);
        cx.notify();
    }

    /// The three rungs for the drop popup, drawn like the relationship editor's:
    /// see < read < ask, with `ask` — the only rung that lets one agent prompt
    /// another — in the action amber with a ▲, so the powerful one is never
    /// granted by reflex. Each sets the current stage's rung.
    fn floor_drop_rung_row(
        &self,
        sk: &skin::Skin,
        th: &theme::Theme,
        current: Option<threshing_floor::Rung>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let ui = self.lang.strings().ui;
        let mut levels = div().flex().flex_row().flex_wrap().items_center().gap_2();
        for (rung, label) in [
            (threshing_floor::Rung::See, ui.floor_rung_see),
            (threshing_floor::Rung::Read, ui.floor_rung_read),
            (threshing_floor::Rung::Ask, ui.floor_rung_ask),
            (threshing_floor::Rung::Prompt, ui.floor_rung_prompt),
        ] {
            let selected = current == Some(rung);
            let is_ask = matches!(rung, threshing_floor::Rung::Prompt);
            let shown = if is_ask {
                format!("\u{25B2} {label}")
            } else {
                label.to_string()
            };
            let mut btn = Self::bezel_btn(sk, &shown, selected)
                .id(SharedString::from(format!("floor-drop-rung-{rung:?}")))
                .debug_selector(move || format!("floor-drop-rung-{rung:?}"));
            if is_ask {
                btn = btn
                    .border_color(th.ansi[3])
                    .font_weight(gpui::FontWeight::BOLD);
                if !selected {
                    btn = btn.text_color(th.ansi[3]);
                }
            } else if !selected {
                btn = btn.opacity(0.7);
            }
            levels = levels.child(btn.on_click(cx.listener(move |ws, _, _, cx| {
                cx.stop_propagation();
                ws.floor_drop_set_rung(rung, cx);
            })));
        }
        levels
    }

    pub(super) fn threshing_floor_seat_leaf(
        &self,
        seat: threshing_floor::SeatId,
        cx: &App,
    ) -> Option<Entity<TerminalView>> {
        self.tabs
            .iter()
            .flat_map(|t| {
                let mut leaves = Vec::new();
                t.root.leaves(&mut leaves);
                leaves
            })
            .find(|leaf| leaf.read(cx).seat == Some(seat))
            .cloned()
    }

    fn threshing_floor_seat_label(&self, seat: threshing_floor::SeatId, cx: &App) -> String {
        self.threshing_floor_seat_leaf(seat, cx)
            .as_ref()
            .map(|leaf| self.pane_name(leaf, cx).full())
            .unwrap_or_else(|| self.lang.strings().ui.floor_unknown.to_string())
    }

    fn threshing_floor_member_leaf(
        &self,
        member: &RelationMember,
        cx: &App,
    ) -> Option<Entity<TerminalView>> {
        match member {
            RelationMember::Seat(seat) => self.threshing_floor_seat_leaf(*seat, cx),
            RelationMember::Org(_) => None,
            RelationMember::Pool(weak) => {
                let leaf = weak.upgrade()?;
                self.tabs.iter().find_map(|tab| {
                    let mut leaves = Vec::new();
                    tab.root.leaves(&mut leaves);
                    leaves.into_iter().find(|live| **live == leaf).cloned()
                })
            }
        }
    }

    fn threshing_floor_member(
        &self,
        leaf: &Entity<TerminalView>,
        cx: &App,
    ) -> Option<RelationMember> {
        let v = leaf.read(cx);
        match v.seat.and_then(|s| self.floor_orgs.owner(s)) {
            Some(_) if self.floor_map.is_some() => v.seat.map(RelationMember::Seat),
            Some(org) if Some(org) == self.floor_org => v.seat.map(RelationMember::Seat),
            None if v.hosts_agent()
                && v.seat
                    .is_none_or(|seat| !self.floor_orgs.has_membership(seat)) =>
            {
                Some(RelationMember::Pool(leaf.downgrade()))
            }
            _ => None,
        }
    }

    fn threshing_floor_begin_relation(
        &mut self,
        from: Option<threshing_floor::SeatId>,
        to: Option<threshing_floor::SeatId>,
        cx: &mut Context<Self>,
    ) {
        if from.is_some_and(|s| self.floor_orgs.owner(s) != self.floor_org)
            || to.is_some_and(|s| self.floor_orgs.owner(s) != self.floor_org || Some(s) == from)
        {
            return;
        }
        let labels = from
            .iter()
            .chain(to.iter())
            .map(|seat| {
                (
                    RelationMember::Seat(*seat),
                    self.threshing_floor_seat_label(*seat, cx),
                )
            })
            .collect();
        self.floor_feedback = None;
        self.floor_relation = Some(RelationEditor {
            labels,
            actor: from.map(RelationMember::Seat),
            targets: to
                .into_iter()
                .map(|s| Some(RelationMember::Seat(s)))
                .collect(),
            rung: from
                .zip(to)
                .and_then(|(a, t)| self.chart.line(a, t))
                .and_then(|l| l.rung.known()),
            choosing: Some(if from.is_none() {
                RelationEnd::From
            } else {
                RelationEnd::To
            }),
            ..Default::default()
        });
        cx.notify();
    }

    fn threshing_floor_choose_member(&mut self, member: RelationMember, cx: &mut Context<Self>) {
        let label = match &member {
            RelationMember::Org(org)
                if self.floor_map.is_some() && self.floor_orgs.get(*org).is_some() =>
            {
                self.threshing_floor_org_label(*org)
            }
            RelationMember::Org(_) => return,
            _ => {
                let Some(leaf) = self.threshing_floor_member_leaf(&member, cx) else {
                    return;
                };
                if self.threshing_floor_member(&leaf, cx).as_ref() != Some(&member) {
                    return;
                }
                self.pane_name(&leaf, cx).full()
            }
        };
        let editor = self
            .floor_relation
            .get_or_insert_with(RelationEditor::default);
        if editor.editing.is_some() {
            return;
        }
        editor.labels.retain(|(m, _)| m != &member);
        editor.labels.push((member.clone(), label));
        if editor.choosing == Some(RelationEnd::From)
            || (editor.actor.is_none() && editor.choosing != Some(RelationEnd::To))
        {
            for target in &mut editor.targets {
                if target.as_ref() == Some(&member) {
                    *target = None;
                }
            }
            editor.actor = Some(member);
            editor.target_slot = editor.targets.iter().position(Option::is_none);
        } else if editor.actor.as_ref() != Some(&member)
            && !editor.targets.iter().flatten().any(|m| m == &member)
        {
            let slot = editor
                .target_slot
                .filter(|i| matches!(editor.targets.get(*i), Some(None)))
                .or_else(|| editor.targets.iter().position(Option::is_none));
            if let Some(index) = slot {
                editor.targets[index] = Some(member);
            } else {
                editor.targets.push(Some(member));
                editor
                    .targets_scroll
                    .scroll_to_item(editor.targets.len() - 1);
            }
            editor.target_slot = editor.targets.iter().position(Option::is_none);
        }
        if let Some(index) = editor.target_slot {
            editor.targets_scroll.scroll_to_item(index);
        }
        editor.choosing = Some(if editor.actor.is_some() {
            RelationEnd::To
        } else {
            RelationEnd::From
        });
        editor.error = None;
        cx.notify();
    }

    fn threshing_floor_choose_endpoint(
        &mut self,
        seat: threshing_floor::SeatId,
        cx: &mut Context<Self>,
    ) {
        if (self.floor_map.is_some() && self.floor_orgs.owner(seat).is_some())
            || self.floor_orgs.owner(seat) == self.floor_org
        {
            self.threshing_floor_choose_member(RelationMember::Seat(seat), cx);
        }
    }

    /// A card carried onto a member card is filed under it: the card dropped ON
    /// is the parent (the actor, drawn above) and the carried card the child,
    /// the way a person files a thing by taking it to where it belongs. An Alt
    /// tether is the other gesture: it draws a line out of the card it started
    /// on, like the connector handle, so that card stays the actor.
    fn threshing_floor_drop_member(
        &mut self,
        drag: &PaneDrag,
        onto: threshing_floor::SeatId,
        cx: &mut Context<Self>,
    ) {
        let Some(dragged) = self.threshing_floor_member(&drag.leaf, cx) else {
            return;
        };
        let tether = drag.relation.get();
        // While collecting candidates, a pool card dropped on the Floor joins
        // the current draft; hitting a member must not replace its actor.
        if self.floor_relation.is_some() && matches!(dragged, RelationMember::Pool(_)) && !tether {
            self.threshing_floor_choose_member(dragged, cx);
            return;
        }
        let onto_member = RelationMember::Seat(onto);
        if dragged == onto_member || self.floor_orgs.owner(onto) != self.floor_org {
            return;
        }
        let dragged = (dragged, self.pane_name(&drag.leaf, cx).full());
        let onto = (onto_member, self.threshing_floor_seat_label(onto, cx));
        let (actor, target) = if tether {
            (dragged, onto)
        } else {
            (onto, dragged)
        };
        self.floor_relation = Some(RelationEditor {
            actor: Some(actor.0.clone()),
            targets: vec![Some(target.0.clone())],
            labels: vec![actor, target],
            choosing: Some(RelationEnd::To),
            ..Default::default()
        });
        cx.notify();
    }

    /// Resolve every live identity and stage membership in a copy. A missing or
    /// moved pane rejects the whole selection before a single live mutation.
    fn threshing_floor_prepare_relation(&self, cx: &App) -> Option<PreparedRelationship> {
        let editor = self.floor_relation.as_ref()?;
        let org = self.floor_org?;
        if editor.targets.iter().any(Option::is_none) {
            return None;
        }
        let mut members = Vec::new();
        for member in editor.actor.iter().chain(editor.targets.iter().flatten()) {
            if members.contains(member) {
                return None;
            }
            members.push(member.clone());
        }
        let mut orgs = self.floor_orgs.clone();
        let mut staged = Vec::new();
        let mut resolve = |member: &RelationMember| -> Option<threshing_floor::SeatId> {
            let leaf = self.threshing_floor_member_leaf(member, cx)?;
            let v = leaf.read(cx);
            match member {
                RelationMember::Seat(s) if orgs.owner(*s) == Some(org) => Some(*s),
                RelationMember::Pool(_)
                    if v.hosts_agent() && v.seat.is_none_or(|seat| !orgs.has_membership(seat)) =>
                {
                    let seat = v.seat.unwrap_or_else(threshing_floor::SeatId::mint);
                    orgs.assign(seat, org);
                    staged.push((leaf.clone(), seat));
                    Some(seat)
                }
                _ => None,
            }
        };
        let actor = resolve(editor.actor.as_ref()?)?;
        let targets = editor
            .targets
            .iter()
            .flatten()
            .map(&mut resolve)
            .collect::<Option<Vec<_>>>()?;
        let pairs = threshing_floor::RelationBatch {
            actor: Some(actor),
            targets,
            verb: editor.rung,
        }
        .ready(&orgs, org)?;
        Some(PreparedRelationship { org, staged, pairs })
    }

    fn threshing_floor_member_label(&self, member: &RelationMember, cx: &App) -> String {
        if let RelationMember::Org(org) = member {
            return self.threshing_floor_org_label(*org);
        }
        self.threshing_floor_member_leaf(member, cx)
            .map(|leaf| self.pane_name(&leaf, cx).full())
            .or_else(|| {
                self.floor_relation.as_ref().and_then(|e| {
                    e.labels
                        .iter()
                        .find(|(m, _)| m == member)
                        .map(|(_, label)| label.clone())
                })
            })
            .unwrap_or_else(|| self.lang.strings().ui.floor_unavailable.to_string())
    }

    /// Draw a relationship asked for outside the Floor: a pane or a tab
    /// dropped onto another tab and answered in the relate dialog
    /// (`relate_view.rs`).
    ///
    /// It goes through the Floor's own draft and save, so every rule the panel
    /// keeps holds here unchanged: pool panes are seated into the org, a moved
    /// or closed pane rejects the whole draw, and the batch's own checks run.
    /// The panel's open org, draft, map and feedback are put back afterwards,
    /// so a draft somebody left half made on the Floor survives a drop.
    ///
    /// The org is the one the seated side is already in. Two seated sides in
    /// different orgs are refused: a line across orgs is the System Map's.
    /// When nobody is seated, the org is named after the actor's left-bar
    /// project and reused by that name next time, so dropping tabs within one
    /// project builds one org rather than one per drop.
    pub(crate) fn floor_relate(
        &mut self,
        actor: &Entity<TerminalView>,
        targets: &[Entity<TerminalView>],
        rung: threshing_floor::Rung,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        let invalid = self.lang.strings().ui.floor_rel_invalid.to_string();
        let leaves: Vec<&Entity<TerminalView>> = std::iter::once(actor).chain(targets).collect();
        if targets.is_empty()
            || targets.contains(actor)
            || leaves.iter().any(|l| !l.read(cx).hosts_agent())
        {
            return Err(invalid);
        }
        let mut orgs: Vec<threshing_floor::OrgId> = leaves
            .iter()
            .filter_map(|l| l.read(cx).seat.and_then(|s| self.floor_orgs.owner(s)))
            .collect();
        orgs.sort_by_key(|o| o.0);
        orgs.dedup();
        if orgs.len() > 1 {
            return Err(self.lang.strings().entry.relate_split.to_string());
        }
        let (org, created) = match orgs.first() {
            Some(org) => (*org, false),
            None => {
                let name = self.relate_org_name(actor, cx);
                let known = self
                    .floor_orgs
                    .saved()
                    .iter()
                    .find(|o| o.name.as_deref() == Some(name.as_str()))
                    .map(|o| o.id);
                match known {
                    Some(id) => (id, false),
                    None => match self.floor_orgs.create(&name) {
                        Some(id) => (id, true),
                        None => return Err(invalid),
                    },
                }
            }
        };
        let kept_org = self.floor_org.replace(org);
        let kept_draft = self.floor_relation.take();
        let kept_feedback = self.floor_feedback.take();
        let kept_map = self.floor_map.take();
        let actor_member = self.threshing_floor_member(actor, cx);
        let target_members: Option<Vec<RelationMember>> = targets
            .iter()
            .map(|t| self.threshing_floor_member(t, cx))
            .collect();
        let result = match (actor_member, target_members) {
            (Some(actor), Some(targets)) => {
                let n = targets.len();
                self.floor_relation = Some(RelationEditor {
                    actor: Some(actor),
                    targets: targets.into_iter().map(Some).collect(),
                    rung: Some(rung),
                    ..Default::default()
                });
                self.threshing_floor_save_relation(cx);
                match self.floor_relation.take() {
                    None => Ok(n),
                    Some(editor) => Err(editor.error.unwrap_or(invalid)),
                }
            }
            _ => Err(invalid),
        };
        self.floor_org = kept_org;
        self.floor_relation = kept_draft;
        self.floor_feedback = kept_feedback;
        self.floor_map = kept_map;
        if created && result.is_err() {
            self.floor_orgs.delete(org);
        }
        result
    }

    /// The name an org made by a drop takes: the actor's left-bar project, else
    /// where the pane sits.
    fn relate_org_name(&self, actor: &Entity<TerminalView>, cx: &App) -> String {
        let id = actor.entity_id();
        self.tabs
            .iter()
            .position(|t| {
                let mut leaves = Vec::new();
                t.root.leaves(&mut leaves);
                leaves.iter().any(|l| l.entity_id() == id)
            })
            .and_then(|ti| self.place_of(ti).project)
            .and_then(|p| self.projects.iter().find(|q| q.id == p))
            .map(|p| p.label())
            .unwrap_or_else(|| self.pane_name(actor, cx).place())
    }

    fn threshing_floor_save_relation(&mut self, cx: &mut Context<Self>) {
        let Some(prepared) = self.threshing_floor_prepare_relation(cx) else {
            let missing = self
                .floor_relation
                .as_ref()
                .and_then(|e| {
                    e.actor
                        .iter()
                        .chain(e.targets.iter().flatten())
                        .find(|member| {
                            self.threshing_floor_member_leaf(member, cx)
                                .is_none_or(|leaf| {
                                    self.threshing_floor_member(&leaf, cx).as_ref() != Some(member)
                                })
                        })
                })
                .map(|member| self.threshing_floor_member_label(member, cx));
            let error = match missing {
                Some(name) => format!("{} · {name}", self.lang.strings().ui.floor_rel_invalid),
                None => self.lang.strings().ui.floor_rel_invalid.to_string(),
            };
            if let Some(editor) = &mut self.floor_relation {
                editor.error = Some(error);
                cx.notify();
            }
            return;
        };
        for (leaf, seat) in prepared.staged {
            self.chart.forget_seat(seat);
            self.threshing_floor_forget_pending(&leaf, seat, cx);
            self.floor_orgs.assign(seat, prepared.org);
            leaf.update(cx, |v, cx| v.set_seat(Some(seat), cx));
        }
        let count = prepared.pairs.len();
        for (actor, target, verb) in prepared.pairs {
            self.chart.draw(actor, target, verb);
            self.threshing_floor_forget_pair(actor, target, cx);
        }
        self.floor_relation = None;
        self.floor_feedback = Some(lang::fill(
            self.lang.strings().ui.floor_rel_done,
            &[("n", &count.to_string())],
        ));
        self.save(cx);
        cx.notify();
    }

    fn threshing_floor_member_card(
        &self,
        member: &RelationMember,
        sk: &skin::Skin,
        th: &theme::Theme,
        cx: &App,
    ) -> gpui::Div {
        let mut card = sk.action(
            div()
                .relative()
                .w(px(148.))
                .h(px(78.))
                .flex_none()
                .p_2()
                .flex()
                .flex_col()
                .gap(px(2.))
                .border_1()
                .border_color(th.accent.alpha(0.6))
                .rounded(sk.radius()),
            true,
        );
        if let RelationMember::Org(org) = member {
            return card
                .child(
                    div()
                        .truncate()
                        .font_weight(gpui::FontWeight::BOLD)
                        .child(SharedString::from(self.threshing_floor_org_label(*org))),
                )
                .child(self.lang.strings().ui.floor_map_whole_org);
        }
        if let Some(leaf) = self.threshing_floor_member_leaf(member, cx) {
            let v = leaf.read(cx);
            let name = self.pane_name(&leaf, cx);
            card = card
                .child(
                    div()
                        .truncate()
                        .text_size(sk.text_px(8.))
                        .text_color(th.text.alpha(0.65))
                        .child(SharedString::from(name.outer)),
                )
                .child(
                    div()
                        .truncate()
                        .font_weight(gpui::FontWeight::BOLD)
                        .child(SharedString::from(name.tab)),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(sk.text_px(8.))
                        .child(v.agent_status().state.label_in(self.lang)),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(sk.text_px(8.))
                        .text_color(th.text.alpha(0.65))
                        .child(SharedString::from(v.mode.label().to_string())),
                );
            if v.agent_access.is_off_limits() {
                card = card.child(
                    div()
                        .truncate()
                        .text_size(sk.text_px(8.))
                        .child(self.lang.strings().parts.pane_off_limits_badge),
                );
            }
        } else {
            card = card
                .child(div().truncate().child(SharedString::from(
                    self.threshing_floor_member_label(member, cx),
                )))
                .child(self.lang.strings().ui.floor_unavailable);
        }
        card
    }

    /// Always occupies the same space. The chart and pool below ARE the picker.
    fn threshing_floor_composer(
        &self,
        sk: &skin::Skin,
        th: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let ui = self.lang.strings().ui;
        let narrow = self.last_win.is_some_and(|(_, _, width, _)| width < 820.);
        let editor = self.floor_relation.as_ref();
        let map_open = self.floor_map.is_some();
        let actor = editor.and_then(|e| e.actor.clone()).or_else(|| {
            (!map_open)
                .then_some(self.threshing_floor_pick)
                .flatten()
                .map(RelationMember::Seat)
        });
        let targets = editor.map(|e| e.targets.clone()).unwrap_or_default();
        let map_ready = self.floor_map_prepare_relation(cx);
        let org_ready = (!map_open)
            .then(|| self.threshing_floor_prepare_relation(cx))
            .flatten();
        let ready = map_ready.is_some() || org_ready.is_some();
        let locked = editor.is_some_and(|e| e.editing.is_some());
        let mut title = div()
            .h(px(23.))
            .flex_none()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(th.accent)
                    .child(ui.floor_rel),
            )
            .child(div().flex_1());
        if let Some(leaf) = self
            .threshing_floor_pick
            .filter(|_| !map_open)
            .and_then(|s| self.threshing_floor_seat_leaf(s, cx))
        {
            title = title.child(
                Self::bezel_btn(sk, ui.floor_remove, false)
                    .id("floor-unseat")
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.threshing_floor_unseat(&leaf, cx)
                    })),
            );
        }
        let actor_card = actor
            .as_ref()
            .map(|m| self.threshing_floor_member_card(m, sk, th, cx))
            .unwrap_or_else(|| {
                div()
                    .w(px(148.))
                    .h(px(78.))
                    .flex_none()
                    .border_1()
                    .border_color(th.accent.alpha(0.5))
                    .rounded(sk.radius())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(SharedString::from(format!("+ {}", ui.floor_rel_from)))
            });
        let actor_slot = div()
            .id("floor-rel-from")
            .debug_selector(|| "floor-rel-from".to_string())
            .flex_none()
            .cursor_pointer()
            .child(
                div()
                    .h(px(17.))
                    .text_size(sk.text_px(8.))
                    .text_color(th.text.alpha(0.65))
                    .child(ui.floor_rel_from),
            )
            .child(actor_card)
            .on_click(cx.listener(move |ws, _, _, cx| {
                cx.stop_propagation();
                if locked {
                    return;
                }
                if ws.floor_relation.is_none() {
                    if ws.floor_map.is_some() {
                        ws.floor_relation = Some(RelationEditor::default());
                    } else {
                        ws.threshing_floor_begin_relation(None, None, cx)
                    }
                }
                if let Some(e) = &mut ws.floor_relation {
                    e.choosing = Some(RelationEnd::From)
                }
                cx.notify()
            }))
            .on_drop(cx.listener(|ws, d: &PaneDrag, _, cx| {
                if let Some(m) = ws.threshing_floor_member(&d.leaf, cx) {
                    let e = ws
                        .floor_relation
                        .get_or_insert_with(RelationEditor::default);
                    e.choosing = Some(RelationEnd::From);
                    ws.threshing_floor_choose_member(m, cx)
                }
            }))
            .on_drop(cx.listener(|ws, d: &OrgDrag, _, cx| {
                cx.stop_propagation();
                if ws.floor_map.is_none() {
                    return;
                }
                ws.floor_relation
                    .get_or_insert_with(RelationEditor::default)
                    .choosing = Some(RelationEnd::From);
                ws.threshing_floor_choose_member(RelationMember::Org(d.org), cx);
            }));
        let current = editor.and_then(|e| e.rung);
        let verb = current
            .map(|r| match r {
                threshing_floor::Rung::See => ui.floor_rung_see,
                threshing_floor::Rung::Read => ui.floor_rung_read,
                threshing_floor::Rung::Ask => ui.floor_rung_ask,
                threshing_floor::Rung::Prompt => ui.floor_rung_prompt,
            })
            .unwrap_or(ui.floor_rel_verb);
        let verb_slot = div()
            .flex_none()
            .w(px(108.))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(17.))
                    .text_size(sk.text_px(8.))
                    .text_color(th.text.alpha(0.65))
                    .child(ui.floor_rel_can),
            )
            .child(
                div().h(px(78.)).flex().items_center().child(
                    Self::bezel_btn(sk, &format!("{verb} ▾"), current.is_some())
                        .w_full()
                        .id("floor-rel-verb")
                        .debug_selector(|| "floor-rel-verb".to_string())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if ws.floor_relation.is_none() {
                                    if ws.floor_map.is_some() {
                                        ws.floor_relation = Some(RelationEditor::default());
                                    } else {
                                        ws.threshing_floor_begin_relation(
                                            ws.threshing_floor_pick,
                                            None,
                                            cx,
                                        )
                                    }
                                }
                                if let Some(e) = &mut ws.floor_relation {
                                    e.verbs_at = Some(ev.position)
                                }
                                cx.notify()
                            }),
                        ),
                ),
            );
        let mut target_strip = div()
            .id("floor-targets-strip")
            .debug_selector(|| "floor-targets-strip".to_string())
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .gap_2()
            .overflow_x_scroll();
        if let Some(editor) = editor {
            target_strip = target_strip.track_scroll(&editor.targets_scroll);
        }
        for (i, member) in targets.iter().enumerate() {
            let active = editor
                .is_some_and(|e| e.choosing == Some(RelationEnd::To) && e.target_slot == Some(i));
            let card = match member {
                Some(member) => self.threshing_floor_member_card(member, sk, th, cx),
                None => sk
                    .action(
                        div()
                            .relative()
                            .w(px(148.))
                            .h(px(78.))
                            .flex_none()
                            .border_1()
                            .border_color(if active {
                                th.accent
                            } else {
                                th.accent.alpha(0.5)
                            })
                            .rounded(sk.radius())
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap_1(),
                        active,
                    )
                    .child(div().text_size(sk.text_px(20.)).child("+"))
                    .child(
                        div()
                            .text_size(sk.text_px(9.))
                            .child(ui.floor_rel_empty_target),
                    ),
            };
            let mut card = card
                .id(SharedString::from(format!("floor-target-slot-{i}")))
                .debug_selector(move || format!("floor-target-slot-{i}"))
                .on_drop(cx.listener(move |ws, d: &OrgDrag, _, cx| {
                    cx.stop_propagation();
                    if ws.floor_map.is_none() {
                        return;
                    }
                    let editor = ws
                        .floor_relation
                        .get_or_insert_with(RelationEditor::default);
                    editor.choosing = Some(RelationEnd::To);
                    if matches!(editor.targets.get(i), Some(None)) {
                        editor.select_target_slot(i);
                    }
                    ws.threshing_floor_choose_member(RelationMember::Org(d.org), cx);
                }))
                .when(member.is_none(), |d| {
                    d.cursor_pointer()
                        .on_click(cx.listener(move |ws, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(e) = &mut ws.floor_relation {
                                e.select_target_slot(i);
                            }
                            cx.notify();
                        }))
                        .on_drop(cx.listener(move |ws, d: &PaneDrag, _, cx| {
                            cx.stop_propagation();
                            if let Some(member) = ws.threshing_floor_member(&d.leaf, cx) {
                                if ws
                                    .floor_relation
                                    .as_mut()
                                    .is_some_and(|e| e.select_target_slot(i))
                                {
                                    ws.threshing_floor_choose_member(member, cx);
                                }
                            }
                        }))
                });
            if !locked {
                card = card.child(
                    Self::bezel_btn(sk, "×", false)
                        .id(SharedString::from(format!("floor-target-remove-{i}")))
                        .debug_selector(move || format!("floor-target-remove-{i}"))
                        .absolute()
                        .right_0()
                        .top_0()
                        .on_click(cx.listener(move |ws, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(e) = &mut ws.floor_relation {
                                e.remove_target_slot(i);
                            }
                            cx.notify()
                        })),
                );
            }
            target_strip = target_strip.child(card);
        }
        let mut target_rail = div().flex().gap_2().min_w(px(0.)).h(px(78.));
        if !targets.is_empty() {
            target_rail = target_rail.child(target_strip);
        }
        if !locked {
            let (add, add_size) = add_target_face(
                sk.text_controls(),
                targets.is_empty(),
                ui.floor_rel_empty_target,
            );
            target_rail = target_rail.child(
                sk.bezel(false, 1.0)
                    .child(add)
                    .text_size(sk.text_px(add_size))
                    .flex()
                    .items_center()
                    .justify_center()
                    .id("floor-rel-to")
                    .debug_selector(|| "floor-rel-to".to_string())
                    .h(px(78.))
                    .w(px(if targets.is_empty() { 148. } else { 36. }))
                    .when(!targets.is_empty(), |d| d.flex_none())
                    .min_w(px(0.))
                    .on_click(cx.listener(|ws, _, _, cx| {
                        cx.stop_propagation();
                        if ws.floor_relation.is_none() {
                            if ws.floor_map.is_some() {
                                ws.floor_relation = Some(RelationEditor::default());
                            } else {
                                ws.threshing_floor_begin_relation(ws.threshing_floor_pick, None, cx)
                            }
                        }
                        if let Some(e) = &mut ws.floor_relation {
                            let index = e.targets.len();
                            e.targets.push(None);
                            e.select_target_slot(index);
                            e.error = None;
                        }
                        cx.notify()
                    })),
            );
        }
        let target_slot = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(17.))
                    .text_size(sk.text_px(8.))
                    .text_color(th.text.alpha(0.65))
                    .child(ui.floor_rel_to),
            )
            .child(target_rail)
            .on_drop(cx.listener(|ws, d: &PaneDrag, _, cx| {
                if let Some(m) = ws.threshing_floor_member(&d.leaf, cx) {
                    if ws.floor_relation.is_none() {
                        if ws.floor_map.is_some() {
                            ws.floor_relation = Some(RelationEditor::default());
                        } else {
                            ws.threshing_floor_begin_relation(ws.threshing_floor_pick, None, cx)
                        }
                    }
                    if let Some(e) = &mut ws.floor_relation {
                        e.choosing = Some(RelationEnd::To)
                    }
                    ws.threshing_floor_choose_member(m, cx)
                }
            }))
            .on_drop(cx.listener(|ws, d: &OrgDrag, _, cx| {
                cx.stop_propagation();
                if ws.floor_map.is_none() {
                    return;
                }
                ws.floor_relation
                    .get_or_insert_with(RelationEditor::default)
                    .choosing = Some(RelationEnd::To);
                ws.threshing_floor_choose_member(RelationMember::Org(d.org), cx);
            }));
        let staged = editor
            .map(|e| {
                e.actor
                    .iter()
                    .chain(e.targets.iter().flatten())
                    .filter(|m| matches!(m, RelationMember::Pool(_)))
                    .count()
            })
            .unwrap_or(0);
        let changed = org_ready
            .as_ref()
            .map(|p| {
                p.pairs
                    .iter()
                    .filter(|(a, t, _)| self.chart.line(*a, *t).is_some())
                    .count()
            })
            .or_else(|| {
                map_ready.as_ref().map(|pairs| {
                    pairs
                        .iter()
                        .filter(|(a, b, _)| match (a, b) {
                            (threshing_floor::End::Seat(from), threshing_floor::End::Seat(to))
                                if self.floor_orgs.owner(*from) == self.floor_orgs.owner(*to) =>
                            {
                                self.chart.line(*from, *to).is_some()
                            }
                            _ => self
                                .chart
                                .org_lines()
                                .iter()
                                .any(|line| line.from == *a && line.to == *b),
                        })
                        .count()
                })
            })
            .map(|n| n.to_string())
            .unwrap_or_else(|| ui.floor_unknown.to_string());
        let summary = editor
            .and_then(|e| e.error.clone())
            .or_else(|| {
                (!targets.is_empty()).then(|| {
                    lang::fill(
                        ui.floor_rel_summary,
                        &[
                            ("n", &targets.iter().flatten().count().to_string()),
                            ("added", &staged.to_string()),
                            ("changed", &changed.to_string()),
                        ],
                    )
                })
            })
            .or_else(|| self.floor_feedback.clone())
            .unwrap_or_else(|| ui.floor_rel_choose.to_string());
        let mut footer = div()
            .h(px(27.))
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(sk.text_px(8.5))
                    .text_color(th.text.alpha(0.7))
                    .child(SharedString::from(summary)),
            )
            .child(
                Self::bezel_btn(sk, ui.floor_rel_save, ready)
                    .id("floor-rel-save")
                    .debug_selector(|| "floor-rel-save".to_string())
                    .opacity(if ready { 1. } else { 0.4 })
                    .on_click(cx.listener(|ws, _, _, cx| {
                        cx.stop_propagation();
                        if ws.floor_map.is_some() {
                            ws.floor_map_save_relation(cx)
                        } else {
                            ws.threshing_floor_save_relation(cx)
                        }
                    })),
            )
            .child(
                Self::bezel_btn(sk, ui.dlg_cancel, false)
                    .id("floor-rel-cancel")
                    .debug_selector(|| "floor-rel-cancel".to_string())
                    .on_click(cx.listener(|ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.floor_relation = None;
                        cx.notify()
                    })),
            );
        if let Some((from, to)) = editor.and_then(|e| e.editing) {
            footer = footer.child(
                Self::bezel_btn(sk, ui.floor_erase, false)
                    .id("floor-rel-remove")
                    .debug_selector(|| "floor-rel-remove".to_string())
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.chart.erase(from, to);
                        ws.threshing_floor_forget_pair(from, to, cx);
                        ws.floor_relation = None;
                        ws.save(cx);
                        cx.notify()
                    })),
            );
        }
        sk.action(
            div()
                .id("floor-relationship-composer")
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .debug_selector(|| "floor-relationship-composer".to_string())
                .h(px(if narrow { 281. } else { 178. }))
                .flex_none()
                .min_w(px(0.))
                .p_3()
                .border_1()
                .border_color(th.accent.alpha(0.75))
                .rounded(sk.radius())
                .flex()
                .flex_col()
                .gap_2(),
            true,
        )
        .child(title)
        .child(
            div()
                .flex_none()
                .flex()
                .gap_2()
                .when(narrow, |d| d.flex_col())
                .min_w(px(0.))
                .child(
                    div()
                        .h(px(95.))
                        .flex_none()
                        .flex()
                        .gap_2()
                        .child(actor_slot)
                        .child(div().pt(px(39.)).child("→"))
                        .child(verb_slot),
                )
                .when(!narrow, |d| d.child(div().pt(px(39.)).child("→")))
                .child(target_slot),
        )
        .child(footer)
    }

    fn threshing_floor_verb_menu(
        &self,
        sk: &skin::Skin,
        th: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let at = self.floor_relation.as_ref()?.verbs_at?;
        let ui = self.lang.strings().ui;
        let mut menu = div()
            .id("floor-verb-menu")
            .debug_selector(|| "floor-verb-menu".to_string())
            .occlude()
            .w(px(150.))
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .bg(th.surface)
            .border_1()
            .border_color(th.accent)
            .rounded(sk.radius())
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|ws, _, _, cx| {
                if let Some(e) = &mut ws.floor_relation {
                    e.verbs_at = None
                }
                cx.notify()
            }));
        for (rung, label) in [
            (threshing_floor::Rung::See, ui.floor_rung_see),
            (threshing_floor::Rung::Read, ui.floor_rung_read),
            (threshing_floor::Rung::Ask, ui.floor_rung_ask),
            (threshing_floor::Rung::Prompt, ui.floor_rung_prompt),
        ] {
            menu = menu.child(
                Self::bezel_btn(
                    sk,
                    label,
                    self.floor_relation
                        .as_ref()
                        .is_some_and(|e| e.rung == Some(rung)),
                )
                .id(SharedString::from(format!("floor-rung-{rung:?}")))
                .debug_selector(move || format!("floor-rung-{rung:?}"))
                .on_click(cx.listener(move |ws, _, _, cx| {
                    cx.stop_propagation();
                    if let Some(e) = &mut ws.floor_relation {
                        e.rung = Some(rung);
                        e.verbs_at = None;
                        e.error = None
                    }
                    cx.notify()
                })),
            );
        }
        Some(deferred(anchored().position(at).child(menu)).into_any_element())
    }

    fn threshing_floor_relationship_controls(
        &self,
        sk: &skin::Skin,
        th: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let ui = self.lang.strings().ui;
        let mut controls = div().flex().flex_col().gap_2();
        if let Some((leaf, org)) = &self.floor_move {
            let leaf = leaf.clone();
            let org = *org;
            let n = self.floor_move_loses(&leaf, cx);
            let text = lang::fill(
                ui.floor_move_hint,
                &[
                    ("pane", &self.pane_name(&leaf, cx).full()),
                    ("n", &n.to_string()),
                ],
            );
            controls = controls.child(
                div()
                    .p_2()
                    .border_1()
                    .border_color(th.ansi[3])
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(SharedString::from(format!(
                        "{text} → {}",
                        self.threshing_floor_org_label(org)
                    )))
                    .child(
                        Self::bezel_btn(sk, ui.floor_move_confirm, false)
                            .id("floor-move-confirm")
                            .debug_selector(|| "floor-move-confirm".to_string())
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.threshing_floor_assign(&leaf, org, true, cx);
                            })),
                    )
                    .child(
                        Self::bezel_btn(sk, ui.dlg_cancel, false)
                            .id("floor-move-cancel")
                            .debug_selector(|| "floor-move-cancel".to_string())
                            .on_click(cx.listener(|ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.floor_move = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        controls.child(self.threshing_floor_composer(sk, th, cx))
    }

    /// The System Map: the higher-level view across every org. It carries a
    /// builder whose two ends are each a whole org or a single agent — the one
    /// place cross-org and whole-org relationships are drawn — a list of the
    /// relationships that span orgs (the ones a single org's chart cannot show),
    /// and a reference of every org with its members.
    /// The System Map's builder: two ends (an org or an agent each), a rung and
    /// Submit, then a drawer listing every line that spans orgs, with Remove.
    /// It sits where the org view's relationship builder sits; the map itself
    /// is drawn on the canvas below (`floor_map_canvas`).
    fn floor_map_builder(
        &self,
        sk: &skin::Skin,
        th: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let ui = self.lang.strings().ui;
        let Some(map) = self.floor_map.as_ref() else {
            return div().id("floor-system-map");
        };
        let rung_word = |r: threshing_floor::Rung| match r {
            threshing_floor::Rung::See => ui.floor_rung_see,
            threshing_floor::Rung::Read => ui.floor_rung_read,
            threshing_floor::Rung::Ask => ui.floor_rung_ask,
            threshing_floor::Rung::Prompt => ui.floor_rung_prompt,
        };

        let form = self.threshing_floor_composer(sk, th, cx);

        // ---- the relationships that span orgs ----
        let cross: Vec<threshing_floor::Line> = self
            .chart
            .saved()
            .iter()
            .filter(|l| {
                l.standing().is_some()
                    && self.floor_orgs.owner(l.from) != self.floor_orgs.owner(l.to)
            })
            .cloned()
            .collect();
        let org_lines = self.chart.org_lines().to_vec();
        let mut rels = div().flex().flex_col().gap_1();
        if cross.is_empty() && org_lines.is_empty() {
            rels = rels.child(
                div()
                    .text_color(th.text.alpha(0.6))
                    .child(SharedString::from(ui.floor_map_empty.to_string())),
            );
        }
        for l in &cross {
            let (from, to) = (l.from, l.to);
            let rung = l.standing().and_then(|r| r.known());
            let word = rung.map(rung_word).unwrap_or("?");
            let sentence = lang::fill(
                ui.floor_rel_sentence,
                &[
                    ("from", &self.threshing_floor_seat_label(from, cx)),
                    ("to", &self.threshing_floor_seat_label(to, cx)),
                    ("rung", word),
                ],
            );
            rels = rels.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(SharedString::from(sentence))
                    .child(
                        Self::bezel_btn(sk, ui.floor_map_remove, false)
                            .id(SharedString::from(format!(
                                "floor-map-rm-seat-{}-{}",
                                from.0, to.0
                            )))
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.chart.erase(from, to);
                                ws.threshing_floor_forget_pair(from, to, cx);
                                ws.save(cx);
                                cx.notify();
                            })),
                    ),
            );
        }
        for ol in &org_lines {
            let (from, to) = (ol.from, ol.to);
            let word = ol.rung.known().map(rung_word).unwrap_or("?");
            let sentence = lang::fill(
                ui.floor_rel_sentence,
                &[
                    ("from", &self.floor_map_end_label(from, cx)),
                    ("to", &self.floor_map_end_label(to, cx)),
                    ("rung", word),
                ],
            );
            rels = rels.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(SharedString::from(sentence))
                    .child(
                        Self::bezel_btn(sk, ui.floor_map_remove, false)
                            .id(SharedString::from(format!(
                                "floor-map-rm-org-{from:?}-{to:?}"
                            )))
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.chart.erase_org(from, to);
                                if let (Some(a), Some(b)) = (from.seat(), to.seat()) {
                                    ws.threshing_floor_forget_pair(a, b, cx);
                                }
                                ws.save(cx);
                                cx.notify();
                            })),
                    ),
            );
        }

        let open = map.rels_open;
        let count = cross.len() + org_lines.len();
        let drawer = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                Self::bezel_btn(
                    sk,
                    &format!(
                        "{} {} \u{b7} {count}",
                        if open { "\u{25be}" } else { "\u{25b8}" },
                        ui.floor_map_rels
                    ),
                    open,
                )
                .id("floor-map-rels-toggle")
                .debug_selector(|| "floor-map-rels-toggle".to_string())
                .flex_none()
                .on_click(cx.listener(|ws, _, _, cx| {
                    cx.stop_propagation();
                    if let Some(m) = &mut ws.floor_map {
                        m.rels_open = !m.rels_open;
                    }
                    cx.notify();
                })),
            )
            .when(open, |d| d.child(rels));
        div()
            .id("floor-system-map")
            .debug_selector(|| "floor-system-map".to_string())
            .flex_none()
            .max_h(px(320.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded(sk.rad_raw(8.))
            .border_1()
            .border_color(th.complement.alpha(0.45))
            .child(form)
            .child(drawer)
    }

    fn floor_map_move_drag(
        &mut self,
        pointer: Point<Pixels>,
        s: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = self.floor_map.as_mut().and_then(|m| m.drag.as_mut()) else {
            return false;
        };
        let delta = pointer - drag.start;
        if !drag.active && f32::from(delta.x).powi(2) + f32::from(delta.y).powi(2) <= 16. {
            return true;
        }
        drag.active = true;
        drag.at = [
            map_grid(drag.origin.0 + f32::from(delta.x) / s),
            map_grid(drag.origin.1 + f32::from(delta.y) / s),
        ];
        cx.notify();
        true
    }

    fn floor_map_drop_org(&mut self, drag: &OrgDrag, cx: &mut Context<Self>) -> bool {
        if self.floor_map.is_none()
            || !drag.moved.get()
            || drag.cancelled.get()
            || drag.rects.is_empty()
        {
            return false;
        }
        let at = map_drop_position(drag.at.get(), drag.org, &drag.rects);
        for (id, x, y, _, _) in &drag.rects {
            if self.floor_orgs.get(*id).is_some_and(|o| o.map_at.is_none()) {
                self.floor_orgs
                    .set_map_at(*id, Some([x.round() as i32, y.round() as i32]));
            }
        }
        self.floor_orgs.set_map_at(drag.org, Some(at));
        if let Some(map) = self.floor_map.as_mut() {
            map.suppress_click = true;
        }
        self.save(cx);
        cx.notify();
        true
    }

    /// Layout uses map units, independent of the current zoom and UI grade.
    /// With no saved positions this is the original largest-first wrapping pack.
    fn floor_map_layout(
        &self,
        by_seat: &std::collections::HashMap<threshing_floor::SeatId, (String, String)>,
    ) -> Vec<MapOrg> {
        let mut orgs: Vec<MapOrg> = self
            .floor_orgs
            .saved()
            .iter()
            .map(|o| {
                let keys: Vec<_> = o
                    .seats
                    .iter()
                    .map(|seat| match by_seat.get(seat) {
                        Some((project, name)) => (*seat, project.clone(), name.clone()),
                        None => (
                            *seat,
                            String::new(),
                            self.lang.strings().ui.floor_unavailable.to_string(),
                        ),
                    })
                    .collect();
                let placed = threshing_floor::layout(&keys, &self.chart);
                let cols = placed.iter().map(|p| p.col + 1.).fold(0., f32::max);
                let rows = placed.iter().map(|p| p.row + 1).max().unwrap_or(0) as f32;
                let w = (PAD * 2. + cols * (SEAT_W + COL_GAP) - COL_GAP).max(SEAT_W + PAD * 2.);
                let top = PAD + 18.;
                let h =
                    (top + rows * (SEAT_H + ROW_GAP) - ROW_GAP + PAD).max(top + SEAT_H * 0.5 + PAD);
                MapOrg {
                    org: o.id,
                    w,
                    h,
                    x: o.map_at.map_or(0., |at| at[0] as f32),
                    y: o.map_at.map_or(0., |at| at[1] as f32),
                    placed,
                }
            })
            .collect();
        orgs.sort_by(|a, b| {
            b.placed
                .len()
                .cmp(&a.placed.len())
                .then(a.org.0.cmp(&b.org.0))
        });
        let placed_bottom = orgs
            .iter()
            .filter(|o| {
                self.floor_orgs
                    .get(o.org)
                    .is_some_and(|saved| saved.map_at.is_some())
            })
            .map(|o| o.y + o.h)
            .reduce(f32::max);
        let unpacked: Vec<_> = orgs
            .iter()
            .filter(|o| {
                self.floor_orgs
                    .get(o.org)
                    .is_some_and(|saved| saved.map_at.is_none())
            })
            .collect();
        let area: f32 = unpacked.iter().map(|o| (o.w + 70.) * (o.h + 70.)).sum();
        let widest = unpacked.iter().map(|o| o.w).fold(0., f32::max);
        let wrap = widest.max(area.sqrt() * 1.6);
        let (mut x, mut y, mut row_h) = (PAD, placed_bottom.map_or(PAD, |b| b + 70.), 0_f32);
        for o in &mut orgs {
            if self
                .floor_orgs
                .get(o.org)
                .is_some_and(|saved| saved.map_at.is_some())
            {
                continue;
            }
            if x > PAD && x + o.w > wrap + PAD {
                x = PAD;
                y += row_h + 70.;
                row_h = 0.;
            }
            o.x = x;
            o.y = y;
            x += o.w + 70.;
            row_h = row_h.max(o.h);
        }
        if let Some(drag) = self.floor_map.as_ref().and_then(|m| m.drag.as_ref()) {
            if drag.active {
                if let Some(o) = orgs.iter_mut().find(|o| o.org == drag.org) {
                    o.x = drag.at[0] as f32;
                    o.y = drag.at[1] as f32;
                }
            }
        }
        orgs
    }

    /// The System Map, drawn the way the org chart is: on the same pan and zoom,
    /// every org a bordered region holding its seats in the chart's own tidy
    /// tree, with the lines between orgs routed border to border. Cards show
    /// a name, vitals and artifact; under 60% zoom the model and artifact
    /// provenance remain as compact lines. A card or
    /// an org's name opens that org's chart.
    fn floor_map_canvas(
        &self,
        facts: &[PaneFacts],
        map_keys: &std::collections::HashMap<threshing_floor::SeatId, (String, String)>,
        sk: &skin::Skin,
        th: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use threshing_floor::End;
        let ui = self.lang.strings().ui;
        let zoom = self.floor_view.zoom;
        let ui_scale = th.grade.scale.clamp(0.7, 1.6);
        let s = ui_scale * zoom;
        let (sw, sh, cg, rg, pad) = (SEAT_W * s, SEAT_H * s, COL_GAP * s, ROW_GAP * s, PAD * s);
        let top = pad + 18. * s;
        let rung_word = |r: threshing_floor::Rung| match r {
            threshing_floor::Rung::See => ui.floor_rung_see,
            threshing_floor::Rung::Read => ui.floor_rung_read,
            threshing_floor::Rung::Ask => ui.floor_rung_ask,
            threshing_floor::Rung::Prompt => ui.floor_rung_prompt,
        };
        let by_seat: std::collections::HashMap<threshing_floor::SeatId, &PaneFacts> = facts
            .iter()
            .filter_map(|f| f.seat.map(|s| (s, f)))
            .collect();
        let fact_of = |seat: threshing_floor::SeatId| by_seat.get(&seat).copied();

        let mut orgs = self.floor_map_layout(map_keys);
        for o in &mut orgs {
            o.x *= s;
            o.y *= s;
            o.w *= s;
            o.h *= s;
        }
        let map_rects: Vec<_> = orgs
            .iter()
            .map(|o| (o.org, o.x / s, o.y / s, o.w / s, o.h / s))
            .collect();
        let active_org = self
            .floor_map
            .as_ref()
            .and_then(|m| m.drag.as_ref())
            .filter(|d| d.active)
            .map(|d| d.org);
        let came_from = self.floor_map.as_ref().and_then(|m| m.came_from);
        let mut draw_orgs: Vec<_> = orgs.iter().collect();
        draw_orgs.sort_by_key(|o| Some(o.org) == active_org);
        let world_w = orgs.iter().map(|o| o.x + o.w).fold(0., f32::max) + pad;
        let world_h = orgs.iter().map(|o| o.y + o.h).fold(0., f32::max) + pad;
        // Where each seat landed, and in which org: the first org that lists
        // it, so a seat saved in two orgs is drawn (and wired) once per copy
        // but routed from its first.
        let mut spots: std::collections::HashMap<
            threshing_floor::SeatId,
            ((f32, f32), threshing_floor::OrgId),
        > = std::collections::HashMap::new();
        for o in &orgs {
            for p in &o.placed {
                spots.entry(p.seat).or_insert((
                    (
                        o.x + pad + p.col * (sw + cg),
                        o.y + top + p.row as f32 * (sh + rg),
                    ),
                    o.org,
                ));
            }
        }
        let seat_at = |seat: threshing_floor::SeatId| spots.get(&seat).map(|(at, _)| *at);
        let org_of_seat = |seat: threshing_floor::SeatId| spots.get(&seat).map(|(_, org)| *org);
        // Local chart wires remain visible as the structure inside each org.
        let mut paths: Vec<WireStroke> = Vec::new();
        let mut chips: Vec<((f32, f32), String, String)> = Vec::new();
        for line in self.chart.saved() {
            let (Some(a), Some(b)) = (seat_at(line.from), seat_at(line.to)) else {
                continue;
            };
            if org_of_seat(line.from) == org_of_seat(line.to) {
                let two_way = self.chart.line(line.to, line.from).is_some();
                let route = line_route(a, b, two_way, sw, sh, cg, rg);
                paths.push((route.points, line.is_bypass(), false));
            }
        }
        // A whole-org line to one of its own seats has no cross-org pair.
        // Keep the existing structural wire visible inside that org.
        for (index, line) in self.chart.org_lines().iter().enumerate() {
            let org_of = |end: End| match end {
                End::Org { org } => Some(org),
                End::Seat(seat) => org_of_seat(seat),
            };
            if org_of(line.from).is_none() || org_of(line.from) != org_of(line.to) {
                continue;
            }
            let rect_of = |end: End| match end {
                End::Seat(seat) => seat_at(seat).map(|(x, y)| (x, y, sw, sh)),
                End::Org { org } => orgs
                    .iter()
                    .find(|o| o.org == org)
                    .map(|o| (o.x, o.y, o.w, o.h)),
            };
            let (Some(from), Some(to)) = (rect_of(line.from), rect_of(line.to)) else {
                continue;
            };
            let pts = elbow(from, to);
            let word = line.rung.known().map_or(ui.floor_unknown, rung_word);
            chips.push((
                wire_label_at(&pts),
                lang::fill(ui.floor_rel_wire, &[("rung", word)]),
                format!("floor-map-internal-orgline-{index}"),
            ));
            paths.push((pts, false, false));
        }
        // Every directed org pair gets one border-to-border overview wire,
        // regardless of how many seat and whole-org lines it contains.
        let mut fan_counts = std::collections::HashMap::<(u64, u64), usize>::new();
        for bundle in map_wire_bundles(&self.chart, org_of_seat) {
            let (Some(from), Some(to)) = (
                orgs.iter().find(|o| o.org == bundle.from),
                orgs.iter().find(|o| o.org == bundle.to),
            ) else {
                continue;
            };
            let key = (
                bundle.from.0.min(bundle.to.0),
                bundle.from.0.max(bundle.to.0),
            );
            let count = fan_counts.entry(key).or_default();
            let fan = *count as f32 * 8. * s;
            *count += 1;
            let a = (from.x, from.y, from.w, from.h);
            let b = (to.x, to.y, to.w, to.h);
            let pts = if fan == 0. {
                elbow(a, b)
            } else {
                elbow_fanned(a, b, fan)
            };
            let word = bundle.strongest.map_or(ui.floor_unknown, rung_word);
            let label = map_wire_chip(
                lang::fill(ui.floor_rel_wire, &[("rung", word)]),
                bundle.count,
            );
            chips.push((
                wire_label_at(&pts),
                label,
                format!("floor-map-wire-{}-{}", bundle.from.0, bundle.to.0),
            ));
            paths.push((pts, false, false));
        }
        let line_ink = th.accent;
        let bypass_ink = th.ansi[3];
        let canvas = gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                for (pts, bypass, _) in &paths {
                    stroke_wire(
                        bounds,
                        pts,
                        if *bypass { bypass_ink } else { line_ink },
                        *bypass,
                        window,
                    );
                }
            },
        )
        .absolute()
        .inset_0();

        let mut world = div()
            .id("floor-map-world")
            .debug_selector(|| "floor-map-world".to_string())
            .absolute()
            .left(self.floor_view.offset.x)
            .top(self.floor_view.offset.y)
            .flex_none()
            .w(px(world_w.max(420. * s)))
            .h(px(world_h.max(sh + pad * 2.)));
        // Borders go down first, so wires and cards draw over them.
        for o in &draw_orgs {
            let org = o.org;
            let ink = th.ansi[6];
            let highlighted = Some(org) == active_org || Some(org) == came_from;
            let rects = map_rects.clone();
            let origin = (o.x / s, o.y / s);
            let org_drag = OrgDrag {
                org,
                at: std::rc::Rc::new(std::cell::Cell::new([
                    origin.0.round() as i32,
                    origin.1.round() as i32,
                ])),
                moved: std::rc::Rc::new(std::cell::Cell::new(false)),
                cancelled: std::rc::Rc::new(std::cell::Cell::new(false)),
                rects: rects.clone(),
                title: self.threshing_floor_org_label(org),
                ink: th.accent,
                bg: th.surface,
            };
            let press_drag = org_drag.clone();
            let drop_ink = th.accent;
            world = world.child(
                div()
                    .id(SharedString::from(format!("floor-map-org-{}", org.0)))
                    .debug_selector(move || format!("floor-map-org-{}", org.0))
                    .absolute()
                    .left(px(o.x))
                    .top(px(o.y))
                    .w(px(o.w))
                    .h(px(o.h))
                    .rounded(sk.rad_raw(8.))
                    .border_1()
                    .border_color(if highlighted {
                        th.accent
                    } else {
                        ink.alpha(0.55)
                    })
                    .bg(ink.alpha(0.025))
                    // A pane dropped on an org's region joins it, as a drop on
                    // the org's tab does: a pool agent is seated here, and one
                    // from another org gets the move-or-relate choice.
                    .drag_over::<PaneDrag>(move |st, _, _, _| {
                        st.border_color(drop_ink)
                            .bg(drop_ink.alpha(0.12))
                            .shadow(drop_glow(drop_ink, true))
                    })
                    .on_drop(cx.listener(move |ws, d: &PaneDrag, _, cx| {
                        if !d.relation.get() {
                            ws.floor_map_drop_pane(&d.leaf, org, cx);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            press_drag.cancelled.set(false);
                            press_drag.moved.set(false);
                            press_drag
                                .at
                                .set([origin.0.round() as i32, origin.1.round() as i32]);
                            if let Some(map) = ws.floor_map.as_mut() {
                                map.came_from = None;
                                map.suppress_click = false;
                                map.drag = Some(MapOrgDrag {
                                    org,
                                    start: ev.position,
                                    origin,
                                    at: [origin.0.round() as i32, origin.1.round() as i32],
                                    active: false,
                                    cancelled: press_drag.cancelled.clone(),
                                });
                            }
                            cx.notify();
                        }),
                    )
                    .on_drag(org_drag, {
                        let ws = cx.entity().downgrade();
                        move |drag, position, _window, app| {
                            let _ = ws.update(app, |ws, cx| {
                                if let Some(pending) =
                                    ws.floor_map.as_mut().and_then(|map| map.drag.as_mut())
                                {
                                    drag.at.set(pending.at);
                                    cx.notify();
                                }
                            });
                            app.new(|_| DragPreview {
                                title: drag.title.clone(),
                                offset: position,
                                ink: drag.ink,
                                bg: drag.bg,
                                tether: None,
                            })
                        }
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("floor-map-org-name-{}", org.0)))
                            .debug_selector(move || format!("floor-map-org-name-{}", org.0))
                            .absolute()
                            .left(px(10. * s))
                            .top(px(4. * s))
                            .max_w(px(o.w - 20. * s))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            // Held at a readable size however far out the view is.
                            .text_size(px((8.5 * ui_scale).max(8.5 * s)))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(ink)
                            .cursor_pointer()
                            .child(SharedString::from(format!(
                                "\u{25a3} {} \u{b7} {}",
                                self.threshing_floor_org_label(org).to_uppercase(),
                                o.placed.len()
                            )))
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                if ws.floor_map.as_ref().is_some_and(|m| m.suppress_click) {
                                    return;
                                }
                                if ws
                                    .floor_relation
                                    .as_ref()
                                    .is_some_and(|e| e.choosing.is_some())
                                {
                                    ws.threshing_floor_choose_member(RelationMember::Org(org), cx);
                                    return;
                                }
                                ws.threshing_floor_open_org(org, cx);
                            })),
                    ),
            );
        }
        world = world.child(canvas);
        for (at, word, id) in chips {
            world = world.child(
                div()
                    .id(SharedString::from(id.clone()))
                    .debug_selector(move || id.clone())
                    .absolute()
                    .left(px(at.0 - 30. * s))
                    .top(px(at.1 - 8. * s))
                    .px(px(3. * s))
                    .rounded(sk.rad_raw(3.))
                    .border_1()
                    .border_color(line_ink.alpha(0.6))
                    .bg(darken(th.surface, 0.55))
                    .text_size(px((7. * ui_scale).max(7.5 * s)))
                    .text_color(line_ink)
                    .whitespace_nowrap()
                    .child(SharedString::from(word)),
            );
        }
        // The cards, at the detail the zoom can carry.
        let far = zoom < 0.6;
        for o in &draw_orgs {
            let org = o.org;
            for p in &o.placed {
                let seat = p.seat;
                let (cx_, cy_) = (
                    o.x + pad + p.col * (sw + cg),
                    o.y + top + p.row as f32 * (sh + rg),
                );
                let f = fact_of(seat);
                let state_ink = f.map_or(th.text.alpha(0.4), |f| {
                    agent_state_glow(th, th.accent, f.state)
                });
                let name =
                    f.map_or_else(|| ui.floor_unavailable.to_string(), |f| f.name.tab.clone());
                let artifact = f.and_then(|f| f.artifact.as_ref());
                let (provenance, provenance_ink) = match (f, artifact) {
                    (None, _) => (ui.floor_map_comments_unknown, th.text.alpha(0.55)),
                    (_, None) => (ui.floor_map_no_artifact, th.accent),
                    (_, Some((_, _, crate::feedback::Feedback::Annotated, _))) => {
                        (ui.floor_map_human_comments, th.human)
                    }
                    (_, Some((_, _, crate::feedback::Feedback::None, _))) => {
                        (ui.floor_map_no_comments, th.text.alpha(0.65))
                    }
                    (_, Some((_, _, crate::feedback::Feedback::Unknown, _))) => {
                        (ui.floor_map_comments_unknown, th.text.alpha(0.55))
                    }
                };
                let card_drag = f.map(|f| PaneDrag {
                    leaf: f.leaf.clone(),
                    title: f.name.tab.clone(),
                    ink: th.accent,
                    bg: th.surface,
                    relation: Default::default(),
                });
                let mut card = div()
                    .id(SharedString::from(format!("floor-map-seat-{}", seat.0)))
                    .debug_selector(move || format!("floor-map-seat-{}", seat.0))
                    .absolute()
                    .left(px(cx_))
                    .top(px(cy_))
                    .w(px(sw))
                    .h(px(sh))
                    .overflow_hidden()
                    .rounded(sk.rad_raw(4.))
                    .border_1()
                    .border_color(if far {
                        state_ink
                    } else {
                        th.accent.alpha(0.55)
                    })
                    .bg(darken(th.surface, 0.5))
                    .cursor(gpui::CursorStyle::OpenHand)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when_some(card_drag, |d, drag| {
                        d.on_drag(drag, |drag, position, _window, cx| {
                            cx.new(|_| DragPreview {
                                title: drag.title.clone(),
                                offset: position,
                                ink: drag.ink,
                                bg: drag.bg,
                                tether: None,
                            })
                        })
                    })
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        if ws.floor_map.as_ref().is_some_and(|m| m.suppress_click) {
                            return;
                        }
                        if ws
                            .floor_relation
                            .as_ref()
                            .is_some_and(|e| e.choosing.is_some())
                        {
                            ws.threshing_floor_choose_endpoint(seat, cx);
                            return;
                        }
                        ws.threshing_floor_open_org(org, cx);
                    }));
                // The System Map reads as three centered information groups.
                // Type follows the card's world scale; only the smallest view
                // has a screen-space floor, so the labels still have pixels.
                let secondary = if far {
                    (18. * s).max(6. * ui_scale)
                } else {
                    12. * s
                };
                card = card
                    .p(px((8. * s).max(2. * ui_scale)))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .text_center()
                    .gap(px(if far { 6. * s } else { 4. * s }))
                    .child(
                        div()
                            .id(SharedString::from(format!("floor-map-name-{}", seat.0)))
                            .debug_selector(move || format!("floor-map-name-{}", seat.0))
                            .max_w_full()
                            .min_w(px(0.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(4. * s))
                            .child(
                                div()
                                    .size(px((5. * s).max(2. * ui_scale)))
                                    .flex_none()
                                    .rounded(sk.radius_pill())
                                    .bg(state_ink),
                            )
                            .child(
                                div()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(px((22. * s).max(6. * ui_scale)))
                                    .line_height(px((26.4 * s).max(7.2 * ui_scale)))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(th.text)
                                    .child(SharedString::from(name)),
                            ),
                    );
                if far {
                    card = card.child(
                        div()
                            .id(SharedString::from(format!("floor-map-model-{}", seat.0)))
                            .debug_selector(move || format!("floor-map-model-{}", seat.0))
                            .max_w_full()
                            .flex_none()
                            .truncate()
                            .text_size(px(secondary))
                            .line_height(px(secondary * 1.2))
                            .text_color(th.text.alpha(0.85))
                            .child(SharedString::from(
                                f.and_then(|f| f.model.as_deref())
                                    .unwrap_or(ui.floor_model_unknown)
                                    .to_string(),
                            )),
                    );
                } else {
                    let model = f
                        .map(|f| {
                            model_line(
                                &f.program,
                                f.model.as_deref(),
                                f.effort.as_deref(),
                                ui.floor_model_unknown,
                            )
                        })
                        .unwrap_or_else(|| ui.floor_model_unknown.to_string());
                    // A local typography projection: the shared org-card
                    // renderer and the org's skin retain their own dimensions.
                    let mut map_skin = sk.clone();
                    map_skin.scale = s;
                    map_skin.type_scale *= zoom * 1.5;
                    card = card
                        .when_some(f, |d, f| {
                            d.child(
                                self.threshing_floor_vitals(seat, f, &model, s, &map_skin, th)
                                    .w_full()
                                    .flex_none()
                                    .items_center()
                                    .text_center()
                                    .line_height(px(16. * s))
                                    .overflow_hidden(),
                            )
                        })
                        .when(f.is_none(), |d| {
                            d.child(
                                div()
                                    .max_w_full()
                                    .truncate()
                                    .text_size(px(12.75 * s))
                                    .line_height(px(16. * s))
                                    .text_color(th.text.alpha(0.85))
                                    .child(SharedString::from(model)),
                            )
                        })
                        .when_some(artifact, |d, (label, _, _, _)| {
                            d.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "floor-map-artifact-{}",
                                        seat.0
                                    )))
                                    .debug_selector(move || {
                                        format!("floor-map-artifact-{}", seat.0)
                                    })
                                    .max_w_full()
                                    .flex_none()
                                    .truncate()
                                    .text_size(px(secondary))
                                    .line_height(px(15. * s))
                                    .text_color(th.text)
                                    .child(SharedString::from(label.clone())),
                            )
                        });
                }
                card = card.child(
                    div()
                        .id(SharedString::from(format!(
                            "floor-map-provenance-{}",
                            seat.0
                        )))
                        .debug_selector(move || format!("floor-map-provenance-{}", seat.0))
                        .max_w_full()
                        .flex_none()
                        .truncate()
                        .text_size(px(secondary))
                        .line_height(px(if far { secondary * 1.2 } else { 15. * s }))
                        .text_color(provenance_ink)
                        .child(SharedString::from(provenance.to_string())),
                );
                world = world.child(card);
            }
        }
        world
    }

    /// What a person calls `leaf`: where its tab sits on the left bar, then
    /// its header's title (see [`threshing_floor::PaneName`]). Every place the War
    /// Room and its rail name a pane goes through here.
    pub(crate) fn pane_name(
        &self,
        leaf: &Entity<TerminalView>,
        cx: &App,
    ) -> threshing_floor::PaneName {
        let spine = self
            .tab_with_leaf(leaf.entity_id())
            .map(|ti| self.spine_path(ti))
            .unwrap_or_default();
        threshing_floor::PaneName::new(&spine, &leaf.read(cx).header_title())
    }

    /// An agent's question for another (`ask_agent`), or its read-back of a
    /// copy (`ask_answer`), decided here because the chart, the seat facts
    /// and the copies are the window's.
    pub(crate) fn ask_bridge(
        &mut self,
        call: &mcp::AskCall,
        cx: &mut Context<Self>,
    ) -> mcp::AskReply {
        match call {
            mcp::AskCall::Question(req) => self.ask_question(req, cx),
            mcp::AskCall::Answer {
                caller_pane,
                ask_id,
            } => match self.asks.of_asker(*ask_id, *caller_pane).cloned() {
                Some(a) => {
                    if let Some(refusal) = self.copy_refusal(&a, cx) {
                        self.forget_copy(*ask_id, cx);
                        return mcp::AskReply::Refused(refusal);
                    }
                    mcp::AskReply::Copy(threshing_floor::CopyStatus {
                        ask_id: *ask_id,
                        reads: a.reads,
                        press_limit: self.press_limit(),
                        stage: a.stage.clone(),
                    })
                }
                None => mcp::AskReply::Refused(threshing_floor::Refusal::NoSuchAsk),
            },
            mcp::AskCall::Prompt(req) => self.prompt_send(req, cx),
            mcp::AskCall::PromptStatus {
                caller_pane,
                prompt_id,
            } => match self.prompts.status_of_sender(
                *prompt_id,
                *caller_pane,
                crate::prompt::now_ms(),
            ) {
                Some(status) => mcp::AskReply::Prompt(status),
                // Not one of this window's own: it may have gone to an agent
                // on another machine, which a different book holds.
                None => self.far_prompt_status(prompt_id.0, *caller_pane).unwrap_or(
                    mcp::AskReply::Refused(threshing_floor::unrecorded_prompt(
                        *prompt_id,
                        crate::prompt::window_started_ms(),
                    )),
                ),
            },
            mcp::AskCall::Far(call) => self.far_bridge(call, cx),
            mcp::AskCall::Team { caller_pane, spec } => self.team_request(*caller_pane, spec, cx),
            mcp::AskCall::CloseTeam { caller_pane, name } => {
                self.team_close(*caller_pane, name.as_deref(), cx)
            }
        }
    }

    /// An agent's prompt for another (`prompt_agent`), decided here against
    /// the lines a person drew and handed to the book, which waits for the
    /// worker to come to rest. Nothing is typed in this call: typing is
    /// [`Self::prompt_tick`]'s, on the book's word.
    fn prompt_send(&mut self, req: &mcp::PromptRequest, cx: &mut Context<Self>) -> mcp::AskReply {
        let now = crate::prompt::now_ms();
        let caller = self.leaf_by_pane_id(req.caller_pane, cx);
        // A retry belongs to the original sender even if its worker has gone
        // or the line has since been erased. It never needs a second grant.
        if caller.is_some() {
            if let Some(key) = req.key.as_deref() {
                if let Some(status) = self.prompts.status_for_key(req.caller_pane, key, now) {
                    return mcp::AskReply::Prompt(status);
                }
            }
        }
        self.ask_seq = (self.ask_seq + 1).max(now);
        let id = threshing_floor::AskId(self.ask_seq);
        let target = self.leaf_by_shell_pid(req.target, cx);
        let from = caller.as_ref().and_then(|l| l.read(cx).seat);
        let to = target.as_ref().and_then(|l| l.read(cx).seat);
        let brief = crate::prompt::clean(&req.brief);
        let mut entry = askrecord::Entry {
            id,
            at_ms: now,
            from,
            to,
            via: "prompt".into(),
            stage: "refused".into(),
            refusal: None,
            question_len: brief.chars().count(),
            question_sha256: askrecord::fingerprint(&brief),
            program: None,
            model: None,
            reads_tokens: None,
            tokens_read: None,
            cost_usd: None,
        };
        let decided = match (caller.as_ref(), target.as_ref()) {
            (Some(c), Some(t)) => {
                let (cv, tv) = (c.read(cx), t.read(cx));
                entry.program = Some(tv.mode.label().to_string());
                threshing_floor::decide_prompt(
                    &self.mcp,
                    &self.chart,
                    &self.floor_orgs,
                    &cv.party(),
                    &prompt_party(tv),
                    c.entity_id() == t.entity_id(),
                    entry.question_len,
                )
            }
            _ => Err(threshing_floor::Refusal::Gone),
        };
        let (Ok(()), Some(c), Some(t)) = (decided.clone(), caller, target) else {
            let r = decided.err().unwrap_or(threshing_floor::Refusal::Gone);
            entry.refusal = refusal_code(&r);
            self.record(&entry);
            return mcp::AskReply::Refused(r);
        };
        let sender = self.pane_name(&c, cx).full();
        // Its last message can be read back from a Claude or Codex
        // conversation; the header says only what will happen.
        let returns = askcopy::Program::of_mode(t.read(cx).mode.label()).is_some();
        // A line a coordinator's `start_team` drew is not a line a person
        // drew, and the worker is told which it is.
        let team_line = from
            .zip(to)
            .and_then(|(f, t)| self.chart.line(f, t))
            .is_some_and(|l| l.team);
        let header = if team_line {
            crate::prompt::header_team(id, &sender, c.read(cx).shell_pid(), returns)
        } else {
            crate::prompt::header(id, &sender, c.read(cx).shell_pid(), returns)
        };
        // A steer says so under the header, which stays the first line.
        let header = if req.steer {
            format!("{header}\n{}", crate::prompt::STEER_NOTE)
        } else {
            header
        };
        let taken = self.prompts.send_durable(
            crate::prompt::NewPrompt {
                id,
                sender_pane: req.caller_pane,
                from,
                to,
                target_pid: req.target,
                key: req.key.clone(),
                text: crate::prompt::compose(&header, &brief),
                brief_len: entry.question_len,
                brief_sha256: entry.question_sha256.clone(),
                now_ms: now,
                steer: req.steer,
            },
            &self.prompt_key_path,
        );
        match taken {
            Ok(crate::prompt::Taken::New(status)) => {
                entry.stage = "waiting".into();
                self.record(&entry);
                cx.notify();
                mcp::AskReply::Prompt(status)
            }
            // A retry by key: the first prompt as it stands, recorded once.
            Ok(crate::prompt::Taken::Again(status)) => mcp::AskReply::Prompt(status),
            Err(r) => {
                entry.refusal = refusal_code(&r);
                self.record(&entry);
                mcp::AskReply::Refused(r)
            }
        }
    }

    /// One look at every worker with an open prompt, and what the book
    /// decides, done. Called on a short clock while any prompt is open.
    pub(crate) fn prompt_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompts.open().next().is_none() {
            return;
        }
        let now = crate::prompt::now_ms();
        let senders_gone: Vec<u64> = self
            .prompts
            .open()
            .map(|s| s.sender_pane)
            // A prompt another machine handed over has no pane here to have
            // closed: its sender is that machine, and it stays to its end.
            .filter(|p| !crate::far_floor_view::is_far_sender(*p))
            // Keep warm's pings come from the window itself, which never
            // closes under them; a switched-off keep warm is checked below.
            .filter(|p| !crate::keepwarm::is_sender(*p))
            // Hotiron has no pane either. Its window may be shut: the
            // person has already said send.
            .filter(|p| !crate::reader::is_sender(*p))
            .filter(|p| self.leaf_by_pane_id(*p, cx).is_none())
            .collect();
        self.reader_look_again(cx);
        let mut book = std::mem::take(&mut self.prompts);
        let mut ended = Vec::new();
        for pane in senders_gone {
            ended.extend(book.sender_gone(pane, now));
        }
        let acts = {
            let app: &App = cx;
            book.tick(now, |sent| self.prompt_look(sent, app))
        };
        self.prompts = book;
        for id in ended {
            self.record_prompt(id);
        }
        for act in acts {
            self.prompt_act(act, window, cx);
        }
    }

    /// What the book needs to know of a prompt's worker on this tick. The
    /// worker is found by its shell, or by its seat once a wake has given it
    /// a new one.
    fn prompt_look(&self, sent: &crate::prompt::Sent, cx: &App) -> crate::prompt::Worker {
        let leaf = self.leaf_by_shell_pid(sent.target_pid, cx).or_else(|| {
            sent.to
                .and_then(|seat| self.threshing_floor_seat_leaf(seat, cx))
        });
        let Some(leaf) = leaf else {
            return crate::prompt::Worker::gone();
        };
        let v = leaf.read(cx);
        // An asleep agent wakes in a fresh pane whose shell starts it again:
        // until it is an agent once more, it is waking, not gone.
        let waking = !v.mode.is_agent()
            && sent.woke_ms.is_some_and(|t| {
                crate::prompt::now_ms().saturating_sub(t) < crate::prompt::WAKE_GRACE_MS
            });
        // An agent the sleep signalled is on its way to asleep: a prompt in
        // that gap waits for a sleeper (`prompt_party` counts it an agent).
        let going_to_sleep = v.rest.stopping.is_some();
        let mut party = prompt_party(v);
        party.is_agent |= waking;
        let allowed = match self.leaf_by_pane_id(sent.sender_pane, cx) {
            // Another machine sent it: there is no seat here to hold a line.
            // What is checked again on every look is what let it in, that
            // machine's ceiling as it stands now, so a person who withdraws
            // it stops a prompt that has not been typed yet.
            None if crate::far_floor_view::is_far_sender(sent.sender_pane) => {
                self.far_inbound_allowed(sent.sender_pane, &party)
            }
            // A keep-warm ping: no seat and no line, because no agent sent
            // it. What let it in was a person's keep warm on this very pane,
            // and that is what is checked again on every look, so switching
            // it off stops a ping that has not been typed.
            None if crate::keepwarm::is_sender(sent.sender_pane) => {
                if v.keep_warm.is_some()
                    && v.pane_id() == Some(crate::keepwarm::pane_of(sent.sender_pane))
                {
                    Ok(())
                } else {
                    Err(threshing_floor::Refusal::Gone)
                }
            }
            // A person's notes: no seat and no line. Decided below.
            None if crate::reader::is_sender(sent.sender_pane) => Ok(()),
            Some(c) => threshing_floor::decide_prompt(
                &self.mcp,
                &self.chart,
                &self.floor_orgs,
                &c.read(cx).party(),
                &party,
                c.entity_id() == leaf.entity_id(),
                sent.brief_len.max(1),
            ),
            None => Err(threshing_floor::Refusal::Gone),
        };
        let (seen, label) = if going_to_sleep {
            (crate::prompt::Seen::Dormant, "going to sleep".to_string())
        } else if waking {
            (crate::prompt::Seen::Dormant, "starting again".to_string())
        } else if let (crate::prompt::Seen::Unreadable, Some(why)) =
            (v.prompt_seen(), v.stream_elsewhere())
        {
            // Asleep or resting still reads as such first, so it is woken.
            (crate::prompt::Seen::Unreadable, why.to_string())
        } else {
            (
                v.prompt_seen(),
                v.agent_status().state.label_in(lang::Lang::En).to_string(),
            )
        };
        let (allowed, unsure) = if crate::reader::is_sender(sent.sender_pane) {
            self.reader_allowed(sent.id, v.shell_pid(), &party)
        } else {
            (allowed, None)
        };
        crate::prompt::Worker {
            seen,
            running: v.turn_is_running(),
            label,
            takes_paste: v.takes_bracketed_paste(),
            picker: v.dial_picker_up(),
            person_key_ms: v.person_key_ms(),
            turn_began_ms: v.turn_began_ms(),
            rows: v.recent_lines(crate::prompt::LOOK_ROWS),
            allowed,
            unsure,
            pid: v.shell_pid(),
        }
    }

    /// One of the book's acts, done. Paste and Enter go through the pane's
    /// one prompt write, `TerminalView::type_prompt`, which refuses again for
    /// a pane a person has closed to agents since.
    fn prompt_act(&mut self, act: crate::prompt::Act, window: &mut Window, cx: &mut Context<Self>) {
        use crate::prompt::{Act, Keys};
        let now = crate::prompt::now_ms();
        let id = match act {
            Act::Wake(id)
            | Act::Paste(id)
            | Act::Enter(id)
            | Act::ReadReply(id)
            | Act::Probe(id)
            | Act::Record(id) => id,
        };
        let Some(sent) = self.prompts.get(id).cloned() else {
            return;
        };
        let leaf = self.leaf_by_shell_pid(sent.target_pid, cx);
        match act {
            Act::Record(_) => self.record_prompt(id),
            Act::ReadReply(_) => self.prompt_read_reply(id, crate::prompt::REPLY_TRIES, cx),
            Act::Probe(_) => self.prompt_read_reply(id, 1, cx),
            Act::Wake(_) => {
                let Some(leaf) = leaf else { return };
                if leaf.read(cx).rest.stopping.is_some() {
                    // Not asleep yet: nothing to wake, and the wake is asked
                    // for again on the next tick rather than a minute later.
                    self.prompts.wake_not_taken(id);
                } else if leaf.read(cx).rest.dormancy.asleep().is_some() {
                    self.wake_sleeper_as(&leaf, false, window, cx);
                    self.prompts.restarted(id);
                } else {
                    leaf.update(cx, |v, cx| {
                        v.rest.touch(std::time::Instant::now());
                        cx.notify();
                    });
                }
            }
            Act::Paste(_) | Act::Enter(_) => {
                let pasted = crate::prompt::paste_text(&sent);
                let keys = match act {
                    Act::Paste(_) => Keys::Paste(&pasted),
                    _ => Keys::Enter,
                };
                let typed = leaf.is_some_and(|leaf| {
                    leaf.update(cx, |v, cx| {
                        let typed = v.type_prompt(keys);
                        cx.notify();
                        typed
                    })
                });
                if !typed
                    && self.prompts.fail(
                        id,
                        "the worker's pane refused the keys: it closed, is no longer an agent, was marked read-only or off-limits, or its prompt does not take a paste",
                        now,
                    )
                {
                    self.record_prompt(id);
                }
            }
        }
    }

    /// The worker's last message after a prompt, read off the window's
    /// thread from whichever conversation its pane is bound to. The prompt's
    /// own number in that conversation is what proves the binding, so a guess
    /// that is wrong reads as unknown, never as another agent's words.
    fn prompt_read_reply(
        &mut self,
        id: threshing_floor::AskId,
        tries: u32,
        cx: &mut Context<Self>,
    ) {
        let Some(pid) = self.prompts.get(id).map(|s| s.target_pid) else {
            return;
        };
        let facts = std::sync::Arc::new(self.pane_facts(cx));
        cx.spawn(async move |this, cx| {
            // The screen comes to rest a moment before the program has
            // written its reply into the transcript (measured on Claude Code
            // and Codex both, 2026-10-27), so a reply not there yet is looked
            // for again, for a few seconds, before it is called unknown.
            let mut reply = Err(String::new());
            for attempt in 0..tries {
                if attempt > 0 {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(
                            crate::prompt::REPLY_RETRY_MS,
                        ))
                        .await;
                }
                let facts = facts.clone();
                reply = cx
                    .background_executor()
                    .spawn(async move {
                        let home =
                            std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
                        match paneident::resolve(&facts, &home).remove(&pid) {
                            Some(bound) => crate::prompt::read_reply(&bound.path, id),
                            None => Err(crate::prompt::NO_CONVERSATION.to_string()),
                        }
                    })
                    .await;
                if !reply
                    .as_ref()
                    .is_err_and(|why| crate::prompt::worth_another_look(why))
                {
                    break;
                }
            }
            let _ = this.update(cx, |ws, cx| {
                if ws.prompts.replied(id, reply, crate::prompt::now_ms()) {
                    ws.record_prompt(id);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// One stage of a prompt, for the record: its length and fingerprint,
    /// never its words.
    pub(super) fn record_prompt(&mut self, id: threshing_floor::AskId) {
        let Some(s) = self.prompts.get(id) else {
            return;
        };
        let entry = askrecord::Entry {
            id,
            at_ms: crate::prompt::now_ms(),
            from: s.from,
            to: s.to,
            via: if crate::keepwarm::is_sender(s.sender_pane) {
                "keep-warm".into()
            } else if crate::reader::is_sender(s.sender_pane) {
                "reader".into()
            } else {
                "prompt".into()
            },
            stage: s.stage.word().into(),
            refusal: None,
            question_len: s.brief_len,
            question_sha256: s.brief_sha256.clone(),
            program: None,
            model: None,
            reads_tokens: None,
            tokens_read: None,
            cost_usd: None,
        };
        self.record(&entry);
    }

    /// A copy's admission is not permission to deliver after revocation. A
    /// spent bypass remains a receipt for this one already-admitted question;
    /// explicit relationship edits and membership moves erase those receipts.
    fn copy_refusal(
        &self,
        a: &threshing_floor::CopyAsk,
        cx: &App,
    ) -> Option<threshing_floor::Refusal> {
        let Some(caller) = self.leaf_by_pane_id(a.asker_pane, cx) else {
            return Some(threshing_floor::Refusal::Gone);
        };
        let Some(target) = self.leaf_by_shell_pid(a.target_pid, cx) else {
            return Some(threshing_floor::Refusal::Gone);
        };
        let (c, t) = (caller.read(cx), target.read(cx));
        if a.from.is_none() || a.to.is_none() || c.seat != a.from || t.seat != a.to {
            return Some(threshing_floor::Refusal::Gone);
        }
        if !c.mode.is_agent() || askcopy::Program::of_mode(t.mode.label()) != Some(a.program) {
            return Some(threshing_floor::Refusal::NotAnAgent);
        }
        let mut receipt = threshing_floor::Chart::default();
        let chart = if a.via == "bypass" {
            // This transient chart checks the already-spent prompt against
            // today's global and target ceilings without spending it twice.
            receipt.grant_bypass(a.from.unwrap(), a.to.unwrap(), 1);
            &receipt
        } else {
            &self.chart
        };
        threshing_floor::decide_ask(
            &self.mcp,
            chart,
            &self.floor_orgs,
            &c.party(),
            &t.party(),
            false,
            a.question_len,
        )
        .err()
    }

    fn forget_copy(&mut self, id: threshing_floor::AskId, cx: &mut Context<Self>) {
        if let Some(a) = self.asks.remove(id) {
            if let Some(asker) = self.leaf_by_pane_id(a.asker_pane, cx) {
                asker.update(cx, |v, cx| {
                    if v.access_ask
                        .as_ref()
                        .is_some_and(|ask| ask.ask_id == Some(id))
                    {
                        v.access_ask = None;
                        cx.notify();
                    }
                });
            }
        }
    }

    fn threshing_floor_forget_pair(
        &mut self,
        from: threshing_floor::SeatId,
        to: threshing_floor::SeatId,
        cx: &mut Context<Self>,
    ) {
        self.asks.forget_pair(from, to);
        if let Some(asker) = self.threshing_floor_seat_leaf(from, cx) {
            asker.update(cx, |v, cx| {
                if v.access_ask
                    .as_ref()
                    .and_then(|a| a.ask_id)
                    .is_some_and(|id| self.asks.get(id).is_none())
                {
                    v.access_ask = None;
                    cx.notify();
                }
            });
        }
    }

    /// The person's press limit: a copy reading more waits for their Yes.
    pub(crate) fn press_limit(&self) -> u64 {
        self.ask_press_tokens
            .unwrap_or(threshing_floor::ASK_PRESS_TOKENS)
    }

    /// A line from the asker's seat must reach as far as ask
    /// (`threshing_floor::decide_ask`). A cheap ask is answered from what the window
    /// can already show; a copy is priced, and starts at once when it reads no
    /// more than the person's press limit, or goes to the rail for their Yes.
    /// Every ask — refused or answered — leaves one line in the record,
    /// without its words.
    fn ask_question(&mut self, req: &mcp::AskRequest, cx: &mut Context<Self>) -> mcp::AskReply {
        let now_ms = now_ms();
        self.ask_seq = (self.ask_seq + 1).max(now_ms);
        let id = threshing_floor::AskId(self.ask_seq);
        let caller = self.leaf_by_pane_id(req.caller_pane, cx);
        let target = self.leaf_by_shell_pid(req.target, cx);
        let from = caller.as_ref().and_then(|l| l.read(cx).seat);
        let to = target.as_ref().and_then(|l| l.read(cx).seat);
        let via = from.zip(to).map_or("none", |(f, t)| {
            threshing_floor::ask_via(&self.chart, &self.floor_orgs, f, t)
        });
        let mut entry = askrecord::Entry {
            id,
            at_ms: now_ms,
            from,
            to,
            via: via.into(),
            stage: "refused".into(),
            refusal: None,
            question_len: req.question.chars().count(),
            question_sha256: askrecord::fingerprint(&req.question),
            program: None,
            model: None,
            reads_tokens: None,
            tokens_read: None,
            cost_usd: None,
        };
        let reply = match (caller.as_ref(), target.as_ref()) {
            (Some(c), Some(t)) => self.decide_question(req, id, c, t, &mut entry, cx),
            _ => mcp::AskReply::Refused(threshing_floor::Refusal::Gone),
        };
        if let mcp::AskReply::Refused(r) = &reply {
            entry.refusal = refusal_code(r);
        }
        self.record(&entry);
        // A copy, once priced and recorded, goes on: to the rail for a press,
        // or straight to work under the limit. A bypass spends its prompt
        // here, once the copy is sure to be asked for.
        if let mcp::AskReply::Copy(status) = &reply {
            if let (Some(f), Some(t), "bypass") = (from, to, via) {
                self.chart.spend(f, t);
                self.save(cx);
            }
            match status.stage {
                threshing_floor::CopyStage::AwaitingPress => self.raise_copy_card(id, cx),
                threshing_floor::CopyStage::Running => self.start_copy(id, "copy_started", cx),
                _ => {}
            }
        }
        reply
    }

    fn decide_question(
        &mut self,
        req: &mcp::AskRequest,
        id: threshing_floor::AskId,
        caller: &Entity<TerminalView>,
        target: &Entity<TerminalView>,
        entry: &mut askrecord::Entry,
        cx: &mut Context<Self>,
    ) -> mcp::AskReply {
        let (c, t) = (caller.read(cx), target.read(cx));
        let q = req.question.chars().count();
        let same = caller.entity_id() == target.entity_id();
        let via = match threshing_floor::decide_ask(
            &self.mcp,
            &self.chart,
            &self.floor_orgs,
            &c.party(),
            &t.party(),
            same,
            q,
        ) {
            Ok(via) => via,
            Err(r) => return mcp::AskReply::Refused(r),
        };
        let vit = t.shell_pid().and_then(|pid| self.agent_vitals.get(&pid));
        entry.program = Some(t.mode.label().to_string());
        if req.copy {
            let Some(program) = askcopy::Program::of_mode(t.mode.label()) else {
                return mcp::AskReply::Refused(threshing_floor::Refusal::CannotCopy);
            };
            // One at a time: a copy running or waiting, or any ask of this
            // agent's still on the person's rail.
            if self.asks.busy(req.caller_pane) || c.access_ask.is_some() {
                return mcp::AskReply::Refused(threshing_floor::Refusal::Busy);
            }
            // Priced by the transport, off this thread, from the transcript
            // the copy would fork. No price is no copy.
            let Some(price) = &req.price else {
                return mcp::AskReply::Refused(threshing_floor::Refusal::ConversationUnnamed);
            };
            let conversation = match &price.conversation {
                Ok(c) => c.clone(),
                Err(r) => return mcp::AskReply::Refused(r.clone()),
            };
            let (reads, model) = (price.reads, price.model.clone());
            let limit = self.press_limit();
            let stage = if threshing_floor::copy_waits_for_press(reads, limit) {
                threshing_floor::CopyStage::AwaitingPress
            } else {
                threshing_floor::CopyStage::Running
            };
            entry.program = Some(program.word().to_string());
            entry.model = model.clone();
            entry.reads_tokens = reads;
            entry.stage = "priced".into();
            self.asks.open(
                id,
                threshing_floor::CopyAsk {
                    asker_pane: req.caller_pane,
                    from: entry.from,
                    to: entry.to,
                    target_pid: req.target,
                    via,
                    reads,
                    model,
                    question: req.question.clone(),
                    question_len: entry.question_len,
                    question_sha256: entry.question_sha256.clone(),
                    program,
                    conversation,
                    stage: stage.clone(),
                },
            );
            return mcp::AskReply::Copy(threshing_floor::CopyStatus {
                ask_id: id,
                reads,
                press_limit: limit,
                stage,
            });
        }
        // `tab_with_leaf`, not `tab_index_of`: the second matches a tab's
        // first pane only, and a seat in a split would answer with no project.
        let project = self
            .tab_with_leaf(target.entity_id())
            .and_then(|ti| self.place_of(ti).project)
            .and_then(|id| self.project_at(id))
            .and_then(|p| p.name.clone());
        let seat = threshing_floor::SeatView {
            title: seat_title(t),
            project,
            role: t.seat.map(|s| self.chart.role_of(s)),
            state: t.agent_status().state.label_in(self.lang).to_string(),
            model: vit.and_then(|v| v.model.clone()),
            size: vit.and_then(|v| v.tokens),
        };
        entry.model = seat.model.clone();
        entry.stage = "cheap".into();
        mcp::AskReply::Cheap(threshing_floor::CheapAnswer {
            ask_id: id,
            seat,
            // A guessed conversation may be another agent's: answer with no
            // summary rather than a stranger's words.
            summary: t
                .bench
                .latest_response()
                .filter(|_| t.bench_is_its_own())
                .map(|r| threshing_floor::Summary {
                    brief: r.brief.clone(),
                    layman: r.layman.clone(),
                }),
            note: t.saved_note().map(|n| match n.title {
                Some(title) if !n.text.is_empty() => format!("{title} — {}", n.text),
                Some(title) => title,
                None => n.text,
            }),
            via: via.into(),
        })
    }

    /// Append one stage to this window's ask record, and read the numbers
    /// back for the Threshing Floor.
    pub(super) fn record(&mut self, entry: &askrecord::Entry) {
        let record = askrecord::path_for(crate::instance::key());
        if let Err(e) = askrecord::append(&record, entry) {
            eprintln!("[threshing-floor] the ask record could not be written: {e}");
        }
        self.ask_numbers = askrecord::numbers_for(crate::instance::key()).ok();
    }

    /// One stage of a copy ask, for the record.
    fn record_copy(
        &mut self,
        id: threshing_floor::AskId,
        stage: &str,
        tweak: impl FnOnce(&mut askrecord::Entry),
    ) {
        let Some(a) = self.asks.get(id) else {
            return;
        };
        let mut entry = askrecord::Entry {
            id,
            at_ms: now_ms(),
            from: a.from,
            to: a.to,
            via: a.via.into(),
            stage: stage.into(),
            refusal: None,
            question_len: a.question_len,
            question_sha256: a.question_sha256.clone(),
            program: Some(a.program.word().to_string()),
            model: a.model.clone(),
            reads_tokens: a.reads,
            tokens_read: None,
            cost_usd: None,
        };
        tweak(&mut entry);
        self.record(&entry);
    }

    /// Put a priced copy on the asker's rail row, for a person's Yes or No.
    fn raise_copy_card(&mut self, id: threshing_floor::AskId, cx: &mut Context<Self>) {
        let Some(a) = self.asks.get(id).cloned() else {
            return;
        };
        let title = self
            .leaf_by_shell_pid(a.target_pid, cx)
            .map(|t| self.pane_name(&t, cx).full());
        let ask = access::Ask {
            change: access::Change::Copy,
            pid: Some(a.target_pid),
            target_key: None,
            title,
            why: access::excerpt(&a.question),
            at: std::time::Instant::now(),
            risk: Some(threshing_floor::risk(&threshing_floor::RiskFacts::Copy {
                reads: a.reads,
            })),
            prompts: access::BYPASS_PROMPTS,
            reads: a.reads,
            ask_id: Some(id),
        };
        if let Some(asker) = self.leaf_by_pane_id(a.asker_pane, cx) {
            asker.update(cx, |v, cx| {
                v.access_ask = Some(ask);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Start a copy ask's copy, on a thread of its own: resolve which
    /// conversation the asked pane holds (named by its agent, and by no other
    /// pane), read the agent's program, folder and environment, run the copy
    /// and hand the answer back here. Called under the press limit by the ask
    /// itself and over it by the rail's Yes — nowhere else.
    fn start_copy(&mut self, id: threshing_floor::AskId, stage: &str, cx: &mut Context<Self>) {
        let Some(a) = self.asks.get(id).cloned() else {
            return;
        };
        if self.copy_refusal(&a, cx).is_some() {
            self.forget_copy(id, cx);
            return;
        }
        self.asks.set(id, threshing_floor::CopyStage::Running);
        self.record_copy(id, stage, |_| {});
        let facts = self.pane_facts(cx);
        let (tx, rx) = futures::channel::oneshot::channel();
        let spawned = std::thread::Builder::new()
            .name("td-ask-copy".into())
            .spawn(move || {
                let out = (|| {
                    let home = crate::session::home_dir();
                    let bound = paneident::resolve(&facts, &home);
                    let conversation = askcopy::conversation_for(&bound, a.target_pid)?;
                    if conversation != a.conversation {
                        return Err(askcopy::End::Failed(
                            "the agent is in another conversation than the one priced; ask again"
                                .into(),
                        ));
                    }
                    let plan = askcopy::prepare(
                        a.program,
                        a.target_pid,
                        &conversation,
                        a.model.as_deref(),
                    )?;
                    askcopy::run(&plan, &a.question)
                })();
                let _ = tx.send(out);
            });
        if spawned.is_err() {
            self.copy_finished(
                id,
                Err(askcopy::End::Failed("no thread for the copy".into())),
                cx,
            );
            return;
        }
        cx.spawn(async move |this, cx| {
            let out = rx
                .await
                .unwrap_or_else(|_| Err(askcopy::End::Failed("the copy's thread stopped".into())));
            let _ = this.update(cx, |ws: &mut Workspace, cx| ws.copy_finished(id, out, cx));
        })
        .detach();
    }

    /// A copy's answer, or why there is none, into the book and the record.
    /// The asker reads it with `ask_answer`; nothing is typed into its
    /// terminal, because a line there is signed as its person's and a copy
    /// finishing is not something a person did.
    fn copy_finished(
        &mut self,
        id: threshing_floor::AskId,
        out: Result<askcopy::Answer, askcopy::End>,
        cx: &mut Context<Self>,
    ) {
        let Some(a) = self.asks.get(id) else {
            return;
        };
        if self.copy_refusal(a, cx).is_some() {
            self.forget_copy(id, cx);
            return;
        }
        let (stage, word) = match out {
            Ok(a) => (
                threshing_floor::CopyStage::Answered {
                    answer: a.text,
                    tokens_read: a.tokens_read,
                    cost_usd: a.cost_usd,
                },
                "answered",
            ),
            Err(askcopy::End::Refused(refusal)) => {
                (threshing_floor::CopyStage::Refused { refusal }, "refused")
            }
            Err(askcopy::End::Failed(why)) => {
                (threshing_floor::CopyStage::Failed { why }, "failed")
            }
        };
        let (tokens_read, cost_usd, refusal) = match &stage {
            threshing_floor::CopyStage::Answered {
                tokens_read,
                cost_usd,
                ..
            } => (*tokens_read, *cost_usd, None),
            threshing_floor::CopyStage::Refused { refusal } => (None, None, refusal_code(refusal)),
            _ => (None, None, None),
        };
        if self.asks.set(id, stage).is_none() {
            return;
        }
        self.record_copy(id, word, |e| {
            e.tokens_read = tokens_read;
            e.cost_usd = cost_usd;
            e.refusal = refusal;
        });
        cx.notify();
    }

    /// A person's answer to a copy card: Yes starts it, No declines it.
    /// Called by `rail_answer` only. Returns what came of it.
    pub(crate) fn answer_copy(
        &mut self,
        id: Option<threshing_floor::AskId>,
        answer: access::Answer,
        cx: &mut Context<Self>,
    ) -> access::Outcome {
        let Some(id) = id.filter(|id| {
            self.asks
                .get(*id)
                .is_some_and(|a| a.stage == threshing_floor::CopyStage::AwaitingPress)
        }) else {
            return access::Outcome::Gone;
        };
        if self
            .asks
            .get(id)
            .is_some_and(|a| self.copy_refusal(a, cx).is_some())
        {
            self.forget_copy(id, cx);
            return access::Outcome::Gone;
        }
        match answer {
            access::Answer::Yes => {
                let alive = self
                    .asks
                    .get(id)
                    .is_some_and(|a| self.leaf_by_shell_pid(a.target_pid, cx).is_some());
                if !alive {
                    self.asks.set(
                        id,
                        threshing_floor::CopyStage::Failed {
                            why: "the pane asked has closed".into(),
                        },
                    );
                    self.record_copy(id, "failed", |_| {});
                    return access::Outcome::Gone;
                }
                self.start_copy(id, "pressed", cx);
                access::Outcome::Done
            }
            access::Answer::No => {
                self.asks.set(id, threshing_floor::CopyStage::Declined);
                self.record_copy(id, "declined", |_| {});
                access::Outcome::Kept
            }
        }
    }
    /// Close the Threshing Floor and let go of any half-drawn line.
    pub(crate) fn close_threshing_floor(&mut self) {
        self.floor_view.drag = None;
        self.floor_view.direction_layout = None;
        if let Some(map) = self.floor_map.as_mut() {
            map.drag = None;
        }
        self.floor_view.bounds.set(None);
        self.threshing_floor = false;
        self.threshing_floor_pick = None;
        self.floor_relation = None;
        self.floor_org_edit = None;
        self.floor_move = None;
        self.floor_delete_org = None;
        self.floor_drop = None;
        self.take_floor_drag();
        self.floor_context = None;
        self.floor_feedback = None;
        self.threshing_floor_query = EditBuffer::seeded("");
    }

    /// A person seated a pane: mint its seat and save it with the pane.
    fn threshing_floor_seat(&mut self, leaf: &Entity<TerminalView>, cx: &mut Context<Self>) {
        if let Some(org) = self.floor_org {
            self.threshing_floor_assign(leaf, org, false, cx);
        }
    }

    /// Both removal targets and the click alternative revoke the same authority.
    pub(super) fn threshing_floor_unseat(
        &mut self,
        leaf: &Entity<TerminalView>,
        cx: &mut Context<Self>,
    ) {
        let Some(seat) = leaf.read(cx).seat else {
            return;
        };
        self.chart.forget_seat(seat);
        self.floor_orgs.remove(seat);
        self.threshing_floor_forget_pending(leaf, seat, cx);
        self.floor_relation = None;
        self.floor_move = None;
        self.floor_drop = None;
        self.floor_context = None;
        // An agent a team started is still one after it leaves the Floor:
        // the mark moves from its seat to the pane, so it keeps counting
        // under the window's limit while it runs.
        let member = self.team.teams.is_member(seat);
        leaf.update(cx, |v, cx| {
            v.set_agent_access(threshing_floor::AgentAccess::OffLimits, cx);
            v.set_seat(None, cx);
            v.team_member |= member;
        });
        self.floor_feedback = Some(lang::fill(
            self.lang.strings().ui.floor_removed,
            &[("pane", &self.pane_name(leaf, cx).tab)],
        ));
        if self.threshing_floor_pick == Some(seat) {
            self.threshing_floor_pick = None;
        }
        self.save(cx);
        cx.notify();
    }

    /// Membership changes invalidate both directions and every waiting card.
    fn threshing_floor_forget_pending(
        &mut self,
        leaf: &Entity<TerminalView>,
        seat: threshing_floor::SeatId,
        cx: &mut Context<Self>,
    ) {
        self.asks.forget_seat(seat);
        let pid = leaf.read(cx).shell_pid();
        for tab in &self.tabs {
            let mut leaves = Vec::new();
            tab.root.leaves(&mut leaves);
            for pane in leaves {
                let related = pane == leaf
                    || pane
                        .read(cx)
                        .access_ask
                        .as_ref()
                        .is_some_and(|ask| pid.is_some() && ask.pid == pid);
                if related {
                    pane.update(cx, |v, cx| {
                        v.access_ask = None;
                        cx.notify();
                    });
                }
            }
        }
    }

    /// Selection never grants a relationship or changes a card's dimensions.
    fn threshing_floor_click_seat(
        &mut self,
        seat: threshing_floor::SeatId,
        cx: &mut Context<Self>,
    ) {
        if self
            .floor_relation
            .as_ref()
            .is_some_and(|e| e.choosing.is_some())
        {
            self.threshing_floor_choose_endpoint(seat, cx);
        } else {
            self.threshing_floor_pick = if self.threshing_floor_pick == Some(seat) {
                None
            } else {
                Some(seat)
            };
            cx.notify();
        }
    }

    fn threshing_floor_cycle_direction(
        &mut self,
        from: threshing_floor::SeatId,
        to: threshing_floor::SeatId,
        cx: &mut Context<Self>,
    ) {
        let before = [
            self.chart.line(from, to).cloned(),
            self.chart.line(to, from).cloned(),
        ];
        if !self.chart.cycle_direction(from, to) {
            return;
        }
        for ((a, b), old) in [(from, to), (to, from)].into_iter().zip(before) {
            if old.as_ref() != self.chart.line(a, b) {
                self.threshing_floor_forget_pair(a, b, cx);
            }
        }
        self.floor_relation = None;
        self.save(cx);
        cx.notify();
    }

    /// The edge label opens an explicit editor; it never cycles a permission.
    fn threshing_floor_click_line(
        &mut self,
        from: threshing_floor::SeatId,
        to: threshing_floor::SeatId,
        cx: &mut Context<Self>,
    ) {
        self.threshing_floor_begin_relation(Some(from), Some(to), cx);
        if let Some(e) = &mut self.floor_relation {
            e.editing = Some((from, to));
            e.choosing = None;
        }
    }
}

/// A line between two seats; a bypass is drawn dashed.
/// The dogleg a relationship line takes from one seat to another, in chart
/// pixels, plus the point its rung label sits on. Pure geometry so the routing
/// can be tested without a window: `(fx, fy)` and `(tx, ty)` are the seats'
/// top-left corners, each `sw`×`sh`, with `cg`/`rg` the column/row gaps that
/// form the gutters a line runs down to miss the boxes between its ends.
///
/// The row test is the load-bearing line. One row down is a full pitch
/// (`sh + rg`); two rows down is two pitches. The threshold sits halfway
/// between, so an adjacent card takes the straight next-row path — a
/// same-column pair collapses to one vertical line with the label between the
/// cards — and only a line that actually clears a box in between detours into a
/// side gutter. A smaller threshold (the earlier `sh + rg/2`) mistook every
/// adjacent stacked card for a multi-row jump and sent its line off the left
/// edge through the column-0 gutter.
fn wire_route(
    (fx, fy): (f32, f32),
    (tx, ty): (f32, f32),
    sw: f32,
    sh: f32,
    cg: f32,
    rg: f32,
) -> (Vec<(f32, f32)>, (f32, f32)) {
    if ty > fy + 1.5 * (sh + rg) {
        // Two or more rows down: leave through the gap under the sender, run
        // down a column gutter beside the target so no box in between is
        // crossed, and come in from the gap above it.
        let (x0, y0) = (fx + sw / 2., fy + sh);
        let (x1, y1) = (tx + sw / 2., ty);
        let (top, bottom) = (y0 + rg / 2., y1 - rg / 2.);
        // Prefer the gutter on the target's left; at the leftmost column that
        // gutter is off the canvas, so fall to the one on its right. Either
        // misses the same-column box the line is routing around.
        let left = tx - cg / 2.;
        let gx = if tx >= fx && left >= 0. {
            left
        } else {
            tx + sw + cg / 2.
        };
        (
            vec![
                (x0, y0),
                (x0, top),
                (gx, top),
                (gx, bottom),
                (x1, bottom),
                (x1, y1),
            ],
            // Labelled on its last stretch, by the seat it reaches, where it
            // cannot sit on a shorter line's label.
            ((gx + x1) / 2., bottom),
        )
    } else if ty > fy {
        // The next row: down from the sender, across, down into the seat. A
        // same-column pair collapses to a single vertical line, label centred.
        let (x0, y0) = (fx + sw / 2., fy + sh);
        let (x1, y1) = (tx + sw / 2., ty);
        let mid = y0 + (y1 - y0) / 2.;
        (
            vec![(x0, y0), (x0, mid), (x1, mid), (x1, y1)],
            ((x0 + x1) / 2., mid),
        )
    } else {
        // Same row or above: side to side, through the gap.
        let left_to_right = tx > fx;
        let x0 = if left_to_right { fx + sw } else { fx };
        let x1 = if left_to_right { tx } else { tx + sw };
        let (y0, y1) = (fy + sh / 2., ty + sh / 2.);
        (vec![(x0, y0), (x1, y1)], ((x0 + x1) / 2., (y0 + y1) / 2.))
    }
}

/// What the add-target button says, and at what size. A skin of words reads the
/// empty row as a sentence, *+ Actor → Choose verb → Choose target*; the button
/// that adds another stays a `+`, as *+ New org* does, because no word in nine
/// languages fits its 36 pixels. The glyph skins keep their large `+`.
fn add_target_face(words: bool, empty: bool, choose: &'static str) -> (&'static str, f32) {
    if words && empty {
        (choose, 10.)
    } else {
        ("+", 20.)
    }
}

/// One direction of a line, as the chart draws it.
struct LineRoute {
    points: Vec<(f32, f32)>,
    label_at: (f32, f32),
    beside: (f32, f32),
}

/// The route one direction of a line takes. Both directions of a two-way line
/// share one route, whichever way it was drawn first, and each strokes only
/// the half from the middle to the seat it reaches. Together they read as a
/// single line with an arrowhead at each end, and each half keeps its own ink,
/// so a bypass or a walled-off direction still shows as one. Parker,
/// 2026-11-04: *"a single line with two arrows"*. Routed separately, the line
/// back up left the lower card's side and crossed the line down.
fn line_route(
    from: (f32, f32),
    to: (f32, f32),
    two_way: bool,
    sw: f32,
    sh: f32,
    cg: f32,
    rg: f32,
) -> LineRoute {
    let forward = (from.1, from.0) < (to.1, to.0);
    let (a, b) = if forward { (from, to) } else { (to, from) };
    let (mut route, label_at) = wire_route(a, b, sw, sh, cg, rg);
    if !two_way {
        if !forward {
            route.reverse();
        }
        return LineRoute {
            points: route,
            label_at,
            beside: (0., 0.),
        };
    }
    let side = if forward { 1. } else { -1. };
    let vertical = route.iter().all(|p| (p.0 - route[0].0).abs() < 0.01);
    let (to_a, to_b) = halves(&route);
    LineRoute {
        points: if forward { to_b } else { to_a },
        label_at,
        // Beside a vertical line, or above and below any other.
        beside: if vertical { (side, 0.) } else { (0., side) },
    }
}

/// A route cut at half its length, as two polylines that both leave the middle:
/// one to the route's start, one to its end.
fn halves(route: &[(f32, f32)]) -> (Polyline, Polyline) {
    let length = |p: &[(f32, f32)]| ((p[1].0 - p[0].0).powi(2) + (p[1].1 - p[0].1).powi(2)).sqrt();
    let mut left = route.windows(2).map(length).sum::<f32>() / 2.;
    for (i, pair) in route.windows(2).enumerate() {
        let len = length(pair);
        if len >= left && len > 0. {
            let t = left / len;
            let middle = (
                pair[0].0 + (pair[1].0 - pair[0].0) * t,
                pair[0].1 + (pair[1].1 - pair[0].1) * t,
            );
            let mut to_start = vec![middle];
            to_start.extend(route[..=i].iter().rev());
            let mut to_end = vec![middle];
            to_end.extend(&route[i + 1..]);
            return (to_start, to_end);
        }
        left -= len;
    }
    (route.to_vec(), route.to_vec())
}

/// The arrow for the way a line arrives at its seat.
fn arrival_arrow(points: &[(f32, f32)]) -> &'static str {
    let Some(pair) = points.windows(2).rev().find(|p| p[0] != p[1]) else {
        return "\u{2192}";
    };
    let (dx, dy) = (pair[1].0 - pair[0].0, pair[1].1 - pair[0].1);
    match (dx.abs() >= dy.abs(), dx > 0., dy > 0.) {
        (true, true, _) => "\u{2192}",
        (true, false, _) => "\u{2190}",
        (false, _, true) => "\u{2193}",
        (false, _, false) => "\u{2191}",
    }
}

/// How far each row sits below where it would without two-way lines: `gap` for
/// every row boundary one crosses, added up as the rows go down.
fn two_way_row_room(rows: usize, two_way: &[(usize, usize)], gap: f32) -> Vec<f32> {
    let mut room = 0.;
    (0..rows.max(1))
        .map(|row| {
            let crossed = row > 0
                && two_way
                    .iter()
                    .any(|(a, b)| (*a).min(*b) < row && row <= (*a).max(*b));
            room += if crossed { gap } else { 0. };
            room
        })
        .collect()
}

/// An orthogonal route between two boxes `(x, y, w, h)` that may sit anywhere
/// relative to each other: out of the side of `a` that faces `b`, across the
/// gap between them, into the facing side of `b`. Side by side, it leaves and
/// enters horizontally; stacked, vertically. The arrow end is `b`.
fn elbow(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> Vec<(f32, f32)> {
    elbow_fanned(a, b, 0.)
}

fn elbow_fanned(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32), fan: f32) -> Vec<(f32, f32)> {
    let (ax, ay, aw, ah) = a;
    let (bx, by, bw, bh) = b;
    let x_gap = (bx - (ax + aw)).max(ax - (bx + bw)).max(0.);
    let y_gap = (by - (ay + ah)).max(ay - (by + bh)).max(0.);
    let mut points = if x_gap > 0. && x_gap >= y_gap {
        let right = bx >= ax + aw;
        let (sx, ex) = if right { (ax + aw, bx) } else { (ax, bx + bw) };
        let sy = ay + (ah / 2. + fan).clamp(1., ah - 1.);
        let ey = by + (bh / 2. + fan).clamp(1., bh - 1.);
        let mx = (sx + ex) / 2.;
        vec![(sx, sy), (mx, sy), (mx, ey), (ex, ey)]
    } else if y_gap > 0. {
        let below = by >= ay + ah;
        let (sy, ey) = if below { (ay + ah, by) } else { (ay, by + bh) };
        let sx = ax + (aw / 2. + fan).clamp(1., aw - 1.);
        let ex = bx + (bw / 2. + fan).clamp(1., bw - 1.);
        let my = (sy + ey) / 2.;
        vec![(sx, sy), (sx, my), (ex, my), (ex, ey)]
    } else {
        // Overlap or touching: leave each box on its exposed top/bottom and
        // take a U outside the union. For offset boxes the U turns round an
        // outer side so it cannot cut through the other box's interior.
        let sx = ax + (aw * 0.35 + fan).clamp(1., aw - 1.);
        let mut ex = bx + (bw * 0.65 + fan).clamp(1., bw - 1.);
        if (sx - ex).abs() < 1. {
            ex = bx + (bw * 0.25 + fan).clamp(1., bw - 1.);
        }
        let above = ay.min(by) - 24. - fan.abs();
        let below = (ay + ah).max(by + bh) + 24. + fan.abs();
        if (ay - by).abs() < 0.001 {
            vec![(sx, ay), (sx, above), (ex, above), (ex, by)]
        } else {
            let side = if bx + bw / 2. >= ax + aw / 2. {
                (ax + aw).max(bx + bw) + 24. + fan.abs()
            } else {
                ax.min(bx) - 24. - fan.abs()
            };
            if ay < by {
                vec![
                    (sx, ay),
                    (sx, above),
                    (side, above),
                    (side, below),
                    (ex, below),
                    (ex, by + bh),
                ]
            } else {
                vec![
                    (sx, ay + ah),
                    (sx, below),
                    (side, below),
                    (side, above),
                    (ex, above),
                    (ex, by),
                ]
            }
        }
    };
    points.dedup_by(|a, b| (a.0 - b.0).abs() < 0.001 && (a.1 - b.1).abs() < 0.001);
    points
}

fn wire_label_at(points: &[(f32, f32)]) -> (f32, f32) {
    let pair = points
        .windows(2)
        .max_by(|a, b| {
            let length = |p: &[(f32, f32)]| (p[1].0 - p[0].0).abs() + (p[1].1 - p[0].1).abs();
            length(a).total_cmp(&length(b))
        })
        .expect("elbow has a segment");
    ((pair[0].0 + pair[1].0) / 2., (pair[0].1 + pair[1].1) / 2.)
}

fn stroke_wire(
    bounds: Bounds<Pixels>,
    pts: &[(f32, f32)],
    ink: Hsla,
    dashed: bool,
    window: &mut Window,
) {
    let segment = |a: (f32, f32), b: (f32, f32), window: &mut Window| {
        let mut path = PathBuilder::stroke(px(1.6));
        path.move_to(bounds.origin + point(px(a.0), px(a.1)));
        path.line_to(bounds.origin + point(px(b.0), px(b.1)));
        if let Ok(path) = path.build() {
            window.paint_path(path, ink);
        }
    };
    for pair in pts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if !dashed {
            segment(a, b, window);
            continue;
        }
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        if len <= 0. {
            continue;
        }
        let (dash, gap) = (6., 4.);
        let mut t = 0.;
        while t < len {
            let e = (t + dash).min(len);
            segment(
                (a.0 + dx * t / len, a.1 + dy * t / len),
                (a.0 + dx * e / len, a.1 + dy * e / len),
                window,
            );
            t = e + gap;
        }
    }
    // A line is directed: the arrow reaches the target, including upward links.
    if let Some(pair) = pts.windows(2).rev().find(|p| p[0] != p[1]) {
        let (a, b) = (pair[0], pair[1]);
        let length = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        let (dx, dy) = ((b.0 - a.0) / length, (b.1 - a.1) / length);
        segment(
            (b.0 - dx * 8. - dy * 4., b.1 - dy * 8. + dx * 4.),
            b,
            window,
        );
        segment(
            (b.0 - dx * 8. + dy * 4., b.1 - dy * 8. - dx * 4.),
            b,
            window,
        );
    }
}

/// A refusal's wire name, for the record.
/// A worker as a prompt's rules see it. An asleep agent's pane runs a shell
/// until it is woken, and is still the agent a line was drawn to.
/// A pane as a prompt sees it: an asleep agent is still an agent, and so is
/// one the sleep has signalled and not yet recorded (`rest.stopping`), whose
/// pane reads as a plain shell for up to one rest sweep after it exits.
pub(super) fn prompt_party(v: &TerminalView) -> threshing_floor::Party {
    let mut party = v.party();
    party.is_agent |= v.rest.dormancy.asleep().is_some() || v.rest.stopping.is_some();
    party
}

fn refusal_code(r: &threshing_floor::Refusal) -> Option<String> {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
}

fn seat_title(t: &TerminalView) -> String {
    t.name
        .clone()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| t.shown_title())
}

/// The card's harness-and-model line, as Parker spelled it: `CLAUDE · OPUS 5.5
/// MAX`, `CODEX · SOL 6.1 XHIGH`. An unknown model says so rather than leaving
/// the line short, and an effort the transcript never named is left off.
fn model_line(program: &str, model: Option<&str>, effort: Option<&str>, unknown: &str) -> String {
    match (model, effort.map(str::trim).filter(|e| !e.is_empty())) {
        (Some(m), Some(e)) => format!("{program} · {m} {}", e.to_uppercase()),
        (Some(m), None) => format!("{program} · {m}"),
        (None, _) => format!("{program} · {unknown}"),
    }
}

/// The Floor's test window, for the team tests beside it (`team_view`). A
/// re-export rather than a public test module: source scanners elsewhere find
/// this file's tests by `#[cfg(test)]` and `mod tests`, and a `pub(crate)`
/// before `mod` hid the module from them.
#[cfg(test)]
pub(crate) use tests::{
    fixture as floor_test_fixture, prompt_scratch, prompt_ticks_until, prompt_worked_through,
    prompt_worker,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elbow_routes_every_relative_placement_outside_its_endpoints() {
        type Rect = (f32, f32, f32, f32);
        let a: Rect = (0., 0., 100., 80.);
        let cases: &[(&str, Rect)] = &[
            ("right", (200., 0., 100., 80.)),
            ("left", (-200., 0., 100., 80.)),
            ("above", (0., -160., 100., 80.)),
            ("below", (0., 160., 100., 80.)),
            ("diagonal lower right", (210., 140., 100., 80.)),
            ("diagonal lower left", (-210., 140., 100., 80.)),
            ("diagonal upper right", (210., -140., 100., 80.)),
            ("diagonal upper left", (-210., -140., 100., 80.)),
            ("x overlap, y separate", (30., 170., 100., 80.)),
            ("y overlap, x separate", (170., 20., 100., 80.)),
            ("overlap both", (50., 30., 100., 80.)),
            ("touch right", (100., 10., 100., 80.)),
            ("touch below", (20., 80., 100., 80.)),
            ("identical", a),
        ];
        let on_edge = |p: (f32, f32), r: Rect| {
            let (x, y, w, h) = r;
            ((p.0 - x).abs() < 0.001 || (p.0 - x - w).abs() < 0.001) && p.1 >= y && p.1 <= y + h
                || ((p.1 - y).abs() < 0.001 || (p.1 - y - h).abs() < 0.001)
                    && p.0 >= x
                    && p.0 <= x + w
        };
        let crosses_inside = |p: (f32, f32), q: (f32, f32), r: Rect| {
            let (x, y, w, h) = r;
            if (p.0 - q.0).abs() < 0.001 {
                p.0 > x && p.0 < x + w && p.1.min(q.1) < y + h && p.1.max(q.1) > y
            } else {
                p.1 > y && p.1 < y + h && p.0.min(q.0) < x + w && p.0.max(q.0) > x
            }
        };
        for &(name, b) in cases {
            let pts = elbow(a, b);
            assert!(on_edge(pts[0], a), "{name}: start {pts:?}");
            assert!(on_edge(*pts.last().unwrap(), b), "{name}: end {pts:?}");
            for pair in pts.windows(2) {
                let (p, q) = (pair[0], pair[1]);
                assert!(
                    ((p.0 - q.0).abs() < 0.001) ^ ((p.1 - q.1).abs() < 0.001),
                    "{name}: non-axis or zero segment {pts:?}"
                );
                assert!(!crosses_inside(p, q, a), "{name}: crosses source {pts:?}");
                assert!(!crosses_inside(p, q, b), "{name}: crosses target {pts:?}");
            }
            let p = pts[pts.len() - 2];
            let q = *pts.last().unwrap();
            let inward = ((q.0 - b.0).abs() < 0.001 && p.0 < q.0)
                || ((q.0 - b.0 - b.2).abs() < 0.001 && p.0 > q.0)
                || ((q.1 - b.1).abs() < 0.001 && p.1 < q.1)
                || ((q.1 - b.1 - b.3).abs() < 0.001 && p.1 > q.1);
            assert!(
                inward,
                "{name}: last segment does not point into target {pts:?}"
            );
            let x_gap = (b.0 - a.0 - a.2).max(a.0 - b.0 - b.2).max(0.);
            let y_gap = (b.1 - a.1 - a.3).max(a.1 - b.1 - b.3).max(0.);
            if x_gap > 0. && x_gap >= y_gap {
                assert_eq!(
                    pts[0].0,
                    if b.0 > a.0 { a.0 + a.2 } else { a.0 },
                    "{name}: source side"
                );
                assert_eq!(
                    q.0,
                    if b.0 > a.0 { b.0 } else { b.0 + b.2 },
                    "{name}: target side"
                );
            } else if y_gap > 0. {
                assert_eq!(
                    pts[0].1,
                    if b.1 > a.1 { a.1 + a.3 } else { a.1 },
                    "{name}: source side"
                );
                assert_eq!(
                    q.1,
                    if b.1 > a.1 { b.1 } else { b.1 + b.3 },
                    "{name}: target side"
                );
            }
            let label = wire_label_at(&pts);
            assert_ne!(label, q, "{name}: chip on arrowhead");
            let longest = pts
                .windows(2)
                .map(|p| (p[1].0 - p[0].0).abs() + (p[1].1 - p[0].1).abs())
                .fold(0., f32::max);
            assert!(
                pts.windows(2).any(|p| {
                    let len = (p[1].0 - p[0].0).abs() + (p[1].1 - p[0].1).abs();
                    (len - longest).abs() < 0.001
                        && label == ((p[0].0 + p[1].0) / 2., (p[0].1 + p[1].1) / 2.)
                }),
                "{name}: chip not on longest segment"
            );
        }
        assert_ne!(
            elbow_fanned(a, cases[0].1, 0.),
            elbow_fanned(a, cases[0].1, 8.)
        );
    }

    #[test]
    fn dropping_on_an_org_snaps_and_pushes_out_with_a_margin() {
        let a = threshing_floor::OrgId(1);
        let b = threshing_floor::OrgId(2);
        let rects = [(a, 0., 0., 100., 80.), (b, 140., 0., 100., 80.)];
        let at = map_drop_position([140, 0], a, &rects);
        assert_eq!(at[0] % 20, 0);
        assert_eq!(at[1] % 20, 0);
        assert!(at[0] as f32 >= 264. || at[1] as f32 >= 104.);
    }

    #[test]
    fn cross_org_lines_bundle_by_direction_and_keep_the_strongest_rung() {
        use threshing_floor::{End, OrgId, Rung, SeatId};
        let (a, b) = (OrgId(1), OrgId(2));
        let mut chart = threshing_floor::Chart::default();
        chart.draw(SeatId(1), SeatId(4), Rung::See);
        chart.draw(SeatId(2), SeatId(5), Rung::Read);
        chart.draw(SeatId(3), SeatId(6), Rung::Ask);
        let owner = |seat: SeatId| match seat.0 {
            1..=3 => Some(a),
            4..=6 => Some(b),
            _ => None,
        };
        assert_eq!(
            map_wire_bundles(&chart, owner),
            vec![MapWireBundle {
                from: a,
                to: b,
                count: 3,
                strongest: Some(Rung::Ask),
            }]
        );
        assert_eq!(map_wire_chip("ASK".into(), 3), "ASK ×3");
        assert_eq!(map_wire_chip("PROMPT".into(), 1), "PROMPT");
        chart.draw_org(End::Org { org: a }, End::Seat(SeatId(6)), Rung::Prompt);
        chart.draw(SeatId(4), SeatId(1), Rung::See);
        assert_eq!(
            map_wire_bundles(&chart, owner),
            vec![
                MapWireBundle {
                    from: a,
                    to: b,
                    count: 4,
                    strongest: Some(Rung::Prompt),
                },
                MapWireBundle {
                    from: b,
                    to: a,
                    count: 1,
                    strongest: Some(Rung::See),
                },
            ]
        );
    }

    pub(crate) fn fixture(
        cx: &mut gpui::TestAppContext,
    ) -> (
        Entity<Workspace>,
        &'static mut gpui::VisualTestContext,
        threshing_floor::OrgId,
    ) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            theme::init_embedded(cx, theme::house_outer());
            skin::init_embedded(cx);
        });
        let seed = || session::PaneRestore {
            program: Some((
                "/bin/sh".into(),
                vec![
                    "-c".into(),
                    "printf 'QA_GRID_CANARY\\n'; exec /bin/cat".into(),
                ],
            )),
            ..Default::default()
        };
        let window = {
            let _fork = crate::testsync::forks_and_locks();
            cx.open_window(size(px(1200.), px(1000.)), |w, cx| {
                Workspace::build(true, true, Some(seed()), None, w, cx)
            })
        };
        let ws = window.root(cx).unwrap();
        let vcx = gpui::VisualTestContext::from_window(window.into(), cx).into_mut();
        let other = vcx.update(|w, cx| {
            ws.update(cx, |ws, cx| {
                let second = {
                    let _fork = crate::testsync::forks_and_locks();
                    make_pane_window_owned(seed(), w, cx)
                };
                ws.tabs
                    .push(Tab::new(Node::Leaf(second), Some("Worker".into())));
                let org = ws.floor_orgs.create("Cinema crew").unwrap();
                let other = ws.floor_orgs.create("Launch crew").unwrap();
                for (i, tab) in ws.tabs.iter_mut().enumerate() {
                    tab.name = Some(if i == 0 { "Lead" } else { "Worker" }.into());
                    let mut leaves = Vec::new();
                    tab.root.leaves(&mut leaves);
                    let pane = leaves[0].clone();
                    let seat = threshing_floor::SeatId(100 + i as u64);
                    pane.update(cx, |v, cx| {
                        v.mode = pane::PaneMode::Codex;
                        v.seat = Some(seat);
                        v.fixture_set_pane_id(10 + i as u64);
                        cx.notify();
                    });
                    ws.floor_orgs.assign(seat, org);
                }
                ws.floor_org = Some(org);
                ws.threshing_floor = true;
                ws.left_bar = false;
                w.focus(&ws.focus_handle, cx);
                cx.notify();
                other
            })
        });
        let cleanup = ws.read_with(vcx, |ws, cx| {
            let mut leaves = Vec::new();
            for tab in &ws.tabs {
                tab.root.leaves(&mut leaves);
            }
            leaves
                .iter()
                .map(|p| p.read(cx).fixture_shutdown())
                .collect::<Vec<_>>()
        });
        for stop in cleanup {
            vcx.on_quit(stop);
        }
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        (ws, vcx, other)
    }

    fn bounds(cx: &mut gpui::VisualTestContext, id: &str) -> Bounds<Pixels> {
        cx.debug_bounds(Box::leak(id.to_string().into_boxed_str()))
            .unwrap_or_else(|| panic!("{id} not drawn"))
    }

    fn propose_open(
        ws: &mut Workspace,
        cx: &mut Context<Workspace>,
        pid: u32,
    ) -> serde_json::Value {
        let mut snapshot = mcp::Snapshot::empty();
        snapshot.panes = ws.mcp_snapshot(cx);
        snapshot.config = ws.mcp.clone();
        snapshot.chart = ws.chart.clone();
        snapshot.orgs = ws.floor_orgs.clone();
        snapshot.caller = Some(mcp::Caller {
            session: "fixture".into(),
            pane: Some(10),
        });
        let request = serde_json::json!({"id":1,"method":"tools/call",
            "params":{"name":"request_access","arguments":{
                "change":"open_pane","pid":pid,"why":"review the build"}}});
        let ui = std::cell::RefCell::new((ws, cx));
        let reply = mcp::handle_line_with(
            &request.to_string(),
            &snapshot,
            |_, _| vec![],
            |updates| {
                let mut ui = ui.borrow_mut();
                let (ws, cx) = &mut *ui;
                ws.apply_mcp_config(updates, cx)
            },
            |_, _| vec![],
        )
        .unwrap();
        serde_json::from_str::<serde_json::Value>(&reply).unwrap()["result"].clone()
    }

    #[gpui::test]
    fn opening_proposals_hide_existence_until_the_person_answers(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.mcp.enabled = true;
            ws.mcp.writable = false;
            let asker = ws.leaf_by_pane_id(10, cx).unwrap();
            let target = ws.leaf_by_pane_id(11, cx).unwrap();
            let pid = target.read(cx).shell_pid().unwrap();
            let key = asker.entity_id().as_u64();
            target.update(cx, |v, _| {
                v.agent_access = threshing_floor::AgentAccess::OffLimits
            });
            let hidden = propose_open(ws, cx, pid);
            assert_ne!(hidden["isError"], true, "{hidden}");
            let pending_hidden = propose_open(ws, cx, pid);
            assert_eq!(pending_hidden["isError"], true);
            assert_eq!(
                target.read(cx).agent_access,
                threshing_floor::AgentAccess::OffLimits
            );
            let proposal = asker.read(cx).access_ask.as_ref().unwrap();
            assert_eq!(proposal.target_key, Some(target.entity_id().as_u64()));
            assert!(proposal.title.as_ref().unwrap().contains("Worker"));
            assert!(ws.rail_answer(key, access::Answer::No, cx));
            assert_eq!(
                target.read(cx).agent_access,
                threshing_floor::AgentAccess::OffLimits
            );

            // Same claimed PID, same caller/chart, but no target in the window.
            let tab = ws.tabs.pop().unwrap();
            let missing = propose_open(ws, cx, pid);
            assert_eq!(missing, hidden, "the protocol must not disclose existence");
            assert_eq!(
                propose_open(ws, cx, pid),
                pending_hidden,
                "a second request must not disclose existence either"
            );
            let proposal = asker.read(cx).access_ask.as_ref().unwrap();
            assert!(proposal.target_key.is_none());
            assert!(proposal.title.as_ref().unwrap().contains("unavailable"));
            // Even the original PID appearing afterward cannot inherit a Yes.
            ws.tabs.push(tab);
            assert!(ws.rail_answer(key, access::Answer::Yes, cx));
            assert_eq!(
                target.read(cx).agent_access,
                threshing_floor::AgentAccess::OffLimits
            );

            assert_eq!(propose_open(ws, cx, pid), hidden);
            // Model a stale/replaced entity while retaining its claimed PID.
            asker.update(cx, |v, _| {
                v.access_ask.as_mut().unwrap().target_key = Some(key)
            });
            assert!(ws.rail_answer(key, access::Answer::Yes, cx));
            assert_eq!(
                target.read(cx).agent_access,
                threshing_floor::AgentAccess::OffLimits
            );

            assert_eq!(propose_open(ws, cx, pid), hidden);
            assert!(ws.rail_answer(key, access::Answer::Yes, cx));
            assert_eq!(
                target.read(cx).agent_access,
                threshing_floor::AgentAccess::Open
            );
            assert_eq!(
                propose_open(ws, cx, pid),
                hidden,
                "already-open is also indistinguishable"
            );
            assert!(ws.rail_answer(key, access::Answer::No, cx));
        });
    }

    fn click(cx: &mut gpui::VisualTestContext, id: &str) {
        let at = bounds(cx, id).center();
        cx.simulate_mouse_down(at, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Left, gpui::Modifiers::default());
        cx.run_until_parked();
    }

    fn drag(cx: &mut gpui::VisualTestContext, from: &str, to: &str) {
        let start = bounds(cx, from).center();
        drag_from(cx, start, to);
    }

    fn drag_from(cx: &mut gpui::VisualTestContext, start: Point<Pixels>, to: &str) {
        cx.simulate_mouse_down(start, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_move(
            start + point(px(9.), px(9.)),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        let end = bounds(cx, to).center();
        cx.simulate_mouse_move(end, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, gpui::Modifiers::default());
        cx.run_until_parked();
    }

    fn removal_check(cx: &mut gpui::TestAppContext, target: &str) {
        let (ws, cx, _) = fixture(cx);
        let leaf = ws.read_with(cx, |ws, cx| {
            ws.threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .unwrap()
        });
        ws.update(cx, |ws, cx| {
            ws.mcp.enabled = true;
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::Read,
            );
            ws.chart.grant_bypass(
                threshing_floor::SeatId(101),
                threshing_floor::SeatId(100),
                3,
            );
            ws.chart.draw(
                threshing_floor::SeatId(300),
                threshing_floor::SeatId(301),
                threshing_floor::Rung::See,
            );
            let other = ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(101), cx)
                .unwrap();
            other.update(cx, |v, cx| {
                v.access_ask = Some(access::Ask {
                    change: access::Change::OpenPane,
                    pid: leaf.read(cx).shell_pid(),
                    target_key: Some(leaf.entity_id().as_u64()),
                    title: None,
                    why: "fixture".into(),
                    at: std::time::Instant::now(),
                    risk: None,
                    prompts: 3,
                    reads: None,
                    ask_id: None,
                });
                cx.notify();
            });
            cx.notify();
        });
        cx.run_until_parked();
        drag(cx, "floor-seat-100", target);
        ws.read_with(cx, |ws, cx| {
            assert_eq!(ws.floor_orgs.owner(threshing_floor::SeatId(100)), None);
            let v = leaf.read(cx);
            assert_eq!(v.seat, None);
            assert_eq!(v.agent_access, threshing_floor::AgentAccess::OffLimits);
            assert_eq!(ws.chart.saved().len(), 1, "unrelated relationships survive");
            let party = threshing_floor::Party {
                seat: v.seat,
                access: v.agent_access,
                is_agent: true,
            };
            assert_eq!(
                threshing_floor::reach(&ws.mcp, &ws.chart, &ws.floor_orgs, None, &party, false),
                threshing_floor::Reach::Hidden
            );
            assert!(!threshing_floor::may_write_live(
                &ws.mcp,
                &ws.chart,
                &ws.floor_orgs,
                Some(threshing_floor::SeatId(101)),
                &party,
                false
            ));
            assert!(ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(101), cx)
                .unwrap()
                .read(cx)
                .access_ask
                .is_none());
            assert!(ws.floor_feedback.as_ref().unwrap().contains("Lead"));
            assert!(ws.floor_drag().is_none());
            let saved: StateFile =
                toml::from_str(&toml::to_string(&ws.build_state(cx)).unwrap()).unwrap();
            match &saved.tabs[0].node {
                SavedNode::Leaf {
                    seat,
                    off_limits,
                    agents,
                    ..
                } => {
                    assert_eq!(*seat, None);
                    assert_eq!(
                        threshing_floor::AgentAccess::from_saved(*off_limits, agents.as_deref()),
                        threshing_floor::AgentAccess::OffLimits
                    );
                }
                _ => panic!("fixture is one leaf"),
            }
            assert_eq!(
                threshing_floor::Orgs::restore(saved.floor_orgs, &[])
                    .owner(threshing_floor::SeatId(100)),
                None
            );
        });
        assert!(
            cx.debug_bounds("floor-remove-drop").is_none(),
            "bin stayed after release"
        );
        let pool_id = format!("floor-pane-{}", leaf.entity_id().as_u64());
        drag(cx, &pool_id, "threshing-floor-chart");
        ws.read_with(cx, |ws, cx| {
            let v = leaf.read(cx);
            assert!(
                v.seat.is_some() && v.seat != Some(threshing_floor::SeatId(100)),
                "reseating gets a fresh identity"
            );
            assert_eq!(
                v.agent_access,
                threshing_floor::AgentAccess::OffLimits,
                "reseating must not reopen access"
            );
            assert_eq!(ws.chart.saved().len(), 1);
        });
    }

    fn pending_copy(
        ws: &Workspace,
        cx: &App,
        stage: threshing_floor::CopyStage,
    ) -> threshing_floor::CopyAsk {
        let target = ws
            .threshing_floor_seat_leaf(threshing_floor::SeatId(101), cx)
            .unwrap();
        threshing_floor::CopyAsk {
            asker_pane: 10,
            from: Some(threshing_floor::SeatId(100)),
            to: Some(threshing_floor::SeatId(101)),
            target_pid: target.read(cx).shell_pid().unwrap(),
            via: "line",
            reads: Some(1),
            model: None,
            question: "synthetic question".into(),
            question_len: 18,
            question_sha256: "fixture".into(),
            program: askcopy::Program::Codex,
            conversation: "synthetic-conversation".into(),
            stage,
        }
    }

    #[gpui::test]
    fn queued_grep_cannot_read_fresh_content_after_relationship_revocation(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let target = ws.read_with(cx, |ws, cx| ws.leaf_by_pane_id(11, cx).unwrap());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while target.read_with(cx, |v, _| v.grep_grid("QA_GRID_CANARY", 2000).is_empty()) {
            assert!(
                std::time::Instant::now() < deadline,
                "fixture never printed its positive-control canary"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
            cx.run_until_parked();
        }
        ws.update(cx, |ws, cx| {
            ws.mcp.enabled = true;
            ws.chart.draw(threshing_floor::SeatId(100), threshing_floor::SeatId(101), threshing_floor::Rung::Read);
            let pid = target.read(cx).shell_pid().unwrap();
            let mut snap = mcp::Snapshot::empty();
            snap.panes = ws.mcp_snapshot(cx);
            snap.config = ws.mcp.clone();
            snap.chart = ws.chart.clone();
            snap.caller = Some(mcp::Caller { session: "fixture".into(), pane: Some(10) });
            let request = serde_json::json!({"id":1,"method":"tools/call","params":{"name":"grep","arguments":{"query":"QA_GRID_CANARY"}}}).to_string();
            let contains_target = |ws: &Workspace| {
                let search = |q: &str, cap: usize| ws.mcp_search(q, cap, Some(10), cx);
                let reply = mcp::handle_line_with(&request, &snap, |_: &mcp::PaneInfo, _: usize| vec![], mcp::no_apply, search).unwrap();
                let value: serde_json::Value = serde_json::from_str(&reply).unwrap();
                value["result"]["structuredContent"]["panes"].as_array().unwrap().iter().any(|p| p["pid"] == pid)
            };
            assert!(contains_target(ws), "unchanged grant failed its positive control");
            ws.chart.erase(threshing_floor::SeatId(100), threshing_floor::SeatId(101));
            assert!(!contains_target(ws), "queued grep used a revoked snapshot grant to read the live grid");
            ws.chart.draw(threshing_floor::SeatId(100), threshing_floor::SeatId(101), threshing_floor::Rung::See);
            assert!(!contains_target(ws), "a census-only line disclosed scrollback");
            ws.chart.draw(threshing_floor::SeatId(100), threshing_floor::SeatId(101), threshing_floor::Rung::Read);
            assert!(contains_target(ws), "restoring read must restore the positive control");
            ws.mcp.enabled = false;
            assert!(!contains_target(ws), "disabling MCP did not revoke the queued read");
            ws.mcp.enabled = true;
            assert!(!ws.mcp_search("QA_GRID_CANARY", 2000, None, cx).iter().any(|p| p.pid == pid));
            assert!(!ws.mcp_search("QA_GRID_CANARY", 2000, Some(999), cx).iter().any(|p| p.pid == pid));
        });
    }

    #[gpui::test]
    fn deleting_an_org_erases_its_members_relationships_and_the_org(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            let org = ws.floor_orgs.owner(threshing_floor::SeatId(100)).unwrap();
            // a relationship inside the org, which the confirm must count
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::Ask,
            );
            assert_eq!(ws.threshing_floor_org_relationship_count(org), 1);
            ws.floor_delete_org = Some(org);
            ws.threshing_floor_delete_org(org, cx);
            // the org is gone, its line is gone, the confirm is cleared
            assert!(ws.floor_orgs.get(org).is_none());
            assert!(ws
                .chart
                .line(threshing_floor::SeatId(100), threshing_floor::SeatId(101))
                .is_none());
            assert_eq!(ws.floor_delete_org, None);
            // members are loose: no owner, but still seated and available
            assert_eq!(ws.floor_orgs.owner(threshing_floor::SeatId(100)), None);
            assert!(ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .is_some());
        });
    }

    /// The delete door is in the header without opening anything: a press
    /// takes the open org, and a drag brings any other org to it. The confirm
    /// always names the org the door was given, and nothing goes before it.
    #[gpui::test]
    fn the_delete_door_is_in_plain_sight_and_takes_a_dropped_org(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let (open, other) = ws.read_with(cx, |ws, _| {
            let open = ws.floor_org.unwrap();
            let other = ws.floor_orgs.saved().iter().find(|o| o.id != open);
            (open, other.unwrap().id)
        });
        // A press takes the org whose chart is open.
        click(cx, "floor-org-delete");
        assert_eq!(ws.read_with(cx, |ws, _| ws.floor_delete_org), Some(open));
        click(cx, "floor-org-delete-cancel");
        assert_eq!(ws.read_with(cx, |ws, _| ws.floor_delete_org), None);
        // A tab dragged onto it takes that org, not the open one.
        drag(cx, &format!("floor-org-{}", other.0), "floor-org-delete");
        assert_eq!(ws.read_with(cx, |ws, _| ws.floor_delete_org), Some(other));
        assert!(
            ws.read_with(cx, |ws, _| ws.floor_orgs.get(other).is_some()),
            "the drop only asks: the org stands until the confirm"
        );
        click(cx, "floor-org-delete-cancel");
        // On the map a press has no org to aim at.
        click(cx, "floor-system-map-toggle");
        click(cx, "floor-org-delete");
        assert_eq!(ws.read_with(cx, |ws, _| ws.floor_delete_org), None);
        // An org's region dragged off the map onto it takes that org, leaves
        // no move in flight, and stays where it stood.
        let at = ws.read_with(cx, |ws, _| ws.floor_orgs.get(open).unwrap().map_at);
        drag(cx, &format!("floor-map-org-{}", open.0), "floor-org-delete");
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.floor_delete_org, Some(open));
            assert!(ws.floor_map.as_ref().unwrap().drag.is_none());
            assert_eq!(ws.floor_orgs.get(open).unwrap().map_at, at);
        });
        click(cx, "floor-org-delete-go");
        ws.read_with(cx, |ws, _| {
            assert!(ws.floor_orgs.get(open).is_none());
            assert!(ws.floor_map.is_some(), "the map stays open");
        });
        // With no org left, there is nothing to delete and no door.
        ws.update(cx, |ws, cx| ws.threshing_floor_delete_org(other, cx));
        cx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        assert!(cx.debug_bounds("floor-org-delete").is_none());
    }

    #[gpui::test]
    fn the_system_map_draws_a_whole_org_line_that_reaches_every_member(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            // put a member in the other org so the whole-org line has someone to reach
            ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
            ws.floor_map = Some(SystemMap::default());
            ws.floor_relation = Some(RelationEditor {
                actor: Some(RelationMember::Seat(threshing_floor::SeatId(100))),
                targets: vec![Some(RelationMember::Org(other))],
                rung: Some(threshing_floor::Rung::Ask),
                ..Default::default()
            });
            ws.floor_map_save_relation(cx);
            assert_eq!(ws.chart.org_lines().len(), 1, "the whole-org line is drawn");
            // the draft cleared for the next one
            assert!(ws.floor_relation.is_none());
            // and seat 100 now reaches the other org's member at ask
            ws.mcp.enabled = true;
            let caller = threshing_floor::Party {
                seat: Some(threshing_floor::SeatId(100)),
                is_agent: true,
                access: threshing_floor::AgentAccess::Open,
            };
            let member = threshing_floor::Party {
                seat: Some(threshing_floor::SeatId(101)),
                is_agent: true,
                access: threshing_floor::AgentAccess::Open,
            };
            assert_eq!(
                threshing_floor::reach(
                    &ws.mcp,
                    &ws.chart,
                    &ws.floor_orgs,
                    Some(&caller),
                    &member,
                    false
                ),
                threshing_floor::Reach::Ask
            );
        });
    }

    #[gpui::test]
    fn map_uses_the_shared_builder_and_drags_an_org_and_agent_into_it(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        let home = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        ws.update(cx, |ws, cx| {
            ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        bounds(cx, "floor-relationship-composer");
        bounds(cx, "floor-rel-from");
        bounds(cx, "floor-rel-verb");
        bounds(cx, "floor-rel-to");
        bounds(cx, "floor-rel-save");
        bounds(cx, "floor-rel-cancel");
        assert!(cx.debug_bounds("floor-map-from").is_none());
        assert!(cx.debug_bounds("floor-map-endpoints").is_none());

        let region = bounds(cx, &format!("floor-map-org-{}", home.0));
        drag_from(
            cx,
            region.bottom_right() - point(px(4.), px(4.)),
            "floor-rel-from",
        );
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_relation
            .as_ref()
            .is_some_and(|e| e.actor == Some(RelationMember::Org(home)))));
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_orgs
            .get(home)
            .unwrap()
            .map_at
            .is_none()));
        click(cx, "floor-rel-to");
        drag(cx, "floor-map-seat-101", "floor-target-slot-0");
        assert!(
            ws.read_with(cx, |ws, _| ws.floor_relation.as_ref().is_some_and(|e| e
                .targets
                == vec![Some(RelationMember::Seat(threshing_floor::SeatId(101)))]))
        );
        click(cx, "floor-rel-verb");
        click(cx, "floor-rung-Ask");
        click(cx, "floor-rel-save");
        ws.read_with(cx, |ws, _| {
            assert!(ws.floor_relation.is_none());
            assert!(ws.chart.org_lines().iter().any(|line| {
                line.from == threshing_floor::End::Org { org: home }
                    && line.to == threshing_floor::End::Seat(threshing_floor::SeatId(101))
                    && line.rung.known() == Some(threshing_floor::Rung::Ask)
            }));
            assert!(ws.floor_orgs.get(home).unwrap().map_at.is_none());
        });
    }

    #[gpui::test]
    fn map_header_tab_and_map_clicks_fill_the_shared_builder(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "floor-rel-from");
        click(cx, "floor-map-seat-100");
        click(cx, "floor-rel-to");
        click(cx, "floor-map-seat-101");
        click(cx, "floor-rel-verb");
        click(cx, "floor-rung-See");
        click(cx, "floor-rel-save");
        assert!(ws.read_with(cx, |ws, _| {
            ws.chart
                .line(threshing_floor::SeatId(100), threshing_floor::SeatId(101))
                .is_some()
                && ws.chart.org_lines().is_empty()
        }));

        click(cx, "floor-rel-from");
        click(cx, "floor-map-seat-100");
        click(cx, "floor-rel-to");
        drag(cx, &format!("floor-org-{}", other.0), "floor-target-slot-0");
        assert!(ws
            .read_with(cx, |ws, _| ws.floor_relation.as_ref().is_some_and(|e| e
                .targets
                == vec![Some(RelationMember::Org(other))])));
        click(cx, "floor-rel-verb");
        click(cx, "floor-rung-Read");
        click(cx, "floor-rel-save");
        assert!(
            ws.read_with(cx, |ws, _| ws.chart.org_lines().iter().any(|line| {
                line.from == threshing_floor::End::Seat(threshing_floor::SeatId(100))
                    && line.to == threshing_floor::End::Org { org: other }
            }))
        );
    }

    #[gpui::test]
    fn map_cross_org_seats_submit_through_org_lines(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
            ws.floor_map = Some(SystemMap::default());
            ws.floor_relation = Some(RelationEditor {
                actor: Some(RelationMember::Seat(threshing_floor::SeatId(100))),
                targets: vec![Some(RelationMember::Seat(threshing_floor::SeatId(101)))],
                rung: Some(threshing_floor::Rung::Ask),
                ..Default::default()
            });
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "floor-rel-save");
        assert!(ws.read_with(cx, |ws, _| {
            ws.chart
                .line(threshing_floor::SeatId(100), threshing_floor::SeatId(101))
                .is_none()
                && ws.chart.org_lines().iter().any(|line| {
                    line.from == threshing_floor::End::Seat(threshing_floor::SeatId(100))
                        && line.to == threshing_floor::End::Seat(threshing_floor::SeatId(101))
                })
        }));
    }

    #[gpui::test]
    fn map_self_and_duplicate_targets_report_builder_errors(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let home = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            ws.floor_relation = Some(RelationEditor {
                actor: Some(RelationMember::Org(home)),
                targets: vec![Some(RelationMember::Org(home))],
                rung: Some(threshing_floor::Rung::Ask),
                ..Default::default()
            });
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "floor-rel-save");
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_relation
            .as_ref()
            .is_some_and(|e| e.error.is_some() && ws.chart.org_lines().is_empty())));

        ws.update(cx, |ws, cx| {
            ws.floor_relation = Some(RelationEditor {
                actor: Some(RelationMember::Org(home)),
                targets: vec![
                    Some(RelationMember::Seat(threshing_floor::SeatId(100))),
                    Some(RelationMember::Seat(threshing_floor::SeatId(100))),
                ],
                rung: Some(threshing_floor::Rung::Read),
                ..Default::default()
            });
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "floor-rel-save");
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_relation
            .as_ref()
            .is_some_and(|e| e.error.is_some() && ws.chart.org_lines().is_empty())));
    }

    #[gpui::test]
    fn map_cards_show_vitals_and_cross_org_lines_have_one_overview_chip(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        let home = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        ws.update(cx, |ws, cx| {
            ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
            for seat in [102, 103] {
                ws.floor_orgs.assign(threshing_floor::SeatId(seat), home);
            }
            for seat in [104, 105] {
                ws.floor_orgs.assign(threshing_floor::SeatId(seat), other);
            }
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::See,
            );
            ws.chart.draw(
                threshing_floor::SeatId(102),
                threshing_floor::SeatId(104),
                threshing_floor::Rung::Read,
            );
            ws.chart.draw(
                threshing_floor::SeatId(103),
                threshing_floor::SeatId(105),
                threshing_floor::Rung::Ask,
            );
            ws.chart.draw_org(
                threshing_floor::End::Org { org: home },
                threshing_floor::End::Seat(threshing_floor::SeatId(100)),
                threshing_floor::Rung::Read,
            );
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        bounds(cx, "floor-vitals-100");
        assert!(cx.debug_bounds("floor-message-100").is_none());
        assert!(cx.debug_bounds("floor-artifact-100").is_none());
        bounds(cx, &format!("floor-map-wire-{}-{}", home.0, other.0));
        bounds(cx, "floor-map-internal-orgline-0");
        assert!(cx.debug_bounds("floor-map-wire-999-999").is_none());
        assert_eq!(
            ws.read_with(cx, |ws, _| {
                map_wire_bundles(&ws.chart, |seat| ws.floor_orgs.owner(seat))
            }),
            vec![MapWireBundle {
                from: home,
                to: other,
                count: 3,
                strongest: Some(threshing_floor::Rung::Ask),
            }]
        );
    }

    #[gpui::test]
    fn the_system_map_and_delete_confirm_paint(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _other) = fixture(cx);
        // open the System Map with the Actor chooser active
        ws.update(cx, |ws, _| {
            ws.floor_map = Some(SystemMap::default());
            ws.floor_relation = Some(RelationEditor {
                choosing: Some(RelationEnd::From),
                ..Default::default()
            });
        });
        cx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        // the map, its builder and its rung picker all drew
        bounds(cx, "floor-system-map");
        bounds(cx, "floor-rel-save");
        bounds(cx, "floor-rel-verb");
        bounds(cx, "floor-rel-from");
        // arm the destructive org delete: its confirm button draws
        let org = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        ws.update(cx, |ws, _| {
            ws.floor_map = None;
            ws.floor_delete_org = Some(org);
        });
        cx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        bounds(cx, "floor-org-delete-go");
    }

    /// An agent whose only line runs to a whole org of others: moving it erases
    /// that line, so the move asks first and says how many go. Deleting its org
    /// counts the same line, and Escape puts that question away alone.
    #[gpui::test]
    fn a_line_to_another_org_is_counted_before_it_is_erased(cx: &mut gpui::TestAppContext) {
        use threshing_floor::{End, Rung, SeatId};
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        let home = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        let third = ws.update(cx, |ws, _| ws.floor_orgs.create("Third crew").unwrap());
        ws.update(cx, |ws, cx| {
            ws.chart
                .draw_org(End::Seat(SeatId(100)), End::Org { org: other }, Rung::Read);
            assert_eq!(ws.threshing_floor_org_relationship_count(home), 1);
            assert_eq!(ws.threshing_floor_org_relationship_count(other), 1);
            assert_eq!(ws.threshing_floor_org_relationship_count(third), 0);
            let leaf = ws.threshing_floor_seat_leaf(SeatId(100), cx).unwrap();
            ws.threshing_floor_assign(&leaf, third, false, cx);
            assert_eq!(ws.floor_orgs.owner(SeatId(100)), Some(home), "it asks");
            assert!(ws.floor_move.is_some());
            assert_eq!(ws.floor_move_loses(&leaf, cx), 1);
            assert_eq!(ws.chart.org_lines().len(), 1, "and nothing went before");
            ws.threshing_floor_assign(&leaf, third, true, cx);
            assert_eq!(ws.floor_orgs.owner(SeatId(100)), Some(third));
            assert!(ws.chart.org_lines().is_empty());
            assert!(ws.floor_move.is_none());
            ws.threshing_floor_ask_delete_org(third, cx);
        });
        cx.update(|w, cx| ws.update(cx, |ws, cx| w.focus(&ws.focus_handle, cx)));
        cx.simulate_keystrokes("escape");
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.floor_delete_org, None);
            assert!(ws.threshing_floor, "the question went, the Floor did not");
        });
    }

    /// A person lowers what one agent may do to an agent in another org, from
    /// the popup a drop opens and from the System Map. It is lowered: no older
    /// line outlasts it and no question asked under the old one is answered.
    /// A popup left open over something that has gone draws nothing.
    #[gpui::test]
    fn a_weaker_line_drawn_from_either_screen_is_the_one_that_counts(
        cx: &mut gpui::TestAppContext,
    ) {
        use threshing_floor::{CopyStage, Rung, SeatId};
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        let (a, b) = (SeatId(100), SeatId(101));
        ws.update(cx, |ws, cx| {
            ws.mcp.enabled = true;
            ws.floor_orgs.assign(b, other);
            let party = |ws: &Workspace, seat, cx: &App| {
                ws.threshing_floor_seat_leaf(seat, cx)
                    .unwrap()
                    .read(cx)
                    .party()
            };
            let reach = |ws: &Workspace, cx: &App| {
                threshing_floor::reach(
                    &ws.mcp,
                    &ws.chart,
                    &ws.floor_orgs,
                    Some(&party(ws, a, cx)),
                    &party(ws, b, cx),
                    false,
                )
            };
            let by_drop = |ws: &mut Workspace, rung, cx: &mut Context<Workspace>| {
                ws.floor_drop = Some(DropChoice {
                    leaf: ws.threshing_floor_seat_leaf(a, cx).unwrap(),
                    seat: a,
                    org: other,
                    stage: DropStage::RelateMember {
                        member: Some(b),
                        rung: Some(rung),
                    },
                });
                ws.floor_drop_draw(cx);
            };
            let by_map = |ws: &mut Workspace, rung, cx: &mut Context<Workspace>| {
                ws.floor_map = Some(SystemMap::default());
                ws.floor_relation = Some(RelationEditor {
                    actor: Some(RelationMember::Seat(a)),
                    targets: vec![Some(RelationMember::Seat(b))],
                    rung: Some(rung),
                    ..Default::default()
                });
                ws.floor_map_save_relation(cx);
                assert!(ws.floor_relation.is_none(), "it was drawn");
                ws.floor_map = None;
            };
            let id = threshing_floor::AskId(7);
            by_drop(ws, Rung::Prompt, cx);
            let strong = reach(ws, cx);
            let ask = pending_copy(ws, cx, CopyStage::Running);
            ws.asks.open(id, ask.clone());
            by_map(ws, Rung::See, cx);
            let weak = reach(ws, cx);
            assert!(weak < strong, "lowered from the map: {weak:?} {strong:?}");
            assert!(ws.asks.get(id).is_none(), "asked under the old line");
            by_map(ws, Rung::Prompt, cx);
            assert_eq!(reach(ws, cx), strong);
            ws.asks.open(id, ask);
            by_drop(ws, Rung::See, cx);
            assert_eq!(reach(ws, cx), weak, "lowered from the drop");
            assert!(ws.asks.get(id).is_none(), "asked under the old line");

            // The other agent leaves that org while the popup is open.
            ws.chart.erase(a, b);
            ws.floor_orgs.assign(b, ws.floor_orgs.owner(a).unwrap());
            by_drop(ws, Rung::Prompt, cx);
            assert!(ws.chart.line(a, b).is_none(), "nothing was drawn");
            assert!(ws.floor_feedback.is_some(), "and the person is told");
            // The org goes.
            ws.floor_orgs.delete(other);
            ws.floor_drop = Some(DropChoice {
                leaf: ws.threshing_floor_seat_leaf(a, cx).unwrap(),
                seat: a,
                org: other,
                stage: DropStage::RelateOrg {
                    rung: Some(Rung::Read),
                },
            });
            ws.floor_drop_draw(cx);
            assert!(ws.chart.org_lines().is_empty());
        });
    }

    #[gpui::test]
    fn org_transfer_revokes_pending_copies_and_permission_cards(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        for moving in [100, 101] {
            ws.update(cx, |ws, cx| {
                let original = ws.floor_orgs.owner(threshing_floor::SeatId(100)).unwrap();
                let leaf = ws
                    .threshing_floor_seat_leaf(threshing_floor::SeatId(moving), cx)
                    .unwrap();
                let destination = if original == other {
                    ws.floor_orgs.create("Third crew").unwrap()
                } else {
                    other
                };
                ws.chart.draw(
                    threshing_floor::SeatId(100),
                    threshing_floor::SeatId(101),
                    threshing_floor::Rung::Ask,
                );
                for (i, stage) in [
                    threshing_floor::CopyStage::AwaitingPress,
                    threshing_floor::CopyStage::Running,
                    threshing_floor::CopyStage::Answered {
                        answer: "PRIVATE_CANARY".into(),
                        tokens_read: None,
                        cost_usd: None,
                    },
                ]
                .into_iter()
                .enumerate()
                {
                    ws.asks.open(
                        threshing_floor::AskId(i as u64 + 1),
                        pending_copy(ws, cx, stage),
                    );
                }
                let mut unrelated = pending_copy(ws, cx, threshing_floor::CopyStage::Running);
                unrelated.from = Some(threshing_floor::SeatId(300));
                unrelated.to = Some(threshing_floor::SeatId(301));
                ws.asks.open(threshing_floor::AskId(99), unrelated);
                let asker = ws.leaf_by_pane_id(10, cx).unwrap();
                let target_pid = ws.asks.get(threshing_floor::AskId(1)).unwrap().target_pid;
                asker.update(cx, |v, _| {
                    v.access_ask = Some(access::Ask {
                        change: access::Change::AskLine,
                        pid: Some(target_pid),
                        target_key: None,
                        title: None,
                        why: "synthetic bypass request".into(),
                        at: std::time::Instant::now(),
                        risk: None,
                        prompts: 1,
                        reads: None,
                        ask_id: None,
                    })
                });
                ws.threshing_floor_assign(&leaf, destination, false, cx);
                assert!(
                    ws.asks.get(threshing_floor::AskId(1)).is_some(),
                    "unconfirmed move changed authority"
                );
                ws.threshing_floor_assign(&leaf, destination, true, cx);
                for id in 1..=3 {
                    assert!(
                        ws.asks.get(threshing_floor::AskId(id)).is_none(),
                        "org transfer retained copy {id}"
                    );
                }
                assert!(
                    asker.read(cx).access_ask.is_none(),
                    "old bypass prompt survived transfer"
                );
                ws.copy_finished(
                    threshing_floor::AskId(2),
                    Ok(askcopy::Answer {
                        text: "LATE_PRIVATE_CANARY".into(),
                        tokens_read: None,
                        cost_usd: None,
                    }),
                    cx,
                );
                assert!(
                    ws.asks.get(threshing_floor::AskId(2)).is_none(),
                    "late completion restored a revoked answer"
                );
                assert!(
                    ws.asks.get(threshing_floor::AskId(99)).is_some(),
                    "unrelated copy was cancelled"
                );
            });
        }
    }

    #[gpui::test]
    fn queued_write_rechecks_relationship_and_caller_identity(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.mcp.enabled = true;
            ws.mcp.writable = true;
            let target = ws.leaf_by_pane_id(11, cx).unwrap();
            let pid = target.read(cx).shell_pid().unwrap();
            let patch = mcp::ConfigPatch {
                caller_pane: Some(10),
                brightness: Some(37.),
                ..Default::default()
            };
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::Read,
            );
            assert!(
                ws.apply_mcp_config(&[(mcp::Target::Pane(pid), patch.clone())], cx)[0]
                    .1
                    .is_ok()
            );
            ws.chart
                .erase(threshing_floor::SeatId(100), threshing_floor::SeatId(101));
            let before = target.read(cx).appearance.clone();
            assert!(
                ws.apply_mcp_config(&[(mcp::Target::Pane(pid), patch.clone())], cx)[0]
                    .1
                    .is_err()
            );
            assert!(
                before == target.read(cx).appearance,
                "denied write changed appearance"
            );
            // A request was once its caller's own pane. The old boolean must
            // not confer that exemption on a different live target.
            let stale_own = mcp::ConfigPatch {
                own_pane: true,
                ..patch
            };
            assert!(
                ws.apply_mcp_config(&[(mcp::Target::Pane(pid), stale_own)], cx)[0]
                    .1
                    .is_err(),
                "captured own flag bypassed live identity"
            );
        });
    }

    #[gpui::test]
    fn copy_collection_checks_live_policy_seats_and_the_original_asker(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        ws.update(cx, |ws, cx| {
            let asker = ws.leaf_by_pane_id(10, cx).unwrap();
            let target = ws.leaf_by_pane_id(11, cx).unwrap();
            for case in [
                "valid",
                "wrong-asker",
                "line-removed",
                "off-limits",
                "mcp-off",
                "asker-reseated",
                "target-reseated",
                "spent-bypass",
                "read-only",
            ] {
                ws.mcp.enabled = true;
                asker.update(cx, |v, _| v.seat = Some(threshing_floor::SeatId(100)));
                target.update(cx, |v, _| {
                    v.seat = Some(threshing_floor::SeatId(101));
                    v.agent_access = threshing_floor::AgentAccess::Open;
                });
                ws.chart.draw(
                    threshing_floor::SeatId(100),
                    threshing_floor::SeatId(101),
                    threshing_floor::Rung::Ask,
                );
                let mut ask = pending_copy(
                    ws,
                    cx,
                    threshing_floor::CopyStage::Answered {
                        answer: "SECRET_ANSWER".into(),
                        tokens_read: None,
                        cost_usd: None,
                    },
                );
                match case {
                    "line-removed" => ws
                        .chart
                        .erase(threshing_floor::SeatId(100), threshing_floor::SeatId(101)),
                    "off-limits" => target.update(cx, |v, _| {
                        v.agent_access = threshing_floor::AgentAccess::OffLimits
                    }),
                    "read-only" => target.update(cx, |v, _| {
                        v.agent_access = threshing_floor::AgentAccess::ReadOnly
                    }),
                    "mcp-off" => ws.mcp.enabled = false,
                    "asker-reseated" => {
                        asker.update(cx, |v, _| v.seat = Some(threshing_floor::SeatId(900)))
                    }
                    "target-reseated" => {
                        target.update(cx, |v, _| v.seat = Some(threshing_floor::SeatId(901)))
                    }
                    "spent-bypass" => {
                        ask.via = "bypass";
                        ws.chart
                            .erase(threshing_floor::SeatId(100), threshing_floor::SeatId(101));
                    }
                    _ => {}
                }
                let id = threshing_floor::AskId(500);
                ws.asks.open(id, ask);
                let reply = ws.ask_bridge(
                    &mcp::AskCall::Answer {
                        caller_pane: if case == "wrong-asker" { 11 } else { 10 },
                        ask_id: id,
                    },
                    cx,
                );
                let allowed = matches!(case, "valid" | "spent-bypass" | "read-only");
                assert_eq!(
                    matches!(reply, mcp::AskReply::Copy(_)),
                    allowed,
                    "{case}: {reply:?}"
                );
                ws.asks.forget_seat(threshing_floor::SeatId(100));
            }
        });
    }

    #[gpui::test]
    fn revoked_copy_cannot_start_finish_or_survive_a_relationship_edit(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.mcp.enabled = true;
            let target = ws.leaf_by_pane_id(11, cx).unwrap();
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::Ask,
            );
            ws.asks.open(
                threshing_floor::AskId(1),
                pending_copy(ws, cx, threshing_floor::CopyStage::AwaitingPress),
            );
            target.update(cx, |v, _| {
                v.agent_access = threshing_floor::AgentAccess::OffLimits
            });
            assert_eq!(
                ws.answer_copy(Some(threshing_floor::AskId(1)), access::Answer::Yes, cx),
                access::Outcome::Gone
            );
            assert!(ws.asks.get(threshing_floor::AskId(1)).is_none());
            target.update(cx, |v, _| {
                v.agent_access = threshing_floor::AgentAccess::Open
            });
            ws.asks.open(
                threshing_floor::AskId(2),
                pending_copy(ws, cx, threshing_floor::CopyStage::Running),
            );
            ws.chart
                .erase(threshing_floor::SeatId(100), threshing_floor::SeatId(101));
            ws.copy_finished(
                threshing_floor::AskId(2),
                Ok(askcopy::Answer {
                    text: "REVOKED_CANARY".into(),
                    tokens_read: None,
                    cost_usd: None,
                }),
                cx,
            );
            assert!(ws.asks.get(threshing_floor::AskId(2)).is_none());
            let mut bypass = pending_copy(ws, cx, threshing_floor::CopyStage::Running);
            bypass.via = "bypass";
            ws.asks.open(threshing_floor::AskId(3), bypass.clone());
            std::mem::swap(&mut bypass.from, &mut bypass.to);
            ws.asks.open(threshing_floor::AskId(4), bypass);
            ws.floor_relation = Some(RelationEditor {
                actor: Some(RelationMember::Seat(threshing_floor::SeatId(100))),
                targets: vec![Some(RelationMember::Seat(threshing_floor::SeatId(101)))],
                rung: Some(threshing_floor::Rung::See),
                choosing: None,
                ..Default::default()
            });
            ws.threshing_floor_save_relation(cx);
            assert!(
                ws.asks.get(threshing_floor::AskId(3)).is_none(),
                "relationship edit preserved a bypass receipt"
            );
            assert!(
                ws.asks.get(threshing_floor::AskId(4)).is_some(),
                "reverse direction was cancelled"
            );
        });
    }

    #[gpui::test]
    fn pool_drop_revokes_access_and_saved_membership(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        removal_check(cx, "threshing-floor-pool");
    }

    #[gpui::test]
    fn bin_drop_revokes_access_and_saved_membership(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        removal_check(cx, "floor-remove-drop");
    }

    #[gpui::test]
    fn drag_cancel_and_invalid_release_preserve_membership_and_geometry(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let source = bounds(cx, "floor-seat-100");
        let chart = bounds(cx, "threshing-floor-chart");
        let pool = bounds(cx, "floor-pool-tile");
        for escape in [true, false] {
            cx.simulate_mouse_down(
                source.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            cx.simulate_mouse_move(
                source.center() + point(px(10.), px(10.)),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            cx.run_until_parked();
            assert!(cx.debug_bounds("floor-remove-drop").is_some());
            assert_eq!(
                bounds(cx, "floor-seat-100"),
                source,
                "pickup moved its source"
            );
            assert_eq!(bounds(cx, "threshing-floor-chart"), chart);
            assert_eq!(bounds(cx, "floor-pool-tile"), pool);
            let bin = bounds(cx, "floor-remove-drop");
            cx.simulate_mouse_move(
                bin.bottom_right() - point(px(3.), px(3.)),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            cx.run_until_parked();
            let preview = bounds(cx, "floor-drag-preview");
            let panel = bounds(cx, "threshing-floor-panel");
            assert!(
                preview.right() <= panel.right(),
                "preview {preview:?}, panel {panel:?}, bin {bin:?}"
            );
            assert!(
                preview.bottom() <= panel.bottom(),
                "preview {preview:?}, panel {panel:?}, bin {bin:?}"
            );
            if escape {
                cx.simulate_keystrokes("escape");
            }
            let end = if escape {
                pool.center()
            } else {
                bounds(cx, "threshing-floor-header").center()
            };
            cx.simulate_mouse_move(end, MouseButton::Left, gpui::Modifiers::default());
            cx.simulate_mouse_up(end, MouseButton::Left, gpui::Modifiers::default());
            cx.run_until_parked();
            ws.read_with(cx, |ws, cx| {
                assert!(ws.threshing_floor);
                assert!(ws
                    .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                    .is_some());
                assert!(ws.floor_feedback.is_none());
            });
            assert!(cx.debug_bounds("floor-remove-drop").is_none());
        }
    }

    /// Parker's spelling of the model line, 2026-10-27: harness, model with
    /// its version, then effort.
    #[test]
    fn the_model_line_reads_harness_model_version_and_effort() {
        let u = "model unknown";
        assert_eq!(
            model_line("CLAUDE", Some("OPUS 5.5"), Some("max"), u),
            "CLAUDE · OPUS 5.5 MAX"
        );
        assert_eq!(
            model_line("CODEX", Some("SOL 6.1"), Some("xhigh"), u),
            "CODEX · SOL 6.1 XHIGH"
        );
        assert_eq!(
            model_line("CLAUDE", Some("HAIKU 5.1"), Some("  "), u),
            "CLAUDE · HAIKU 5.1",
            "an effort the transcript never named is left off"
        );
        assert_eq!(
            model_line("CODEX", None, Some("high"), u),
            "CODEX · model unknown",
            "an unknown model says so, effort or no"
        );
    }

    #[test]
    fn an_artifact_kind_is_its_extension_else_file_else_link() {
        let kind = |href: &str| ArtifactKind::of(href);
        assert_eq!(kind("/r/cut.MP4"), ArtifactKind::Extension("mp4".into()));
        assert_eq!(
            kind("file:///r/review.html"),
            ArtifactKind::Extension("html".into())
        );
        assert_eq!(kind("/r/notes.md"), ArtifactKind::Extension("md".into()));
        assert_eq!(kind("/r/Makefile"), ArtifactKind::File);
        assert_eq!(kind("https://github.com/o/r/pull/1"), ArtifactKind::Link);
        let ui = lang::Lang::En.strings().ui;
        assert_eq!(ArtifactKind::File.word(ui), "file");
        assert_eq!(ArtifactKind::Link.word(ui), "link");
        assert_eq!(ui.floor_artifacts, "ARTIFACTS");
    }

    /// A seat that has handed nothing over says so in the accent; once it hands
    /// a brief over, the card names the newest, counts the rest, and says a
    /// person annotated it only because a concur is saved in the file.
    #[gpui::test]
    fn a_card_names_its_newest_artifact_and_whether_a_person_annotated_it(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        assert!(cx.debug_bounds("floor-no-artifact-101").is_some());
        assert!(cx.debug_bounds("floor-artifact-101").is_none());
        let dir = std::env::temp_dir().join(format!("td-floor-card-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let older = dir.join("older.html");
        std::fs::write(&older, "<html><body>an earlier page</body></html>").unwrap();
        let brief = dir.join("brief.html");
        let islands = |concurs: &str| {
            format!(
                "<html><body><p id=\"x\">x</p>\
                 <script type=\"application/json\" id=\"report-notes\" data-format=\"1\">{{}}</script>\
                 <script type=\"application/json\" id=\"report-concurs\" data-format=\"1\">{concurs}</script>\
                 </body></html>"
            )
        };
        std::fs::write(&brief, islands("{}")).unwrap();
        cx.update(|_, cx| {
            let leaf = ws
                .read(cx)
                .threshing_floor_seat_leaf(threshing_floor::SeatId(101), cx)
                .unwrap();
            leaf.update(cx, |v, cx| {
                v.hand_over(
                    None,
                    older.display().to_string(),
                    crate::handover::Source::Declared,
                    cx,
                );
                v.hand_over(
                    Some("The brief".into()),
                    brief.display().to_string(),
                    crate::handover::Source::Declared,
                    cx,
                );
            });
            ws.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("floor-no-artifact-101").is_none());
        assert!(cx.debug_bounds("floor-artifact-101").is_some());
        assert!(
            cx.debug_bounds("floor-artifact-kind-101").is_some(),
            "the newest artifact says what kind of thing it is"
        );
        assert!(
            cx.debug_bounds("floor-vitals-101").is_some(),
            "model, age and tokens sit in their own sub-card"
        );
        assert!(
            cx.debug_bounds("floor-no-feedback-101").is_some(),
            "handed over and not yet annotated"
        );
        assert!(
            cx.debug_bounds("floor-no-artifact-100").is_some(),
            "the other seat has still handed nothing over"
        );
        std::fs::write(&brief, islands(r#"{"ask-1":"2026-10-27 12:00"}"#)).unwrap();
        ws.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("floor-annotated-101").is_some(),
            "a concur saved in the file is a person's feedback"
        );
        assert!(cx.debug_bounds("floor-no-feedback-101").is_none());
        // The System Map ends with the current title and provenance on
        // separate lines, and retains model/provenance at every far zoom.
        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        let card = bounds(cx, "floor-map-seat-101");
        let vitals = bounds(cx, "floor-vitals-101");
        let title = bounds(cx, "floor-map-artifact-101");
        let provenance = bounds(cx, "floor-map-provenance-101");
        assert!(title.origin.y >= vitals.bottom());
        assert!(provenance.origin.y >= title.bottom());
        assert!(provenance.bottom() <= card.bottom());
        for zoom in [0.59, 0.3, MIN_ZOOM] {
            ws.update(cx, |ws, cx| {
                ws.floor_view.zoom = zoom;
                cx.notify();
            });
            cx.run_until_parked();
            for seat in [100, 101] {
                let card = bounds(cx, &format!("floor-map-seat-{seat}"));
                let name = bounds(cx, &format!("floor-map-name-{seat}"));
                let model = bounds(cx, &format!("floor-map-model-{seat}"));
                let provenance = bounds(cx, &format!("floor-map-provenance-{seat}"));
                assert!(model.origin.y >= card.origin.y);
                assert!(provenance.origin.y >= model.bottom());
                assert!(provenance.bottom() <= card.bottom(), "at zoom {zoom}");
                assert!(provenance.size.height > px(0.));
                for row in [name, model, provenance] {
                    assert!(row.size.width > px(0.));
                    assert!(row.origin.x >= card.origin.x + px(2.));
                    assert!(row.right() <= card.right() - px(2.));
                    assert!((row.center().x - card.center().x).abs() < px(1.5));
                }
                let content_height = provenance.bottom() - name.origin.y;
                assert!(content_height >= card.size.height * 0.4, "at zoom {zoom}");
                assert!(model.size.height >= card.size.height * 0.1);
                let content_center = name.origin.y + content_height / 2.;
                assert!((content_center - card.center().y).abs() < px(1.5));
            }
            assert!(cx.debug_bounds("floor-vitals-101").is_none());
            assert!(cx.debug_bounds("floor-map-artifact-101").is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An org whose every seat has lost its pane still draws those seats, and
    /// the hint for an empty org is not laid over them (Parker's screenshot,
    /// 2026-10-27: "Drop panes here" printed across the first card).
    #[gpui::test]
    fn an_org_whose_panes_are_all_gone_shows_their_cards_and_no_empty_hint(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        cx.update(|_, cx| {
            ws.update(cx, |ws, cx| {
                let org = ws.floor_org.unwrap();
                ws.floor_orgs.remove(threshing_floor::SeatId(100));
                ws.floor_orgs.remove(threshing_floor::SeatId(101));
                ws.floor_orgs.assign(threshing_floor::SeatId(999), org);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("floor-unavailable-999").is_some(),
            "the seat whose pane is gone keeps its card"
        );
        assert!(
            cx.debug_bounds("floor-org-empty-hint").is_none(),
            "the empty-org hint is only for an org with no seats at all"
        );
    }

    #[gpui::test]
    fn card_menu_dismisses_on_press_and_changes_only_its_card(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let at = bounds(cx, "floor-seat-101").center();
        cx.simulate_mouse_down(at, MouseButton::Right, gpui::Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Right, gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("floor-context-menu").is_some());
        let outside = bounds(cx, "threshing-floor-search").center();
        cx.simulate_mouse_down(outside, MouseButton::Left, gpui::Modifiers::default());
        assert!(
            ws.read_with(cx, |ws, _| ws.floor_context.is_none()),
            "waited for release"
        );
        cx.simulate_mouse_up(outside, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_down(at, MouseButton::Right, gpui::Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Right, gpui::Modifiers::default());
        cx.run_until_parked();
        click(cx, "floor-context-off-limits");
        ws.read_with(cx, |ws, cx| {
            assert!(ws.floor_context.is_none());
            assert_eq!(
                ws.threshing_floor_seat_leaf(threshing_floor::SeatId(101), cx)
                    .unwrap()
                    .read(cx)
                    .agent_access,
                threshing_floor::AgentAccess::OffLimits
            );
            assert_eq!(
                ws.threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                    .unwrap()
                    .read(cx)
                    .agent_access,
                threshing_floor::AgentAccess::Open
            );
        });
        cx.simulate_mouse_down(at, MouseButton::Right, gpui::Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Right, gpui::Modifiers::default());
        cx.simulate_keystrokes("escape");
        ws.read_with(cx, |ws, _| {
            assert!(ws.threshing_floor);
            assert!(ws.floor_context.is_none());
        });
    }

    #[gpui::test]
    fn terminal_menu_closes_even_when_the_threshing_floor_swallows_the_press(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.close_threshing_floor();
            cx.notify();
        });
        cx.run_until_parked();
        let at = point(px(700.), px(450.));
        cx.simulate_mouse_down(at, MouseButton::Right, gpui::Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Right, gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("pane-context-menu").is_some());
        ws.update(cx, |ws, cx| {
            ws.threshing_floor = true;
            cx.notify();
        });
        cx.run_until_parked();
        let outside = bounds(cx, "threshing-floor-search").center();
        cx.simulate_mouse_down(outside, MouseButton::Left, gpui::Modifiers::default());
        ws.read_with(cx, |ws, cx| {
            assert!(!ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .unwrap()
                .read(cx)
                .popup_open())
        });
        cx.simulate_mouse_up(outside, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_down(outside, MouseButton::Right, gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("pane-context-menu").is_none(),
            "right click leaked into the covered terminal"
        );
    }

    #[gpui::test]
    fn connector_drag_requires_explicit_permission_and_keeps_card_shape(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let original = bounds(cx, "floor-seat-100").size;
        click(cx, "floor-seat-100");
        assert_eq!(
            bounds(cx, "floor-seat-100").size,
            original,
            "selection transformed the card"
        );
        assert!(ws.read_with(cx, |ws, _| ws.chart.saved().is_empty()));
        drag(cx, "floor-connect-100", "floor-seat-101");
        ws.read_with(cx, |ws, _| {
            let editor = ws
                .floor_relation
                .as_ref()
                .expect("connector drop opened the builder");
            assert_eq!(
                editor.actor,
                Some(RelationMember::Seat(threshing_floor::SeatId(100)))
            );
            assert_eq!(
                editor.targets,
                vec![Some(RelationMember::Seat(threshing_floor::SeatId(101)))]
            );
            assert_eq!(editor.rung, None);
            assert!(
                ws.chart.saved().is_empty(),
                "dropping a connector granted access"
            );
        });
        click(cx, "floor-rel-save");
        assert!(ws.read_with(cx, |ws, _| ws.chart.saved().is_empty()));
        click(cx, "floor-rel-verb");
        click(cx, "floor-rung-Read");
        click(cx, "floor-rel-save");
        ws.read_with(cx, |ws, _| {
            assert_eq!(
                ws.chart
                    .line(threshing_floor::SeatId(100), threshing_floor::SeatId(101))
                    .unwrap()
                    .rung
                    .known(),
                Some(threshing_floor::Rung::Read)
            )
        });
        assert_eq!(bounds(cx, "floor-seat-100").size, original);
        click(cx, "floor-line-100-101");
        click(cx, "floor-rel-verb");
        click(cx, "floor-rung-Ask");
        click(cx, "floor-rel-cancel");
        ws.read_with(cx, |ws, _| {
            assert_eq!(
                ws.chart
                    .line(threshing_floor::SeatId(100), threshing_floor::SeatId(101))
                    .unwrap()
                    .rung
                    .known(),
                Some(threshing_floor::Rung::Read)
            )
        });
        click(cx, "floor-line-100-101");
        click(cx, "floor-rel-remove");
        assert!(ws.read_with(cx, |ws, _| ws.chart.saved().is_empty()));
    }

    #[gpui::test]
    fn starting_a_relationship_keeps_the_pane_filter_and_ask_and_prompt_read_as_themselves(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        // Ask was once labelled "prompt", because a copy fork was the
        // strongest thing a line allowed. Prompt is its own rung now, so each
        // reads as what it does, and the saved words are the rungs' own.
        ws.read_with(cx, |ws, _| {
            let ui = ws.lang.strings().ui;
            assert_eq!((ui.floor_rung_ask, ui.floor_rung_prompt), ("ask", "prompt"));
            assert_eq!(
                threshing_floor::RungWord::Known(threshing_floor::Rung::Ask).known(),
                Some(threshing_floor::Rung::Ask)
            );
        });
        cx.simulate_keystrokes("l e a d");
        cx.run_until_parked();
        assert_eq!(
            ws.read_with(cx, |ws, _| ws.threshing_floor_query.text()),
            "lead"
        );
        // Opening the relationship builder (Connect, or a connector drop) used
        // to wipe the filter mid-wiring. It must survive.
        click(cx, "floor-rel-from");
        ws.read_with(cx, |ws, _| {
            assert!(
                ws.floor_relation.is_some(),
                "Connect did not open the relationship builder"
            );
            assert_eq!(
                ws.threshing_floor_query.text(),
                "lead",
                "beginning a relationship wiped the person's filter"
            );
        });
    }

    #[gpui::test]
    fn a_header_leads_with_the_model_and_an_unnamed_pane_is_its_number(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        ws.update(cx, |ws, cx| {
            let lead = ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .unwrap();
            lead.update(cx, |v, _| {
                v.title = pane::DEFAULT_TITLE.to_string();
                v.name = None;
                // Before a transcript names the model, the harness is all
                // that is known, so it stands in.
                assert_eq!(v.header_lead(), "CODEX");
                assert_eq!(v.shown_title(), "10", "an unnamed pane is its number");
                assert_eq!(v.header_title(), "10");
                v.model_label = Some("SOL 6 XHIGH".into());
                assert_eq!(
                    v.header_lead(),
                    "SOL 6 XHIGH",
                    "the model, never the harness"
                );
                // A raw shell leads with its mode, whatever label it was left.
                v.mode = pane::PaneMode::Shell;
                assert_ne!(v.header_lead(), "SOL 6 XHIGH");
                // A name a person gave still wins the title.
                v.name = Some("corner model chip".into());
                assert_eq!(v.header_title(), "corner model chip");
            });
        });
    }

    #[gpui::test]
    fn the_filter_narrows_the_pool_and_never_hides_a_chart_member(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_ws, cx, _) = fixture(cx);
        cx.simulate_keystrokes("l e a d");
        cx.run_until_parked();
        assert!(cx.debug_bounds("floor-seat-100").is_some());
        assert!(
            cx.debug_bounds("floor-seat-101").is_some(),
            "a filter that matches only the lead hid the worker from the chart"
        );
    }

    #[gpui::test]
    fn the_header_reads_map_then_orgs_then_new_and_settings_fold_behind_a_cog(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        // At the width Parker reads it, about 2000 px, the header is one row; a
        // narrower window may wrap it rather than hide the tabs.
        cx.simulate_resize(size(px(2000.), px(1000.)));
        cx.run_until_parked();
        let org = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        let map = bounds(cx, "floor-system-map-toggle");
        let tabs = bounds(cx, "floor-org-choices");
        let tab = bounds(cx, &format!("floor-org-{}", org.0));
        let new = bounds(cx, "floor-org-new");
        let cog = bounds(cx, "floor-settings");
        let header = bounds(cx, "threshing-floor-header");
        // SYSTEM MAP | ORG 1 ORG 2 … | NEW ORG, and the cog at the far right.
        for b in [tabs, new, cog] {
            assert!(
                (b.center().y - map.center().y).abs() < px(6.),
                "a header group left the one row: {b:?} against {map:?}"
            );
        }
        assert!(map.right() < tab.origin.x, "the System Map leads the row");
        assert!(tabs.right() < new.origin.x, "New org follows the org tabs");
        assert!(new.right() < cog.origin.x, "the cog sits right of New org");
        assert!(
            header.right() - cog.right() < px(24.),
            "the cog is at the right end: {cog:?} in {header:?}"
        );
        // The search narrows the pool, so it lives inside the pool's heading.
        let search = bounds(cx, "threshing-floor-search");
        let pool = bounds(cx, "floor-pool-header");
        assert!(
            pool.contains(&search.center()),
            "the search sits in the pool heading: {search:?} outside {pool:?}"
        );
        assert!(
            search.origin.y > header.bottom(),
            "the search left the header"
        );
        // The switches and Rename wait behind the cog; Delete does not.
        let door = bounds(cx, "floor-org-delete");
        assert!(
            new.right() < door.origin.x && door.right() < cog.origin.x,
            "Delete stands in the header, between New org and the cog"
        );
        for id in ["floor-access-controls", "floor-org-rename"] {
            assert!(
                cx.debug_bounds(id).is_none(),
                "{id} shows before the cog opens"
            );
        }
        click(cx, "floor-settings");
        let tray = bounds(cx, "floor-settings-tray");
        for id in [
            "floor-access-controls",
            "war-btn-enable",
            "war-btn-images",
            "floor-org-rename",
        ] {
            let b = bounds(cx, id);
            assert!(tray.contains(&b.center()), "{id} is not inside the tray");
        }
        assert!(
            tray.origin.y > cog.bottom() - px(2.),
            "the tray hangs below the cog"
        );
        // A switch inside the tray still works.
        let before = ws.read_with(cx, |ws, _| ws.mcp.events);
        click(cx, "war-btn-events");
        assert_ne!(ws.read_with(cx, |ws, _| ws.mcp.events), before);
        // Escape folds the tray before it closes anything else.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("floor-settings-tray").is_none());
        assert!(
            ws.read_with(cx, |ws, _| ws.threshing_floor),
            "Escape closed the floor"
        );
        // On the System Map no org is open, so the tray has no org section.
        click(cx, "floor-system-map-toggle");
        click(cx, "floor-settings");
        assert!(cx.debug_bounds("floor-access-controls").is_some());
        assert!(cx.debug_bounds("floor-org-rename").is_none());
        assert!(
            cx.debug_bounds("floor-connect").is_none(),
            "Connect is gone; a relationship starts from a card"
        );
    }

    #[gpui::test]
    fn a_pool_agent_dropped_on_an_org_on_the_map_joins_it_and_the_map_stays(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let agent = pool_member(&ws, cx, "Joiner");
        let shell = pool_member(&ws, cx, "Plain");
        cx.update(|_, cx| shell.update(cx, |v, _| v.mode = pane::PaneMode::Shell));
        cx.run_until_parked();
        click(cx, "floor-system-map-toggle");
        // Drop on an org other than the one last open, with a builder draft
        // under way: neither the view nor the draft may be thrown away.
        let org = ws.update(cx, |ws, cx| {
            let org = ws.floor_orgs.create("Second").unwrap();
            ws.floor_view.zoom = 0.7;
            ws.floor_relation = Some(RelationEditor::default());
            cx.notify();
            org
        });
        assert_ne!(ws.read_with(cx, |ws, _| ws.floor_org), Some(org));
        cx.run_until_parked();
        let view = ws.read_with(cx, |ws, _| (ws.floor_view.zoom, ws.floor_view.offset));
        let region = format!("floor-map-org-{}", org.0);
        drag(
            cx,
            &format!("floor-pane-{}", agent.entity_id().as_u64()),
            &region,
        );
        ws.read_with(cx, |ws, cx| {
            let seat = agent.read(cx).seat.expect("the dropped agent is seated");
            assert_eq!(ws.floor_orgs.owner(seat), Some(org), "it joined the org");
            assert!(ws.floor_map.is_some(), "the map stays open");
            assert_eq!(
                (ws.floor_view.zoom, ws.floor_view.offset),
                view,
                "the map keeps its view"
            );
            assert!(ws.floor_drop.is_none(), "a pool agent needs no choice");
            assert!(ws.floor_relation.is_some(), "the builder draft survives");
        });
        // A shell card has no drag, so the guard is driven directly: a drop
        // that somehow arrives still seats nothing.
        ws.update(cx, |ws, cx| ws.floor_map_drop_pane(&shell, org, cx));
        ws.read_with(cx, |ws, cx| {
            assert!(
                shell
                    .read(cx)
                    .seat
                    .is_none_or(|s| ws.floor_orgs.owner(s) != Some(org)),
                "a plain shell has no agent to seat"
            );
        });
    }

    #[gpui::test]
    fn the_cog_closes_its_own_tray_and_an_org_tab_leaves_the_map(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        click(cx, "floor-settings");
        assert!(
            ws.read_with(cx, |ws, _| ws.floor_settings),
            "the cog opens the tray"
        );
        click(cx, "floor-settings");
        assert!(
            ws.read_with(cx, |ws, _| !ws.floor_settings),
            "a second press on the cog folds the tray"
        );
        // From the System Map, an org's tab opens that org.
        let org = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        click(cx, "floor-system-map-toggle");
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_some()));
        click(cx, &format!("floor-org-{}", org.0));
        ws.read_with(cx, |ws, _| {
            assert!(ws.floor_map.is_none(), "the org tab left the map");
            assert_eq!(ws.floor_org, Some(org));
        });
        // So does a pool card's Open org, found by searching from the map.
        let agent = pool_member(&ws, cx, "Elsewhere");
        let other = ws.update(cx, |ws, cx| {
            let other = ws.floor_orgs.create("Elsewhere org").unwrap();
            ws.threshing_floor_assign(&agent, other, true, cx);
            ws.threshing_floor_set_org(org, cx);
            ws.threshing_floor_query = EditBuffer::seeded("Elsewhere");
            ws.floor_map = Some(SystemMap::default());
            ws.floor_view.zoom = 0.7;
            cx.notify();
            other
        });
        cx.run_until_parked();
        click(cx, &format!("floor-open-org-{}", other.0));
        ws.read_with(cx, |ws, _| {
            assert!(ws.floor_map.is_none(), "Open org left the map");
            assert_eq!(ws.floor_org, Some(other));
            assert_eq!(ws.floor_view.zoom, 1., "the org opens at a fresh view");
        });
    }

    #[gpui::test]
    fn a_seated_agent_dropped_on_another_org_on_the_map_keeps_the_view_and_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let agent = pool_member(&ws, cx, "Mover");
        let home = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        ws.update(cx, |ws, cx| {
            ws.threshing_floor_assign(&agent, home, true, cx)
        });
        click(cx, "floor-system-map-toggle");
        let other = ws.update(cx, |ws, cx| {
            let other = ws.floor_orgs.create("Other").unwrap();
            ws.floor_view.zoom = 0.7;
            ws.floor_relation = Some(RelationEditor::default());
            cx.notify();
            other
        });
        cx.run_until_parked();
        let view = ws.read_with(cx, |ws, _| (ws.floor_view.zoom, ws.floor_view.offset));
        // The drop offers move-or-relate and leaves the builder's draft alone.
        ws.update(cx, |ws, cx| ws.floor_map_drop_pane(&agent, other, cx));
        ws.read_with(cx, |ws, _| {
            assert!(ws.floor_drop.is_some(), "a seated agent gets the choice");
            assert!(ws.floor_relation.is_some(), "the draft survives the choice");
        });
        // Choosing move seats it in the other org without leaving the map.
        ws.update(cx, |ws, cx| ws.floor_drop_move(cx));
        cx.run_until_parked();
        ws.read_with(cx, |ws, cx| {
            let seat = agent.read(cx).seat.expect("still seated");
            assert_eq!(ws.floor_orgs.owner(seat), Some(other), "it moved");
            assert!(ws.floor_map.is_some(), "the map stays open");
            assert_eq!(
                (ws.floor_view.zoom, ws.floor_view.offset),
                view,
                "the view stays"
            );
            assert!(ws.floor_relation.is_some(), "the draft survives the move");
        });
    }

    #[gpui::test]
    fn an_unlined_answer_marks_the_cog_while_the_tray_is_closed(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let numbers = |unlined| crate::askrecord::Numbers {
            unlined_answered: unlined,
            cheap_answers: 0,
            copy_answers: 0,
            copy_tokens: None,
        };
        ws.update(cx, |ws, cx| {
            ws.ask_numbers = Some(numbers(0));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("floor-settings-dot").is_none(),
            "no unlined answer, no dot"
        );
        // An agent that answered with no line drawn is the one number that must
        // reach a person unasked, so it shows on the closed cog, not only in
        // the tray behind it.
        ws.update(cx, |ws, cx| {
            ws.ask_numbers = Some(numbers(1));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            ws.read_with(cx, |ws, _| !ws.floor_settings),
            "the tray is closed"
        );
        let dot = bounds(cx, "floor-settings-dot");
        let cog = bounds(cx, "floor-settings");
        assert!(
            cog.contains(&dot.center()),
            "the dot sits on the cog: {dot:?} {cog:?}"
        );
    }

    /// An asleep agent runs a plain shell in the foreground, and judged by its
    /// mode it read as gone: `list_panes` called it SHELL and the rules treated
    /// it as one (#1160). It is an agent that is asleep: the snapshot says so,
    /// names its conversation from the sleep record, and the pane's own party,
    /// which every window-side gate reads, agrees. A plain shell stays a shell
    /// with no rest state at all, never "awake".
    #[gpui::test]
    fn an_asleep_agent_is_listed_as_an_asleep_agent(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let sleeper = pool_member(&ws, cx, "Sleeper");
        let shell = pool_member(&ws, cx, "Shell");
        let awake = pool_member(&ws, cx, "Awake");
        cx.update(|_, cx| {
            sleeper.update(cx, |v, _| {
                v.mode = pane::PaneMode::Shell;
                v.rest.dormancy = crate::agentrest::Dormancy::Asleep(crate::agentrest::Asleep {
                    since_ms: 1,
                    session: "conv-asleep".into(),
                    wake_file: "/unused".into(),
                    model: None,
                    program: Some("CLAUDE".into()),
                });
            });
            shell.update(cx, |v, _| v.mode = pane::PaneMode::Shell);
        });
        ws.update(cx, |ws, cx| {
            let snap = ws.mcp_snapshot(cx);
            let row = |leaf: &Entity<TerminalView>| {
                let pid = leaf
                    .read(cx)
                    .shell_pid()
                    .expect("a fixture pane has a shell");
                snap.iter().find(|p| p.pid == pid).cloned().expect("listed")
            };
            let (s, sh, a) = (row(&sleeper), row(&shell), row(&awake));
            assert!(s.is_agent, "an asleep agent is an agent");
            assert_eq!(s.dormancy, Some(mcp::Dormancy::Asleep));
            assert_eq!(s.agent.as_deref(), Some("conv-asleep"));
            assert!(
                sleeper.read(cx).party().is_agent,
                "and the window's gates agree"
            );
            assert_eq!(s.party(), sleeper.read(cx).party());
            assert!(!sh.is_agent);
            assert_eq!(sh.dormancy, None, "a shell has no rest state, not awake");
            assert_eq!(a.dormancy, Some(mcp::Dormancy::Awake));
        });
    }

    #[gpui::test]
    fn a_sleeping_agent_can_be_seated_and_a_plain_shell_cannot(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let sleeper = pool_member(&ws, cx, "Sleeper");
        let shell = pool_member(&ws, cx, "Shell");
        cx.update(|_, cx| {
            sleeper.update(cx, |v, _| {
                v.mode = pane::PaneMode::Shell;
                v.rest.dormancy = crate::agentrest::Dormancy::Asleep(crate::agentrest::Asleep {
                    since_ms: 1,
                    session: "s".into(),
                    wake_file: "/unused".into(),
                    model: Some("opus".into()),
                    program: Some("CLAUDE".into()),
                });
            });
            shell.update(cx, |v, _| v.mode = pane::PaneMode::Shell);
        });
        ws.update(cx, |ws, cx| {
            let org = ws.floor_org.unwrap();
            assert!(sleeper.read(cx).hosts_agent());
            assert!(!shell.read(cx).hosts_agent());
            ws.threshing_floor_assign(&sleeper, org, true, cx);
            ws.threshing_floor_assign(&shell, org, true, cx);
            let sleeper_seat = sleeper.read(cx).seat.expect("the sleeper is seated");
            assert_eq!(ws.floor_orgs.owner(sleeper_seat), Some(org));
            assert!(
                shell
                    .read(cx)
                    .seat
                    .is_none_or(|s| ws.floor_orgs.owner(s) != Some(org)),
                "a plain shell has no agent to seat"
            );
            // Seating it does not wake it.
            assert!(sleeper.read(cx).rest.dormancy.asleep().is_some());
        });
    }

    #[gpui::test]
    fn an_org_wears_a_border_and_its_outside_relations_stand_beyond_it(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            // The worker moves to the other org; its line to the lead stays.
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::Read,
            );
            ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
            let here = ws.floor_org.unwrap();
            ws.chart.draw_org(
                threshing_floor::End::Org { org: other },
                threshing_floor::End::Org { org: here },
                threshing_floor::Rung::See,
            );
            cx.notify();
        });
        cx.run_until_parked();
        let border = bounds(cx, "floor-org-border");
        let lead = bounds(cx, "floor-seat-100");
        assert!(border.origin.x <= lead.origin.x && border.right() >= lead.right());
        let seat_out = bounds(cx, "floor-outside-seat-101");
        let org_out = bounds(cx, &format!("floor-outside-org-{}", other.0));
        for b in [seat_out, org_out] {
            assert!(
                b.origin.x > border.right(),
                "an outsider stands beyond the border: {b:?}"
            );
        }
        assert!(
            cx.debug_bounds("floor-seat-101").is_none(),
            "the worker is not a member any more, so it has no member card"
        );
    }

    /// The panel lives inside the window's frame at any shape: on a short
    /// widescreen and on a tall narrow window its bottom stays clear of the
    /// bottom bezel, and its top clear of the top bar.
    #[gpui::test]
    fn the_panel_keeps_clear_of_the_frame_at_any_window_shape(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (_ws, cx, _) = fixture(cx);
        let scale = cx.read(|cx| theme::outer_choice(cx).grade.scale);
        for (w, h) in [(2560., 720.), (900., 1400.)] {
            cx.simulate_resize(size(px(w), px(h)));
            cx.run_until_parked();
            let panel = bounds(cx, "threshing-floor-panel");
            assert!(
                panel.bottom() <= px(h - (CHROME_GLYPH + 14.) * scale),
                "at {w}x{h} the panel runs into the bottom bezel: {panel:?}"
            );
            assert!(
                panel.origin.y >= px(TOP_BAR_H * scale),
                "at {w}x{h} the panel runs into the top bar: {panel:?}"
            );
            assert!(
                panel.right() <= px(w - RIGHT_COLUMN_W * scale),
                "at {w}x{h} the panel runs into the spine: {panel:?}"
            );
            assert!(panel.origin.x >= px(0.));
        }
    }

    /// The System Map draws on the chart's canvas: every org a border holding
    /// its own seats, a line across orgs as a wire with its rung, cards that
    /// fall back to a dot and a name when zoomed far out, and a card that opens
    /// its org.
    #[gpui::test]
    fn the_system_map_draws_every_org_as_a_bordered_region_of_cards(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        let here = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        ws.update(cx, |ws, cx| {
            ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::Read,
            );
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        let home = bounds(cx, &format!("floor-map-org-{}", here.0));
        let away = bounds(cx, &format!("floor-map-org-{}", other.0));
        let lead = bounds(cx, "floor-map-seat-100");
        let worker = bounds(cx, "floor-map-seat-101");
        let inside = |b: Bounds<Pixels>, o: Bounds<Pixels>| {
            b.origin.x >= o.origin.x
                && b.right() <= o.right()
                && b.origin.y >= o.origin.y
                && b.bottom() <= o.bottom()
        };
        assert!(
            inside(lead, home),
            "the lead sits inside its own org's border"
        );
        assert!(
            inside(worker, away),
            "the worker sits inside the other org's border"
        );
        assert!(!inside(worker, home));
        // The builder sits above the canvas; the drawer is closed until asked.
        assert!(cx.debug_bounds("floor-system-map").is_some());
        assert!(cx.debug_bounds("floor-map-rels-toggle").is_some());
        // Far out, the cards keep their places.
        ws.update(cx, |ws, cx| {
            ws.floor_view.zoom = 0.3;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("floor-map-seat-100").is_some());
        // A press on a card never starts a pan of the map under it.
        let card = bounds(cx, "floor-map-seat-100").center();
        cx.simulate_mouse_down(card, MouseButton::Left, Default::default());
        assert!(ws.read_with(cx, |ws, _| ws.floor_view.drag.is_none()));
        cx.simulate_mouse_up(card, MouseButton::Left, Default::default());
        cx.run_until_parked();
        // That click opened the org already shown, from a fresh view rather
        // than the map's far zoom.
        ws.read_with(cx, |ws, _| {
            assert!(ws.floor_map.is_none());
            assert_eq!(ws.floor_org, Some(here));
            assert_eq!(ws.floor_view.zoom, 1.);
        });
        // A card in another org opens that org's chart.
        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "floor-map-seat-101");
        ws.read_with(cx, |ws, _| {
            assert!(ws.floor_map.is_none());
            assert_eq!(ws.floor_org, Some(other));
        });
    }

    #[gpui::test]
    fn mouse_back_centres_the_org_on_the_map_and_forward_returns(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let org = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        let chart = bounds(cx, "threshing-floor-chart");
        let before_zoom = ws.read_with(cx, |ws, _| ws.floor_view.zoom);
        cx.simulate_mouse_down(
            chart.center(),
            MouseButton::Navigate(NavigationDirection::Back),
            Default::default(),
        );
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_map
            .as_ref()
            .is_some_and(|m| m.came_from == Some(org))));
        assert!(ws.read_with(cx, |ws, _| ws.floor_view.zoom) <= before_zoom);
        close_point(
            bounds(cx, &format!("floor-map-org-{}", org.0)).center(),
            bounds(cx, "threshing-floor-chart").center(),
        );
        let offset = ws.read_with(cx, |ws, _| ws.floor_view.offset);
        cx.simulate_mouse_down(
            chart.center(),
            MouseButton::Navigate(NavigationDirection::Back),
            Default::default(),
        );
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_some()
            && ws.floor_view.offset == offset));
        let empty = bounds(cx, "threshing-floor-chart").bottom_right() - point(px(12.), px(12.));
        cx.simulate_mouse_down(empty, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(empty, MouseButton::Left, Default::default());
        assert!(ws
            .read_with(cx, |ws, _| ws.floor_map.as_ref().is_some_and(|m| {
                m.came_from.is_none() && m.from_org == Some(org)
            })));
        cx.simulate_mouse_down(
            chart.center(),
            MouseButton::Navigate(NavigationDirection::Forward),
            Default::default(),
        );
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_none()
            && ws.floor_org == Some(org)));
    }

    #[gpui::test]
    fn map_drag_pins_the_layout_and_saves_only_on_drop(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            ws.floor_view.zoom = 0.5;
            cx.notify();
        });
        cx.run_until_parked();
        let org = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        let original_other = bounds(cx, &format!("floor-map-org-{}", other.0));
        let original_org = bounds(cx, &format!("floor-map-org-{}", org.0));
        let start = original_org.bottom_right() - point(px(4.), px(4.));
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        let origin = ws.read_with(cx, |ws, _| {
            ws.floor_map.as_ref().unwrap().drag.as_ref().unwrap().origin
        });
        let delta = point(px(80.), px(200.));
        cx.simulate_mouse_move(
            start + point(px(9.), px(9.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(start + delta, MouseButton::Left, Default::default());
        cx.run_until_parked();
        let expected = [map_grid(origin.0 + 160.), map_grid(origin.1 + 400.)];
        assert_eq!(expected[0] % 20, 0);
        assert_eq!(expected[1] % 20, 0);
        assert_eq!(
            ws.read_with(cx, |ws, _| ws
                .floor_map
                .as_ref()
                .unwrap()
                .drag
                .as_ref()
                .unwrap()
                .at),
            expected
        );
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_orgs
            .saved()
            .iter()
            .all(|o| o.map_at.is_none())));
        cx.simulate_mouse_up(start + delta, MouseButton::Left, Default::default());
        cx.run_until_parked();
        let dropped = ws.read_with(cx, |ws, _| ws.floor_orgs.get(org).unwrap().map_at.unwrap());
        assert_eq!(dropped[0], expected[0]);
        assert!(dropped[1] >= expected[1]);
        assert_eq!(dropped[1] % 20, 0);
        ws.read_with(cx, |ws, cx| {
            assert_eq!(ws.floor_orgs.get(org).unwrap().map_at, Some(dropped));
            assert!(ws.floor_orgs.get(other).unwrap().map_at.is_some());
            let state = ws.build_state(cx);
            let restored: StateFile = toml::from_str(&toml::to_string(&state).unwrap()).unwrap();
            assert_eq!(
                restored
                    .floor_orgs
                    .unwrap()
                    .iter()
                    .find(|o| o.id == org)
                    .unwrap()
                    .map_at,
                Some(dropped)
            );
        });
        assert_eq!(
            bounds(cx, &format!("floor-map-org-{}", other.0)),
            original_other
        );
        assert_ne!(
            bounds(cx, &format!("floor-map-org-{}", org.0)),
            original_org
        );
        click(cx, "floor-map-arrange");
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_orgs
            .saved()
            .iter()
            .all(|o| o.map_at.is_none())));
        assert_eq!(
            bounds(cx, &format!("floor-map-org-{}", org.0)),
            original_org
        );
        ws.update(cx, |ws, cx| {
            let legacy = toml::to_string(&ws.build_state(cx)).unwrap();
            assert!(!legacy.contains("map_at"));
            let state: StateFile = toml::from_str(&legacy).unwrap();
            ws.floor_orgs = threshing_floor::Orgs::restore(state.floor_orgs, &[]);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            bounds(cx, &format!("floor-map-org-{}", org.0)),
            original_org
        );
    }

    #[gpui::test]
    fn map_clicks_pan_escape_and_overlap_respect_the_gesture_boundary(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        let home = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        let home_before = bounds(cx, &format!("floor-map-org-{}", home.0));
        let start = home_before.bottom_right() - point(px(4.), px(4.));
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            start + point(px(9.), px(9.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(
            start + point(px(100.), px(100.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(
            start + point(px(100.), px(100.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_orgs
            .saved()
            .iter()
            .all(|o| o.map_at.is_none())));
        assert_eq!(
            bounds(cx, &format!("floor-map-org-{}", home.0)),
            home_before
        );

        // GPUI may start a drag on slight pointer motion. It must not pin an
        // auto-packed org until the four-pixel movement threshold is crossed.
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            start + point(px(3.), px(0.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_up(
            start + point(px(3.), px(0.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_orgs
            .saved()
            .iter()
            .all(|o| o.map_at.is_none())));

        // Escape normally stops GPUI's drop. The payload guard also rejects a
        // late drop event if a platform delivers one after cancellation.
        let cancelled_drop = OrgDrag {
            org: home,
            at: std::rc::Rc::new(std::cell::Cell::new([100, 100])),
            moved: std::rc::Rc::new(std::cell::Cell::new(true)),
            cancelled: std::rc::Rc::new(std::cell::Cell::new(true)),
            rects: vec![(home, 0., 0., 100., 80.)],
            title: String::new(),
            ink: Hsla::default(),
            bg: Hsla::default(),
        };
        ws.update(cx, |ws, cx| {
            assert!(!ws.floor_map_drop_org(&cancelled_drop, cx))
        });
        let unmoved_drop = OrgDrag {
            moved: std::rc::Rc::new(std::cell::Cell::new(false)),
            cancelled: std::rc::Rc::new(std::cell::Cell::new(false)),
            ..cancelled_drop
        };
        ws.update(cx, |ws, cx| {
            assert!(!ws.floor_map_drop_org(&unmoved_drop, cx))
        });

        let empty = bounds(cx, "threshing-floor-chart").bottom_right() - point(px(12.), px(12.));
        let offset = ws.read_with(cx, |ws, _| ws.floor_view.offset);
        cx.simulate_mouse_down(empty, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            empty + point(px(-20.), px(-20.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_up(
            empty + point(px(-20.), px(-20.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        assert_ne!(ws.read_with(cx, |ws, _| ws.floor_view.offset), offset);

        click(cx, &format!("floor-map-org-name-{}", home.0));
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_none()
            && ws.floor_org == Some(home)));
        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "floor-map-seat-100");
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_none()
            && ws.floor_org == Some(home)));
        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();

        let away = bounds(cx, &format!("floor-map-org-{}", other.0));
        let home_now = bounds(cx, &format!("floor-map-org-{}", home.0));
        let start = away.bottom_right() - point(px(4.), px(4.));
        let delta = home_now.origin - away.origin;
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            start + point(px(9.), px(9.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(start + delta, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(start + delta, MouseButton::Left, Default::default());
        cx.run_until_parked();
        let moved = bounds(cx, &format!("floor-map-org-{}", other.0));
        let home_now = bounds(cx, &format!("floor-map-org-{}", home.0));
        assert_ne!(moved, away);
        assert!(ws.read_with(cx, |ws, _| ws
            .floor_orgs
            .get(other)
            .unwrap()
            .map_at
            .is_some()));
        assert!(
            moved.right() <= home_now.origin.x
                || moved.origin.x >= home_now.right()
                || moved.bottom() <= home_now.origin.y
                || moved.origin.y >= home_now.bottom()
        );
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_some()));
    }

    #[gpui::test]
    fn map_card_drags_as_an_agent_while_title_moves_the_org_and_click_opens(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let home = ws.read_with(cx, |ws, _| ws.floor_org.unwrap());
        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        let card = bounds(cx, "floor-map-seat-100").center();
        cx.simulate_mouse_down(card, MouseButton::Left, Default::default());
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.as_ref().unwrap().drag.is_none()));
        cx.simulate_mouse_up(card, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_none()
            && ws.floor_org == Some(home)));

        ws.update(cx, |ws, cx| {
            ws.floor_map = Some(SystemMap::default());
            cx.notify();
        });
        cx.run_until_parked();
        let card = bounds(cx, "floor-map-seat-100").center();
        cx.simulate_mouse_down(card, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            card + point(px(9.), px(9.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(
            card + point(px(80.), px(80.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_up(
            card + point(px(80.), px(80.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_some()
            && ws.floor_orgs.get(home).unwrap().map_at.is_none()));

        let title = bounds(cx, &format!("floor-map-org-name-{}", home.0)).center();
        cx.simulate_mouse_down(title, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            title + point(px(9.), px(9.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(
            title + point(px(60.), px(80.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_up(
            title + point(px(60.), px(80.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_some()
            && ws.floor_orgs.get(home).unwrap().map_at.is_some()));
    }

    #[gpui::test]
    fn whole_card_drag_moves_membership_and_the_saved_record_keeps_identity(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        let original = bounds(cx, "floor-seat-100").size;
        ws.update(cx, |ws, cx| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::Read,
            );
            cx.notify();
        });
        cx.run_until_parked();
        // Dropping on a different org now offers a choice rather than moving
        // silently: the drag opens the popup, and nothing has changed yet.
        drag(cx, "floor-seat-100", &format!("floor-org-{}", other.0));
        ws.read_with(cx, |ws, _| {
            assert!(
                ws.floor_drop.is_some(),
                "the drop opens a choice, not a move"
            );
            assert_ne!(
                ws.floor_orgs.owner(threshing_floor::SeatId(100)),
                Some(other)
            );
            assert_eq!(
                ws.chart.saved().len(),
                1,
                "dragging silently erased a connection"
            );
        });
        // Choosing Move on a connected pane still raises the connection-loss
        // confirm before anything is lost.
        click(cx, "floor-drop-move");
        ws.read_with(cx, |ws, _| {
            assert!(
                ws.floor_move.is_some(),
                "a connected move needs a visible confirm"
            );
            assert_ne!(
                ws.floor_orgs.owner(threshing_floor::SeatId(100)),
                Some(other)
            );
            assert_eq!(ws.chart.saved().len(), 1);
        });
        click(cx, "floor-move-cancel");
        assert_eq!(ws.read_with(cx, |ws, _| ws.chart.saved().len()), 1);
        // Drive it all the way through: choose Move, then confirm the loss.
        drag(cx, "floor-seat-100", &format!("floor-org-{}", other.0));
        click(cx, "floor-drop-move");
        click(cx, "floor-move-confirm");
        assert_eq!(bounds(cx, "floor-seat-100").size, original);
        ws.read_with(cx, |ws, cx| {
            assert_eq!(
                ws.floor_orgs.owner(threshing_floor::SeatId(100)),
                Some(other)
            );
            assert_eq!(ws.floor_org, Some(other));
            assert!(ws.chart.saved().is_empty());
            let state = ws.build_state(cx);
            let saved: StateFile = toml::from_str(&toml::to_string(&state).unwrap()).unwrap();
            let orgs = threshing_floor::Orgs::restore(saved.floor_orgs, &[]);
            assert_eq!(orgs.owner(threshing_floor::SeatId(100)), Some(other));
            assert_eq!(
                orgs.get(other).unwrap().name.as_deref(),
                Some("Launch crew")
            );
        });
        let first = ws.read_with(cx, |ws, _| {
            ws.floor_orgs.owner(threshing_floor::SeatId(101)).unwrap()
        });
        cx.simulate_keystrokes("w o r k e r");
        cx.run_until_parked();
        click(cx, &format!("floor-open-org-{}", first.0));
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.floor_org, Some(first));
            // The filter is the person's. Opening the org it found keeps what
            // they typed instead of wiping it — only ×, Esc and closing clear.
            assert_eq!(ws.threshing_floor_query.text(), "worker");
        });
    }

    #[gpui::test]
    fn names_are_typed_without_creating_relationships_and_close_restores_terminal_focus(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        click(cx, "floor-org-new");
        cx.simulate_keystrokes("c r e w enter");
        cx.run_until_parked();
        let created = ws.read_with(cx, |ws, _| {
            let id = ws.floor_org.unwrap();
            assert_eq!(ws.floor_orgs.get(id).unwrap().name.as_deref(), Some("crew"));
            assert!(ws.floor_orgs.get(id).unwrap().seats.is_empty());
            assert!(ws.chart.saved().is_empty());
            id
        });
        // Rename lives in the settings tray, behind the cog.
        click(cx, "floor-settings");
        click(cx, "floor-org-rename");
        cx.simulate_keystrokes("t e a m enter");
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.floor_org, Some(created));
            assert_eq!(
                ws.floor_orgs.get(created).unwrap().name.as_deref(),
                Some("team")
            );
            assert!(ws.chart.saved().is_empty());
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            ws.read_with(cx, |ws, cx| {
                assert!(!ws.threshing_floor);
                let mut leaves = Vec::new();
                ws.tabs[ws.active].root.leaves(&mut leaves);
                assert!(
                    leaves[0].focus_handle(cx).is_focused(window),
                    "closing the editor stranded keyboard focus"
                );
            })
        });
    }

    #[gpui::test]
    fn chart_and_pool_scroll_inside_the_frame_while_their_headers_stay_put(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let (worker, extras) = cx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                let worker = ws
                    .threshing_floor_seat_leaf(threshing_floor::SeatId(101), cx)
                    .unwrap();
                ws.threshing_floor_unseat(&worker, cx);
                let mut extras = Vec::new();
                for i in 0..6 {
                    let pane = {
                        let _fork = crate::testsync::forks_and_locks();
                        make_pane_window_owned(
                            session::PaneRestore {
                                program: Some(("/bin/cat".into(), vec![])),
                                ..Default::default()
                            },
                            window,
                            cx,
                        )
                    };
                    pane.update(cx, |v, _| v.mode = pane::PaneMode::Codex);
                    ws.tabs.push(Tab::new(
                        Node::Leaf(pane.clone()),
                        Some(format!("Pool {i}")),
                    ));
                    extras.push(pane);
                }
                let mut from = threshing_floor::SeatId(100);
                for i in 200..208 {
                    let to = threshing_floor::SeatId(i);
                    ws.floor_orgs.assign(to, ws.floor_org.unwrap());
                    ws.chart.draw(from, to, threshing_floor::Rung::See);
                    from = to;
                }
                for i in 0..12 {
                    ws.floor_orgs.create(&format!("Other crew {i}"));
                }
                cx.notify();
                (worker, extras)
            })
        });
        for pane in extras {
            let stop = pane.read_with(cx, |v, _| v.fixture_shutdown());
            cx.on_quit(stop);
        }
        let first = format!("floor-pane-{}", worker.entity_id().as_u64());
        for dimensions in [size(px(900.), px(560.)), size(px(1200.), px(1000.))] {
            cx.simulate_resize(dimensions);
            cx.run_until_parked();
            let frame = bounds(cx, "threshing-floor-panel");
            let chart = bounds(cx, "threshing-floor-chart");
            let pool = bounds(cx, "threshing-floor-pool");
            assert!(frame.origin.x >= px(0.) && frame.right() <= dimensions.width);
            assert!(frame.origin.y >= px(0.) && frame.bottom() <= dimensions.height);
            assert!(chart.bottom() <= frame.bottom() && pool.bottom() <= frame.bottom());
            assert!(
                chart.size.height > px(0.) && pool.size.height > px(0.),
                "chart {chart:?}, pool {pool:?}, header {:?}, composer {:?}",
                bounds(cx, "threshing-floor-header"),
                bounds(cx, "floor-relationship-composer")
            );
            assert!(
                chart.right() < pool.origin.x,
                "the pool belongs on the right"
            );
            let composer = bounds(cx, "floor-relationship-composer");
            let pool_tile = bounds(cx, "floor-pool-tile");
            assert_eq!(
                composer.origin.y, pool_tile.origin.y,
                "pool must start beside the composer"
            );
            assert!(
                composer.right() < pool_tile.origin.x,
                "the active glass must stop before the pool"
            );
            let headers = ["threshing-floor-header", "floor-pool-header"];
            let fixed = headers.map(|id| bounds(cx, id));
            let card = bounds(cx, &first);
            let member = bounds(cx, "floor-seat-100");
            let wheel = |cx: &mut gpui::VisualTestContext, at| {
                cx.simulate_event(gpui::ScrollWheelEvent {
                    position: at,
                    delta: gpui::ScrollDelta::Lines(point(0., -4.)),
                    modifiers: Default::default(),
                    touch_phase: gpui::TouchPhase::Moved,
                });
                cx.run_until_parked();
            };
            wheel(cx, pool.center());
            assert!(
                bounds(cx, &first).origin.y < card.origin.y,
                "pool contents scroll"
            );
            assert_eq!(
                bounds(cx, "floor-seat-100"),
                member,
                "pool wheel moved the chart"
            );
            let pool_after = bounds(cx, &first);
            wheel(cx, chart.center());
            assert!(
                bounds(cx, "floor-seat-100").origin.y < member.origin.y,
                "chart contents scroll"
            );
            assert_eq!(bounds(cx, &first), pool_after, "chart wheel moved the pool");
            assert_eq!(
                bounds(cx, &first).size,
                card.size,
                "scrolling reshaped a card"
            );
            assert_eq!(bounds(cx, "threshing-floor-panel"), frame);
            assert_eq!(
                headers.map(|id| bounds(cx, id)),
                fixed,
                "a header scrolled away"
            );
        }
    }

    fn pool_member(
        ws: &Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
        name: &str,
    ) -> Entity<TerminalView> {
        let name = name.to_string();
        let leaf = cx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                let leaf = {
                    let _fork = crate::testsync::forks_and_locks();
                    make_pane_window_owned(
                        session::PaneRestore {
                            program: Some(("/bin/cat".into(), vec![])),
                            ..Default::default()
                        },
                        window,
                        cx,
                    )
                };
                leaf.update(cx, |v, cx| {
                    v.mode = pane::PaneMode::Codex;
                    v.fixture_set_pane_id(30 + ws.tabs.len() as u64);
                    cx.notify();
                });
                ws.tabs.push(Tab::new(Node::Leaf(leaf.clone()), Some(name)));
                cx.notify();
                leaf
            })
        });
        let cleanup = leaf.read_with(cx, |v, _| v.fixture_shutdown());
        cx.on_quit(cleanup);
        cx.run_until_parked();
        leaf
    }

    /// The tab index holding `leaf`.
    fn tab_holding(ws: &Workspace, leaf: &Entity<TerminalView>) -> usize {
        ws.tabs
            .iter()
            .position(|t| {
                let mut v = Vec::new();
                t.root.leaves(&mut v);
                v.contains(&leaf)
            })
            .unwrap()
    }

    /// A pane dropped on a tab, answered with a number and Enter, draws the
    /// line through the Floor's own save: both pool agents are seated into one
    /// org, the line is the one picked, and the Floor's own state is as it was.
    #[gpui::test]
    fn a_drop_answered_in_the_dialog_seats_both_agents_and_draws_the_line(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let lead = pool_member(&ws, cx, "Scout");
        let worker = pool_member(&ws, cx, "Builder");
        let kept_org = ws.read_with(cx, |ws, _| ws.floor_org);
        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                let to = tab_holding(ws, &worker);
                assert!(ws.offer_relate(lead.clone(), to, None, window, cx));
                for key in ["3", "enter"] {
                    let ks = gpui::Keystroke::parse(key).unwrap();
                    assert!(ws.relate_key(&ks, window, cx));
                }
                assert!(ws.relate.is_none(), "a drawn line closes the dialog");
            })
        });
        ws.read_with(cx, |ws, cx| {
            let a = lead.read(cx).seat.expect("the actor is seated");
            let t = worker.read(cx).seat.expect("the target is seated");
            let org = ws.floor_orgs.owner(a);
            assert!(org.is_some() && org == ws.floor_orgs.owner(t));
            assert_eq!(
                ws.chart.line(a, t).and_then(|l| l.rung.known()),
                Some(threshing_floor::Rung::Ask)
            );
            assert!(ws.chart.line(t, a).is_none(), "one direction only");
            assert_eq!(ws.floor_org, kept_org, "the Floor's open org is put back");
        });
    }

    /// A second drop between agents of the same place reuses the org the first
    /// made, by name, rather than minting one org per drop.
    #[gpui::test]
    fn drops_in_one_place_build_one_org(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let a = pool_member(&ws, cx, "One");
        let b = pool_member(&ws, cx, "Two");
        let c = pool_member(&ws, cx, "Three");
        ws.update(cx, |ws, cx| {
            let before = ws.floor_orgs.saved().len();
            ws.floor_relate(
                &a,
                std::slice::from_ref(&b),
                threshing_floor::Rung::Read,
                cx,
            )
            .unwrap();
            ws.floor_relate(&b, std::slice::from_ref(&c), threshing_floor::Rung::See, cx)
                .unwrap();
            assert_eq!(ws.floor_orgs.saved().len(), before + 1);
        });
    }

    /// Two agents already seated in different orgs are refused with the reason,
    /// and nothing is drawn; a shell pane is never offered the dialog at all.
    #[gpui::test]
    fn a_cross_org_drop_is_refused_and_a_shell_is_never_asked(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        let shell = pool_member(&ws, cx, "Plain shell");
        shell.update(cx, |v, cx| {
            v.mode = pane::PaneMode::Shell;
            cx.notify();
        });
        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                let lines = ws.chart.saved().len();
                ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
                let lead = ws
                    .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                    .unwrap();
                let worker = ws
                    .threshing_floor_seat_leaf(threshing_floor::SeatId(101), cx)
                    .unwrap();
                let refused = ws.floor_relate(
                    &lead,
                    std::slice::from_ref(&worker),
                    threshing_floor::Rung::Prompt,
                    cx,
                );
                assert_eq!(
                    refused,
                    Err(ws.lang.strings().entry.relate_split.to_string())
                );
                assert_eq!(ws.chart.saved().len(), lines);
                let to = tab_holding(ws, &worker);
                assert!(!ws.offer_relate(shell.clone(), to, None, window, cx));
                assert!(ws.relate.is_none());
            })
        });
    }

    /// The dialog is a card the size of what it says, inside the screen, with
    /// the house edge. Parker's first look found it the height of the window,
    /// its title pushed off the top and nothing marking where it ended.
    #[gpui::test]
    fn the_relate_dialog_is_a_card_that_fits_its_words(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        // Names as long as the ones on Parker's screen: a short name hid it.
        let lead = pool_member(
            &ws,
            cx,
            "T3 code inspired agent inbox workflow and the composer that files it",
        );
        let worker = pool_member(
            &ws,
            cx,
            "Get job application materials together for the remote listing",
        );
        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                let to = tab_holding(ws, &worker);
                assert!(ws.offer_relate(lead.clone(), to, None, window, cx));
            })
        });
        cx.run_until_parked();
        cx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        let page = cx.debug_bounds("relate-page").expect("the scrim");
        let card = cx.debug_bounds("relate-column").expect("the card");
        assert!(card.top() >= page.top() && card.bottom() <= page.bottom());
        assert!(
            card.size.height < page.size.height * 0.75,
            "the card is the height of its words, not of the window"
        );
    }

    /// An agent's row in the INBOX spine relates like a tab does: carried
    /// onto another agent's row and let go, it opens the dialog for exactly
    /// those two (Parker: "anything that has an agent in the left spine").
    #[gpui::test]
    fn an_inbox_row_dragged_onto_another_agents_row_asks_how_they_relate(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let lead = pool_member(&ws, cx, "Scout");
        let worker = pool_member(&ws, cx, "Builder");
        ws.update(cx, |ws, cx| {
            // The fixture opens the Floor; the gesture is made on the spine.
            ws.threshing_floor = false;
            ws.spine_in_scratch = true;
            ws.set_left_bar(true, cx);
            ws.set_spine_inbox(true, cx);
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear();
            });
        };
        draw(cx);
        draw(cx);
        // Fresh panes rest on SLEEP & QUIET, folded until opened.
        ws.update(cx, |ws, cx| {
            if !ws.inbox_store.borrow().is_open(inbox::Shelf::Quiet) {
                ws.inbox_store.borrow_mut().toggle_open(inbox::Shelf::Quiet);
                cx.notify();
            }
        });
        draw(cx);
        let row_of = |cx: &mut gpui::VisualTestContext, leaf: &Entity<TerminalView>| {
            let id = leaf.entity_id();
            ws.read_with(cx, |ws, _| {
                ws.inbox_bounds
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(e, _)| *e == id)
                    .map(|(_, b)| *b)
            })
            .expect("the agent has a row in the inbox")
        };
        let from = row_of(cx, &lead).center();
        let to = row_of(cx, &worker).center();
        let none = gpui::Modifiers::default();
        cx.simulate_mouse_down(from, gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(
            point(from.x + px(20.), from.y),
            gpui::MouseButton::Left,
            none,
        );
        cx.simulate_mouse_move(to, gpui::MouseButton::Left, none);
        draw(cx);
        cx.simulate_mouse_up(to, gpui::MouseButton::Left, none);
        draw(cx);
        ws.read_with(cx, |ws, _| {
            let r = ws.relate.as_ref().expect("the dialog is up");
            assert_eq!(r.actor.entity_id(), lead.entity_id());
            let targets: Vec<_> = r.targets.iter().map(|t| t.entity_id()).collect();
            assert_eq!(targets, vec![worker.entity_id()], "that agent, exactly");
            assert!(
                r.join.is_none(),
                "an inbox row is not a place to move a pane"
            );
        });
    }

    /// A line drawn in the dialog is the line the MCP server enforces: no
    /// shortcut of its own. Every grant here is made by the dialog's keys, and
    /// every answer is read through the server's own snapshot (`snapshot_of`,
    /// what a live request is answered from) and the window's own prompt gate
    /// (`ask_bridge`, where a live `prompt_agent` lands). Read lets the caller
    /// read and nothing more; only prompt lets it prompt; and an agent the
    /// caller has no line to stays out of its census.
    #[gpui::test]
    fn a_line_drawn_in_the_dialog_is_exactly_what_the_mcp_server_allows(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let lead = pool_member(&ws, cx, "Lead");
        let worker = pool_member(&ws, cx, "Worker");
        let stranger = pool_member(&ws, cx, "Stranger");
        ws.update(cx, |ws, _| ws.mcp.enabled = true);
        let lead_pane = lead.read_with(cx, |v, _| v.pane_id().unwrap());
        let worker_pid = worker.read_with(cx, |v, _| v.shell_pid().unwrap());
        let stranger_pid = stranger.read_with(cx, |v, _| v.shell_pid().unwrap());

        // Draw `from -> to` the way a person does: drop, a number, Enter.
        let relate = |from: &Entity<TerminalView>,
                      to: &Entity<TerminalView>,
                      key: &str,
                      cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                ws.update(cx, |ws, cx| {
                    let i = tab_holding(ws, to);
                    assert!(ws.offer_relate(from.clone(), i, None, window, cx));
                    for k in [key, "enter"] {
                        assert!(ws.relate_key(&gpui::Keystroke::parse(k).unwrap(), window, cx));
                    }
                    assert!(ws.relate.is_none(), "{key}: the line was not drawn");
                })
            });
        };
        // What the lead sees through the MCP server, as a live request would.
        let census = |cx: &mut gpui::VisualTestContext| -> Vec<(u64, String)> {
            let mut snap = ws.update(cx, crate::mcp_transport::snapshot_of);
            snap.caller = Some(mcp::Caller {
                session: "t".into(),
                pane: Some(lead_pane),
            });
            let line = serde_json::json!({ "id": 1, "method": "tools/call",
                "params": { "name": "list_panes", "arguments": {} } })
            .to_string();
            let reply: serde_json::Value =
                serde_json::from_str(&mcp::handle_line(&line, &snap, |_, _| vec![]).unwrap())
                    .unwrap();
            reply["result"]["structuredContent"]["panes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    (
                        p["pid"].as_u64().unwrap(),
                        p["reach"].as_str().unwrap_or_default().to_string(),
                    )
                })
                .collect()
        };
        // The window's prompt gate, as a live `prompt_agent` reaches it.
        let prompt = |target: u32, cx: &mut gpui::VisualTestContext| {
            ws.update(cx, |ws, cx| {
                ws.ask_bridge(
                    &mcp::AskCall::Prompt(mcp::PromptRequest {
                        caller_pane: lead_pane,
                        target,
                        brief: "check the build".into(),
                        key: None,
                        steer: false,
                    }),
                    cx,
                )
            })
        };
        let reach_of = |pid: u32, seen: &[(u64, String)]| {
            seen.iter()
                .find(|(p, _)| *p == u64::from(pid))
                .map(|(_, r)| r.clone())
        };

        // Nothing drawn: the lead cannot prompt the worker.
        assert!(matches!(prompt(worker_pid, cx), mcp::AskReply::Refused(_)));

        // READ, from the dialog: the worker is read, and still not prompted.
        relate(&lead, &worker, "2", cx);
        // The worker and the stranger are introduced too, so the stranger is
        // seated in the same org with no line from the lead.
        relate(&worker, &stranger, "1", cx);
        let seen = census(cx);
        assert_eq!(
            reach_of(worker_pid, &seen).as_deref(),
            Some("read"),
            "{seen:?}"
        );
        assert_eq!(
            reach_of(stranger_pid, &seen).as_deref(),
            Some("seen"),
            "an agent the lead has no line to is listed and nothing more: {seen:?}"
        );
        assert!(matches!(prompt(worker_pid, cx), mcp::AskReply::Refused(_)));
        assert!(matches!(
            prompt(stranger_pid, cx),
            mcp::AskReply::Refused(_)
        ));

        // PROMPT, from the dialog: now, and only now, the prompt is taken.
        relate(&lead, &worker, "4", cx);
        let seen = census(cx);
        assert_eq!(
            reach_of(worker_pid, &seen).as_deref(),
            Some("prompt"),
            "{seen:?}"
        );
        assert!(
            matches!(prompt(worker_pid, cx), mcp::AskReply::Prompt(_)),
            "a prompt line drawn in the dialog lets the lead prompt"
        );
        assert!(matches!(
            prompt(stranger_pid, cx),
            mcp::AskReply::Refused(_)
        ));
    }

    /// A draft somebody left half made on the Floor survives a drop.
    #[gpui::test]
    fn a_drop_leaves_the_floors_own_draft_alone(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let a = pool_member(&ws, cx, "One");
        let b = pool_member(&ws, cx, "Two");
        ws.update(cx, |ws, cx| {
            ws.threshing_floor_begin_relation(Some(threshing_floor::SeatId(100)), None, cx);
            ws.floor_relation.as_mut().unwrap().rung = Some(threshing_floor::Rung::See);
            ws.floor_relate(&a, std::slice::from_ref(&b), threshing_floor::Rung::Ask, cx)
                .unwrap();
            let draft = ws.floor_relation.as_ref().expect("the draft is kept");
            assert_eq!(
                draft.actor,
                Some(RelationMember::Seat(threshing_floor::SeatId(100)))
            );
            assert_eq!(draft.rung, Some(threshing_floor::Rung::See));
        });
    }
    #[gpui::test]
    fn pool_navigation_focuses_unseated_shell_sleeping_and_other_org_panes(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        let target = pool_member(&ws, cx, "Pool target");
        let id = target.entity_id().as_u64();
        for kind in ["agent", "shell", "asleep", "other-org"] {
            cx.update(|window, cx| {
                target.update(cx, |v, cx| {
                    v.mode = if kind == "shell" || kind == "asleep" {
                        pane::PaneMode::Shell
                    } else {
                        pane::PaneMode::Codex
                    };
                    v.agent_access = threshing_floor::AgentAccess::OffLimits;
                    v.rest.dormancy = if kind == "asleep" {
                        crate::agentrest::Dormancy::Asleep(crate::agentrest::Asleep {
                            since_ms: 1,
                            session: "s".into(),
                            wake_file: "/unused".into(),
                            model: None,
                            program: Some("CODEX".into()),
                        })
                    } else {
                        crate::agentrest::Dormancy::Awake
                    };
                    cx.notify();
                });
                ws.update(cx, |ws, cx| {
                    ws.active = 0;
                    ws.threshing_floor = true;
                    if kind == "other-org" {
                        ws.threshing_floor_query = EditBuffer::seeded("Pool target");
                        let seat = threshing_floor::SeatId(200);
                        target.update(cx, |v, cx| v.set_seat(Some(seat), cx));
                        ws.floor_orgs.assign(seat, other);
                    }
                    window.focus(&ws.focus_handle, cx);
                    cx.notify();
                });
            });
            cx.run_until_parked();
            let seat = target.read_with(cx, |v, _| v.seat);
            let owner = ws.read_with(cx, |ws, _| seat.and_then(|s| ws.floor_orgs.owner(s)));
            if kind == "asleep" {
                bounds(cx, &format!("floor-pool-state-{id}-asleep"));
            } else if kind == "shell" {
                assert!(cx
                    .debug_bounds(Box::leak(
                        format!("floor-pool-state-{id}-idle").into_boxed_str()
                    ))
                    .is_none());
            }
            let nav = format!("floor-go-pane-{id}");
            assert!(
                cx.debug_bounds(Box::leak(nav.clone().into_boxed_str()))
                    .is_some(),
                "{kind}: no navigation button; card={:?}",
                cx.debug_bounds(Box::leak(format!("floor-pane-{id}").into_boxed_str()))
            );
            click(cx, &nav);
            cx.update(|window, cx| {
                assert!(!ws.read(cx).threshing_floor, "{kind}: floor stayed open");
                assert_eq!(ws.read(cx).active, 2, "{kind}: wrong tab");
                assert!(
                    target.read(cx).focus_handle(cx).is_focused(window),
                    "{kind}: wrong focus"
                );
                assert_eq!(
                    target.read(cx).seat,
                    seat,
                    "{kind}: navigation seated the pane"
                );
                assert_eq!(seat.and_then(|s| ws.read(cx).floor_orgs.owner(s)), owner);
                assert!(target.read(cx).agent_access.is_off_limits());
                assert_eq!(
                    target.read(cx).rest.dormancy.asleep().is_some(),
                    kind == "asleep"
                );
            });
        }
    }

    #[gpui::test]
    fn pool_state_tracks_rest_and_keeps_unreadable_distinct_from_idle(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let target = pool_member(&ws, cx, "Unreadable");
        let id = target.entity_id().as_u64();
        bounds(cx, &format!("floor-pool-state-{id}-unknown"));
        cx.update(|_, cx| {
            target.update(cx, |v, cx| {
                v.rest.dormancy = crate::agentrest::Dormancy::Resting {
                    since: std::time::Instant::now(),
                };
                cx.notify();
            });
            ws.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        bounds(cx, &format!("floor-pool-state-{id}-resting"));
    }

    fn chart_wheel(cx: &mut gpui::VisualTestContext, at: Point<Pixels>, lines: f32) {
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: at,
            delta: gpui::ScrollDelta::Lines(point(0., lines)),
            modifiers: gpui::Modifiers {
                control: true,
                ..Default::default()
            },
            touch_phase: gpui::TouchPhase::Moved,
        });
        cx.run_until_parked();
    }

    fn close_point(actual: Point<Pixels>, expected: Point<Pixels>) {
        assert!(
            (f32::from(actual.x - expected.x)).abs() < 1.5,
            "{actual:?} != {expected:?}"
        );
        assert!(
            (f32::from(actual.y - expected.y)).abs() < 1.5,
            "{actual:?} != {expected:?}"
        );
    }

    /// A skin that draws words gets buttons as wide as the words: at the
    /// glyph's 26 pixels "remove" and "add" ran together over the percentage.
    #[gpui::test]
    fn the_zoom_buttons_hold_their_words_in_a_text_skin(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        for map in [false, true] {
            let square = bounds(cx, "floor-zoom-out").size.width;
            assert_eq!(square, px(26.), "an icon skin keeps its square");
            cx.update(|w, cx| {
                skin::select(cx, "terminimalist").unwrap();
                w.refresh();
                w.draw(cx).clear();
            });
            let out = bounds(cx, "floor-zoom-out");
            let zoom_in = bounds(cx, "floor-zoom-in");
            let reset = bounds(cx, "floor-view-reset");
            assert!(out.size.width > square, "{out:?}");
            assert!(zoom_in.size.width > square, "{zoom_in:?}");
            assert!(out.right() <= zoom_in.origin.x, "{out:?} {zoom_in:?}");
            assert!(zoom_in.right() <= reset.origin.x, "{zoom_in:?} {reset:?}");
            cx.update(|w, cx| {
                skin::select(cx, "default").unwrap();
                w.refresh();
                w.draw(cx).clear();
            });
            if !map {
                click(cx, "floor-system-map-toggle");
            }
        }
        assert!(ws.read_with(cx, |ws, _| ws.floor_map.is_some()));
    }

    #[test]
    fn chart_zoom_keeps_its_anchor_at_both_limits_and_reset_restores_the_view() {
        let mut view = FloorViewport::default();
        let anchor = point(px(100.), px(200.));
        view.zoom_at(anchor, 240.);
        assert_eq!(view.zoom, 2.);
        close_point(view.offset, point(px(-100.), px(-200.)));
        for delta in [480., 480., -480., -480., -480.] {
            view.zoom_at(anchor, delta);
            close_point((anchor - view.offset) * (1. / view.zoom), anchor);
            assert!((0.2..=2.5).contains(&view.zoom));
        }
        // 20 %, so the System Map can hold every org on one screen.
        assert_eq!(view.zoom, 0.2);
        let before = view.offset;
        view.zoom_at(anchor, f32::NAN);
        assert_eq!(view.offset, before);
        view.reset();
        assert_eq!(view.zoom, 1.);
        assert_eq!(view.offset, point(px(0.), px(0.)));
        assert!(view.bounds.get().is_none(), "unmeasured bounds stay absent");
    }

    #[gpui::test]
    fn ctrl_wheel_anchors_chart_geometry_without_resizing_the_pool_or_controls(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let pool = pool_member(&ws, cx, "Available");
        ws.update(cx, |ws, cx| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::Read,
            );
            cx.notify();
        });
        cx.run_until_parked();
        let fixed_ids = [
            "floor-relationship-composer",
            "floor-pool-tile",
            "threshing-floor-header",
            "threshing-floor-search",
        ];
        let fixed = fixed_ids.map(|id| bounds(cx, id));
        let pool_id = format!("floor-pane-{}", pool.entity_id().as_u64());
        let pool_card = bounds(cx, &pool_id);
        let outer_scale = cx.read(|cx| theme::outer_choice(cx).grade.scale);
        let ids = ["floor-seat-100", "floor-connect-100", "floor-line-100-101"];
        let before = ids.map(|id| bounds(cx, id));
        let anchor = before[0].center();
        chart_wheel(cx, anchor, 3.);
        let zoom = ws.read_with(cx, |ws, _| ws.floor_view.zoom);
        assert!(zoom > 1.);
        for (id, prior) in ids.into_iter().zip(before) {
            let after = bounds(cx, id);
            close_point(after.origin, anchor + (prior.origin - anchor) * zoom);
            assert!(
                (f32::from(after.size.width - prior.size.width * zoom)).abs() < 1.5,
                "{id} did not scale with its hit region"
            );
        }
        assert_eq!(fixed_ids.map(|id| bounds(cx, id)), fixed);
        assert_eq!(bounds(cx, &pool_id), pool_card);
        assert_eq!(
            cx.read(|cx| theme::outer_choice(cx).grade.scale),
            outer_scale
        );
        let pool_at = bounds(cx, "threshing-floor-pool").center();
        chart_wheel(cx, pool_at, 3.);
        assert_eq!(ws.read_with(cx, |ws, _| ws.floor_view.zoom), zoom);
        assert_eq!(
            cx.read(|cx| theme::outer_choice(cx).grade.scale),
            outer_scale
        );
        click(cx, "floor-view-reset");
        assert_eq!(bounds(cx, "floor-seat-100"), before[0]);
    }

    #[gpui::test]
    fn dragging_the_empty_surface_moves_every_card_and_stops_on_release_or_escape(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let viewport = bounds(cx, "threshing-floor-chart");
        let start = viewport.bottom_right() - point(px(24.), px(24.));
        let ids = ["floor-seat-100", "floor-seat-101", "floor-connect-100"];
        let before = ids.map(|id| bounds(cx, id));
        assert!(!before[0].contains(&start) && !before[1].contains(&start));
        let pool_before = bounds(cx, "floor-pool-tile");
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        assert!(ws.read_with(cx, |ws, _| ws.floor_view.drag.is_some()));
        let delta = point(px(48.), px(-24.));
        cx.simulate_mouse_move(start + delta, MouseButton::Left, Default::default());
        cx.run_until_parked();
        for (id, prior) in ids.into_iter().zip(before) {
            let after = bounds(cx, id);
            close_point(after.origin, prior.origin + delta);
            assert_eq!(after.size, prior.size);
        }
        assert_eq!(bounds(cx, "floor-pool-tile"), pool_before);
        assert!(!cx.update(|_, cx| cx.has_active_drag()));
        cx.simulate_mouse_up(start + delta, MouseButton::Left, Default::default());
        assert!(ws.read_with(cx, |ws, _| ws.floor_view.drag.is_none()));
        let card_at = bounds(cx, "floor-seat-100").center();
        cx.simulate_mouse_down(card_at, MouseButton::Left, Default::default());
        assert!(
            ws.read_with(cx, |ws, _| ws.floor_view.drag.is_none()),
            "a card press began a surface pan"
        );
        cx.simulate_mouse_up(card_at, MouseButton::Left, Default::default());
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.threshing_floor_pick, Some(threshing_floor::SeatId(100)));
            assert!(ws.floor_view.drag.is_none());
        });
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_keystrokes("escape");
        assert!(ws.read_with(cx, |ws, _| ws.threshing_floor
            && ws.floor_view.drag.is_none()));
        cx.simulate_mouse_up(start, MouseButton::Left, Default::default());
    }

    #[gpui::test]
    fn transformed_cards_still_accept_tethers_and_transformed_labels_still_edit(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(101),
                threshing_floor::Rung::Read,
            );
            cx.notify();
        });
        cx.run_until_parked();
        let anchor = bounds(cx, "floor-seat-100").center();
        chart_wheel(cx, anchor, -3.);
        let viewport = bounds(cx, "threshing-floor-chart");
        let start = viewport.bottom_right() - point(px(12.), px(12.));
        let end = start + point(px(-18.), px(-12.));
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        let actor = bounds(cx, "floor-seat-100");
        let target = bounds(cx, "floor-seat-101");
        let offset = ws.read_with(cx, |ws, _| ws.floor_view.offset);
        let alt = gpui::Modifiers {
            alt: true,
            ..Default::default()
        };
        cx.simulate_mouse_down(actor.center(), MouseButton::Left, alt);
        cx.simulate_mouse_move(
            actor.center() + point(px(10.), px(5.)),
            MouseButton::Left,
            alt,
        );
        cx.simulate_mouse_move(target.center(), MouseButton::Left, alt);
        cx.run_until_parked();
        assert!(cx.debug_bounds("floor-connection-tether").is_some());
        assert_eq!(bounds(cx, "floor-seat-100"), actor);
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.floor_view.offset, offset);
            assert!(ws.floor_view.drag.is_none());
        });
        cx.simulate_mouse_up(target.center(), MouseButton::Left, alt);
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            let draft = ws
                .floor_relation
                .as_ref()
                .expect("drop must open the builder");
            assert_eq!(
                draft.actor,
                Some(RelationMember::Seat(threshing_floor::SeatId(100)))
            );
            assert_eq!(
                draft.targets,
                vec![Some(RelationMember::Seat(threshing_floor::SeatId(101)))]
            );
        });
        click(cx, "floor-rel-cancel");
        click(cx, "floor-line-100-101");
        ws.read_with(cx, |ws, _| {
            assert_eq!(
                ws.floor_relation.as_ref().unwrap().editing,
                Some((threshing_floor::SeatId(100), threshing_floor::SeatId(101)))
            );
            assert_eq!(ws.floor_view.offset, offset);
        });
    }

    #[gpui::test]
    fn menu_clarity_floor_targets_have_room_at_six_hundred_pixels(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        cx.simulate_resize(size(px(600.), px(950.)));
        for skin_id in ["default", "terminimalist"] {
            cx.update(|w, cx| {
                skin::select(cx, skin_id).unwrap();
                w.refresh();
            });
            cx.run_until_parked();
            let form = bounds(cx, "floor-relationship-composer");
            let verb = bounds(cx, "floor-rel-verb");
            let target = bounds(cx, "floor-rel-to");
            assert!(
                target.size.width >= px(95.) && target.top() >= verb.bottom(),
                "{skin_id}: {target:?} beside {verb:?}"
            );
            assert!(target.right() <= form.right() && target.bottom() < form.bottom());
            click(cx, "floor-rel-to");
            assert!(ws.read_with(cx, |ws, _| ws
                .floor_relation
                .as_ref()
                .unwrap()
                .targets
                .last()
                == Some(&None)));
            click(cx, "floor-rel-cancel");
        }
    }

    #[gpui::test]
    fn narrow_composer_keeps_add_target_visible_after_several_selections(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let a = pool_member(&ws, cx, "One");
        let b = pool_member(&ws, cx, "Two");
        ws.update(cx, |ws, cx| {
            ws.threshing_floor_begin_relation(Some(threshing_floor::SeatId(100)), None, cx);
            ws.threshing_floor_choose_member(
                RelationMember::Seat(threshing_floor::SeatId(101)),
                cx,
            );
            ws.threshing_floor_choose_member(RelationMember::Pool(a.downgrade()), cx);
            ws.threshing_floor_choose_member(RelationMember::Pool(b.downgrade()), cx);
        });
        cx.simulate_resize(size(px(900.), px(560.)));
        cx.run_until_parked();
        let composer = bounds(cx, "floor-relationship-composer");
        let add = bounds(cx, "floor-rel-to");
        assert!(composer.contains(&add.origin) && composer.contains(&add.bottom_right()));
        assert!(add.origin.x >= bounds(cx, "floor-targets-strip").right());
        assert!(composer.right() < bounds(cx, "floor-pool-tile").origin.x);
        click(cx, "floor-rel-to");
        ws.read_with(cx, |ws, _| {
            let draft = ws.floor_relation.as_ref().unwrap();
            assert_eq!(draft.targets.iter().flatten().count(), 3);
            assert_eq!(draft.targets.len(), 4);
            assert_eq!(draft.targets.last(), Some(&None));
            assert!(matches!(draft.choosing, Some(RelationEnd::To)));
        });
        click(cx, "floor-rel-cancel");
        assert!(a.read_with(cx, |v, _| v.seat.is_none()));
        assert!(b.read_with(cx, |v, _| v.seat.is_none()));
    }

    #[gpui::test]
    fn each_add_target_press_creates_a_visible_slot_even_after_the_strip_overflows(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        ws.update(cx, |ws, cx| {
            ws.threshing_floor_begin_relation(
                Some(threshing_floor::SeatId(100)),
                Some(threshing_floor::SeatId(101)),
                cx,
            );
        });
        cx.simulate_resize(size(px(900.), px(560.)));
        cx.run_until_parked();
        for slot in 1..=8 {
            click(cx, "floor-rel-to");
            ws.read_with(cx, |ws, _| {
                assert_eq!(
                    ws.floor_relation.as_ref().unwrap().targets.len(),
                    slot + 1,
                    "pressing plus must create a slot before any card is chosen"
                );
            });
            let card = bounds(cx, &format!("floor-target-slot-{slot}"));
            let rail = bounds(cx, "floor-targets-strip");
            let visible = card.intersect(&rail);
            assert!(visible.size.width >= card.size.width.min(rail.size.width) - px(1.));
            assert!(visible.size.height >= px(77.));
        }
        click(cx, "floor-rel-cancel");
        assert!(ws.read_with(cx, |ws, _| ws.chart.saved().is_empty()));
    }

    #[gpui::test]
    fn empty_target_slots_fill_in_place_and_removal_keeps_the_selected_slot_correct(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let first = pool_member(&ws, cx, "First");
        let second = pool_member(&ws, cx, "Second");
        let first_id = format!("floor-pane-{}", first.entity_id().as_u64());
        let second_id = format!("floor-pane-{}", second.entity_id().as_u64());
        cx.simulate_resize(size(px(2000.), px(1000.)));
        ws.update(cx, |ws, cx| {
            ws.threshing_floor_begin_relation(
                Some(threshing_floor::SeatId(100)),
                Some(threshing_floor::SeatId(101)),
                cx,
            );
        });
        cx.run_until_parked();
        click(cx, "floor-rel-verb");
        click(cx, "floor-rung-Read");
        assert!(ws.read_with(cx, |ws, cx| ws
            .threshing_floor_prepare_relation(cx)
            .is_some()));
        click(cx, "floor-rel-to");
        click(cx, "floor-rel-to");
        click(cx, "floor-target-slot-1");
        ws.read_with(cx, |ws, cx| {
            assert_eq!(ws.floor_relation.as_ref().unwrap().target_slot, Some(1));
            assert!(ws.threshing_floor_prepare_relation(cx).is_none());
        });
        drag(cx, &first_id, "floor-target-slot-1");
        ws.read_with(cx, |ws, _| {
            assert_eq!(
                ws.floor_relation.as_ref().unwrap().targets,
                vec![
                    Some(RelationMember::Seat(threshing_floor::SeatId(101))),
                    Some(RelationMember::Pool(first.downgrade())),
                    None,
                ]
            );
        });
        click(cx, "floor-rel-to");
        click(cx, "floor-target-remove-0");
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.floor_relation.as_ref().unwrap().target_slot, Some(2));
        });
        click(cx, &second_id);
        click(cx, "floor-seat-100");
        click(cx, &first_id);
        ws.read_with(cx, |ws, cx| {
            assert_eq!(
                ws.floor_relation.as_ref().unwrap().targets,
                vec![
                    Some(RelationMember::Pool(first.downgrade())),
                    None,
                    Some(RelationMember::Pool(second.downgrade())),
                ],
                "duplicates and the actor must leave the selected slot empty"
            );
            assert!(ws.threshing_floor_prepare_relation(cx).is_none());
            assert!(first.read(cx).seat.is_none() && second.read(cx).seat.is_none());
            assert!(ws.chart.saved().is_empty());
        });
        click(cx, "floor-target-slot-1");
        click(cx, "floor-seat-101");
        click(cx, "floor-rel-to");
        assert!(ws.read_with(cx, |ws, cx| ws
            .threshing_floor_prepare_relation(cx)
            .is_none()));
        click(cx, "floor-target-remove-3");
        assert!(ws.read_with(cx, |ws, cx| ws
            .threshing_floor_prepare_relation(cx)
            .is_some()));
        click(cx, "floor-rel-save");
        ws.read_with(cx, |ws, cx| {
            assert!(ws.floor_relation.is_none());
            assert_eq!(ws.chart.saved().len(), 3);
            assert!(first.read(cx).seat.is_some() && second.read(cx).seat.is_some());
        });
    }

    #[gpui::test]
    fn composer_is_reserved_and_filter_stays_editable_while_choosing(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let ids = [
            "floor-relationship-composer",
            "threshing-floor-chart",
            "floor-pool-tile",
        ];
        let before = ids.map(|id| bounds(cx, id));
        click(cx, "floor-connect-100");
        assert_eq!(
            ids.map(|id| bounds(cx, id)),
            before,
            "opening the draft moved the page"
        );
        cx.simulate_keystrokes("w o r k e r");
        cx.run_until_parked();
        click(cx, "floor-seat-101");
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.threshing_floor_query.text(), "worker");
            let e = ws.floor_relation.as_ref().unwrap();
            assert_eq!(
                e.actor,
                Some(RelationMember::Seat(threshing_floor::SeatId(100)))
            );
            assert_eq!(
                e.targets,
                vec![Some(RelationMember::Seat(threshing_floor::SeatId(101)))]
            );
        });
        click(cx, "floor-rel-cancel");
        assert_eq!(
            ids.map(|id| bounds(cx, id)),
            before,
            "cancelling moved the page"
        );
        assert_eq!(
            ws.read_with(cx, |ws, _| ws.threshing_floor_query.text()),
            "worker"
        );
    }

    #[gpui::test]
    fn whole_card_drop_builds_a_relationship_without_moving_membership(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let chart = bounds(cx, "threshing-floor-chart");
        // The child is carried onto the parent: the card dropped ON is the actor.
        drag(cx, "floor-seat-101", "floor-seat-100");
        ws.read_with(cx, |ws, _| {
            let e = ws
                .floor_relation
                .as_ref()
                .expect("body drop must open the builder");
            assert_eq!(
                e.actor,
                Some(RelationMember::Seat(threshing_floor::SeatId(100))),
                "the card dropped ON is the parent"
            );
            assert_eq!(
                e.targets,
                vec![Some(RelationMember::Seat(threshing_floor::SeatId(101)))],
                "the carried card is the child"
            );
            assert!(ws.chart.saved().is_empty());
            assert_eq!(
                ws.floor_orgs.owner(threshing_floor::SeatId(101)),
                ws.floor_org
            );
        });
        assert_eq!(bounds(cx, "threshing-floor-chart"), chart);
    }

    #[gpui::test]
    fn alt_drag_draws_a_tether_and_never_uses_a_membership_destination(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let source = bounds(cx, "floor-seat-100");
        let alt = gpui::Modifiers {
            alt: true,
            ..Default::default()
        };
        cx.simulate_mouse_down(source.center(), MouseButton::Left, alt);
        cx.simulate_mouse_move(
            source.center() + point(px(10.), px(10.)),
            MouseButton::Left,
            alt,
        );
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("floor-connection-tether").is_some(),
            "Alt drag still drew a card preview"
        );
        assert_eq!(bounds(cx, "floor-seat-100"), source);
        let end = bounds(cx, "floor-seat-101").center();
        cx.simulate_mouse_move(end, MouseButton::Left, alt);
        cx.simulate_mouse_up(end, MouseButton::Left, alt);
        cx.run_until_parked();
        assert!(ws.read_with(cx, |ws, _| ws.floor_relation.is_some()));
        click(cx, "floor-rel-cancel");
        cx.simulate_mouse_down(source.center(), MouseButton::Left, alt);
        cx.simulate_mouse_move(
            source.center() + point(px(10.), px(10.)),
            MouseButton::Left,
            alt,
        );
        cx.run_until_parked();
        let end = bounds(cx, "threshing-floor-pool").center();
        cx.simulate_mouse_move(end, MouseButton::Left, alt);
        cx.simulate_mouse_up(end, MouseButton::Left, alt);
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            assert_eq!(
                ws.floor_orgs.owner(threshing_floor::SeatId(100)),
                ws.floor_org,
                "Alt drag removed membership"
            );
            assert!(ws.floor_relation.is_none());
            assert!(ws.chart.saved().is_empty());
        });
    }

    #[gpui::test]
    fn pool_members_are_staged_then_saved_with_every_relationship(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let first = pool_member(&ws, cx, "Pool one");
        let second = pool_member(&ws, cx, "Pool two");
        let first_id = format!("floor-pane-{}", first.entity_id().as_u64());
        let second_id = format!("floor-pane-{}", second.entity_id().as_u64());
        click(cx, "floor-connect-100");
        click(cx, "floor-seat-101");
        drag(cx, &first_id, "floor-seat-101");
        click(cx, &second_id);
        ws.read_with(cx, |ws, cx| {
            assert_eq!(ws.floor_relation.as_ref().unwrap().targets.len(), 3);
            assert_eq!(
                ws.floor_relation.as_ref().unwrap().actor,
                Some(RelationMember::Seat(threshing_floor::SeatId(100))),
                "pool drop replaced the selected actor"
            );
            assert!(
                first.read(cx).seat.is_none() && second.read(cx).seat.is_none(),
                "draft seated a pool pane"
            );
            assert!(ws.chart.saved().is_empty());
        });
        click(cx, "floor-rel-verb");
        click(cx, "floor-rung-Read");
        click(cx, "floor-rel-save");
        ws.read_with(cx, |ws, cx| {
            assert!(ws.floor_relation.is_none());
            assert_eq!(ws.chart.saved().len(), 3);
            for leaf in [&first, &second] {
                let seat = leaf
                    .read(cx)
                    .seat
                    .expect("Submit must seat the pool member");
                assert_eq!(ws.floor_orgs.owner(seat), ws.floor_org);
                assert_eq!(
                    ws.chart
                        .line(threshing_floor::SeatId(100), seat)
                        .unwrap()
                        .rung
                        .known(),
                    Some(threshing_floor::Rung::Read)
                );
                assert!(ws.chart.line(seat, threshing_floor::SeatId(100)).is_none());
            }
            let state = ws.build_state(cx);
            let saved: StateFile = toml::from_str(&toml::to_string(&state).unwrap()).unwrap();
            assert_eq!(saved.lines.len(), 3);
            let orgs = threshing_floor::Orgs::restore(saved.floor_orgs, &[]);
            assert_eq!(orgs.owner(first.read(cx).seat.unwrap()), ws.floor_org);
        });
    }

    #[gpui::test]
    fn cancelling_or_losing_a_target_never_commits_staged_members(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let pool = pool_member(&ws, cx, "Candidate");
        let id = format!("floor-pane-{}", pool.entity_id().as_u64());
        click(cx, "floor-connect-100");
        click(cx, &id);
        click(cx, "floor-rel-cancel");
        assert!(pool.read_with(cx, |v, _| v.seat.is_none()));
        ws.update(cx, |ws, cx| {
            ws.threshing_floor_begin_relation(
                Some(threshing_floor::SeatId(100)),
                Some(threshing_floor::SeatId(101)),
                cx,
            );
            ws.threshing_floor_choose_member(RelationMember::Pool(pool.downgrade()), cx);
            ws.floor_relation.as_mut().unwrap().rung = Some(threshing_floor::Rung::Prompt);
            ws.tabs.remove(1);
            ws.threshing_floor_save_relation(cx);
            assert!(ws.chart.saved().is_empty());
            assert!(pool.read(cx).seat.is_none());
            assert!(ws.floor_relation.as_ref().unwrap().error.is_some());
        });
    }

    #[gpui::test]
    fn malformed_pool_duplicates_and_new_membership_reject_the_entire_batch(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        let pool = pool_member(&ws, cx, "Candidate");
        ws.update(cx, |ws, cx| {
            ws.floor_relation = Some(RelationEditor {
                actor: Some(RelationMember::Pool(pool.downgrade())),
                targets: vec![Some(RelationMember::Pool(pool.downgrade()))],
                rung: Some(threshing_floor::Rung::Read),
                ..Default::default()
            });
            assert!(
                ws.threshing_floor_prepare_relation(cx).is_none(),
                "one pool pane became two tentative seats"
            );
            ws.floor_relation = Some(RelationEditor {
                actor: Some(RelationMember::Seat(threshing_floor::SeatId(100))),
                targets: vec![
                    Some(RelationMember::Pool(pool.downgrade())),
                    Some(RelationMember::Pool(pool.downgrade())),
                ],
                rung: Some(threshing_floor::Rung::Read),
                ..Default::default()
            });
            assert!(ws.threshing_floor_prepare_relation(cx).is_none());
            ws.floor_relation.as_mut().unwrap().targets.truncate(1);
            let seat = threshing_floor::SeatId(500);
            pool.update(cx, |v, cx| v.set_seat(Some(seat), cx));
            ws.floor_orgs.assign(seat, other);
            ws.threshing_floor_save_relation(cx);
            assert_eq!(ws.floor_orgs.owner(seat), Some(other));
            assert!(ws.chart.saved().is_empty());
            let mut records = ws.floor_orgs.saved().to_vec();
            records
                .iter_mut()
                .find(|org| Some(org.id) == ws.floor_org)
                .unwrap()
                .seats
                .push(seat);
            ws.floor_orgs = threshing_floor::Orgs::restore(Some(records), &[]);
            assert!(ws.floor_orgs.owner(seat).is_none());
            assert!(ws.threshing_floor_member(&pool, cx).is_none());
            ws.threshing_floor_save_relation(cx);
            assert_eq!(
                ws.floor_orgs
                    .saved()
                    .iter()
                    .filter(|org| org.seats.contains(&seat))
                    .count(),
                2
            );
            assert!(ws.chart.saved().is_empty());
        });
    }

    fn name() -> threshing_floor::PaneName {
        threshing_floor::PaneName::new(
            &["Terminal Delight".into(), "MCP wiring".into()],
            "Fix permissions",
        )
    }

    #[test]
    fn fuzzy_words_find_project_tab_and_pane_in_any_word_order() {
        for query in [
            "",
            "  ",
            "trmdlt",
            "mcp",
            "fxprm",
            "prm mcp delight",
            "MCP FIX",
        ] {
            assert!(
                pane_search_score("Terminal Delight", &name(), query).is_some(),
                "{query}"
            );
        }
        assert!(pane_search_score("Terminal Delight", &name(), "zebra").is_none());
        assert!(pane_search_score("Terminal Delight", &name(), "mcp zebra").is_none());
    }

    #[test]
    fn colons_keep_fuzzy_matches_in_the_requested_field() {
        for query in [
            "trmdlt:mcp:fxprm",
            ":mcp:",
            "::prm",
            "term::",
            "::",
            " : : ",
        ] {
            assert!(
                pane_search_score("Terminal Delight", &name(), query).is_some(),
                "{query}"
            );
        }
        for query in ["mcp::", "term:permissions:", "::mcp", ":::"] {
            assert!(
                pane_search_score("Terminal Delight", &name(), query).is_none(),
                "{query}"
            );
        }
        let repeated = threshing_floor::PaneName::new(&["same".into()], "same");
        assert!(pane_search_score("", &repeated, ":same:same").is_some());
        let unicode = threshing_floor::PaneName::new(&["ÜBER".into()], "修复权限");
        assert!(pane_search_score("", &unicode, ":über:修权").is_some());
    }

    #[test]
    fn age_keeps_unmeasured_and_future_timestamps_distinct_from_zero() {
        assert_eq!(session_age(None, 1000), None);
        assert_eq!(session_age(Some(1001), 1000), None);
        assert_eq!(session_age(Some(1000), 1000).as_deref(), Some("0s"));
        for (secs, expected) in [
            (59, "59s"),
            (60, "1m"),
            (3599, "59m"),
            (3660, "1h 1m"),
            (90000, "1d 1h"),
        ] {
            assert_eq!(session_age(Some(0), secs * 1000).as_deref(), Some(expected));
        }
    }

    fn seat_xy(col: usize, row: usize) -> (f32, f32) {
        (
            PAD + col as f32 * (SEAT_W + COL_GAP),
            PAD + row as f32 * (SEAT_H + ROW_GAP),
        )
    }

    /// The reported picture: one seat above another, a line each way. Both
    /// directions lie on one vertical line, meet at its middle, and end at the
    /// seat they reach, whichever was drawn first.
    #[test]
    fn a_two_way_line_is_one_line_with_an_arrow_at_each_end() {
        let (upper, lower) = (seat_xy(0, 0), seat_xy(0, 1));
        let route = |from, to| line_route(from, to, true, SEAT_W, SEAT_H, COL_GAP, ROW_GAP);
        let (down, up) = (route(upper, lower), route(lower, upper));
        let x = upper.0 + SEAT_W / 2.;
        for p in down.points.iter().chain(&up.points) {
            assert!((p.0 - x).abs() < 0.01, "off the one line: {p:?}");
        }
        assert_eq!(down.points[0], up.points[0], "the halves meet");
        assert_eq!(*down.points.last().unwrap(), (x, lower.1));
        assert_eq!(*up.points.last().unwrap(), (x, upper.1 + SEAT_H));
        assert_eq!(arrival_arrow(&down.points), "\u{2193}");
        assert_eq!(arrival_arrow(&up.points), "\u{2191}");
        assert_eq!(down.beside, (1., 0.));
        assert_eq!(up.beside, (-1., 0.), "the labels stand either side");
    }

    /// Seats in different columns and along a row take the same shared route,
    /// with the labels above and below the stretch they sit on.
    #[test]
    fn a_two_way_line_shares_one_route_wherever_its_seats_stand() {
        for (a, b) in [
            (seat_xy(0, 0), seat_xy(2, 1)),
            (seat_xy(0, 0), seat_xy(1, 0)),
            (seat_xy(1, 0), seat_xy(0, 3)),
        ] {
            let route = |from, to| line_route(from, to, true, SEAT_W, SEAT_H, COL_GAP, ROW_GAP);
            let (there, back) = (route(a, b), route(b, a));
            assert_eq!(there.points[0], back.points[0], "{a:?} {b:?}");
            assert_eq!(there.label_at, back.label_at);
            assert_eq!(there.beside.1, -back.beside.1);
            assert_ne!(there.beside.1, 0., "above and below");
            let length = |p: &[(f32, f32)]| {
                p.windows(2)
                    .map(|s| (s[1].0 - s[0].0).abs() + (s[1].1 - s[0].1).abs())
                    .sum::<f32>()
            };
            assert!((length(&there.points) - length(&back.points)).abs() < 0.01);
        }
    }

    /// A skin of words asks for the target in words, and only while there is none.
    #[test]
    fn the_add_target_button_reads_as_part_of_the_sentence() {
        assert_eq!(
            add_target_face(true, true, "Choose target").0,
            "Choose target"
        );
        assert_eq!(add_target_face(true, false, "Choose target").0, "+");
        assert_eq!(add_target_face(false, true, "Choose target"), ("+", 20.));
        assert_eq!(add_target_face(false, false, "Choose target"), ("+", 20.));
    }

    /// Reversing a line follows the same path, with its label in the same place.
    #[test]
    fn reversing_a_one_way_line_keeps_its_route_and_label() {
        let a = seat_xy(0, 0);
        for b in [seat_xy(1, 0), seat_xy(0, 1), seat_xy(1, 1), seat_xy(0, 3)] {
            let there = line_route(a, b, false, SEAT_W, SEAT_H, COL_GAP, ROW_GAP);
            let back = line_route(b, a, false, SEAT_W, SEAT_H, COL_GAP, ROW_GAP);
            let (points, label_at) = wire_route(a, b, SEAT_W, SEAT_H, COL_GAP, ROW_GAP);
            assert_eq!(there.points, points);
            assert_eq!(there.label_at, label_at);
            assert_eq!(
                back.points,
                there.points.iter().rev().copied().collect::<Vec<_>>()
            );
            assert_eq!(back.label_at, there.label_at);
            assert_eq!(there.beside, (0., 0.));
            assert_eq!(back.beside, (0., 0.));
        }
    }

    /// Room opens at each boundary a two-way line crosses, and only there.
    #[test]
    fn two_way_room_opens_only_the_gaps_it_crosses() {
        assert_eq!(two_way_row_room(4, &[], 10.), [0., 0., 0., 0.]);
        assert_eq!(two_way_row_room(4, &[(1, 2)], 10.), [0., 0., 10., 10.]);
        assert_eq!(two_way_row_room(4, &[(3, 1)], 10.), [0., 0., 10., 20.]);
        assert_eq!(two_way_row_room(2, &[(0, 0)], 10.), [0., 0.]);
        assert_eq!(two_way_row_room(0, &[], 10.), [0.]);
    }

    #[gpui::test]
    fn direction_control_cycles_the_saved_pair_without_opening_the_editor(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let (a, b) = (threshing_floor::SeatId(100), threshing_floor::SeatId(101));
        ws.update(cx, |ws, cx| {
            ws.chart.draw(a, b, threshing_floor::Rung::Ask);
            ws.asks.open(
                threshing_floor::AskId(900),
                pending_copy(ws, cx, threshing_floor::CopyStage::Running),
            );
            cx.notify();
        });
        cx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        let original_cards = (bounds(cx, "floor-seat-100"), bounds(cx, "floor-seat-101"));
        let original_arrow = bounds(cx, "floor-direction-100-101").center();
        for (selector, expected) in [
            ("floor-direction-100-101", (false, true)),
            ("floor-direction-101-100", (true, true)),
            ("floor-direction-100-101", (true, false)),
        ] {
            click(cx, selector);
            ws.read_with(cx, |ws, _| {
                assert_eq!(
                    (ws.chart.line(a, b).is_some(), ws.chart.line(b, a).is_some()),
                    expected
                );
                assert!(
                    ws.floor_relation.is_none(),
                    "arrow opened the permission editor"
                );
                assert!(
                    ws.asks.get(threshing_floor::AskId(900)).is_none(),
                    "revoked work survived"
                );
            });
            cx.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear();
            });
            assert_eq!(
                (bounds(cx, "floor-seat-100"), bounds(cx, "floor-seat-101")),
                original_cards
            );
            let next_arrow = if expected == (false, true) {
                "floor-direction-101-100"
            } else {
                "floor-direction-100-101"
            };
            assert_eq!(bounds(cx, next_arrow).center(), original_arrow);
            if expected == (true, true) {
                assert!(cx.debug_bounds("floor-line-100-101").is_some());
                assert!(
                    cx.debug_bounds("floor-line-101-100").is_none(),
                    "equal grants need only one label"
                );
            }
        }
        click(cx, "floor-line-100-101");
        ws.read_with(cx, |ws, _| {
            assert_eq!(
                ws.floor_relation.as_ref().and_then(|e| e.editing),
                Some((a, b))
            )
        });
    }

    /// Drawn: the lower seat moves down for a two-way line, the two labels do
    /// not touch, and each one still opens its own direction.
    #[gpui::test]
    fn unequal_directions_keep_their_own_permission_labels(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let draw = |ws: &gpui::Entity<Workspace>, cx: &mut gpui::VisualTestContext, a, b| {
            ws.update(cx, |ws, cx| {
                ws.chart.draw(
                    threshing_floor::SeatId(a),
                    threshing_floor::SeatId(b),
                    if a < b {
                        threshing_floor::Rung::Prompt
                    } else {
                        threshing_floor::Rung::Read
                    },
                );
                cx.notify();
            });
            cx.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear();
            });
        };
        draw(&ws, cx, 100, 101);
        let one_way = bounds(cx, "floor-seat-101").origin.y - bounds(cx, "floor-seat-100").origin.y;
        draw(&ws, cx, 101, 100);
        let two_way = bounds(cx, "floor-seat-101").origin.y - bounds(cx, "floor-seat-100").origin.y;
        assert!(two_way > one_way, "{two_way:?} against {one_way:?}");
        let (there, back) = (
            bounds(cx, "floor-line-100-101"),
            bounds(cx, "floor-line-101-100"),
        );
        assert!(
            back.right() <= there.origin.x,
            "the labels stand apart: {back:?} {there:?}"
        );
        click(cx, "floor-line-101-100");
        ws.read_with(cx, |ws, _| {
            let editing = ws.floor_relation.as_ref().and_then(|e| e.editing);
            assert_eq!(
                editing,
                Some((threshing_floor::SeatId(101), threshing_floor::SeatId(100)))
            );
        });
    }

    #[test]
    fn an_adjacent_card_below_draws_one_straight_on_canvas_line() {
        // The reported bug: claude-warrom stacked over astra-warroom, same
        // column, one row apart. The line must be the straight next-row
        // connector, never the multi-row gutter dogleg that ran off the left
        // edge through column 0.
        let (pts, label) = wire_route(
            seat_xy(0, 0),
            seat_xy(0, 1),
            SEAT_W,
            SEAT_H,
            COL_GAP,
            ROW_GAP,
        );
        // The next-row path is the 4-point shape; the gutter path has 6.
        assert_eq!(
            pts.len(),
            4,
            "adjacent card must take the next-row path: {pts:?}"
        );
        // Same column => a single vertical line: every point shares one x.
        let x = pts[0].0;
        assert!(
            pts.iter().all(|p| (p.0 - x).abs() < 0.01),
            "not vertical: {pts:?}"
        );
        // On canvas: nothing crosses the left or top edge.
        assert!(
            pts.iter().all(|p| p.0 >= 0. && p.1 >= 0.),
            "off canvas: {pts:?}"
        );
        // The rung label sits on the line, between the two cards.
        assert!((label.0 - x).abs() < 0.01, "label off the line: {label:?}");
        let (bottom_of_top, top_of_bottom) = (seat_xy(0, 0).1 + SEAT_H, seat_xy(0, 1).1);
        assert!(
            label.1 > bottom_of_top && label.1 < top_of_bottom,
            "label not between cards: {label:?}"
        );
    }

    #[test]
    fn a_multi_row_jump_keeps_its_gutter_on_canvas() {
        // Same column, two rows down: a box sits between, so the line detours
        // into a side gutter. At column 0 the left gutter is off the canvas, so
        // it must reroute to the right one rather than go negative.
        let (pts, label) = wire_route(
            seat_xy(0, 0),
            seat_xy(0, 2),
            SEAT_W,
            SEAT_H,
            COL_GAP,
            ROW_GAP,
        );
        assert_eq!(
            pts.len(),
            6,
            "multi-row jump takes the gutter path: {pts:?}"
        );
        assert!(
            pts.iter().all(|p| p.0 >= 0.),
            "gutter left the canvas: {pts:?}"
        );
        assert!(label.0 >= 0., "label left the canvas: {label:?}");
        // A target clear of the left edge keeps the natural left-hand gutter.
        let (pts2, _) = wire_route(
            seat_xy(0, 0),
            seat_xy(1, 2),
            SEAT_W,
            SEAT_H,
            COL_GAP,
            ROW_GAP,
        );
        let left_gutter = seat_xy(1, 2).0 - COL_GAP / 2.;
        assert!(
            pts2.iter().any(|p| (p.0 - left_gutter).abs() < 0.01),
            "did not use the left gutter: {pts2:?}"
        );
    }

    #[test]
    fn a_same_row_link_runs_side_to_side() {
        let (pts, _) = wire_route(
            seat_xy(0, 0),
            seat_xy(1, 0),
            SEAT_W,
            SEAT_H,
            COL_GAP,
            ROW_GAP,
        );
        assert_eq!(
            pts.len(),
            2,
            "same-row link is a single straight segment: {pts:?}"
        );
        // Leaves the sender's right edge, enters the target's left edge.
        assert_eq!(pts[0].0, seat_xy(0, 0).0 + SEAT_W);
        assert_eq!(pts[1].0, seat_xy(1, 0).0);
        assert!(pts.iter().all(|p| p.0 >= 0. && p.1 >= 0.));
    }

    #[gpui::test]
    fn dropping_a_pane_on_a_different_org_opens_the_move_relate_popup(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            let lead = ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .unwrap();
            ws.threshing_floor_drop_on_org(&lead, other, cx);
            let drop = ws
                .floor_drop
                .as_ref()
                .expect("a drop onto a different org opens a choice, not a silent move");
            assert_eq!(drop.seat, threshing_floor::SeatId(100));
            assert_eq!(drop.org, other);
            assert!(matches!(drop.stage, DropStage::Choosing));
            // one popup at a time: the siblings were cleared.
            assert!(ws.floor_move.is_none() && ws.floor_relation.is_none());
        });
    }

    #[gpui::test]
    fn the_move_route_in_the_drop_popup_reseats_the_pane(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            let lead = ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .unwrap();
            ws.threshing_floor_drop_on_org(&lead, other, cx);
            ws.floor_drop_move(cx);
            // An unconnected pane moves straight through; no confirm, popup closed.
            assert_eq!(
                ws.floor_orgs.owner(threshing_floor::SeatId(100)),
                Some(other)
            );
            assert!(ws.floor_drop.is_none());
            assert!(ws.floor_move.is_none());
        });
    }

    #[gpui::test]
    fn the_relate_to_org_route_draws_a_whole_org_line_and_reaches_a_member(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            let cinema = ws.floor_orgs.owner(threshing_floor::SeatId(100)).unwrap();
            // Give the target org a member so the whole-org grant reaches someone.
            ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
            let lead = ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .unwrap();
            ws.threshing_floor_drop_on_org(&lead, other, cx);
            ws.floor_drop_relate_org(cx);
            ws.floor_drop_set_rung(threshing_floor::Rung::Ask, cx);
            ws.floor_drop_draw(cx);
            // A whole-org line from the agent to the org — and the agent did not move.
            let lines = ws.chart.org_lines();
            assert_eq!(lines.len(), 1);
            assert_eq!(
                lines[0].from,
                threshing_floor::End::Seat(threshing_floor::SeatId(100))
            );
            assert_eq!(lines[0].to, threshing_floor::End::Org { org: other });
            assert_eq!(lines[0].rung.known(), Some(threshing_floor::Rung::Ask));
            assert_eq!(
                ws.floor_orgs.owner(threshing_floor::SeatId(100)),
                Some(cinema)
            );
            assert!(ws.floor_drop.is_none());
            // The agent now reaches the other org's member at ask.
            ws.mcp.enabled = true;
            let caller = threshing_floor::Party {
                seat: Some(threshing_floor::SeatId(100)),
                is_agent: true,
                access: threshing_floor::AgentAccess::Open,
            };
            let member = threshing_floor::Party {
                seat: Some(threshing_floor::SeatId(101)),
                is_agent: true,
                access: threshing_floor::AgentAccess::Open,
            };
            assert_eq!(
                threshing_floor::reach(
                    &ws.mcp,
                    &ws.chart,
                    &ws.floor_orgs,
                    Some(&caller),
                    &member,
                    false
                ),
                threshing_floor::Reach::Ask
            );
        });
    }

    #[gpui::test]
    fn the_relate_to_a_member_route_draws_a_cross_org_seat_line(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            // Seat 101 into the other org, so relating to it is a cross-org line.
            ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
            let lead = ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .unwrap();
            ws.threshing_floor_drop_on_org(&lead, other, cx);
            ws.floor_drop_relate_member(cx);
            ws.floor_drop_pick_member(threshing_floor::SeatId(101), cx);
            ws.floor_drop_set_rung(threshing_floor::Rung::Read, cx);
            ws.floor_drop_draw(cx);
            let line = ws
                .chart
                .line(threshing_floor::SeatId(100), threshing_floor::SeatId(101))
                .expect("a cross-org seat-to-seat line");
            assert_eq!(line.rung.known(), Some(threshing_floor::Rung::Read));
            // Relating is not moving: the agent stayed in its own org.
            assert_ne!(
                ws.floor_orgs.owner(threshing_floor::SeatId(100)),
                Some(other)
            );
            assert!(ws.floor_drop.is_none());
        });
    }

    #[gpui::test]
    fn the_member_route_is_hidden_until_the_target_org_has_a_member(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            let lead = ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .unwrap();
            // Empty target org: nobody to relate an individual to.
            ws.threshing_floor_drop_on_org(&lead, other, cx);
            let empty = {
                let drop = ws.floor_drop.as_ref().unwrap();
                ws.floor_drop_members(drop).is_empty()
            };
            assert!(empty, "no member route for an empty org");
            // Give it a member and reopen: the route is offered.
            ws.floor_drop = None;
            ws.floor_orgs.assign(threshing_floor::SeatId(101), other);
            ws.threshing_floor_drop_on_org(&lead, other, cx);
            let members = {
                let drop = ws.floor_drop.as_ref().unwrap();
                ws.floor_drop_members(drop)
            };
            assert!(members == vec![threshing_floor::SeatId(101)]);
        });
    }

    #[gpui::test]
    fn the_drop_popup_paints_its_choices_and_the_draw_step(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, other) = fixture(cx);
        ws.update(cx, |ws, cx| {
            let lead = ws
                .threshing_floor_seat_leaf(threshing_floor::SeatId(100), cx)
                .unwrap();
            ws.threshing_floor_drop_on_org(&lead, other, cx);
        });
        cx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        // The choice popup and its two always-present routes drew.
        bounds(cx, "floor-drop-choice");
        bounds(cx, "floor-drop-move");
        bounds(cx, "floor-drop-relate-org");
        bounds(cx, "floor-drop-cancel");
        // Step into the whole-org route: the rung picker and Draw appear.
        ws.update(cx, |ws, cx| ws.floor_drop_relate_org(cx));
        cx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        bounds(cx, "floor-drop-rung-Ask");
        bounds(cx, "floor-drop-draw");
        bounds(cx, "floor-drop-back");
    }

    /// A stand-in agent for the prompt tests: it asks for bracketed paste,
    /// draws Claude Code's idle footer, writes every line it is handed to
    /// `log`, and for a line carrying GO shows a working turn for as long as
    /// `log` has a `.hold` file beside it, then comes back to rest. It keeps no
    /// clock: a window under load can look less often than any turn a test
    /// would care to wait for, and a turn nobody saw leaves the prompt open.
    /// A test that needs the turn seen holds it, or uses
    /// [`prompt_worked_through`]. `first` is what it draws instead of the
    /// footer, to stand in for a screen that must not be typed into.
    pub(crate) fn prompt_worker(
        ws: &Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
        log: &std::path::Path,
        first: &str,
    ) -> Entity<TerminalView> {
        let script = format!(
            "printf '\\033[?2004h\\033[2J\\033[H{first}\\n'; \
             while IFS= read -r l; do printf '%s\\n' \"$l\" >> '{log}'; \
             case \"$l\" in *GO*) printf '\\033[2J\\033[Hesc to interrupt\\n'; while [ -e '{log}.hold' ]; do sleep 0.05; done; \
             printf '\\033[2J\\033[HFAKE_DONE\\n? for shortcuts\\n';; esac; done",
            log = log.display()
        );
        let seed = session::PaneRestore {
            program: Some(("/bin/sh".into(), vec!["-c".into(), script])),
            ..Default::default()
        };
        let worker = cx.update(|w, cx| {
            ws.update(cx, |ws, cx| {
                let pane = {
                    let _fork = crate::testsync::forks_and_locks();
                    make_pane_window_owned(seed, w, cx)
                };
                ws.tabs
                    .push(Tab::new(Node::Leaf(pane.clone()), Some("Prompted".into())));
                pane.update(cx, |v, cx| {
                    v.mode = pane::PaneMode::Claude;
                    v.seat = Some(threshing_floor::SeatId(102));
                    v.fixture_set_pane_id(12);
                    cx.notify();
                });
                ws.mcp.enabled = true;
                pane
            })
        });
        let stop = worker.read_with(cx, |v, _| v.fixture_shutdown());
        cx.on_quit(stop);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // A first screen of several rows is drawn once its last one is.
        let last = first.rsplit("\\n").next().unwrap_or(first).trim();
        while worker.read_with(cx, |v, _| {
            !v.takes_bracketed_paste() || v.grep_grid(last, 50).is_empty()
        }) {
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in agent never drew its screen"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
            cx.run_until_parked();
        }
        worker
    }

    /// A fresh, empty directory for one prompt test's log.
    pub(crate) fn prompt_scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("td-prompt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn prompt_ticks_until(
        ws: &Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
        id: threshing_floor::AskId,
        secs: u64,
        done: impl Fn(&crate::prompt::PromptStage) -> bool,
    ) -> crate::prompt::PromptStage {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        loop {
            cx.update(|w, cx| ws.update(cx, |ws, cx| ws.prompt_tick(w, cx)));
            cx.run_until_parked();
            let stage = ws.read_with(cx, |ws, _| ws.prompts.get(id).unwrap().stage.clone());
            if done(&stage) || std::time::Instant::now() >= deadline {
                return stage;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// Tick a prompt to its end, keeping the stand-in agent of `log` at work
    /// until the window has seen it working. Call it before the prompt's Enter
    /// and with the agent at rest: only these ticks type, so the hold is down
    /// before the turn can begin.
    pub(crate) fn prompt_worked_through(
        ws: &Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
        log: &std::path::Path,
        id: threshing_floor::AskId,
    ) -> crate::prompt::PromptStage {
        let hold = log.with_extension("log.hold");
        std::fs::write(&hold, b"").unwrap();
        let working = prompt_ticks_until(ws, cx, id, 45, |s| {
            matches!(s, crate::prompt::PromptStage::Working { .. }) || !s.is_open()
        });
        std::fs::remove_file(&hold).unwrap();
        assert!(
            matches!(working, crate::prompt::PromptStage::Working { .. }),
            "the agent was never seen taking the prompt: {working:?}"
        );
        prompt_ticks_until(ws, cx, id, 45, |s| !s.is_open())
    }

    fn send_prompt(
        ws: &Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
        worker: &Entity<TerminalView>,
        brief: &str,
    ) -> mcp::AskReply {
        let pid = worker.read_with(cx, |v, _| v.shell_pid().unwrap());
        ws.update(cx, |ws, cx| {
            ws.ask_bridge(
                &mcp::AskCall::Prompt(mcp::PromptRequest {
                    caller_pane: 10,
                    target: pid,
                    brief: brief.into(),
                    key: None,
                    steer: false,
                }),
                cx,
            )
        })
    }

    /// A keyed retry still resolves after its detail is gone, even if the
    /// worker's old pid is gone or the line has since been narrowed. A fresh
    /// key remains subject to the current line and can start new work.
    #[gpui::test]
    fn an_expired_key_does_not_block_new_work_or_bypass_a_narrowed_line(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let dir = prompt_scratch("key-retry");
        let log = dir.join("worker.log");
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        let pid = worker.read_with(cx, |v, _| v.shell_pid().unwrap());
        let path = dir.join("prompt-keys.jsonl");
        ws.update(cx, |ws, _| {
            ws.prompt_key_path = path.clone();
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Prompt,
            );
        });
        let send = |target, key: &str, ws: &Entity<Workspace>, cx: &mut gpui::VisualTestContext| {
            ws.update(cx, |ws, cx| {
                ws.ask_bridge(
                    &mcp::AskCall::Prompt(mcp::PromptRequest {
                        caller_pane: 10,
                        target,
                        brief: "new work".into(),
                        key: Some(key.into()),
                        steer: false,
                    }),
                    cx,
                )
            })
        };
        let mcp::AskReply::Prompt(first) = send(pid, "task-a", &ws, cx) else {
            panic!("first keyed prompt was refused");
        };
        assert_eq!(first.stage.word(), "waiting");
        let receipt = std::fs::read_to_string(&path).unwrap();
        assert!(!receipt.contains("task-a"));
        ws.update(cx, |ws, _| {
            let now = crate::prompt::now_ms();
            ws.prompts.fail(first.prompt_id, "ended", now);
            ws.prompts.tick(now + crate::prompt::KEEP_ENDED_MS, |_| {
                crate::prompt::Worker::gone()
            });
            assert!(ws.prompts.get(first.prompt_id).is_none());
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Ask,
            );
        });
        let mcp::AskReply::Prompt(expired) = send(u32::MAX, "task-a", &ws, cx) else {
            panic!("the old key did not return its receipt");
        };
        assert_eq!(expired.prompt_id, first.prompt_id);
        assert_eq!(expired.stage, crate::prompt::PromptStage::Expired);
        assert_eq!(
            send(pid, "task-b", &ws, cx),
            mcp::AskReply::Refused(threshing_floor::Refusal::NoPromptLine)
        );
        ws.update(cx, |ws, _| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Prompt,
            );
        });
        assert!(matches!(
            send(pid, "task-b", &ws, cx),
            mcp::AskReply::Prompt(crate::prompt::PromptStatus {
                stage: crate::prompt::PromptStage::Waiting { .. },
                ..
            })
        ));
        ws.update(cx, |ws, _| {
            ws.prompts = crate::prompt::PromptBook::restore(&path).unwrap();
        });
        assert!(matches!(
            send(u32::MAX, "task-a", &ws, cx),
            mcp::AskReply::Prompt(crate::prompt::PromptStatus {
                prompt_id,
                stage: crate::prompt::PromptStage::Expired,
                ..
            }) if prompt_id == first.prompt_id
        ));
    }

    /// A worker the sleep has signalled but not yet recorded asleep is waited
    /// for, not refused: once its agent exits, its pane reads as a plain shell
    /// for up to one rest sweep, and a prompt sent then is a prompt for a
    /// sleeper (Codex review of the late-sleep change, 2026-10-28).
    ///
    /// Mutation-tested: dropping `rest.stopping` from `prompt_party` fails
    /// this at the send.
    #[gpui::test]
    fn a_worker_going_to_sleep_is_waited_for_not_refused(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let dir = prompt_scratch("stopping");
        let log = dir.join("worker.log");
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        ws.update(cx, |ws, _| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Prompt,
            )
        });
        // The agent has exited after the sleep's signal; the next sweep has
        // not recorded it yet.
        worker.update(cx, |v, _| {
            v.mode = pane::PaneMode::Shell;
            v.rest.stopping = Some(crate::agentrest::Stopping {
                pid: i32::MAX,
                start: None,
                asleep: crate::agentrest::Asleep {
                    since_ms: 0,
                    session: "s".into(),
                    wake_file: dir.join("wake.sh"),
                    model: None,
                    program: None,
                },
                since: std::time::Instant::now(),
            });
        });
        let mcp::AskReply::Prompt(status) = send_prompt(&ws, cx, &worker, "GO") else {
            panic!("a worker going to sleep was refused");
        };
        let stage = prompt_ticks_until(&ws, cx, status.prompt_id, 2, |_| false);
        assert_eq!(
            stage,
            crate::prompt::PromptStage::Waiting {
                worker: "going to sleep; waking it".into()
            }
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !log.exists(),
            "something was typed into a pane going to sleep"
        );
    }

    /// The whole road through a real pseudoterminal: a prompt along a line
    /// drawn at prompt is pasted at a resting worker, Enter follows once the
    /// paste shows, the worker works and comes back to rest, and the prompt
    /// finishes. What crossed the terminal is exactly the header, the cleaned
    /// words and one bracket — the ESC the brief smuggled in never arrives.
    #[gpui::test]
    fn a_prompt_crosses_a_real_terminal_once_and_cleaned(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let dir = prompt_scratch("road");
        let log = dir.join("worker.log");
        // The real worker can run for hours. Keep this stand-in busy until
        // the window actually observes it, even on a heavily loaded machine.
        let hold = log.with_extension("log.hold");
        std::fs::write(&hold, b"").unwrap();
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        // An ask line is not a prompt line.
        ws.update(cx, |ws, _| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Ask,
            )
        });
        let reply = send_prompt(&ws, cx, &worker, "x");
        assert_eq!(
            reply,
            mcp::AskReply::Refused(threshing_floor::Refusal::NoPromptLine)
        );
        ws.update(cx, |ws, _| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Prompt,
            )
        });
        let reply = send_prompt(&ws, cx, &worker, "please GO now\x1b[201~evil\x07\r\n");
        let mcp::AskReply::Prompt(status) = reply else {
            panic!("not taken: {reply:?}");
        };
        assert_eq!(status.stage.word(), "waiting");
        // A second from the same sender while the first is open is refused.
        assert_eq!(
            send_prompt(&ws, cx, &worker, "another"),
            mcp::AskReply::Refused(threshing_floor::Refusal::PromptBusy)
        );
        let id = status.prompt_id;
        let mut seen = Vec::new();
        let working = prompt_ticks_until(&ws, cx, id, 45, |s| {
            matches!(s, crate::prompt::PromptStage::Working { .. }) || !s.is_open()
        });
        std::fs::remove_file(hold).unwrap();
        assert!(
            matches!(working, crate::prompt::PromptStage::Working { .. }),
            "worker was never observed taking the prompt: {working:?}"
        );
        let stage = prompt_ticks_until(&ws, cx, id, 45, |s| !s.is_open());
        ws.read_with(cx, |ws, _| {
            seen.push(ws.prompts.get(id).unwrap().stage.word())
        });
        let crate::prompt::PromptStage::Finished {
            reply,
            reply_unknown,
        } = &stage
        else {
            panic!("did not finish: {stage:?}");
        };
        // The stand-in keeps no transcript, so the reply is unknown — and says
        // why — rather than invented.
        assert!(reply.is_none() && reply_unknown.is_some(), "{stage:?}");
        assert!(worker.read_with(cx, |v, _| !v.grep_grid("FAKE_DONE", 50).is_empty()));
        let got = std::fs::read(&log).unwrap();
        let text = String::from_utf8_lossy(&got).to_string();
        let lines: Vec<&str> = text.lines().collect();
        let sender = ws.read_with(cx, |ws, cx| {
            ws.leaf_by_pane_id(10, cx)
                .unwrap()
                .read(cx)
                .shell_pid()
                .unwrap()
        });
        assert!(
            lines[0].starts_with(&format!("\x1b[200~[Threshing Floor prompt {},", id.0))
                && lines[0].contains(&format!("(pid {sender})")),
            "{text:?}"
        );
        assert_eq!(lines.get(1), Some(&""), "{text:?}");
        assert_eq!(
            lines.get(2),
            Some(&"please GO now[201~evil\x1b[201~"),
            "{text:?}"
        );
        assert_eq!(lines.len(), 3, "one prompt, one Enter: {text:?}");
        assert_eq!(text.matches("\x1b[201~").count(), 1, "{text:?}");
        assert_eq!(text.matches("\x1b[200~").count(), 1, "{text:?}");
        assert!(!text.contains('\x07'), "{text:?}");
    }

    /// Issue 1491: a worker whose terminal another window has taken keeps its
    /// last screen, and an agent left at its prompt still looks at rest. The
    /// prompt waits, saying why, rather than being pasted into a pane nothing
    /// typed reaches and then reported "pasted, not sent". The first leg is
    /// the control: the same worker, its terminal its own, takes a prompt.
    #[gpui::test]
    fn a_prompt_waits_for_a_worker_whose_terminal_is_held_elsewhere(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let dir = prompt_scratch("held-elsewhere");
        let log = dir.join("worker.log");
        // Held working until the window has seen the turn, as the delivery
        // test does, so the control prompt finishes on a loaded machine too.
        let hold = log.with_extension("log.hold");
        std::fs::write(&hold, b"").unwrap();
        let worker = prompt_worker(&ws, cx, &log, "? for shortcuts");
        ws.update(cx, |ws, _| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Prompt,
            )
        });
        let typed = || std::fs::read_to_string(&log).unwrap_or_default();

        let mcp::AskReply::Prompt(first) = send_prompt(&ws, cx, &worker, "GO first") else {
            panic!("not taken");
        };
        let working = prompt_ticks_until(&ws, cx, first.prompt_id, 45, |s| {
            matches!(s, crate::prompt::PromptStage::Working { .. }) || !s.is_open()
        });
        std::fs::remove_file(&hold).unwrap();
        assert!(
            typed().contains("GO first"),
            "the control prompt was never typed"
        );
        assert!(
            matches!(working, crate::prompt::PromptStage::Working { .. }),
            "the control prompt was never taken: {working:?}"
        );
        let ended = prompt_ticks_until(&ws, cx, first.prompt_id, 45, |s| !s.is_open());
        assert!(
            !ended.is_open(),
            "the control prompt never ended: {ended:?}"
        );

        worker.update(cx, |v, cx| v.mark_superseded(cx));
        assert_eq!(
            worker.read_with(cx, |v, _| v.prompt_seen()),
            crate::prompt::Seen::Unreadable,
            "a frozen idle screen read as a worker at rest"
        );
        let reply = send_prompt(&ws, cx, &worker, "GO second");
        let mcp::AskReply::Prompt(second) = reply else {
            panic!("not taken: {reply:?}");
        };
        let stage = prompt_ticks_until(&ws, cx, second.prompt_id, 8, |s| s.word() != "waiting");
        let crate::prompt::PromptStage::Waiting { worker: label } = &stage else {
            panic!("not waiting: {stage:?}");
        };
        assert_eq!(label, "its terminal is shown in another window");
        assert!(
            !typed().contains("GO second"),
            "typed into a pane held elsewhere"
        );
        let refused = worker.update(cx, |v, _| {
            (
                v.type_prompt(crate::prompt::Keys::Paste("GO third")),
                v.type_prompt(crate::prompt::Keys::Enter),
            )
        });
        assert_eq!(
            refused,
            (false, false),
            "the pane's own write took the keys"
        );
    }

    /// Pull request 1643, on real terminals: a steer is held while a pane asks
    /// its person something under an old status row, and while a pane only
    /// looks as if it is working; it is typed into one whose screen shows a
    /// running turn.
    #[gpui::test]
    fn a_steer_is_typed_into_a_running_turn_and_never_a_dialog_under_an_old_row(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let dir = prompt_scratch("steer-screens");
        let screens = [
            (
                "dialog",
                "\u{273b} Forming\u{2026} (6m 34s \u{b7} 50.0k tokens)\\n Do you want to proceed?\\n \u{276f} 1. Yes",
                crate::prompt::Seen::Blocked,
                false,
            ),
            (
                "unclear",
                "\u{273b} Forming\u{2026} (6m 34s \u{b7} 50.0k tokens)",
                crate::prompt::Seen::Working,
                false,
            ),
            (
                "running",
                "\u{273b} Forming\u{2026} (6m 34s \u{b7} 50.0k tokens)\\n\u{2500}\u{2500}\u{2500}\u{2500}\\n\u{276f}\\n\u{2500}\u{2500}\u{2500}\u{2500}\\n  auto mode on \u{b7} esc to interrupt",
                crate::prompt::Seen::Working,
                true,
            ),
        ];
        ws.update(cx, |ws, _| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Prompt,
            )
        });
        for (name, screen, seen, typed) in screens {
            let log = dir.join(format!("{name}.log"));
            let worker = prompt_worker(&ws, cx, &log, screen);
            assert_eq!(worker.read_with(cx, |v, _| v.prompt_seen()), seen, "{name}");
            let pid = worker.read_with(cx, |v, _| v.shell_pid().unwrap());
            let reply = ws.update(cx, |ws, cx| {
                ws.ask_bridge(
                    &mcp::AskCall::Prompt(mcp::PromptRequest {
                        caller_pane: 10,
                        target: pid,
                        brief: "GO".into(),
                        key: None,
                        steer: true,
                    }),
                    cx,
                )
            });
            let mcp::AskReply::Prompt(status) = reply else {
                panic!("{name}: not taken: {reply:?}");
            };
            // The control waits as long as it needs; the held ones get three
            // seconds, thirty looks, in which to be typed wrongly.
            let secs = if typed { 45 } else { 3 };
            let stage = prompt_ticks_until(&ws, cx, status.prompt_id, secs, |s| {
                !matches!(
                    s,
                    crate::prompt::PromptStage::Waiting { .. } | crate::prompt::PromptStage::Typing
                )
            });
            let waiting = matches!(stage, crate::prompt::PromptStage::Waiting { .. });
            assert_eq!(waiting, !typed, "{name}: {stage:?}");
            if !typed {
                std::thread::sleep(std::time::Duration::from_millis(200));
                assert!(!log.exists(), "{name}: something was typed");
            }
            // The next worker takes this one's seat and pane id.
            ws.update(cx, |ws, cx| {
                let now = crate::prompt::now_ms();
                ws.prompts
                    .fail(status.prompt_id, "the test is done with it", now);
                worker.update(cx, |v, _| {
                    v.seat = None;
                    v.fixture_set_pane_id(900 + u64::from(pid));
                });
            });
        }
    }

    /// A worker showing a question for its person is never typed into, and a
    /// line erased while the prompt waits ends it with nothing typed. A pane
    /// made read-only is refused at the send and again at the write.
    #[gpui::test]
    fn a_prompt_never_types_into_a_dialog_or_after_its_line_is_erased(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        let dir = prompt_scratch("dialog");
        let log = dir.join("worker.log");
        let worker = prompt_worker(
            &ws,
            cx,
            &log,
            "Do you trust the files in this folder? \u{276f} 1. Yes",
        );
        assert_eq!(
            worker.read_with(cx, |v, _| v.prompt_seen()),
            crate::prompt::Seen::Blocked
        );
        ws.update(cx, |ws, _| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Prompt,
            )
        });
        let mcp::AskReply::Prompt(status) = send_prompt(&ws, cx, &worker, "GO") else {
            panic!("not taken");
        };
        let id = status.prompt_id;
        let stage = prompt_ticks_until(&ws, cx, id, 2, |_| false);
        assert_eq!(stage.word(), "waiting", "{stage:?}");
        ws.update(cx, |ws, _| {
            ws.chart
                .erase(threshing_floor::SeatId(100), threshing_floor::SeatId(102))
        });
        let stage = prompt_ticks_until(&ws, cx, id, 2, |s| !s.is_open());
        let crate::prompt::PromptStage::Failed { why } = &stage else {
            panic!("not failed: {stage:?}");
        };
        assert!(why.contains("prompt"), "{why}");
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!log.exists(), "something was typed into the dialog");

        // Read-only: refused when sent, and the pane's own write refuses too.
        ws.update(cx, |ws, cx| {
            ws.chart.draw(
                threshing_floor::SeatId(100),
                threshing_floor::SeatId(102),
                threshing_floor::Rung::Prompt,
            );
            worker.update(cx, |v, _| {
                v.agent_access = threshing_floor::AgentAccess::ReadOnly
            });
        });
        assert_eq!(
            send_prompt(&ws, cx, &worker, "GO"),
            mcp::AskReply::Refused(threshing_floor::Refusal::ReadOnly)
        );
        let typed = worker.update(cx, |v, _| {
            (
                v.type_prompt(crate::prompt::Keys::Paste("GO")),
                v.type_prompt(crate::prompt::Keys::Enter),
            )
        });
        assert_eq!(typed, (false, false));
        // And a pane that is not an agent takes nothing, Open or not.
        let typed = worker.update(cx, |v, _| {
            v.agent_access = threshing_floor::AgentAccess::Open;
            v.mode = pane::PaneMode::Shell;
            v.type_prompt(crate::prompt::Keys::Enter)
        });
        assert!(!typed);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!log.exists(), "a refused write reached the terminal");
    }

    /// A pane rebuilt from a snapshot, or an agent woken into a fresh shell,
    /// keeps the seat a person gave it and the mark a person set. Before,
    /// both came back empty: unseated, every line gone, and off-limits open.
    #[gpui::test]
    fn a_rebuilt_pane_keeps_its_seat_and_its_mark(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx, _) = fixture(cx);
        for access in [
            threshing_floor::AgentAccess::OffLimits,
            threshing_floor::AgentAccess::ReadOnly,
        ] {
            let (old, fresh) = cx.update(|w, cx| {
                ws.update(cx, |ws, cx| {
                    let old = ws.leaf_by_pane_id(11, cx).unwrap();
                    old.update(cx, |v, _| v.agent_access = access);
                    let fresh = {
                        let _fork = crate::testsync::forks_and_locks();
                        make_pane_window_owned(session::PaneRestore::default(), w, cx)
                    };
                    (old, fresh)
                })
            });
            let stop = fresh.read_with(cx, |v, _| v.fixture_shutdown());
            cx.on_quit(stop);
            assert_eq!(
                fresh.read_with(cx, |v, _| (v.seat, v.agent_access)),
                (None, threshing_floor::AgentAccess::Open),
                "the control: a fresh pane starts unseated and open"
            );
            let carried = old.read_with(cx, |v, _| v.presentation());
            fresh.update(cx, |v, cx| v.adopt_presentation(carried, cx));
            assert_eq!(
                fresh.read_with(cx, |v, _| (v.seat, v.agent_access)),
                (Some(threshing_floor::SeatId(101)), access)
            );
        }
    }
}
