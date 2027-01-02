//! A real pane in gpui's headless test platform, driven by the events a person
//! makes.
//!
//! Until this existed, what a [`TerminalView`] does with a press, a move, a
//! release or a key could only be held by reading `pane.rs` as text: find the
//! handler, find the call, check that one call comes before another. Those
//! scans broke on a reflowed line and agreed with code that did the wrong
//! thing. This builds the view itself — the one production builds, around a
//! real pseudoterminal running a real child — in a gpui window that exists
//! only in memory, and hands a test the same mouse and keyboard gpui hands
//! the pane.
//!
//! **What the terminal runs.** `/bin/sh -c <script>`: the script prints what
//! the test needs on screen and then `exec`s `cat`, so the pane stays alive
//! and quiet. Not the person's shell: their prompt, their rc files and their
//! aliases are not what a test is about.
//!
//! **What the window reads.** The embedded themes and skins, installed by
//! [`crate::theme::init_embedded`] and [`crate::skin::init_embedded`]; nothing
//! in `~/.config` is read or written. The window's grade is the house one
//! with the barrel warp off, so a cell is where the flat arithmetic says it is
//! and a test can aim at it without inverting a curve. The curve has its own
//! tests, against the functions that bend and un-bend.
//!
//! **Nothing reaches the desktop.** In a test build `spawn_detached` writes the
//! launch down instead of starting it ([`desktop_launches`]), so a gesture that
//! would open a browser or a file manager says so without doing it.
//!
//! **Forks are serialised.** Starting the pseudoterminal forks, and a child
//! holds the parent's file locks until it execs; the spawn takes
//! [`crate::testsync::forks_and_locks`] like every other test that forks.
//!
//! **Time is two clocks.** gpui's is the test dispatcher's and moves only when
//! a test moves it; the pseudoterminal's is the machine's, because its reader
//! is a real thread. [`Pane::wait_for`] is the one place the harness waits on
//! the second, and it waits on what is on screen rather than for a duration.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    point, px, size, Entity, Modifiers, MouseButton, Pixels, Point, TestAppContext,
    VisualTestContext,
};

use super::TerminalView;
use crate::docopen::FloatHit;
use crate::docview::engine::{
    Anchor, Band, ChoiceOption, ConcurSupport, DialogRender, EngineError, InputAnswer,
    NotesCapability, PageEngine, PageId, PageInput, PageLayout, PageRequest, RectCss, Tile,
    Unavailable,
};
use crate::term;

/// Every desktop launch a pane on this thread has asked for, in order: what
/// `spawn_detached` wrote down instead of starting.
pub(super) fn desktop_launches() -> Vec<String> {
    super::DESKTOP_LAUNCHES.with(|l| l.borrow().clone())
}

/// One harness test at a time. Each runs a shell and a `cat` on a
/// pseudoterminal, and the host and instance tests beside them are timing
/// tests over forks and sockets; twenty panes starting at once is load they
/// were never written to share a machine with. Taken by the first pane a test
/// opens and held by the test's thread until it ends, so a test may open a
/// second pane without waiting on itself.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The turn a harness test holds: its own, and the warp tests' — a pane
/// registers its tube in the process-global tube set every time it paints, so
/// a harness test and a warp test running at once miscount each other's
/// ([`crate::warp::WARP_SERIAL`]). Always taken in this order.
type Turn = (
    std::sync::MutexGuard<'static, ()>,
    std::sync::MutexGuard<'static, ()>,
);

thread_local! {
    static HOLDING: RefCell<Option<Turn>> = const { RefCell::new(None) };
}

fn take_the_turn() {
    HOLDING.with(|held| {
        if held.borrow().is_none() {
            let turn = ONE_AT_A_TIME
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let tubes = crate::warp::WARP_SERIAL
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *held.borrow_mut() = Some((turn, tubes));
        }
    });
}

/// The window a harness pane fills, in logical pixels.
// It holds [`GRID`] and not a cell more at the house's text size, which
// `shown` checks: in a window with room for more, the pane would resize itself
// under the first test that moved the clock.
const WINDOW: (f32, f32) = (940.0, 677.0);

/// The grid every harness pane starts at and stays at. Its column count is
/// intentional: wrap/link fixtures are authored against it.
const GRID: term::GridSize = term::GridSize {
    cols: 100,
    rows: 28,
};

/// How long the terminal gets to print what a test is waiting for. Generous:
/// a loaded CI runner starting `sh` is slow, and a pass never waits this long.
const PATIENCE: Duration = Duration::from_secs(10);

/// A rectangle in window pixels, `(x, y, w, h)`.
pub(super) type Rect = (f32, f32, f32, f32);

/// A pane, its window, and the context that drives both.
pub(super) struct Pane {
    pub(super) view: Entity<TerminalView>,
    pub(super) cx: &'static mut VisualTestContext,
}

pub(super) struct Attached {
    pub(super) pane: Pane,
    pub(super) host: std::os::unix::net::UnixStream,
    pub(super) resizes: std::sync::Arc<std::sync::Mutex<Vec<crate::vt::WindowSize>>>,
}

