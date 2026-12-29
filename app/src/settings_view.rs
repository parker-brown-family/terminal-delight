//! Settings, drawn: a book over the window, the nav on the left page and the
//! setting on the right, in the anatomy T3 Code gives its own settings.
//!
//! The model (pages, groups, glyphs, search) is `settings.rs`; the words are
//! `lang/settings.rs`. This file decides how a page looks and what each
//! control does. A control here calls the same function the old panel's
//! control called, so a setting has one implementation whichever way a person
//! reaches it. Rows whose setting still lives in a panel of its own carry an
//! Open button that closes the book and opens that panel, so nothing is lost
//! while the panels move in one by one (`docs/plans/settings-monolith/`).

use super::*;
use crate::settings::{self, Book, Heading, Host, Item, Page};
use crate::wtclean;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// While the book is filtered, which rows a page being drawn may show: the
/// titles the search found on that page, and how many of them have been
/// drawn so far (in the section being built, and on the whole page). The row
/// and section builders are associated functions with no `self` and are
/// shared with other surfaces, so the filter reaches them from here, set only
/// around one page's build in `settings_results` and absent everywhere else.
struct RowFilter {
    titles: std::collections::HashSet<String>,
    section: usize,
    page: usize,
}

thread_local! {
    static ROW_FILTER: std::cell::RefCell<Option<RowFilter>> =
        const { std::cell::RefCell::new(None) };
}

/// Whether a row titled `title` is drawn: always, unless the book is being
/// filtered and the search did not find it.
fn row_shown(title: &str) -> bool {
    ROW_FILTER.with_borrow_mut(|f| match f {
        None => true,
        // Compared as the search compares them: a page draws some titles in
        // sentence case (`sentence`) that its index holds as written.
        Some(f) if f.titles.contains(&settings::norm(title)) => {
            f.section += 1;
            f.page += 1;
            true
        }
        Some(_) => false,
    })
}

/// Whether the section whose rows were just built is drawn: always, unless
/// the book is being filtered and none of them matched. Its rows are built
/// as its arguments, just before it, so the count is theirs; reading it
/// starts the next section's count.
fn section_shown() -> bool {
    ROW_FILTER.with_borrow_mut(|f| match f {
        None => true,
        Some(f) => std::mem::take(&mut f.section) > 0,
    })
}

/// The Worktrees page's review: what the last look found, and whether the
/// remove button has been pressed once.
#[derive(Default)]
pub(crate) struct WtReview {
    pub(crate) busy: bool,
    /// Every worktree found, and how many repositories were looked in.
    pub(crate) got: Option<Result<(Vec<wtclean::Facts>, usize), String>>,
    /// The remove button has been pressed once; the next press removes.
    pub(crate) armed: bool,
    /// What the last removal did.
    pub(crate) said: Option<String>,
    pub(crate) task: Option<gpui::Task<()>>,
    /// Tests only: the directories and home to look in, instead of the
    /// window's panes and the person's own projects.
    pub(crate) fixture: Option<(Vec<PathBuf>, PathBuf)>,
}

/// Every repository the window's panes are in and every local project the
/// composer lists, each worktree in them read. Runs off the window's thread.
fn wt_gather(cwds: &[PathBuf], home: &Path) -> Result<(Vec<wtclean::Facts>, usize), String> {
    let mut dirs: Vec<PathBuf> = cwds
        .iter()
        .map(|c| std::fs::canonicalize(c).unwrap_or_else(|_| c.clone()))
        .collect();
    // Anything running in a worktree keeps it, not only this window's panes.
    let mut cwds = dirs.clone();
    cwds.extend(wtclean::process_cwds());
    dirs.extend(
        launcher::scan(&launcher::default_roots(home), 1000)
            .into_iter()
            .filter(|p| p.repo && p.machine.is_none())
            .map(|p| p.path),
    );
    let repos: BTreeSet<PathBuf> = dirs.iter().filter_map(|d| wtclean::repo_of(d)).collect();
    let cwds = cwds;
    let mut facts = Vec::new();
    for r in &repos {
        if let Ok(mut f) = wtclean::scan(r, &cwds) {
            facts.append(&mut f);
        }
    }
    Ok((facts, repos.len()))
}

/// What an Open button does once the book has closed.
type Then = fn(&mut Workspace, &mut Window, &mut Context<Workspace>);
/// What a switch does when pressed.
type Flip = fn(&mut Workspace, &mut Context<Workspace>);

/// A press, ready to hang on any element.
type Press = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;

/// A row's control, and what a press anywhere on its row does. A switch or
/// an Open button is only the mark that says what the row does: the whole
/// row is the target, as it is in every settings page people know. Parker,
/// 2026-11-10: *"click ANYWHERE on the card should open"*. The control keeps
/// its own press too, so it still works where it is drawn outside a row.
pub(crate) struct Ctl {
    el: AnyElement,
    press: Option<Press>,
    /// The control's id, which names its row (`<id>-row`) for the tests.
    id: Option<&'static str>,
}

impl From<AnyElement> for Ctl {
    fn from(el: AnyElement) -> Ctl {
        Ctl {
            el,
            press: None,
            id: None,
        }
    }
}

impl Ctl {
    /// The control drawn inside `f`'s element; the row's press is kept.
    fn wrap(self, f: impl FnOnce(AnyElement) -> AnyElement) -> Ctl {
        Ctl {
            el: f(self.el),
            ..self
        }
    }
}

/// The group every row is, so a row's hover can light its control.
const ROW: &str = "st-row";

/// The content column's widest: the measure a settings page reads at,
/// whatever the window. One width for every page and every panel shown in
/// place, so nothing stretches across a wide screen or shrinks to a tray.
pub(crate) const COLUMN_W: f32 = 880.;

/// Frost everything outside the element this sits in, for the frame: the
/// CRT post-pass blurs the window behind an overlay and leaves the overlay
/// sharp. Parker, 2026-11-09: *"BLUR the main surface while an over lay is
/// displayed."* Re-armed every frame it is drawn, so it lifts the frame after.
pub(crate) fn frost_behind() -> gpui::Div {
    div().absolute().inset_0().child(
        gpui::canvas(
            |bounds, window, _cx| {
                let sf = window.scale_factor();
                crate::warp::set_focus_blur(
                    [
                        f32::from(bounds.origin.x) * sf,
                        f32::from(bounds.origin.y) * sf,
                        f32::from(bounds.size.width) * sf,
                        f32::from(bounds.size.height) * sf,
                    ],
                    22.0 * sf,
                    12.0 * sf,
                    0.55,
                    10.0 * sf,
                );
            },
            |_, _, _, _| {},
        )
        .size_full(),
    )
}

/// The nav page's width, as T3's sidebar is narrower than its page.
const NAV_W: f32 = 232.;

impl Workspace {
    /// Open the book at `page`, or at the page it was last on.
    pub(crate) fn open_settings(&mut self, page: Option<Page>, cx: &mut Context<Self>) {
        let page = page.or(self.settings_last).unwrap_or(Page::General);
        self.settings = Some(Book::at(page));
        self.settings_last = Some(page);
        self.settings_landed(cx);
        cx.notify();
    }

    /// A page came on screen. The Worktrees page looks for worktrees the
    /// first time it shows, so the review is there without a press.
    ///
    /// Every window writes the same few files, so a page shows them as they are
    /// now. A press on the worktree rules or the launch defaults saves all of
    /// them, and would put back what another window has changed since.
    pub(crate) fn settings_landed(&mut self, cx: &mut Context<Self>) {
        match self.settings.as_ref().map(|b| b.page) {
            Some(Page::Worktrees) => {
                if self.wt_review.fixture.is_none() {
                    self.wt_prefs = wtclean::load(&instance::config_dir());
                }
                if self.wt_review.got.is_none() && !self.wt_review.busy {
                    self.wt_look(cx);
                }
            }
            Some(Page::Providers) => self.launch_defaults = launchpref::load(),
            Some(Page::Threads) => self.agents_prefs = agentcfg::load(),
            // Issue 196: this machine's other sessions are looked for as the
            // Environments page lands, in any window, scratch ones included.
            Some(Page::Environments) => self.local_look(cx),
            _ => {}
        }
    }

    fn wt_cwds(&self, cx: &App) -> Vec<PathBuf> {
        self.every_view()
            .iter()
            .filter_map(|v| v.read(cx).current_cwd().map(PathBuf::from))
            .collect()
    }

    /// Where to look: the panes' directories and home, or a test's.
    fn wt_where(&self, cx: &App) -> (Vec<PathBuf>, PathBuf) {
        match &self.wt_review.fixture {
            Some((cwds, home)) => (cwds.clone(), home.clone()),
            None => (self.wt_cwds(cx), session::home_dir()),
        }
    }

    fn wt_save(&mut self) {
        self.wt_review.armed = false;
        if let Err(e) = wtclean::save(&instance::config_dir(), &self.wt_prefs) {
            self.wt_review.said = Some(e);
        }
    }

    /// Look for worktrees, off the window's thread.
    pub(crate) fn wt_look(&mut self, cx: &mut Context<Self>) {
        if self.wt_review.busy {
            return;
        }
        let (cwds, home) = self.wt_where(cx);
        self.wt_review.busy = true;
        self.wt_review.armed = false;
        let task = cx.spawn(async move |this, cx| {
            let got = cx
                .background_spawn(async move { wt_gather(&cwds, &home) })
                .await;
            this.update(cx, |ws, cx| {
                ws.wt_review.busy = false;
                ws.wt_review.got = Some(got);
                cx.notify();
            })
            .ok();
        });
        self.wt_review.task = Some(task);
        cx.notify();
    }

    /// The candidates under the switches as they stand now.
    fn wt_doomed(&self) -> Vec<(PathBuf, PathBuf)> {
        let Some(Ok((facts, _))) = &self.wt_review.got else {
            return Vec::new();
        };
        let now = SystemTime::now();
        facts
            .iter()
            .filter(|f| wtclean::judge(f, &self.wt_prefs, now).removes())
            .map(|f| (f.repo.clone(), f.path.clone()))
            .collect()
    }

    /// The remove button: the first press arms it, the second removes every
    /// candidate with plain `git worktree remove` and looks again. A pane
    /// that moved into a candidate since the look keeps it.
    pub(crate) fn wt_remove_press(&mut self, cx: &mut Context<Self>) {
        let doomed = self.wt_doomed();
        if doomed.is_empty() || self.wt_review.busy {
            return;
        }
        if !self.wt_review.armed {
            self.wt_review.armed = true;
            cx.notify();
            return;
        }
        self.wt_review.armed = false;
        self.wt_review.busy = true;
        let (cwds, home) = self.wt_where(cx);
        let s = self.lang.strings().settings;
        let task = cx.spawn(async move |this, cx| {
            let (removed, refused, got) = cx
                .background_spawn(async move {
                    let mut canon: Vec<PathBuf> = cwds
                        .iter()
                        .map(|c| std::fs::canonicalize(c).unwrap_or_else(|_| c.clone()))
                        .collect();
                    canon.extend(wtclean::process_cwds());
                    let mut removed = 0usize;
                    let mut refused: Vec<String> = Vec::new();
                    for (repo, path) in doomed {
                        if canon.iter().any(|c| c.starts_with(&path)) {
                            continue;
                        }
                        match wtclean::remove(&repo, &path) {
                            Ok(()) => removed += 1,
                            Err(e) => refused.push(format!("{}: {e}", path.display())),
                        }
                    }
                    (removed, refused, wt_gather(&cwds, &home))
                })
                .await;
            this.update(cx, |ws, cx| {
                let mut said = lang::fill(s.wt_removed, &[("n", &removed.to_string())]);
                if let Some(first) = refused.first() {
                    said = format!(
                        "{said} \u{b7} {}",
                        lang::fill(
                            s.wt_failed,
                            &[("n", &refused.len().to_string()), ("first", first)]
                        )
                    );
                }
                ws.wt_review.busy = false;
                ws.wt_review.said = Some(said);
                ws.wt_review.got = Some(got);
                cx.notify();
            })
            .ok();
        });
        self.wt_review.task = Some(task);
        cx.notify();
    }

    /// Whether a hosted panel is still open, by its own flag.
    fn host_open(&self, h: Host) -> bool {
        match h {
            Host::Palette => self.theme_menu.is_some(),
            Host::Gauges => self.osd_menu.is_some(),
            Host::Updates => self.update_menu,
            Host::Admin => self.admin_menu,
            Host::Notices => self.notif_menu,
            Host::Keys => self.help_open,
            Host::Skills => self.agents_menu,
            Host::Savings => self.savings_menu,
            Host::Bug => self.bug_menu,
            Host::Plugins => self.plugins_menu,
            Host::Recover => self.dead_menu,
        }
    }

    /// The panel the book is showing in place, while it is open.
    pub(crate) fn hosting(&self) -> Option<Host> {
        self.settings
            .as_ref()
            .and_then(|b| b.host)
            .filter(|h| self.host_open(*h))
    }

    /// Close the panel shown in place and go back to the page. True when
    /// there was one.
    pub(crate) fn unhost(&mut self) -> bool {
        let Some(h) = self.hosting() else {
            if let Some(b) = self.settings.as_mut() {
                b.host = None;
            }
            return false;
        };
        match h {
            Host::Palette => {
                self.theme_menu = None;
                self.design_menu = None;
            }
            Host::Gauges => self.osd_menu = None,
            Host::Updates => self.close_updates(),
            Host::Admin => self.close_admin(),
            Host::Notices => self.notif_menu = false,
            Host::Keys => self.help_open = false,
            Host::Skills => {
                self.close_skill_form();
                self.agents_menu = false;
            }
            Host::Savings => self.savings_menu = false,
            Host::Bug => self.close_bug_menu(),
            Host::Plugins => self.plugins_menu = false,
            Host::Recover => self.dead_menu = false,
        }
        if let Some(b) = self.settings.as_mut() {
            b.host = None;
        }
        true
    }

    /// A panel's drawing goes onto the book's page when the book is showing
    /// it in place, and onto the window otherwise.
    pub(crate) fn host_or_root<E: IntoElement>(
        &self,
        h: Host,
        el: Option<E>,
        slot: &mut Option<AnyElement>,
    ) -> Option<AnyElement> {
        let el = el.map(IntoElement::into_any_element);
        if self.hosting() == Some(h) {
            *slot = el;
            None
        } else {
            el
        }
    }

