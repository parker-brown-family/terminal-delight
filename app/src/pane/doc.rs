//! The floating document square and the Document face, as the terminal view
//! opens, draws and drives them.
//!
//! A child module of `pane`, as `pane/bench.rs` is, and for the same reason: a
//! child sees its parent's private fields, so every `self.float`, `self.doc`,
//! `self.float_zones` and `self.doc_rect` below is exactly as it was when this
//! code lived in pane.rs, and the terminal view's struct did not change to let
//! it out.
//!
//! What lives here is the code whose job is a document on the pane: opening,
//! drawing, hit-testing, dragging and closing the square, and putting a file on
//! the Document face and driving it there. What stays in pane.rs is what this
//! code shares with the rest of the pane: the `FloatingDoc` and `DocFace` types
//! beside the struct that holds them, the event types the workspace listens
//! for, the handlers that choose between a document, the bench and the grid
//! (`on_mouse_down`, `on_mouse_move`, `on_key`, `render`), and `send_notes`,
//! which writes to a terminal and is counted where every such write is, in
//! `docs/security/terminal-input.md`.

use super::*;

/// The arrow a resize shows: the diagonal that runs through the corner being
/// held, or the axis of the edge.
fn resize_cursor(e: crate::docopen::Edges) -> gpui::CursorStyle {
    let vertical = e.top || e.bottom;
    let horizontal = e.left || e.right;
    match (horizontal, vertical) {
        (true, true) if (e.left && e.top) || (e.right && e.bottom) => {
            gpui::CursorStyle::ResizeUpLeftDownRight
        }
        (true, true) => gpui::CursorStyle::ResizeUpRightDownLeft,
        (false, true) => gpui::CursorStyle::ResizeUpDown,
        _ => gpui::CursorStyle::ResizeLeftRight,
    }
}

/// What a pane draws where its document was while the FOCUS reader has it:
/// one quiet line, so a pane glimpsed behind the reader's glass says where
/// its document went instead of looking empty.
fn being_read(ink: gpui::Hsla) -> gpui::AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(ink.alpha(0.55))
        .child(crate::lang::current().strings().doc_being_read)
        .into_any_element()
}

/// Whether a pointer lands on a floating square, as the bent glass shows it.
///
/// `screen` is the tube in window pixels, `k` its curvature, `rect` the square
/// relative to the screen, `pos` the pointer in window pixels. The pointer is
/// un-bent with the tube's own inverse first, because the square is drawn flat
/// and the barrel pass moves it: near a corner the difference is several
/// pixels, which is the width of the strip a person grabs.
fn point_on_float(
    screen: (f32, f32, f32, f32),
    k: (f32, f32),
    rect: crate::docopen::FloatRect,
    pos: (f32, f32),
) -> bool {
    let (x, y, w, h) = screen;
    let (fx, fy) = crate::workbench::unwarp(screen, k.0, k.1, pos.0, pos.1);
    crate::docopen::clamp_float(rect, w, h).contains(fx - x, fy - y)
}

/// Which part of a floating square a pointer is on, as the bent glass shows
/// it, and the flat point it un-bent to.
///
/// The zones the square recorded as it painted decide: a strip button, the
/// strip, or the body. A pointer inside the square that finds no zone — the
/// one frame between opening it and its first paint — is still the square's,
/// and lands on its body, so a press there never starts a selection behind it.
fn float_hit_through_glass(
    screen: (f32, f32, f32, f32),
    k: (f32, f32),
    rect: crate::docopen::FloatRect,
    zones: &[crate::docopen::FloatZone],
    pos: (f32, f32),
) -> Option<(crate::docopen::FloatZone, (f32, f32))> {
    use crate::docopen::FloatHit;
    let (fx, fy) = crate::workbench::unwarp(screen, k.0, k.1, pos.0, pos.1);
    let zone = crate::docopen::float_hit_at(zones, fx, fy);
    // A button keeps its whole face, even the pixels that lie in an edge's
    // grip; past the buttons, an edge outranks the strip, the document, and
    // the square a clip is covering.
    if let Some(z) =
        zone.filter(|z| !matches!(z.hit, FloatHit::Strip | FloatHit::Body | FloatHit::Covered))
    {
        return Some((z, (fx, fy)));
    }
    let (x, y, w, h) = screen;
    let r = crate::docopen::clamp_float(rect, w, h);
    if let Some(edges) = crate::docopen::float_edge_at(r, fx - x, fy - y) {
        let grip = crate::docopen::FloatZone {
            x: x + r.x,
            y: y + r.y,
            w: r.w,
            h: r.h,
            hit: FloatHit::Resize(edges),
        };
        return Some((grip, (fx, fy)));
    }
    if let Some(z) = zone {
        return Some((z, (fx, fy)));
    }
    if !point_on_float(screen, k, rect, pos) {
        return None;
    }
    let body = crate::docopen::FloatZone {
        x: x + r.x,
        y: y + r.y,
        w: r.w,
        h: r.h,
        hit: crate::docopen::FloatHit::Body,
    };
    Some((body, (fx, fy)))
}