impl Pane {
    /// A pane whose terminal runs `/bin/sh -c script`, focused, in a window of
    /// its own, laid out once.
    pub(super) fn running(cx: &mut TestAppContext, script: &str) -> Pane {
        Self::prepare(cx);
        let grid = GRID;
        let session = {
            let _fork = crate::testsync::forks_and_locks();
            term::spawn_program(grid, super::BORN_CELL_PX, "/bin/sh", &["-c", script])
                .expect("a pseudoterminal running /bin/sh")
        };
        // The reader thread and the child outlive the pane unless told: a
        // window-owned terminal is ended by its child, and `cat` never ends.
        let reader = session.notifier.clone();
        cx.on_quit(move || {
            reader.shutdown();
        });
        let window = cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), move |_, cx| {
            TerminalView::around(
                session,
                None,
                None,
                &crate::session::PaneRestore::default(),
                grid,
                super::BORN_CELL_PX,
                cx,
            )
        });
        Self::shown(window, cx)
    }

    /// A real socket-fed replica, including its byte pump and resize control seam.
    pub(super) fn attached(cx: &mut TestAppContext) -> Attached {
        Self::prepare(cx);
        let (host, client) = std::os::unix::net::UnixStream::pair().unwrap();
        let resizes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = resizes.clone();
        let grid = GRID;
        let (session, guard) = term::attach_in(
            grid.with_cell(super::BORN_CELL_PX.0, super::BORN_CELL_PX.1),
            term::AttachStreams {
                bytes: client,
                announce_resize: Box::new(move |size| heard.lock().unwrap().push(size)),
                gate: None,
            },
            Some(4242),
        )
        .unwrap();
        let reader = session.notifier.clone();
        cx.on_quit(move || reader.shutdown());
        let window = cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), move |_, cx| {
            TerminalView::around(
                session,
                Some(guard),
                Some(99),
                &crate::session::PaneRestore::default(),
                grid,
                super::BORN_CELL_PX,
                cx,
            )
        });
        Attached {
            pane: Self::shown(window, cx),
            host,
            resizes,
        }
    }

    /// A pane built the way a launch builds one — `TerminalView::new_restored`
    /// with the restore it is handed, so whatever `restore.program` names is
    /// what the terminal runs — focused, in a window of its own, laid out once.
    pub(super) fn launched(cx: &mut TestAppContext, restore: crate::session::PaneRestore) -> Pane {
        Self::prepare(cx);
        let window = {
            let _fork = crate::testsync::forks_and_locks();
            cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), move |_, cx| {
                TerminalView::new_restored(restore, cx)
            })
        };
        // The same reason as `running`: a window-owned terminal is ended by
        // its child, and the child may never end.
        let reader = window
            .root(cx)
            .expect("the pane is the window's root view")
            .read_with(cx, |v, _| v.session.notifier.clone());
        cx.on_quit(move || {
            reader.shutdown();
        });
        Self::shown(window, cx)
    }

    /// Everything a harness pane needs before its window opens: the turn, a
    /// scheduler that expects the reader thread, and a flat, ungraded theme.
    fn prepare(cx: &mut TestAppContext) {
        take_the_turn();
        // The pseudoterminal's reader is a real thread, and its events wake
        // the pane's pump from there. gpui's test scheduler reads a wake from
        // another thread as nondeterminism unless it is told to expect one.
        cx.executor().allow_parking();
        cx.update(|cx| {
            let mut outer = crate::theme::house_outer();
            // The house's dials on the design every pane wore before Clean — the
            // custom slot seeded from Hacker. Clean holds the light and the
            // afterglow off, and these tests are about the light and the
            // afterglow; Clean's own hold is tested in theme.rs and grid_paint.rs.
            outer.id = "hacker".into();
            outer.grade.warp = 0.0;
            // The house sizes, but no colour grading: the house brightness and
            // contrast take every near-black background to exactly black, and
            // a test asking which colour a pane draws needs two it can tell
            // apart.
            outer.grade.brightness = 0.5;
            outer.grade.contrast = 0.5;
            outer.grade.colour = 0.5;
            crate::theme::init_embedded(cx, outer);
            crate::skin::init_embedded(cx);
        });
    }

    /// Focus the pane its window holds, lay it out once, and check it is flat.
    fn shown(window: gpui::WindowHandle<TerminalView>, cx: &mut TestAppContext) -> Pane {
        let view = window.root(cx).expect("the pane is the window's root view");
        let vcx = VisualTestContext::from_window(window.into(), cx).into_mut();
        vcx.update(|window, cx| {
            let focus = view.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        });
        vcx.run_until_parked();
        let mut pane = Pane { view, cx: vcx };
        pane.settle_size();
        let (k, laid_out) = pane.read(|v| (v.warp_k, v.tube_rect().is_some()));
        assert!(laid_out, "the pane's screen was never laid out");
        assert_eq!(
            pane.read(|v| v.grid),
            GRID,
            "the window no longer fits the grid the fixtures are written for: change WINDOW"
        );
        assert_eq!(
            k,
            (0.0, 0.0),
            "the harness aims at cells with flat arithmetic, so its pane must be flat"
        );
        pane
    }

    /// Read the view.
    pub(super) fn read<R>(&mut self, f: impl FnOnce(&TerminalView) -> R) -> R {
        self.view.read_with(self.cx, |v, _| f(v))
    }

    /// Say the pane is running `mode`, as the process watch would on finding
    /// that agent in the foreground.
    pub(super) fn running_as(&mut self, mode: crate::pane::PaneMode) {
        self.view.update(self.cx, |v, cx| v.set_mode(mode, cx));
    }

    /// Ask for a frame and let it be drawn, with everything it triggers.
    pub(super) fn redraw(&mut self) {
        self.view.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
    }

    /// The visible grid, one string per row, top first.
    pub(super) fn rows(&mut self) -> Vec<String> {
        self.read(|v| {
            v.grid_snapshot()
                .0
                .iter()
                .map(|r| {
                    let row: String = r.iter().collect();
                    row.replace(super::FILLER, " ").trim_end().to_string()
                })
                .collect()
        })
    }

    /// Wait for `needle` to be on screen, then for a frame that shows it.
    ///
    /// Waits on the machine's clock, because the terminal's reader runs on
    /// it, and fails with the screen as it stands after [`PATIENCE`].
    pub(super) fn wait_for(&mut self, needle: &str) {
        self.wait_until(needle, |row| row.contains(needle));
    }

    /// Wait for a row that reads exactly `row`, trailing blanks aside: what a
    /// command printed, told apart from the command line that contains it.
    pub(super) fn wait_for_row(&mut self, row: &str) {
        self.wait_until(row, |r| r == row);
    }

    fn wait_until(&mut self, needle: &str, found: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.cx.run_until_parked();
            if self.rows().iter().any(|r| found(r)) {
                // The grid can hold the text a moment before the pane hears
                // about it; draw a frame from the grid as it is now, so where
                // the rows are painted matches what a click will read.
                self.redraw();
                return;
            }
            if Instant::now() > deadline {
                panic!(
                    "{needle:?} never appeared on the pane; it shows:\n{}",
                    self.rows().join("\n")
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The middle of `needle` as the pane draws it, in window pixels: found
    /// in the grid, carried through the row transform the last frame painted
    /// with, and placed by the flat layout the grid is drawn in — the tube's
    /// origin, the padding the grid keeps off the glass as gpui rounds it, one
    /// cell per column and one laid-out row height per row.
    pub(super) fn point_at(&mut self, needle: &str) -> Point<Pixels> {
        let (row, col) = self
            .rows()
            .iter()
            .enumerate()
            .find_map(|(r, text)| {
                let at = text.find(needle)?;
                Some((r, text[..at].chars().count()))
            })
            .unwrap_or_else(|| panic!("{needle:?} is not on the pane"));
        let middle = col + needle.chars().count() / 2;
        let scale = self.scale();
        self.read(|v| {
            let (sx, sy, sw, sh) = v.tube_rect().expect("the screen has been laid out");
            let (pad_x, pad_y) = super::grid_pad_drawn(sw, sh, 0.0, 0.0, scale);
            let painted =
                painted_row_of(v, row).unwrap_or_else(|| panic!("grid row {row} is not painted"));
            point(
                px(sx + pad_x + (middle as f32 + 0.5) * v.cell_w),
                px(sy + pad_y + (painted as f32 + 0.5) * v.cell_h),
            )
        })
    }

    /// Every place `needle` is drawn, one per row it is on, top first.
    pub(super) fn points_at_all(&mut self, needle: &str) -> Vec<Point<Pixels>> {
        let hits: Vec<(usize, usize)> = self
            .rows()
            .iter()
            .enumerate()
            .filter_map(|(r, text)| Some((r, text[..text.find(needle)?].chars().count())))
            .collect();
        let middle = needle.chars().count() / 2;
        let scale = self.scale();
        self.read(|v| {
            let (sx, sy, sw, sh) = v.tube_rect().expect("the screen has been laid out");
            let (pad_x, pad_y) = super::grid_pad_drawn(sw, sh, 0.0, 0.0, scale);
            hits.iter()
                .filter_map(|&(row, col)| {
                    let painted = painted_row_of(v, row)?;
                    Some(point(
                        px(sx + pad_x + ((col + middle) as f32 + 0.5) * v.cell_w),
                        px(sy + pad_y + (painted as f32 + 0.5) * v.cell_h),
                    ))
                })
                .collect()
        })
    }

    /// The painted row `at` lies on, counted from the top of the grid.
    pub(super) fn painted_row(&mut self, at: Point<Pixels>) -> usize {
        let scale = self.scale();
        self.read(|v| {
            let (_, sy, sw, sh) = v.tube_rect().expect("the screen has been laid out");
            let (_, pad_y) = super::grid_pad_drawn(sw, sh, 0.0, 0.0, scale);
            ((f32::from(at.y) - sy - pad_y) / v.cell_h).floor() as usize
        })
    }

    /// Dress the pane in a theme of its own — the builtin `deco`, plain —
    /// whose background is not the window's, so what the pane draws can be
    /// told apart from what the window would.
    pub(super) fn wear_own_theme(&mut self) {
        self.view.update(self.cx, |v, cx| {
            let mut own = crate::theme::house_outer();
            own.id = "deco".into();
            own.seed = None;
            // deco's own colours, not the house palette laid over them
            own.palette = None;
            v.appearance.theme = Some(crate::theme::ThemeGroup::of(&own));
            v.appearance.inherit_theme = false;
            cx.notify();
        });
        self.cx.run_until_parked();
        let (own, window) = self.view.read_with(self.cx, |v, cx| {
            (v.resolved_theme(cx).bg, crate::theme::theme(cx).bg)
        });
        assert_ne!(
            own, window,
            "the pane's own theme must not paint like the window's"
        );
    }

    /// A link pressed in `view`, as the document itself reports one.
    pub(super) fn follow(&mut self, view: &Entity<crate::docview::DocumentView>, target: &str) {
        view.update(self.cx, |_, cx| {
            cx.emit(crate::docview::FollowLink {
                target: target.to_string(),
                fragment: None,
            })
        });
        self.redraw();
    }

    /// The top and bottom of the painted row `at` lies on, in window pixels.
    pub(super) fn row_span(&mut self, at: Point<Pixels>) -> (f32, f32) {
        let scale = self.scale();
        self.read(|v| {
            let (_, sy, sw, sh) = v.tube_rect().expect("the screen has been laid out");
            let (_, pad_y) = super::grid_pad_drawn(sw, sh, 0.0, 0.0, scale);
            let row = ((f32::from(at.y) - sy - pad_y) / v.cell_h).floor();
            let top = sy + pad_y + row * v.cell_h;
            (top, top + v.cell_h)
        })
    }

    /// The window's scale factor: device pixels per logical pixel.
    pub(super) fn scale(&mut self) -> f32 {
        self.cx.update(|window, _| window.scale_factor())
    }

    /// The pane's screen — the tube everything but the header is drawn in —
    /// in window pixels.
    pub(super) fn screen(&mut self) -> Rect {
        self.read(|v| v.tube_rect().expect("the screen has been laid out"))
    }

    /// Alt held and nothing else.
    pub(super) fn alt() -> Modifiers {
        Modifiers {
            alt: true,
            ..Default::default()
        }
    }

    /// A left click at `at` with `mods` held: down, then up, where it went
    /// down.
    pub(super) fn click(&mut self, at: Point<Pixels>, mods: Modifiers) {
        self.cx.simulate_mouse_down(at, MouseButton::Left, mods);
        self.cx.simulate_mouse_up(at, MouseButton::Left, mods);
    }

    /// The modifier keys change with the pointer where it is: Alt pressed or
    /// let go without a move.
    pub(super) fn modifiers(&mut self, mods: Modifiers) {
        self.cx.simulate_modifiers_change(mods);
    }

    /// A right click at `at`: down, then up.
    pub(super) fn right_click(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        self.cx
            .simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    }

    /// The left button goes down at `at`.
    pub(super) fn press(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    }

    /// The pointer moves to `at` with the left button held.
    pub(super) fn drag_to(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
    }

    /// The left button comes up at `at`.
    pub(super) fn release(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    }

    /// Keys, as gpui spells them: `"escape"`, `"alt-k"`, `"a b c"`.
    pub(super) fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
    }

    /// One keystroke exactly as the desktop hands it over, the character it
    /// types included. [`Self::keys`] cannot spell that for a ctrl chord:
    /// gpui's parser leaves the character empty under ctrl, where Linux fills
    /// it in, so ctrl+= arrives carrying the `=` it would type.
    pub(super) fn keystroke(&mut self, ks: gpui::Keystroke) {
        self.cx.update(|window, cx| {
            window.dispatch_keystroke(ks, cx);
        });
        self.cx.run_until_parked();
    }

    /// The file the floating square is showing, if one is up.
    pub(super) fn float_path(&mut self) -> Option<PathBuf> {
        self.view.read_with(self.cx, |v, cx| v.float_path(cx))
    }

    /// Where the floating square is drawn, in window pixels, if one is up.
    pub(super) fn float_rect(&mut self) -> Option<Rect> {
        self.read(|v| {
            let (sx, sy, _, _) = v.tube_rect()?;
            let r = v.square_rect(v.float.as_ref()?);
            Some((sx + r.x, sy + r.y, r.w, r.h))
        })
    }

    /// Where the floating square last painted `hit`, in window pixels: the
    /// last such zone, because zones are recorded in paint order and the
    /// topmost wins.
    pub(super) fn float_zone(&mut self, hit: FloatHit) -> Option<Rect> {
        self.read(|v| {
            v.float_zones
                .borrow()
                .iter()
                .rev()
                .find(|z| z.hit == hit)
                .map(|z| (z.x, z.y, z.w, z.h))
        })
    }

    /// The middle of a rectangle.
    pub(super) fn middle(r: Rect) -> Point<Pixels> {
        point(px(r.0 + r.2 / 2.0), px(r.1 + r.3 / 2.0))
    }

    /// What is on the clipboard, as text.
    pub(super) fn clipboard(&mut self) -> Option<String> {
        self.cx.read_from_clipboard().and_then(|c| c.text())
    }

    /// Keep every note and picture under `dir` from now on, never in the
    /// state folder of whoever runs the tests. Before a document opens: it
    /// reads its pictures from wherever this says then.
    pub(super) fn notes_root(&mut self, dir: PathBuf) {
        self.cx
            .update(|_, cx| crate::docview::set_notes_root(cx, dir));
    }

    /// Answer every "can HTML be drawn?" with `answer` from now on.
    pub(super) fn html_engine(&mut self, answer: Result<Arc<dyn PageEngine>, Unavailable>) {
        self.cx
            .update(|_, cx| crate::docview::set_engine(cx, answer));
    }

    /// Answer every "can a video be played?" with `answer` from now on.
    pub(super) fn video_ready(&mut self, answer: Result<(), crate::docview::mpv::Missing>) {
        self.cx
            .update(|_, cx| crate::docview::set_video_ready(cx, answer));
    }

    /// Answer every "can a PDF be drawn?" with `answer` from now on.
    pub(super) fn pdf_tools(
        &mut self,
        answer: Result<crate::docview::poppler::Tools, crate::docview::poppler::Missing>,
    ) {
        self.cx
            .update(|_, cx| crate::docview::set_pdf_tools(cx, answer));
    }

    /// Draw frames until the PDF in `view` holds what `done` waits for, or
    /// [`PATIENCE`] runs out, and answer what it holds then: its page count,
    /// `None` while it is still being read, and the tiles on the GPU.
    pub(super) fn pdf_once(
        &mut self,
        view: &Entity<crate::docview::DocumentView>,
        done: impl Fn(Option<usize>, usize) -> bool,
    ) -> (Option<usize>, usize) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.redraw();
            let now = view.update(self.cx, |v, _| v.pdf_shown()).expect("a PDF");
            if done(now.0, now.1) || Instant::now() > deadline {
                return now;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// What the document on the pane shows of a brief's notes: the control
    /// socket's `doc notes`.
    pub(super) fn doc_notes(&mut self) -> Result<serde_json::Value, String> {
        let line = self.view.read_with(self.cx, |v, cx| v.doc_notes(cx))?;
        serde_json::from_str(&line).map_err(|e| e.to_string())
    }

    /// Wait until the terminal takes keys: a pane refuses them for its first
    /// moments, while its child is still starting.
    pub(super) fn settle(&mut self) {
        let ready = self.read(|v| v.spawned) + Duration::from_millis(200);
        if let Some(left) = ready.checked_duration_since(Instant::now()) {
            std::thread::sleep(left);
        }
    }

    /// Let the resize a layout staged go through: the first layout stages one,
    /// and so does a design that changes the font's metrics. The pane waits
    /// for a drag to end on the test clock, so until a test moves that clock
    /// past the wait, its grid is the one it had before.
    pub(super) fn settle_size(&mut self) {
        self.redraw();
        // Twice the wait: the pane looks a tick at a time, and its last look
        // can fall just after the wait is over.
        self.cx
            .executor()
            .advance_clock(super::housekeeping::RESIZE_SETTLE * 2);
        self.redraw();
        assert!(
            self.read(|v| v.pending_pty.is_none()),
            "the staged resize did not go through"
        );
    }

    /// A wheel turn at `at` with `mods` held: `lines` notches, positive
    /// toward the top.
    pub(super) fn wheel(&mut self, at: Point<Pixels>, lines: f32, mods: Modifiers) {
        self.cx.simulate_event(gpui::ScrollWheelEvent {
            position: at,
            delta: gpui::ScrollDelta::Lines(point(0.0, lines)),
            modifiers: mods,
            touch_phase: gpui::TouchPhase::Moved,
        });
    }

    /// The pointer moves to `at` with no button held.
    pub(super) fn hover(&mut self, at: Point<Pixels>) {
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
    }

    /// The pointer leaves the window altogether: gpui's own event, with no
    /// move and no new position.
    pub(super) fn leave_window(&mut self) {
        self.cx.simulate_event(gpui::MouseExitEvent {
            position: point(px(-1.0), px(-1.0)),
            pressed_button: None,
            modifiers: Modifiers::default(),
        });
    }

    /// `paths` dragged in from a file manager and dropped at `at`.
    pub(super) fn drop_files(&mut self, at: Point<Pixels>, paths: Vec<PathBuf>) {
        self.cx.simulate_event(gpui::FileDropEvent::Entered {
            position: at,
            paths: gpui::ExternalPaths(paths.into()),
        });
        self.cx
            .simulate_event(gpui::FileDropEvent::Submit { position: at });
    }

    /// How far the terminal's view is scrolled back into its history, in rows.
    pub(super) fn scrolled_back(&mut self) -> usize {
        self.read(|v| v.session.term.lock().display_offset())
    }

    /// The pseudoterminal's size as the kernel holds it, once `settled` says
    /// it is what the test is waiting for: a resize reaches the kernel from
    /// the terminal's own thread, a moment after the pane decides it.
    pub(super) fn kernel_winsize_once(
        &mut self,
        settled: impl Fn(&libc::winsize) -> bool,
    ) -> libc::winsize {
        use std::os::fd::AsRawFd;
        let master = self.read(|v| {
            v.session
                .master
                .as_ref()
                .expect("a pane that owns its pseudoterminal")
                .file()
                .expect("live pseudoterminal")
        });
        let fd = master.as_raw_fd();
        let deadline = Instant::now() + PATIENCE;
        loop {
            // SAFETY: TIOCGWINSZ writes one `winsize` through the pointer, and
            // `fd` is the pane's own master, open for as long as the pane is.
            let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
            let ok = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0;
            if ok && settled(&ws) || Instant::now() > deadline {
                return ws;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The floating square's document view.
    pub(super) fn float_view(&mut self) -> Option<Entity<crate::docview::DocumentView>> {
        self.read(|v| v.float.as_ref().map(|f| f.view.clone()))
    }

    /// The Document face's view, whether or not that face is showing.
    pub(super) fn face_view(&mut self) -> Option<Entity<crate::docview::DocumentView>> {
        self.read(|v| v.doc.as_ref().map(|d| d.view.clone()))
    }

    /// Where a document view is scrolled, as a fraction of its page. `None`
    /// before it has been laid out.
    pub(super) fn scroll_of(&mut self, view: &Entity<crate::docview::DocumentView>) -> Option<f32> {
        view.read_with(self.cx, |v, _| v.scroll().map(|s| s.top))
    }

    /// The face the pane is showing.
    pub(super) fn face(&mut self) -> crate::workbench::Face {
        self.read(|v| v.bench.face())
    }

    /// Put `path` on the pane's Document face, as a Ctrl+Alt+click's split
    /// does once the workspace has made the pane.
    pub(super) fn show_document(&mut self, path: &Path) {
        let target = crate::docopen::drawable_document(path)
            .unwrap_or_else(|| panic!("{} is not a document TD draws", path.display()));
        self.view
            .update(self.cx, |v, cx| v.show_document(target, None, cx));
        self.redraw();
    }

    /// Everything the pane asks the workspace to open beside it, from now on.
    pub(super) fn asks_beside(&mut self) -> Rc<RefCell<Vec<Asked>>> {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let log = asked.clone();
        self.cx.update(|_, cx| {
            cx.subscribe(&self.view, move |_, ev: &super::OpenDoc, _| {
                log.borrow_mut().push(Asked {
                    path: ev.target.path.clone(),
                    by: ev.by,
                    carry: ev.carry.as_ref().map(|v| v.entity_id()),
                    row: ev.row,
                });
            })
            .detach();
        });
        asked
    }
}

/// The painted row showing grid row `row`, through the transform the last
/// frame was painted with. The last such row: a bottom-anchored screen pads
/// above its content, and the transform clamps every padding row onto the
/// first grid row, which is drawn below them.
fn painted_row_of(v: &TerminalView, row: usize) -> Option<usize> {
    (0..v.grid.rows).rfind(|&p| v.paint_row_to_grid_row(p) == row)
}

/// One [`super::OpenDoc`] the pane emitted, in the parts a test compares.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Asked {
    pub(super) path: PathBuf,
    pub(super) by: crate::docopen::Asker,
    pub(super) carry: Option<gpui::EntityId>,
    pub(super) row: Option<usize>,
}

/// A window standing in for the FOCUS reader's glass.
///
/// The glass belongs to the workspace, which this harness does not build. So
/// this asks the pane what it lends the reader every frame, as the workspace
/// does, and draws the document filling the window. The view starts at the
/// window's top-left, so a point in this window is a point in the view — the
/// conversion the workspace makes from its reading area — and [`Reader`]
/// hands the view a press, a move and a release the way the workspace does.
pub(super) struct GlassStandIn {
    pane: Entity<TerminalView>,
}

impl gpui::Render for GlassStandIn {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{ParentElement, Styled};
        let lent = self.pane.update(cx, |v, cx| v.reader_document(cx));
        gpui::div().size_full().children(lent)
    }
}

/// The FOCUS reader open on a harness pane, with its glass stood in for.
pub(super) struct Reader {
    glass: Entity<GlassStandIn>,
    cx: &'static mut VisualTestContext,
}

impl Reader {
    /// Ask for a frame of the glass and let it be drawn, then one of the pane.
    pub(super) fn redraw(&mut self, pane: &mut Pane) {
        self.glass.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
        pane.redraw();
    }

    /// Let `ms` of gpui's clock pass — a page waits that long before laying
    /// itself out at a new size — and draw both windows.
    pub(super) fn wait(&mut self, pane: &mut Pane, ms: u64) {
        self.cx.executor().advance_clock(Duration::from_millis(ms));
        self.redraw(pane);
    }

    /// The pointer over `at` in the reader, as the workspace hands it to the
    /// lent view.
    pub(super) fn hover(&mut self, pane: &mut Pane, at: Point<Pixels>) {
        let view = pane.lent().expect("a document is lent to the reader");
        view.update(self.cx, |v, cx| v.hover(Some(at), cx));
        self.redraw(pane);
    }

    /// A left click at `at` in the reader: down on the lent view, then up.
    pub(super) fn click(&mut self, pane: &mut Pane, at: Point<Pixels>) {
        let view = pane.lent().expect("a document is lent to the reader");
        self.cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.press(at, Modifiers::default(), window, cx);
                v.release(cx);
            })
        });
        self.redraw(pane);
    }

    /// Close the reader, as the workspace does once it hears Escape: the pane
    /// is told it is no longer read, and the glass goes. Gone, it asks the pane
    /// nothing more, as the workspace stops asking — so whatever the pane gets
    /// back, it got from being told, and not from a glass still drawing.
    pub(super) fn close(self, pane: &mut Pane) {
        pane.view
            .update(pane.cx, |v, cx| v.set_being_read(false, cx));
        self.cx.update(|window, _| window.remove_window());
        self.cx.run_until_parked();
        pane.redraw();
    }
}