    /// The title of the row that opened `h`, for the breadcrumb.
    fn host_title(&self, h: Host) -> &'static str {
        let s = self.lang.strings().settings;
        match h {
            Host::Palette => s.r_palette,
            Host::Gauges => s.r_gauges,
            Host::Updates => s.r_updates,
            Host::Admin => s.r_admin,
            Host::Notices => s.r_notices,
            Host::Keys => s.r_keys,
            Host::Skills => s.r_skill_list,
            Host::Savings => s.r_savings,
            Host::Bug => s.r_bug,
            Host::Plugins => s.r_plugins,
            Host::Recover => s.r_recover,
        }
    }

    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.unhost();
        if let Some(b) = self.settings.take() {
            self.settings_last = Some(b.page);
        }
        if let Some(which) = self.take_agents_drag() {
            self.agents_prefs =
                agentcfg::save_changed(&self.agents_prefs, &[agentcfg::Answer::of_slider(which)]);
        }
        cx.notify();
    }

    /// Esc without a context: a search is cleared, else the book is put
    /// away on the page it was on (`close_popups`).
    pub(crate) fn settings_peel(&mut self) {
        // A panel shown in place closes first, back to its page.
        if self.unhost() {
            return;
        }
        match self.settings.as_mut() {
            Some(b) if b.searching() => {
                b.query.clear();
                b.pick = 0;
            }
            Some(_) => {
                self.settings_last = self.settings.take().map(|b| b.page);
            }
            None => {}
        }
    }

    pub(crate) fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            self.close_settings(cx);
        } else {
            self.open_settings(None, cx);
        }
    }

    fn settings_go(&mut self, page: Page, cx: &mut Context<Self>) {
        self.unhost();
        if let Some(b) = self.settings.as_mut() {
            b.page = page;
            b.query.clear();
            b.pick = 0;
        }
        self.settings_last = Some(page);
        self.settings_landed(cx);
        cx.notify();
    }

    /// Escape: a search is cleared before the book closes. True when the
    /// book took the key.
    pub(crate) fn settings_escape(&mut self, cx: &mut Context<Self>) -> bool {
        match self.settings.as_mut() {
            Some(b) if b.searching() => {
                b.query.clear();
                b.pick = 0;
                cx.notify();
                true
            }
            Some(_) => {
                if !self.unhost() {
                    self.close_settings(cx);
                }
                cx.notify();
                true
            }
            None => false,
        }
    }

    /// The book's keyboard while it is open: typing searches, the arrows walk
    /// the pages (or the results while searching), Enter opens the lit
    /// result. Every key is the book's, so a stray letter never reaches the
    /// shell behind it; chords with Ctrl, Alt or Super are left alone except
    /// Ctrl+Backspace, which clears the search.
    pub(crate) fn settings_key(&mut self, ks: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        if self.settings.is_none() {
            return false;
        }
        // A panel shown in place keeps its own keys (the language search,
        // the keys sheet's filter); Esc reaches `close_popups`, which closes
        // it back to the page.
        if self.hosting().is_some() {
            return false;
        }
        let m = &ks.modifiers;
        let key = ks.key.as_str();
        if key == "escape" {
            return self.settings_escape(cx);
        }
        if matches!(key, "left" | "right")
            && !(m.control || m.alt || m.platform || m.function || m.shift)
            && self
                .settings
                .as_ref()
                .is_some_and(|b| b.page == Page::Appearance && !b.searching())
        {
            let choices = skin::gallery_skins(cx);
            if let Some(i) = choices
                .iter()
                .position(|(id, _)| *id == skin::active_id(cx))
            {
                let n = choices.len();
                let next = if key == "right" {
                    (i + 1) % n
                } else {
                    (i + n - 1) % n
                };
                self.settings_choose_skin(&choices[next].0, cx);
            }
            return true;
        }
        let pages = self.settings_hit_pages();
        if key == "," && m.control {
            self.close_settings(cx);
            return true;
        }
        let Some(b) = self.settings.as_mut() else {
            return false;
        };
        match key {
            "backspace" if m.control => b.query.clear(),
            "backspace" => {
                b.query.pop();
                b.pick = 0;
            }
            "down" | "up" if b.searching() => {
                b.pick = if key == "down" {
                    (b.pick + 1).min(pages.len().saturating_sub(1))
                } else {
                    b.pick.saturating_sub(1)
                };
            }
            "down" | "up" | "tab" => {
                b.page = b.page.step(key != "up" && !(key == "tab" && m.shift));
                self.settings_last = Some(b.page);
            }
            "enter" if b.searching() => {
                if let Some(page) = pages.get(b.pick).copied() {
                    b.page = page;
                    b.query.clear();
                    b.pick = 0;
                    self.settings_last = Some(page);
                }
            }
            _ if m.control || m.alt || m.platform || m.function => return false,
            _ => {
                if let Some(ch) = ks
                    .key_char
                    .as_deref()
                    .filter(|c| !c.chars().any(char::is_control))
                {
                    if b.query.chars().count() < 48 {
                        b.query.push_str(ch);
                        b.pick = 0;
                    }
                }
            }
        }
        self.settings_landed(cx);
        cx.notify();
        true
    }

    fn page_name(&self, p: Page) -> &'static str {
        page_name_in(self.lang, p)
    }

    fn heading_name(&self, h: Heading) -> &'static str {
        let s = self.lang.strings().settings;
        match h {
            Heading::Agents => s.h_agents,
            Heading::Code => s.h_code,
            Heading::Connections => s.h_connections,
        }
    }

    pub(crate) fn settings_items(&self) -> Vec<Item> {
        settings_items_in(self.lang)
    }

    /// The pages the filter found something on, in nav order: the ones the
    /// filtered book shows, and the ones ↑ ↓ pick between and Enter opens.
    fn settings_hit_pages(&self) -> Vec<Page> {
        let hits = self.settings_hits();
        Page::all()
            .filter(|p| hits.iter().any(|h| h.page == *p))
            .collect()
    }

    fn settings_hits(&self) -> Vec<Item> {
        let Some(b) = self.settings.as_ref() else {
            return Vec::new();
        };
        let items = self.settings_items();
        settings::search(&b.query, &items)
            .into_iter()
            .map(|i| items[i].clone())
            .collect()
    }
}

/// A page's name in a language.
fn page_name_in(l: lang::Lang, p: Page) -> &'static str {
    let s = l.strings().settings;
    match p {
        Page::General => s.p_general,
        Page::Appearance => s.p_appearance,
        Page::Interface => s.s_interface,
        Page::WindowChrome => s.p_window_chrome,
        Page::PaneParts => s.s_pane_parts,
        Page::Notifications => s.p_notifications,
        Page::Keybindings => s.p_keybindings,
        Page::Providers => s.p_providers,
        Page::Threads => s.p_threads,
        Page::Projects => s.p_projects,
        Page::Worktrees => s.p_worktrees,
        Page::SourceControl => s.p_source_control,
        Page::Environments => s.p_environments,
        Page::Access => s.p_access,
        Page::Maintenance => s.p_maintenance,
        Page::Labs => s.p_labs,
        Page::About => s.p_about,
        Page::Archive => s.p_archive,
    }
}