/// Record, as it paints, the flat rectangle of the element this is a child of
/// as one zone of the floating square — the bench's zone pattern
/// (`benchdraw::zone`), for the square. A canvas that listens to nothing: the
/// pane's own press finds the zone after un-bending the pointer. The parent
/// must be `relative()` so `inset_0` measures it.
fn float_zone(
    into: std::rc::Rc<std::cell::RefCell<Vec<crate::docopen::FloatZone>>>,
    hit: crate::docopen::FloatHit,
) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| {
            into.borrow_mut().push(crate::docopen::FloatZone {
                x: f32::from(bounds.origin.x),
                y: f32::from(bounds.origin.y),
                w: f32::from(bounds.size.width),
                h: f32::from(bounds.size.height),
                hit,
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// Whether a pane shows its screen through a CURVED tube: it draws a tube at all
/// (`pane.rs`, `draw_tube`), and the shader does not take its flat path, which
/// it takes when both warp coefficients are under 0.0005 and the crawl is off
/// (`crt_pass.wgsl`, `fs_crt`). A document there is drawn 35% hotter after its
/// grade, which is what the highlight shoulder is for.
pub(crate) fn doc_on_curved_tube(
    tube: crate::skin::Tube,
    crt: bool,
    warp: f32,
    crawl: bool,
) -> bool {
    let (k1, k2) = crate::theme::warp_coeffs(warp);
    (tube != crate::skin::Tube::Direct || crt)
        && (k1.abs() >= 0.0005 || k2.abs() >= 0.0005 || crawl)
}

/// The gains a floating document hands the renderer this frame. Its gauges'
/// when they are off neutral. At neutral, nothing, so a document that needs no
/// grade never turns the pass on; except on a curved tube, where the pass is on
/// anyway and the document must still be named one, or the shoulder that keeps
/// its highlights from clipping could not find it.
pub(crate) fn doc_zone_gains(gauges: Option<(f32, f32)>, curved: bool) -> Option<(f32, f32)> {
    gauges.or(curved.then_some((1.0, 1.0)))
}

/// Hands a floating document's body to the renderer's grade for this frame,
/// `grade` being [`crate::theme::Grade::doc_grade`]'s gains. Measured as the pane
/// measures its tube, so the rect is the one the document was laid out in.
fn doc_grade_zone((brightness, contrast): (f32, f32)) -> impl IntoElement {
    canvas(
        move |bounds, window, _cx| {
            let sf = window.scale_factor();
            crate::warp::register_doc_grade(
                [
                    f32::from(bounds.origin.x) * sf,
                    f32::from(bounds.origin.y) * sf,
                    f32::from(bounds.size.width) * sf,
                    f32::from(bounds.size.height) * sf,
                ],
                brightness,
                contrast,
            );
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// How long the answer for a link stands before its file is looked at again. A
/// file an agent is still writing is not a document yet and is one a moment
/// later, so "no" cannot be kept for as long as the pointer stays.
pub(super) const DOC_MEMO_HOLDS: std::time::Duration = std::time::Duration::from_secs(1);

impl TerminalView {
    /// The document under the pointer, if it is one TD can draw: the path or
    /// `file://` link there, decoded, checked on disk. A web link is never a
    /// document, and neither is a path whose bytes say it is not what its name
    /// claims (see [`crate::docopen::doc_kind`]).
    pub(super) fn document_under(
        &self,
        pos: gpui::Point<Pixels>,
    ) -> Option<crate::docopen::DocTarget> {
        self.document_of(&self.link_under(pos)?)
    }

    /// Whether a link `link_under` resolved is a document TD can draw.
    /// Remembers the last answer, because the Alt chip asks on every move.
    pub(super) fn document_of(&self, link: &str) -> Option<crate::docopen::DocTarget> {
        if let Some((seen, at, doc)) = self.doc_memo.borrow().as_ref() {
            if seen == link && at.elapsed() < DOC_MEMO_HOLDS {
                return doc.clone();
            }
        }
        let doc = reveal_target(link)
            .and_then(|path| crate::docopen::drawable_document(std::path::Path::new(&path)));
        *self.doc_memo.borrow_mut() =
            Some((link.to_string(), std::time::Instant::now(), doc.clone()));
        doc
    }

    /// The screen's size in logical pixels, once it has been laid out.
    fn screen_size(&self) -> Option<(f32, f32)> {
        let b = (*self.content_bounds.lock().ok()?)?;
        Some((f32::from(b.size.width), f32::from(b.size.height)))
    }

    /// Where a square opens for the painted row it was clicked on, or at the
    /// top of the screen when there is no row (the control socket has none).
    fn float_home_for(&self, row: Option<usize>) -> crate::docopen::FloatRect {
        let (w, h) = self.screen_size().unwrap_or((640.0, 480.0));
        let (k1, k2) = self.warp_k;
        let (_, pad_y) = grid_pad_drawn(w, h, k1, k2, self.scale);
        let (top, bottom) = match row {
            Some(r) => (
                pad_y + r as f32 * self.cell_h,
                pad_y + (r + 1) as f32 * self.cell_h,
            ),
            None => (0.0, 0.0),
        };
        crate::docopen::float_home(w, h, top, bottom)
    }

    pub(crate) fn prepare_float_geometry(&self) -> Option<crate::docview::engine::Geometry> {
        self.screen_size()?;
        let r = self.float_home_for(None);
        Some(crate::docview::engine::Geometry {
            css_width: (r.w - 4.0).round().max(1.0) as u32,
            viewport_css_height: (r.h - 4.0 - crate::docopen::FLOAT_STRIP_H).ceil().max(1.0) as u32,
            scale: self.scale,
        })
    }

    /// Open a document in a floating square beside the painted row it was
    /// clicked on, or at the top of the screen when there is no row (the
    /// control socket has none). A square already open is replaced, and the
    /// one it replaces gives its texture back as it is dropped.
    ///
    /// A video or a sound is the exception: it opens as a clip over whatever
    /// square is up, and replaces nothing ([`Self::open_clip`]).
    ///
    /// A document with nothing on this machine to draw it — an HTML page with
    /// no engine, a video or sound with no libmpv — is handed to the desktop
    /// instead, and the answer is the sentence saying why
    /// ([`Self::engine_refused`]).
    pub(crate) fn open_float(
        &mut self,
        target: crate::docopen::DocTarget,
        row: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(why) = self.engine_refused(&target, row, cx) {
            return Err(why);
        }
        if target.kind.plays() {
            self.open_clip(target, row, cx);
            return Ok(());
        }
        // A square already open with notes not yet saved stays, and says so;
        // the click that asked for another document is answered by that line.
        // Asked of each box in turn, top first: a clip goes, and then the
        // square it was covering is asked too.
        while self.float.is_some() {
            if !self.request_close_float(cx) {
                return Ok(());
            }
        }
        let rect = self.float_home_for(row);
        let opened = target.path.clone();
        self.float = Some(Self::float_doc(target, None, rect, cx));
        // Whichever road brought it — the chip, an Alt+click on its path, the
        // needs-me queue — a file this agent handed over has now been opened.
        self.note_opened_path(&opened);
        cx.notify();
        Ok(())
    }

    /// Open a document a PERSON asked for: an Alt+click on its path, the
    /// artifact chip or rail, a link on the bench. A page or a Markdown file
    /// is opened to be read: the workspace chooses the fullscreen reader or
    /// glow pane from the saved gauge preference. Parker, 2026-11-02: *"If we
    /// open an artifact, we intend to read it."* Anything else opens in the
    /// square as [`Self::open_float`] opens it. An agent opening its own
    /// deliverable (`open_document`) never asks for the frame; a page or a
    /// Markdown file of its own is read in the glow pane over its pane
    /// ([`Self::open_here`]).
    pub(crate) fn open_to_read(
        &mut self,
        target: crate::docopen::DocTarget,
        row: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let reads = target.kind.reads();
        let path = target.path.clone();
        self.open_float(target, row, cx)?;
        if reads && self.float_path(cx).as_deref() == Some(path.as_path()) {
            if let Some(float) = self.float.as_mut() {
                float.to_read = true;
                float.untouched = false;
            }
            cx.emit(OpenDocumentRead);
        }
        Ok(())
    }

    /// Whether the square on top was opened to be read
    /// ([`Self::open_to_read`]).
    pub(crate) fn float_to_read(&self) -> bool {
        self.float.as_ref().is_some_and(|f| f.to_read)
    }

    /// Move the same readable view between the glow pane and reading frame.
    /// Clear frame ownership before closing it, so the document stays open.
    /// Either way it is read: in the glow pane it sits centred on this pane
    /// and takes the same keys the frame gives it.
    pub(crate) fn set_float_to_read(&mut self, on: bool, cx: &mut Context<Self>) -> bool {
        let Some(top) = self.float.as_mut() else {
            return false;
        };
        let doc = if top.view.read(cx).target().kind.reads() {
            top
        } else if let Some(below) = top.below.as_mut() {
            below
        } else {
            return false;
        };
        if !doc.view.read(cx).target().kind.reads() {
            return false;
        }
        doc.to_read = on;
        doc.in_glow = !on;
        doc.seated = !on;
        doc.lifted = false;
        doc.keys_to_agent = false;
        // A person moved it: their hand is on it. An agent's open sets this
        // itself, after ([`Self::open_here`]).
        doc.untouched = false;
        cx.notify();
        true
    }

    /// Where a square is drawn now. A square the glow pane seated keeps its
    /// place as the pane changes size; any other stays where it was put, and
    /// inside the screen.
    pub(super) fn square_rect(&self, float: &FloatingDoc) -> crate::docopen::FloatRect {
        let (w, h) = self.screen_size().unwrap_or((0.0, 0.0));
        let at = if float.seated {
            crate::docopen::glow_home(w, h)
        } else {
            crate::docopen::clamp_float(float.rect, w, h)
        };
        if !float.lifted {
            return at;
        }
        let (k1, k2) = self.warp_k;
        let (_, pad_y) = grid_pad_drawn(w, h, k1, k2, self.scale);
        let strip = pad_y + crate::docopen::PROMPT_ROWS * self.cell_h;
        crate::docopen::clear_of_prompt(at, w, h, strip, self.paint_inverted)
    }

    /// A person went to this pane's agent: the terminal is the face that
    /// shows, and a document on the pane stays open, notes and all, clear of
    /// the prompt. One on the Document face waits behind alt+k as it always
    /// does. Nothing is typed, and a note being written keeps its caret.
    pub(crate) fn show_prompt(&mut self, cx: &mut Context<Self>) {
        self.set_face(crate::workbench::Face::Terminal, cx);
        // Scrolled back, the prompt is not on the screen at all.
        self.leave_scroll_mode(cx);
        let mut float = self.float.as_mut();
        while let Some(f) = float {
            f.lifted = true;
            f.keys_to_agent = true;
            float = f.below.as_deref_mut();
        }
        cx.notify();
    }

    /// Open a video or a sound as a clip: in a glowing box of its own, above
    /// whatever square is up, playing once and closing itself at its end.
    ///
    /// The square it covers is not closed, asked, re-read or scrolled. It is
    /// kept whole underneath ([`FloatingDoc::below`]) and comes back on top,
    /// exactly as it was, when the clip goes. That is the whole point of a
    /// clip: a page whose video was pressed is still the page, and an agent
    /// showing off a render does not take away whatever its person was
    /// reading. A clip already up is replaced, and what it covered stays.
    ///
    /// A sound's box is a band only as tall as its waveform
    /// ([`crate::docopen::sound_box`]): it has no picture to fill a square
    /// with, so the page under it stays in sight.
    fn open_clip(
        &mut self,
        target: crate::docopen::DocTarget,
        row: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let below = match self.float.take() {
            Some(mut top) if Self::is_clip(&top, cx) => top.below.take(),
            Some(top) => Some(Box::new(top)),
            None => None,
        };
        let rect = match &below {
            Some(b) => crate::docopen::clip_home(self.square_rect(b)),
            None => self.float_home_for(row),
        };
        let rect = if target.kind == crate::docopen::DocKind::Audio {
            crate::docopen::sound_box(rect, crate::docview::video::BAR_H)
        } else {
            rect
        };
        let opened = target.path.clone();
        let mut clip = Self::float_doc(target, None, rect, cx);
        clip.below = below;
        self.float = Some(clip);
        self.note_opened_path(&opened);
        cx.notify();
    }

    /// Whether a square is a clip: a video or a sound, which plays once and
    /// closes.
    fn is_clip(float: &FloatingDoc, cx: &App) -> bool {
        float.view.read(cx).target().kind.plays()
    }

    /// The floating square, drawn with the hyperglow every surface that floats
    /// wears (`float_shadows` plus a two-pixel rim in the accent). On the
    /// terminal face and over the bench, where an artifact or a link opens
    /// into it and the card stays underneath; never on the Document face,
    /// which is already a document filling the pane (`float_shows_on`).
    ///
    /// A strip across the top carries the file's name and its controls — zoom
    /// for anything that zooms, "↗ desktop" and "✕ esc" for everything — and
    /// moves the square when dragged. No element here carries a gpui handler:
    /// each control records its flat rectangle as it paints ([`float_zone`]),
    /// and the pane's own press un-bends the pointer and looks it up.
    ///
    /// A clip is drawn over the square it covers, which is drawn first, dimmed
    /// and deaf: it records one zone, [`crate::docopen::FloatHit::Covered`],
    /// and none of its controls, so only the clip on top answers a press.
    pub(super) fn float_el(
        &self,
        th: &Theme,
        face: crate::workbench::Face,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let float = self.float.as_ref()?;
        if !float_shows_on(face) {
            return None;
        }
        let top = self.square_el(float, true, th, cx);
        Some(match float.below.as_deref() {
            None => top,
            Some(below) => div()
                .absolute()
                .inset_0()
                .child(self.square_el(below, false, th, cx))
                .child(top)
                .into_any_element(),
        })
    }

    /// One square, as [`Self::float_el`] draws it. `live` is the box on top:
    /// its strip, its controls and its body record the zones a press finds.
    /// The square under a clip is not live: it is drawn as it was, dimmed,
    /// with the single zone that swallows a press on it.
    fn square_el(
        &self,
        float: &FloatingDoc,
        live: bool,
        th: &Theme,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        use crate::docopen::FloatHit;
        let sk = crate::skin::for_theme(cx, th, th.grade.scale);
        // Read before the chrome theme stands in for `th`: the curve is the
        // pane's, the same `th.warp` its tube is registered with.
        let curved = doc_on_curved_tube(sk.shape.tube, th.crt, th.warp, th.crawl);
        let chrome = sk.chrome_theme(th);
        let th = &chrome;
        let s = crate::lang::current().strings();
        let r = self.square_rect(float);
        let view = float.view.read(cx);
        let name = view
            .target()
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let zoom = view.zoom_now();
        let clear = th.grade.doc_clear_at_edge();
        // A clear picture is one layer over the terminal. Markdown paints no
        // ground of its own, so without a veil its letters collide with the ones
        // behind it.
        let ground = if clear == 0.0 {
            1.0
        } else if view.target().kind == crate::docopen::DocKind::Markdown {
            1.0 - clear
        } else {
            0.0
        };
        let zones = self.float_zones.clone();
        // The zone a part of a live square records; a covered square records
        // none of its own.
        let zone = |hit: FloatHit| live.then(|| float_zone(zones.clone(), hit));
        let acc = th.accent;
        let button = |label: gpui::SharedString, hit: FloatHit| {
            div()
                .relative()
                .flex_none()
                .px(px(5.))
                .rounded(sk.capped(3.))
                .when(float.hover == Some(hit), |d| d.bg(acc.alpha(0.22)))
                .child(sk.control_text(&label))
                .children(zone(hit))
        };
        let mut strip = div()
            .relative()
            .flex_none()
            .h(px(crate::docopen::FLOAT_STRIP_H))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(4.))
            .border_b_1()
            .border_color(acc.alpha(0.4))
            .text_size(px(11.))
            .text_color(acc)
            // The controls stay readable however clear the document goes.
            .when(clear > 0.0, |d| d.bg(th.bg))
            // First, so every control recorded after it is found over it.
            .children(zone(FloatHit::Strip))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(gpui::SharedString::from(match float.note {
                        // Why this is a square when a split was asked for.
                        // In the strip, because TD has no toast and this is
                        // where the person is already looking.
                        Some(crate::docopen::FloatNote::FourPanes) => {
                            format!("{}{name} · {}", sk.control("☰ ", ""), s.float_four_panes)
                        }
                        None => format!("{}{name}", sk.control("☰ ", "")),
                    })),
            );
        if let Some(zoom) = zoom {
            let now: gpui::SharedString = match zoom {
                crate::docview::ImageZoom::Fit => s.float_fit.into(),
                crate::docview::ImageZoom::Scale(z) => format!("{:.0}%", z * 100.0).into(),
            };
            strip = strip
                .child(button(
                    sk.control("−", crate::lang::current().strings().parts.ctl_zoom_out)
                        .into(),
                    FloatHit::ZoomOut,
                ))
                .child(button(now, FloatHit::ZoomFit))
                .child(button(
                    sk.control("+", crate::lang::current().strings().parts.ctl_zoom_in)
                        .into(),
                    FloatHit::ZoomIn,
                ))
                .child(div().w(px(4.)));
        }
        strip = strip
            .child(button(s.float_split.into(), FloatHit::Split))
            .child(button(s.float_desktop.into(), FloatHit::Desktop))
            .child(button("✕ Esc".into(), FloatHit::Close));
        div()
            .absolute()
            .left(px(r.x))
            .top(px(r.y))
            .w(px(r.w))
            .h(px(r.h))
            .flex()
            .flex_col()
            .bg(th.bg.alpha(ground))
            .border_2()
            .border_color(th.accent)
            .rounded(sk.rad_raw(6.))
            .shadow(
                crate::float_shadows(th.accent, th.grade.doc_glow_at_edge())
                    .into_iter()
                    .map(|mut shadow| {
                        // A shadow fills the box it is cast from as well as the
                        // ground round it, so the ring and the lift would stand
                        // between a clear document and the terminal behind it.
                        shadow.color.a *= (1.0 - clear).powi(4);
                        shadow
                    })
                    .collect(),
            )
            .overflow_hidden()
            .map(|d| sk.chrome(sk.finish(d)))
            .child(strip)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .children(zone(FloatHit::Body))
                    .when(clear > 0.0, |d| d.opacity(1.0 - clear))
                    .children(
                        doc_zone_gains(th.grade.doc_grade(), curved)
                            .filter(|_| !self.lends(&float.view))
                            .map(doc_grade_zone),
                    )
                    .child(if self.lends(&float.view) {
                        being_read(th.text)
                    } else if clear > 0.0 {
                        // A cached view replays what it painted at the opacity
                        // it painted with, so a dragged dial would not move it.
                        gpui::AnyView::from(float.view.clone()).into_any_element()
                    } else {
                        gpui::AnyView::from(float.view.clone())
                            .cached(gpui::StyleRefinement::default().size_full())
                            .into_any_element()
                    }),
            )
            // The keys that work here, where the frame's header says them.
            .when(live && float.in_glow && !self.lends(&float.view), |d| {
                d.child(
                    div()
                        .relative()
                        .flex_none()
                        .h(px(crate::docopen::FLOAT_STRIP_H))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(acc.alpha(0.4))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(11.))
                        .text_color(th.text.alpha(0.6))
                        .when(clear > 0.0, |d| d.bg(th.bg))
                        .children(zone(FloatHit::Strip))
                        .child(if float.untouched {
                            s.ui.float_hand_first
                        } else {
                            s.ui.focus_read_keys
                        }),
                )
            })
            // Under a clip: dimmed, so the eye goes to the box on top, and
            // one zone over the whole of it that a press lands on and stops.
            .when(!live, |d| {
                d.child(div().absolute().inset_0().bg(gpui::hsla(0., 0., 0., 0.45)))
                    .child(float_zone(zones.clone(), FloatHit::Covered))
            })
            .into_any_element()
    }

    /// A square's contents: the document's view, and the subscription that
    /// brings its links back here. `fragment` names a heading to show once the
    /// document has been laid out.
    fn float_doc(
        target: crate::docopen::DocTarget,
        fragment: Option<String>,
        rect: crate::docopen::FloatRect,
        cx: &mut Context<Self>,
    ) -> FloatingDoc {
        let view = cx.new(|cx| crate::docview::DocumentView::new(target, cx));
        if let Some(fragment) = fragment {
            view.update(cx, |v, cx| v.show_fragment(fragment, cx));
        }
        Self::float_of(view, rect, cx)
    }

    /// A square around a view that already exists — a new one, or one carried
    /// across a replica repair — with this pane subscribed to its links.
    ///
    /// A carried view may have been lent to the FOCUS reader by the pane it
    /// came from, and a repair rebuilds that pane without closing the reader
    /// the proper way; so it is handed back here, where it arrives, and comes
    /// back at the zoom it was lent at.
    pub(super) fn float_of(
        view: gpui::Entity<crate::docview::DocumentView>,
        rect: crate::docopen::FloatRect,
        cx: &mut Context<Self>,
    ) -> FloatingDoc {
        view.update(cx, |v, cx| v.lend(false, cx));
        let links = cx.subscribe(&view, |pane, _, link: &crate::docview::FollowLink, cx| {
            pane.follow_doc_link(link, crate::docopen::DocSeat::Float, cx)
        });
        let gave_up = Self::hand_over_on_give_up(&view, cx);
        let send = Self::ask_to_send(&view, crate::docopen::DocSeat::Float, cx);
        let finished = Self::close_when_played_out(&view, cx);
        FloatingDoc::new(view, rect, links, gave_up, send, finished)
    }

    /// A square and the one it covers, back from a replica repair: the same
    /// views, subscribed again here on the pane that now owns them.
    pub(super) fn float_back(carry: FloatCarry, cx: &mut Context<Self>) -> FloatingDoc {
        let mut float = Self::float_of(carry.view, carry.rect, cx);
        float.note = carry.note;
        float.in_glow = carry.in_glow;
        float.untouched = carry.untouched;
        float.seated = carry.seated;
        float.lifted = carry.lifted;
        float.keys_to_agent = carry.keys_to_agent;
        float.below = carry.below.map(|b| Box::new(Self::float_back(*b, cx)));
        float
    }

    /// A clip that plays out closes, the way Escape closes it, and the square
    /// it was covering is on top again. Only the box on top closes: a view
    /// that finished somewhere else (a split, the FOCUS reader) is not this
    /// square's to close.
    fn close_when_played_out(
        view: &gpui::Entity<crate::docview::DocumentView>,
        cx: &mut Context<Self>,
    ) -> gpui::Subscription {
        cx.subscribe(view, |pane, view, _: &crate::docview::Finished, cx| {
            if pane.float.as_ref().is_some_and(|top| top.view == view) {
                pane.request_close_float(cx);
            }
        })
    }

    /// ↪ pressed in a document's notes bar goes to the workspace, which can
    /// see which agent pane the document sits beside.
    fn ask_to_send(
        view: &gpui::Entity<crate::docview::DocumentView>,
        seat: crate::docopen::DocSeat,
        cx: &mut Context<Self>,
    ) -> gpui::Subscription {
        cx.subscribe(view, move |_, _, ev: &crate::docview::SendNotes, cx| {
            cx.emit(SendNotesBeside {
                map: ev.map.clone(),
                unsaved: ev.unsaved,
                pictures: ev.pictures,
                seat,
            })
        })
    }

    /// Who ↪ on each of this pane's documents sends to — the floating
    /// square's and the Document face's — as the workspace works it out from
    /// the tab. Repaints only when either changes.
    pub(crate) fn set_notes_beside(
        &mut self,
        float: Option<String>,
        face: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.notes_beside != (float.clone(), face.clone()) {
            self.notes_beside = (float, face);
            cx.notify();
        }
    }

    /// What came of a ↪ on this pane's document, said in its notes bar.
    pub(crate) fn doc_said(
        &mut self,
        seat: crate::docopen::DocSeat,
        said: crate::docview::notes_ui::Said,
        cx: &mut Context<Self>,
    ) {
        let view = match seat {
            crate::docopen::DocSeat::Float => self.float.as_ref().map(|f| f.view.clone()),
            crate::docopen::DocSeat::Face => self.doc.as_ref().map(|d| d.view.clone()),
        };
        let sent = matches!(said, crate::docview::notes_ui::Said::Done(_));
        if let Some(view) = view {
            view.update(cx, |v, cx| v.notes_said(said, cx));
        }
        // ↪ means done: the notes went to the agent, so the floating document
        // they were written on goes too, and the FOCUS frame with it. Parker,
        // 2026-11-02: *"assume that send means done and close in a single
        // keystroke"*. A send that was refused keeps the document up, saying
        // why. The Document face is a face of the pane, not something opened
        // over it, so it stays.
        if sent && seat == crate::docopen::DocSeat::Float {
            if self.being_read && self.reading_view(cx).is_some() {
                cx.emit(CloseFocusRead);
                // Asked once, here: the frame noticing its document gone is
                // the same ask again.
                self.lent_to_read = false;
            }
            while self.float.is_some() {
                if !self.request_close_float(cx) {
                    break;
                }
            }
        }
    }

    /// The view is up but its engine cannot draw after all (a browser that
    /// will not start): the view keeps saying why, and the file goes to the
    /// desktop at once rather than waiting for somebody to ask for it there.
    fn hand_over_on_give_up(
        view: &gpui::Entity<crate::docview::DocumentView>,
        cx: &mut Context<Self>,
    ) -> gpui::Subscription {
        cx.subscribe(view, |_, view, why: &crate::docview::CannotShow, cx| {
            let path = view.read(cx).target().path.clone();
            open_with_system(&path.to_string_lossy());
            eprintln!(
                "terminal-delight: {}: {} Opened with the desktop.",
                path.display(),
                why.reason
            );
        })
    }

    /// A document with nothing on this machine to draw it — an HTML page with
    /// no engine, a video with no libmpv, a PDF with no poppler — goes to the
    /// desktop instead of into a square, and this says why. The sentence goes
    /// to TD's log and back to the caller; a short form of it goes on screen,
    /// in a chip on `row`, the painted row the click landed on. `None` for
    /// anything that can be drawn. Asked before a square is placed, so a
    /// machine without Chromium, mpv or poppler never opens one that could not
    /// fill, and no square exists to carry the words.
    fn engine_refused(
        &mut self,
        target: &crate::docopen::DocTarget,
        row: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let (sentence, short) = match target.kind {
            crate::docopen::DocKind::Html => {
                let why = crate::docview::html_ready(cx).err()?;
                (why.sentence(), why.short_reason())
            }
            crate::docopen::DocKind::Video | crate::docopen::DocKind::Audio => {
                let why = crate::docview::video_ready(cx).err()?;
                (why.sentence(), why.short_reason())
            }
            crate::docopen::DocKind::Pdf => {
                let why = crate::docview::pdf_ready(cx).err()?;
                (why.sentence(), why.short_reason())
            }
            crate::docopen::DocKind::Markdown | crate::docopen::DocKind::Image => return None,
        };
        open_with_system(&target.path.to_string_lossy());
        eprintln!("terminal-delight: {}: {sentence}", target.path.display());
        let s = crate::lang::current().strings();
        let chip = format!("{short} · {}", s.chip_opened_on_desktop);
        self.say(chip, row, cx);
        Some(sentence)
    }

    /// A link pressed inside a document, routed. `seat` is where the document
    /// that emitted it is sitting.
    ///
    /// A file TD can draw takes the document's place — the same square in the
    /// same spot, or the same pane's Document face — so reading a set of
    /// linked notes stays in one place beside the prompt. A web or mail
    /// address, or a local file TD does not draw, goes to the desktop, as
    /// ctrl+click on a path does. Any other scheme is refused: the decision is
    /// `docopen::link_route`. A heading in the same document never comes here;
    /// the view scrolls to it itself.
    ///
    /// A video or a sound is the exception in the square: pressed on a page,
    /// or linked from one, it opens as a clip over the page and takes nothing's place
    /// ([`Self::open_clip`]). On the Document face it still takes the page's
    /// place, as before; a clip over the face is not built yet.
    fn follow_doc_link(
        &mut self,
        link: &crate::docview::FollowLink,
        seat: crate::docopen::DocSeat,
        cx: &mut Context<Self>,
    ) {
        let doc = link
            .target
            .starts_with('/')
            .then(|| crate::docopen::drawable_document(std::path::Path::new(&link.target)))
            .flatten();
        match crate::docopen::link_route(&link.target, doc.is_some()) {
            crate::docopen::LinkRoute::Replace => {
                let Some(target) = doc else {
                    return;
                };
                // A brief linking to another brief, on a machine that cannot
                // draw one: the linked file goes to the desktop, and the
                // document that linked to it stays.
                if self.engine_refused(&target, None, cx).is_some() {
                    return;
                }
                if seat == crate::docopen::DocSeat::Float && target.kind.plays() {
                    self.open_clip(target, None, cx);
                    return;
                }
                // The old view is dropped here, and gives its textures back
                // as it goes, like any other close. Not while it holds notes
                // not yet saved: the first link says so and stays put.
                let current = match seat {
                    crate::docopen::DocSeat::Float => self.float.as_ref().map(|f| f.view.clone()),
                    crate::docopen::DocSeat::Face => self.doc.as_ref().map(|d| d.view.clone()),
                };
                if current.is_some_and(|view| view.update(cx, |doc, cx| doc.guard_close(cx))) {
                    cx.notify();
                    return;
                }
                match seat {
                    crate::docopen::DocSeat::Float => {
                        let Some((rect, in_glow, seated, lifted)) =
                            self.float.as_ref().map(|f| (f.rect, f.in_glow, f.seated, f.lifted))
                        else {
                            return;
                        };
                        // A link on the handover page is the plain click that
                        // opens a handover into the pane, and opening it is
                        // what clears its dot.
                        let opened = target.path.clone();
                        let mut next = Self::float_doc(target, link.fragment.clone(), rect, cx);
                        // A link followed while reading is still being read,
                        // unless it landed on something that is only looked at.
                        next.in_glow = in_glow && next.view.read(cx).target().kind.reads();
                        next.seated = seated;
                        next.lifted = lifted;
                        self.float = Some(next);
                        self.note_opened_path(&opened);
                    }
                    crate::docopen::DocSeat::Face => {
                        if self.doc.is_none() {
                            return;
                        }
                        self.show_document(target, None, cx);
                        if let (Some(fragment), Some(doc)) = (link.fragment.clone(), &self.doc) {
                            doc.view.update(cx, |v, cx| v.show_fragment(fragment, cx));
                        }
                    }
                }
                cx.notify();
            }
            crate::docopen::LinkRoute::Desktop => {
                let local = link
                    .target
                    .starts_with('/')
                    .then(|| std::path::Path::new(&link.target));
                // A file that is no longer there says so, here, rather than
                // handing the desktop a path it will fail on out of sight.
                if local.is_some_and(|p| !p.exists()) {
                    self.say(
                        crate::lang::current().strings().parts.pane_doc_file_gone.to_string(),
                        None,
                        cx,
                    );
                    return;
                }
                open_with_system(&link.target);
                if let Some(path) = local {
                    self.note_opened_path(path);
                }
            }
            crate::docopen::LinkRoute::Refuse => eprintln!(
                "terminal-delight: not following {} from a document: only files, web and mail links open",
                link.target
            ),
        }
    }

    /// `open_document` with placement "here": the document floats over this
    /// pane, as Alt+click on its path opens it, and the answer is the line
    /// `ctl doc here` would give. A square already showing the file is left as
    /// it is.
    ///
    /// **Only a person replaces a square.** This is the agent's road, so a
    /// square already up over the pane — showing anything else, with or
    /// without notes — is HELD: it stays exactly as it was, the file is kept
    /// as this pane's handover, where the artifact rail lists it, and the
    /// answer begins `held` so the agent knows nothing opened and does not ask
    /// again. Parker, 2026-10-22, after an agent's finished turn replaced the
    /// page he was writing a note in: *"definitely will not override the
    /// currently open glow pane"*. A clip is not held: it opens over the square
    /// and replaces nothing ([`Self::open_clip`]). A click, the rail and
    /// `ctl doc here` are a person's roads and go through
    /// [`Self::open_float`], which still replaces.
    pub(crate) fn open_here(
        &mut self,
        target: crate::docopen::DocTarget,
        cx: &mut Context<Self>,
    ) -> String {
        let pane = self
            .pane_id
            .map_or_else(|| "?".to_string(), |p| p.to_string());
        let wanted = std::fs::canonicalize(&target.path).unwrap_or_else(|_| target.path.clone());
        let showing = |v: &Self, cx: &App| {
            v.float_path(cx)
                .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
                == Some(wanted.clone())
        };
        if showing(self, cx) {
            return format!("ok float pane {pane} — it already shows this file");
        }
        if self.float.is_some() && !target.kind.plays() {
            let href = target.path.display().to_string();
            self.hand_over(None, href, crate::handover::Source::Declared, cx);
            return format!(
                "held pane {pane} — a square is already open over your pane, so this \
                 was not opened over it. It is kept as your handover: the person \
                 sees it on the artifact rail (📜) and opens it from there. Do not \
                 open it again."
            );
        }
        let reads = target.kind.reads();
        match self.open_float(target, None, cx) {
            Err(why) => format!("desktop {why}"),
            Ok(()) if showing(self, cx) => {
                // A page or a Markdown file is READ in the glow pane, whoever
                // opened it: it takes the reader's keys while this pane has the
                // keyboard, as a person's open does (`Layer::Reading`). Parker,
                // 2026-11-20: *"when I have a glow pane up, I expect focus to be
                // given to that glow pane so that when I press up and down
                // arrows … it actually interacts with that"*. The keyboard is
                // not moved here — an agent's open never pulls focus off the
                // pane a person is typing in. Pictures, PDFs and clips are not
                // read and still leave every key to the shell.
                if reads {
                    self.set_float_to_read(false, cx);
                    if let Some(float) = self.float.as_mut() {
                        float.untouched = true;
                    }
                }
                format!("ok float pane {pane}")
            }
            Ok(()) => "err the square over your pane holds notes not yet saved, so it stays — they have to be saved or dropped first".into(),
        }
    }

    /// A press in the FOCUS reader, with a modifier held, on character `col` of
    /// a `line` of the text the reader shows of this pane. The grid's click
    /// table decides it, as it does a press on the screen: Alt on a document
    /// floats it over this pane (a second Alt on the one showing splits it),
    /// Ctrl+Alt opens it beside, Shift reveals a file, and Shift or Ctrl on
    /// anything else hands it to the desktop. A path is read against this
    /// pane's folder, as a path on its screen is.
    ///
    /// The reader had no link of its own: an Alt+click there started a
    /// selection, so a path that opened from the screen did nothing from the
    /// reader drawn over it.
    pub(crate) fn reader_click(
        &mut self,
        line: &str,
        col: usize,
        mods: crate::docopen::Mods,
        cx: &mut Context<Self>,
    ) -> ReaderClick {
        use crate::docopen::ClickIntent;
        let cwd = self.runtime().cwd;
        let link = line_link(line, col, cwd.as_deref(), |p| {
            std::path::Path::new(p).exists()
        });
        let revealable = link.as_deref().and_then(reveal_target);
        let doc = mods
            .alt
            .then(|| link.as_deref().and_then(|l| self.document_of(l)))
            .flatten();
        let intent = crate::docopen::click_intent(
            mods,
            doc.is_some(),
            false,
            link.is_some(),
            revealable.is_some(),
            false,
        );
        match (intent, doc) {
            (ClickIntent::OpenHere, Some(target)) => {
                let floating = self.float_path(cx);
                if crate::docopen::promotes(floating.as_deref(), &target.path) {
                    self.promote_float(cx);
                    ReaderClick::Opened
                } else {
                    match self.open_to_read(target, None, cx) {
                        Ok(()) => ReaderClick::Opened,
                        // HTML with no engine, already on its way to the desktop.
                        Err(_) => ReaderClick::Handed,
                    }
                }
            }
            (ClickIntent::OpenBeside, Some(target)) => {
                self.request_beside(target, None, crate::docopen::Asker::Click, None, cx);
                ReaderClick::Opened
            }
            (ClickIntent::Reveal, _) => match revealable {
                Some(item) => {
                    reveal_with_system(&item);
                    ReaderClick::Handed
                }
                None => ReaderClick::Pass,
            },
            (ClickIntent::OpenWithDesktop, _) => match link {
                Some(target) => {
                    open_with_system(&target);
                    ReaderClick::Handed
                }
                None => ReaderClick::Pass,
            },
            _ => ReaderClick::Pass,
        }
    }

    /// Whether a floating square is open on this pane.
    /// The grade the FOCUS reader draws `view` with, when `view` is this pane's
    /// square. Its body is not painted here while it is lent, so the reader
    /// measures the rect instead.
    pub(crate) fn lent_grade_zone(
        &self,
        view: &gpui::Entity<crate::docview::DocumentView>,
        cx: &App,
    ) -> Option<impl IntoElement> {
        self.lent_square(view)
            .then(|| self.resolved_theme(cx).grade.doc_grade())
            .flatten()
            .map(doc_grade_zone)
    }

    /// The halo the FOCUS reader wears round `view`, when `view` is this pane's
    /// square: its own dial travels with it. `None` leaves the frame's.
    pub(crate) fn lent_glow(
        &self,
        view: &gpui::Entity<crate::docview::DocumentView>,
        cx: &App,
    ) -> Option<f32> {
        self.lent_square(view)
            .then(|| self.resolved_theme(cx).grade.doc_glow_at_edge())
    }

    /// Whether `view` is this pane's square, or the one under its clip.
    fn lent_square(&self, view: &gpui::Entity<crate::docview::DocumentView>) -> bool {
        self.float.as_ref().is_some_and(|float| {
            float.view == *view
                || float
                    .below
                    .as_ref()
                    .is_some_and(|below| below.view == *view)
        })
    }

    pub(crate) fn has_float(&self) -> bool {
        self.float.is_some()
    }

    /// Scroll the floating document by `dy` logical pixels, down when
    /// positive, as a wheel over it would.
    /// `ctl doc page` on the floating square.
    pub(crate) fn float_page_probe(&self, cx: &App) -> Option<String> {
        self.float
            .as_ref()
            .and_then(|f| f.view.read(cx).page_probe())
    }

    /// `ctl doc press` and `ctl doc hover` on the floating square.
    pub(crate) fn float_page_input(
        &mut self,
        press: bool,
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let view = self
            .float
            .as_ref()
            .map(|f| f.view.clone())
            .ok_or("no floating document")?;
        view.update(cx, |doc, cx| doc.page_input(press, x, y, cx))
    }

    pub(crate) fn scroll_float(&mut self, dy: f32, cx: &mut Context<Self>) {
        if let Some(view) = self.float.as_ref().map(|f| f.view.clone()) {
            let delta = gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-dy)));
            view.update(cx, |doc, cx| doc.wheel(delta, cx));
        }
    }

    /// Close the floating square the way a person means it. A square holding
    /// notes not yet saved is kept once, saying so in its bar, and goes on the
    /// next ask. Every deliberate close comes through here — the ✕, `ctl doc
    /// close`, an Alt+click or a link that would put another document in its
    /// place, a split of a file already split — as Escape already did. Only a
    /// pane or tab closing drops it without asking. Answers whether it closed.
    ///
    /// It closes the box on top. A clip that closes, by any of these or by
    /// playing out, puts the square it covered back on top, and the next ask
    /// is that square's.
    pub(crate) fn request_close_float(&mut self, cx: &mut Context<Self>) -> bool {
        let kept = self
            .float
            .as_ref()
            .map(|f| f.view.clone())
            .is_some_and(|view| view.update(cx, |doc, cx| doc.guard_close(cx)));
        if kept {
            cx.notify();
            return false;
        }
        self.close_float(cx)
    }

    /// Close the floating square on top, unsaved notes and all, and put back
    /// the square it was covering, if it was a clip over one. Answers whether
    /// one was open. Callers that a person drives go through
    /// [`Self::request_close_float`] instead.
    pub(crate) fn close_float(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(mut top) = self.float.take() else {
            return false;
        };
        self.float = top.below.take().map(|below| *below);
        cx.notify();
        true
    }

    /// Say in the square's strip why it is a square: a split was asked for
    /// and the tab has no room for one.
    pub(crate) fn note_float(&mut self, note: crate::docopen::FloatNote, cx: &mut Context<Self>) {
        if let Some(float) = self.float.as_mut() {
            float.note = Some(note);
            cx.notify();
        }
    }

    /// Take the square down and hand back its view, alive: the view is on
    /// its way to a pane of its own. Nothing is released — the texture goes
    /// with the view, and the view is still wanted. A clip split off this way
    /// leaves the square it was covering on top.
    pub(crate) fn release_float(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Entity<crate::docview::DocumentView>> {
        let mut float = self.float.take()?;
        self.float = float.below.take().map(|below| *below);
        cx.notify();
        Some(float.view)
    }

    /// The path the floating square is showing, if one is up.
    pub(crate) fn float_path(&self, cx: &App) -> Option<std::path::PathBuf> {
        let float = self.float.as_ref()?;
        Some(float.view.read(cx).target().path.clone())
    }

    /// Ask for the floating square to become a pane beside this one — its
    /// "⇲ split", or a second Alt+click on its path. The square stays up
    /// until the workspace answers: the view moves into the new pane, or, at
    /// four panes, the square stays and says why.
    pub(super) fn promote_float(&mut self, cx: &mut Context<Self>) {
        let Some(float) = self.float.as_ref() else {
            return;
        };
        let view = float.view.clone();
        let target = view.read(cx).target().clone();
        cx.emit(OpenDoc {
            target,
            carry: Some(view),
            by: crate::docopen::Asker::Float,
            row: None,
            reply: None,
        });
    }

    /// Ask the workspace to open `target` in a pane beside this one. See
    /// [`OpenDoc`] for what it may answer instead.
    pub(crate) fn request_beside(
        &mut self,
        target: crate::docopen::DocTarget,
        row: Option<usize>,
        by: crate::docopen::Asker,
        reply: Option<std::sync::mpsc::Sender<String>>,
        cx: &mut Context<Self>,
    ) {
        // The split asks the same question the square does, before any pane
        // is made: an HTML file with no engine goes to the desktop instead.
        if let Some(why) = self.engine_refused(&target, row, cx) {
            if let Some(reply) = reply {
                let _ = reply.send(format!("desktop {why}"));
            }
            return;
        }
        cx.emit(OpenDoc {
            target,
            carry: None,
            by,
            row,
            reply,
        });
    }

    // ── the Document face ───────────────────────────────────────────────────
    //
    // A pane opened to show a document: Ctrl+Alt+click on a path, or a square
    // promoted to a split. The view fills the pane's screen, bent with the
    // glass like everything else on it, and every press, move, wheel and key
    // reaches it through the pane — un-bent through the tube's inverse, the
    // way the bench and the square are reached. The shell the pane was made
    // with keeps running underneath, alt+k away.

    /// Put a document on this pane's Document face, and the face with it.
    ///
    /// **The only way onto the face.** The document and the face are set
    /// together here, so a pane on the Document face always has something to
    /// show; [`Self::set_face`] refuses the face to a pane without one.
    ///
    /// `carry` is a floating square's view being promoted: it is moved in and
    /// re-seated, never opened again, so its zoom, its place and its decoded
    /// pixels come with it. Without one, the file is opened here.
    pub(crate) fn show_document(
        &mut self,
        target: crate::docopen::DocTarget,
        carry: Option<gpui::Entity<crate::docview::DocumentView>>,
        cx: &mut Context<Self>,
    ) {
        let view = match carry {
            Some(view) => view,
            None => {
                let target = target.clone();
                cx.new(|cx| crate::docview::DocumentView::new(target, cx))
            }
        };
        // A view carried here — a promoted square, or a repaired replica's —
        // may have been lent to the reader where it was; it arrives handed
        // back, as `float_of` hands back one it is given.
        view.update(cx, |v, cx| {
            v.lend(false, cx);
            v.set_seat(crate::docopen::DocSeat::Face, cx)
        });
        let links = cx.subscribe(&view, |pane, _, link: &crate::docview::FollowLink, cx| {
            pane.follow_doc_link(link, crate::docopen::DocSeat::Face, cx)
        });
        let gave_up = Self::hand_over_on_give_up(&view, cx);
        let send = Self::ask_to_send(&view, crate::docopen::DocSeat::Face, cx);
        self.doc = Some(DocFace {
            view,
            target,
            _links: links,
            _gave_up: Some(gave_up),
            _send: send,
        });
        self.doc_holding = false;
        self.bench.set_face(crate::workbench::Face::Document);
        cx.notify();
    }

    /// Explicit visibility from the workspace also covers tab switches. A
    /// document still visible under a floating clip remains resident.
    pub(crate) fn document_visibility(&mut self, shown: bool, cx: &mut Context<Self>) {
        if let Some(doc) = &self.doc {
            let on = shown && self.bench.face() == crate::workbench::Face::Document;
            doc.view.update(cx, |v, cx| v.visible(on, cx));
        }
        let mut float = self.float.as_ref();
        let on = shown;
        while let Some(doc) = float {
            doc.view.update(cx, |v, cx| v.visible(on, cx));
            float = doc.below.as_deref();
        }
    }

    /// Only the top document counts; a clip or the FOCUS frame covers its source.
    pub(crate) fn document_exposure(
        &mut self,
        active: bool,
        in_reader: bool,
        cx: &mut Context<Self>,
    ) {
        let chosen = if in_reader {
            if self.lent_clip.is_some() {
                None
            } else {
                self.lent_view().map(|v| v.entity_id())
            }
        } else if self.being_read {
            None
        } else if float_shows_on(self.bench.face()) && self.float.is_some() {
            self.float.as_ref().map(|d| d.view.entity_id())
        } else if self.bench.face() == crate::workbench::Face::Document {
            self.doc.as_ref().map(|d| d.view.entity_id())
        } else {
            None
        };
        if let Some(doc) = &self.doc {
            doc.view.update(cx, |v, cx| {
                v.exposure(active && chosen == Some(cx.entity_id()), cx)
            });
        }
        let mut float = self.float.as_ref();
        while let Some(doc) = float {
            doc.view.update(cx, |v, cx| {
                v.exposure(active && chosen == Some(cx.entity_id()), cx)
            });
            float = doc.below.as_deref();
        }
    }

    /// The file this pane's Document face shows, if it has one.
    pub(crate) fn document_path(&self) -> Option<&std::path::Path> {
        self.doc.as_ref().map(|d| d.target.path.as_path())
    }

    /// The document this pane shows, for the layout file: its path, and where
    /// the page is scrolled as a fraction of it. The scroll is `None` when it
    /// was never measured — an image, or a page not laid out yet — and stays
    /// `None` rather than being written as the top.
    pub(crate) fn saved_document(&self, cx: &App) -> Option<(String, Option<f32>)> {
        let doc = self.doc.as_ref()?;
        let scroll = doc.view.read(cx).scroll().map(|s| s.top);
        Some((doc.target.path.to_string_lossy().into_owned(), scroll))
    }

    /// Put a saved document back on this pane after a restart.
    ///
    /// Classified by its name alone, because the file may not be there: a
    /// missing file keeps its pane and its face, and the view says it cannot
    /// read it. "Not there right now" — an unmounted drive, a branch switched
    /// away — is a different fact from "never was a document", and turning the
    /// pane back into a shell would throw the difference away. A path whose
    /// name is not a document TD draws was not written by this build, and the
    /// leaf stays a terminal.
    pub(crate) fn restore_document(
        &mut self,
        path: &str,
        scroll: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        let path = std::path::PathBuf::from(path);
        let Some(kind) = crate::docopen::doc_kind_by_name(&path) else {
            eprintln!(
                "terminal-delight: a saved pane named {} as its document, which is not a kind TD draws; it comes back as its terminal",
                path.display()
            );
            return;
        };
        self.show_document(crate::docopen::DocTarget { path, kind }, None, cx);
        // Nobody clicked: a brief that cannot be drawn after a restart says
        // why in its pane, and no browser window opens by itself; a video
        // waits paused, and no sound starts by itself either.
        if let Some(doc) = self.doc.as_mut() {
            doc._gave_up = None;
            doc.view.update(cx, |v, _| v.hold());
        }
        if let (Some(top), Some(doc)) = (scroll, self.doc.as_ref()) {
            let at = crate::docopen::DocScroll { top };
            doc.view.update(cx, |v, cx| v.restore_scroll(at, cx));
        }
    }

    /// The Document face's view, when that face is the one showing.
    pub(super) fn doc_on_face(&self) -> Option<&DocFace> {
        (self.bench.face() == crate::workbench::Face::Document)
            .then_some(self.doc.as_ref())
            .flatten()
    }

    /// A pointer, un-bent through the tube and made relative to the Document
    /// face's view. `None` before the view has painted.
    fn doc_face_local(&self, pos: gpui::Point<Pixels>) -> Option<gpui::Point<Pixels>> {
        let (vx, vy, _, _) = self.doc_rect.get()?;
        let screen = self.tube_rect()?;
        let (k1, k2) = self.warp_k;
        let (fx, fy) = crate::workbench::unwarp(screen, k1, k2, f32::from(pos.x), f32::from(pos.y));
        Some(gpui::point(px(fx - vx), px(fy - vy)))
    }

    /// A press on the Document face. Every press there is the document's,
    /// whatever it lands on: the grid behind it is hidden, so a selection
    /// started there is one nobody could see, and the right-click tray would
    /// offer the hidden terminal's links and a paste into its shell.
    pub(super) fn doc_face_press(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(view) = self.doc_on_face().map(|d| d.view.clone()) else {
            return false;
        };
        if ev.button == MouseButton::Left {
            if let Some(at) = self.doc_face_local(ev.position) {
                let mods = ev.modifiers;
                self.doc_holding = view.update(cx, |v, cx| v.press(at, mods, window, cx));
            }
        }
        true
    }

    /// The pointer moved while the Document face's view is held. Answers
    /// whether the move was the document's.
    pub(super) fn doc_face_drag_move(
        &mut self,
        ev: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.doc_holding {
            return false;
        }
        if ev.pressed_button != Some(MouseButton::Left) {
            self.doc_face_release(cx);
            return false;
        }
        let (Some(view), Some(at)) = (
            self.doc_on_face().map(|d| d.view.clone()),
            self.doc_face_local(ev.position),
        ) else {
            return true;
        };
        view.update(cx, |v, cx| v.drag(at, cx));
        true
    }

    /// The left button came up over, or away from, a held Document face.
    pub(super) fn doc_face_release(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.doc_holding) {
            return false;
        }
        if let Some(doc) = self.doc.as_ref() {
            doc.view.update(cx, |v, cx| v.release(cx));
        }
        true
    }

    /// A key the floating square was routed. The document is asked first —
    /// the note box, then a brief's own dialog — and what it declines is
    /// either [`crate::keylayer::glow_chord`], which turns the document, or
    /// Escape, which closes the square.
    pub(super) fn float_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        let Some(view) = self.float.as_ref().map(|f| f.view.clone()) else {
            return Handled::Consumed;
        };
        if view.update(cx, |doc, cx| doc.key(ks, cx)) {
            return Handled::Consumed;
        }
        let m = &ks.modifiers;
        match crate::keylayer::glow_chord(&ks.key, m.control, m.shift, m.alt) {
            Some(mv) => view.update(cx, |doc, cx| doc.glow(mv, cx)),
            None => {
                self.request_close_float(cx);
            }
        }
        Handled::Consumed
    }

    /// A key on a page or Markdown file being read, in the FOCUS frame or the
    /// glow pane ([`crate::keylayer::Layer::Reading`]). Always consumed: nothing typed
    /// while reading reaches the shell. The document is asked first, so the
    /// note box takes its typing, a brief's dialog its Escape, and ↪ its
    /// chord; then [`crate::keylayer::read_key`] says what the key does.
    ///
    /// Escape puts away one thing a press: the selection, then a clip
    /// playing over the page, then the document, with its frame if it has one.
    ///
    /// A page an agent opened writes no note and no stamp from the keyboard
    /// until a hand has been on it ([`crate::keylayer::reading_hand`], a press
    /// or a wheel turn on it). On 2026-11-25 `]` and `c`, typed at one in a
    /// real window, saved an approval nobody had given.
    pub(super) fn reading_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        use crate::docview::{notes_ui::Pick, ReadAct, ZoomStep};
        use crate::keylayer::{GlowMove, Paging, ReadKey};
        let Some(view) = self.reading_view(cx) else {
            return Handled::Consumed;
        };
        if view.update(cx, |v, cx| v.key(ks, cx)) {
            return Handled::Consumed;
        }
        let m = &ks.modifiers;
        let Some(key) = crate::keylayer::read_key(&ks.key, m.control, m.shift, m.alt) else {
            return Handled::Consumed;
        };
        // A page an agent opened over a prompt somebody may be typing: its
        // letters move the page and mark nothing until a key nobody types in a
        // prompt, or the pointer, shows the person is reading it. In the frame
        // a person brought it up, which is that already.
        if self.being_read || crate::keylayer::reading_hand(&ks.key, m.alt) {
            self.take_hand();
        } else if key.marks() && self.float_untouched() {
            return Handled::Consumed;
        }
        let act = |a: ReadAct, cx: &mut Context<Self>| {
            view.update(cx, |v, cx| v.read_act(a, cx));
        };
        match key {
            ReadKey::Line(d) => view.update(cx, |v, cx| v.glow(GlowMove::Step(d), cx)),
            ReadKey::Page(d) => view.update(cx, |v, cx| v.glow(GlowMove::Page(d), cx)),
            ReadKey::End(d) => {
                let to = if d < 0 { Paging::Top } else { Paging::Bottom };
                view.update(cx, |v, cx| v.page(to, cx));
            }
            ReadKey::Target(d) => act(ReadAct::Pick(Pick::Target(d)), cx),
            ReadKey::Decision(d) => act(ReadAct::Pick(Pick::Decision(d)), cx),
            ReadKey::Note => act(ReadAct::Note, cx),
            ReadKey::Concur => act(ReadAct::Concur, cx),
            ReadKey::CopyMap => act(ReadAct::CopyMap, cx),
            // Taken by the view above when its bar draws ↪; with no agent
            // beside the document there is nobody to send to.
            ReadKey::Send => {}
            ReadKey::ZoomIn => {
                view.update(cx, |v, cx| v.zoom(ZoomStep::In, cx));
            }
            ReadKey::ZoomOut => {
                view.update(cx, |v, cx| v.zoom(ZoomStep::Out, cx));
            }
            ReadKey::Fit => {
                view.update(cx, |v, cx| v.zoom(ZoomStep::Fit, cx));
            }
            ReadKey::Actual => {
                view.update(cx, |v, cx| v.zoom(ZoomStep::Actual, cx));
            }
            ReadKey::Escape => {
                let clip_up = self
                    .float
                    .as_ref()
                    .is_some_and(|top| top.view != view && top.below.is_some());
                if view.update(cx, |v, cx| v.read_act(ReadAct::Unselect, cx)) {
                } else if clip_up || !self.being_read {
                    self.request_close_float(cx);
                } else {
                    cx.emit(CloseFocusRead);
                }
            }
        }
        cx.notify();
        Handled::Consumed
    }

    /// A key on the Document face. Always consumed: the face's own keys move
    /// the document, and every other key stops here rather than typing into
    /// a shell nobody can see. `keylayer` has already let the window's and
    /// the pane's chords past, and alt+k with them.
    pub(super) fn doc_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        use crate::docopen::DocKey;
        use crate::docview::ZoomStep;
        let Some(view) = self.doc_on_face().map(|d| d.view.clone()) else {
            return Handled::Consumed;
        };
        // The document first: Escape puts away a brief's own dialog.
        if view.update(cx, |v, cx| v.key(ks, cx)) {
            return Handled::Consumed;
        }
        let m = &ks.modifiers;
        // The floating square's chords move the face's document too, so a
        // brief reads the same way in either seat.
        if let Some(mv) = crate::keylayer::glow_chord(&ks.key, m.control, m.shift, m.alt) {
            view.update(cx, |v, cx| v.glow(mv, cx));
            return Handled::Consumed;
        }
        let Some(key) =
            crate::docopen::doc_face_key(&ks.key, m.alt, m.control, m.platform, m.shift)
        else {
            return Handled::Consumed;
        };
        view.update(cx, |v, cx| match key {
            DocKey::Fit => {
                v.zoom(ZoomStep::Fit, cx);
            }
            DocKey::Actual => {
                v.zoom(ZoomStep::Actual, cx);
            }
            DocKey::ZoomIn => {
                v.zoom(ZoomStep::In, cx);
            }
            DocKey::ZoomOut => {
                v.zoom(ZoomStep::Out, cx);
            }
            DocKey::Pan(dx, dy) => {
                v.wheel(gpui::ScrollDelta::Pixels(point(px(dx), px(dy))), cx);
            }
            // By the view's own height, which is the reader's glass while the
            // view is lent to it and this face's box otherwise.
            DocKey::Page(dir) => {
                use crate::keylayer::Paging;
                let paging = if dir < 0 {
                    Paging::PageUp
                } else {
                    Paging::PageDown
                };
                v.page(paging, cx);
            }
        });
        Handled::Consumed
    }

    /// The Document face's view, filling the screen inside the same padding
    /// the grid keeps off the bent edges, with a canvas that records where it
    /// landed so a press can be made relative to it. Nothing here listens.
    /// While the view is lent to the FOCUS reader, the face says so in `ink`
    /// instead of drawing it.
    pub(super) fn doc_face_el(&self, pad: (f32, f32), ink: gpui::Hsla) -> Option<gpui::AnyElement> {
        let doc = self.doc_on_face()?;
        let store = self.doc_rect.clone();
        let body = if self.lends(&doc.view) {
            being_read(ink)
        } else {
            gpui::AnyView::from(doc.view.clone())
                .cached(gpui::StyleRefinement::default().size_full())
                .into_any_element()
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .px(px(pad.0))
                .py(px(pad.1))
                .child(
                    div()
                        .relative()
                        .size_full()
                        .child(
                            canvas(
                                move |bounds, _window, _cx| {
                                    store.set(Some((
                                        f32::from(bounds.origin.x),
                                        f32::from(bounds.origin.y),
                                        f32::from(bounds.size.width),
                                        f32::from(bounds.size.height),
                                    )));
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .child(body),
                )
                .into_any_element(),
        )
    }

    /// Which part of the floating square a pointer is on as the glass shows
    /// it, and the flat point it un-bent to. `None` when no square is up, or
    /// the face is not the terminal's, or the pointer is off the square.
    ///
    /// Through the warp's inverse, like the bench: the square is drawn inside
    /// the bent tube, and gpui would hit-test its flat layout box and miss.
    pub(super) fn float_hit(
        &self,
        pos: gpui::Point<Pixels>,
    ) -> Option<(crate::docopen::FloatZone, (f32, f32))> {
        let float = self.float.as_ref()?;
        if !float_shows_on(self.bench.face()) {
            return None;
        }
        let hit = float_hit_through_glass(
            self.tube_rect()?,
            self.warp_k,
            self.square_rect(float),
            &self.float_zones.borrow(),
            (f32::from(pos.x), f32::from(pos.y)),
        );
        if std::env::var_os("TD_HITDEBUG").is_some() {
            eprintln!(
                "[float-hit] pointer=({:.1},{:.1}) k=({:.3},{:.3}) zones={} -> {:?}",
                f32::from(pos.x),
                f32::from(pos.y),
                self.warp_k.0,
                self.warp_k.1,
                self.float_zones.borrow().len(),
                hit.map(|(z, flat)| (z.hit, flat))
            );
        }
        hit
    }

    /// A person's hand on the square: what it shows may now be marked from the
    /// keyboard, as any page a person opened may.
    fn take_hand(&mut self) {
        let mut float = self.float.as_mut();
        while let Some(f) = float {
            f.untouched = false;
            float = f.below.as_deref_mut();
        }
    }

    /// The page being read is an agent's, and nobody's hand has been on it.
    fn float_untouched(&self) -> bool {
        let mut float = self.float.as_ref();
        while let Some(f) = float {
            if f.untouched {
                return true;
            }
            float = f.below.as_deref();
        }
        false
    }

    /// A press on the floating square: one of its controls, its strip, or the
    /// document in it. Every press on the square is the square's, whatever it
    /// lands on, so none of them starts a selection in the grid behind it.
    pub(super) fn float_press(
        &mut self,
        zone: crate::docopen::FloatZone,
        flat: (f32, f32),
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::docopen::FloatHit;
        use crate::docview::ZoomStep;
        let Some(placed) = self.float.as_ref().map(|f| self.square_rect(f)) else {
            return;
        };
        let Some(float) = self.float.as_mut() else {
            return;
        };
        float.untouched = false;
        float.keys_to_agent = false;
        let view = float.view.clone();
        match zone.hit {
            FloatHit::Close => {
                self.request_close_float(cx);
            }
            FloatHit::Split => {
                self.promote_float(cx);
            }
            FloatHit::Desktop => {
                let path = view.read(cx).target().path.to_string_lossy().into_owned();
                open_with_system(&path);
            }
            FloatHit::ZoomOut | FloatHit::ZoomFit | FloatHit::ZoomIn => {
                let step = match zone.hit {
                    FloatHit::ZoomOut => ZoomStep::Out,
                    FloatHit::ZoomIn => ZoomStep::In,
                    _ => ZoomStep::FitOrActual,
                };
                view.update(cx, |v, cx| v.zoom(step, cx));
                // The strip's label reads the zoom, and the strip is ours.
                cx.notify();
            }
            FloatHit::Strip => {
                float.drag = Some(crate::docopen::FloatDrag::new(flat, placed));
            }
            FloatHit::Resize(edges) => {
                float.drag = Some(crate::docopen::FloatDrag::resize(flat, placed, edges));
            }
            FloatHit::Body => {
                let at = gpui::point(px(flat.0 - zone.x), px(flat.1 - zone.y));
                let mods = ev.modifiers;
                float.holding = view.update(cx, |v, cx| v.press(at, mods, window, cx));
            }
            // The page under a clip: taken, so it starts no selection in the
            // grid behind it, and nothing else. The clip is what is live.
            FloatHit::Covered => {}
        }
    }

    /// The pointer moved while the strip or the document is held. Answers
    /// whether the move was the square's, so the grid's own drag code does
    /// not also run and build a selection nobody can see.
    pub(super) fn float_drag_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let Some(float) = self.float.as_ref() else {
            return false;
        };
        if float.drag.is_none() && !float.holding {
            return false;
        }
        // A release outside the window can go missing entirely; the next move
        // with no button held is proof it happened.
        if ev.pressed_button != Some(MouseButton::Left) {
            self.float_drag_end(cx);
            return false;
        }
        let Some(screen) = self.tube_rect() else {
            return true;
        };
        let (k1, k2) = self.warp_k;
        let flat = crate::workbench::unwarp(
            screen,
            k1,
            k2,
            f32::from(ev.position.x),
            f32::from(ev.position.y),
        );
        let body = self
            .float_zones
            .borrow()
            .iter()
            .rev()
            .find(|z| z.hit == crate::docopen::FloatHit::Body)
            .copied();
        let Some(float) = self.float.as_mut() else {
            return false;
        };
        if let Some(drag) = float.drag.as_mut() {
            let rect = crate::docopen::drag_to(drag, flat, screen.2, screen.3);
            if rect != float.rect {
                float.rect = rect;
                float.seated = false;
                float.lifted = false;
                cx.notify();
            }
        } else if let Some(body) = body {
            let at = gpui::point(px(flat.0 - body.x), px(flat.1 - body.y));
            float.view.update(cx, |v, cx| v.drag(at, cx));
        }
        true
    }

    /// The left button came up: a strip drag or a held document lets go.
    /// Answers whether either was in progress.
    pub(super) fn float_drag_end(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(float) = self.float.as_mut() else {
            return false;
        };
        let was_dragging = float.drag.take().is_some();
        let was_holding = std::mem::take(&mut float.holding);
        if was_holding {
            float.view.update(cx, |v, cx| v.release(cx));
        }
        was_dragging || was_holding
    }

    /// The left button came up somewhere other than this pane. gpui hands a
    /// pane its mouse-up only while the pointer is over it, and a square
    /// dragged hard against an edge leaves the pointer outside; without this
    /// the square would stay stuck to the pointer when it came back.
    pub(super) fn on_float_release_out(
        &mut self,
        ev: &MouseUpEvent,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.float_drag_end(cx);
        self.doc_face_release(cx);
        self.program_mouse_up(ev.position, ev.modifiers);
    }

    /// The pointer's shape over the square's edges: a resize arrow while the
    /// un-bent pointer is in an edge's grip, or while a resize is held. Asked
    /// against a hitbox covering the whole screen, the bench's pointer-hook
    /// pattern, because a cursor asked for by the square's own layout box
    /// would sit where gpui laid the square out, not where the glass shows it.
    pub(super) fn float_resize_cursor(&self) -> Option<gpui::AnyElement> {
        let float = self.float.as_ref()?;
        let edges = match (float.drag.and_then(|d| d.edges), float.hover) {
            (Some(e), _) => e,
            (None, Some(crate::docopen::FloatHit::Resize(e))) => e,
            _ => return None,
        };
        let style = resize_cursor(edges);
        Some(
            div()
                .absolute()
                .inset_0()
                .child(
                    canvas(
                        |bounds, window, _cx| {
                            window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal)
                        },
                        move |_bounds, hitbox, window, _cx| {
                            window.set_cursor_style(style, &hitbox);
                        },
                    )
                    .size_full(),
                )
                .into_any_element(),
        )
    }

    /// The pointer moved over the square: remember which control it is on, so
    /// that control can say so. Notifies only on a change.
    pub(super) fn float_hover(&mut self, pos: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        if self.float.is_none() {
            return;
        }
        let over = self.float_hit(pos).map(|(z, _)| z.hit).filter(|h| {
            !matches!(
                h,
                crate::docopen::FloatHit::Strip
                    | crate::docopen::FloatHit::Body
                    | crate::docopen::FloatHit::Covered
            )
        });
        if let Some(float) = self.float.as_mut() {
            if float.hover != over {
                float.hover = over;
                cx.notify();
            }
        }
    }

    /// Tell a document where the pointer is over it, un-bent through the
    /// tube and made relative to the view, or that it is not over it. The
    /// view repaints only when that changes what it draws.
    pub(super) fn doc_hover(&mut self, pos: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(view) = self.float.as_ref().map(|f| f.view.clone()) {
            let at = self
                .float_hit(pos)
                .filter(|(z, _)| z.hit == crate::docopen::FloatHit::Body)
                .map(|(z, flat)| gpui::point(px(flat.0 - z.x), px(flat.1 - z.y)));
            view.update(cx, |v, cx| v.hover(at, cx));
        }
        if let Some(view) = self.doc_on_face().map(|d| d.view.clone()) {
            let at = self.doc_face_local(pos);
            view.update(cx, |v, cx| v.hover(at, cx));
        }
    }

    /// Alt held or let go: the documents on this pane — the floating
    /// square's and the Document face's — outline everything that takes a
    /// note while the pointer is over them, so a press on any of it adds one.
    /// A bare Alt only; Alt with Ctrl or Super is some other chord.
    pub(super) fn doc_alt(&mut self, mods: &gpui::Modifiers, cx: &mut Context<Self>) {
        let held = mods.alt && !mods.control && !mods.platform;
        let float = self.float.as_ref().map(|f| f.view.clone());
        let face = self.doc_on_face().map(|d| d.view.clone());
        for view in [float, face].into_iter().flatten() {
            view.update(cx, |v, cx| v.reveal(held, cx));
        }
    }

    /// What the document on this pane — the floating square's, else the
    /// Document face's — shows of a brief's notes, as one line of JSON for
    /// the control socket. An error sentence when there is none to ask.
    pub(crate) fn doc_notes(&self, cx: &App) -> Result<String, String> {
        let view = self
            .float
            .as_ref()
            .map(|f| f.view.clone())
            .or_else(|| self.doc_on_face().map(|d| d.view.clone()))
            .ok_or("no document is open on this pane")?;
        let report = view
            .read(cx)
            .notes_report()
            .ok_or("the document is not a laid-out HTML page yet")?;
        Ok(report.to_string())
    }

    /// Every document open on this pane, for the MCP snapshot: the floating
    /// square's, and the Document face's while that face is the one showing —
    /// the same two [`Self::doc_notes`] reads, and the same report, so the map
    /// `document_notes` hands an agent is the one `ctl doc notes` prints. An
    /// `Err` says why a document has no report.
    pub(crate) fn documents_open(
        &self,
        cx: &App,
    ) -> Vec<(
        crate::mcp::DocPlace,
        String,
        Result<serde_json::Value, String>,
    )> {
        use crate::mcp::DocPlace;
        let float = self.float.as_ref().map(|f| (DocPlace::Float, &f.view));
        let face = self.doc_on_face().map(|d| (DocPlace::Split, &d.view));
        [float, face]
            .into_iter()
            .flatten()
            .map(|(place, view)| {
                let v = view.read(cx);
                let target = v.target();
                let report = v.notes_report().ok_or_else(|| {
                    match target.kind {
                        crate::docopen::DocKind::Html => "the page is not laid out yet",
                        crate::docopen::DocKind::Markdown => {
                            "the Markdown document is not read yet"
                        }
                        crate::docopen::DocKind::Image => "an image takes no notes",
                        crate::docopen::DocKind::Video => "a video takes no notes",
                        crate::docopen::DocKind::Audio => "a sound takes no notes",
                        crate::docopen::DocKind::Pdf => "a PDF takes no notes",
                    }
                    .to_string()
                });
                (place, target.path.to_string_lossy().into_owned(), report)
            })
            .collect()
    }

    /// Who this document pane was opened beside, by host id. See
    /// [`Self::doc_opened_by`]'s field.
    pub(crate) fn doc_opened_by(&self) -> Option<u64> {
        self.doc_opened_by
    }

    /// Whether the Document face is the one showing.
    pub(crate) fn has_doc_face(&self) -> bool {
        self.doc_on_face().is_some()
    }

    /// Who ↪ on the square's document and on the face's sends to, as the
    /// workspace last said.
    pub(crate) fn notes_beside(&self) -> &(Option<String>, Option<String>) {
        &self.notes_beside
    }

    /// Record who this document pane was opened beside. The workspace calls
    /// it once, as it makes the split.
    pub(crate) fn set_doc_opened_by(&mut self, opener: Option<u64>) {
        self.doc_opened_by = opener;
    }

    /// A notes command for the document on this pane — the floating
    /// square's, else the Document face's — answered with one line of JSON.
    pub(crate) fn doc_note(
        &mut self,
        cmd: crate::docview::NotesCommand,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let view = self
            .float
            .as_ref()
            .map(|f| f.view.clone())
            .or_else(|| self.doc_on_face().map(|d| d.view.clone()))
            .ok_or("no document is open on this pane")?;
        let report = view.update(cx, |v, cx| v.notes_command(cmd, cx))?;
        cx.notify();
        Ok(report.to_string())
    }

    /// Where the square on top is drawn and how tall the screen is, for the
    /// window's tests: `(top, bottom, screen height)`.
    #[cfg(test)]
    pub(crate) fn fixture_square(&self) -> Option<(f32, f32, f32)> {
        let r = self.square_rect(self.float.as_ref()?);
        Some((r.y, r.y + r.h, self.screen_size()?.1))
    }

    /// Whether a document is open on this pane, floating or on its face.
    pub(crate) fn has_document(&self) -> bool {
        self.float.is_some() || self.doc_on_face().is_some()
    }

    /// The document a pointer is over, un-bent through the tube: the floating
    /// square anywhere on it, its strip and edges included, or the Document
    /// face's content. Not the face's header, which is chrome on every face
    /// and keeps the chrome dial.
    pub(super) fn doc_under(
        &self,
        pos: gpui::Point<Pixels>,
    ) -> Option<gpui::Entity<crate::docview::DocumentView>> {
        if let Some(face) = self.doc_on_face() {
            return (self.size_dial_under(pos) == Some(crate::theme::GradeKey::TextSize))
                .then(|| face.view.clone());
        }
        self.float_hit(pos)?;
        self.float.as_ref().map(|f| f.view.clone())
    }

    /// A wheel turn on the Document face moves the document, and one over the
    /// floating square pans the document in it. Ctrl held zooms the document
    /// instead, which the chord decides, so it is asked first. Answers whether
    /// the turn was taken.
    pub(super) fn doc_wheel(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) -> bool {
        if self.size_by_wheel(ev, cx) {
            return true;
        }
        // Anywhere on the Document face: the whole screen is the document, so
        // there is no scrollback under the pointer for the turn to reach.
        if let Some(view) = self.doc_on_face().map(|d| d.view.clone()) {
            let delta = ev.delta;
            view.update(cx, |v, cx| v.wheel(delta, cx));
            return true;
        }
        if self.float_hit(ev.position).is_none() {
            return false;
        }
        if let Some(float) = self.float.as_mut() {
            float.untouched = false;
            let delta = ev.delta;
            float.view.update(cx, |v, cx| v.wheel(delta, cx));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A curved glow pane names its document to the renderer even at neutral
    /// gauges, so the highlight shoulder can find it; a flat pane at neutral
    /// does not, so an undressed document never turns the pass on.
    #[test]
    fn a_document_on_a_curved_tube_is_named_even_at_neutral_gauges() {
        use crate::skin::Tube;
        assert!(doc_on_curved_tube(Tube::Glass, false, 1.37, false));
        assert!(
            doc_on_curved_tube(Tube::Glass, false, 0.0, true),
            "the crawl bends it too"
        );
        assert!(
            !doc_on_curved_tube(Tube::Glass, false, 0.0, false),
            "flat glass"
        );
        assert!(
            !doc_on_curved_tube(Tube::Direct, false, 1.37, false),
            "no tube at all"
        );
        assert!(
            doc_on_curved_tube(Tube::Direct, true, 1.37, false),
            "unless the CRT switch is on"
        );
        // The shader's own flat threshold: 0.14 × warp under 0.0005.
        assert!(!doc_on_curved_tube(Tube::Glass, false, 0.003, false));
        assert!(doc_on_curved_tube(Tube::Glass, false, 0.004, false));

        assert_eq!(doc_zone_gains(None, true), Some((1.0, 1.0)));
        assert_eq!(doc_zone_gains(None, false), None);
        assert_eq!(
            doc_zone_gains(Some((1.17, 1.23)), false),
            Some((1.17, 1.23))
        );
        assert_eq!(doc_zone_gains(Some((1.17, 1.23)), true), Some((1.17, 1.23)));
    }

    /// Parker: "gotta be able to RESIZE the floating box". An edge's grip
    /// outranks the strip and the document under it, and never a button: the
    /// ✕ at the strip's right end keeps every pixel of its face.
    #[test]
    fn an_edge_resizes_the_square_but_never_steals_a_button() {
        use crate::docopen::{Edges, FloatHit, FloatRect, FloatZone};
        let screen = (0.0, 0.0, 1000.0, 800.0);
        let rect = FloatRect {
            x: 100.0,
            y: 100.0,
            w: 400.0,
            h: 300.0,
        };
        let zones = [
            FloatZone {
                x: 100.0,
                y: 100.0,
                w: 400.0,
                h: 22.0,
                hit: FloatHit::Strip,
            },
            FloatZone {
                x: 440.0,
                y: 100.0,
                w: 60.0,
                h: 22.0,
                hit: FloatHit::Close,
            },
            FloatZone {
                x: 100.0,
                y: 122.0,
                w: 400.0,
                h: 278.0,
                hit: FloatHit::Body,
            },
        ];
        let hit = |x: f32, y: f32| {
            float_hit_through_glass(screen, (0.0, 0.0), rect, &zones, (x, y)).map(|(z, _)| z.hit)
        };
        assert_eq!(
            hit(498.0, 110.0),
            Some(FloatHit::Close),
            "the button keeps its edge pixels"
        );
        let grip = |left, right, top, bottom| {
            Some(FloatHit::Resize(Edges {
                left,
                right,
                top,
                bottom,
            }))
        };
        assert_eq!(hit(498.0, 250.0), grip(false, true, false, false));
        assert_eq!(hit(102.0, 396.0), grip(true, false, false, true));
        assert_eq!(
            hit(102.0, 102.0),
            grip(true, false, true, false),
            "top left, over the strip"
        );
        let arrow = |left, right, top, bottom| {
            super::resize_cursor(Edges {
                left,
                right,
                top,
                bottom,
            })
        };
        assert_eq!(
            arrow(true, false, true, false),
            gpui::CursorStyle::ResizeUpLeftDownRight
        );
        assert_eq!(
            arrow(false, true, false, true),
            gpui::CursorStyle::ResizeUpLeftDownRight
        );
        assert_eq!(
            arrow(false, true, true, false),
            gpui::CursorStyle::ResizeUpRightDownLeft
        );
        assert_eq!(
            arrow(true, false, false, true),
            gpui::CursorStyle::ResizeUpRightDownLeft
        );
        assert_eq!(
            arrow(false, false, false, true),
            gpui::CursorStyle::ResizeUpDown
        );
        assert_eq!(
            arrow(true, false, false, false),
            gpui::CursorStyle::ResizeLeftRight
        );
        assert_eq!(hit(300.0, 250.0), Some(FloatHit::Body));
        assert_eq!(hit(300.0, 110.0), Some(FloatHit::Strip));
        assert_eq!(hit(50.0, 50.0), None);
    }

    /// The square is drawn flat and the barrel pass moves it, so a pointer on
    /// what the glass shows as its edge is, in flat terms, somewhere else. With
    /// a real curvature there are points the flat test misses and the un-bent
    /// test finds; with none, the two agree everywhere.
    #[test]
    fn a_press_on_a_bent_float_is_found_where_the_glass_shows_it() {
        let screen = (100.0, 40.0, 1000.0, 800.0);
        let rect = crate::docopen::float_home(1000.0, 800.0, 20.0, 40.0);
        let flat_hit = |pos: (f32, f32)| rect.contains(pos.0 - screen.0, pos.1 - screen.1);
        let mut differs = 0;
        for i in 0..200 {
            for j in 0..160 {
                let pos = (screen.0 + i as f32 * 5.0, screen.1 + j as f32 * 5.0);
                assert_eq!(
                    point_on_float(screen, (0.0, 0.0), rect, pos),
                    flat_hit(pos),
                    "a flat pane must hit exactly where it draws: {pos:?}"
                );
                if point_on_float(screen, (0.2, 0.05), rect, pos) != flat_hit(pos) {
                    differs += 1;
                }
            }
        }
        assert!(
            differs > 0,
            "on a bent pane the un-bent hit must differ from the flat one somewhere"
        );
        let centre = (
            screen.0 + rect.x + rect.w / 2.0,
            screen.1 + rect.y + rect.h / 2.0,
        );
        assert!(point_on_float(screen, (0.2, 0.05), rect, centre));

        // The strip — the part a person grabs to move the square — is found
        // through the same inverse. Zones are recorded flat, in window pixels,
        // as the square paints; a pointer is un-bent before it is looked up.
        use crate::docopen::{FloatHit, FloatZone};
        let (x, y) = (screen.0 + rect.x, screen.1 + rect.y);
        let zones = [
            FloatZone {
                x,
                y,
                w: rect.w,
                h: 22.0,
                hit: FloatHit::Strip,
            },
            FloatZone {
                x: x + rect.w - 40.0,
                y,
                w: 40.0,
                h: 22.0,
                hit: FloatHit::Close,
            },
            FloatZone {
                x,
                y: y + 22.0,
                w: rect.w,
                h: rect.h - 22.0,
                hit: FloatHit::Body,
            },
        ];
        // Flat, a press finds the zone it drew, except that an edge's grip
        // outranks the strip and the document (the resize), never a button.
        let flat_zone = |pos: (f32, f32)| {
            let drawn = crate::docopen::float_hit_at(&zones, pos.0, pos.1).map(|z| z.hit);
            if matches!(drawn, Some(FloatHit::Strip) | Some(FloatHit::Body)) {
                // Un-bent the same way a press is (the identity, up to the
                // float rounding a boundary sample can land on).
                let (fx, fy) = crate::workbench::unwarp(screen, 0.0, 0.0, pos.0, pos.1);
                if let Some(e) = crate::docopen::float_edge_at(rect, fx - screen.0, fy - screen.1) {
                    return Some(FloatHit::Resize(e));
                }
            }
            drawn
        };
        let bent = |k: (f32, f32), pos: (f32, f32)| {
            float_hit_through_glass(screen, k, rect, &zones, pos).map(|(z, _)| z.hit)
        };
        let mut strip_only_through_the_glass = 0;
        for i in 0..400 {
            for j in 0..320 {
                let pos = (screen.0 + i as f32 * 2.5, screen.1 + j as f32 * 2.5);
                assert_eq!(
                    bent((0.0, 0.0), pos),
                    flat_zone(pos),
                    "a flat pane finds exactly the zone it drew: {pos:?}"
                );
                if bent((0.2, 0.05), pos) == Some(FloatHit::Strip)
                    && flat_zone(pos) != Some(FloatHit::Strip)
                {
                    strip_only_through_the_glass += 1;
                }
            }
        }
        assert!(
            strip_only_through_the_glass > 0,
            "on a bent pane, somewhere a press misses the strip flat and finds it through the glass"
        );
        // Between opening the square and its first paint there are no zones,
        // and a press on it is still its own.
        assert_eq!(
            float_hit_through_glass(screen, (0.2, 0.05), rect, &[], centre).map(|(z, _)| z.hit),
            Some(FloatHit::Body)
        );
    }
}