impl Pane {
    /// Open the FOCUS reader on this pane, as Alt+R does: the pane is read,
    /// and a window of `size` stands in for the reader's glass ([`GlassStandIn`]).
    pub(super) fn open_reader(&mut self, size: (f32, f32)) -> Reader {
        self.view
            .update(self.cx, |v, cx| v.set_being_read(true, cx));
        let pane = self.view.clone();
        let mut app = self.cx.cx.clone();
        let window = app.open_window(gpui::size(px(size.0), px(size.1)), move |_, _| {
            GlassStandIn { pane }
        });
        let glass = window
            .root(&mut app)
            .expect("the glass is its window's root view");
        let cx = VisualTestContext::from_window(window.into(), &app).into_mut();
        let mut reader = Reader { glass, cx };
        reader.redraw(self);
        reader
    }

    /// The document this pane lends the reader now.
    pub(super) fn lent(&mut self) -> Option<Entity<crate::docview::DocumentView>> {
        self.read(|v| v.lent_view())
    }
}

/// A page engine that lays a brief out without a browser.
///
/// It answers `open` with three of the anchors
/// `tests/fixtures/page/brief.html` tags, as a browser running its script
/// would, and draws nothing: every tile is answered as stale, which ends the
/// render quietly, so no picture is made and nothing is written to the page
/// cache under the person's home directory. What it exercises is everything
/// TD builds on a laid-out page — the notes layer read from the file's own
/// island, and the view and the square around it.
pub(super) struct FakeBriefEngine;