/// A row title as a sentence: the tray spells its switches in lower case,
/// a book row starts with a capital. Words in capitals stay as they are, and
/// a script with no case is untouched.
fn sentence(title: &str) -> String {
    let mut c = title.chars();
    match c.next() {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The window size's range, as the scrubber and `set_scale` clamp it.
const SCALE_MIN: f32 = 0.7;
const SCALE_MAX: f32 = 1.6;

/// One step of the size from `at`: to the next tenth `by` points at, so a
/// size dragged to 1.03 steps to 1.1 or 1.0, never to 1.13.
fn scale_step(at: f32, by: f32) -> f32 {
    let tenths = at * 10.;
    let next = if by > 0. {
        (tenths + 0.001).floor() + 1.
    } else {
        (tenths - 0.001).ceil() - 1.
    };
    (next / 10.).clamp(SCALE_MIN, SCALE_MAX)
}

/// UI CONFIG's switches: what the window's own chrome
/// shows, then what every pane shows. One table, read by the page that draws
/// the rows and by the search that finds them. Each row flips its keys
/// together, as the surface config's switch for it does.
type UiRow = (
    &'static str,
    fn(&'static lang::Strings) -> &'static str,
    &'static [uiconfig::Key],
);

const UI_INTERFACE: &[UiRow] = &[
    (
        "st-ui-glyphs",
        |t| t.ui.ui_menu_glyphs,
        uiconfig::Key::MENU_GLYPHS,
    ),
    ("st-ui-counts", |t| t.ui.ui_counts, &[uiconfig::Key::Counts]),
    ("st-ui-scale", |t| t.ui.ui_scale, &[uiconfig::Key::Scale]),
    (
        "st-ui-splits",
        |t| t.ui.ui_splits,
        &[uiconfig::Key::SplitButtons],
    ),
    (
        "st-ui-rows",
        |t| t.ui.ui_option_rows,
        &[uiconfig::Key::OptionRows],
    ),
];

const UI_WINDOW_CHROME: &[UiRow] = &[
    (
        "st-ui-mark",
        |t| t.ui.ui_app_mark,
        &[uiconfig::Key::AppMark],
    ),
    (
        "st-ui-notice",
        |t| t.ui.ui_git_notice,
        &[uiconfig::Key::GitNotice],
    ),
    (
        "st-ui-counter",
        |t| t.ui.ui_agent_counter,
        &[uiconfig::Key::AgentCounter],
    ),
    ("st-ui-spine", |t| t.ui.ui_spine, &[uiconfig::Key::Spine]),
    ("st-ui-bar", |t| t.ui.ui_left_bar, &[uiconfig::Key::LeftBar]),
    (
        "st-ui-bar-head",
        |t| t.ui.ui_bar_header,
        &[uiconfig::Key::LeftBarHeader],
    ),
    (
        "st-ui-allowance",
        |t| t.ui.ui_allowance,
        &[uiconfig::Key::Allowance],
    ),
];

const UI_PANE_PARTS: &[UiRow] = &[
    ("st-ui-p-logo", |t| t.ui.ui_logo, &[uiconfig::Key::PaneLogo]),
    ("st-ui-p-mode", |t| t.ui.ui_mode, &[uiconfig::Key::PaneMode]),
    ("st-ui-p-face", |t| t.ui.ui_face, &[uiconfig::Key::PaneFace]),
    (
        "st-ui-p-agent",
        |t| t.parts.pane_launch_agent_chip,
        &[uiconfig::Key::PaneAgent],
    ),
    (
        "st-ui-p-handover",
        |t| t.ui.ui_handover,
        &[uiconfig::Key::PaneHandover],
    ),
    (
        "st-ui-p-surface",
        |t| t.ui.ui_surface,
        &[uiconfig::Key::PaneSurface],
    ),
    (
        "st-ui-p-sliders",
        |t| t.ui.ui_sliders,
        &[uiconfig::Key::PaneSliders],
    ),
    (
        "st-ui-p-close",
        |t| t.ui.ui_close,
        &[uiconfig::Key::PaneClose],
    ),
    (
        "st-ui-p-notes",
        |t| t.ui.ui_notes,
        &[uiconfig::Key::PaneNotes],
    ),
];

/// Everything the search can find: each page by its name, and each row by
/// its title, with its plain line, its section and its page as terms.
/// Kept beside the pages that draw the rows; the test
/// `every_page_has_rows_the_search_can_find` holds the two together.
fn settings_items_in(l: lang::Lang) -> Vec<Item> {
    let t = l.strings();
    let s = t.settings;
    let ui = t.ui;
    let rows: &[(Page, &str, &str, &str)] = &[
        (Page::General, s.s_language, s.r_language, s.r_language_sub),
        (Page::General, s.s_window, s.r_scale, s.r_scale_sub),
        (Page::General, s.s_window, s.r_updates, s.r_updates_sub),
        (Page::General, s.s_window, s.r_admin, s.r_admin_sub),
        (Page::Appearance, ui.pal_hdr_skin, ui.pal_hdr_skin, ""),
        (Page::Appearance, s.s_look, s.r_palette, s.r_palette_sub),
        (Page::Appearance, s.s_look, s.r_gauges, s.r_gauges_sub),
        (Page::Appearance, s.s_agent_panes, s.r_tint, s.r_tint_sub),
        (Page::Interface, ui.ui_hdr, ui.ui_set_design, ""),
        (Page::Interface, ui.ui_hdr, ui.ui_new_windows, ""),
        (
            Page::Notifications,
            s.s_notices,
            s.r_notices,
            s.r_notices_sub,
        ),
        (Page::Keybindings, s.s_keys, s.r_keys, s.r_keys_sub),
        (
            Page::Keybindings,
            s.s_keys,
            s.r_settings_key,
            s.r_settings_key_sub,
        ),
        (Page::Providers, s.s_skills, s.r_skills, s.r_skills_sub),
        (
            Page::Providers,
            s.s_skills,
            s.r_skill_list,
            s.r_skill_list_sub,
        ),
        (Page::Providers, s.s_launch, s.r_local, ""),
        (Page::Threads, s.s_rest, ui.ag_rest_name, ui.ag_rest_blurb),
        (Page::Threads, s.s_rest, ui.ag_rest_after, ""),
        (Page::Threads, s.s_rest, ui.ag_sleep_name, ui.ag_sleep_blurb),
        (Page::Threads, s.s_rest, ui.ag_sleep_after, ""),
        (
            Page::Projects,
            s.s_projects,
            s.r_add_project,
            s.r_add_project_sub,
        ),
        (Page::Projects, s.s_projects, s.r_projects_file, ""),
        (
            Page::Worktrees,
            s.s_cleanup,
            s.r_wt_merged,
            s.r_wt_merged_sub,
        ),
        (
            Page::Worktrees,
            s.s_cleanup,
            s.r_wt_inactive,
            s.r_wt_inactive_sub,
        ),
        (
            Page::Worktrees,
            s.s_cleanup,
            s.r_wt_unchanged,
            s.r_wt_unchanged_sub,
        ),
        (Page::Worktrees, s.s_cleanup, s.r_wt_keep, s.r_wt_keep_sub),
        (Page::Worktrees, s.s_wt_review, s.r_wt_scan, ""),
        (
            Page::SourceControl,
            s.s_coordination,
            s.r_coordination,
            s.r_coordination_sub,
        ),
        (
            Page::Threads,
            s.s_handovers,
            s.r_artifacts,
            s.r_artifacts_sub,
        ),
        (
            Page::Threads,
            s.s_handovers,
            s.r_art_where,
            s.r_art_where_sub,
        ),
        (Page::Environments, s.s_machines, s.r_machines, ""),
        (Page::Access, s.s_access, s.r_server, s.r_server_sub),
        (Page::Access, s.s_access, s.r_expose, s.r_expose_sub),
        (Page::Access, s.s_access, s.r_events, s.r_events_sub),
        (Page::Access, s.s_access, s.r_writes, s.r_writes_sub),
        (Page::Access, s.s_access, s.r_images, s.r_images_sub),
        (Page::Access, s.s_team, t.team.st_title, t.team.st_sub),
        (
            Page::Access,
            s.s_team,
            t.team.reader_title,
            t.team.reader_sub,
        ),
        (Page::Access, s.s_team, s.r_floor, s.r_floor_sub),
        (Page::Maintenance, s.s_usage, s.r_savings, s.r_savings_sub),
        (Page::Maintenance, s.s_usage, s.r_bug, s.r_bug_sub),
        (Page::Labs, s.s_plugins, s.r_plugins, s.r_plugins_sub),
        (Page::About, s.s_build, s.r_version, ""),
        (Page::About, s.s_build, s.r_commit, ""),
        (Page::About, s.s_build, s.r_wire, s.r_wire_sub),
        (Page::About, s.s_build, s.r_core, ""),
        (Page::Archive, s.s_recover, s.r_recover, s.r_recover_sub),
    ];
    let ui_rows = UI_INTERFACE
        .iter()
        .map(|(_, title, _)| (Page::Interface, s.s_interface, title(l.strings()), ""))
        .chain(UI_WINDOW_CHROME.iter().map(|(_, title, _)| {
            (
                Page::WindowChrome,
                s.p_window_chrome,
                title(l.strings()),
                "",
            )
        }))
        .chain(
            UI_PANE_PARTS
                .iter()
                .map(|(_, title, _)| (Page::PaneParts, s.s_pane_parts, title(l.strings()), "")),
        )
        .collect::<Vec<_>>();
    let mut items: Vec<Item> = rows
        .iter()
        .chain(ui_rows.iter())
        .map(|(page, section, title, sub)| Item {
            page: *page,
            title: (*title).to_string(),
            terms: vec![
                (*sub).to_string(),
                (*section).to_string(),
                page_name_in(l, *page).to_string(),
            ],
            secondary: false,
        })
        .collect();
    items.extend(Page::all().map(|p| Item {
        page: p,
        title: page_name_in(l, p).to_string(),
        terms: vec![p.id().to_string()],
        secondary: true,
    }));
    items
}

impl Workspace {
    // ---- pieces --------------------------------------------------------

    /// A row: its title and plain line on the left, its control on the right.
    pub(super) fn st_row(
        th: &theme::Theme,
        sk: &skin::Skin,
        title: &str,
        sub: Option<String>,
        control: Option<Ctl>,
    ) -> gpui::Div {
        Self::st_row_shown(th, sk, title, sub, None, control)
    }

    /// A row with a picture of what it changes between its words and its
    /// control. A row whose control acts is one target: a press anywhere on
    /// it acts, and it lights under the pointer.
    fn st_row_shown(
        th: &theme::Theme,
        sk: &skin::Skin,
        title: &str,
        sub: Option<String>,
        sample: Option<AnyElement>,
        control: Option<Ctl>,
    ) -> gpui::Div {
        let acc = th.accent;
        let (control, press, id) = match control {
            Some(c) => (Some(c.el), c.press, c.id),
            None => (None, None, None),
        };
        let shown = row_shown(title);
        div()
            .group(ROW)
            .when_some(id, |d, id| d.debug_selector(move || format!("{id}-row")))
            .when_some(press, |d, press| {
                d.cursor_pointer()
                    .hover(move |st| st.bg(acc.alpha(0.08)))
                    .on_mouse_down(MouseButton::Left, press)
            })
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_4()
            .px_3()
            .py(px(9.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .flex_1()
                    .min_w(px(112.))
                    .when_some(id, |d, id| d.debug_selector(move || format!("{id}-label")))
                    .child(
                        div()
                            .text_size(sk.text_px(10.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(th.text)
                            .child(SharedString::from(title.to_string())),
                    )
                    // One line each: a line break inside one text measures
                    // short, and the section clips what overflows its rows.
                    .children(sub.into_iter().flat_map(|s| {
                        s.lines()
                            .filter(|l| !l.is_empty())
                            .map(|l| {
                                div()
                                    .text_size(sk.text_px(8.5))
                                    .text_color(th.text.alpha(0.6))
                                    .child(SharedString::from(l.to_string()))
                            })
                            .collect::<Vec<_>>()
                    })),
            )
            .children(sample)
            .children(control)
            // Last, so it outranks the `flex` above: a filtered-out row is
            // not drawn, and its section leaves it out of the rules.
            .when(!shown, |d| d.hidden())
    }

    /// A section: its title in sentence case over a rounded group of rows
    /// with a hairline between each.
    pub(super) fn st_section(
        th: &theme::Theme,
        sk: &skin::Skin,
        id: &'static str,
        title: &str,
        rows: Vec<gpui::Div>,
    ) -> AnyElement {
        if !section_shown() {
            return div().id(id).hidden().into_any_element();
        }
        // A row the filter hid is dropped here rather than drawn hidden, so
        // the hairline between rows is counted among the rows left.
        let rows: Vec<gpui::Div> = rows
            .into_iter()
            .filter_map(|mut r| (r.style().display != Some(gpui::Display::None)).then_some(r))
            .collect();
        let rule = px(sk.m.hairline.max(1.));
        div()
            .id(id)
            .debug_selector(move || id.into())
            // A section never shrinks to the column: its box clips (for the
            // rows' hover at its rounded corners), and a clipping flex item
            // may otherwise be squeezed below its content.
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(sk.text_px(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(th.text.alpha(0.92))
                    .child(SharedString::from(title.to_string())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(sk.radius())
                    .flex_shrink_0()
                    .overflow_hidden()
                    .border(sk.box_border(1.))
                    .border_color(th.text.alpha(0.14))
                    .bg(th.text.alpha(0.03))
                    .children(rows.into_iter().enumerate().map(move |(i, r)| {
                        r.when(i > 0, |d| d.border_t(rule).border_color(sk.ink.rule))
                    })),
            )
            .into_any_element()
    }

    fn st_switch(
        &self,
        th: &theme::Theme,
        sk1: &skin::Skin,
        id: &'static str,
        on: bool,
        flip: Flip,
        cx: &mut Context<Self>,
    ) -> Ctl {
        let press = move |cx: &mut Context<Self>| -> Press {
            Box::new(cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                cx.stop_propagation();
                flip(ws, cx);
                cx.notify();
            }))
        };
        Ctl {
            el: div()
                .id(id)
                .debug_selector(move || id.into())
                .cursor_pointer()
                .child(slider_switch(on, th, sk1))
                .on_mouse_down(MouseButton::Left, press(cx))
                .into_any_element(),
            press: Some(press(cx)),
            id: Some(id),
        }
    }

    fn settings_choose_skin(&mut self, id: &str, cx: &mut Context<Self>) {
        match skin::select(cx, id) {
            Ok(_) => self.save(cx),
            Err(e) => eprintln!("terminal-delight: {e}"),
        }
        cx.notify();
    }

    fn st_skin_gallery(
        &self,
        look: &theme::Theme,
        sk: &skin::Skin,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let t = self.lang.strings();
        if !row_shown(t.ui.pal_hdr_skin) {
            return div().hidden();
        }
        let active = skin::active_id(cx);
        let caption = skin::picker_caption(&active, t, sk.text_controls());
        let mut gallery = div().w_full().flex().flex_wrap().gap(px(4.));
        for (id, spec) in skin::gallery_skins(cx) {
            let selected = id == active;
            let caption = skin::picker_caption(&id, t, sk.text_controls()).to_owned();
            let selector = format!("st-skin-{id}");
            let hint = if selected { sk.ink.mark } else { sk.ink.rule };
            gallery = gallery.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .w(px(98.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(hint)
                    .rounded(sk.radius())
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(settings_preview::skin_sample(look, &spec))
                    .child(
                        div()
                            .w_full()
                            .px(px(3.))
                            .h(px(16.))
                            .line_height(px(15.))
                            .truncate()
                            .text_size(sk.text_px(9.))
                            .text_color(sk.ink.ink)
                            .when(selected, |d| {
                                d.bg(sk.ink.mark_wash)
                                    .debug_selector(|| "st-current-skin".into())
                            })
                            .child(caption),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _, _, cx| {
                            cx.stop_propagation();
                            ws.settings_choose_skin(&id, cx);
                        }),
                    ),
            );
        }
        div()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(sk.text_px(10.))
                    .text_color(sk.ink.ink)
                    .child(format!("←  →    {caption} · {}", t.parts.ctl_selected)),
            )
            .child(gallery)
    }

    /// Every language by its own name, the one in use lit. A press changes
    /// every word in the window at once.
    fn st_languages(&self, th: &theme::Theme, sk: &skin::Skin, cx: &mut Context<Self>) -> Ctl {
        let now = self.lang;
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .w_full()
            .gap_1()
            .children(lang::Lang::ALL.iter().copied().map(|l| {
                let id = SharedString::from(format!("st-lang-{}", l.code()));
                let sel = id.to_string();
                let acc = th.accent;
                sk.chip(l == now)
                    .id(id)
                    .debug_selector(move || sel.clone())
                    .cursor_pointer()
                    .hover(move |st| st.bg(acc.alpha(0.14)))
                    .text_size(sk.text_px(9.5))
                    .text_color(th.text)
                    .child(l.native())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            ws.lang = l;
                            lang::set_current(l);
                            ws.save(cx);
                            cx.notify();
                        }),
                    )
            }))
            .into_any_element()
            .into()
    }

    /// The window's size as a stepper: smaller, the size now, larger. The
    /// steps are the scrubber's own range in tenths.
    fn st_scale(&self, th: &theme::Theme, sk: &skin::Skin, cx: &mut Context<Self>) -> Ctl {
        let now = theme::outer_choice(cx).grade.scale;
        let step = |id: &'static str, glyph: &'static str, by: f32, live: bool| {
            let acc = th.accent;
            sk.chip(false)
                .id(id)
                .debug_selector(move || id.into())
                .text_size(sk.text_px(10.5))
                .text_color(th.text.alpha(if live { 0.95 } else { 0.3 }))
                .when(live, |d| {
                    d.cursor_pointer().hover(move |st| st.bg(acc.alpha(0.14)))
                })
                .child(glyph)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        let at = theme::outer_choice(cx).grade.scale;
                        ws.set_scale(scale_step(at, by), cx);
                        cx.notify();
                    }),
                )
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(step(
                "st-scale-down",
                "\u{2212}",
                -0.1,
                now > SCALE_MIN + 0.001,
            ))
            .child(
                div()
                    .id("st-scale-now")
                    .debug_selector(|| "st-scale-now".into())
                    .min_w(px(44.))
                    .flex()
                    .justify_center()
                    .text_size(sk.text_px(10.))
                    .text_color(th.text)
                    .child(format!("{}%", (now * 100.).round() as i32)),
            )
            .child(step("st-scale-up", "+", 0.1, now < SCALE_MAX - 0.001))
            .into_any_element()
            .into()
    }

    /// Where a person's click opens an artifact: the floating square or the
    /// side panel, the one in force lit.
    fn st_art_place(&self, th: &theme::Theme, sk: &skin::Skin, cx: &mut Context<Self>) -> Ctl {
        let s = self.lang.strings().settings;
        let now = docopen::artifact_place();
        let acc = th.accent;
        div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .gap_1()
            .children(
                [
                    (
                        docopen::ArtifactPlace::Square,
                        "st-art-square",
                        s.art_square,
                    ),
                    (docopen::ArtifactPlace::Side, "st-art-side", s.art_side),
                ]
                .into_iter()
                .map(|(place, id, word)| {
                    sk.chip(place == now)
                        .id(id)
                        .debug_selector(move || id.into())
                        .cursor_pointer()
                        .hover(move |st| st.bg(acc.alpha(0.14)))
                        .text_size(sk.text_px(9.5))
                        .text_color(th.text)
                        .child(word)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                                cx.stop_propagation();
                                ws.set_artifact_place(place, cx);
                            }),
                        )
                }),
            )
            .into_any_element()
            .into()
    }

    /// A UI CONFIG row's switch: on while every key it holds is shown, and a
    /// press flips them together, as the surface config's own switch does.
    fn st_ui_switch(
        &self,
        th: &theme::Theme,
        sk1: &skin::Skin,
        id: &'static str,
        keys: &'static [uiconfig::Key],
        cx: &mut Context<Self>,
    ) -> Ctl {
        let on = keys.iter().all(|k| uiconfig::shown(cx, *k));
        let press = move |cx: &mut Context<Self>| -> Press {
            Box::new(cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                cx.stop_propagation();
                ws.flip_ui(keys, !on, cx);
                cx.notify();
            }))
        };
        Ctl {
            el: div()
                .id(id)
                .debug_selector(move || id.into())
                .cursor_pointer()
                .child(slider_switch(on, th, sk1))
                .on_mouse_down(MouseButton::Left, press(cx))
                .into_any_element(),
            press: Some(press(cx)),
            id: Some(id),
        }
    }

    /// The combined Menu glyphs switch is convenient, but each corner button
    /// must remain independently configurable in Settings as it was in the
    /// hosted palette. A chip stops the row's combined-switch press.
    fn st_ui_glyphs(sk: &skin::Skin, cx: &mut Context<Self>) -> AnyElement {
        use uiconfig::Key as K;
        let mut chips = div().flex().flex_row().flex_wrap().gap_1();
        for (glyph, key, id) in [
            ("\u{1f4dc}", K::Artifacts, "st-ui-g-artifacts"),
            ("\u{1f3a8}", K::Surfaces, "st-ui-g-surfaces"),
            ("\u{1f4ca}", K::Sliders, "st-ui-g-sliders"),
            ("\u{1f916}", K::Agents, "st-ui-g-agents"),
            ("\u{1faa6}", K::Graveyard, "st-ui-g-graveyard"),
            ("\u{1f514}", K::Notifications, "st-ui-g-notifications"),
            ("\u{1f41e}", K::BugReport, "st-ui-g-bug"),
            ("\u{1f9e9}", K::Plugins, "st-ui-g-plugins"),
        ] {
            let on = uiconfig::shown(cx, key);
            chips = chips.child(
                sk.chip(on)
                    .id(id)
                    .debug_selector(move || id.into())
                    .cursor_pointer()
                    .when(!on, |d| d.opacity(0.35))
                    .child(sk.control_text(glyph))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            ws.flip_ui(&[key], !on, cx);
                        }),
                    ),
            );
        }
        chips.into_any_element()
    }

    /// The button on a row whose setting still has a panel of its own. With a
    /// `host` the panel opens in place, on this page of the book; without one
    /// (the composer, the Threshing Floor, which are whole surfaces) the book
    /// closes and the surface opens.
    fn st_open(
        &self,
        th: &theme::Theme,
        sk: &skin::Skin,
        id: &'static str,
        host: Option<Host>,
        then: Then,
        cx: &mut Context<Self>,
    ) -> Ctl {
        let acc = th.accent;
        let press = move |cx: &mut Context<Self>| -> Press {
            Box::new(cx.listener(move |ws, _: &MouseDownEvent, w, cx| {
                cx.stop_propagation();
                match host {
                    Some(h) => {
                        ws.unhost();
                        if let Some(b) = ws.settings.as_mut() {
                            b.host = Some(h);
                        }
                    }
                    None => ws.close_settings(cx),
                }
                then(ws, w, cx);
                cx.notify();
            }))
        };
        // In place, the panel opens on this page (a chevron); otherwise the
        // book closes and the surface opens (an arrow out).
        let mark = if host.is_some() {
            "\u{203a}"
        } else {
            "\u{2197}"
        };
        Ctl {
            el: div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_shrink_0()
                .px_3()
                .py_1()
                .rounded(sk.radius())
                .border(sk.box_border(1.))
                .border_color(th.text.alpha(0.22))
                .text_size(sk.text_px(9.5))
                .text_color(th.text.alpha(0.9))
                .cursor_pointer()
                .group_hover(ROW, move |s| {
                    s.bg(acc.alpha(0.14)).border_color(acc.alpha(0.7))
                })
                .hover(move |s| s.bg(acc.alpha(0.2)).border_color(acc.alpha(0.85)))
                .child(SharedString::from(format!(
                    "{} {mark}",
                    self.lang.strings().settings.open
                )))
                .on_mouse_down(MouseButton::Left, press(cx))
                .into_any_element(),
            press: Some(press(cx)),
            id: Some(id),
        }
    }

    /// The UI set belongs with the Interface switches in the book, rather
    /// than at the foot of the theme palette.
    fn st_ui_sets(&self, sk: &skin::Skin, cx: &mut Context<Self>) -> Ctl {
        let ui = self.lang.strings().ui;
        let choice = uiconfig::choice(cx);
        let active = uiconfig::active_set(cx);
        let mut buttons = div().flex().flex_row().flex_wrap().items_center().gap_2();
        buttons = buttons.child(
            Self::bezel_btn_s(
                sk,
                ui.ui_set_design,
                !choice.has_flips() && choice.set.is_none(),
                0.85,
            )
            .id("st-ui-set-design")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|ws, _: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                    ws.pick_ui_set(None, cx);
                }),
            ),
        );
        for set in uiconfig::sets(cx) {
            let lit = !choice.has_flips() && choice.set.is_some() && set.id == active;
            let id = set.id.clone();
            let caption = if set.id == uiconfig::CLEAN {
                self.lang.strings().thm_clean.to_string()
            } else {
                set.name.clone()
            };
            buttons = buttons.child(
                Self::bezel_btn_s(sk, &caption, lit, 0.85)
                    .id(SharedString::from(format!("st-ui-set-{id}")))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            ws.pick_ui_set(Some(id.clone()), cx);
                        }),
                    ),
            );
        }
        if choice.has_yours() {
            buttons = buttons.child(
                Self::bezel_btn_s(sk, ui.ui_yours, choice.has_flips(), 0.85)
                    .id("st-ui-set-yours")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|ws, _: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            ws.pick_ui_yours(cx);
                        }),
                    ),
            );
        }
        buttons.into_any_element().into()
    }

    fn st_new_windows(&self, sk: &skin::Skin, cx: &mut Context<Self>) -> Ctl {
        let ui = self.lang.strings().ui;
        let mut buttons = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(if self.new_window_saved {
                ui.ui_saved
            } else {
                ui.pal_thm_deco
            })
            .child(
                Self::bezel_btn_s(sk, ui.ui_use_this, false, 0.85)
                    .id("st-ui-use-window")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|ws, _: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            ws.save_new_window(cx);
                        }),
                    ),
            );
        if self.new_window_saved {
            buttons = buttons.child(
                Self::bezel_btn_s(sk, ui.pal_thm_deco, false, 0.85)
                    .id("st-ui-reset-window")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|ws, _: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            ws.clear_new_window(cx);
                        }),
                    ),
            );
        }
        buttons.into_any_element().into()
    }

    /// A button that acts inside the book.
    fn st_button(
        th: &theme::Theme,
        sk: &skin::Skin,
        id: &'static str,
        label: String,
        lit: bool,
        flip: Flip,
        cx: &mut Context<Self>,
    ) -> Ctl {
        let acc = th.accent;
        let press = move |cx: &mut Context<Self>| -> Press {
            Box::new(cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                cx.stop_propagation();
                flip(ws, cx);
                cx.notify();
            }))
        };
        Ctl {
            el: div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_shrink_0()
                .px_3()
                .py_1()
                .rounded(sk.radius())
                .border(sk.box_border(1.))
                .border_color(if lit { acc } else { th.text.alpha(0.22) })
                .when(lit, |d| d.bg(acc.alpha(0.18)))
                .text_size(sk.text_px(9.5))
                .text_color(th.text.alpha(0.9))
                .cursor_pointer()
                .group_hover(ROW, move |st| {
                    st.bg(acc.alpha(0.14)).border_color(acc.alpha(0.7))
                })
                .hover(move |st| st.bg(acc.alpha(0.2)).border_color(acc.alpha(0.85)))
                .child(SharedString::from(label))
                .on_mouse_down(MouseButton::Left, press(cx))
                .into_any_element(),
            press: Some(press(cx)),
            id: Some(id),
        }
    }

    /// The Worktrees page: T3's Cleanup rules, then the review of what they
    /// would remove, with the remove button that needs a second press.
    fn wt_page(
        &self,
        th: &theme::Theme,
        sk: &skin::Skin,
        sk1: &skin::Skin,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let s = self.lang.strings().settings;
        let p = &self.wt_prefs;
        let acc = th.accent;
        let step = |id: &'static str, label: &str, delta: i32| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .px_2()
                .rounded(sk.radius())
                .border(sk.box_border(1.))
                .border_color(th.text.alpha(0.22))
                .text_size(sk.text_px(10.))
                .cursor_pointer()
                .hover(move |st| st.bg(acc.alpha(0.14)))
                .child(SharedString::from(label.to_string()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        let d = ws.wt_prefs.days() as i32 + delta;
                        ws.wt_prefs.inactive_days = Some(d.clamp(1, 365) as u32);
                        ws.wt_save();
                        cx.notify();
                    }),
                )
        };
        let stepper = div()
            .flex()
            .items_center()
            .gap_2()
            .child(step("st-wt-days-less", "\u{2212}", -1))
            .child(
                div()
                    .min_w(px(52.))
                    .text_size(sk.text_px(9.5))
                    .text_color(th.text)
                    .child(SharedString::from(lang::fill(
                        s.wt_days,
                        &[("n", &p.days().to_string())],
                    ))),
            )
            .child(step("st-wt-days-more", "+", 1));
        let cleanup = vec![
            Self::st_row(
                th,
                sk,
                s.r_wt_merged,
                Some(s.r_wt_merged_sub.into()),
                Some(self.st_switch(
                    th,
                    sk1,
                    "st-wt-merged",
                    p.merged_on(),
                    |ws, _| {
                        ws.wt_prefs.merged = Some(!ws.wt_prefs.merged_on());
                        ws.wt_save();
                    },
                    cx,
                )),
            ),
            Self::st_row(
                th,
                sk,
                s.r_wt_inactive,
                Some(s.r_wt_inactive_sub.into()),
                Some(
                    self.st_switch(
                        th,
                        sk1,
                        "st-wt-inactive",
                        p.inactive_on(),
                        |ws, _| {
                            ws.wt_prefs.inactive = Some(!ws.wt_prefs.inactive_on());
                            ws.wt_save();
                        },
                        cx,
                    )
                    .wrap(|sw| {
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(stepper)
                            .child(sw)
                            .into_any_element()
                    }),
                ),
            ),
            Self::st_row(
                th,
                sk,
                s.r_wt_unchanged,
                Some(s.r_wt_unchanged_sub.into()),
                Some(self.st_switch(
                    th,
                    sk1,
                    "st-wt-unchanged",
                    p.unchanged_on(),
                    |ws, _| {
                        ws.wt_prefs.unchanged = Some(!ws.wt_prefs.unchanged_on());
                        ws.wt_save();
                    },
                    cx,
                )),
            ),
            Self::st_row(
                th,
                sk,
                s.r_wt_keep,
                Some(s.r_wt_keep_sub.into()),
                Some(Self::st_value(th, sk, s.wt_always.into())),
            ),
        ];
        // The review.
        let r = &self.wt_review;
        let home = session::home_dir();
        let short = |path: &Path| match path.strip_prefix(&home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        };
        let now = SystemTime::now();
        let mut review = Vec::new();
        let (status, judged): (String, Vec<(&wtclean::Facts, wtclean::Verdict)>) =
            match (&r.got, r.busy) {
                (_, true) => (s.wt_busy.into(), Vec::new()),
                (None, false) => (s.wt_never.into(), Vec::new()),
                (Some(Err(e)), false) => (e.clone(), Vec::new()),
                (Some(Ok((facts, repos))), false) => {
                    let judged: Vec<_> = facts
                        .iter()
                        .filter(|f| !f.primary)
                        .map(|f| (f, wtclean::judge(f, p, now)))
                        .collect();
                    let remove = judged.iter().filter(|(_, v)| v.removes()).count();
                    (
                        lang::fill(
                            s.wt_found,
                            &[
                                ("n", &judged.len().to_string()),
                                ("repos", &repos.to_string()),
                                ("remove", &remove.to_string()),
                            ],
                        ),
                        judged,
                    )
                }
            };
        review.push(Self::st_row(
            th,
            sk,
            s.r_wt_scan,
            Some(status),
            Some(Self::st_button(
                th,
                sk,
                "st-wt-look",
                s.wt_look.into(),
                false,
                |ws, cx| ws.wt_look(cx),
                cx,
            )),
        ));
        let mut kept: std::collections::BTreeMap<wtclean::Keep, usize> = Default::default();
        let mut n_remove = 0usize;
        for (f, v) in &judged {
            match v {
                wtclean::Verdict::Keep(k) => *kept.entry(*k).or_default() += 1,
                wtclean::Verdict::Remove(whys) => {
                    n_remove += 1;
                    let mut sub: Vec<String> = Vec::new();
                    if let Some(b) = &f.branch {
                        sub.push(b.clone());
                    }
                    for w in whys {
                        sub.push(match w {
                            wtclean::Why::Merged => s.wt_why_merged.into(),
                            wtclean::Why::Inactive { days } => {
                                lang::fill(s.wt_why_inactive, &[("n", &days.to_string())])
                            }
                            wtclean::Why::Unchanged => lang::fill(
                                s.wt_why_unchanged,
                                &[("base", f.base.as_deref().unwrap_or("?"))],
                            ),
                        });
                    }
                    let mut text = sub.join(" \u{b7} ");
                    if !f.ignored.is_empty() {
                        text = format!(
                            "{text}\n{}",
                            lang::fill(s.wt_ignored, &[("names", &f.ignored.join(", "))])
                        );
                    }
                    review.push(Self::st_row(th, sk, &short(&f.path), Some(text), None));
                }
            }
        }
        if !kept.is_empty() {
            let list: Vec<String> = kept
                .iter()
                .map(|(k, n)| {
                    let word = match k {
                        wtclean::Keep::Changes => s.wt_keep_changes,
                        wtclean::Keep::Commits => s.wt_keep_commits,
                        wtclean::Keep::Occupied => s.wt_keep_occupied,
                        wtclean::Keep::Locked => s.wt_keep_locked,
                        wtclean::Keep::Unread => s.wt_keep_unread,
                        wtclean::Keep::NoRule | wtclean::Keep::Primary => s.wt_keep_norule,
                    };
                    lang::fill(word, &[("n", &n.to_string())])
                })
                .collect();
            review.push(Self::st_row(
                th,
                sk,
                &lang::fill(s.wt_kept, &[("list", &list.join(", "))]),
                None,
                None,
            ));
        }
        if !p.any_on() {
            review.push(Self::st_row(th, sk, s.wt_rules_off, None, None));
        }
        if n_remove > 0 {
            let label = if r.armed {
                lang::fill(s.wt_remove_again, &[("n", &n_remove.to_string())])
            } else {
                lang::fill(s.wt_remove, &[("n", &n_remove.to_string())])
            };
            review.push(
                div().flex().justify_end().px_3().py_2().child(
                    Self::st_button(
                        th,
                        sk,
                        "st-wt-remove",
                        label,
                        r.armed,
                        |ws, cx| ws.wt_remove_press(cx),
                        cx,
                    )
                    .el,
                ),
            );
        }
        if let Some(said) = &r.said {
            review.push(Self::st_row(th, sk, said, None, None));
        }
        vec![
            Self::st_section(th, sk, "st-sec-cleanup", s.s_cleanup, cleanup),
            Self::st_section(th, sk, "st-sec-wt-review", s.s_wt_review, review),
        ]
    }

    /// A read-only value on the right of a row.
    pub(super) fn st_value(th: &theme::Theme, sk: &skin::Skin, text: String) -> Ctl {
        div()
            .flex_shrink_0()
            .max_w(px(320.))
            .text_size(sk.text_px(9.))
            .text_color(th.text.alpha(0.75))
            .child(SharedString::from(text))
            .into_any_element()
            .into()
    }

    // ---- the pages -----------------------------------------------------

    fn settings_page(
        &self,
        page: Page,
        th: &theme::Theme,
        sk: &skin::Skin,
        sk1: &skin::Skin,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let s = self.lang.strings().settings;
        let t = self.lang.strings();
        let ui = t.ui;
        // The window's look as its panes wear it, for the pictures.
        let look = theme::resolve(cx, &theme::outer_choice(cx));
        let row = |title: &str, sub: &str, c: Ctl| {
            Self::st_row(th, sk, title, Some(sub.to_string()), Some(c))
        };
        match page {
            Page::General => vec![
                Self::st_section(
                    th,
                    sk,
                    "st-sec-language",
                    s.s_language,
                    vec![row(
                        s.r_language,
                        s.r_language_sub,
                        self.st_languages(th, sk, cx),
                    )
                    // All nine names wrap within the available page width.
                    .flex_col()
                    .items_stretch()
                    .gap_1()],
                ),
                Self::st_section(
                    th,
                    sk,
                    "st-sec-window",
                    s.s_window,
                    vec![
                        row(s.r_scale, s.r_scale_sub, self.st_scale(th, sk, cx)),
                        row(
                            s.r_updates,
                            s.r_updates_sub,
                            self.st_open(
                                th,
                                sk,
                                "st-open-updates",
                                Some(Host::Updates),
                                |ws, _, cx| ws.open_updates(cx),
                                cx,
                            ),
                        ),
                        row(
                            s.r_admin,
                            s.r_admin_sub,
                            self.st_open(
                                th,
                                sk,
                                "st-open-admin",
                                Some(Host::Admin),
                                |ws, _, cx| ws.open_admin(cx),
                                cx,
                            ),
                        ),
                    ],
                ),
            ],
            Page::Appearance => vec![
                Self::st_section(
                    th,
                    sk,
                    "st-sec-skins",
                    ui.pal_hdr_skin,
                    vec![self.st_skin_gallery(&look, sk, cx)],
                ),
                Self::st_section(
                    th,
                    sk,
                    "st-sec-look",
                    s.s_look,
                    vec![
                        // Each with the window as it looks now: the colours
                        // the theme gives it, and the gauges on its panes.
                        Self::st_row_shown(
                            th,
                            sk,
                            s.r_palette,
                            Some(s.r_palette_sub.to_string()),
                            Some(settings_preview::gauge(
                                &look,
                                sk,
                                settings_preview::Gauge::Picture,
                                settings_preview::MAP_W,
                                settings_preview::MAP_H,
                            )),
                            Some(self.st_open(
                                th,
                                sk,
                                "st-open-palette",
                                Some(Host::Palette),
                                |ws, _, _| ws.theme_menu = Some(MenuScope::Outer),
                                cx,
                            )),
                        ),
                        Self::st_row_shown(
                            th,
                            sk,
                            s.r_gauges,
                            Some(s.r_gauges_sub.to_string()),
                            Some(settings_preview::gauge(
                                &look,
                                sk,
                                settings_preview::Gauge::Active,
                                settings_preview::MAP_W * 1.5,
                                settings_preview::MAP_H,
                            )),
                            Some(self.st_open(
                                th,
                                sk,
                                "st-open-gauges",
                                Some(Host::Gauges),
                                |ws, _, _| ws.open_osd(MenuScope::Outer, None),
                                cx,
                            )),
                        ),
                    ],
                ),
                Self::st_section(
                    th,
                    sk,
                    "st-sec-agent-panes",
                    s.s_agent_panes,
                    vec![row(
                        s.r_tint,
                        s.r_tint_sub,
                        self.st_switch(
                            th,
                            sk1,
                            "st-tint",
                            !self.agent_tint,
                            |ws, cx| ws.toggle_agent_tint(cx),
                            cx,
                        ),
                    )],
                ),
            ],
            Page::Interface => vec![
                Self::st_section(
                    th,
                    sk,
                    "st-sec-ui-sets",
                    ui.ui_hdr,
                    vec![
                        row(&sentence(ui.ui_set_design), "", self.st_ui_sets(sk, cx)),
                        row(ui.ui_new_windows, "", self.st_new_windows(sk, cx)),
                    ],
                ),
                Self::st_section(
                    th,
                    sk,
                    "st-sec-interface",
                    s.s_interface,
                    UI_INTERFACE
                        .iter()
                        .map(|(id, title, keys)| {
                            Self::st_row_shown(
                                th,
                                sk,
                                &sentence(title(t)),
                                None,
                                (*id == "st-ui-glyphs").then(|| Self::st_ui_glyphs(sk, cx)),
                                Some(self.st_ui_switch(th, sk1, id, keys, cx)),
                            )
                        })
                        .collect(),
                ),
            ],
            Page::WindowChrome => vec![Self::st_section(
                th,
                sk,
                "st-sec-window-chrome",
                s.p_window_chrome,
                UI_WINDOW_CHROME
                    .iter()
                    .map(|(id, title, keys)| {
                        Self::st_row_shown(
                            th,
                            sk,
                            &sentence(title(t)),
                            None,
                            None,
                            Some(self.st_ui_switch(th, sk1, id, keys, cx)),
                        )
                    })
                    .collect(),
            )],
            Page::PaneParts => vec![Self::st_section(
                th,
                sk,
                "st-sec-pane-parts",
                s.s_pane_parts,
                UI_PANE_PARTS
                    .iter()
                    .map(|(id, title, keys)| {
                        Self::st_row_shown(
                            th,
                            sk,
                            &sentence(title(t)),
                            None,
                            None,
                            Some(self.st_ui_switch(th, sk1, id, keys, cx)),
                        )
                    })
                    .collect(),
            )],
            Page::Notifications => vec![Self::st_section(
                th,
                sk,
                "st-sec-notices",
                s.s_notices,
                vec![row(
                    s.r_notices,
                    s.r_notices_sub,
                    self.st_open(
                        th,
                        sk,
                        "st-open-notices",
                        Some(Host::Notices),
                        |ws, _, _| {
                            ws.notif = notifpref::load();
                            ws.notif_menu = true;
                        },
                        cx,
                    ),
                )],
            )],
            Page::Keybindings => vec![Self::st_section(
                th,
                sk,
                "st-sec-keys",
                s.s_keys,
                vec![
                    row(
                        s.r_keys,
                        s.r_keys_sub,
                        self.st_open(
                            th,
                            sk,
                            "st-open-keys",
                            Some(Host::Keys),
                            |ws, _, _| ws.help_open = true,
                            cx,
                        ),
                    ),
                    row(
                        s.r_settings_key,
                        s.r_settings_key_sub,
                        Self::st_value(th, sk, "Ctrl+,".into()),
                    ),
                ],
            )],
            Page::Providers => {
                let local = launcher::LocalAdapter::config_path();
                vec![
                    Self::st_section(
                        th,
                        sk,
                        "st-sec-skills",
                        s.s_skills,
                        vec![
                            row(
                                s.r_skills,
                                s.r_skills_sub,
                                self.st_switch(
                                    th,
                                    sk1,
                                    "st-skills",
                                    self.skills_prefs.active(),
                                    |ws, cx| {
                                        ws.change_skill(0, false, cx);
                                        if !ws.skills_prefs.active() {
                                            ws.cancel_skill_import();
                                        }
                                    },
                                    cx,
                                ),
                            ),
                            row(
                                s.r_skill_list,
                                s.r_skill_list_sub,
                                self.st_open(
                                    th,
                                    sk,
                                    "st-open-skills",
                                    Some(Host::Skills),
                                    |ws, _, cx| ws.open_agents(cx),
                                    cx,
                                ),
                            ),
                        ],
                    ),
                    Self::st_section(
                        th,
                        sk,
                        "st-sec-launch",
                        s.s_launch,
                        vec![
                            div().p_2().child(self.render_launch_defaults(th, cx)),
                            Self::st_row(
                                th,
                                sk,
                                s.r_local,
                                Some(local.display().to_string()),
                                None,
                            ),
                        ],
                    ),
                ]
            }
            Page::Threads => {
                let p = &self.agents_prefs;
                let c = &self.rest_census;
                let now = lang::fill(
                    ui.ag_now,
                    &[
                        ("resting", &c.memory.resting.panes().to_string()),
                        ("asleep", &c.memory.asleep.panes().to_string()),
                        (
                            "back",
                            &c.memory.decrease.label(t.parts.pane_mem_unmeasured),
                        ),
                        ("held", &c.memory.held.label(t.parts.pane_mem_unmeasured)),
                    ],
                );
                vec![
                    Self::st_section(
                        th,
                        sk,
                        "st-sec-rest",
                        s.s_rest,
                        vec![
                            row(
                                ui.ag_rest_name,
                                ui.ag_rest_blurb,
                                self.st_switch(
                                    th,
                                    sk1,
                                    "st-rest",
                                    p.rest_on(),
                                    |ws, _| {
                                        ws.agents_prefs.rest = Some(!ws.agents_prefs.rest_on());
                                        ws.agents_prefs = agentcfg::save_changed(
                                            &ws.agents_prefs,
                                            &[agentcfg::Answer::Rest],
                                        );
                                    },
                                    cx,
                                ),
                            ),
                            Self::st_row(
                                th,
                                sk,
                                ui.ag_rest_after,
                                Some(self.agents_minutes_label(p.rest_after_min())),
                                Some(
                                    self.agents_slider(0, None, th, sk, cx)
                                        .into_any_element()
                                        .into(),
                                ),
                            ),
                            row(
                                ui.ag_sleep_name,
                                ui.ag_sleep_blurb,
                                self.st_switch(
                                    th,
                                    sk1,
                                    "st-sleep",
                                    p.sleep_on(),
                                    |ws, _| {
                                        let on = !ws.agents_prefs.sleep_on();
                                        ws.agents_prefs.sleep = Some(on);
                                        // Sleep needs rest: switching sleep on switches rest on.
                                        if on {
                                            ws.agents_prefs.rest = Some(true);
                                        }
                                        let changed: &[agentcfg::Answer] = if on {
                                            &[agentcfg::Answer::Sleep, agentcfg::Answer::Rest]
                                        } else {
                                            &[agentcfg::Answer::Sleep]
                                        };
                                        ws.agents_prefs =
                                            agentcfg::save_changed(&ws.agents_prefs, changed);
                                    },
                                    cx,
                                ),
                            ),
                            Self::st_row(
                                th,
                                sk,
                                ui.ag_sleep_after,
                                Some(self.agents_minutes_label(p.sleep_after_rest_min())),
                                Some(
                                    self.agents_slider(1, None, th, sk, cx)
                                        .into_any_element()
                                        .into(),
                                ),
                            ),
                            Self::st_row(
                                th,
                                sk,
                                s.r_now,
                                Some(format!("{now}\n{}", ui.am_coverage)),
                                None,
                            ),
                        ],
                    ),
                    // CONFIG's "Artifacts" row: what agents handed over.
                    Self::st_section(
                        th,
                        sk,
                        "st-sec-handovers",
                        s.s_handovers,
                        vec![
                            row(
                                s.r_artifacts,
                                s.r_artifacts_sub,
                                self.st_open(
                                    th,
                                    sk,
                                    "st-open-artifacts",
                                    None,
                                    |ws, _, cx| ws.art_open(cx),
                                    cx,
                                ),
                            ),
                            row(
                                s.r_art_where,
                                s.r_art_where_sub,
                                self.st_art_place(th, sk, cx),
                            ),
                        ],
                    ),
                ]
            }
            Page::Projects => {
                let file = addproject::projects_path(&instance::config_dir());
                vec![Self::st_section(
                    th,
                    sk,
                    "st-sec-projects",
                    s.s_projects,
                    vec![
                        row(
                            s.r_add_project,
                            s.r_add_project_sub,
                            self.st_open(
                                th,
                                sk,
                                "st-open-add-project",
                                None,
                                |ws, w, cx| {
                                    ws.open_composer(w, cx);
                                    ws.add_project_open(cx);
                                },
                                cx,
                            ),
                        ),
                        Self::st_row(
                            th,
                            sk,
                            s.r_projects_file,
                            Some(file.display().to_string()),
                            None,
                        ),
                    ],
                )]
            }
            Page::Worktrees => self.wt_page(th, sk, sk1, cx),
            // CONFIG's "Git · N projects" row, on T3's Source control page.
            Page::SourceControl => vec![Self::st_section(
                th,
                sk,
                "st-sec-coordination",
                s.s_coordination,
                vec![row(
                    s.r_coordination,
                    s.r_coordination_sub,
                    self.st_open(
                        th,
                        sk,
                        "st-open-coordination",
                        None,
                        |ws, w, cx| ws.toggle_eng_table(w, cx),
                        cx,
                    ),
                )],
            )],
            Page::Environments => {
                let config = instance::config_dir();
                let path = entry::machines_path(&config);
                let n = match entry::load_machines(&config) {
                    Ok(m) => m.len().to_string(),
                    Err(e) => e,
                };
                // Each machine in the list: what it runs, its sessions with
                // a way to open one here, and how far its agents may reach
                // into this machine. Then this machine's own name.
                let (machines, more) = self.far_machines_page(th, sk, cx);
                let mut rows = vec![row(
                    s.r_machines,
                    &lang::fill(
                        s.r_machines_sub,
                        &[("n", &n), ("path", &path.display().to_string())],
                    ),
                    self.st_open(
                        th,
                        sk,
                        "st-open-machines",
                        None,
                        |ws, w, cx| {
                            ws.open_composer(w, cx);
                            ws.add_project_open(cx);
                        },
                        cx,
                    ),
                )];
                rows.extend(machines);
                let mut sections = vec![Self::st_section(
                    th,
                    sk,
                    "st-sec-machines",
                    s.s_machines,
                    rows,
                )];
                sections.extend(more);
                sections
            }
            Page::Access => {
                let expose = self.mcp.expose;
                let chip = |id: &'static str, label: &str, lit: bool, to: mcp::Expose| {
                    let acc = th.accent;
                    div()
                        .id(id)
                        .debug_selector(move || id.into())
                        .px_2()
                        .py_0p5()
                        .rounded(sk.radius())
                        .border(sk.box_border(1.))
                        .border_color(if lit { acc } else { th.text.alpha(0.18) })
                        .when(lit, |d| d.bg(acc.alpha(0.16)))
                        .text_size(sk.text_px(9.))
                        .text_color(if lit { th.text } else { th.text.alpha(0.65) })
                        .cursor_pointer()
                        .child(SharedString::from(label.to_string()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                                cx.stop_propagation();
                                ws.mcp.expose = to;
                                ws.save(cx);
                                cx.notify();
                            }),
                        )
                };
                let picker = div()
                    .flex()
                    .gap_1()
                    .child(chip(
                        "st-expose-agents",
                        t.exp_agents,
                        expose == mcp::Expose::AgentsOnly,
                        mcp::Expose::AgentsOnly,
                    ))
                    .child(chip(
                        "st-expose-all",
                        t.exp_all,
                        expose == mcp::Expose::All,
                        mcp::Expose::All,
                    ))
                    .into_any_element();
                let access = Self::st_section(
                    th,
                    sk,
                    "st-sec-access",
                    s.s_access,
                    vec![
                        row(
                            s.r_server,
                            s.r_server_sub,
                            self.st_switch(
                                th,
                                sk1,
                                "st-mcp-server",
                                self.mcp.enabled,
                                |ws, cx| {
                                    ws.mcp.enabled = !ws.mcp.enabled;
                                    ws.save(cx);
                                },
                                cx,
                            ),
                        ),
                        row(s.r_expose, s.r_expose_sub, picker.into()),
                        row(
                            s.r_events,
                            s.r_events_sub,
                            self.st_switch(
                                th,
                                sk1,
                                "st-mcp-events",
                                self.mcp.events,
                                |ws, cx| {
                                    ws.mcp.events = !ws.mcp.events;
                                    ws.save(cx);
                                },
                                cx,
                            ),
                        ),
                        row(
                            s.r_writes,
                            s.r_writes_sub,
                            self.st_switch(
                                th,
                                sk1,
                                "st-mcp-writes",
                                self.mcp.writable,
                                |ws, cx| {
                                    ws.mcp.writable = !ws.mcp.writable;
                                    ws.save(cx);
                                },
                                cx,
                            ),
                        ),
                        row(
                            s.r_images,
                            s.r_images_sub,
                            self.st_switch(
                                th,
                                sk1,
                                "st-mcp-images",
                                wall_card_art(self.card_art),
                                |ws, cx| ws.toggle_card_art(cx),
                                cx,
                            ),
                        ),
                    ],
                );
                // High trust agentic has a section of its own, titled for what
                // it is about, beside the Floor where a person promotes the
                // orchestrator it lets start agents. It is the one switch that
                // lets an agent start an agent (`team`), and it does nothing
                // while the server above is off. Parker, 2026-11-17, could not
                // find it as the third row of the access list.
                let team = Self::st_section(
                    th,
                    sk,
                    "st-sec-team",
                    s.s_team,
                    vec![
                        row(
                            t.team.st_title,
                            t.team.st_sub,
                            self.st_switch(
                                th,
                                sk1,
                                "st-mcp-team",
                                self.mcp.team,
                                |ws, cx| {
                                    ws.mcp.team = !ws.mcp.team;
                                    ws.save(cx);
                                },
                                cx,
                            ),
                        ),
                        // Beside the Floor because it answers the same
                        // question, who may type into an agent.
                        row(
                            t.team.reader_title,
                            t.team.reader_sub,
                            self.st_switch(
                                th,
                                sk1,
                                "st-reader",
                                self.mcp.reader,
                                |ws, cx| {
                                    ws.mcp.reader = !ws.mcp.reader;
                                    ws.save(cx);
                                },
                                cx,
                            ),
                        ),
                        row(
                            s.r_floor,
                            s.r_floor_sub,
                            self.st_open(
                                th,
                                sk,
                                "st-open-floor",
                                None,
                                |ws, _, _| {
                                    ws.mcp_menu = false;
                                    ws.threshing_floor = true;
                                    ws.ask_numbers =
                                        askrecord::numbers_for(crate::instance::key()).ok();
                                },
                                cx,
                            ),
                        ),
                    ],
                );
                vec![access, team]
            }
            Page::Maintenance => vec![Self::st_section(
                th,
                sk,
                "st-sec-usage",
                s.s_usage,
                vec![
                    row(
                        s.r_savings,
                        s.r_savings_sub,
                        self.st_open(
                            th,
                            sk,
                            "st-open-savings",
                            Some(Host::Savings),
                            |ws, _, cx| ws.fetch_savings(None, cx),
                            cx,
                        ),
                    ),
                    row(
                        s.r_bug,
                        s.r_bug_sub,
                        self.st_open(
                            th,
                            sk,
                            "st-open-bug",
                            Some(Host::Bug),
                            |ws, _, _| ws.open_bug_menu(),
                            cx,
                        ),
                    ),
                ],
            )],
            Page::Labs => vec![Self::st_section(
                th,
                sk,
                "st-sec-plugins",
                s.s_plugins,
                vec![row(
                    s.r_plugins,
                    s.r_plugins_sub,
                    self.st_open(
                        th,
                        sk,
                        "st-open-plugins",
                        Some(Host::Plugins),
                        |ws, _, _| ws.plugins_menu = true,
                        cx,
                    ),
                )],
            )],
            Page::About => {
                let b = update::BuildInfo::this();
                let unknown = t.parts.update_commit_unknown.to_string();
                let mut commit = b.short_sha().map(str::to_string).unwrap_or(unknown.clone());
                if b.dirty == Some(true) {
                    commit.push_str("+dirty");
                }
                vec![Self::st_section(
                    th,
                    sk,
                    "st-sec-build",
                    s.s_build,
                    vec![
                        Self::st_row(
                            th,
                            sk,
                            s.r_version,
                            None,
                            Some(Self::st_value(th, sk, b.version.clone())),
                        ),
                        Self::st_row(
                            th,
                            sk,
                            s.r_commit,
                            None,
                            Some(Self::st_value(th, sk, commit)),
                        ),
                        Self::st_row(
                            th,
                            sk,
                            s.r_wire,
                            Some(s.r_wire_sub.to_string()),
                            Some(Self::st_value(th, sk, b.wire.clone().unwrap_or(unknown))),
                        ),
                        Self::st_row(
                            th,
                            sk,
                            s.r_core,
                            None,
                            Some(Self::st_value(th, sk, b.core.clone())),
                        ),
                    ],
                )]
            }
            Page::Archive => vec![Self::st_section(
                th,
                sk,
                "st-sec-recover",
                s.s_recover,
                vec![row(
                    s.r_recover,
                    s.r_recover_sub,
                    self.st_open(
                        th,
                        sk,
                        "st-open-recover",
                        Some(Host::Recover),
                        |ws, _, cx| ws.open_dead(cx),
                        cx,
                    ),
                )],
            )],
        }
    }

    // ---- the book ------------------------------------------------------

    fn settings_nav(
        &self,
        b: &Book,
        th: &theme::Theme,
        sk: &skin::Skin,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let acc = th.accent;
        let item = |id: SharedString,
                    glyph: &'static str,
                    word: &'static str,
                    label: &str,
                    lit: bool,
                    page: Page| {
            div()
                .id(id.clone())
                .debug_selector(move || id.to_string())
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2()
                .py(px(5.))
                .rounded(sk.radius())
                .when(lit, |d| d.bg(acc.alpha(0.18)))
                .text_size(sk.text_px(10.))
                .text_color(if lit { th.text } else { th.text.alpha(0.78) })
                .cursor_pointer()
                .hover(move |st| st.bg(acc.alpha(0.10)))
                // A skin that spells its glyphs as words (TERMINIMALIST) would
                // spell the page's own name here, beside the name: the label
                // already says it, so the glyph column goes.
                .when(!sk.text_controls(), |d| {
                    d.child(
                        div()
                            .w(px(18.))
                            .flex_shrink_0()
                            .text_size(sk.text_px(11.))
                            .child(sk.control(glyph, word)),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .child(SharedString::from(label.to_string())),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        ws.settings_go(page, cx);
                    }),
                )
        };
        // While the book is filtered the nav keeps its pages, and says which
        // of them the filter found something on: those stay lit enough to
        // read, the rest fade, and ↑ ↓ walk the found ones.
        let found = if b.searching() {
            Some(self.settings_hit_pages())
        } else {
            None
        };
        let lit_page = match &found {
            Some(pages) => pages.get(b.pick).copied(),
            None => Some(b.page),
        };
        let mut list = div().flex().flex_col().gap_0p5();
        for (gi, (heading, pages)) in settings::GROUPS.iter().enumerate() {
            if gi > 0 {
                list = list.child(div().h(px(10.)));
            }
            if let Some(h) = heading {
                list = list.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_size(sk.text_px(8.5))
                        .text_color(th.text.alpha(0.5))
                        .child(SharedString::from(self.heading_name(*h).to_string())),
                );
            }
            for p in pages.iter() {
                let faded = found.as_ref().is_some_and(|f| !f.contains(p));
                list = list.child(
                    item(
                        SharedString::from(format!("st-nav-{}", p.id())),
                        p.glyph(),
                        self.page_name(*p),
                        self.page_name(*p),
                        Some(*p) == lit_page,
                        *p,
                    )
                    .when(faded, |d| d.opacity(0.35)),
                );
            }
        }
        div()
            .id("st-nav")
            .debug_selector(|| "st-nav".into())
            .w(px(NAV_W))
            .flex_shrink_0()
            .h_full()
            .p_3()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .border_r(px(sk.m.hairline.max(1.)))
            .border_color(sk.ink.rule)
            .child(list)
    }

    /// The filtered book's right page: every page the filter found something
    /// on, in nav order, under its name, with only the rows it found. They
    /// are the pages' own rows with their own controls, so a setting found
    /// is a setting changed right there. Also the number of rows drawn, for
    /// the count in the filter box.
    fn settings_results(
        &self,
        b: &Book,
        th: &theme::Theme,
        sk: &skin::Skin,
        sk1: &skin::Skin,
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, usize) {
        let hits = self.settings_hits();
        let pages = self.settings_hit_pages();
        if pages.is_empty() {
            let s = self.lang.strings().settings;
            let none = div()
                .id("st-no-match")
                .debug_selector(|| "st-no-match".into())
                .w_full()
                .py_6()
                .flex()
                .justify_center()
                .text_size(sk.text_px(11.5))
                .text_color(th.text.alpha(0.55))
                .child(format!(
                    "{} · \u{201c}{}\u{201d}",
                    s.no_match,
                    b.query.trim()
                ))
                .into_any_element();
            return (vec![none], 0);
        }
        let acc = th.accent;
        let mut out = Vec::new();
        let mut total = 0;
        for (i, page) in pages.into_iter().enumerate() {
            let titles = hits
                .iter()
                .filter(|h| h.page == page && !h.secondary)
                .map(|h| settings::norm(&h.title))
                .collect();
            ROW_FILTER.set(Some(RowFilter {
                titles,
                section: 0,
                page: 0,
            }));
            let sections = self.settings_page(page, th, sk, sk1, cx);
            let shown = ROW_FILTER.take().map_or(0, |f| f.page);
            total += shown;
            let lit = i == b.pick;
            let id = SharedString::from(format!("st-found-{}", page.id()));
            // The page's name over what was found on it; a press opens the
            // page. A page found only by its name says so by having no rows.
            out.push(
                div()
                    .id(id.clone())
                    .debug_selector(move || id.to_string())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(sk.radius())
                    .border_l(px(2.))
                    .border_color(if lit { acc } else { th.text.alpha(0.0) })
                    .when(lit, |d| d.bg(acc.alpha(0.12)))
                    .cursor_pointer()
                    .hover(move |st| st.bg(acc.alpha(0.10)))
                    .text_size(sk.text_px(12.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .when(!sk.text_controls(), |d| d.child(page.glyph()))
                    .child(SharedString::from(self.page_name(page).to_string()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            ws.settings_go(page, cx);
                        }),
                    )
                    .into_any_element(),
            );
            if shown > 0 {
                out.extend(sections);
            }
        }
        (out, total)
    }

    pub(crate) fn render_settings(
        &self,
        th: &theme::Theme,
        hosted: Option<AnyElement>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let b = self.settings.clone()?;
        let s = self.lang.strings().settings;
        let sk = skin::for_theme(cx, th, th.grade.scale);
        let sk1 = skin::for_theme(cx, th, 1.);
        let (vw, vh) = self
            .last_win
            .map(|(_, _, w, h)| (w, h))
            .unwrap_or((1200., 800.));
        // Nearly the whole window: the surface config alone is four columns
        // wide, and it opens on this page now.
        let w = (vw - 48.).max(320.);
        let h = (vh - 64.).max(300.);
        let host = self.hosting();
        let acc = th.accent;
        // The navigation and page share the space between the filter and
        // the footer, whose translated shortcuts can wrap in a narrow tile.
        let top_h = f32::from(sk.text_px(12.5)) * 1.6 + 26.;
        let footer = SharedString::from(s.footer);
        let font_size = sk.text_px(9.);
        let mut run = window.text_style().to_run(footer.len());
        run.font = gpui::font(sk.font_family.clone());
        let rows = window
            .text_system()
            .shape_text(
                footer.clone(),
                font_size,
                &[run],
                Some(px(w - 24. - 2. * f32::from(sk.box_border(2.)))),
                None,
            )
            .map(|lines| {
                lines
                    .iter()
                    .map(|line| line.wrap_boundaries().len() + 1)
                    .sum::<usize>()
            })
            .unwrap_or(2);
        let foot_h = f32::from(font_size) * 1.6 * rows as f32 + 10.;
        let mid_h = (h - top_h - foot_h).max(120.);
        // A panel shown in place takes the keys, so the filter is the book's
        // only while no panel is open.
        let searching = b.searching() && host.is_none();
        let (results, found) = if searching {
            self.settings_results(&b, th, &sk, &sk1, cx)
        } else {
            (Vec::new(), 0)
        };
        let header = div().flex().flex_row().items_center().pb_3().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(sk.text_px(10.))
                .child(
                    div()
                        .text_color(th.text.alpha(0.55))
                        .child(SharedString::from(s.title.to_string())),
                )
                .child(div().text_color(th.text.alpha(0.35)).child("/"))
                .child(
                    div()
                        .id("st-crumb")
                        .debug_selector(|| "st-crumb".into())
                        .when(host.is_some(), |d| {
                            d.cursor_pointer()
                                .hover(move |st| st.text_color(acc))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|ws, _: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        ws.unhost();
                                        cx.notify();
                                    }),
                                )
                        })
                        .text_color(if host.is_some() {
                            th.text.alpha(0.55)
                        } else {
                            th.text
                        })
                        .font_weight(if host.is_some() {
                            gpui::FontWeight::NORMAL
                        } else {
                            gpui::FontWeight::SEMIBOLD
                        })
                        .child(SharedString::from(self.page_name(b.page).to_string())),
                )
                .when_some(host, |d, h| {
                    d.child(div().text_color(th.text.alpha(0.35)).child("/"))
                        .child(
                            div()
                                .id("st-crumb-host")
                                .debug_selector(|| "st-crumb-host".into())
                                .text_color(th.text)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(SharedString::from(self.host_title(h).to_string())),
                        )
                }),
        );
        // The filter box at the top centre, drawn as the help sheet draws its
        // own (Parker, 2026-11-17: *"a search bar EXACTLY like the hlep
        // menu"*): its words, its glass, and the count of what it found.
        // There is nothing to click; typing goes here (`settings_key`).
        let entry = {
            let hint = self.lang.strings().hs.filter_hint;
            let eb = render_edit_buffer(
                &EditBuffer::at_end(&b.query),
                1.0,
                th.text,
                acc,
                acc.alpha(0.3),
            );
            let eb = if b.query.is_empty() {
                eb.child(div().text_color(th.text.alpha(0.35)).child(hint))
            } else {
                eb
            };
            div()
                .id("st-search")
                .debug_selector(|| "st-search".into())
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .w(px(340.))
                .max_w_full()
                .px_2()
                .py_1()
                .rounded(sk.radius())
                .bg(th.bg.alpha(0.55))
                .border(sk.box_border(1.))
                .border_color(acc.alpha(if searching { 0.85 } else { 0.4 }))
                .text_size(sk.text_px(12.5))
                .child(div().text_color(acc.alpha(0.8)).child("\u{1f50d}"))
                .child(div().flex_1().min_w(px(0.)).overflow_hidden().child(eb))
                .when(searching, |d| {
                    d.child(
                        div()
                            .id("st-search-count")
                            .debug_selector(|| "st-search-count".into())
                            .text_size(sk.text_px(9.5))
                            .text_color(th.text.alpha(0.5))
                            .child(found.to_string()),
                    )
                })
        };
        // Close sits in the book's corner, where a dialog keeps it, not at
        // the end of the column.
        let close = div().absolute().top(px(10.)).right(px(12.)).child(
            with_tip(
                div()
                    .id("st-close")
                    .debug_selector(|| "st-close".into())
                    .px_2()
                    .rounded(sk.radius())
                    .text_size(sk.text_px(12.))
                    .text_color(th.text.alpha(0.7))
                    .cursor_pointer()
                    .hover(move |st| st.bg(acc.alpha(0.14)))
                    .child("\u{2715}"),
                vec![format!("{} · Esc", s.close)],
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|ws, _: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                    ws.close_settings(cx);
                }),
            ),
        );
        // The page reads at one measure, centred in whatever room the book
        // has, as a settings page does on the web: never stretched across a
        // wide window, never a tray in the middle of an empty page. A panel
        // shown in place takes the same column and fills it.
        // A definite width, not a maximum: text that wraps inside a width
        // that is only a cap is measured a line short, and its section then
        // runs into the next. The page's room is the book less the nav and
        // the page's own padding (`px_8`, 32 each side).
        let column_w = COLUMN_W.min((w - NAV_W - 64.).max(240.));
        let column = div()
            .id("st-column")
            .debug_selector(|| "st-column".into())
            .w(px(column_w))
            .mx_auto()
            .min_h_full()
            .flex()
            .flex_col()
            .gap_5()
            .when(!searching, |d| d.child(header))
            .map(|d| match hosted {
                // The panel fills the column under the breadcrumb and scrolls
                // there itself.
                Some(el) => d.child(
                    div()
                        .id("st-hosted")
                        .debug_selector(|| "st-hosted".into())
                        .relative()
                        .w_full()
                        .flex_1()
                        .min_h(px(0.))
                        .child(el),
                ),
                None if searching => d.children(results),
                None => d.children(self.settings_page(b.page, th, &sk, &sk1, cx)),
            });
        let body = div()
            .id("st-page")
            .debug_selector(|| "st-page".into())
            .flex_1()
            .min_w(px(0.))
            .h(px(mid_h))
            .px_8()
            .pt_3()
            .pb_8()
            .overflow_y_scroll()
            .child(column);
        let book = div()
            .id("settings-book")
            .debug_selector(|| "settings-book".into())
            .w(px(w))
            .h(px(h))
            .overflow_hidden()
            .rounded(sk.radius_lg())
            .border(sk.box_border(2.))
            .border_color(acc.alpha(0.85))
            .bg(darken(th.surface, 0.6))
            .shadow(float_shadows(acc, th.grade.phosphor))
            .flex()
            .flex_col()
            .text_color(th.text)
            .map(|d| sk.chrome(sk.popup(sk.finish(d))))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .relative()
            .child(
                div()
                    .flex_none()
                    .h(px(top_h))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_b(px(sk.m.hairline.max(1.)))
                    .border_color(sk.ink.rule)
                    .child(entry),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(mid_h))
                    .flex()
                    .flex_row()
                    .child(self.settings_nav(&b, th, &sk, cx))
                    .child(body),
            )
            .child(
                div()
                    .id("st-footer")
                    .debug_selector(|| "st-footer".into())
                    .flex_none()
                    .h(px(foot_h))
                    .px_3()
                    .py_1()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .overflow_hidden()
                    .border_t(px(sk.m.hairline.max(1.)))
                    .border_color(sk.ink.rule)
                    .text_size(sk.text_px(9.))
                    .text_color(th.text.alpha(0.5))
                    .child(
                        div()
                            .w_full()
                            .text_center()
                            .whitespace_normal()
                            .child(footer),
                    ),
            )
            .child(close)
            // Everything behind the book is frosted while it is open, and the
            // book itself stays sharp: the same post-pass the FOCUS reader
            // and the agent wall use.
            .child(frost_behind());
        Some(
            div()
                .absolute()
                .inset_0()
                .on_children_prepainted(keep_panels_from_doc_grade)
                .bg(th.bg.alpha(0.70))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|ws, _: &MouseDownEvent, _w, cx| ws.close_settings(cx)),
                )
                .child(book),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every page has rows the search can find, in every language, and
    /// every row's page is one the nav lists: the search index is written
    /// beside the pages, and this is what keeps the two from drifting.
    #[test]
    fn every_page_has_rows_the_search_can_find() {
        for l in lang::Lang::ALL.iter() {
            let items = settings_items_in(*l);
            for p in Page::all() {
                assert!(
                    items.iter().any(|i| i.page == p && !i.secondary),
                    "{l:?}: {p:?} has no row to find"
                );
                let name = page_name_in(*l, p);
                assert!(!name.is_empty());
                let hits = settings::search(name, &items);
                assert!(
                    hits.iter().any(|&i| items[i].page == p),
                    "{l:?}: searching {name:?} does not reach {p:?}"
                );
            }
        }
        let en = settings_items_in(lang::Lang::En);
        let hit = settings::search("mcp", &en);
        assert_eq!(
            en[hit[0]].page,
            Page::Access,
            "MCP lands on Sharing & access"
        );
        let hit = settings::search("sleep", &en);
        assert_eq!(en[hit[0]].page, Page::Threads);
        // Parker typed nothing and looked for this one on 2026-11-17; the
        // filter is what finds it now, in every language by its own name.
        let hit = settings::search("trust", &en);
        assert_eq!(
            (en[hit[0]].page, en[hit[0]].title.as_str()),
            (Page::Access, "High trust agentic")
        );
        for l in lang::Lang::ALL.iter() {
            let items = settings_items_in(*l);
            let name = l.strings().team.st_title;
            let hit = settings::search(name, &items);
            assert!(
                hit.first().is_some_and(|&i| items[i].title == name),
                "{l:?}: {name:?} is not found by its own name"
            );
        }
    }

    fn book_window(
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::Entity<Workspace>, &mut gpui::VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            theme::init_embedded(cx, theme::house_outer());
            skin::init_embedded(cx);
        });
        let seed = session::PaneRestore {
            program: Some(("/bin/sh".into(), vec!["-c".into(), "exec /bin/cat".into()])),
            ..Default::default()
        };
        let window = {
            let _fork = crate::testsync::forks_and_locks();
            cx.open_window(size(px(1400.), px(900.)), |w, cx| {
                Workspace::build(true, true, Some(seed), None, w, cx)
            })
        };
        let ws = window.root(cx).unwrap();
        let cx = gpui::VisualTestContext::from_window(window.into(), cx).into_mut();
        let stops: Vec<_> = ws
            .read_with(cx, |ws, _| ws.every_view())
            .into_iter()
            .map(|p| p.read_with(cx, |v, _| v.fixture_shutdown()))
            .collect();
        cx.on_quit(move || stops.into_iter().for_each(|s| s()));
        (ws, cx)
    }

    fn redraw(cx: &mut gpui::VisualTestContext) {
        for _ in 0..2 {
            cx.update(|w, _| w.refresh());
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn skin_gallery_draws_only_open_choices_and_supports_click_and_keys(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        let count = || settings_preview::SKIN_SAMPLE_COUNT.get();
        let closed = count();
        redraw(cx);
        assert_eq!(count(), closed);
        cx.simulate_resize(size(px(600.), px(950.)));
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::Appearance), cx));
        redraw(cx);
        assert!(count() >= closed + 6);
        let page = cx.debug_bounds("st-page").unwrap();
        for id in ["default", "chalk", "clean", "deco", "ops", "terminimalist"] {
            let card = cx
                .debug_bounds(Box::leak(format!("st-skin-{id}").into_boxed_str()))
                .unwrap();
            assert!(
                card.size.width >= px(90.)
                    && page.contains(&card.origin)
                    && page.contains(&card.bottom_right()),
                "{id}: {card:?} outside {page:?}"
            );
        }
        let pick = cx.debug_bounds("st-skin-ops").unwrap();
        cx.simulate_click(pick.center(), gpui::Modifiers::none());
        redraw(cx);
        assert_eq!(cx.update(|_, cx| skin::active_id(cx)), "ops");
        assert!(pick.contains(&cx.debug_bounds("st-current-skin").unwrap().center()));
        cx.simulate_keystrokes("left");
        redraw(cx);
        assert_ne!(cx.update(|_, cx| skin::active_id(cx)), "ops");
        cx.simulate_keystrokes("right");
        redraw(cx);
        assert_eq!(cx.update(|_, cx| skin::active_id(cx)), "ops");
        cx.simulate_keystrokes("escape");
        redraw(cx);
        let closed = count();
        redraw(cx);
        assert_eq!(count(), closed);
        assert!(cx.debug_bounds("st-skin-ops").is_none());
    }

    #[gpui::test]
    fn menu_clarity_settings_titles_keep_a_readable_measure(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::Appearance), cx));
        for width in [600., 1600.] {
            cx.simulate_resize(size(px(width), px(950.)));
            redraw(cx);
            for name in ["st-open-palette-label", "st-open-gauges-label"] {
                let label = cx.debug_bounds(name).unwrap();
                assert!(label.size.width >= px(112.), "{width}: {name} {label:?}");
            }
        }
    }

    #[gpui::test]
    fn language_choices_fit_the_settings_column_on_tiled_windows(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        cx.update(|_, cx| skin::select(cx, "terminimalist").unwrap());
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::General), cx));
        for width in [900., 600.] {
            cx.simulate_resize(size(px(width), px(600.)));
            redraw(cx);
            let section = cx.debug_bounds("st-sec-language").unwrap();
            let viewport = cx.debug_bounds("st-page").unwrap();
            for lang in [
                "st-lang-en",
                "st-lang-es",
                "st-lang-de",
                "st-lang-fr",
                "st-lang-ru",
                "st-lang-zh",
                "st-lang-ja",
                "st-lang-ko",
                "st-lang-hi",
            ] {
                let chip = cx.debug_bounds(lang).unwrap();
                assert!(
                    chip.left() >= viewport.left() && chip.right() <= viewport.right(),
                    "{width}px: {lang:?} at {chip:?} outside {viewport:?}"
                );
            }
            assert!(
                section.size.height < px(180.),
                "{width}px: language section {section:?}"
            );
        }
    }

    #[gpui::test]
    fn the_narrow_settings_footer_gives_its_shortcuts_a_second_line(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        cx.update(|_, cx| skin::select(cx, "terminimalist").unwrap());
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::General), cx));
        cx.simulate_resize(size(px(900.), px(600.)));
        redraw(cx);
        let wide = cx.debug_bounds("st-footer").unwrap();
        cx.simulate_resize(size(px(600.), px(600.)));
        redraw(cx);
        let narrow = cx.debug_bounds("st-footer").unwrap();
        assert!(
            narrow.size.height >= wide.size.height + px(8.),
            "footer {wide:?} → {narrow:?}"
        );
        assert!(narrow.bottom() <= px(600.));
    }

    #[gpui::test]
    fn settings_pages_fit_without_scrolling_at_desktop_size(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        redraw(cx);
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::General), cx));
        redraw(cx);
        for page in Page::all() {
            ws.update(cx, |ws, cx| ws.settings_go(page, cx));
            redraw(cx);
            let viewport = cx.debug_bounds("st-page").expect("page viewport");
            let content = cx.debug_bounds("st-column").expect("page content");
            assert!(
                content.bottom() <= viewport.bottom() + px(2.),
                "{page:?} exceeds the viewport: content {content:?}, viewport {viewport:?}"
            );
        }
    }

    #[gpui::test]
    fn settings_pages_fit_without_scrolling_in_terminimalist(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        cx.update(|_, cx| {
            skin::select(cx, "terminimalist").unwrap();
            uiconfig::flip(cx, uiconfig::Key::Artifacts, true);
        });
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::General), cx));
        redraw(cx);
        for page in Page::all() {
            ws.update(cx, |ws, cx| ws.settings_go(page, cx));
            redraw(cx);
            let viewport = cx.debug_bounds("st-page").expect("page viewport");
            let content = cx.debug_bounds("st-column").expect("page content");
            assert!(
                content.bottom() <= viewport.bottom() + px(2.),
                "{page:?} exceeds the Terminimalist viewport: content {content:?}, viewport {viewport:?}"
            );
        }
    }

    /// Ctrl+, from a pane opens the book, the ⚙ is in the corner, typing
    /// searches and Enter goes to the lit result, the arrows walk the pages,
    /// Esc clears a search before it closes the book, and the book opens
    /// again on the page it was left on.
    ///
    /// The pane keeps the focus it had when Ctrl+, was pressed, so the
    /// book takes its keys in the capture phase; this test is what first
    /// caught letters typed into the search reaching the shell as well.
    ///
    /// Mutation-tested: dropping the capture-phase call leaves the search
    /// empty; forgetting the page in `settings_peel` fails the last
    /// assertion.
    #[gpui::test]
    fn ctrl_comma_opens_the_book_and_its_keyboard_searches_walks_and_peels(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        redraw(cx);
        assert!(
            cx.debug_bounds("toolbar-settings").is_some(),
            "the ⚙ leads the corner"
        );
        // Prove the terminal takes typing before the book opens: it refuses
        // keys for its first 150ms, so a quiet shell would prove nothing.
        let pane = ws.read_with(cx, |ws, _| ws.every_view()[0].clone());
        cx.update(|w, cx| ws.update(cx, |ws, cx| ws.focus_active(w, cx)));
        let screen_has = |cx: &mut gpui::VisualTestContext, text: &str, tries: usize| {
            for _ in 0..tries {
                redraw(cx);
                if pane.read_with(cx, |v, _| v.fixture_screen_text().contains(text)) {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        cx.simulate_keystrokes("a b");
        assert!(screen_has(cx, "ab", 1000), "the terminal takes typing");
        cx.simulate_keystrokes("ctrl-,");
        redraw(cx);
        let page = |cx: &mut gpui::VisualTestContext| {
            ws.read_with(cx, |ws, _| {
                ws.settings.as_ref().map(|b| (b.page, b.query.clone()))
            })
        };
        assert_eq!(page(cx), Some((Page::General, String::new())));
        assert!(
            cx.debug_bounds("settings-book").is_some(),
            "the book is drawn"
        );
        assert!(cx.debug_bounds("st-nav-threads").is_some(), "with its nav");
        cx.simulate_keystrokes("s l e e p");
        redraw(cx);
        assert_eq!(
            page(cx),
            Some((Page::General, "sleep".into())),
            "typing searches"
        );
        assert!(
            cx.debug_bounds("st-found-threads").is_some(),
            "and shows the page it found"
        );
        assert!(
            !screen_has(cx, "sleep", 40),
            "a letter typed into the search reached the shell behind the book"
        );
        cx.simulate_keystrokes("enter");
        redraw(cx);
        assert_eq!(
            page(cx),
            Some((Page::Threads, String::new())),
            "Enter goes there"
        );
        assert!(
            cx.debug_bounds("st-rest").is_some(),
            "the Threads page is drawn"
        );
        cx.simulate_keystrokes("down");
        assert_eq!(page(cx).map(|p| p.0), Some(Page::Access), "down walks on");
        cx.simulate_keystrokes("x");
        cx.simulate_keystrokes("escape");
        assert_eq!(
            page(cx),
            Some((Page::Access, String::new())),
            "Esc clears first"
        );
        cx.simulate_keystrokes("escape");
        assert_eq!(page(cx), None, "then closes");
        redraw(cx);
        cx.simulate_keystrokes("ctrl-,");
        redraw(cx);
        assert_eq!(
            page(cx).map(|p| p.0),
            Some(Page::Access),
            "and reopens where it was"
        );
    }

    /// The filter at the top of the book works as the help sheet's does: a
    /// word typed anywhere in the book shows the rows it matches, on every
    /// page, as the pages' own rows with their controls, and hides the rest;
    /// the box counts them; Esc clears, then closes. "trust" from General
    /// lands on High trust agentic, which sits under Agents.
    ///
    /// Mutation-tested: making `row_shown` keep every row draws the
    /// Threshing Floor's row beside the one found; dropping the
    /// `section_shown` check draws the access section with no rows in it.
    #[gpui::test]
    fn typing_trust_filters_the_book_down_to_high_trust_agentic(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        redraw(cx);
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::General), cx));
        redraw(cx);
        assert!(
            cx.debug_bounds("st-search").is_some(),
            "the filter box is drawn"
        );
        assert!(cx.debug_bounds("st-footer").is_some(), "with the footer");
        assert!(
            cx.debug_bounds("st-sec-language").is_some(),
            "General is shown unfiltered"
        );
        let has =
            |cx: &mut gpui::VisualTestContext, id: &'static str| cx.debug_bounds(id).is_some();
        ws.update(cx, |ws, cx| {
            for k in ["t->t", "r->r", "u->u", "s->s", "t->t"] {
                let ks = gpui::Keystroke::parse(k).unwrap();
                assert!(ws.settings_key(&ks, cx));
            }
        });
        redraw(cx);
        assert!(has(cx, "st-found-access"), "the page it is on is named");
        assert!(has(cx, "st-mcp-team-row"), "High trust agentic is drawn");
        assert!(has(cx, "st-mcp-team"), "with its switch");
        assert!(has(cx, "st-sec-team"), "in its own section");
        assert!(
            !has(cx, "st-open-floor-row"),
            "a row in the same section that does not match is hidden"
        );
        assert!(
            !has(cx, "st-sec-access"),
            "a section on the page with nothing found is not drawn"
        );
        assert!(!has(cx, "st-mcp-server-row"));
        assert!(!has(cx, "st-sec-language"), "General's rows are not drawn");
        assert!(!has(cx, "st-found-general"), "nor is General named");
        assert!(has(cx, "st-search-count"), "the box counts what it found");
        ws.update(cx, |ws, cx| assert!(ws.settings_escape(cx)));
        redraw(cx);
        assert!(has(cx, "st-sec-language"), "Esc clears, back to General");
        assert!(!has(cx, "st-mcp-team-row"));
        ws.update(cx, |ws, cx| assert!(ws.settings_escape(cx)));
        assert!(
            ws.read_with(cx, |ws, _| ws.settings.is_none()),
            "then closes"
        );
        // A row whose page draws its title in sentence case ("Tab and pane
        // counts") is found by the index's own words and stays drawn.
        ws.update(cx, |ws, cx| {
            ws.open_settings(Some(Page::General), cx);
            for k in ["c->c", "o->o", "u->u", "n->n", "t->t", "s->s"] {
                assert!(ws.settings_key(&gpui::Keystroke::parse(k).unwrap(), cx));
            }
        });
        redraw(cx);
        assert!(has(cx, "st-found-interface"), "the page is named");
        assert!(
            has(cx, "st-ui-counts-row"),
            "the row drawn in sentence case is kept"
        );
    }

    /// The Worktrees page on a real repository: the look finds both linked
    /// worktrees, the clean one is the only candidate, the first press only
    /// arms the button, and the second removes the clean worktree and leaves
    /// the one with an untracked file, and the branch, where they were.
    ///
    /// Mutation-tested: removing on the first press fails the "armed, not
    /// removed" assertion.
    #[gpui::test]
    fn the_worktree_review_removes_only_the_clean_one_and_only_on_a_second_press(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("td-wtview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str], at: &Path| {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(at)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"], &repo);
        std::fs::write(repo.join("a"), "a").unwrap();
        git(&["add", "a"], &repo);
        git(&["commit", "-q", "-m", "a"], &repo);
        git(&["worktree", "add", "-q", "-b", "clean", "../clean"], &repo);
        git(&["worktree", "add", "-q", "-b", "messy", "../messy"], &repo);
        std::fs::write(dir.join("messy/new"), "x").unwrap();

        let (ws, cx) = book_window(cx);
        redraw(cx);
        let empty_home = dir.join("home");
        std::fs::create_dir_all(&empty_home).unwrap();
        ws.update(cx, |ws, cx| {
            ws.wt_review.fixture = Some((vec![repo.clone()], empty_home.clone()));
            ws.wt_prefs = wtclean::Prefs {
                unchanged: Some(true),
                ..Default::default()
            };
            ws.open_settings(Some(Page::Worktrees), cx);
        });
        let settled = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..500 {
                redraw(cx);
                if ws.read_with(cx, |ws, _| !ws.wt_review.busy) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the review never settled");
        };
        settled(cx);
        let found = ws.read_with(cx, |ws, _| match &ws.wt_review.got {
            Some(Ok((facts, repos))) => (facts.len(), *repos),
            other => panic!("no reading: {:?}", other.as_ref().map(|r| r.as_ref().err())),
        });
        assert_eq!(found, (3, 1), "the main checkout and two linked worktrees");
        let button = cx
            .debug_bounds("st-wt-remove")
            .expect("a candidate brings the remove button");
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        redraw(cx);
        assert!(
            ws.read_with(cx, |ws, _| ws.wt_review.armed),
            "the first press arms"
        );
        assert!(dir.join("clean").exists(), "armed, not removed");
        let button = cx.debug_bounds("st-wt-remove").expect("still there, armed");
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        settled(cx);
        assert!(!dir.join("clean").exists(), "the second press removes");
        assert!(
            dir.join("messy/new").exists(),
            "the untracked file's tree stays"
        );
        let said = ws.read_with(cx, |ws, _| ws.wt_review.said.clone().unwrap_or_default());
        assert!(said.starts_with('1'), "{said}");
        let branches = std::process::Command::new("git")
            .args(["branch", "--list", "clean"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&branches.stdout).contains("clean"),
            "the branch is kept"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A size step goes to the next tenth in its direction and stops at the
    /// ends of the scrubber's range.
    ///
    /// Mutation-tested: stepping by a plain `at + by` fails the 1.03 case.
    #[test]
    fn a_size_step_lands_on_the_next_tenth_inside_the_range() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(near(scale_step(1.0, 0.1), 1.1));
        assert!(near(scale_step(1.0, -0.1), 0.9));
        assert!(near(scale_step(1.03, 0.1), 1.1));
        assert!(near(scale_step(1.03, -0.1), 1.0));
        assert!(near(scale_step(1.6, 0.1), 1.6));
        assert!(near(scale_step(0.7, -0.1), 0.7));
    }

    /// General picks a language and a size in place: a press on a language
    /// changes the book's own words, and + makes the window a tenth larger.
    /// No Open button is left on either row.
    #[gpui::test]
    fn language_and_size_are_set_on_their_rows(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        redraw(cx);
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::General), cx));
        redraw(cx);
        assert!(cx.debug_bounds("st-open-language").is_none());
        assert!(cx.debug_bounds("st-open-scale").is_none());
        let es = cx.debug_bounds("st-lang-es").expect("Español is offered");
        cx.simulate_click(es.center(), gpui::Modifiers::none());
        redraw(cx);
        assert_eq!(ws.read_with(cx, |ws, _| ws.lang), lang::Lang::Es);
        let en = cx.debug_bounds("st-lang-en").unwrap();
        cx.simulate_click(en.center(), gpui::Modifiers::none());
        redraw(cx);
        assert_eq!(ws.read_with(cx, |ws, _| ws.lang), lang::Lang::En);

        let before = cx.update(|_, cx| theme::outer_choice(cx).grade.scale);
        let up = cx.debug_bounds("st-scale-up").expect("the + step");
        cx.simulate_click(up.center(), gpui::Modifiers::none());
        redraw(cx);
        let after = cx.update(|_, cx| theme::outer_choice(cx).grade.scale);
        assert!(
            (after - scale_step(before, 0.1)).abs() < 1e-4,
            "+ steps {before} to {after}"
        );
        let down = cx.debug_bounds("st-scale-down").unwrap();
        cx.simulate_click(down.center(), gpui::Modifiers::none());
        redraw(cx);
    }

    /// UI CONFIG's switches are on their own pages: a press flips what the
    /// window shows, and the search finds them by their titles. The menu
    /// glyphs row flips every corner glyph together.
    ///
    /// Mutation-tested: flipping to `on` instead of `!on` leaves the switch
    /// where it was.
    #[gpui::test]
    fn ui_config_switches_have_pages_the_search_finds(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        cx.update(|cx| uiconfig::init(cx, uiconfig::UiChoice::default()));
        let (ws, cx) = book_window(cx);
        redraw(cx);
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::Interface), cx));
        redraw(cx);
        let shown = |cx: &mut gpui::VisualTestContext, k| cx.update(|_, cx| uiconfig::shown(cx, k));
        for (page, id, key) in [
            (Page::Interface, "st-ui-counts", uiconfig::Key::Counts),
            (Page::WindowChrome, "st-ui-notice", uiconfig::Key::GitNotice),
            (Page::PaneParts, "st-ui-p-close", uiconfig::Key::PaneClose),
        ] {
            ws.update(cx, |ws, cx| ws.settings_go(page, cx));
            redraw(cx);
            let viewport = cx.debug_bounds("st-page").expect("the page");
            let visible = cx.debug_bounds(id).expect("the switch is drawn");
            assert!(
                visible.top() >= viewport.top() && visible.bottom() <= viewport.bottom(),
                "{id} fits without scrolling"
            );
            let before = shown(cx, key);
            let at = cx.debug_bounds(id).expect("the row's switch is drawn");
            cx.simulate_click(at.center(), gpui::Modifiers::none());
            redraw(cx);
            assert_eq!(shown(cx, key), !before, "{id} flips {key:?}");
            let at = cx.debug_bounds(id).unwrap();
            cx.simulate_click(at.center(), gpui::Modifiers::none());
            redraw(cx);
            assert_eq!(shown(cx, key), before, "and back");
        }
        ws.update(cx, |ws, cx| ws.settings_go(Page::Interface, cx));
        redraw(cx);
        let at = cx.debug_bounds("st-ui-glyphs").expect("the glyphs row");
        cx.simulate_click(at.center(), gpui::Modifiers::none());
        redraw(cx);
        let hidden = cx.update(|_, cx| {
            uiconfig::Key::MENU_GLYPHS
                .iter()
                .filter(|k| !uiconfig::shown(cx, **k))
                .count()
        });
        assert!(
            hidden == 0 || hidden == uiconfig::Key::MENU_GLYPHS.len(),
            "the glyphs flip together: {hidden} hidden"
        );
        let plugins_before = shown(cx, uiconfig::Key::Plugins);
        let notices_before = shown(cx, uiconfig::Key::Notifications);
        let plugin_chip = cx
            .debug_bounds("st-ui-g-plugins")
            .expect("Plugins has its own glyph switch");
        cx.simulate_click(plugin_chip.center(), gpui::Modifiers::none());
        redraw(cx);
        assert_eq!(shown(cx, uiconfig::Key::Plugins), !plugins_before);
        assert_eq!(
            shown(cx, uiconfig::Key::Notifications),
            notices_before,
            "one glyph switch leaves the others alone"
        );
        let en = settings_items_in(lang::Lang::En);
        let title = lang::Lang::En.strings().ui.ui_counts;
        let hit = settings::search(title, &en);
        assert_eq!(en[hit[0]].page, Page::Interface, "{title:?} is found");
        let title = lang::Lang::En.strings().ui.ui_git_notice;
        let hit = settings::search(title, &en);
        assert_eq!(en[hit[0]].page, Page::WindowChrome, "{title:?} is found");
        let title = lang::Lang::En.strings().ui.ui_close;
        let hit = settings::search(title, &en);
        assert_eq!(en[hit[0]].page, Page::PaneParts, "{title:?} is found");
    }

    /// A press anywhere on a row does what the row's control does: on a
    /// switch row's words it flips the switch, and on the Gauges row's words
    /// it shows the gauges in place, each group open on its own page, with nothing shut by
    /// a press on the page's margin. Parker, 2026-11-10: *"click ANYWHERE on
    /// the card should open"* and *"gauges should be UNCOLLAPSED"*.
    ///
    /// Mutation-tested: dropping the row's press fails "the words flip it";
    /// folding the selected group in the book fails "group 4 is open".
    #[gpui::test]
    fn a_press_anywhere_on_a_row_does_what_its_control_does(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        cx.update(|cx| uiconfig::init(cx, uiconfig::UiChoice::default()));
        let (ws, cx) = book_window(cx);
        redraw(cx);
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::Interface), cx));
        redraw(cx);
        // The words of a switch row, well clear of its switch.
        let shown = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| uiconfig::shown(cx, uiconfig::Key::Counts))
        };
        let before = shown(cx);
        let row = cx.debug_bounds("st-ui-counts-row").unwrap();
        let switch = cx.debug_bounds("st-ui-counts").unwrap();
        let words = point(row.left() + px(24.), row.center().y);
        assert!(words.x < switch.left(), "the press is not on the switch");
        cx.simulate_click(words, gpui::Modifiers::none());
        redraw(cx);
        assert_eq!(shown(cx), !before, "the words flip it");
        // The switch itself still flips it once, not twice.
        let switch = cx.debug_bounds("st-ui-counts").unwrap();
        cx.simulate_click(switch.center(), gpui::Modifiers::none());
        redraw(cx);
        assert_eq!(shown(cx), before, "the switch flips it once");
        // The words of the Gauges row open the gauges in place.
        ws.update(cx, |ws, cx| ws.settings_go(Page::Appearance, cx));
        redraw(cx);
        let row = cx.debug_bounds("st-open-gauges-row").unwrap();
        cx.simulate_click(
            point(row.left() + px(24.), row.center().y),
            gpui::Modifiers::none(),
        );
        redraw(cx);
        assert_eq!(
            ws.read_with(cx, |ws, _| ws.hosting()),
            Some(Host::Gauges),
            "the gauges are shown in place"
        );
        for (gi, (tab_id, group_id)) in [
            ("osd-page-0", Some("osd-group-0")),
            ("osd-page-1", Some("osd-group-1")),
            ("osd-page-2", Some("osd-group-2")),
            ("osd-page-3", Some("osd-group-3")),
            ("osd-page-4", Some("osd-group-4")),
            ("osd-page-5", None),
            ("osd-page-6", None),
            ("osd-page-7", None),
        ]
        .into_iter()
        .enumerate()
        {
            let tab = cx
                .debug_bounds(tab_id)
                .expect("each gauge group has a menu choice");
            cx.simulate_click(tab.center(), gpui::Modifiers::none());
            redraw(cx);
            let panel = cx.debug_bounds("osd-panel").expect("the gauges panel");
            let viewport = cx.debug_bounds("st-page").unwrap();
            assert!(
                panel.bottom() <= viewport.bottom(),
                "gauge menu {gi} fits without scrolling: {panel:?} in {viewport:?}"
            );
            if let Some(group_id) = group_id {
                assert!(
                    cx.debug_bounds(group_id).is_some(),
                    "the selected group {gi} is drawn"
                );
            }
        }
        // The inactive terminals' sliders are drawn without opening a fold.
        let tab = cx.debug_bounds("osd-page-4").unwrap();
        cx.simulate_click(tab.center(), gpui::Modifiers::none());
        redraw(cx);
        assert!(
            ws.read_with(cx, |ws, _| ws.osd_groups.get(4).copied() != Some(true)),
            "nobody opened group 4"
        );
        assert!(
            cx.debug_bounds("osd-slider-InactiveBlur").is_some(),
            "group 4 is open"
        );
        let page = cx.debug_bounds("st-page").unwrap();
        // A press on the page's margin, beside the column, leaves it shown.
        cx.simulate_click(
            point(page.left() + px(6.), page.center().y),
            gpui::Modifiers::none(),
        );
        redraw(cx);
        assert_eq!(
            ws.read_with(cx, |ws, _| ws.hosting()),
            Some(Host::Gauges),
            "a press on the margin leaves the gauges shown"
        );
        let _ = page;
    }

    /// Settings › Threads sends artifacts to the side panel: the chip sets
    /// the place and the window saves it, and a deliverable opened from the
    /// rail then lands as a tab in the side panel of the tab on screen.
    /// Parker, 2026-11-10: *"New setting for where artifacts open: Right
    /// flyout now an option"*.
    ///
    /// Mutation-tested: dropping the side branch from `rail_open_here` fails
    /// "the rail opens it in the side panel".
    #[gpui::test]
    fn artifacts_open_in_the_side_panel_when_settings_says_so(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        redraw(cx);
        let dir = std::env::temp_dir().join(format!("td-art-place-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("note.md");
        std::fs::write(&note, "# A note\n\nhanded over\n").unwrap();
        let href = format!("file://{}", note.display());
        let place = |cx: &mut gpui::VisualTestContext| cx.update(|_, _| docopen::artifact_place());
        assert_eq!(
            place(cx),
            docopen::ArtifactPlace::Square,
            "unset is the square"
        );
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::Threads), cx));
        redraw(cx);
        let chip = cx
            .debug_bounds("st-art-side")
            .expect("the side chip is drawn");
        cx.simulate_click(chip.center(), gpui::Modifiers::none());
        redraw(cx);
        assert_eq!(place(cx), docopen::ArtifactPlace::Side);
        assert_eq!(
            ws.read_with(cx, |ws, cx| ws.build_state(cx).artifact_place),
            Some(docopen::ArtifactPlace::Side),
            "the window saves it"
        );
        ws.update(cx, |ws, cx| {
            ws.close_settings(cx);
            ws.rail_open_here(&href, cx);
        });
        redraw(cx);
        let (open, tabs) = ws.read_with(cx, |ws, _| {
            (ws.flyout.open, ws.tabs[ws.active].side.tabs.len())
        });
        assert!(open && tabs == 1, "the rail opens it in the side panel");
        cx.update(|_, _| docopen::set_artifact_place(docopen::ArtifactPlace::Square));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Open shows the panel in place: the surface config draws inside the
    /// book's page and the book stays open, the first Esc goes back to the
    /// page, the second puts the book away; and the keys sheet opens in place
    /// the same way. Parker, 2026-11-09: *"Open SHOULD open it in place!"*
    ///
    /// Mutation-tested: closing the book in `st_open` again fails "the book
    /// stays open"; leaving `unhost` out of `settings_peel` fails "back to
    /// the page".
    #[gpui::test]
    fn open_shows_the_panel_in_place_and_esc_goes_back_to_the_page(cx: &mut gpui::TestAppContext) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (ws, cx) = book_window(cx);
        redraw(cx);
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::Appearance), cx));
        redraw(cx);
        let open = cx.debug_bounds("st-open-palette").expect("the Open button");
        cx.simulate_click(open.center(), gpui::Modifiers::none());
        redraw(cx);
        let state = |cx: &mut gpui::VisualTestContext| {
            ws.read_with(cx, |ws, _| {
                (
                    ws.settings.as_ref().map(|b| b.page),
                    ws.hosting(),
                    ws.theme_menu.is_some(),
                )
            })
        };
        assert_eq!(
            state(cx),
            (Some(Page::Appearance), Some(Host::Palette), true),
            "the book stays open, showing the surface config"
        );
        let page = cx.debug_bounds("st-hosted").expect("the page holds it");
        let tray = cx.debug_bounds("theme-panel").expect("the tray is drawn");
        assert!(
            page.contains(&tray.origin),
            "the tray is drawn on the page, not over the window: {tray:?} in {page:?}"
        );
        assert!(
            cx.debug_bounds("ui-config-area").is_none(),
            "UI Config has its own Settings pages"
        );
        let viewport = cx.debug_bounds("st-page").unwrap();
        assert!(
            tray.bottom() <= viewport.bottom(),
            "theme fits without scrolling"
        );
        assert!(
            cx.debug_bounds("st-crumb-host").is_some(),
            "the breadcrumb names it"
        );
        cx.simulate_keystrokes("escape");
        redraw(cx);
        assert_eq!(
            state(cx),
            (Some(Page::Appearance), None, false),
            "Esc goes back to the page"
        );
        ws.update(cx, |ws, cx| ws.settings_go(Page::Keybindings, cx));
        redraw(cx);
        let open = cx
            .debug_bounds("st-open-keys")
            .expect("the keys row's Open");
        cx.simulate_click(open.center(), gpui::Modifiers::none());
        redraw(cx);
        assert_eq!(
            ws.read_with(cx, |ws, _| (ws.hosting(), ws.help_open)),
            (Some(Host::Keys), true),
            "the keys sheet opens in place too"
        );
        cx.simulate_keystrokes("escape");
        cx.simulate_keystrokes("escape");
        redraw(cx);
        assert_eq!(
            ws.read_with(cx, |ws, _| (ws.settings.is_some(), ws.help_open)),
            (false, false),
            "and the second Esc puts the book away"
        );
    }

    /// Issue 196: Settings › Environments lists this machine's other sessions
    /// under This machine, with an open button on one nobody is showing and
    /// none on one a window holds (a second window would take its panes). The
    /// list is looked for as the page lands, in a scratch window too (the one
    /// `book_window` makes, which runs no poller). While a window is on its way
    /// no button is offered, so a second press cannot open the session twice.
    #[gpui::test]
    fn this_machine_lists_its_other_sessions_and_offers_the_free_ones(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        fn two() -> Vec<instance::OtherSession> {
            let other = |id: &str, state| instance::OtherSession {
                id: id.to_string(),
                saved: Some(std::time::SystemTime::now()),
                panes: Some(3),
                workspace: Some("4".into()),
                state,
            };
            vec![
                other("3", instance::SessionState::Idle),
                other("2", instance::SessionState::InWindow),
            ]
        }
        let (ws, cx) = book_window(cx);
        redraw(cx);
        ws.update(cx, |ws, _| ws.far_floor.local_lister = Some(two));
        ws.update(cx, |ws, cx| ws.open_settings(Some(Page::Environments), cx));
        redraw(cx);
        assert!(
            ws.read_with(cx, |ws, _| ws.far_floor.local.is_some()),
            "landing on the page lists the sessions"
        );
        assert!(
            cx.debug_bounds("local-open-0").is_some(),
            "a session nobody is showing gets an open button"
        );
        assert!(
            cx.debug_bounds("local-open-1").is_none(),
            "a session a window shows gets none"
        );
        ws.update(cx, |ws, cx| {
            ws.far_floor.local_opening = Some(("3".into(), std::time::Instant::now()));
            cx.notify();
        });
        redraw(cx);
        assert!(
            cx.debug_bounds("local-open-0").is_none(),
            "no button while a window is on its way"
        );
    }

    /// A machine can hold any number of saved sessions (Parker's held 75 when
    /// this was written), and a Settings page never scrolls. So the list stops
    /// at a height of its own and scrolls inside it: the page still fits, in
    /// both skins the other pages are held to, and the last session's button
    /// is reached with the wheel.
    ///
    /// Mutation-tested: without the box's height the page overruns its
    /// viewport; with the height and no scrolling the last button stays below
    /// the box.
    #[gpui::test]
    fn eighty_sessions_leave_the_page_unscrolled_and_every_one_reachable(
        cx: &mut gpui::TestAppContext,
    ) {
        let _warp = crate::warp::WARP_SERIAL
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        fn eighty() -> Vec<instance::OtherSession> {
            (0..80)
                .map(|i| instance::OtherSession {
                    id: format!("saved-{i}"),
                    saved: Some(std::time::SystemTime::now()),
                    panes: Some(3),
                    workspace: Some("4".into()),
                    state: instance::SessionState::Saved,
                })
                .collect()
        }
        let (ws, cx) = book_window(cx);
        ws.update(cx, |ws, _| ws.far_floor.local_lister = Some(eighty));
        for skin in [None, Some("terminimalist")] {
            if let Some(name) = skin {
                cx.update(|_, cx| skin::select(cx, name).unwrap());
            }
            ws.update(cx, |ws, cx| ws.open_settings(Some(Page::Environments), cx));
            redraw(cx);
            let viewport = cx.debug_bounds("st-page").expect("page viewport");
            let content = cx.debug_bounds("st-column").expect("page content");
            assert!(
                content.bottom() <= viewport.bottom() + px(2.),
                "{skin:?}: 80 sessions overrun the page: content {content:?}, viewport {viewport:?}"
            );
            let list = cx.debug_bounds("local-sessions").expect("the list");
            let first = cx.debug_bounds("local-open-0").expect("the first session");
            assert!(
                first.top() >= list.top() && first.bottom() <= list.bottom(),
                "{skin:?}: the first session shows: {first:?} in {list:?}"
            );
            let last = cx.debug_bounds("local-open-79").expect("the last session");
            assert!(
                last.top() > list.bottom(),
                "{skin:?}: the last one starts below the fold: {last:?} in {list:?}"
            );
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: list.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-100_000.))),
                modifiers: Default::default(),
                touch_phase: gpui::TouchPhase::Moved,
            });
            redraw(cx);
            let last = cx.debug_bounds("local-open-79").expect("the last session");
            assert!(
                last.top() >= list.top() && last.bottom() <= list.bottom(),
                "{skin:?}: the wheel reaches the last session: {last:?} in {list:?}"
            );
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: list.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(100_000.))),
                modifiers: Default::default(),
                touch_phase: gpui::TouchPhase::Moved,
            });
            redraw(cx);
        }
    }
}