/// The anchors [`FakeBriefEngine`] lays out, by id.
pub(super) const BRIEF_ANCHORS: [(&str, &str); 3] = [
    ("verdict-tiles-not-pages", "Tiles not pages"),
    ("finding-anchors-hold", "Anchors hold"),
    ("verdict-no-network", "No network"),
];

impl PageEngine for FakeBriefEngine {
    fn name(&self) -> &'static str {
        "harness"
    }

    fn open(&self, req: &PageRequest) -> Result<PageLayout, EngineError> {
        let anchors = BRIEF_ANCHORS
            .iter()
            .enumerate()
            .map(|(i, (nid, title))| Anchor {
                nid: nid.to_string(),
                title: title.to_string(),
                tag: "section".into(),
                dialog: None,
                rect: Some(RectCss {
                    x: 28.0,
                    y: 80.0 + 600.0 * i as f32,
                    w: 520.0,
                    h: 120.0,
                }),
                button: None,
                choices: None,
                concur_zone: None,
                has_note: Some(false),
                has_concur: Some(false),
                line: None,
            })
            .collect();
        Ok(PageLayout {
            page: Some(PageId(1)),
            generation: 1,
            rendered: req.expect,
            geometry: req.geometry,
            height_css: 2400.0,
            notes_file: None,
            reading_layout: None,
            capability: NotesCapability {
                notes_islands: 1,
                concurs_island: false,
                tagged: BRIEF_ANCHORS.len() as u32,
                concur: ConcurSupport::NotSupported,
            },
            anchors,
            links: vec![],
            targets: Some(vec![]),
            openers: vec![],
            dialogs: vec![],
            diagnostics: vec![],
            videos: Some(vec![]),
            controls: Some(vec![]),
            hovers: Some(vec![]),
        })
    }

    fn tile(&self, _: PageId, _: u64, _: Band) -> Result<Tile, EngineError> {
        Err(EngineError::Stale)
    }

    fn dialog(&self, _: PageId, _: u64, _: &str) -> Result<DialogRender, EngineError> {
        Err(EngineError::Closed)
    }

    fn close(&self, _: PageId) {}
}

/// A page engine that lays out one page holding one `<video>` and nothing
/// else, the box so large that any press on the page lands on it. `src` is
/// what it plays, as the probe would report it: a `file://` URL, a `data:`
/// address the page carries, or `None` for one a script feeds.
pub(super) struct FakeFilmEngine {
    pub(super) src: Option<String>,
    /// An `<audio>` rather than a `<video>`.
    pub(super) sound: bool,
}

impl PageEngine for FakeFilmEngine {
    fn name(&self) -> &'static str {
        "harness"
    }

    fn open(&self, req: &PageRequest) -> Result<PageLayout, EngineError> {
        Ok(PageLayout {
            page: Some(PageId(1)),
            generation: 1,
            rendered: req.expect,
            geometry: req.geometry,
            height_css: 2400.0,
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
            targets: Some(vec![]),
            openers: vec![],
            dialogs: vec![],
            diagnostics: vec![],
            videos: Some(vec![crate::docview::engine::PageVideo {
                sound: self.sound,
                src: self.src.clone(),
                rect: Some(RectCss {
                    x: 0.0,
                    y: 0.0,
                    w: 4000.0,
                    h: 2400.0,
                }),
                unkept: None,
            }]),
            controls: Some(vec![]),
            hovers: Some(vec![]),
        })
    }

    fn tile(&self, _: PageId, _: u64, _: Band) -> Result<Tile, EngineError> {
        Err(EngineError::Stale)
    }

    fn dialog(&self, _: PageId, _: u64, _: &str) -> Result<DialogRender, EngineError> {
        Err(EngineError::Closed)
    }

    fn close(&self, _: PageId) {}
}

/// [`FakeBriefEngine`]'s brief as a decision brief: its brief's notes.js
/// takes CONCUR stamps, and its first anchor is a decision with a space for
/// one at [`CONCUR_SPACE`], as notes.js lays one out.
pub(super) struct FakeDecisionEngine;

/// Where [`FakeDecisionEngine`] puts the first anchor's CONCUR space, in CSS
/// pixels: inside the anchor, clear of its 💬 in the top-right corner.
pub(super) const CONCUR_SPACE: RectCss = RectCss {
    x: 400.0,
    y: 90.0,
    w: 96.0,
    h: 32.0,
};

impl PageEngine for FakeDecisionEngine {
    fn name(&self) -> &'static str {
        "harness-decision"
    }

    fn open(&self, req: &PageRequest) -> Result<PageLayout, EngineError> {
        let mut layout = FakeBriefEngine.open(req)?;
        layout.capability.concur = ConcurSupport::Supported;
        if let Some(first) = layout.anchors.first_mut() {
            first.concur_zone = Some(CONCUR_SPACE);
            first.choices = Some(
                [("Steady", 40., false), ("Slow breathe", 180., true)]
                    .into_iter()
                    .map(|(name, x, recommended)| ChoiceOption {
                        rect: Some(RectCss {
                            x,
                            y: 145.,
                            w: 120.,
                            h: 45.,
                        }),
                        name: name.into(),
                        recommended,
                        controls: Vec::new(),
                    })
                    .collect(),
            );
        }
        Ok(layout)
    }

    fn tile(&self, page: PageId, generation: u64, band: Band) -> Result<Tile, EngineError> {
        FakeBriefEngine.tile(page, generation, band)
    }

    fn dialog(&self, page: PageId, generation: u64, id: &str) -> Result<DialogRender, EngineError> {
        FakeBriefEngine.dialog(page, generation, id)
    }

    fn close(&self, page: PageId) {
        FakeBriefEngine.close(page)
    }
}

/// [`FakeBriefEngine`]'s page with one control and one hover mark on it,
/// recording what reaches the page instead of running a script. A press on
/// the control lays the page out again, 600 CSS px taller, as an expandable
/// section opening would.
pub(super) struct FakePressEngine {
    pub(super) interactive: bool,
    pub(super) inputs: std::sync::Arc<std::sync::Mutex<Vec<PageInput>>>,
    pub(super) left: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// What the page was last opened as, to lay it out again the same way.
    opened: std::sync::Mutex<Option<PageRequest>>,
}

/// Where [`FakePressEngine`] puts its control and its hover mark, in CSS px:
/// below the first anchor's choice cards and clear of every anchor.
pub(super) const PRESS_CONTROL: RectCss = RectCss {
    x: 40.0,
    y: 300.0,
    w: 200.0,
    h: 40.0,
};
pub(super) const HOVER_MARK: RectCss = RectCss {
    x: 40.0,
    y: 400.0,
    w: 80.0,
    h: 20.0,
};

impl FakePressEngine {
    pub(super) fn new(interactive: bool) -> Self {
        FakePressEngine {
            interactive,
            inputs: Default::default(),
            left: Default::default(),
            opened: Default::default(),
        }
    }
}

impl PageEngine for FakePressEngine {
    fn name(&self) -> &'static str {
        "harness-press"
    }

    fn open(&self, req: &PageRequest) -> Result<PageLayout, EngineError> {
        *self.opened.lock().unwrap() = Some(PageRequest {
            path: req.path.clone(),
            geometry: req.geometry,
            expect: req.expect,
        });
        let mut layout = FakeBriefEngine.open(req)?;
        layout.controls = Some(vec![PRESS_CONTROL]);
        layout.hovers = Some(vec![HOVER_MARK]);
        Ok(layout)
    }

    fn tile(&self, page: PageId, generation: u64, band: Band) -> Result<Tile, EngineError> {
        FakeBriefEngine.tile(page, generation, band)
    }

    fn dialog(&self, page: PageId, generation: u64, id: &str) -> Result<DialogRender, EngineError> {
        FakeBriefEngine.dialog(page, generation, id)
    }

    fn close(&self, page: PageId) {
        FakeBriefEngine.close(page)
    }

    fn interactive(&self) -> bool {
        self.interactive
    }

    fn input(
        &self,
        page: PageId,
        generation: u64,
        input: PageInput,
    ) -> Result<InputAnswer, EngineError> {
        self.inputs.lock().unwrap().push(input);
        match input {
            PageInput::Hover { .. } => Ok(InputAnswer::Nothing),
            PageInput::Press { .. } => {
                let req = self
                    .opened
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or(EngineError::Closed)?;
                let mut layout = self.open(&req)?;
                layout.page = Some(page);
                layout.generation = generation + 1;
                layout.height_css += 600.0;
                Ok(InputAnswer::Relaid(Box::new(layout)))
            }
        }
    }

    fn leave(&self, _: PageId) {
        self.left.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A directory of its own for one test, removed when the test ends.
///
/// Not [`crate::testsync::Scratch`], whose name carries the thread's id in
/// parentheses: these paths are printed on a pane and clicked, and a person's
/// paths do not end a directory in `)`. Each test passes a tag of its own.
///
/// Rooted at `/tmp`, not `$TMPDIR`, because a test that clicks a printed path
/// needs that path to fit on one row of the pane. Under a long `$TMPDIR` a
/// clip's path wrapped and the click landed on the next link (issue 1265).
/// `$TMPDIR` is used only where `/tmp` cannot be written.
pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub(super) fn new(tag: &str) -> Scratch {
        let name = format!("td-pane-{tag}-{}", std::process::id());
        let dir = Path::new("/tmp").join(&name);
        let _ = std::fs::remove_dir_all(&dir);
        if std::fs::create_dir_all(&dir).is_ok() {
            return Scratch(dir);
        }
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        Scratch(dir)
    }

    /// `name` in the directory, whether or not anything is there.
    pub(super) fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// A file from the repository, copied in under `name`: a short path to
    /// print, whatever directory the checkout sits in.
    pub(super) fn fixture(&self, from: &str, name: &str) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(from);
        let to = self.0.join(name);
        std::fs::copy(&source, &to).unwrap_or_else(|e| panic!("copy {}: {e}", source.display()));
        to
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
