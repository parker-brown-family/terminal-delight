//! Hot-reloaded theme system. Themes are TOML data files — edit while the app
//! runs, no recompile (PLAN §1: "modify on the fly" is a day-one feature).
//!
//! Resolution: $TD_THEME path → ~/.config/terminal-delight/theme.toml
//! (seeded with the hacker theme on first run) → embedded default.
//! A background task polls mtime (~300ms) and swaps the global on change.
//!
//! Palette and identity are separable. $TD_PALETTE names a second, colours-only
//! file that is laid over the resolved theme: the palette owns `[colors]`, the
//! theme keeps its `[effects]` and `[font]`. That is what lets an external theme
//! system (an Omarchy theme switch, say) retint the running terminal without
//! deciding how much CRT you get. Both files are polled; either one changing
//! repaints.

use std::{fs, path::PathBuf, sync::Arc, time::SystemTime};

use gpui::{rgb, App, Global, Hsla};
use serde::{Deserialize, Deserializer, Serialize};

pub const DEFAULT_THEME_TOML: &str = include_str!("../themes/hacker.toml");

/// The design a new window wears, and the zero of the DESIGN row: no tube and
/// no light, held so while it is worn (see [`hold_clean`]). It replaced Quiet.
pub const CLEAN: &str = "clean";
pub const CLEAN_THEME_TOML: &str = include_str!("../themes/clean.toml");
/// The design a new window opens in.
pub const DECO: &str = "deco";

/// (id, embedded toml) for every built-in. The user file at
/// ~/.config/terminal-delight/theme.toml stays hot-reloaded as id "custom".
pub(crate) const BUILTIN_THEMES: &[(&str, &str)] = &[
    (CLEAN, CLEAN_THEME_TOML),
    ("deco", include_str!("../themes/deco.toml")),
    ("hacker", DEFAULT_THEME_TOML),
    ("intrusive", include_str!("../themes/intrusive.toml")),
];

#[derive(Deserialize)]
struct FileColors {
    bg: String,
    surface: String,
    text: String,
    accent: String,
    faint: String,
    cursor: Option<String>,
    /// Optional colour for the user's own input in an agent (claude/codex)
    /// session. Absent → derived from the accent's bright complement.
    human: Option<String>,
    ansi: Vec<String>,
}

#[derive(Deserialize, Default)]
struct FileEffects {
    scanline_opacity: Option<f32>,
    scanline_step: Option<f32>,
    vignette: Option<f32>,
    glow: Option<f32>,
    bloom: Option<f32>,
    tracking: Option<f32>,
    tracking_period: Option<f32>,
    tracking_sweep: Option<f32>,
    flicker: Option<f32>,
    jiggle: Option<f32>,
    screen_glare: Option<f32>,
    bezel: Option<f32>,
    letter_glow: Option<f32>,
}

#[derive(Deserialize, Default)]
struct FileFont {
    family: Option<String>,
    size: Option<f32>,
    cell_height: Option<f32>,
}

#[derive(Deserialize)]
struct ThemeFile {
    name: Option<String>,
    icon: Option<String>,
    /// Which CHROME SKIN this theme asks for — `skin = "deco"`. Absent means OPS,
    /// the 0.5.0 default. Colour, texture and shape are three
    /// axes (see [`crate::skin`]); this key is only a theme's *preference* on the
    /// third, and the user's own `skin.toml` still overrides it.
    skin: Option<String>,
    /// Which UI SET this theme asks for — `ui = "clean"`. Like `skin`, only a
    /// preference: a set or a switch the person chose outranks it (see
    /// [`crate::uiconfig`]). Absent uses the shipped Standard set.
    ui: Option<String>,
    /// The look this design ships with — the dials a window starts from the
    /// first time it wears it (`crt = true` on Hacker). Absent keys fall back
    /// to the house look. See [`crate::looks`].
    #[serde(default)]
    look: crate::looks::LookDials,
    colors: FileColors,
    #[serde(default)]
    effects: FileEffects,
    #[serde(default)]
    font: FileFont,
}

/// A colours-only view of a theme file, for the `$TD_PALETTE` overlay. The
/// `[colors]` table is exactly [`ThemeFile`]'s, so one file can serve as both;
/// `[effects]` and `[font]` are ignored here rather than rejected, which is the
/// point — a palette that carries them still cannot restate the look.
#[derive(Deserialize)]
struct PaletteFile {
    name: Option<String>,
    icon: Option<String>,
    colors: FileColors,
}

/// Initial lighting for a design, before a user pins an individual dial.
/// Retained separately from the display name: a palette may rename the theme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalLightPreset {
    #[default]
    Standard,
    Intrusive,
    /// Clean: no light on the letters, focused or not.
    Clean,
}

impl TerminalLightPreset {
    fn for_design(id: &str) -> Self {
        match id {
            "intrusive" => Self::Intrusive,
            CLEAN => Self::Clean,
            _ => Self::Standard,
        }
    }

    fn active_glow(self) -> f32 {
        match self {
            Self::Standard => 0.20,
            Self::Intrusive => 0.37,
            Self::Clean => 0.0,
        }
    }

    fn inactive_text(self) -> f32 {
        match self {
            Self::Standard | Self::Clean => 0.45,
            Self::Intrusive => 0.52,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    /// Kept for theme-file authors; the UI shows `icon` instead.
    #[allow(dead_code)]
    pub name: String,
    /// Glyph that stands in for the theme everywhere the UI names it.
    pub icon: String,
    /// The chrome skin this theme asks for, by builtin id (see [`crate::skin`]).
    /// Parsed files resolve an absent preference to OPS; an explicit skin
    /// pin on the window still outranks this preference.
    pub skin: Option<String>,
    /// The UI set this theme asks for, by id (see [`crate::uiconfig`]). `None`
    /// means no opinion, so the window's own set stands.
    pub ui: Option<String>,
    /// The look this design ships with, over the house look (see
    /// [`design_stock`]). Only what the file says.
    pub look: crate::looks::LookDials,
    pub bg: Hsla,
    /// Resolved default terminal field, after grading. None keeps legacy rendering.
    pub field_background: Option<Hsla>,
    pub surface: Hsla,
    pub text: Hsla,
    pub accent: Hsla,
    /// The title's complement colour — a second hue shown alongside the accent in
    /// the mother bar. Defaults to the accent's complement; a dynamic sets it from
    /// its harmony, and the breakout's `C` wheel target overrides it explicitly.
    pub complement: Hsla,
    /// Colour the user's own input is painted in an agent (claude/codex) session,
    /// so your turns stand out from the agent's replies. Set by the wheel's human
    /// (`👤`) target; defaults to the bright complement of the palette.
    pub human: Hsla,
    pub faint: Hsla,
    pub cursor: Hsla,
    pub ansi: [Hsla; 16],
    /// Programs' sixteen colours come from `ansi`, not xterm's table. True while
    /// a window follows Omarchy, so `ls` reads the way it does in the desktop's
    /// other terminals; xterm's blue is 1.5:1 on a dark theme. See `pane::program_colour`.
    pub program_ansi: bool,
    /// How program text colour is painted (default/monochrome/on-theme).
    pub color_mode: ColorMode,
    /// IDE-style token highlighting overlaid on default-foreground text. An
    /// orthogonal axis to `color_mode`: when on, cells the program left at its
    /// default fg are recoloured by token class, while cells the program gave
    /// an explicit ANSI colour still flow through `color_mode`.
    pub syntax: bool,
    /// Which grammar the overlay highlights when `syntax` is on (the SYNTAX tray).
    pub syntax_scheme: SyntaxScheme,
    /// Which of the theme's colours a sticky note's paper takes (the STICKY
    /// NOTE row). Read by `pane.rs` through [`crate::sticky::paper_for`].
    pub note_paper: NotePaper,
    /// Monitor-OSD grading baked from the scope's [`ThemeChoice::grade`], applied
    /// to final cell colours at paint time (see `pane::graded`).
    pub grade: Grade,
    pub terminal_light: TerminalLightPreset,
    pub scanline_opacity: f32,
    pub scanline_step: f32,
    pub vignette: f32,
    pub glow: f32,
    pub bloom: f32,
    pub tracking: f32,
    pub tracking_period: f32,
    pub tracking_sweep: f32,
    /// Barrel-warp amount for THIS pane (`0` = flat). Resolved from the scope's
    /// [`Grade::warp`] so the renderer bends each pane by its own curvature.
    pub warp: f32,
    /// Star-Wars text-crawl mode for THIS pane. When on, the grid renders in the
    /// crawl font ([`CRAWL_FONT_FAMILY`], italic) and the renderer perspective-
    /// warps the tube (text recedes toward the top). Resolved from the scope's
    /// [`Grade::crawl`], so it's per-pane like `warp`.
    pub crawl: bool,
    /// Crawl convergence angle in degrees (`2..=59`). Drives the top-edge width
    /// ratio the renderer tapers to — see [`crawl_coeffs`].
    pub crawl_angle: f32,
    /// Crawl depth: ratio of text height at the BOTTOM vs the TOP of the crawl
    /// (`0.05..=15`). `>1` = classic (near text bigger); `1` = no foreshortening.
    pub crawl_depth: f32,
    /// The CRT master switch, resolved from the scope's [`Grade::crt`]. The
    /// tube's own effects are already zeroed by [`flatten_tube`] when it is
    /// off; this is for chrome that bleeds onto the glass and is only right
    /// on a tube — the pane header's bloom (`pane::header_shadows`).
    pub crt: bool,
    pub flicker: f32,
    pub jiggle: f32,
    pub screen_glare: f32,
    /// Raised metallic frame around the pane edge (0 = flat). 0..1 strength.
    pub bezel: f32,
    /// Phosphor bleeding off every letter of the terminal text, 0..1: the
    /// grid draws each line again underneath in the accent, a pixel out in
    /// four directions (`pane::grid_paint`). Zero for every design but
    /// Intrusive, which is loud on purpose; zero whenever the CRT is off.
    pub letter_glow: f32,
    pub font_family: String,
    pub font_size: f32,
    pub cell_h: f32,
}

pub struct ActiveTheme(pub Arc<Theme>);
impl Global for ActiveTheme {}

pub fn theme(cx: &App) -> Arc<Theme> {
    cx.global::<ActiveTheme>().0.clone()
}

/// The "source" half of the text-colour pair: how a pane renders the colour the
/// program *emitted* (the ANSI byte stream). The orthogonal half — whether plain
/// text is also token-highlighted — lives in `ThemeChoice::syntax`. Travels with
/// the theme choice (follows outer-vs-pane scope like the seed), and is baked
/// onto the resolved `Theme.color_mode` for the renderer to read.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ColorMode {
    /// The real xterm ANSI palette — blues, greens, reds, the lot.
    Default,
    /// Every colour collapses onto the theme's phosphor ramp (the classic look).
    #[default]
    Monochrome,
    /// ANSI hues folded onto a harmonic arc around the seed colour.
    OnTheme,
}

/// Lenient on load: the retired `Syntax`/`code` variant (now the independent
/// `syntax` axis) and any unknown value fold to the monochrome default, so old
/// state files keep deserialising instead of erroring the whole struct.
impl<'de> Deserialize<'de> for ColorMode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match String::deserialize(d)?.as_str() {
            "default" => ColorMode::Default,
            "on-theme" => ColorMode::OnTheme,
            _ => ColorMode::Monochrome,
        })
    }
}

impl ColorMode {
    /// Picker order.
    pub const ALL: [ColorMode; 3] = [
        ColorMode::Default,
        ColorMode::Monochrome,
        ColorMode::OnTheme,
    ];

    /// Glyph shown in the breakout picker.
    pub fn icon(self) -> &'static str {
        match self {
            ColorMode::Default => "◍",
            ColorMode::Monochrome => "●",
            ColorMode::OnTheme => "◉",
        }
    }

    /// `true` for the serde/skip default (monochrome).
    pub fn is_default(&self) -> bool {
        matches!(self, ColorMode::Monochrome)
    }
}

/// serde `skip_serializing_if` for the `syntax` flag — omit it when off (false).
fn is_false(b: &bool) -> bool {
    !*b
}

/// Which grammar the `syntax` overlay highlights, when on. Orthogonal to
/// PROGRAM COLOUR (`ColorMode`): the scheme decides *what* gets a role, the
/// colour mode decides *how* roles are coloured (see `pane::role_color`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SyntaxScheme {
    /// Programming tokens — keywords, strings, numbers, paths, flags, comments.
    #[default]
    Code,
    /// Agent-watch markers — callouts, tool calls, links, structure, lists.
    Agentic,
    /// Log streams — error/warn/ok levels, timestamps, durations, paths.
    Logs,
    /// Markdown — headings, bold/italic, code spans, links, quotes, lists.
    Markdown,
}

/// Lenient on load: an unknown scheme folds to `Code` (the default), so a state
/// file from a newer/older build keeps deserialising instead of erroring.
impl<'de> Deserialize<'de> for SyntaxScheme {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match String::deserialize(d)?.as_str() {
            "agentic" => SyntaxScheme::Agentic,
            "logs" => SyntaxScheme::Logs,
            "markdown" => SyntaxScheme::Markdown,
            _ => SyntaxScheme::Code,
        })
    }
}

impl SyntaxScheme {
    /// Picker order for the SYNTAX tray.
    pub const ALL: [SyntaxScheme; 4] = [
        SyntaxScheme::Code,
        SyntaxScheme::Agentic,
        SyntaxScheme::Logs,
        SyntaxScheme::Markdown,
    ];

    /// `true` for the serde/skip default (code).
    pub fn is_code(&self) -> bool {
        matches!(self, SyntaxScheme::Code)
    }

    /// Glyph shown in the picker.
    pub fn icon(self) -> &'static str {
        match self {
            SyntaxScheme::Code => "\u{25c6}",     // ◆
            SyntaxScheme::Agentic => "\u{25cf}",  // ●
            SyntaxScheme::Logs => "\u{2261}",     // ≡
            SyntaxScheme::Markdown => "\u{00b6}", // ¶
        }
    }
}

/// Which of the theme's own colours a sticky note is drawn in (the STICKY NOTE
/// row under the wheel). Parker named and ordered them: "Contrast Accent Mute".
/// The arithmetic is [`crate::notepaper::papers`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum NotePaper {
    /// The theme's named hue farthest from its accent, weighted by how vivid it
    /// is: praus's bruised-wine purple, bright-future's mint. The default,
    /// because a note is there to be seen first.
    #[default]
    Contrast,
    /// The theme's accent: praus's sage, bright-future's hot pink.
    Accent,
    /// The theme's text colour (its surface, on a light screen): praus's linen.
    Mute,
}

/// Lenient on load, like [`ColorMode`]. The words the first STICKY NOTE row
/// wrote (2026-10-16, PR 970) map to their nearest successor — `primary` was
/// the theme's own colour, `complement` its opposite — and anything unknown
/// folds to the default, so a state file from another build keeps loading.
impl<'de> Deserialize<'de> for NotePaper {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match String::deserialize(d)?.as_str() {
            "accent" | "primary" => NotePaper::Accent,
            "mute" => NotePaper::Mute,
            _ => NotePaper::Contrast,
        })
    }
}

impl NotePaper {
    /// Picker order, as Parker gave it.
    pub const ALL: [NotePaper; 3] = [NotePaper::Contrast, NotePaper::Accent, NotePaper::Mute];

    /// `true` for the serde/skip default (contrast).
    pub fn is_default(&self) -> bool {
        matches!(self, NotePaper::Contrast)
    }
}

/// serde `default` for the two `PaneTheme` inherit flags — a fresh pane follows
/// outer for both groups, so an absent flag means "inheriting".
fn yes() -> bool {
    true
}

/// serde `skip_serializing_if` for the inherit flags — omit them when on (the
/// default), so a pristine pane serialises to nothing.
fn is_true(b: &bool) -> bool {
    *b
}

/// One channel of the monitor OSD — the address of a slider, used both to drive
/// the picker loop and to tag an in-flight slider drag.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum GradeKey {
    Brightness,
    Contrast,
    Colour,
    Text,
    Background,
    FieldColour,
    Gamma,
    /// Menu-bar size multiplier — scales the outer bar + tabs + per-pane header
    /// chrome (NOT the terminal grid). Rides the grade group like the rest.
    Scale,
    /// Terminal text-size multiplier — scales the pane's GRID font + cell metrics
    /// (the terminal reflows), distinct from `Scale` (chrome). Not a paint-time
    /// grade; rides the grade group for the per-pane override + "follow outer".
    TextSize,
    /// Workbench type multiplier — scales the pane's OTHER face, the surface
    /// feed, through its type ramp ([`crate::workbench::Type`]).
    ///
    /// A fourth dial rather than a reuse of `TextSize`, because the two faces
    /// are read at different distances for different lengths of time and a
    /// person sizing one is rarely asking for the other. Until somebody turns
    /// it, it is *unset* and the bench follows `TextSize` — see
    /// [`Grade::bench_size`], where unset and 1.0 are deliberately different.
    BenchSize,
    /// Barrel-warp (CRT curvature) amount, `0..=WARP_MAX` (0 = dead flat). Not a
    /// paint grade — it drives the per-pane tube curvature the renderer bends by —
    /// but it rides the grade group so each pane curves by its OWN amount (own
    /// override else inherited outer), instead of one global dial bending all.
    Warp,
    /// The glass glare: how strongly the top-left reflection shines on the
    /// tube, `0..=1` (`0` = clear glass). Not a paint grade — the CRT pass
    /// adds it over the warped sample — and, like warp, it rides the grade
    /// group so each pane shines by its own amount. Until somebody turns it,
    /// it is *unset* and the theme's own glare shows — see [`Grade::glare`].
    Glare,
    /// Light emitted by the terminal image, independently of border halos.
    ImageGlow,
    InactiveImageGlow,
    InactiveText,
    /// How light the focused pane's terminal is drawn: a gain on the
    /// lightness of its text and background, from [`ACTIVE_BRIGHTNESS_MIN`]
    /// through `1.0` (unset, as it always was) up to [`ACTIVE_BRIGHTNESS_MAX`].
    ActiveBrightness,
    InactiveBrightness,
    InactiveBlur,
    /// How solid a pane's field is, focused or not, over the desktop behind
    /// the window. Text stays solid; unset is a solid field.
    ActiveOpacity,
    InactiveOpacity,
    AfterglowMs,
    CursorLingerMs,
    OffCursorLingerMs,
    InactiveCursorLingerMs,
    InactiveOffCursorLingerMs,
    /// Crawl convergence angle in degrees (`2..=59`). Not a paint grade — it
    /// drives the per-pane crawl perspective the renderer warps by — but it
    /// rides the grade group for the per-pane override + "follow outer".
    CrawlAngle,
    /// Crawl depth — text-height ratio bottom:top (`0.05..=15`). Rides the grade
    /// group like [`GradeKey::CrawlAngle`].
    CrawlDepth,
    /// Border phosphor, `0..=PHOSPHOR_MAX` with `1.0` the house look: how much
    /// light the lit borders cast. Not a paint grade — it scales halos through
    /// [`phosphor`] — but it rides the grade group, so a pane's own frame and
    /// header can glow by its own amount while the chrome follows outer.
    Phosphor,
    /// The floating document's brightness, `0..1` with `0.5` as it was drawn.
    /// Not a cell grade: the renderer's CRT pass applies it to the document's
    /// rectangle ([`crate::warp::register_doc_grade`]), so a page Chromium
    /// painted and a photograph take it the same way Markdown does.
    DocBrightness,
    /// The floating document's contrast, the same scale and the same pass as
    /// [`GradeKey::DocBrightness`].
    DocContrast,
    /// How much of the terminal shows through the floating document, `0` for
    /// none up to [`DOC_CLEAR_MAX`].
    DocClear,
    /// The halo round the floating document, on the phosphor gauge's scale.
    /// Unset, it follows [`GradeKey::Phosphor`], as it did before it had a dial.
    DocGlow,
}

impl GradeKey {
    /// `(min, max, neutral)` in stored units. The colour channels live in
    /// `0..1` with `0.5` neutral; the text-size channel lives in `0.7..1.6×`
    /// with `1.0` neutral. Used to map slider position ↔ stored value.
    pub fn range(self) -> (f32, f32, f32) {
        match self {
            GradeKey::FieldColour => (0., 1., 1.),
            GradeKey::Scale => (0.7, 1.6, 1.0),
            GradeKey::TextSize | GradeKey::BenchSize => (0.6, 2.0, 1.0),
            GradeKey::Warp => (0.0, WARP_MAX, 0.0),
            // The CRT pass clamps a tube's glare to `0..1` (`warp::register_tube`).
            GradeKey::Glare | GradeKey::ImageGlow | GradeKey::InactiveImageGlow => (0.0, 1.0, 0.0),
            GradeKey::InactiveText => (0.0, 1.0, 0.45),
            // 78% is the 22% black veil every inactive pane has always worn.
            GradeKey::InactiveBrightness => (0.0, 1.0, INACTIVE_BRIGHTNESS),
            GradeKey::ActiveBrightness => (ACTIVE_BRIGHTNESS_MIN, ACTIVE_BRIGHTNESS_MAX, 1.0),
            GradeKey::InactiveBlur => (0.0, 1.0, 0.0),
            GradeKey::ActiveOpacity | GradeKey::InactiveOpacity => (0.0, 1.0, 1.0),
            GradeKey::AfterglowMs => (0.0, 1200.0, 220.0),
            GradeKey::CursorLingerMs | GradeKey::InactiveCursorLingerMs => {
                (0.0, TextLinger::CURSOR_MAX_MS, TextLinger::CURSOR_MAX_MS)
            }
            GradeKey::OffCursorLingerMs | GradeKey::InactiveOffCursorLingerMs => (
                0.0,
                TextLinger::OFF_CURSOR_MAX_MS,
                TextLinger::OFF_CURSOR_MAX_MS,
            ),
            GradeKey::CrawlAngle => (CRAWL_ANGLE_MIN, CRAWL_ANGLE_MAX, CRAWL_ANGLE_DEFAULT),
            GradeKey::CrawlDepth => (CRAWL_DEPTH_MIN, CRAWL_DEPTH_MAX, CRAWL_DEPTH_DEFAULT),
            GradeKey::Phosphor | GradeKey::DocGlow => (0.0, PHOSPHOR_MAX, 1.0),
            GradeKey::DocClear => (0.0, DOC_CLEAR_MAX, 0.0),
            _ => (0.0, 1.0, 0.5),
        }
    }

    /// Map a stored channel value to a `0..=100` "slider percent" — the single,
    /// uniform unit the MCP config API speaks. Every channel reports the same
    /// `0..100` scale regardless of its idiosyncratic stored range (brightness
    /// `0..1`, crawl-depth `0.05..15`, text-size `0.6..2`), so an agent never has
    /// to know a channel's internal units to read or write it. It is exactly the
    /// OSD slider's track fraction ×100 — what a human sees on the display tray.
    pub fn to_percent(self, stored: f32) -> f32 {
        let (min, max, _) = self.range();
        if (max - min).abs() < f32::EPSILON {
            return 0.0;
        }
        (((stored - min) / (max - min)) * 100.0).clamp(0.0, 100.0)
    }

    /// Inverse of [`Self::to_percent`]: a `0..=100` percent back to the channel's
    /// stored units. The percent is clamped to `0..100` first; the caller should
    /// still pass the result through [`Grade::set`], which clamps into range
    /// again (belt-and-suspenders, and the single point that owns the bounds).
    // Deliberately a method: it needs `self` to pick the channel's range, and is
    // the symmetric partner of `to_percent`. The `from_*`-takes-no-self heuristic
    // doesn't fit a per-key converter, so suppress rather than rename the API.
    #[allow(clippy::wrong_self_convention)]
    pub fn from_percent(self, pct: f32) -> f32 {
        let (min, max, _) = self.range();
        min + (pct.clamp(0.0, 100.0) / 100.0) * (max - min)
    }

    /// How far one wheel notch moves a channel, in stored units.
    ///
    /// ONE number for every ctrl+wheel size scrub — the outer cabinet's and each
    /// pane's — so the gesture steps at the same rate wherever the cursor is
    /// standing. The two channels it drives have different spans (`Scale`
    /// `0.7..1.6`, `TextSize` `0.6..2.0`), and a *fraction* of each span would
    /// make the same flick travel further on one surface than the other.
    pub const WHEEL_STEP: f32 = 0.05;

    /// This channel `notches` wheel-notches away from `from`, clamped into the
    /// channel's own range.
    ///
    /// Returns `from` itself at the stop, so a caller can compare the two and
    /// discover it has nothing to do — which is not the same question as
    /// "did the wheel turn", and is the one a pane has to ask before it pins
    /// the channel away from outer.
    pub fn nudged(self, from: f32, notches: f32) -> f32 {
        let (min, max, _) = self.range();
        (from + notches * Self::WHEEL_STEP).clamp(min, max)
    }
}

/// The signed notch count a wheel event is worth, up-positive.
///
/// A line delta already counts notches. A pixel delta — touchpads, and the
/// high-resolution wheels that report one — is divided by a nominal notch
/// height so both devices scrub at the same rate; without it a touchpad flick
/// crosses a whole channel in one gesture. Scrollback has its own conversion
/// (it divides by the pane's real cell height, because there the unit is a row
/// of text); this one is for the size channels, whose unit is a detent.
pub fn wheel_notches(delta: gpui::ScrollDelta) -> f32 {
    /// A wheel detent is ~20px on the platforms that report pixels.
    const PIXELS_PER_NOTCH: f32 = 20.0;
    match delta {
        gpui::ScrollDelta::Lines(l) => l.y,
        gpui::ScrollDelta::Pixels(p) => f32::from(p.y) / PIXELS_PER_NOTCH,
    }
}

/// Per-scope "monitor controls": real-display grading applied to the pane's
/// final colours (HSLA, at paint time — see `pane::graded`). Each channel is a
/// slider in `0..=1` with **0.5 = neutral**; `brightness`/`contrast`/`colour`/
/// `gamma` grade both text and background, while `text`/`background` are the
/// independent per-channel lightness levels. Rides on [`ThemeChoice`] so it
/// follows the same outer-vs-pane scope and persistence as the theme.
/// A partial `[theme.grade]` table fills any missing channel from
/// [`Grade::default`] (the shipped house grade), not from the neutral
/// identity — so an absent field means "the default for that channel".
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Grade {
    pub brightness: f32,
    pub contrast: f32,
    pub colour: f32,
    pub text: f32,
    pub background: f32,
    /// Default terminal field: zero is black, one matches its chrome. Unset
    /// follows the skin; existing skins keep their original graded field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_colour: Option<f32>,
    pub gamma: f32,
    /// Menu-bar size multiplier (`0.7..1.6`, neutral `1.0`). Scales the outer
    /// bar + tabs + per-pane header chrome, not the terminal grid.
    pub scale: f32,
    /// Terminal text-size multiplier (`0.6..2.0`, neutral `1.0`). Scales the
    /// pane's grid font + cell metrics, so the terminal reflows.
    pub text_size: f32,
    /// Workbench type multiplier (`0.6..2.0`), or `None` for **nobody has split
    /// this pane's two faces yet**.
    ///
    /// `None` is not `1.0`, and the difference is the whole reason this is an
    /// `Option`. The bench used to be drawn at `text_size`, so every pane
    /// already on disk carries a bench sized by that dial and no record of a
    /// bench dial at all; reading the absent field as neutral would shrink
    /// every one of them back to config size the first time this build opened
    /// their session. Unset therefore means "follow `text_size`", which is what
    /// [`Grade::bench_gauge`] resolves and the only accessor anything should
    /// read. Turning the dial writes `Some`, and from then on the two faces are
    /// independent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bench_size: Option<f32>,
    /// Barrel-warp amount (`0..=WARP_MAX`, `0` = flat). The renderer bends THIS
    /// pane's tube by it, so warp is per-pane (override else inherited outer) —
    /// not the old global dial that curved every pane at once.
    pub warp: f32,
    /// Glass-glare strength (`0..=1`, `0` = clear glass), or `None` for **the
    /// theme's own glare**.
    ///
    /// `None` is not `0`. Glare is authored per theme — `hacker` shines at
    /// 0.42, most themes not at all — and every grade written
    /// before this dial existed was showing exactly that. Reading the absent
    /// key as zero would wipe the reflection off every hacker pane the first
    /// time this build opened its session. Turning the GAUGES slider writes
    /// `Some`, and from then on it holds whatever theme the pane wears.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glare: Option<f32>,
    /// Terminal-image glow, 0..1. Unset stays absent on disk and on the API.
    /// Drawing defaults to 20% on Standard and 37% on Intrusive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_glow: Option<f32>,
    /// Inactive terminal glow. None preserves an undeclared dial; drawing uses 100%.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_image_glow: Option<f32>,
    /// Fraction of active text intensity while inactive; default 45% / Intrusive 52%.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_text: Option<f32>,
    /// How light the focused pane's terminal is drawn, [`ACTIVE_BRIGHTNESS_MIN`]
    /// `..=` [`ACTIVE_BRIGHTNESS_MAX`]. None draws it exactly as it always was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_brightness: Option<f32>,
    /// How much light an inactive pane keeps under its veil, 0..1. None draws
    /// [`INACTIVE_BRIGHTNESS`], the dimming panes have always had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_brightness: Option<f32>,
    /// How soft an inactive pane's terminal is, 0..1: none at 0, a little past
    /// the popups' frosted backdrop at 1. None is crystal clear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_blur: Option<f32>,
    /// How solid the focused pane's field is, 0..1. None is solid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_opacity: Option<f32>,
    /// How solid an unfocused pane's field is, 0..1. None is solid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_opacity: Option<f32>,
    /// Legacy unified timing. New optional dials override each trail independently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub afterglow_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_linger_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_cursor_linger_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_cursor_linger_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_off_cursor_linger_ms: Option<f32>,
    /// The cursor's afterimage, or `None` for **nobody has turned it on** —
    /// which draws nothing. See [`CursorTrail`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_trail: Option<CursorTrail>,

    /// CRT tracking-band dials `[intensity, speed, size]` in `0..1`, or `None` to
    /// use whatever the resolved theme authored. Per-pane via the grade group.
    pub tracking: Option<[f32; 3]>,
    /// Star-Wars text-crawl toggle. On ⇒ this pane's grid renders in the crawl
    /// font and the renderer perspective-warps the tube. Per-pane via the grade
    /// group (like `warp`/`tracking`). Omitted from TOML when off.
    #[serde(default, skip_serializing_if = "is_false")]
    pub crawl: bool,
    /// Crawl convergence angle in degrees (`2..=59`, neutral 12).
    pub crawl_angle: f32,
    /// Crawl depth = text-height ratio bottom:top (`0.05..=15`, neutral 2.5).
    pub crawl_depth: f32,
    /// The CRT master switch. Off ⇒ a flat, clean screen: no warp, roll bar,
    /// scanlines, vignette, bloom, flicker, jiggle, glare or bezel, and no
    /// power-on flash — see [`flatten_tube`]. Letter glow and text afterglow
    /// have their own dials and also work on flat panes. The glass dials stay set, so
    /// switching it back on restores exactly the tube they describe.
    ///
    /// An ABSENT key reads as on. Every grade written before this switch
    /// existed was running the CRT, so a missing `crt` is a fact about that
    /// file ("this person had the tube"), not an unanswered question. Only an
    /// explicit `crt = false` is off, which is what a fresh install writes
    /// ([`house_outer`]) and what the GAUGES toggle writes.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub crt: bool,
    /// Border phosphor (`0..=PHOSPHOR_MAX`, `1.0` = the house look): the gain on
    /// every halo a lit border casts, applied through [`phosphor`]. A grade
    /// written before this dial existed has no key and fills from
    /// [`Grade::default`], which is `1.0` — exactly the glow it was drawn with.
    pub phosphor: f32,
    /// The floating document's brightness, 0..1. None draws it as it was drawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_brightness: Option<f32>,
    /// The floating document's contrast, 0..1. None draws it as it was drawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_contrast: Option<f32>,
    /// How much terminal shows through the floating document. None is solid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_clear: Option<f32>,
    /// The floating document's own halo gain. None is not zero: it follows
    /// [`Grade::phosphor`] with every other lit border.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_glow: Option<f32>,
}

/// Resolved drawing timings. Stored settings remain optional in [`Grade`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextLinger {
    pub cursor_ms: f32,
    pub off_cursor_ms: f32,
}

impl TextLinger {
    pub const CURSOR_MAX_MS: f32 = 220.0;
    pub const OFF_CURSOR_MAX_MS: f32 = 650.0;
}

/// The cursor's phosphor afterimage: where the block was keeps a little light
/// for a moment after it moves on, the way the text linger keeps an erased
/// word. Paint only — the terminal's cursor, its input and its timing are
/// never touched; the old position is read off the frame that was drawn.
///
/// The switch and the dials are separate, so turning it off keeps the tuning.
/// A grade with no `cursor_trail` has never had it turned on and draws nothing,
/// which is how a pane already on disk reads.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CursorTrail {
    pub on: bool,
    /// How long an afterimage takes to go dark, `0..=MAX_MS`.
    pub ms: f32,
    /// Its light at birth, as a fraction of the cursor's own, `0..=1`.
    pub intensity: f32,
    pub style: CursorTrailStyle,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CursorTrailStyle {
    /// One fading block where the cursor last stood.
    #[default]
    Afterimage,
    /// Along a row, every cell the cursor crossed fades in turn, the far end
    /// first — a smear behind it. A jump to another row leaves an afterimage.
    Streak,
}

impl CursorTrail {
    pub const MAX_MS: f32 = 600.0;
    /// Every row of a streak is capped here, so a jump across a wide pane
    /// never lays a bar of light across the whole line.
    pub const STREAK_MAX_CELLS: usize = 24;

    /// What the switch turns on when nothing was ever set: short and faint,
    /// because a cursor that drags a bright tail is a distraction.
    pub const fn first() -> Self {
        Self {
            on: true,
            ms: 160.0,
            intensity: 0.4,
            style: CursorTrailStyle::Afterimage,
        }
    }

    /// The afterimage's lifetime when it should be drawn at all.
    pub fn lifetime(self) -> Option<std::time::Duration> {
        let ms = self.ms.clamp(0.0, Self::MAX_MS);
        (self.on && ms.is_finite() && ms >= 1.0 && self.intensity > 0.0)
            .then(|| std::time::Duration::from_secs_f32(ms / 1000.0))
    }
}

impl Default for CursorTrail {
    fn default() -> Self {
        Self::first()
    }
}

/// One addressable channel of a [`Grade`] — every dial a pane can own, the two
/// non-slider ones (`Crawl`, `Tracking`) included. [`GradeKey`] is the subset the
/// OSD draws as a slider row; this is the FULL set, because provenance is tracked
/// per channel and a pane must be able to own a crawl toggle or a tracking dial
/// exactly the way it owns a brightness.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum GradeChannel {
    Brightness,
    Contrast,
    Colour,
    Text,
    Background,
    FieldColour,
    Gamma,
    Scale,
    TextSize,
    BenchSize,
    Warp,
    Glare,
    /// Light emitted by the terminal image, independently of border halos.
    ImageGlow,
    InactiveImageGlow,
    InactiveText,
    ActiveBrightness,
    InactiveBrightness,
    InactiveBlur,
    ActiveOpacity,
    InactiveOpacity,
    AfterglowMs,
    CursorLingerMs,
    OffCursorLingerMs,
    InactiveCursorLingerMs,
    InactiveOffCursorLingerMs,
    CursorTrail,
    CrawlAngle,
    CrawlDepth,
    Crawl,
    Tracking,
    Crt,
    Phosphor,
    DocBrightness,
    DocContrast,
    DocClear,
    DocGlow,
}

impl GradeChannel {
    /// Every channel in bit order. This is the wire order too, so a serialized
    /// pin list reads the same way every time. Safe to insert into: a pin list
    /// travels as channel NAMES, never as the bitmask, so the discriminants are
    /// an in-memory detail and a new dial can sit beside its sibling.
    ///
    /// Sixty-four is the most the bitmask holds — [`GradePins`] is a `u64`,
    /// widened from `u32` when the floating document's dials took it past
    /// thirty-two.
    pub const ALL: [GradeChannel; 36] = [
        Self::Brightness,
        Self::Contrast,
        Self::Colour,
        Self::Text,
        Self::Background,
        Self::FieldColour,
        Self::Gamma,
        Self::Scale,
        Self::TextSize,
        Self::BenchSize,
        Self::Warp,
        Self::Glare,
        Self::ImageGlow,
        Self::InactiveImageGlow,
        Self::InactiveText,
        Self::ActiveBrightness,
        Self::InactiveBrightness,
        Self::InactiveBlur,
        Self::ActiveOpacity,
        Self::InactiveOpacity,
        Self::AfterglowMs,
        Self::CursorLingerMs,
        Self::OffCursorLingerMs,
        Self::InactiveCursorLingerMs,
        Self::InactiveOffCursorLingerMs,
        Self::CursorTrail,
        Self::CrawlAngle,
        Self::CrawlDepth,
        Self::Crawl,
        Self::Tracking,
        Self::Crt,
        Self::Phosphor,
        Self::DocBrightness,
        Self::DocContrast,
        Self::DocClear,
        Self::DocGlow,
    ];

    /// The wire name. STABLE — it is written into state files, so renaming one
    /// silently unpins that channel on every existing pane.
    pub fn name(self) -> &'static str {
        match self {
            Self::Brightness => "brightness",
            Self::Contrast => "contrast",
            Self::Colour => "colour",
            Self::Text => "text",
            Self::Background => "background",
            Self::FieldColour => "field_colour",
            Self::Gamma => "gamma",
            Self::Scale => "scale",
            Self::TextSize => "text_size",
            Self::BenchSize => "bench_size",
            Self::Warp => "warp",
            Self::Glare => "glare",
            Self::ImageGlow => "image_glow",
            Self::AfterglowMs => "afterglow_ms",
            Self::CursorLingerMs => "cursor_linger_ms",
            Self::OffCursorLingerMs => "off_cursor_linger_ms",
            Self::InactiveCursorLingerMs => "inactive_cursor_linger_ms",
            Self::InactiveOffCursorLingerMs => "inactive_off_cursor_linger_ms",
            Self::CursorTrail => "cursor_trail",

            Self::InactiveText => "inactive_text",
            Self::InactiveBrightness => "inactive_brightness",
            Self::ActiveBrightness => "active_brightness",
            Self::InactiveBlur => "inactive_blur",
            Self::ActiveOpacity => "active_opacity",
            Self::InactiveOpacity => "inactive_opacity",
            Self::InactiveImageGlow => "inactive_image_glow",
            Self::CrawlAngle => "crawl_angle",
            Self::CrawlDepth => "crawl_depth",
            Self::Crawl => "crawl",
            Self::Tracking => "tracking",
            Self::Crt => "crt",
            Self::Phosphor => "phosphor",
            Self::DocBrightness => "doc_brightness",
            Self::DocContrast => "doc_contrast",
            Self::DocClear => "doc_clear",
            Self::DocGlow => "doc_glow",
        }
    }

    /// Parse a wire name. An unknown name reads as "no such channel" and is
    /// dropped rather than failing the whole state file — a pin list written by
    /// a newer build must not brick an older one's session.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }

    const fn bit(self) -> u64 {
        1 << (self as u64)
    }

    /// True when `a` and `b` carry the same value for this channel.
    fn same(self, a: &Grade, b: &Grade) -> bool {
        const EPS: f32 = 1e-4;
        let close = |x: f32, y: f32| (x - y).abs() < EPS;
        match self {
            Self::Brightness => close(a.brightness, b.brightness),
            Self::Contrast => close(a.contrast, b.contrast),
            Self::Colour => close(a.colour, b.colour),
            Self::Text => close(a.text, b.text),
            Self::Background => close(a.background, b.background),
            Self::FieldColour => match (a.field_colour, b.field_colour) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::Gamma => close(a.gamma, b.gamma),
            Self::Scale => close(a.scale, b.scale),
            Self::TextSize => close(a.text_size, b.text_size),
            // Option equality, not resolved equality: unset and "set to
            // exactly what unset resolves to" are different states of this
            // pane, and collapsing them here would let a pin quietly go
            // missing the moment somebody dialled the bench to match.
            Self::BenchSize => match (a.bench_size, b.bench_size) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::Warp => close(a.warp, b.warp),
            // Unset and explicitly off remain distinct choices.
            Self::InactiveImageGlow => match (a.inactive_image_glow, b.inactive_image_glow) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::InactiveText => match (a.inactive_text, b.inactive_text) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::ActiveBrightness => match (a.active_brightness, b.active_brightness) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::InactiveBrightness => match (a.inactive_brightness, b.inactive_brightness) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::DocBrightness => match (a.doc_brightness, b.doc_brightness) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::DocContrast => match (a.doc_contrast, b.doc_contrast) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::DocClear => match (a.doc_clear, b.doc_clear) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::DocGlow => match (a.doc_glow, b.doc_glow) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::InactiveBlur => match (a.inactive_blur, b.inactive_blur) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::ActiveOpacity => match (a.active_opacity, b.active_opacity) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::InactiveOpacity => match (a.inactive_opacity, b.inactive_opacity) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::AfterglowMs => match (a.afterglow_ms, b.afterglow_ms) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::CursorLingerMs => match (a.cursor_linger_ms, b.cursor_linger_ms) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::OffCursorLingerMs => match (a.off_cursor_linger_ms, b.off_cursor_linger_ms) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::InactiveCursorLingerMs => {
                match (a.inactive_cursor_linger_ms, b.inactive_cursor_linger_ms) {
                    (None, None) => true,
                    (Some(x), Some(y)) => close(x, y),
                    _ => false,
                }
            }
            Self::InactiveOffCursorLingerMs => match (
                a.inactive_off_cursor_linger_ms,
                b.inactive_off_cursor_linger_ms,
            ) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },

            Self::ImageGlow => match (a.image_glow, b.image_glow) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::Glare => match (a.glare, b.glare) {
                (None, None) => true,
                (Some(x), Some(y)) => close(x, y),
                _ => false,
            },
            Self::CrawlAngle => close(a.crawl_angle, b.crawl_angle),
            Self::CrawlDepth => close(a.crawl_depth, b.crawl_depth),
            Self::Crawl => a.crawl == b.crawl,
            Self::Crt => a.crt == b.crt,
            Self::Phosphor => close(a.phosphor, b.phosphor),
            Self::CursorTrail => a.cursor_trail == b.cursor_trail,
            Self::Tracking => match (a.tracking, b.tracking) {
                (None, None) => true,
                (Some(x), Some(y)) => x.iter().zip(y.iter()).all(|(p, q)| close(*p, *q)),
                _ => false,
            },
        }
    }

    /// Copy this one channel from `src` into `dst`, leaving the rest alone.
    fn copy(self, dst: &mut Grade, src: &Grade) {
        match self {
            Self::Brightness => dst.brightness = src.brightness,
            Self::Contrast => dst.contrast = src.contrast,
            Self::Colour => dst.colour = src.colour,
            Self::Text => dst.text = src.text,
            Self::Background => dst.background = src.background,
            Self::FieldColour => dst.field_colour = src.field_colour,
            Self::Gamma => dst.gamma = src.gamma,
            Self::Scale => dst.scale = src.scale,
            Self::TextSize => dst.text_size = src.text_size,
            Self::BenchSize => dst.bench_size = src.bench_size,
            Self::Warp => dst.warp = src.warp,
            Self::Glare => dst.glare = src.glare,
            Self::ImageGlow => dst.image_glow = src.image_glow,
            Self::AfterglowMs => dst.afterglow_ms = src.afterglow_ms,
            Self::CursorLingerMs => dst.cursor_linger_ms = src.cursor_linger_ms,
            Self::OffCursorLingerMs => dst.off_cursor_linger_ms = src.off_cursor_linger_ms,
            Self::InactiveCursorLingerMs => {
                dst.inactive_cursor_linger_ms = src.inactive_cursor_linger_ms
            }
            Self::InactiveOffCursorLingerMs => {
                dst.inactive_off_cursor_linger_ms = src.inactive_off_cursor_linger_ms
            }

            Self::InactiveText => dst.inactive_text = src.inactive_text,
            Self::InactiveBrightness => dst.inactive_brightness = src.inactive_brightness,
            Self::ActiveBrightness => dst.active_brightness = src.active_brightness,
            Self::InactiveBlur => dst.inactive_blur = src.inactive_blur,
            Self::ActiveOpacity => dst.active_opacity = src.active_opacity,
            Self::InactiveOpacity => dst.inactive_opacity = src.inactive_opacity,
            Self::InactiveImageGlow => dst.inactive_image_glow = src.inactive_image_glow,
            Self::CrawlAngle => dst.crawl_angle = src.crawl_angle,
            Self::CrawlDepth => dst.crawl_depth = src.crawl_depth,
            Self::Crawl => dst.crawl = src.crawl,
            Self::Tracking => dst.tracking = src.tracking,
            Self::CursorTrail => dst.cursor_trail = src.cursor_trail,
            Self::Crt => dst.crt = src.crt,
            Self::Phosphor => dst.phosphor = src.phosphor,
            Self::DocBrightness => dst.doc_brightness = src.doc_brightness,
            Self::DocContrast => dst.doc_contrast = src.doc_contrast,
            Self::DocClear => dst.doc_clear = src.doc_clear,
            Self::DocGlow => dst.doc_glow = src.doc_glow,
        }
    }
}

impl From<GradeKey> for GradeChannel {
    fn from(k: GradeKey) -> Self {
        match k {
            GradeKey::Brightness => Self::Brightness,
            GradeKey::Contrast => Self::Contrast,
            GradeKey::Colour => Self::Colour,
            GradeKey::Text => Self::Text,
            GradeKey::Background => Self::Background,
            GradeKey::FieldColour => Self::FieldColour,
            GradeKey::Gamma => Self::Gamma,
            GradeKey::Scale => Self::Scale,
            GradeKey::TextSize => Self::TextSize,
            GradeKey::BenchSize => Self::BenchSize,
            GradeKey::Warp => Self::Warp,
            GradeKey::Glare => Self::Glare,
            GradeKey::ImageGlow => Self::ImageGlow,
            GradeKey::AfterglowMs => Self::AfterglowMs,
            GradeKey::CursorLingerMs => Self::CursorLingerMs,
            GradeKey::OffCursorLingerMs => Self::OffCursorLingerMs,
            GradeKey::InactiveCursorLingerMs => Self::InactiveCursorLingerMs,
            GradeKey::InactiveOffCursorLingerMs => Self::InactiveOffCursorLingerMs,

            GradeKey::InactiveText => Self::InactiveText,
            GradeKey::InactiveBrightness => Self::InactiveBrightness,
            GradeKey::ActiveBrightness => Self::ActiveBrightness,
            GradeKey::InactiveBlur => Self::InactiveBlur,
            GradeKey::ActiveOpacity => Self::ActiveOpacity,
            GradeKey::InactiveOpacity => Self::InactiveOpacity,
            GradeKey::InactiveImageGlow => Self::InactiveImageGlow,
            GradeKey::CrawlAngle => Self::CrawlAngle,
            GradeKey::CrawlDepth => Self::CrawlDepth,
            GradeKey::Phosphor => Self::Phosphor,
            GradeKey::DocBrightness => Self::DocBrightness,
            GradeKey::DocContrast => Self::DocContrast,
            GradeKey::DocClear => Self::DocClear,
            GradeKey::DocGlow => Self::DocGlow,
        }
    }
}

/// The set of grade channels a pane OWNS — the provenance record behind
/// "`outer` is the default, and a pane's own value sticks only where something
/// explicitly set that value at that pane".
///
/// A channel lands in here when a human moves its OSD slider or an agent names
/// it in an MCP `set_pane_config` patch. It never lands here by construction: a
/// fresh pane, a split, a restored layout all start empty and therefore track
/// the outer scope live, so changing outer moves every pane nobody has dressed.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct GradePins(u64);

impl GradePins {
    /// Own nothing — follow outer for every channel. A fresh pane's state.
    pub const NONE: Self = Self(0);

    /// Own everything — the pane is fully detached from outer. What the old
    /// group-level `inherit_grade = false` meant, and what "reset" and an
    /// explicit un-follow still produce.
    pub fn all() -> Self {
        let mut out = Self::NONE;
        for c in GradeChannel::ALL {
            out.insert(c);
        }
        out
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// `skip_serializing_if` shim — serde hands a reference.
    pub fn is_none(pins: &Self) -> bool {
        pins.is_empty()
    }

    pub fn has(self, c: GradeChannel) -> bool {
        self.0 & c.bit() != 0
    }

    pub fn insert(&mut self, c: GradeChannel) {
        self.0 |= c.bit();
        // A saved unified timing pin owned both trails in both focus states.
        if c == GradeChannel::AfterglowMs {
            self.0 |= GradeChannel::CursorLingerMs.bit();
            self.0 |= GradeChannel::OffCursorLingerMs.bit();
            self.0 |= GradeChannel::InactiveCursorLingerMs.bit();
            self.0 |= GradeChannel::InactiveOffCursorLingerMs.bit();
        }
    }

    pub fn extend(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Channels in BOTH sets.
    pub fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub fn iter(self) -> impl Iterator<Item = GradeChannel> {
        GradeChannel::ALL.into_iter().filter(move |c| self.has(*c))
    }

    /// The main gauges' channels — what [`Grade::reset_gauges`] clears, and so
    /// what a pane's RESET pins. Read off [`Grade::CHANNELS`] rather than listed
    /// again, so moving a slider into or out of the open list moves it here too.
    pub fn main_gauges() -> Self {
        let mut out = Self::NONE;
        for (k, _) in Grade::CHANNELS {
            out.insert(k.into());
        }
        // Reset also owns the hidden legacy fallback it clears.
        out.insert(GradeChannel::AfterglowMs);
        out
    }

    /// One dial's ownership. The legacy timing dial owns all four newer timings.
    pub fn only(c: GradeChannel) -> Self {
        let mut out = Self::NONE;
        out.insert(c);
        out
    }

    /// The channels where `own` differs from `base`. This is the migration
    /// oracle: an old state file pinned all thirteen channels whether or not a
    /// human ever touched them, and a channel that already equals outer is
    /// provably not a deliberate divergence, so only the differences survive.
    pub fn differing(own: &Grade, base: &Grade) -> Self {
        let mut out = Self::NONE;
        for c in GradeChannel::ALL {
            if !c.same(own, base) {
                out.insert(c);
            }
        }
        out
    }

    /// Resolve a pane: start from `base` (the outer grade) and overlay only the
    /// channels this pane owns from `own`.
    pub fn merge(self, base: Grade, own: Grade) -> Grade {
        if self.is_empty() {
            return base;
        }
        let mut out = base;
        for c in self.iter() {
            c.copy(&mut out, &own);
        }
        out
    }
}

impl Serialize for GradePins {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let names: Vec<&str> = self.iter().map(GradeChannel::name).collect();
        names.serialize(s)
    }
}

impl<'de> Deserialize<'de> for GradePins {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let names = Vec::<String>::deserialize(d)?;
        let mut out = Self::NONE;
        for n in names {
            if let Some(c) = GradeChannel::parse(&n) {
                out.insert(c);
            }
        }
        Ok(out)
    }
}

impl Default for Grade {
    /// The shipped "house" grade — Parker's personal monitor look, baked in as
    /// the default for every fresh pane/window (see the breakout DISPLAY tray).
    /// Channels are `0..1` with `0.5` = no-op; these sit deliberately off-neutral.
    /// The *identity* (no grading) is [`Grade::neutral`], which is what `reset`
    /// returns to.
    fn default() -> Self {
        Self {
            // Compatibility defaults for omitted fields in existing grades.
            // New windows use house_outer's approved picture values instead.
            brightness: 0.16,
            contrast: 0.45,
            colour: 0.69,
            text: 0.66,
            background: 0.43,
            field_colour: None,
            gamma: 0.5,
            scale: 0.99,
            text_size: 1.0,
            bench_size: None,
            warp: WARP_DEFAULT, // the house near-fishbowl bend
            image_glow: None,
            inactive_image_glow: None,
            inactive_text: None,
            active_brightness: None,
            inactive_brightness: None,
            inactive_blur: None,
            active_opacity: None,
            inactive_opacity: None,
            doc_brightness: None,
            doc_contrast: None,
            doc_clear: None,
            doc_glow: None,
            afterglow_ms: None,
            cursor_linger_ms: None,
            off_cursor_linger_ms: None,
            inactive_cursor_linger_ms: None,
            inactive_off_cursor_linger_ms: None,
            glare: None,    // defer to the theme's authored glass
            tracking: None, // defer to the theme's authored roll bar
            cursor_trail: None,
            crawl: false, // crawl mode off until toggled
            crawl_angle: CRAWL_ANGLE_DEFAULT,
            crawl_depth: CRAWL_DEPTH_DEFAULT,
            // What a grade with no `crt` key has always meant. The fresh
            // install's flat screen is [`house_outer`]'s to say, not this.
            crt: true,
            // The glow every border had before the gauge existed.
            phosphor: 1.0,
        }
    }
}

impl Grade {
    /// Picker order: (channel, label) for the OSD slider rows. Terminal text
    /// size leads — it's the control people reach for most.
    ///
    /// These are the MAIN gauges, the ones the tray shows open. Warp and the
    /// roll bar live in the collapsed CRT section and the crawl knobs in their
    /// own, so this list is also exactly what `reset` clears — see
    /// [`Grade::reset_gauges`].
    pub const CHANNELS: [(GradeKey, &'static str); 27] = [
        (GradeKey::TextSize, "text size"),
        (GradeKey::BenchSize, "bench size"),
        (GradeKey::Brightness, "brightness"),
        (GradeKey::Contrast, "contrast"),
        (GradeKey::Colour, "colour"),
        (GradeKey::Text, "text"),
        (GradeKey::Background, "background"),
        (GradeKey::FieldColour, "field colour"),
        (GradeKey::Gamma, "gamma"),
        (GradeKey::Scale, "menu bar"),
        (GradeKey::Phosphor, "phosphor"),
        (GradeKey::ImageGlow, "letter glow"),
        (GradeKey::InactiveImageGlow, "inactive letter glow"),
        (GradeKey::InactiveText, "inactive text"),
        (GradeKey::ActiveBrightness, "active brightness"),
        (GradeKey::InactiveBrightness, "inactive brightness"),
        (GradeKey::InactiveBlur, "inactive blur"),
        (GradeKey::ActiveOpacity, "active opacity"),
        (GradeKey::InactiveOpacity, "inactive opacity"),
        (GradeKey::CursorLingerMs, "cursor linger"),
        (GradeKey::OffCursorLingerMs, "off-cursor linger"),
        (GradeKey::InactiveCursorLingerMs, "inactive cursor linger"),
        (
            GradeKey::InactiveOffCursorLingerMs,
            "inactive off-cursor linger",
        ),
        (GradeKey::DocBrightness, "document brightness"),
        (GradeKey::DocContrast, "document contrast"),
        (GradeKey::DocClear, "document see-through"),
        (GradeKey::DocGlow, "document glow"),
    ];

    /// This grade with its MAIN gauges ([`Self::CHANNELS`]) back at neutral and
    /// everything else kept: the CRT switch, warp and roll, and the crawl.
    ///
    /// Those sit in their own collapsed sections, and they hold the tube somebody
    /// tuned for the day they switch it on. A reset pressed to undo a brightness
    /// drag has no business flattening that as well.
    pub fn reset_gauges(self) -> Self {
        let n = Self::neutral();
        Self {
            brightness: n.brightness,
            contrast: n.contrast,
            colour: n.colour,
            text: n.text,
            background: n.background,
            field_colour: n.field_colour,
            gamma: n.gamma,
            scale: n.scale,
            text_size: n.text_size,
            bench_size: n.bench_size,
            phosphor: n.phosphor,
            image_glow: n.image_glow,
            inactive_image_glow: n.inactive_image_glow,
            inactive_text: n.inactive_text,
            active_brightness: n.active_brightness,
            inactive_brightness: n.inactive_brightness,
            inactive_blur: n.inactive_blur,
            active_opacity: n.active_opacity,
            inactive_opacity: n.inactive_opacity,
            doc_brightness: n.doc_brightness,
            doc_contrast: n.doc_contrast,
            doc_clear: n.doc_clear,
            doc_glow: n.doc_glow,
            afterglow_ms: n.afterglow_ms,
            cursor_linger_ms: n.cursor_linger_ms,
            off_cursor_linger_ms: n.off_cursor_linger_ms,
            inactive_cursor_linger_ms: n.inactive_cursor_linger_ms,
            inactive_off_cursor_linger_ms: n.inactive_off_cursor_linger_ms,

            ..self
        }
    }

    /// The identity grade: every channel at its no-op (`0.5`, scale `1.0`), i.e.
    /// no monitor grading at all. This is what `reset` returns to — distinct
    /// from [`Grade::default`], the off-neutral house look a fresh scope starts at.
    pub fn neutral() -> Self {
        Self {
            brightness: 0.5,
            contrast: 0.5,
            colour: 0.5,
            text: 0.5,
            background: 0.5,
            field_colour: None,
            gamma: 0.5,
            scale: 1.0,
            text_size: 1.0,
            // Reset is an explicit "I want nothing here", and what the
            // bench wants when nothing is asked of it is to follow the
            // grid — so reset restores the unset state rather than
            // pinning a 1.0 that would outlive the next text-size change.
            bench_size: None,
            warp: 0.0, // reset = dead flat
            image_glow: None,
            inactive_image_glow: None,
            inactive_text: None,
            active_brightness: None,
            inactive_brightness: None,
            inactive_blur: None,
            active_opacity: None,
            inactive_opacity: None,
            doc_brightness: None,
            doc_contrast: None,
            doc_clear: None,
            doc_glow: None,
            afterglow_ms: None,
            cursor_linger_ms: None,
            off_cursor_linger_ms: None,
            inactive_cursor_linger_ms: None,
            inactive_off_cursor_linger_ms: None,
            glare: None,    // reset = defer to the theme's glass
            tracking: None, // reset = defer to the theme's roll bar
            cursor_trail: None,
            crawl: false, // reset = crawl off
            crawl_angle: CRAWL_ANGLE_DEFAULT,
            crawl_depth: CRAWL_DEPTH_DEFAULT,
            // Not a grade: the tube is on, as every grade before the switch
            // was. With warp at 0 that is still the theme's own scanlines,
            // exactly what this identity resolved to before `crt` existed.
            crt: true,
            // Reset puts the borders back to the house glow, which is what
            // `1.0` means — not to none, which is a choice somebody makes.
            phosphor: 1.0,
        }
    }

    /// True when every channel sits at neutral — the grade is the identity and
    /// takes `resolve`'s fast path. NB: `warp`/`tracking`/`phosphor` are NOT paint
    /// grades, so they're deliberately excluded — a curved-but-ungraded pane
    /// still fast-paths, and so does one whose borders glow more than the house.
    pub fn is_neutral(&self) -> bool {
        const EPS: f32 = 1e-3;
        [
            self.brightness,
            self.contrast,
            self.colour,
            self.text,
            self.background,
            self.gamma,
        ]
        .iter()
        .all(|v| (v - 0.5).abs() < EPS)
            && (self.scale - 1.0).abs() < EPS
            && (self.text_size - 1.0).abs() < EPS
            && (self.bench_gauge() - 1.0).abs() < EPS
    }

    /// True when the six PAINT channels sit at neutral, whatever the rest of
    /// the grade is doing.
    ///
    /// Not the same question as [`Self::is_neutral`], which also asks about
    /// `scale` and `text_size` — sensible for the paint loop, which wants one
    /// cheap "can I skip all of this", and wrong for anything reasoning about
    /// COLOUR alone. A pane with a text-size gauge on it and no colour grade
    /// answers `false` to `is_neutral` and `true` here, and the difference is
    /// load-bearing: it is what lets `pane::graded_palette` mark its work as
    /// spent and short-circuit a second pass exactly, rather than re-running an
    /// identity that drifts by an ULP each time.
    pub fn colour_is_neutral(&self) -> bool {
        const EPS: f32 = 1e-3;
        [
            self.brightness,
            self.contrast,
            self.colour,
            self.text,
            self.background,
            self.gamma,
        ]
        .iter()
        .all(|v| (v - 0.5).abs() < EPS)
    }

    /// True when this grade equals the shipped [`Grade::default`]. Used as the
    /// `skip_serializing_if` for a scope's grade: omit it only when it matches
    /// the compiled default (which reload reconstructs), so a user grade that
    /// happens to be *neutral* still round-trips instead of springing back to
    /// the house default.
    pub fn is_default(&self) -> bool {
        const EPS: f32 = 1e-3;
        let d = Grade::default();
        (self.brightness - d.brightness).abs() < EPS
            && (self.contrast - d.contrast).abs() < EPS
            && (self.colour - d.colour).abs() < EPS
            && (self.text - d.text).abs() < EPS
            && (self.background - d.background).abs() < EPS
            && (self.gamma - d.gamma).abs() < EPS
            && (self.scale - d.scale).abs() < EPS
            && (self.text_size - d.text_size).abs() < EPS
            && self.bench_size == d.bench_size
            && (self.warp - d.warp).abs() < EPS
            && self.image_glow == d.image_glow
            && self.inactive_image_glow == d.inactive_image_glow
            && self.inactive_text == d.inactive_text
            && self.inactive_brightness == d.inactive_brightness
            && self.active_brightness == d.active_brightness
            && self.inactive_blur == d.inactive_blur
            && self.active_opacity == d.active_opacity
            && self.inactive_opacity == d.inactive_opacity
            && self.doc_brightness == d.doc_brightness
            && self.doc_contrast == d.doc_contrast
            && self.doc_clear == d.doc_clear
            && self.doc_glow == d.doc_glow
            && self.afterglow_ms == d.afterglow_ms
            && self.cursor_linger_ms == d.cursor_linger_ms
            && self.off_cursor_linger_ms == d.off_cursor_linger_ms
            && self.inactive_cursor_linger_ms == d.inactive_cursor_linger_ms
            && self.inactive_off_cursor_linger_ms == d.inactive_off_cursor_linger_ms
            && self.glare == d.glare
            && self.tracking == d.tracking
            && self.cursor_trail == d.cursor_trail
            && self.crawl == d.crawl
            && (self.crawl_angle - d.crawl_angle).abs() < EPS
            && (self.crawl_depth - d.crawl_depth).abs() < EPS
            && self.crt == d.crt
            && (self.phosphor - d.phosphor).abs() < EPS
    }

    /// The multiplier the WORKBENCH face's type ramp is drawn at.
    ///
    /// The only place [`Self::bench_size`]'s unset state is allowed to collapse,
    /// and it collapses onto `text_size` rather than onto neutral: a pane whose
    /// bench dial nobody has turned is a pane whose two faces are still one
    /// size, which is what every session written before the dial existed means
    /// and what a fresh pane should go on meaning. Store the `Option`,
    /// resolve here, and never read the field directly to draw with.
    pub fn bench_gauge(&self) -> f32 {
        self.bench_size.unwrap_or(self.text_size)
    }

    /// Active letter glow. Collapse an undeclared setting only while drawing.
    pub fn image_glow_at_edge(&self, preset: TerminalLightPreset) -> f32 {
        self.image_glow
            .filter(|v| v.is_finite())
            .unwrap_or_else(|| preset.active_glow())
            .clamp(0.0, 1.0)
    }

    pub fn inactive_image_glow_at_edge(&self) -> f32 {
        self.inactive_image_glow
            .filter(|v| v.is_finite())
            .unwrap_or(1.0)
            .clamp(0.0, 1.0)
    }

    pub fn letter_glow_for_focus(&self, focused: bool, preset: TerminalLightPreset) -> f32 {
        let active = self.image_glow_at_edge(preset);
        if focused {
            active
        } else {
            let inactive = self.inactive_image_glow_at_edge();
            inactive + (active - inactive) * self.inactive_lift()
        }
    }

    /// The gain the focused pane's terminal is drawn at: 1 is as it always
    /// was, [`ACTIVE_BRIGHTNESS_MIN`] the dimmest, [`ACTIVE_BRIGHTNESS_MAX`]
    /// the brightest.
    pub fn active_brightness_at_edge(&self) -> f32 {
        self.active_brightness
            .filter(|v| v.is_finite())
            .unwrap_or(1.0)
            .clamp(ACTIVE_BRIGHTNESS_MIN, ACTIVE_BRIGHTNESS_MAX)
    }

    /// The light an inactive pane keeps: 1 is no veil, 0 the darkest one.
    pub fn inactive_brightness_at_edge(&self) -> f32 {
        self.inactive_brightness
            .filter(|v| v.is_finite())
            .unwrap_or(INACTIVE_BRIGHTNESS)
            .clamp(0.0, 1.0)
    }

    /// The floating document's brightness gauge, 0..1 with 0.5 as drawn.
    pub fn doc_brightness_at_edge(&self) -> f32 {
        self.doc_brightness
            .filter(|v| v.is_finite())
            .unwrap_or(0.5)
            .clamp(0.0, 1.0)
    }

    /// The floating document's contrast gauge, 0..1 with 0.5 as drawn.
    pub fn doc_contrast_at_edge(&self) -> f32 {
        self.doc_contrast
            .filter(|v| v.is_finite())
            .unwrap_or(0.5)
            .clamp(0.0, 1.0)
    }

    /// How much terminal shows through the floating document.
    pub fn doc_clear_at_edge(&self) -> f32 {
        self.doc_clear
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
            .clamp(0.0, DOC_CLEAR_MAX)
    }

    /// The gain on the floating document's halo: its own dial, else the
    /// phosphor gauge every lit border follows.
    pub fn doc_glow_at_edge(&self) -> f32 {
        self.doc_glow
            .filter(|v| v.is_finite())
            .unwrap_or(self.phosphor)
            .clamp(0.0, PHOSPHOR_MAX)
    }

    /// What the renderer multiplies the floating document by, as
    /// `(brightness, contrast)` gains around `1.0`, the same `÷0.5` the cell
    /// grade spans. `None` at neutral, so an undressed document never turns the
    /// post-process pass on.
    pub fn doc_grade(&self) -> Option<(f32, f32)> {
        let gain = (
            (self.doc_brightness_at_edge() / 0.5).max(DOC_GAIN_MIN),
            (self.doc_contrast_at_edge() / 0.5).max(DOC_GAIN_MIN),
        );
        ((gain.0 - 1.0).abs() > 0.001 || (gain.1 - 1.0).abs() > 0.001).then_some(gain)
    }

    /// How soft an inactive pane's terminal is, 0..1.
    pub fn inactive_blur_at_edge(&self) -> f32 {
        self.inactive_blur
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
            .clamp(0.0, 1.0)
    }

    pub fn inactive_text_at_edge(&self, preset: TerminalLightPreset) -> f32 {
        self.inactive_text
            .filter(|v| v.is_finite())
            .unwrap_or_else(|| preset.inactive_text())
            .clamp(0.0, 1.0)
    }

    /// How solid a pane's field is drawn, focused or not, 0..1.
    pub fn opacity_for_focus(&self, focused: bool) -> f32 {
        let dial = if focused {
            self.active_opacity
        } else {
            self.inactive_opacity
        };
        dial.filter(|v| v.is_finite())
            .unwrap_or(1.0)
            .clamp(0.0, 1.0)
    }

    /// Whether either opacity dial lets the desktop through.
    pub fn see_through(&self) -> bool {
        self.opacity_for_focus(true) < 1.0 || self.opacity_for_focus(false) < 1.0
    }

    pub fn text_for_focus(&self, focused: bool, preset: TerminalLightPreset) -> f32 {
        if focused {
            self.text
        } else {
            self.text * self.inactive_text_lit(preset)
        }
    }

    /// How far the inactive brightness gauge has climbed from the shipped 78%
    /// towards the active pane, 0..1. Below that it only lays its veil. Above
    /// it, the inactive text level and letter glow give way to the active
    /// pane's, so full brightness is the active pane. Parker, 2026-11-04: *"max
    /// brightness should be basically the SAME brightness as the ACTIVE pane"*.
    /// The veil alone could not get there, with the text level under it.
    fn inactive_lift(&self) -> f32 {
        let above_shipped = self.inactive_brightness_at_edge() - INACTIVE_BRIGHTNESS;
        (above_shipped / (1.0 - INACTIVE_BRIGHTNESS)).clamp(0.0, 1.0)
    }

    fn inactive_text_lit(&self, preset: TerminalLightPreset) -> f32 {
        let level = self.inactive_text_at_edge(preset);
        level + (1.0 - level) * self.inactive_lift()
    }

    pub fn afterglow_ms_at_edge(&self) -> f32 {
        self.afterglow_ms
            .filter(|v| v.is_finite())
            .unwrap_or(220.0)
            .clamp(0.0, 1200.0)
    }

    /// Independent new dials fall back to the old unified setting only at the
    /// drawing edge. An active slider never becomes an inactive fallback.
    pub fn linger_for_focus(&self, focused: bool) -> TextLinger {
        let legacy = self.afterglow_ms_at_edge();
        let (cursor, off_cursor) = if focused {
            (self.cursor_linger_ms, self.off_cursor_linger_ms)
        } else {
            (
                self.inactive_cursor_linger_ms,
                self.inactive_off_cursor_linger_ms,
            )
        };
        TextLinger {
            cursor_ms: cursor
                .filter(|v| v.is_finite())
                .unwrap_or(legacy)
                .clamp(0.0, TextLinger::CURSOR_MAX_MS),
            off_cursor_ms: off_cursor
                .filter(|v| v.is_finite())
                .unwrap_or(if legacy > 0.0 {
                    TextLinger::OFF_CURSOR_MAX_MS
                } else {
                    0.0
                })
                .clamp(0.0, TextLinger::OFF_CURSOR_MAX_MS),
        }
    }

    /// The glare this grade shines with on a theme that authored `authored`.
    /// An unset dial follows the theme's glass.
    pub fn glare_over(&self, authored: f32) -> f32 {
        self.glare.unwrap_or(authored)
    }

    /// Where channel `k` sits, or `None` for a channel this grade leaves to
    /// the theme or current drawing policy. Glare and image glow retain their
    /// unset states here; their presentation accessors resolve those states.
    pub fn get(&self, k: GradeKey) -> Option<f32> {
        Some(match k {
            GradeKey::Brightness => self.brightness,
            GradeKey::Contrast => self.contrast,
            GradeKey::Colour => self.colour,
            GradeKey::Text => self.text,
            GradeKey::Background => self.background,
            GradeKey::FieldColour => return self.field_colour,
            GradeKey::Gamma => self.gamma,
            GradeKey::Scale => self.scale,
            GradeKey::TextSize => self.text_size,
            GradeKey::BenchSize => self.bench_gauge(),
            GradeKey::Warp => self.warp,
            GradeKey::Glare => return self.glare,
            GradeKey::ImageGlow => return self.image_glow,
            GradeKey::AfterglowMs => return self.afterglow_ms,
            GradeKey::CursorLingerMs => return self.cursor_linger_ms,
            GradeKey::OffCursorLingerMs => return self.off_cursor_linger_ms,
            GradeKey::InactiveCursorLingerMs => return self.inactive_cursor_linger_ms,
            GradeKey::InactiveOffCursorLingerMs => return self.inactive_off_cursor_linger_ms,

            GradeKey::InactiveText => return self.inactive_text,
            GradeKey::InactiveBrightness => return self.inactive_brightness,
            GradeKey::ActiveBrightness => return self.active_brightness,
            GradeKey::InactiveBlur => return self.inactive_blur,
            GradeKey::ActiveOpacity => return self.active_opacity,
            GradeKey::InactiveOpacity => return self.inactive_opacity,
            GradeKey::DocBrightness => return self.doc_brightness,
            GradeKey::DocContrast => return self.doc_contrast,
            GradeKey::DocClear => return self.doc_clear,
            GradeKey::DocGlow => return self.doc_glow,
            GradeKey::InactiveImageGlow => return self.inactive_image_glow,
            GradeKey::CrawlAngle => self.crawl_angle,
            GradeKey::CrawlDepth => self.crawl_depth,
            GradeKey::Phosphor => self.phosphor,
        })
    }

    pub fn set(&mut self, k: GradeKey, v: f32) {
        let (min, max, _) = k.range();
        let v = v.clamp(min, max);
        match k {
            GradeKey::Brightness => self.brightness = v,
            GradeKey::Contrast => self.contrast = v,
            GradeKey::Colour => self.colour = v,
            GradeKey::Text => self.text = v,
            GradeKey::Background => self.background = v,
            GradeKey::FieldColour => {
                if v.is_finite() {
                    self.field_colour = Some(v);
                }
            }
            GradeKey::Gamma => self.gamma = v,
            GradeKey::Scale => self.scale = v,
            GradeKey::TextSize => self.text_size = v,
            GradeKey::BenchSize => self.bench_size = Some(v),
            GradeKey::Warp => self.warp = v,
            GradeKey::Glare => self.glare = Some(v),
            GradeKey::InactiveImageGlow => {
                if v.is_finite() {
                    self.inactive_image_glow = Some(v);
                }
            }
            GradeKey::InactiveText => {
                if v.is_finite() {
                    self.inactive_text = Some(v);
                }
            }
            GradeKey::ActiveBrightness => {
                if v.is_finite() {
                    self.active_brightness = Some(v);
                }
            }
            GradeKey::InactiveBrightness => {
                if v.is_finite() {
                    self.inactive_brightness = Some(v);
                }
            }
            GradeKey::InactiveBlur => {
                if v.is_finite() {
                    self.inactive_blur = Some(v);
                }
            }
            GradeKey::ActiveOpacity => {
                if v.is_finite() {
                    self.active_opacity = Some(v);
                }
            }
            GradeKey::InactiveOpacity => {
                if v.is_finite() {
                    self.inactive_opacity = Some(v);
                }
            }
            GradeKey::DocBrightness => {
                if v.is_finite() {
                    self.doc_brightness = Some(v);
                }
            }
            GradeKey::DocContrast => {
                if v.is_finite() {
                    self.doc_contrast = Some(v);
                }
            }
            GradeKey::DocClear => {
                if v.is_finite() {
                    self.doc_clear = Some(v);
                }
            }
            GradeKey::DocGlow => {
                if v.is_finite() {
                    self.doc_glow = Some(v);
                }
            }
            GradeKey::AfterglowMs => {
                if v.is_finite() {
                    self.afterglow_ms = Some(v);
                    self.cursor_linger_ms = None;
                    self.off_cursor_linger_ms = None;
                    self.inactive_cursor_linger_ms = None;
                    self.inactive_off_cursor_linger_ms = None;
                }
            }
            GradeKey::CursorLingerMs => {
                if v.is_finite() {
                    self.cursor_linger_ms = Some(v);
                }
            }
            GradeKey::OffCursorLingerMs => {
                if v.is_finite() {
                    self.off_cursor_linger_ms = Some(v);
                }
            }
            GradeKey::InactiveCursorLingerMs => {
                if v.is_finite() {
                    self.inactive_cursor_linger_ms = Some(v);
                }
            }
            GradeKey::InactiveOffCursorLingerMs => {
                if v.is_finite() {
                    self.inactive_off_cursor_linger_ms = Some(v);
                }
            }
            GradeKey::ImageGlow => {
                if v.is_finite() {
                    self.image_glow = Some(v);
                }
            }
            GradeKey::CrawlAngle => self.crawl_angle = v,
            GradeKey::CrawlDepth => self.crawl_depth = v,
            GradeKey::Phosphor => self.phosphor = v,
        }
    }
}

// Designs that were offered once and have since been retired, read back as the
// design that replaced them. The first Chalk preview incorrectly registered
// materials as colour designs, so those two go to the house design. Field was
// folded into Tactical for 0.4.0: the two differed only in how much glow and
// bezel they drew, and the colours they once carried now come from the palette.
// Tactical itself was retired on 2026-10-25 ("Remove the tactical design") and
// reads back as Hacker, the other design that ships with the tube on; its OPS
// trim was only ever a skin preference, and the skin is now the window's own.
// Keep saved palette/grade fields while retiring the picker entries; without
// this an unknown id resolves to the custom file, which nobody chose.
fn read_design_id<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let id = String::deserialize(d)?;
    Ok(match id.as_str() {
        "chalk-flower" | "chalk-night" => "hacker".into(),
        "field-command" | "tactical-overdrive" => "hacker".into(),
        // Quiet was folded into Clean on 2026-10-21 ("CLEAN BULLDOZES QUIET!"):
        // under any palette its light colours never showed, and every dial it
        // owned was already zero.
        "quiet-command" | "quiet" => CLEAN.into(),
        _ => id,
    })
}

/// One scope's appearance pick: a theme id plus an optional seed-colour
/// override ("#rrggbb"). Panes carry `Option<ThemeChoice>`; None = follow outer.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeChoice {
    #[serde(deserialize_with = "read_design_id")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    #[serde(default, skip_serializing_if = "ColorMode::is_default")]
    pub color: ColorMode,
    /// IDE-style token highlighting, an axis orthogonal to `color`: it only
    /// recolours cells the program left at default fg, so app ANSI colour still
    /// flows through `color`. (Was the retired `ColorMode::Syntax` mode.)
    #[serde(default, skip_serializing_if = "is_false")]
    pub syntax: bool,
    /// Which grammar the syntax overlay highlights (code/agentic/logs/markdown).
    #[serde(default, skip_serializing_if = "SyntaxScheme::is_code")]
    pub syntax_scheme: SyntaxScheme,
    /// Monitor-OSD grading for this scope. Starts at the house [`Grade::default`]
    /// and is omitted from the wire form only while it still matches it (see
    /// [`Grade::is_default`]), so a hand-tuned grade — even a neutral one — persists.
    #[serde(default, skip_serializing_if = "Grade::is_default")]
    pub grade: Grade,
    /// How the seed propagates into the palette (the theme-tray glyph). Part of
    /// the theme group; `Plain` (single-hue tint) by default for back-compat.
    #[serde(default, skip_serializing_if = "Dynamic::is_plain")]
    pub dynamic: Dynamic,
    /// A DESKTOP PALETTE borrowed wholesale — the id of one of Omarchy's on-board
    /// colour schemes (`tokyo-night`, `gruvbox`, …). Where `dynamic` re-derives
    /// colours from a seed and keeps the theme's screen, this replaces the whole
    /// `[colors]` table and keeps only the theme's TEXTURE, so a pane can look
    /// exactly like every other window on the desktop. `None` = no palette, the
    /// long-standing behaviour. See [`crate::palette`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette: Option<String>,
    /// Explicit body-text colour override ("#rrggbb"), set by the wheel's `T`
    /// target. `None` = let the theme/dynamic decide the text colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Explicit title-complement colour override, set by the wheel's `C` target.
    /// `None` = derive it from the theme/dynamic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complement: Option<String>,
    /// Explicit colour for the user's own input in an agent session, set by the
    /// wheel's human (`👤`) target. `None` = derive it from the bright complement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human: Option<String>,
    /// INVERT dimension: photo-negative the whole resolved palette (1 − each RGB
    /// channel). An orthogonal on/off axis on top of the colour set — flips any
    /// theme into its striking complement while keeping contrast. Part of the
    /// theme group; `false` by default for back-compat.
    #[serde(default, skip_serializing_if = "is_false")]
    pub invert: bool,
    /// The sticky note's paper: contrast, accent or mute. Part of the theme
    /// group, so a pane that follows outer wears outer's note colour. Absent
    /// reads as `Contrast`, the default Parker chose — every note, old state
    /// files included, takes the theme's contrast colour until a button says
    /// otherwise.
    #[serde(default, skip_serializing_if = "NotePaper::is_default")]
    pub note: NotePaper,
    /// Persistently follow Omarchy's active palette. Manual colours stay retained.
    /// None is an undeclared preference in old state; Some(false) is an explicit
    /// choice to use manual colours. Both retain the manual colour settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_omarchy: Option<bool>,
}

impl Default for ThemeChoice {
    fn default() -> Self {
        Self {
            id: "custom".into(),
            seed: None,
            color: ColorMode::default(),
            syntax: true,
            syntax_scheme: SyntaxScheme::Code,
            grade: Grade::default(),
            dynamic: Dynamic::default(),
            palette: None,
            text: None,
            complement: None,
            human: None,
            invert: false,
            note: NotePaper::Contrast,
            follow_omarchy: None,
        }
    }
}

/// The shipped **OUTER** look — what a fresh install opens on, and what every
/// pane wears until somebody dresses one (a fresh pane follows outer, see
/// [`PaneTheme::house`]).
///
/// A flat screen in the Terminal Delight palette, with the picture grade from
/// Parker's Standard/Intrusive screenshots on 2026-10-21. Existing saved grades
/// keep their explicit values. Used for a fresh install's outer scope.
/// Program colour is ANSI, syntax is Markdown and desktop palette inheritance
/// is on, as selected in the 2026-10-22 settings screenshot. These preferences
/// stay with the window across design switches, as they do for saved sessions.
///
/// **The CRT dials are his, kept for the day someone switches the tube on.**
/// Warp and the roll bar are stored exactly as his window has them, so opening
/// the GAUGES tray's CRT section and pressing the switch gives exactly the
/// screen this was taken from, with no slider moved — once the window leaves
/// Clean, which holds the tube off while it is worn.
///
/// **A new window wears Deco, in the deco skin, on the tube, following Omarchy**
/// (Parker, 2026-11-04: *"our default out of the box selection will be
/// Deco-Deco just like we have right now"*). These are his dials that day but
/// for brightness, which at his 0.135 left default text under 2.5:1 on most
/// palettes; see `the_house_dials_read_in_every_design_skin_and_palette`. A
/// saved new-window template outranks this; see [`crate::uiconfig::NewWindow`].
pub fn house_outer() -> ThemeChoice {
    ThemeChoice {
        id: DECO.into(),
        seed: None,
        color: ColorMode::Default, // ANSI, as selected in the shipping settings
        syntax: true,
        syntax_scheme: SyntaxScheme::Markdown,
        grade: Grade {
            brightness: 0.30,
            contrast: HOUSE_CONTRAST,
            colour: 0.75,
            text: 0.84,
            background: 0.80,
            field_colour: Some(1.0),
            gamma: 0.26,
            scale: HOUSE_SCALE,
            text_size: HOUSE_TEXT_SIZE,
            bench_size: Some(0.76),
            // A new window opens on the tube. Parker, 2026-11-04: *"ship default
            // with CRT ON"*.
            crt: true,
            warp: WARP_MAX,
            image_glow: None,
            inactive_image_glow: None,
            inactive_text: None,
            active_brightness: None,
            inactive_brightness: None,
            inactive_blur: None,
            active_opacity: None,
            inactive_opacity: None,
            doc_brightness: None,
            doc_contrast: None,
            doc_clear: None,
            doc_glow: None,
            afterglow_ms: None,
            cursor_linger_ms: None,
            off_cursor_linger_ms: None,
            inactive_cursor_linger_ms: None,
            inactive_off_cursor_linger_ms: None,
            glare: None, // the design's own glass
            tracking: Some(HOUSE_ROLL),
            cursor_trail: Some(CursorTrail {
                on: true,
                ms: 495.,
                intensity: 0.70,
                style: CursorTrailStyle::Afterimage,
            }),
            crawl: false,
            crawl_angle: CRAWL_ANGLE_DEFAULT,
            crawl_depth: CRAWL_DEPTH_DEFAULT,
            phosphor: 1.98,
        },
        dynamic: Dynamic::Plain,
        // The Terminal Delight palette, which TD ships its own copy of, so it is
        // here on a machine with no Omarchy (see `palette::SHIPPED`).
        palette: Some(crate::palette::TERMINAL_DELIGHT.into()),
        text: None,
        complement: None,
        human: None,
        invert: false,
        note: NotePaper::Accent,
        follow_omarchy: Some(true),
    }
}

/// The shipped **INNER** (terminal screen) look — the WOOD · HACKER · AGENTIC ·
/// THEME house design: the `hacker` base under the warm Wood colour set, the
/// program emitting OnTheme ("theme") colours, and the agentic syntax overlay
/// for agent-watch markers. The GAUGES (grade) start neutral but carry the house
/// near-fishbowl warp. Fresh panes pin this and deliberately do NOT follow the
/// warm outer cabinet (its own design lives inside the cabinet), see
/// [`PaneTheme::house`].
pub fn house_terminal() -> ThemeChoice {
    ThemeChoice {
        id: "hacker".into(),
        seed: None,                // Wood's signature seed supplies the palette
        color: ColorMode::OnTheme, // "theme" program colour
        syntax: true,
        syntax_scheme: SyntaxScheme::Agentic,
        // GAUGES default = neutral sliders + the house warp (matches the shipped
        // DISPLAY/GAUGES tray: everything +0/100%, warp +143). NB: a fresh pane
        // does NOT take this grade — [`PaneTheme::house`] pins only the theme
        // group, so the grade rides the outer scope until a human dials one
        // channel here. This grade is the pane's look only in tests and in the
        // legacy full-override migration.
        grade: Grade {
            warp: WARP_DEFAULT,
            ..Grade::neutral()
        },
        dynamic: Dynamic::Wood,
        palette: None,
        text: None,
        complement: None,
        human: None,
        invert: false,
        note: NotePaper::Contrast,
        follow_omarchy: None,
    }
}

/// The "theme" half of a [`ThemeChoice`] — everything except the monitor-OSD
/// `grade`: theme id, seed override, colour mode and the syntax overlay. Split
/// out so a pane can pin (or inherit) this group independently of its grade,
/// which is what the theme tray's "follow outer" toggle governs.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeGroup {
    #[serde(deserialize_with = "read_design_id")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    #[serde(default, skip_serializing_if = "ColorMode::is_default")]
    pub color: ColorMode,
    #[serde(default, skip_serializing_if = "is_false")]
    pub syntax: bool,
    #[serde(default, skip_serializing_if = "SyntaxScheme::is_code")]
    pub syntax_scheme: SyntaxScheme,
    #[serde(default, skip_serializing_if = "Dynamic::is_plain")]
    pub dynamic: Dynamic,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub invert: bool,
    #[serde(default, skip_serializing_if = "NotePaper::is_default")]
    pub note: NotePaper,
    /// Persistently follow Omarchy's active palette. Manual colours stay retained.
    /// None is an undeclared preference in old state; Some(false) is an explicit
    /// choice to use manual colours. Both retain the manual colour settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_omarchy: Option<bool>,
}

impl Default for ThemeGroup {
    fn default() -> Self {
        Self {
            id: "custom".into(),
            seed: None,
            color: ColorMode::default(),
            syntax: true,
            syntax_scheme: SyntaxScheme::Code,
            dynamic: Dynamic::default(),
            palette: None,
            text: None,
            complement: None,
            human: None,
            invert: false,
            note: NotePaper::Contrast,
            follow_omarchy: None,
        }
    }
}

impl ThemeChoice {
    /// The live desktop supplies these roles while manual settings stay parked.
    fn without_manual_colours(mut self) -> Self {
        self.palette = None;
        self.dynamic = Dynamic::Plain;
        self.seed = None;
        self.text = None;
        self.complement = None;
        self.human = None;
        self
    }

    /// This choice with its theme group replaced and its `grade` kept — the
    /// inverse of [`ThemeGroup::of`], for the scopes that hold a whole choice
    /// rather than a group beside a grade (the outer is the only one).
    pub fn with_group(self, g: ThemeGroup) -> Self {
        ThemeChoice {
            id: g.id,
            seed: g.seed,
            color: g.color,
            syntax: g.syntax,
            syntax_scheme: g.syntax_scheme,
            grade: self.grade,
            dynamic: g.dynamic,
            palette: g.palette,
            text: g.text,
            complement: g.complement,
            human: g.human,
            invert: g.invert,
            note: g.note,
            follow_omarchy: g.follow_omarchy,
        }
    }
}

impl ThemeGroup {
    /// Lift the theme-group fields out of a full choice (drops `grade`).
    pub fn of(c: &ThemeChoice) -> Self {
        Self {
            id: c.id.clone(),
            seed: c.seed.clone(),
            color: c.color,
            syntax: c.syntax,
            syntax_scheme: c.syntax_scheme,
            dynamic: c.dynamic.clone(),
            palette: c.palette.clone(),
            text: c.text.clone(),
            complement: c.complement.clone(),
            human: c.human.clone(),
            invert: c.invert,
            note: c.note,
            follow_omarchy: c.follow_omarchy,
        }
    }
}

/// A pane's appearance: its retained per-group overrides plus two independent
/// "follow the outer scope" switches — one for the theme group, one for the
/// grade group. Inheriting is a **live link**: [`PaneTheme::effective`] is
/// recomputed every paint from the current [`OuterChoice`], so editing the outer
/// theme (or nudging one OSD slider) flows into every pane that inherits that
/// group, with no per-pane bookkeeping. A switch is a *non-destructive* toggle:
/// turning "follow outer" on keeps the pane's retained override, so turning it
/// back off restores the pane's own look rather than re-copying outer.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneTheme {
    /// Retained theme-group override (id/seed/colour/syntax). Kept even while
    /// `inherit_theme` is on; `None` only before the group has ever diverged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<ThemeGroup>,
    /// The pane's own grade VALUES. Only the channels named in [`Self::pins`]
    /// are read; the rest is dead storage, kept so releasing a channel to outer
    /// and re-pinning it restores what the pane had rather than re-freezing
    /// outer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<Grade>,
    /// Which grade channels this pane OWNS. Empty ⇒ every channel tracks the
    /// outer scope live, which is what a fresh pane is born with: `outer` is the
    /// default, and a pane's own value sticks only where something explicitly
    /// set that channel HERE (an OSD gesture, or an MCP `set_pane_config` field).
    #[serde(default, skip_serializing_if = "GradePins::is_none")]
    pub pins: GradePins,
    /// Pins parked by the "follow outer" switch, so flipping it back restores
    /// the pane's own dressing instead of freezing whatever outer says now.
    #[serde(default, skip_serializing_if = "GradePins::is_none")]
    pub retained: GradePins,
    /// Follow the outer scope's theme group. Default `true` (a fresh pane inherits).
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub inherit_theme: bool,
    /// LEGACY: the pre-per-channel grade-group switch. Written by builds where a
    /// single `false` detached all thirteen channels at once — including the
    /// twelve no human had ever touched. Present only in old state files;
    /// [`Self::migrate_legacy_grade`] consumes it into [`Self::pins`] on load and
    /// it is never written back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherit_grade: Option<bool>,
}

impl Default for PaneTheme {
    fn default() -> Self {
        Self {
            theme: None,
            grade: None,
            pins: GradePins::NONE,
            retained: GradePins::NONE,
            inherit_theme: true,
            inherit_grade: None,
        }
    }
}

impl PaneTheme {
    /// True when the pane carries nothing of its own — it follows outer for the
    /// theme group and owns no grade channel, with nothing retained. Such a pane
    /// is omitted from the state file.
    pub fn is_pristine(&self) -> bool {
        self.inherit_theme
            && self.theme.is_none()
            && self.grade.is_none()
            && self.pins.is_empty()
            && self.retained.is_empty()
            && self.inherit_grade.is_none()
    }

    /// True when the pane owns no grade channel — every slider tracks outer.
    /// Drives the OSD's "follow outer" indicator.
    pub fn follows_outer_grade(&self) -> bool {
        self.pins.is_empty()
    }

    /// True when the theme group tracks outer — the pane wears whatever the
    /// window wears. Drives the OUTER tray's "pass down" count.
    pub fn follows_outer_theme(&self) -> bool {
        self.inherit_theme
    }

    /// Re-attach the theme group to outer, KEEPING the retained override so a
    /// later detach hands the pane its own look back rather than freezing
    /// whatever outer says then. Idempotent, so the "pass the outer theme down"
    /// gesture can call it on every pane, including ones already following.
    pub fn follow_theme(&mut self) {
        self.inherit_theme = true;
    }

    /// The choice this pane actually renders with. The theme group resolves as a
    /// group (pinned or inherited); the grade resolves PER CHANNEL — outer is
    /// the base and the pane overlays only what it owns.
    pub fn effective(&self, outer: &ThemeChoice) -> ThemeChoice {
        let g = match (self.inherit_theme, &self.theme) {
            (false, Some(g)) => g.clone(),
            _ => ThemeGroup::of(outer),
        };
        let grade = match self.grade {
            Some(own) => self.pins.merge(outer.grade, own),
            None => outer.grade,
        };
        ThemeChoice {
            id: g.id,
            seed: g.seed,
            color: g.color,
            syntax: g.syntax,
            syntax_scheme: g.syntax_scheme,
            grade,
            dynamic: g.dynamic,
            palette: g.palette,
            text: g.text,
            complement: g.complement,
            human: g.human,
            invert: g.invert,
            note: g.note,
            follow_omarchy: g.follow_omarchy,
        }
    }

    /// Pin the theme group to `g` and stop following outer (a theme-tray edit).
    pub fn set_theme(&mut self, g: ThemeGroup) {
        self.theme = Some(g);
        self.inherit_theme = false;
    }

    /// Record an explicit set of `channels` at this pane. `grade` is the whole
    /// effective grade the caller just mutated — it is stored wholesale (so the
    /// dead channels hold the pane's last resolved look, ready for a re-pin),
    /// but only `channels` join [`Self::pins`], so everything the caller did NOT
    /// name keeps tracking outer.
    pub fn pin_grade(&mut self, grade: Grade, channels: GradePins) {
        self.grade = Some(grade);
        self.pins.extend(channels);
    }

    /// Pin every channel to `grade` — the pane owns its whole monitor and outer
    /// no longer reaches it. Used by RESET (an explicit "no grading here") and by
    /// the legacy full-override migration.
    #[cfg(test)]
    pub fn set_grade(&mut self, grade: Grade) {
        self.pin_grade(grade, GradePins::all());
    }

    /// Flip the theme group's follow-outer switch. On the *first* detach (no
    /// override retained yet) freeze the current outer look so the pane doesn't
    /// visually jump; on later detaches the retained override is restored.
    pub fn toggle_theme(&mut self, outer: &ThemeChoice) {
        if self.inherit_theme {
            self.theme.get_or_insert_with(|| ThemeGroup::of(outer));
            self.inherit_theme = false;
        } else {
            self.inherit_theme = true;
        }
    }

    /// Flip the grade group's follow-outer switch (see [`Self::toggle_theme`]).
    /// Releasing parks the pin set so re-detaching restores exactly the channels
    /// the pane used to own; a pane that never owned any freezes the whole
    /// current look, which is the only sensible thing to hand back.
    pub fn toggle_grade(&mut self, outer: &ThemeChoice) {
        if self.pins.is_empty() {
            self.grade.get_or_insert(outer.grade);
            self.pins = if self.retained.is_empty() {
                GradePins::all()
            } else {
                self.retained
            };
            self.retained = GradePins::NONE;
        } else {
            self.retained = self.pins;
            self.pins = GradePins::NONE;
        }
    }

    /// Fold a legacy grade-group switch into per-channel pins. A `false` meant
    /// "this pane owns its whole monitor", but it was stamped on by construction
    /// as often as by a human, so it cannot be trusted channel-for-channel.
    ///
    /// Two independent proofs that a channel has NO human provenance, and either
    /// one releases it:
    ///
    /// 1. it already equals `outer` — pinning it changes nothing, so it cannot
    ///    be a deliberate divergence;
    /// 2. it still equals the value [`PaneTheme::house`] stamped at birth (the
    ///    [`house_terminal`] grade) — nobody has moved it since the pane opened.
    ///
    /// What survives is the intersection: channels that differ from outer AND
    /// from the birth value, which somebody must have dialled. The one false
    /// negative is a human who deliberately set a channel back to exactly its
    /// birth value; that reads as untouched, and is one drag to restore.
    pub fn migrate_legacy_grade(&mut self, outer: &ThemeChoice) {
        let Some(followed_outer) = self.inherit_grade.take() else {
            return;
        };
        self.pins = match (followed_outer, self.grade) {
            (false, Some(own)) => GradePins::differing(&own, &outer.grade)
                .and(GradePins::differing(&own, &house_terminal().grade)),
            _ => GradePins::NONE,
        };
    }

    /// Migrate a legacy single full-pane override: it pinned *both* groups and
    /// followed outer for neither. The grade half is left for
    /// [`Self::migrate_legacy_grade`] to resolve against outer.
    pub fn from_legacy(c: ThemeChoice) -> Self {
        Self {
            theme: Some(ThemeGroup::of(&c)),
            grade: Some(c.grade),
            pins: GradePins::all(),
            retained: GradePins::NONE,
            inherit_theme: false,
            inherit_grade: Some(false),
        }
    }

    /// A brand-new terminal pane's shipped appearance: **nothing of its own**.
    /// Both groups track the outer scope, so a fresh pane wears the cabinet you
    /// are actually looking at and a single edit to the outer theme reaches
    /// every pane nobody has dressed.
    ///
    /// It used to pin the green [`house_terminal`] Wood design here, which meant
    /// a pane was born DETACHED: you chose an outer theme, every terminal you
    /// then opened ignored it, and the only repair was that pane's own tray, one
    /// pane at a time. The Wood set did not need pinning at birth to stay
    /// reachable — it is one click in the dynamics column — and a pane carrying
    /// an override nobody chose is the same mistake the grade half already
    /// learned not to make (see the note on [`Self::migrate_legacy_grade`]).
    ///
    /// Panes already stamped by the old birth are released on load by
    /// [`Self::release_birth_theme`].
    pub fn house() -> Self {
        Self::default()
    }

    /// Release a theme override that was stamped at BIRTH rather than chosen.
    ///
    /// Same provenance argument as [`Self::migrate_legacy_grade`], and the same
    /// single test: the retained group is still byte-identical to what
    /// [`house_terminal`] stamps, so nobody has touched it since the pane
    /// opened. Such a pane goes back to following outer, keeping the Wood group
    /// retained — flip "follow outer" off and it is exactly where it was.
    ///
    /// The one false negative is a human who deliberately dialled a pane to
    /// precisely the house Wood design; that reads as untouched, and is one
    /// click to restore.
    pub fn release_birth_theme(&mut self) {
        if !self.inherit_theme && self.theme.as_ref() == Some(&ThemeGroup::of(&house_terminal())) {
            self.inherit_theme = true;
        }
    }
}

/// Built-ins + the hot-reloaded user file ("custom").
pub struct ThemeRegistry {
    builtins: Vec<(String, Arc<Theme>)>,
    custom: Arc<Theme>,
}
impl Global for ThemeRegistry {}

/// The outer (workspace) selection; panes without an override follow this.
pub struct OuterChoice(pub ThemeChoice);
impl Global for OuterChoice {}

pub fn outer_choice(cx: &App) -> ThemeChoice {
    cx.global::<OuterChoice>().0.clone()
}

pub fn parse_hex(value: &str) -> Option<Hsla> {
    hex(value)
}

/// (id, icon, label) for the theme picker, in display order. The label is a
/// short caption shown under the glyph; it disambiguates glyph collisions — an
/// unedited `custom` file still carries the `>_` glyph it was seeded from
/// (hacker), so glyph alone can't tell the two apart, but "hacker" vs "custom"
/// can.
/// The embedded TOML of one builtin theme, by id. For headless callers (the
/// `skin` verb) that have no `App` and therefore no [`ThemeRegistry`].
pub fn builtin_toml(id: &str) -> Option<&'static str> {
    BUILTIN_THEMES
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, src)| *src)
}

/// Every builtin theme's id, in registry order.
///
/// For headless callers that want to assert something about ALL of them — a
/// legibility floor, a collision check — without an `App`. A test that hard-codes
/// the list stops covering the theme added after the test was written, which is
/// the only kind of palette bug anybody actually ships.
///
/// Only the tests walk it today, and it stays in the shipped build anyway: it is
/// the inventory, and the next headless caller that needs one should find it
/// here rather than reach into `BUILTIN_THEMES` and make a second answer.
#[allow(dead_code)]
pub fn builtin_ids() -> Vec<&'static str> {
    BUILTIN_THEMES.iter().map(|(k, _)| *k).collect()
}

/// The most buttons the DESIGN picker can draw: every builtin, plus the
/// hot-reloaded "custom" slot [`all_themes`] appends, which the picker shows
/// only on a window already wearing it. The worst case, so the tray fits it.
///
/// Exposed so the design tray's fit can be asserted against the real inventory
/// rather than against a count typed beside the layout — adding a builtin theme
/// has to move this number, and the tray's geometry test has to notice.
pub fn picker_count() -> usize {
    BUILTIN_THEMES.len() + 1
}

pub fn all_themes(cx: &App) -> Vec<(String, String, String)> {
    let reg = cx.global::<ThemeRegistry>();
    let mut out: Vec<_> = reg
        .builtins
        .iter()
        .map(|(id, t)| (id.clone(), t.icon.clone(), short_label(id)))
        .collect();
    // The hot-reloaded user file: always labelled "custom" so it reads as the
    // live-editable slot even when it's still a verbatim copy of a built-in.
    out.push(("custom".into(), reg.custom.icon.clone(), "custom".into()));
    out
}

/// Short picker caption for a theme id: the segment before the first '-',
/// which is unique across the built-ins.
fn short_label(id: &str) -> String {
    id.split('-').next().unwrap_or(id).to_string()
}

/// Hand-picked roles for the [`Dynamic::Custom`] dynamic. Each is an optional
/// "#rrggbb"; an empty slot falls back to a seed-derived default, so a partially
/// filled custom palette still renders coherently.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct CustomPalette {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tertiary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quaternary: Option<String>,
}

/// The signature palette of a named colour set: a default seed plus optional
/// text / title (complement) colours and a program-colour mode. The wheel's
/// seed/T/C overrides tweak on top; an empty slot falls back to the relationship.
pub struct SetSig {
    pub seed: &'static str,
    pub text: Option<&'static str>,
    pub complement: Option<&'static str>,
    pub mode: ColorMode,
}

/// A **colour set**: the palette half of the look, ORTHOGONAL to the theme's
/// texture. The seed (set on the wheel) is the anchor; the set decides how the
/// other roles — title, text, accents — relate to it, and named sets carry a
/// signature palette (a cultural touchstone). Picked by the glyph column in the
/// theme tray; lives in the theme group, so it inherits/overrides per pane.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dynamic {
    /// No colour set — the texture/theme shows its own authored colours. Default,
    /// so old state files are unchanged.
    #[default]
    Plain,
    /// Classic terminal green with a white title and high-contrast green text.
    Greenworks,
    /// Lightning: a deep-purple field with white-blue phosphor text + title.
    Bolt,
    /// Amber monochrome monitor — the warm CRT touchstone.
    Amber,
    /// Gold→green→brown harmony: the seed is the gold anchor; green sits at a
    /// fixed +offset, light brown at a −offset — applied wherever the seed lands.
    Pineapple,
    /// RETRO: a 1970s game-show / slot-machine palette — warm amber-gold anchor,
    /// robin-egg teal complement, vivid game-board greens and cinnabar reds.
    /// Legacy gold palette retained for saved-state compatibility.
    Retro,
    /// BAT: a nocturnal electric-purple monitor — near-black violet field, bright
    /// magenta phosphor letters, pale-orchid title. The flying-mouse, not baseball.
    Bat,
    /// CHERRY: a dark cherry field with bright cherry-red text and a blush-rose
    /// title — a sweet, glossy crimson monochrome.
    Cherry,
    /// COTTON CLOWNDY: cotton-candy meets clown — a playful pastel SPREAD on a pink
    /// field, fanning pink → sky-blue → violet for confetti accents.
    CottonClowndy,
    /// WOOD: a warm wooden-log monitor — saddle-brown field, light-oak text, birch
    /// title. It's a log; the grain colours stay the same, just a cosy timber glow.
    Wood,
    /// ARMY: olive-drab field with khaki text and a sand title — a muted, sturdy
    /// military monochrome (helmet-and-star).
    Army,
    /// MIDNIGHT: a deep indigo-navy field with icy-periwinkle text and a
    /// moonlight-white title — a calm, starlit blue (moon-and-star).
    Midnight,
    /// SNOWFLAKE: a cold charcoal-blue field with crisp snow-white text and a
    /// pure-white title — the brightest, iciest monochrome.
    Snowflake,
    /// OCEAN: a deep teal-cyan monitor — dark aqua field, bright cyan phosphor
    /// text, pale sea-foam title. The cool cyan end the pack was missing.
    Ocean,
    /// EMBER: a molten orange-red monitor — hot-coal field, ember-glow text, a
    /// pale ash-cream title. Warmer and fiercer than Amber's gold.
    Ember,
    /// TOXIC: a radioactive acid-green monitor — chartreuse phosphor on a hazmat
    /// field, pale-lime title. Distinct from Greenworks' clean terminal green.
    Toxic,
    /// CYBERPUNK: a Night City monitor — neon-magenta anchor with electric-cyan
    /// accents on the dark field. Neon · futuristic · electric.
    Cyberpunk,
    /// RETRO SUNSET: a vaporwave sundown — hot-orange anchor with a violet sky and
    /// teal grid in the accents. Warm 80s nostalgia over the dark field.
    RetroSunset,
    /// GALAXY: a deep-space monitor — violet anchor with nebula-pink and starlit
    /// blue accents. Spacey · vast · imaginative, over the dark field.
    Galaxy,
    /// BADGER: a crisp black-and-white monitor — silvery phosphor, near-white
    /// text, pure-white title. A greyscale stripe of a set.
    Badger,
    /// User-defined palette: explicit primary/secondary/tertiary/quaternary.
    /// Boxed so the rare custom palette doesn't bloat every `ThemeChoice` clone.
    Custom(Box<CustomPalette>),
}

impl Dynamic {
    /// The named colour sets — the eleven the theme tray and the paint overlay
    /// offered until 2026-10-16, when Omarchy's own themes replaced them in
    /// both pickers ([`crate::palette::offered`]).
    ///
    /// These are exactly the variants the Omarchy theme set ships
    /// (`omarchy-terminal-delight-tools/variants.toml` → the
    /// `terminal-delight-<key>` themes in `~/.config/omarchy/themes`).
    ///
    /// Nothing offers them now, and the list stays because files still name
    /// them: a pane's saved state can wear one and keeps it, and a `set:` line
    /// in favourites.toml is still read — and kept when the file is rewritten —
    /// rather than dropped as a typo. Colour sets outside this list still load
    /// from saved state too.
    pub const NAMED: [Dynamic; 11] = [
        Dynamic::Army,      // a · olive
        Dynamic::Badger,    // b · greyscale
        Dynamic::Cherry,    // c · red-pink
        Dynamic::Ember,     // e · orange-red
        Dynamic::Snowflake, // g · glacier — sky blue
        Dynamic::Toxic,     // n · nuclear — chartreuse
        Dynamic::Pineapple, // p · yellow-gold
        Dynamic::Cyberpunk, // r · retro — magenta
        Dynamic::Ocean,     // t · tide — cyan
        Dynamic::Bat,       // v · violet — purple
        Dynamic::Wood,      // w · brown
    ];

    /// Glyph shown in the tray's vertical box for this colour set.
    pub fn glyph(&self) -> &'static str {
        match self {
            Dynamic::Plain => "○",
            Dynamic::Greenworks => "❖",
            Dynamic::Bolt => "⚡",
            Dynamic::Amber => "☼",
            Dynamic::Pineapple => "🍍",
            Dynamic::Retro => "🎰",
            Dynamic::Bat => "🦇",
            Dynamic::Cherry => "🍒",
            Dynamic::CottonClowndy => "🤡",
            Dynamic::Wood => "🪵",
            Dynamic::Army => "🪖",
            Dynamic::Midnight => "🌙",
            Dynamic::Snowflake => "❄",
            Dynamic::Ocean => "🌊",
            Dynamic::Ember => "🔥",
            Dynamic::Toxic => "☢",
            Dynamic::Cyberpunk => "🌆",
            Dynamic::RetroSunset => "🌅",
            Dynamic::Galaxy => "🌌",
            Dynamic::Badger => "🦡",
            Dynamic::Custom(_) => "⚙",
        }
    }

    /// Human name — the tray shows only the glyph, but the paint overlay wears
    /// this in full and its FIRST LETTER is the key that paints the set.
    ///
    /// For everything in [`Dynamic::NAMED`] the name is the desktop's name for
    /// the same colours (`terminal-delight-<label>` in Omarchy's theme dir), so
    /// the two pickers never disagree about what a set is called. Display only:
    /// saved state serialises the VARIANT (`#[serde(rename_all = "kebab-case")]`
    /// on the enum), so renaming here cannot orphan anyone's theme.
    pub fn label(&self) -> &'static str {
        match self {
            Dynamic::Plain => "plain",
            Dynamic::Greenworks => "greenworks",
            Dynamic::Bolt => "bolt",
            Dynamic::Amber => "amber",
            Dynamic::Pineapple => "pineapple",
            // Retained only for existing saved colour sets.
            Dynamic::Retro => "gold",
            Dynamic::Bat => "violet",
            Dynamic::Cherry => "cherry",
            Dynamic::CottonClowndy => "cotton-clowndy",
            Dynamic::Wood => "wood",
            Dynamic::Army => "army",
            Dynamic::Midnight => "midnight",
            Dynamic::Snowflake => "glacier",
            Dynamic::Ocean => "tide",
            Dynamic::Ember => "ember",
            Dynamic::Toxic => "nuclear",
            Dynamic::Cyberpunk => "retro",
            Dynamic::RetroSunset => "retro-sunset",
            Dynamic::Galaxy => "galaxy",
            Dynamic::Badger => "badger",
            Dynamic::Custom(_) => "custom",
        }
    }

    /// The signature palette this colour set seeds, if it's a named one. The
    /// wheel's seed/T/C overrides win over these; `Plain`/`Custom` have none.
    pub fn signature(&self) -> Option<SetSig> {
        Some(match self {
            // classic green terminal: white title, bright high-contrast green text
            Dynamic::Greenworks => SetSig {
                seed: "#22c55e",
                text: Some("#7dff9e"),
                complement: Some("#ffffff"),
                mode: ColorMode::Monochrome,
            },
            // lightning: deep purple field, white-blue phosphor letters + title
            Dynamic::Bolt => SetSig {
                seed: "#7c3aed",
                text: Some("#cdd8ff"),
                complement: Some("#eef2ff"),
                mode: ColorMode::Monochrome,
            },
            // amber monochrome monitor
            Dynamic::Amber => SetSig {
                seed: "#ffb000",
                text: Some("#ffce6b"),
                complement: Some("#fff0d0"),
                mode: ColorMode::Monochrome,
            },
            // pineapple gold anchor; text/title fall out of the harmony
            Dynamic::Pineapple => SetSig {
                seed: "#ffcc00",
                text: None,
                complement: None,
                mode: ColorMode::OnTheme,
            },
            // retro game-show: warm amber-gold anchor, cream text, teal title.
            // OnTheme so the vivid ANSI board colours flow through unmolested.
            Dynamic::Retro => SetSig {
                seed: "#f5a623",
                text: Some("#fff1c9"),
                complement: Some("#43c6c3"),
                mode: ColorMode::OnTheme,
            },
            // bat: near-black violet field, bright magenta phosphor + orchid title
            Dynamic::Bat => SetSig {
                seed: "#b026ff",
                text: Some("#f0a6ff"),
                complement: Some("#f7d6ff"),
                mode: ColorMode::Monochrome,
            },
            // cherry: dark cherry field, bright cherry-red text, blush-rose title
            Dynamic::Cherry => SetSig {
                seed: "#e11d48",
                text: Some("#ff8fa8"),
                complement: Some("#ffdbe4"),
                mode: ColorMode::Monochrome,
            },
            // cotton clowndy: candy-pink anchor, sky-blue title; OnTheme so the
            // playful pink→sky→violet spread flows into the ANSI accents.
            Dynamic::CottonClowndy => SetSig {
                seed: "#ff6ec7",
                text: Some("#ffd1ef"),
                complement: Some("#a0e9ff"),
                mode: ColorMode::OnTheme,
            },
            // wood: saddle-brown field, light-oak text, birch-cream title
            Dynamic::Wood => SetSig {
                seed: "#8a5a2b",
                text: Some("#d8b486"),
                complement: Some("#f0dcc0"),
                mode: ColorMode::Monochrome,
            },
            // army: olive-drab field, khaki text, sand title
            Dynamic::Army => SetSig {
                seed: "#6b7d2f",
                text: Some("#cdd6a3"),
                complement: Some("#eef0d2"),
                mode: ColorMode::Monochrome,
            },
            // midnight: deep indigo-navy field, icy-periwinkle text, moonlight title
            Dynamic::Midnight => SetSig {
                seed: "#4361ee",
                text: Some("#b8c9ff"),
                complement: Some("#e6ecff"),
                mode: ColorMode::Monochrome,
            },
            // snowflake: cold sky-blue anchor, PURE-WHITE text + title
            Dynamic::Snowflake => SetSig {
                seed: "#7cc4ff",
                text: Some("#ffffff"),
                complement: Some("#ffffff"),
                mode: ColorMode::Monochrome,
            },
            // ocean: deep teal-cyan field, bright cyan text, pale sea-foam title
            Dynamic::Ocean => SetSig {
                seed: "#0fb5c9",
                text: Some("#7fe9f5"),
                complement: Some("#dffaff"),
                mode: ColorMode::Monochrome,
            },
            // ember: molten orange-red field, ember-glow text, ash-cream title
            Dynamic::Ember => SetSig {
                seed: "#ff5722",
                text: Some("#ffab8a"),
                complement: Some("#ffe3d4"),
                mode: ColorMode::Monochrome,
            },
            // toxic: acid green-yellow field, chartreuse text, pale-lime title
            Dynamic::Toxic => SetSig {
                seed: "#aaff00",
                text: Some("#d4ff6b"),
                complement: Some("#f0ffcf"),
                mode: ColorMode::Monochrome,
            },
            // cyberpunk: neon-magenta anchor, cyan title, bright-magenta text (card
            // primary #ff00e6 / secondary #00f0ff on a #0d0d14 dark field).
            Dynamic::Cyberpunk => SetSig {
                seed: "#ff00e6",
                text: Some("#ff77ef"),
                complement: Some("#00f0ff"),
                mode: ColorMode::OnTheme,
            },
            // retro sunset: hot-orange anchor, warm-sand text, violet-sky title
            Dynamic::RetroSunset => SetSig {
                seed: "#ff7a1a",
                text: Some("#ffd6a0"),
                complement: Some("#8a5cff"),
                mode: ColorMode::OnTheme,
            },
            // galaxy: violet anchor, periwinkle text, nebula-pink title
            Dynamic::Galaxy => SetSig {
                seed: "#7b3ff2",
                text: Some("#cbb8ff"),
                complement: Some("#ff6ad5"),
                mode: ColorMode::OnTheme,
            },
            // badger: NEUTRAL greyscale — equal-RGB seed + text so no blue creeps
            // in; a pure black-white-grey monitor.
            Dynamic::Badger => SetSig {
                seed: "#c8c8c8",
                text: Some("#f2f2f2"),
                complement: Some("#ffffff"),
                mode: ColorMode::Monochrome,
            },
            _ => return None,
        })
    }

    /// A legible swatch colour for the tray glyph — the set's signature seed
    /// lifted to a readable lightness/saturation on the dark chip, so the plain
    /// symbol glyphs (❖ ⚡ ☼ …) read as green / purple / amber at a glance.
    /// `None` for Plain/Custom (no signature) → the glyph keeps the theme text
    /// colour. Colour-emoji glyphs (🍍 🎰 🍒 …) ignore this tint and show their
    /// own colours, so it lands only on the monochrome symbol sets.
    pub fn swatch(&self) -> Option<Hsla> {
        let mut c = hex(self.signature()?.seed)?;
        c.s = c.s.max(0.45);
        c.l = c.l.clamp(0.55, 0.72);
        c.a = 1.0;
        Some(c)
    }

    /// `true` for the serde/skip default — no colour set.
    pub fn is_plain(&self) -> bool {
        matches!(self, Dynamic::Plain)
    }

    /// Same variant (ignoring any custom-palette contents) — for tray active state.
    pub fn same_kind(&self, other: &Dynamic) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

/// Rotate a gpui hue (0..1) by `deg` degrees, wrapping into 0..1.
fn rot(h: f32, deg: f32) -> f32 {
    (h + deg / 360.0).rem_euclid(1.0)
}

/// Shaping parameters for the offset-based named dynamics.
struct Spec {
    sec_deg: f32,
    ter_deg: f32,
    mono: bool,
    text_l: f32,
    text_s: f32,
    prim_l: f32,
    prim_s_floor: f32,
}

/// The four coordinated roles a dynamic derives from an anchor (seed) colour,
/// plus the readable text that goes with them. (The screen background is the
/// theme's, not the dynamic's — see [`apply_dynamic`].)
pub struct Roles {
    pub primary: Hsla,
    pub secondary: Hsla,
    pub tertiary: Hsla,
    pub quaternary: Hsla,
    pub text: Hsla,
}

/// Resolve a dynamic + anchor (seed) into concrete role colours. This is the
/// heart of the "relationship" idea: the named dynamics are pure hue-offset +
/// shaping rules around the anchor; Custom reads explicit colours, falling back
/// to the Prism spread for any empty slot.
pub fn roles(anchor: Hsla, d: &Dynamic) -> Roles {
    if let Dynamic::Custom(c) = d {
        let derived = roles(anchor, &Dynamic::Pineapple);
        let pick = |slot: &Option<String>, fallback: Hsla| {
            slot.as_deref().and_then(hex).unwrap_or(fallback)
        };
        let primary = pick(&c.primary, derived.primary);
        return Roles {
            secondary: pick(&c.secondary, derived.secondary),
            tertiary: pick(&c.tertiary, derived.tertiary),
            quaternary: pick(&c.quaternary, derived.quaternary),
            text: Hsla {
                l: (primary.l + 0.28).min(0.92),
                ..primary
            },
            primary,
        };
    }
    let mono_seed = anchor.s < 0.08;
    let spec = match d {
        Dynamic::Pineapple => Spec {
            sec_deg: 70.,
            ter_deg: -22.,
            mono: false,
            text_l: 0.84,
            text_s: 0.55,
            prim_l: 0.62,
            prim_s_floor: 0.70,
        },
        // retro game-show harmony: amber anchor, robin-egg teal at the far
        // complement, a game-board green between them — saturated, lively.
        Dynamic::Retro => Spec {
            sec_deg: 168.,
            ter_deg: 92.,
            mono: false,
            text_l: 0.86,
            text_s: 0.50,
            prim_l: 0.60,
            prim_s_floor: 0.66,
        },
        // The monochrome colour sets — one hue, bright high-intensity text. The
        // themes-pack monitors (bat/cherry/wood/army/midnight/snowflake) ride here
        // too; their distinct field/text/title come from the signature palette.
        Dynamic::Greenworks
        | Dynamic::Bolt
        | Dynamic::Amber
        | Dynamic::Bat
        | Dynamic::Cherry
        | Dynamic::Wood
        | Dynamic::Army
        | Dynamic::Midnight
        | Dynamic::Snowflake
        | Dynamic::Ocean
        | Dynamic::Ember
        | Dynamic::Toxic
        | Dynamic::Badger => Spec {
            sec_deg: 0.,
            ter_deg: 0.,
            mono: true,
            text_l: 0.93,
            text_s: 0.12,
            prim_l: 0.72,
            prim_s_floor: 0.30,
        },
        // cyberpunk: magenta anchor → electric-cyan secondary (far spin), blue
        // tertiary. Maximum-saturation neon accents on the dark field.
        Dynamic::Cyberpunk => Spec {
            sec_deg: -129.,
            ter_deg: -100.,
            mono: false,
            text_l: 0.80,
            text_s: 0.75,
            prim_l: 0.62,
            prim_s_floor: 0.85,
        },
        // retro sunset: hot-orange anchor → violet sky, teal grid.
        Dynamic::RetroSunset => Spec {
            sec_deg: 150.,
            ter_deg: -70.,
            mono: false,
            text_l: 0.84,
            text_s: 0.55,
            prim_l: 0.62,
            prim_s_floor: 0.72,
        },
        // galaxy: violet anchor → nebula pink, starlit blue.
        Dynamic::Galaxy => Spec {
            sec_deg: 62.,
            ter_deg: -43.,
            mono: false,
            text_l: 0.86,
            text_s: 0.50,
            prim_l: 0.64,
            prim_s_floor: 0.72,
        },
        // cotton clowndy: a pastel confetti spread off the candy-pink anchor —
        // secondary fans to sky-blue, tertiary to violet; light + lively.
        Dynamic::CottonClowndy => Spec {
            sec_deg: -130.,
            ter_deg: -60.,
            mono: false,
            text_l: 0.88,
            text_s: 0.45,
            prim_l: 0.70,
            prim_s_floor: 0.55,
        },
        // Plain (and anything else) → single-hue tint, mono when the seed is grey.
        _ => Spec {
            sec_deg: 0.,
            ter_deg: 0.,
            mono: mono_seed,
            text_l: 0.78,
            text_s: 0.40,
            prim_l: 0.60,
            prim_s_floor: 0.45,
        },
    };
    let s = if spec.mono {
        0.0
    } else {
        anchor.s.max(spec.prim_s_floor).clamp(0.0, 1.0)
    };
    let primary = Hsla {
        h: anchor.h,
        s,
        l: spec.prim_l,
        a: 1.,
    };
    let secondary = Hsla {
        h: rot(anchor.h, spec.sec_deg),
        s: if spec.mono { 0. } else { s * 0.92 },
        l: (spec.prim_l + 0.04).min(0.80),
        a: 1.,
    };
    // tertiary leans darker + less saturated — the "brown"/shadow of the harmony.
    let tertiary = Hsla {
        h: rot(anchor.h, spec.ter_deg),
        s: if spec.mono { 0. } else { (s * 0.7).min(0.6) },
        l: (spec.prim_l - 0.20).max(0.22),
        a: 1.,
    };
    let quaternary = Hsla {
        h: rot(anchor.h, (spec.sec_deg + spec.ter_deg) * 0.5),
        s: if spec.mono { 0. } else { s * 0.5 },
        l: (spec.prim_l + 0.10).min(0.85),
        a: 1.,
    };
    let text = Hsla {
        h: anchor.h,
        s: if spec.mono { 0.06 } else { spec.text_s },
        l: spec.text_l,
        a: 1.,
    };
    Roles {
        primary,
        secondary,
        tertiary,
        quaternary,
        text,
    }
}

/// Layer a dynamic over an already-resolved theme. A dynamic is an **orthogonal
/// dimension on top of the base theme**: it re-maps the *relationship* between the
/// seed and the title/text/accents, while the theme's own screen — bg, surface,
/// CRT effects, structural geometry — is left exactly as the theme defines it.
/// `Plain` is the identity (the theme is unchanged), so the four built-in themes
/// keep their default look until a dynamic dimension is chosen.
pub fn apply_dynamic(base: &Theme, anchor: Hsla, d: &Dynamic) -> Theme {
    if d.is_plain() {
        return base.clone();
    }
    let r = roles(anchor, d);
    let mut th = base.clone();
    // Title (accent), its complement, body text and cursor take the dynamic's
    // relationship…
    th.accent = r.primary;
    th.complement = r.secondary;
    th.text = r.text;
    th.cursor = Hsla {
        l: (r.primary.l + 0.12).min(0.9),
        ..r.primary
    };
    th.faint = Hsla {
        l: r.tertiary.l.clamp(0.22, 0.40),
        ..r.tertiary
    };
    th.ansi[7] = r.text;
    // …and the harmony echoes into the accent/link ANSI slots so the seed→colour
    // relationship reads. bg/surface (the theme's screen) are deliberately kept.
    th.ansi[2] = r.secondary;
    th.ansi[3] = r.tertiary;
    th.ansi[6] = r.quaternary;
    th
}

/// Recolour a theme around a seed: structural colours keep their own
/// saturation/lightness, only the hue family moves (grey seeds desaturate).
pub fn apply_seed(base: &Theme, seed: Hsla) -> Theme {
    let mut th = base.clone();
    let mono = seed.s < 0.08;
    let tint = |mut c: Hsla| -> Hsla {
        c.h = seed.h;
        if mono {
            c.s = 0.;
        }
        c
    };
    th.accent = Hsla {
        h: seed.h,
        s: if mono { 0. } else { seed.s.clamp(0.35, 1.) },
        l: seed.l.clamp(0.42, 0.75),
        a: 1.,
    };
    th.bg = tint(th.bg);
    th.surface = tint(th.surface);
    th.text = tint(th.text);
    th.faint = tint(th.faint);
    th.cursor = Hsla {
        l: (th.accent.l + 0.12).min(0.88),
        ..th.accent
    };
    th.ansi[7] = th.text;
    th
}

/// The palette actually supplying this choice's colours, including last-good
/// desktop colours. Shared with the picker so parked manual choices cannot light.
pub fn running_palette<'a>(
    cx: &'a App,
    choice: &ThemeChoice,
) -> Option<&'a crate::palette::Palette> {
    (choice.follow_omarchy == Some(true))
        .then(|| crate::palette::current(cx))
        .flatten()
        .or_else(|| {
            choice
                .palette
                .as_deref()
                .and_then(|id| crate::palette::find(cx, id))
        })
}

/// Resolve a choice to a concrete theme: registry lookup + seed recolour.
pub fn resolve(cx: &App, choice: &ThemeChoice) -> Arc<Theme> {
    let desktop = choice.follow_omarchy == Some(true) && crate::palette::current(cx).is_some();
    let palette = running_palette(cx, choice);
    // Suspend manual colour modifiers only in this resolved copy; switching
    // INHERIT off restores the exact settings kept in the state file.
    let inherited;
    let choice = if desktop {
        inherited = choice.clone().without_manual_colours();
        &inherited
    } else {
        choice
    };
    let reg = cx.global::<ThemeRegistry>();
    let base = if choice.id == "custom" {
        reg.custom.clone()
    } else {
        reg.builtins
            .iter()
            .find(|(id, _)| *id == choice.id)
            .map(|(_, t)| t.clone())
            .unwrap_or_else(|| reg.custom.clone())
    };
    // Layer 0 — the DESKTOP PALETTE. Before the theme's own seed behaviour gets a
    // say, a borrowed Omarchy colour scheme repaints the whole `[colors]` table
    // and nothing else, exactly as the `$TD_PALETTE` overlay does. It sits FIRST
    // because it is a new base, not a modifier: everything below (seed, colour
    // set, T/C overrides, invert) then works off the borrowed colours, so a
    // painted pane is still tweakable rather than frozen.
    //
    // A palette id that no longer resolves — the theme was uninstalled since the
    // state file was written — leaves the theme's own colours standing. Losing
    // the borrowed look is the right failure; losing the pane is not.
    let base = match palette.and_then(|p| overlay_palette(&base, &p.toml).ok()) {
        Some(painted) => Arc::new(painted),
        None => base,
    };
    // The colour set's signature supplies default seed/text/title/mode; the
    // wheel's seed/T/C overrides win over it.
    let sig = choice.dynamic.signature();
    let seed = choice
        .seed
        .as_deref()
        .or(sig.as_ref().map(|s| s.seed))
        .and_then(hex);
    let text_over = choice
        .text
        .as_deref()
        .or(sig.as_ref().and_then(|s| s.text))
        .and_then(hex);
    let comp_over = choice
        .complement
        .as_deref()
        .or(sig.as_ref().and_then(|s| s.complement))
        .and_then(hex);
    // The human (your-input) colour has no signature default — it's either an
    // explicit wheel override or derived from the final palette below.
    let human_over = choice.human.as_deref().and_then(hex);
    // Default colour mode → the set's signature mode (if any).
    let mode = if choice.color.is_default() {
        sig.as_ref().map(|s| s.mode).unwrap_or(choice.color)
    } else {
        choice.color
    };
    // Plain with no overrides and no signature leaves the theme's colours alone.
    let identity_colour = choice.dynamic.is_plain()
        && seed.is_none()
        && text_over.is_none()
        && comp_over.is_none()
        && human_over.is_none();
    // Fast path: stock theme, no recolour, default mode, no syntax, neutral
    // grade, flat warp, and no tracking override — i.e. nothing to restate, so the
    // shared base Arc is returned untouched. Warp/tracking are excluded from
    // `is_neutral` (they're not paint grades), so guard them explicitly here:
    // a curved or rolling pane must take the full path so `th.warp`/tracking get set.
    // So must a pane with the CRT off: the base still carries its scanlines.
    if identity_colour
        && !choice.invert
        && mode.is_default()
        && !choice.syntax
        && choice.note.is_default()
        && choice.grade.is_neutral()
        && choice.grade.warp.abs() < 1e-3
        && choice.grade.glare.is_none()
        && choice.grade.tracking.is_none()
        && !choice.grade.crawl
        && choice.grade.crt
        && choice.id != CLEAN
    {
        return base;
    }
    // Layer 1 — the THEME: its own seed recolour (the theme's built-in
    // seed→palette behaviour). No seed → the theme as authored.
    let mut th = match seed {
        Some(seed) => apply_seed(&base, seed),
        None => (*base).clone(),
    };
    // Layer 2 — the DYNAMIC dimension: an orthogonal modifier that re-maps the
    // seed→title/text relationship on top of the theme, keeping its screen.
    // `Plain` is the identity, so a theme with no dynamic looks exactly as before.
    if !choice.dynamic.is_plain() {
        let anchor = seed.unwrap_or(base.accent);
        th = apply_dynamic(&th, anchor, &choice.dynamic);
    }
    // Layer 3 — explicit per-colour overrides from the wheel's T/C targets. These
    // win over whatever the theme + dynamic derived.
    if let Some(t) = text_over {
        th.text = t;
        th.ansi[7] = t;
    }
    if let Some(c) = comp_over {
        th.complement = c;
    }
    // Layer 3b — the human (your-input) colour. An explicit wheel override wins.
    // Otherwise, when a colour SET supplies a seed, derive the your-input colour
    // from THAT seed so it SHIFTS per theme — previously it was always the base
    // accent's complement, which landed on pink for nearly every set. A lively
    // near-complement of the seed, kept bright + saturated enough to pop against
    // the agent's text. With no seed (Plain), keep the theme's own value.
    if let Some(h) = human_over {
        th.human = h;
    } else if let Some(anchor) = seed {
        th.human = Hsla {
            h: (anchor.h + 0.5).rem_euclid(1.0),
            s: (anchor.s.max(0.35) * 0.9).clamp(0.45, 0.85),
            l: 0.76,
            a: 1.0,
        };
    }
    th.color_mode = mode;
    th.syntax = choice.syntax;
    th.syntax_scheme = choice.syntax_scheme;
    th.note_paper = choice.note;
    th.grade = choice.grade;
    // Warp, glare and tracking ride the grade group, so they resolve per-pane
    // (own override else inherited outer) — each pane bends by its own
    // curvature instead of one global dial bending every pane. An unset glare
    // or tracking leaves the theme's authored value standing.
    th.warp = choice.grade.warp.clamp(0.0, WARP_MAX);
    th.screen_glare = choice.grade.glare_over(th.screen_glare).clamp(0.0, 1.0);
    if let Some(dial) = choice.grade.tracking {
        apply_tracking(&mut th, dial);
    }
    // Crawl rides the grade group too: per-pane perspective + crawl font.
    th.crawl = choice.grade.crawl;
    th.crawl_angle = choice
        .grade
        .crawl_angle
        .clamp(CRAWL_ANGLE_MIN, CRAWL_ANGLE_MAX);
    th.crawl_depth = choice
        .grade
        .crawl_depth
        .clamp(CRAWL_DEPTH_MIN, CRAWL_DEPTH_MAX);
    // The CRT switch, after warp and tracking have been written so it has the
    // last word on them. The grade keeps its dials; only this resolved copy
    // goes flat.
    th.crt = choice.grade.crt;
    if !th.crt {
        flatten_tube(&mut th);
    }
    // Clean holds the tube and the light off, whatever the dials say. Only this
    // resolved copy is held; the scope's grade keeps every value for the next
    // design.
    if choice.id == CLEAN {
        hold_clean(&mut th);
    }
    // Layer 4 — the INVERT dimension: the LAST colour op, photo-negating the whole
    // resolved palette. Applied after every other recolour so it flips whatever
    // the theme + set + overrides produced. Grade (a paint-time display axis) then
    // rides on top of the inverted colours, so brightness/tint still behave.
    if choice.invert {
        invert_theme_colours(&mut th);
    }
    th.program_ansi = desktop;
    Arc::new(th)
}

/// Switch a resolved theme's tube off: a flat, clean screen.
///
/// Zeroes every effect that makes the pane look like a picture tube rather
/// than a screen — the barrel warp, the rolling band, scanlines, vignette,
/// bloom, flicker, the vertical-hold jiggle, the glass glare and the bezel.
/// The pane's power-on flash goes with the warp: it only fires on a bent tube
/// (`pane.rs`, `ignites`).
///
/// **Glow is deliberately kept.** It is the accent halo on the header, the
/// cursor and the bench cards, and the chrome skins lean on it too; it belongs
/// to the chrome, not the tube. The one exception is the header's bloom, which
/// falls onto the glass below it: on a flat screen it read as a coloured haze
/// under every header, so it follows [`Theme::crt`] instead (see
/// `pane::header_shadows`). Crawl is kept as well, since it is its own switch.
pub fn flatten_tube(th: &mut Theme) {
    th.warp = 0.0;
    th.tracking = 0.0;
    th.scanline_opacity = 0.0;
    th.vignette = 0.0;
    th.bloom = 0.0;
    th.flicker = 0.0;
    th.jiggle = 0.0;
    th.screen_glare = 0.0;
    th.bezel = 0.0;
    th.letter_glow = 0.0;
}

/// A design's look as shipped: the house look, with the design file's own
/// `[look]` table over it. What a window wears the first time it picks the
/// design, and what "reset to as designed" goes back to.
pub fn design_stock(cx: &App, id: &str) -> crate::looks::LookDials {
    let house = crate::looks::LookDials::of(&house_outer().grade);
    let reg = cx.global::<ThemeRegistry>();
    let own = if id == "custom" {
        Some(reg.custom.look.clone())
    } else {
        reg.builtins
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, t)| t.look.clone())
    };
    own.unwrap_or_default().over(&house)
}

/// What Clean holds off while it is worn: the whole tube, as the CRT switch
/// would, and every light — the glow on the letters (focused and not), the
/// afterglow of erased text, the bloom on cards and the window's frame
/// (`glow`), the halo on lit borders (the phosphor gauge) and round the floating
/// document (its own dial), and the cursor's afterimage, which is the same
/// phosphor light as the text's.
///
/// Applied to the RESOLVED theme only. The GAUGES tray reads the scope's own
/// grade, which keeps the person's values, and says Clean is holding them.
pub fn hold_clean(th: &mut Theme) {
    th.crt = false;
    flatten_tube(th);
    th.glow = 0.0;
    th.grade.phosphor = 0.0;
    th.grade.doc_glow = Some(0.0);
    th.grade.image_glow = Some(0.0);
    th.grade.inactive_image_glow = Some(0.0);
    th.grade.afterglow_ms = Some(0.0);
    th.grade.cursor_linger_ms = Some(0.0);
    th.grade.off_cursor_linger_ms = Some(0.0);
    th.grade.inactive_cursor_linger_ms = Some(0.0);
    th.grade.inactive_off_cursor_linger_ms = Some(0.0);
    th.grade.cursor_trail = None;
}

/// Photo-negative of a colour: invert each RGB channel (`1 − x`), alpha kept. A
/// dark theme flips into its bright complement; contrast is preserved because
/// both ends of every fg/bg pair move together. HSL-space inversion would drift
/// hue and crush lightness, so we negate in RGB where "invert the colours" means
/// exactly what it says.
fn invert_hsla(c: Hsla) -> Hsla {
    let rgba = gpui::Rgba::from(c);
    gpui::Rgba {
        r: 1.0 - rgba.r,
        g: 1.0 - rgba.g,
        b: 1.0 - rgba.b,
        a: rgba.a,
    }
    .into()
}

/// Photo-negate every colour role of a resolved theme in place (bg/surface/text/
/// accent/complement/human/faint/cursor + all 16 ANSI). Effects (grade, warp,
/// scanlines, …) are untouched — INVERT is a colour axis, not a display one.
fn invert_theme_colours(th: &mut Theme) {
    th.bg = invert_hsla(th.bg);
    th.surface = invert_hsla(th.surface);
    th.text = invert_hsla(th.text);
    th.accent = invert_hsla(th.accent);
    th.complement = invert_hsla(th.complement);
    th.human = invert_hsla(th.human);
    th.faint = invert_hsla(th.faint);
    th.cursor = invert_hsla(th.cursor);
    for c in th.ansi.iter_mut() {
        *c = invert_hsla(*c);
    }
}

/// Set the outer (workspace) theme and repaint everything.
pub fn select_outer(cx: &mut App, choice: ThemeChoice) {
    let th = resolve(cx, &choice);
    cx.set_global(ActiveTheme(th));
    cx.set_global(OuterChoice(choice));
    cx.refresh_windows();
}

/// Screen-warp (CRT barrel) curvature. Once a single global dial; now a PER-PANE
/// setting that rides the grade group ([`Grade::warp`]) so each pane bends by its
/// own amount (own override else inherited outer) — `resolve` writes it to
/// [`Theme::warp`] and the renderer registers each tube with its own `(k1, k2)`.
/// `0` = dead flat; the slider runs to [`WARP_MAX`] for a full fishbowl.
pub const WARP_DEFAULT: f32 = 1.43;
/// The light an inactive pane keeps under its veil when nobody has set it: a
/// 22% black veil, the dimming every inactive pane has always had.
pub const INACTIVE_BRIGHTNESS: f32 = 0.78;

/// The most the ACTIVE TERMINALS brightness gauge lifts the focused pane:
/// half again as light. Further, ordinary text reaches white and loses its hue.
pub const ACTIVE_BRIGHTNESS_MAX: f32 = 1.5;
/// The least light the ACTIVE TERMINALS brightness gauge leaves the focused
/// pane: a fifth. Parker: *"needs to go way down to like 20%"*. Dimming loses
/// no hue, because lightness below the midpoint is a mix with black.
pub const ACTIVE_BRIGHTNESS_MIN: f32 = 0.2;

/// The size a fresh window opens at — the two SIZE channels of
/// [`house_outer`]'s grade. `scale` is the menu-bar/chrome multiplier
/// (`0.7..1.6`) and `text_size` the grid-font multiplier (`0.6..2.0`); both read
/// on the OSD gauge as `stored × 100`, so these show 100% and 107%, matching
/// Parker's approved 2026-10-21 screenshots.
pub const HOUSE_SCALE: f32 = 1.0;
pub const HOUSE_TEXT_SIZE: f32 = 1.07;
/// A fresh window's contrast: +21, selected in both 2026-10-21 captures.
pub const HOUSE_CONTRAST: f32 = 0.52;
/// The roll bar a fresh window keeps for when the CRT is switched on:
/// `[intensity, speed, size]`, Parker's dials on 2026-09-25.
pub const HOUSE_ROLL: [f32; 3] = [0.52, 0.815, 0.207];
pub const WARP_MAX: f32 = 1.5;

/// The top of the floating document's see-through dial. Past this the document
/// is a smudge over the terminal, and a person looking for it has no way to tell
/// it is open.
pub const DOC_CLEAR_MAX: f32 = 0.9;

/// The least the floating document's grade multiplies by, for the same reason:
/// the bottom of the dial is dim, and a square that has gone black is one nobody
/// can read to find out why.
pub const DOC_GAIN_MIN: f32 = 0.1;

/// The top of the phosphor gauge. `1.0` is the house look every lit border was
/// drawn with before the gauge existed, and the range runs to four times that:
/// the house look was tuned to be tasteful, not to be the most there is, and
/// the gauge exists for the person who wants a lot more of it — and for the
/// person who wants none, which is `0.0`.
pub const PHOSPHOR_MAX: f32 = 4.0;

/// One phosphor halo — the soft light a lit border casts — scaled by a
/// phosphor gauge reading.
///
/// Every border glow in the chrome is built at its house strength and then
/// passed through here, so the one dial moves all of them together. Alpha
/// scales linearly and caps at fully lit; the blur scales by the square root,
/// so the top of the dial is a wider bloom as well as a hotter one without the
/// light running off past whatever it surrounds. The crisp rims beside these
/// halos and the black shadows under a floating surface are NOT phosphor and
/// never come through here: turned all the way down, a border is still a
/// border and a raised panel is still raised.
///
/// `None` at zero, so a gauge turned all the way down draws no halo at all
/// rather than an invisible one.
pub fn phosphor(gauge: f32, halo: gpui::BoxShadow) -> Option<gpui::BoxShadow> {
    let g = gauge.clamp(0.0, PHOSPHOR_MAX);
    if g <= f32::EPSILON || halo.color.a <= 0.0 {
        return None;
    }
    Some(gpui::BoxShadow {
        color: halo.color.alpha((halo.color.a * g).min(1.0)),
        blur_radius: halo.blur_radius * g.sqrt(),
        ..halo
    })
}

/// The barrel coefficients `(k1, k2)` the renderer + hit-testing use for a given
/// warp amount — kept here so geometry stays in sync with the shader's scaling.
pub fn warp_coeffs(amount: f32) -> (f32, f32) {
    (amount * 0.14, amount * 0.06)
}

/// The grid font a crawl-mode pane renders in: a libre News-Gothic clone (SIL
/// OFL), the closest freely-licensable match to the iconic crawl typeface. The
/// TTF is bundled and registered at startup (see `main`); `grid_font` swaps to
/// it (italic) when [`Theme::crawl`] is on.
pub const CRAWL_FONT_FAMILY: &str = "News Cycle";

/// Crawl knob ranges (degrees / ratio). Defaults are the look a fresh crawl
/// turns on at: a gentle 12° vergence and a classic 2.5× near:far height.
pub const CRAWL_ANGLE_MIN: f32 = 2.0;
pub const CRAWL_ANGLE_MAX: f32 = 59.0;
pub const CRAWL_ANGLE_DEFAULT: f32 = 12.0;
pub const CRAWL_DEPTH_MIN: f32 = 0.05;
pub const CRAWL_DEPTH_MAX: f32 = 15.0;
pub const CRAWL_DEPTH_DEFAULT: f32 = 2.5;

/// The crawl perspective coefficients the renderer warps each tube by, for a
/// given angle (degrees) and depth ratio — kept here so the geometry stays in
/// sync with the shader's inverse map (`fs_crt` in `crt_pass.wgsl`):
/// - `a` = top-edge width ratio (`1` = no horizontal taper, smaller = sides
///   converge harder toward the top). Driven by `angle`.
/// - `d` = depth ratio = text height at the BOTTOM ÷ at the TOP (`>1` classic,
///   `1` = no vertical foreshortening). Passed straight through, clamped.
pub fn crawl_coeffs(angle_deg: f32, depth: f32) -> (f32, f32) {
    let a = (1.0
        - 1.3
            * angle_deg
                .clamp(CRAWL_ANGLE_MIN, CRAWL_ANGLE_MAX)
                .to_radians()
                .sin())
    .clamp(0.2, 1.0);
    let d = depth.clamp(CRAWL_DEPTH_MIN, CRAWL_DEPTH_MAX);
    (a, d)
}

/// Monotonic counter bumped whenever a global input to [`resolve`] changes that a
/// `ThemeChoice` does NOT itself carry — the custom theme (hot-reload) or the
/// tracking override. Per-pane theme memos key on this (plus the choice/mode) so
/// they recompute exactly when an input changed and can never serve a stale look.
#[derive(Default)]
pub struct ThemeGen(pub u64);
impl Global for ThemeGen {}

/// Current theme generation (0 if never bumped).
pub fn theme_gen(cx: &App) -> u64 {
    cx.try_global::<ThemeGen>().map(|g| g.0).unwrap_or(0)
}
fn bump_theme_gen(cx: &mut App) {
    let n = theme_gen(cx).wrapping_add(1);
    cx.set_global(ThemeGen(n));
}

/// The desktop's palettes were re-read ([`crate::palette::init`]'s watcher): a
/// theme installed, removed, hidden or retuned. Every scope that borrows one
/// re-resolves — the per-pane memos through the generation, the cabinet here —
/// so a retuned theme repaints whatever is wearing it, and the pickers redraw
/// with the new list.
pub fn palettes_changed(cx: &mut App) {
    bump_theme_gen(cx);
    let outer = outer_choice(cx);
    let th = resolve(cx, &outer);
    cx.set_global(ActiveTheme(th));
    cx.refresh_windows();
}

/// PAINT mode — the palette overlay raised over EVERY pane at once by the
/// control socket (`terminal-delight ctl paint …`, wired to the Omarchy bar's
/// palette widget) and dismissed by Esc or a second toggle. App-global rather
/// than per-pane state on purpose: one process owns one window, the ctl
/// surface addresses processes, and "the wall is being painted" is a statement
/// about the window, not any single pane.
#[derive(Default)]
pub struct PaintMode(pub bool);
impl Global for PaintMode {}

/// Is the paint overlay up?
pub fn paint_mode(cx: &App) -> bool {
    cx.try_global::<PaintMode>().map(|p| p.0).unwrap_or(false)
}

/// Raise/dismiss the paint overlay; repaints every window on a real change.
///
/// Raising it re-reads the favourites file. That is the one moment the list is
/// looked at, so it is the only moment worth paying a stat for — and it means a
/// hand-edit, or a star made in another window, is live without a restart.
pub fn set_paint_mode(cx: &mut App, on: bool) {
    if paint_mode(cx) != on {
        if on {
            crate::fav::reload(cx);
            // …and it opens aimed at the pane you are in. The aim is a gesture
            // inside one raising of the overlay, never a preference: an overlay
            // that came back up still pointing at the cabinet would paint the
            // window on the first letter of a session that meant to paint a pane.
            cx.set_global(PaintAim(Target::Pane));
        }
        cx.set_global(PaintMode(on));
        cx.refresh_windows();
    }
}

/// Which SHELF the paint overlay is showing. App-global for the same reason
/// [`PaintMode`] is — you flip the shelf once and every pane's overlay turns
/// with you, so a wall can be painted from one vocabulary in one pass.
///
/// Held as a NAME, never an index. The favourites shelf can be absent (nothing
/// starred that this desktop offers), so an index would have to mean "the
/// second one that exists" — a number that is silently wrong the moment a
/// favourite is starred.
///
/// There were three shelves. The middle one, Terminal Delight's own COLOUR SETS,
/// went on 2026-10-16 — Parker: *"TD themes suck! Omarchy themes are GOLD… Do
/// away with the COLOUR SETS painter"*. The sets still load from saved state, so
/// a pane wearing one keeps it; they are simply no longer offered.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Shelf {
    /// The user's own shortlist of Omarchy themes ([`crate::fav`]). First, and
    /// the default, because it is the shelf that gets worn.
    #[default]
    Favourites,
    /// The desktop's themes, as Omarchy's own picker lists them
    /// ([`crate::palette::offered`]). Always present: TD carries palettes of
    /// its own, so there is always somewhere to stand.
    Palettes,
}

impl Shelf {
    /// The pill's text, in the reader's language. Drawn and never stored or
    /// matched, so it reads the language pack directly.
    pub fn label(self) -> &'static str {
        let t = &crate::lang::current().strings().parts;
        match self {
            Shelf::Favourites => t.theme_shelf_favourites,
            Shelf::Palettes => t.theme_shelf_omarchy,
        }
    }
}

#[derive(Default)]
pub struct PaintShelf(pub Shelf);
impl Global for PaintShelf {}

/// The shelves this desktop can actually show, in cycle order.
///
/// A favourites shelf with nothing on it is OMITTED rather than shown empty —
/// an empty shelf you can still land on reads as a bug. `Palettes` is
/// unconditional, so the result is never empty and callers may index `[0]`.
pub fn shelves(cx: &App) -> Vec<Shelf> {
    let mut v = Vec::with_capacity(2);
    if crate::fav::any_visible(cx) {
        v.push(Shelf::Favourites);
    }
    v.push(Shelf::Palettes);
    v
}

/// The shelf the paint overlay is on. A stored shelf that has since gone away —
/// the last favourite unstarred while the overlay was up — falls back to the
/// first visible one rather than to a clamped number.
pub fn paint_shelf(cx: &App) -> Shelf {
    let visible = shelves(cx);
    let current = cx
        .try_global::<PaintShelf>()
        .map(|s| s.0)
        .unwrap_or_default();
    if visible.contains(&current) {
        current
    } else {
        visible[0]
    }
}

/// Step the paint shelf by `delta`, wrapping. A no-op when there is only one.
pub fn cycle_paint_shelf(cx: &mut App, delta: i8) {
    let visible = shelves(cx);
    if visible.len() < 2 {
        return;
    }
    let at = visible
        .iter()
        .position(|s| *s == paint_shelf(cx))
        .unwrap_or(0) as i16;
    let next = (at + i16::from(delta)).rem_euclid(visible.len() as i16) as usize;
    set_paint_shelf(cx, visible[next]);
}

/// Show a shelf (a click on its pill, or `f`); an ask for one this desktop
/// isn't showing is ignored rather than redirected, so a stale click can't
/// silently land on the wrong shelf.
pub fn set_paint_shelf(cx: &mut App, s: Shelf) {
    if shelves(cx).contains(&s) && s != paint_shelf(cx) {
        cx.set_global(PaintShelf(s));
        cx.refresh_windows();
    }
}

/// WHICH SCOPE the raised paint overlay is aimed at.
///
/// The overlay covers two surfaces at once: the WALL of panes, each drawing its
/// own card, and the OUTER cabinet, whose card hangs from the top of the window.
/// Only one of them can own the letters, so this is what says which — the
/// spotlight in the overlay and the target here are one fact, exactly as the
/// focused pane and the lit card already were.
///
/// App-global for the same reason [`PaintShelf`] is: one process owns one
/// window, and "the cabinet is being painted" is a statement about the window
/// rather than about any single pane in it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Target {
    /// The focused pane — where the overlay has always aimed.
    #[default]
    Pane,
    /// The cabinet the panes sit in: mother bar, left bar, status bar, bezel.
    Outer,
}

#[derive(Default)]
pub struct PaintAim(pub Target);
impl Global for PaintAim {}

/// What the letters will paint.
pub fn paint_target(cx: &App) -> Target {
    cx.try_global::<PaintAim>().map(|t| t.0).unwrap_or_default()
}

/// Aim the overlay. Repaints every window on a real change: the wall's spotlight
/// and the outer card's are the same decision drawn twice, so both have to be
/// redrawn together or the overlay would show two lit targets.
pub fn set_paint_target(cx: &mut App, t: Target) {
    if paint_target(cx) != t {
        cx.set_global(PaintAim(t));
        cx.refresh_windows();
    }
}

/// Map the three normalised tracking dials to concrete `Theme` fields:
/// intensity 0..1, speed (high = faster roll = shorter period, 60→6), size →
/// sweep 1..30.
pub fn apply_tracking(th: &mut Theme, dial: [f32; 3]) {
    let [i, sp, sz] = dial;
    th.tracking = i.clamp(0.0, 1.0);
    th.tracking_period = (60.0 - sp.clamp(0.0, 1.0) * 54.0).max(2.0);
    th.tracking_sweep = (1.0 + sz.clamp(0.0, 1.0) * 29.0).max(1.0);
}

/// The current effective tracking dials for a resolved theme, as normalised
/// `0..1` — `th`'s own values inverted back to dial space. Lets a slider start
/// from where the look currently is (warp/tracking are resolved per-pane into
/// `th`, so this reflects the scope already in effect).
pub fn tracking_dials_of(th: &Theme) -> [f32; 3] {
    [
        th.tracking.clamp(0.0, 1.0),
        ((60.0 - th.tracking_period) / 54.0).clamp(0.0, 1.0),
        ((th.tracking_sweep - 1.0) / 29.0).clamp(0.0, 1.0),
    ]
}

fn hex(value: &str) -> Option<Hsla> {
    let v = value.trim().trim_start_matches('#');
    if v.len() != 6 {
        return None;
    }
    u32::from_str_radix(v, 16).ok().map(|c| rgb(c).into())
}

/// Every colour a [`Theme`] carries, after defaulting and derivation. Shared by
/// [`parse`] and [`overlay_palette`] so a palette file resolves by exactly the
/// same rules a full theme file does — including the derived cursor, complement
/// and human colours, which follow the accent and so must be recomputed whenever
/// the accent is repainted.
struct ResolvedColors {
    bg: Hsla,
    surface: Hsla,
    text: Hsla,
    accent: Hsla,
    complement: Hsla,
    human: Hsla,
    faint: Hsla,
    cursor: Hsla,
    ansi: [Hsla; 16],
}

fn resolve_colors(c: &FileColors) -> Result<ResolvedColors, String> {
    let need = |s: &String, what: &str| hex(s).ok_or(format!("bad color for {what}: {s}"));
    if c.ansi.len() != 16 {
        return Err(format!(
            "colors.ansi must have 16 entries, got {}",
            c.ansi.len()
        ));
    }
    let mut ansi = [Hsla::default(); 16];
    for (i, s) in c.ansi.iter().enumerate() {
        ansi[i] = need(s, &format!("ansi[{i}]"))?;
    }
    let accent = need(&c.accent, "accent")?;
    Ok(ResolvedColors {
        bg: need(&c.bg, "bg")?,
        surface: need(&c.surface, "surface")?,
        text: need(&c.text, "text")?,
        accent,
        // Default complement = the accent's opposite hue; resolve() may restate it
        // from the active dynamic or an explicit `C` override.
        complement: Hsla {
            h: (accent.h + 0.5).rem_euclid(1.0),
            ..accent
        },
        // Default human (your-input) colour: a bright, lively complement so the
        // user's turns pop against the agent's text. A theme file may override it.
        human: c.human.as_ref().and_then(|s| hex(s)).unwrap_or(Hsla {
            h: (accent.h + 0.5).rem_euclid(1.0),
            s: (accent.s * 0.8).clamp(0.45, 0.85),
            l: 0.76,
            a: 1.0,
        }),
        faint: need(&c.faint, "faint")?,
        cursor: c.cursor.as_ref().and_then(|s| hex(s)).unwrap_or(accent),
        ansi,
    })
}

/// Repaint `base` from a palette file, keeping everything that is not colour.
///
/// The palette owns the `[colors]` table, and the label (`name`/`icon`) when it
/// carries one. `[effects]` and `[font]` are whatever `base` said — that is the
/// separation the overlay exists for. Without it a generated colours-only file
/// resets scanlines, bloom, curvature and flicker to their defaults every time
/// it is rewritten, because [`FileEffects`] is `#[serde(default)]` with every
/// field optional; the terminal's whole visual identity would be a casualty of
/// changing colour.
pub(crate) fn overlay_palette(base: &Theme, source: &str) -> Result<Theme, String> {
    let file: PaletteFile = toml::from_str(source).map_err(|e| e.to_string())?;
    let c = resolve_colors(&file.colors)?;
    let mut theme = base.clone();
    if let Some(name) = file.name {
        theme.name = name;
    }
    if let Some(icon) = file.icon {
        theme.icon = icon;
    }
    theme.bg = c.bg;
    theme.surface = c.surface;
    theme.text = c.text;
    theme.accent = c.accent;
    theme.complement = c.complement;
    theme.human = c.human;
    theme.faint = c.faint;
    theme.cursor = c.cursor;
    theme.ansi = c.ansi;
    Ok(theme)
}

pub(crate) fn parse(source: &str) -> Result<Theme, String> {
    let file: ThemeFile = toml::from_str(source).map_err(|e| e.to_string())?;
    let c = resolve_colors(&file.colors)?;
    let name = file.name.unwrap_or_else(|| "unnamed".into());
    let default_screen_glare = if name == "hacker" { 0.42 } else { 0.0 };
    Ok(Theme {
        terminal_light: TerminalLightPreset::for_design(&name),
        name,
        icon: file.icon.unwrap_or_else(|| "◈".into()),
        skin: file.skin.or_else(|| Some("ops".into())),
        ui: file.ui.or_else(|| Some(crate::uiconfig::STANDARD.into())),
        look: file.look,
        bg: c.bg,
        field_background: None,
        surface: c.surface,
        text: c.text,
        accent: c.accent,
        complement: c.complement,
        human: c.human,
        faint: c.faint,
        cursor: c.cursor,
        ansi: c.ansi,
        program_ansi: false,
        color_mode: ColorMode::default(),
        syntax: false,
        syntax_scheme: SyntaxScheme::Code,
        note_paper: NotePaper::Contrast,
        grade: Grade::default(),
        scanline_opacity: file.effects.scanline_opacity.unwrap_or(0.).clamp(0., 0.6),
        scanline_step: file.effects.scanline_step.unwrap_or(4.).max(2.),
        vignette: file.effects.vignette.unwrap_or(0.).clamp(0., 1.),
        glow: file.effects.glow.unwrap_or(0.).clamp(0., 1.),
        bloom: file.effects.bloom.unwrap_or(0.).clamp(0., 1.),
        tracking: file.effects.tracking.unwrap_or(0.).clamp(0., 1.),
        tracking_period: file.effects.tracking_period.unwrap_or(14.).clamp(2., 120.),
        tracking_sweep: file.effects.tracking_sweep.unwrap_or(7.).clamp(1., 30.),
        // Resolved per-pane from the scope's Grade::warp in resolve(); the base
        // theme is flat until then.
        warp: 0.0,
        // Resolved per-pane from the scope's Grade in resolve(); off by default.
        crawl: false,
        crawl_angle: CRAWL_ANGLE_DEFAULT,
        crawl_depth: CRAWL_DEPTH_DEFAULT,
        // A theme file is the tube as authored; whether it is switched on is
        // the scope's grade, applied in resolve().
        crt: true,
        flicker: file.effects.flicker.unwrap_or(0.).clamp(0., 1.),
        jiggle: file.effects.jiggle.unwrap_or(0.).clamp(0., 1.),
        screen_glare: file
            .effects
            .screen_glare
            .unwrap_or(default_screen_glare)
            .clamp(0., 1.),
        bezel: file.effects.bezel.unwrap_or(0.).clamp(0., 1.),
        letter_glow: file.effects.letter_glow.unwrap_or(0.).clamp(0., 1.),
        // A theme that names no font wears the desktop's: whatever Omarchy has
        // pointed `monospace` at, which is what every other terminal on this
        // machine is already using. An explicit `family =` in the theme file
        // still wins — see [`crate::pane::default_font_family`].
        font_family: file
            .font
            .family
            .unwrap_or_else(crate::pane::default_font_family),
        font_size: file.font.size.unwrap_or(14.).clamp(8., 32.),
        cell_h: file.font.cell_height.unwrap_or(20.).clamp(10., 48.),
    })
}

// theme_path/open_in_default_app/init live after the tests by design.
#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn field_colour_distinguishes_inheritance_from_black_and_round_trips() {
        let absent: Grade = toml::from_str("").unwrap();
        assert_eq!(absent.field_colour, None);
        assert!(!toml::to_string(&absent).unwrap().contains("field_colour"));
        let mut chosen = absent;
        chosen.set(GradeKey::FieldColour, 0.);
        let source = toml::to_string(&chosen).unwrap();
        let restored: Grade = toml::from_str(&source).unwrap();
        assert_eq!(restored.field_colour, Some(0.));
        assert!(!GradeChannel::FieldColour.same(&absent, &restored));
        chosen.set(GradeKey::FieldColour, f32::NAN);
        assert_eq!(chosen.field_colour, Some(0.));
        chosen.set(GradeKey::FieldColour, 2.);
        assert_eq!(chosen.field_colour, Some(1.));
        assert_eq!(chosen.reset_gauges().field_colour, None);
    }

    #[test]
    fn approved_light_presets_survive_palette_relabeling_and_flat_glass() {
        let grade = Grade::default();
        let mut intrusive = parse(include_str!("../themes/intrusive.toml")).unwrap();
        assert_eq!(intrusive.terminal_light, TerminalLightPreset::Intrusive);
        intrusive = overlay_palette(&intrusive, include_str!("../themes/hacker.toml")).unwrap();
        assert_eq!(intrusive.name, "hacker");
        flatten_tube(&mut intrusive);
        assert_eq!(intrusive.terminal_light, TerminalLightPreset::Intrusive);
        assert_eq!(grade.image_glow_at_edge(intrusive.terminal_light), 0.37);
        assert_eq!(grade.inactive_text_at_edge(intrusive.terminal_light), 0.52);
        assert_eq!(
            grade.image_glow_at_edge(TerminalLightPreset::Standard),
            0.20
        );
        assert_eq!(
            grade.inactive_text_at_edge(TerminalLightPreset::Standard),
            0.45
        );
        assert_eq!(grade.inactive_image_glow_at_edge(), 1.0);
        assert_eq!(grade.afterglow_ms_at_edge(), 220.0);
        let pinned = Grade {
            image_glow: Some(0.12),
            inactive_text: Some(0.31),
            ..grade
        };
        assert_eq!(pinned.image_glow_at_edge(intrusive.terminal_light), 0.12);
        assert_eq!(pinned.inactive_text_at_edge(intrusive.terminal_light), 0.31);
        assert_eq!(
            pinned.image_glow_at_edge(TerminalLightPreset::Standard),
            0.12
        );
    }

    #[test]
    fn every_bundled_palette_preserves_lighting_defaults_pins_and_zero() {
        let palettes = crate::palette::shipped_ids()
            .map(|id| {
                (
                    id,
                    crate::palette::bundled_toml(id).expect("bundled palette"),
                )
            })
            .collect::<Vec<_>>();
        assert!(!palettes.is_empty());
        for (design, source) in BUILTIN_THEMES {
            let base = parse(source).unwrap();
            let expected = match *design {
                "intrusive" => (0.37, 0.52),
                CLEAN => (0.0, 0.45),
                _ => (0.20, 0.45),
            };
            for (id, palette) in &palettes {
                for flat in [false, true] {
                    let mut painted = overlay_palette(&base, palette).unwrap();
                    if flat {
                        flatten_tube(&mut painted);
                    }
                    let case = format!("{design}/{id}/flat={flat}");
                    let absent = Grade::neutral();
                    assert_eq!(
                        absent.image_glow_at_edge(painted.terminal_light),
                        expected.0,
                        "{case}"
                    );
                    assert_eq!(
                        absent.inactive_text_at_edge(painted.terminal_light),
                        expected.1,
                        "{case}"
                    );
                    assert_eq!(absent.inactive_image_glow_at_edge(), 1.0, "{case}");
                    assert_eq!(absent.afterglow_ms_at_edge(), 220.0, "{case}");
                    assert_eq!(
                        absent.image_glow, None,
                        "resolution materialized an absent value: {case}"
                    );

                    let mut outer = Grade::neutral();
                    outer.image_glow = Some(0.73);
                    outer.inactive_image_glow = Some(0.81);
                    outer.inactive_text = Some(0.62);
                    outer.afterglow_ms = Some(900.0);
                    let mut own = Grade::neutral();
                    own.image_glow = Some(0.0);
                    own.inactive_image_glow = Some(0.0);
                    own.inactive_text = Some(0.0);
                    own.afterglow_ms = Some(0.0);
                    let encoded = toml::to_string(&own).unwrap();
                    let restored: Grade = toml::from_str(&encoded).unwrap();
                    let followed = GradePins::NONE.merge(outer, restored);
                    assert_eq!(followed.image_glow, Some(0.73), "{case}");
                    assert_eq!(followed.inactive_image_glow, Some(0.81), "{case}");
                    assert_eq!(followed.inactive_text, Some(0.62), "{case}");
                    assert_eq!(followed.afterglow_ms, Some(900.0), "{case}");
                    let pinned = GradePins::all().merge(outer, restored);
                    assert_eq!(
                        pinned.letter_glow_for_focus(true, painted.terminal_light),
                        0.0,
                        "{case}"
                    );
                    assert_eq!(
                        pinned.letter_glow_for_focus(false, painted.terminal_light),
                        0.0,
                        "{case}"
                    );
                    assert_eq!(
                        pinned.text_for_focus(false, painted.terminal_light),
                        0.0,
                        "{case}"
                    );
                    assert_eq!(pinned.afterglow_ms_at_edge(), 0.0, "{case}");
                }
            }
        }
    }

    #[test]
    fn focus_light_defaults_are_effective_values_without_inventing_settings() {
        let grade = Grade::default();
        assert_eq!(
            grade.letter_glow_for_focus(true, TerminalLightPreset::Standard),
            0.20
        );
        assert_eq!(
            grade.letter_glow_for_focus(false, TerminalLightPreset::Standard),
            1.0
        );
        assert_eq!(
            grade.inactive_text_at_edge(TerminalLightPreset::Standard),
            0.45
        );
        assert_eq!(grade.afterglow_ms_at_edge(), 220.0);
        assert_eq!(
            grade.text_for_focus(true, TerminalLightPreset::Standard),
            grade.text
        );
        assert!(
            (grade.text_for_focus(false, TerminalLightPreset::Standard) - grade.text * 0.45).abs()
                < 0.0001
        );
        assert!(!toml::to_string(&grade).unwrap().contains("afterglow_ms"));
        assert_eq!(grade.image_glow, None);
        assert_eq!(grade.inactive_image_glow, None);
    }

    #[test]
    fn light_only_changes_prevent_the_entire_grade_from_being_omitted() {
        for key in [
            GradeKey::ImageGlow,
            GradeKey::InactiveImageGlow,
            GradeKey::InactiveText,
            GradeKey::AfterglowMs,
        ] {
            let mut grade = Grade::default();
            assert!(grade.is_default());
            grade.set(key, 0.0);
            assert!(
                !grade.is_default(),
                "explicit zero for {key:?} must persist"
            );
            let encoded = toml::to_string(&grade).unwrap();
            let restored: Grade = toml::from_str(&encoded).unwrap();
            assert_eq!(restored.get(key), Some(0.0));
        }
    }

    #[test]
    fn inactive_and_afterglow_settings_pin_independently_and_reset_to_defaults() {
        let mut outer = Grade::default();
        outer.set(GradeKey::InactiveImageGlow, 0.9);
        outer.set(GradeKey::InactiveText, 0.4);
        outer.set(GradeKey::AfterglowMs, 500.0);
        let mut own = Grade::default();
        own.set(GradeKey::AfterglowMs, 0.0);
        let merged = GradePins::only(GradeChannel::AfterglowMs).merge(outer, own);
        assert_eq!(merged.inactive_image_glow, Some(0.9));
        assert_eq!(merged.inactive_text, Some(0.4));
        assert_eq!(merged.afterglow_ms, Some(0.0));
        assert_eq!(merged.reset_gauges().afterglow_ms, None);
        own.set(GradeKey::AfterglowMs, 9000.0);
        assert_eq!(own.afterglow_ms, Some(1200.0));
        own.set(GradeKey::AfterglowMs, f32::NAN);
        assert_eq!(own.afterglow_ms, Some(1200.0));
    }

    #[test]
    fn chalk_material_is_not_offered_as_a_colour_design() {
        assert!(!builtin_ids().iter().any(|id| id.starts_with("chalk")));
        for id in ["chalk-flower", "chalk-night"] {
            let mut saved = serde_json::to_value(ThemeChoice::default()).unwrap();
            saved["id"] = id.into();
            let restored: ThemeChoice = serde_json::from_value(saved).unwrap();
            assert_eq!(restored.id, "hacker");
        }
    }

    #[test]
    fn a_saved_field_or_tactical_design_comes_back_as_hacker() {
        for retired in ["field-command", "tactical-overdrive"] {
            assert!(!builtin_ids().contains(&retired));
            let mut saved = serde_json::to_value(ThemeChoice::default()).unwrap();
            saved["id"] = retired.into();
            let restored: ThemeChoice = serde_json::from_value(saved).unwrap();
            assert_eq!(restored.id, "hacker", "{retired}");
            // A pane's own pinned group is saved separately from the outer
            // choice, and has to come back the same way.
            let mut group = serde_json::to_value(ThemeGroup::of(&ThemeChoice::default())).unwrap();
            group["id"] = retired.into();
            let restored: ThemeGroup = serde_json::from_value(group).unwrap();
            assert_eq!(restored.id, "hacker", "{retired}");
        }
        for id in builtin_ids() {
            let mut saved = serde_json::to_value(ThemeChoice::default()).unwrap();
            saved["id"] = id.into();
            let restored: ThemeChoice = serde_json::from_value(saved).unwrap();
            assert_eq!(
                restored.id, id,
                "a design still offered reads back as itself"
            );
        }
    }

    /// Quiet was folded into Clean. A window or a pane saved wearing it comes
    /// back wearing Clean, not the custom file nobody chose.
    #[test]
    fn a_saved_quiet_design_comes_back_as_clean() {
        assert!(!builtin_ids().contains(&"quiet-command"));
        assert!(builtin_ids().contains(&CLEAN));
        let mut saved = serde_json::to_value(ThemeChoice::default()).unwrap();
        saved["id"] = "quiet-command".into();
        let restored: ThemeChoice = serde_json::from_value(saved).unwrap();
        assert_eq!(restored.id, CLEAN);
        let mut group = serde_json::to_value(ThemeGroup::of(&ThemeChoice::default())).unwrap();
        group["id"] = "quiet-command".into();
        let restored: ThemeGroup = serde_json::from_value(group).unwrap();
        assert_eq!(restored.id, CLEAN);
    }

    /// Clean asks for its own trim and its own UI set, and lights nothing.
    #[test]
    fn clean_asks_for_its_trim_and_its_ui_set() {
        let th = parse(CLEAN_THEME_TOML).unwrap();
        assert_eq!(th.skin.as_deref(), Some("clean"));
        assert_eq!(th.ui.as_deref(), Some("clean"));
        assert_eq!(th.terminal_light, TerminalLightPreset::Clean);
        assert_eq!(th.glow, 0.0);
        let hacker = parse(DEFAULT_THEME_TOML).unwrap();
        assert_eq!(
            hacker.ui.as_deref(),
            Some(crate::uiconfig::STANDARD),
            "a design without its own UI preference uses Standard"
        );
    }

    /// While Clean is worn it holds the tube and every light off, whatever the
    /// dials say; the scope's own grade keeps them, so the next design gets
    /// them back unchanged.
    #[gpui::test]
    fn clean_holds_the_tube_and_the_light_off_and_keeps_the_dials(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::palette::init_shipped(cx);
            init_embedded(cx, house_outer());
            let mut lit = house_outer();
            lit.id = CLEAN.into();
            lit.grade.crt = true;
            lit.grade.image_glow = Some(0.6);
            lit.grade.phosphor = 2.5;
            lit.grade.doc_glow = Some(3.0);
            lit.grade.cursor_linger_ms = Some(200.0);
            lit.grade.cursor_trail = Some(CursorTrail::first());
            let held = resolve(cx, &lit);
            assert!(!held.crt, "the tube is held off");
            assert_eq!(held.warp, 0.0);
            assert_eq!(held.scanline_opacity, 0.0);
            for focused in [true, false] {
                assert_eq!(
                    held.grade
                        .letter_glow_for_focus(focused, held.terminal_light),
                    0.0,
                    "no light on the letters, focused={focused}"
                );
                let linger = held.grade.linger_for_focus(focused);
                assert_eq!((linger.cursor_ms, linger.off_cursor_ms), (0.0, 0.0));
            }
            assert_eq!(held.grade.phosphor, 0.0, "no halo on lit borders");
            assert_eq!(
                held.grade.doc_glow_at_edge(),
                0.0,
                "nor round the floating document, on its own dial or not"
            );
            assert_eq!(held.glow, 0.0, "no bloom on cards or the frame");
            assert_eq!(
                held.grade.cursor_trail, None,
                "no afterimage behind the cursor"
            );
            assert_eq!(lit.grade.image_glow, Some(0.6), "the dial is kept");

            let hacker = ThemeChoice {
                id: "hacker".into(),
                ..lit.clone()
            };
            let on = resolve(cx, &hacker);
            assert!(on.crt && on.warp > 0.0, "the tube comes back as it was");
            assert!((on.grade.letter_glow_for_focus(true, on.terminal_light) - 0.6).abs() < 1e-6);
            assert_eq!(on.grade.phosphor, 2.5);
            assert_eq!(
                on.grade.cursor_trail,
                Some(CursorTrail::first()),
                "and the trail"
            );
        });
    }

    /// The approved shipping settings: Clean has its own, Deco its own skin, and
    /// every other design Ops.
    #[test]
    fn designs_ship_their_skin_and_ui() {
        for (id, src) in BUILTIN_THEMES {
            let th = parse(src).unwrap();
            let (skin, ui) = match *id {
                CLEAN => ("clean", crate::uiconfig::CLEAN),
                DECO => ("deco", crate::uiconfig::STANDARD),
                _ => ("ops", crate::uiconfig::STANDARD),
            };
            assert_eq!(th.skin.as_deref(), Some(skin), "{id} skin");
            assert_eq!(th.ui.as_deref(), Some(ui), "{id} UI");
        }
        // Custom files with no preference get the same defaults; an explicit
        // author preference still wins, just as a person's skin pin does.
        let custom = parse(&DEFAULT_THEME_TOML.replace("skin = \"ops\"", "")).unwrap();
        assert_eq!(custom.skin.as_deref(), Some("ops"));
        assert_eq!(custom.ui.as_deref(), Some(crate::uiconfig::STANDARD));
    }

    /// Letter glow is Intrusive's alone, and switching the tube off takes it
    /// away with the rest of the glass — a flat screen has no phosphor to
    /// bleed.
    #[test]
    fn only_intrusive_glows_its_letters_and_a_flat_tube_never_does() {
        for (id, src) in BUILTIN_THEMES {
            let th = parse(src).unwrap();
            if *id == "intrusive" {
                assert!(th.letter_glow > 0.5, "intrusive lost its glow");
            } else {
                assert_eq!(th.letter_glow, 0.0, "{id} glows its letters");
            }
        }
        let src = BUILTIN_THEMES
            .iter()
            .find(|(i, _)| *i == "intrusive")
            .unwrap()
            .1;
        let mut th = parse(src).unwrap();
        flatten_tube(&mut th);
        assert_eq!(th.letter_glow, 0.0, "a flat tube still bleeds");
    }

    /// Full inactive brightness is the active pane, whatever the text level,
    /// and the shipped look does not move.
    #[test]
    fn full_inactive_brightness_matches_the_active_pane() {
        let preset = TerminalLightPreset::Standard;
        let mut g = house_outer().grade;
        g.inactive_text = Some(0.37);
        let inactive = |g: &Grade| g.text_for_focus(false, preset);
        let shipped = inactive(&g);
        assert!(
            (shipped - g.text * 0.37).abs() < 1e-6,
            "unset keeps the level"
        );

        g.inactive_brightness = Some(INACTIVE_BRIGHTNESS);
        assert!(
            (inactive(&g) - shipped).abs() < 1e-6,
            "78% is the same place"
        );
        g.inactive_brightness = Some(0.3);
        assert!(
            (inactive(&g) - shipped).abs() < 1e-6,
            "dimming leaves the text"
        );

        g.inactive_brightness = Some(1.0);
        assert!((inactive(&g) - g.text_for_focus(true, preset)).abs() < 1e-6);
        let glow = |g: &Grade, focused| g.letter_glow_for_focus(focused, preset);
        assert!(
            (glow(&g, false) - glow(&g, true)).abs() < 1e-6,
            "and its glow"
        );
        g.inactive_brightness = None;
        assert_eq!(glow(&g, false), 1.0, "unset keeps the inactive glow");

        let mut last = shipped;
        for b in [0.82, 0.88, 0.94, 0.96, 1.0] {
            g.inactive_brightness = Some(b);
            assert!(inactive(&g) > last, "{b} must climb");
            last = inactive(&g);
        }
    }

    /// Opacity is unset until someone moves it: a solid field, nothing written
    /// to the file, and each dial answering for its own focus.
    #[test]
    fn a_panes_opacity_is_solid_until_a_dial_is_moved() {
        let house = house_outer().grade;
        assert_eq!(house.opacity_for_focus(true), 1.0);
        assert_eq!(house.opacity_for_focus(false), 1.0);
        assert!(!house.see_through());
        assert!(!toml::to_string(&house).unwrap().contains("opacity"));

        let mut g = house;
        g.set(GradeKey::InactiveOpacity, 0.4);
        assert_eq!(
            g.opacity_for_focus(true),
            1.0,
            "the focused pane is unmoved"
        );
        assert_eq!(g.opacity_for_focus(false), 0.4);
        assert!(g.see_through());
        g.set(GradeKey::ActiveOpacity, 0.7);
        assert_eq!(g.opacity_for_focus(true), 0.7);
        let back: Grade = toml::from_str(&toml::to_string(&g).unwrap()).unwrap();
        assert_eq!(back.opacity_for_focus(true), 0.7);
        assert_eq!(back.opacity_for_focus(false), 0.4);
    }

    /// Every shipped design says what its tube is, so one nobody has touched
    /// looks as designed whichever design was worn before it: only Clean ships
    /// the CRT off.
    #[test]
    fn every_design_declares_its_tube() {
        for (id, src) in BUILTIN_THEMES {
            let crt = parse(src).unwrap().look.crt;
            let want = *id != CLEAN;
            assert_eq!(crt, Some(want), "{id} must declare its tube in [look]");
        }
    }

    #[test]
    fn embedded_themes_parse_with_distinct_ids_and_icons() {
        let mut icons = vec![];
        for (id, src) in BUILTIN_THEMES {
            let th = parse(src).unwrap_or_else(|e| panic!("{id} failed to parse: {e}"));
            assert_eq!(&th.name, id, "theme file name must match registry id");
            icons.push(th.icon);
        }
        assert_eq!(BUILTIN_THEMES.len(), 4);
        // The tray is glyph-only, so two themes sharing an icon are two themes
        // nobody can tell apart. This test has always collected the icons; it now
        // also reads them, which is what its name has always claimed.
        let distinct: std::collections::HashSet<_> = icons.iter().collect();
        assert_eq!(
            distinct.len(),
            icons.len(),
            "two builtins share an icon: {icons:?}"
        );
    }

    #[test]
    fn named_sets_are_the_variants_the_desktop_ships() {
        // ONE vocabulary: this list is `variants.toml` in
        // omarchy-terminal-delight-tools, which installs
        // ~/.local/share/terminal-delight/palettes/<key>. If the desktop set
        // changes, this test is the place that says so out loud.
        let names: Vec<&str> = Dynamic::NAMED.iter().map(|d| d.label()).collect();
        assert_eq!(
            names,
            vec![
                "army",
                "badger",
                "cherry",
                "ember",
                "glacier",
                "nuclear",
                "pineapple",
                "retro",
                "tide",
                "violet",
                "wood",
            ],
            "NAMED must match the desktop variant set, in alphabetical (= key) order"
        );
    }

    #[test]
    fn invert_hsla_is_an_rgb_photo_negative() {
        let near = |got: Hsla, want_hex: &str| {
            let w = gpui::Rgba::from(hex(want_hex).unwrap());
            let g = gpui::Rgba::from(got);
            (g.r - w.r).abs() < 0.02 && (g.g - w.g).abs() < 0.02 && (g.b - w.b).abs() < 0.02
        };
        assert!(near(invert_hsla(hex("#000000").unwrap()), "#ffffff"));
        assert!(near(invert_hsla(hex("#ffffff").unwrap()), "#000000"));
        assert!(near(invert_hsla(hex("#ff0000").unwrap()), "#00ffff"));
        // arbitrary colour: 0x12→0xed, 0x34→0xcb, 0x56→0xa9
        assert!(near(invert_hsla(hex("#123456").unwrap()), "#edcba9"));
    }

    #[test]
    fn invert_theme_colours_flips_bg_and_is_an_involution() {
        let mut th = parse(DEFAULT_THEME_TOML).unwrap();
        let orig_bg = gpui::Rgba::from(th.bg);
        let was_dark = th.bg.l < 0.5;
        invert_theme_colours(&mut th);
        assert_ne!(was_dark, th.bg.l < 0.5, "bg lightness crosses the midpoint");
        // negating twice returns the original palette (1 − (1 − x) == x)
        invert_theme_colours(&mut th);
        let back = gpui::Rgba::from(th.bg);
        assert!((back.r - orig_bg.r).abs() < 0.02);
        assert!((back.g - orig_bg.g).abs() < 0.02);
        assert!((back.b - orig_bg.b).abs() < 0.02);
    }

    #[test]
    fn every_named_set_carries_a_parseable_signature() {
        // A tray set with no signature would click to a no-op (Plain-like) look;
        // every NAMED set must seed a real, parseable palette.
        for d in Dynamic::NAMED.iter() {
            let sig = d
                .signature()
                .unwrap_or_else(|| panic!("{} has no signature", d.label()));
            assert!(
                hex(sig.seed).is_some(),
                "{} seed {} does not parse",
                d.label(),
                sig.seed
            );
            // …and every named set must carry a legible tray swatch so the glyph
            // reads as its palette colour on the dark chip.
            let sw = d
                .swatch()
                .unwrap_or_else(|| panic!("{} has no swatch", d.label()));
            assert!(
                (0.55..=0.72).contains(&sw.l),
                "{} swatch lightness {} not in legible band",
                d.label(),
                sw.l
            );
        }
    }

    fn outer_named(id: &str, brightness: f32) -> ThemeChoice {
        ThemeChoice {
            id: id.into(),
            grade: Grade {
                brightness,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn pane_theme_inherits_each_group_independently() {
        let outer = outer_named("quiet-command", 0.8);
        // Inherit theme, but pin a divergent grade.
        let mut p = PaneTheme::default();
        p.set_grade(Grade {
            brightness: 0.2,
            ..Default::default()
        });
        let eff = p.effective(&outer);
        assert_eq!(eff.id, "quiet-command", "theme group still follows outer");
        assert!(!p.inherit_theme || (eff.grade.brightness - 0.2).abs() < 1e-6);
        assert!(
            (eff.grade.brightness - 0.2).abs() < 1e-6,
            "grade group uses the pane's own pin"
        );
        // Now also pin a divergent theme; both groups are the pane's own.
        p.set_theme(ThemeGroup {
            id: "hacker".into(),
            ..Default::default()
        });
        let eff = p.effective(&outer);
        assert_eq!(eff.id, "hacker");
        assert!((eff.grade.brightness - 0.2).abs() < 1e-6);
    }

    #[test]
    fn a_fresh_pane_owns_no_grade_channel_and_tracks_outer_live() {
        // THE RULE: outer is the default for every channel, and a pane's own
        // value sticks only where something set that channel HERE. A pane that
        // has never been dressed must therefore move when outer moves — the
        // whole point of the per-channel model.
        let p = PaneTheme::house();
        let mut outer = house_outer();
        outer.grade.brightness = 0.9;
        outer.grade.text_size = 1.8;
        let eff = p.effective(&outer);
        assert!((eff.grade.brightness - 0.9).abs() < 1e-6);
        assert!((eff.grade.text_size - 1.8).abs() < 1e-6);

        // ...and again, live, with no re-pinning in between.
        outer.grade.brightness = 0.1;
        assert!((p.effective(&outer).grade.brightness - 0.1).abs() < 1e-6);
    }

    #[test]
    fn setting_one_channel_pins_only_that_channel() {
        // One slider drag must not detach the other twelve. This is the defect
        // the group-level switch had: every write pinned the whole grade.
        let mut outer = house_outer();
        outer.grade.brightness = 0.9;
        let mut p = PaneTheme::house();

        let mut g = p.effective(&outer).grade;
        g.set(GradeKey::TextSize, 1.25);
        p.pin_grade(g, GradePins::only(GradeChannel::TextSize));

        assert_eq!(p.pins, GradePins::only(GradeChannel::TextSize));
        assert!(!p.follows_outer_grade(), "the pane owns something now");

        // the pinned channel is the pane's...
        outer.grade.text_size = 0.6;
        assert!((p.effective(&outer).grade.text_size - 1.25).abs() < 1e-6);
        // ...and every other channel still tracks outer, live.
        outer.grade.brightness = 0.2;
        assert!((p.effective(&outer).grade.brightness - 0.2).abs() < 1e-6);

        // A second gesture adds to the set rather than replacing it.
        let mut g = p.effective(&outer).grade;
        g.crawl = true;
        p.pin_grade(g, GradePins::only(GradeChannel::Crawl));
        assert!(p.pins.has(GradeChannel::TextSize) && p.pins.has(GradeChannel::Crawl));
        outer.grade.brightness = 0.7;
        assert!(
            (p.effective(&outer).grade.brightness - 0.7).abs() < 1e-6,
            "brightness was never set here, so it still follows"
        );
    }

    /// Both devices that can turn a wheel scrub at the same rate.
    ///
    /// A mouse reports detents and a touchpad reports pixels, and the pixel leg
    /// is the one that goes wrong quietly: an un-divided pixel delta crosses a
    /// whole channel in one flick, which reads as the dial being broken rather
    /// than as the units being wrong.
    #[test]
    fn a_wheel_notch_is_the_same_size_on_a_mouse_and_a_touchpad() {
        use gpui::{point, px, ScrollDelta};

        assert!((wheel_notches(ScrollDelta::Lines(point(0., 1.))) - 1.0).abs() < 1e-6);
        assert!((wheel_notches(ScrollDelta::Lines(point(0., -3.))) + 3.0).abs() < 1e-6);

        // 20px is one detent, so a 60px flick is three of them — the same three
        // a mouse would report as lines.
        assert!((wheel_notches(ScrollDelta::Pixels(point(px(0.), px(60.)))) - 3.0).abs() < 1e-6);
        assert!((wheel_notches(ScrollDelta::Pixels(point(px(0.), px(-20.)))) + 1.0).abs() < 1e-6);

        // Up is positive on both, which is what makes "scroll up = bigger" one
        // rule rather than two.
        assert!(wheel_notches(ScrollDelta::Lines(point(0., 1.))) > 0.0);
        assert!(wheel_notches(ScrollDelta::Pixels(point(px(0.), px(1.)))) > 0.0);

        // The horizontal axis is not a size gesture and must not leak into one.
        assert_eq!(wheel_notches(ScrollDelta::Lines(point(9., 0.))), 0.0);
    }

    /// A notch moves a channel by one step and stops at the channel's own ends.
    ///
    /// The stop returning the value it was GIVEN is the contract a caller reads
    /// to decide it has nothing to do — a pane compares the two before it pins
    /// the channel away from outer, so a nudge that silently returned the
    /// clamped-but-equal value as "changed" would detach panes at the edge of
    /// the range for no reason a person could see.
    #[test]
    fn a_wheel_notch_steps_one_step_and_stops_at_the_channels_own_ends() {
        let (ts_min, ts_max, _) = GradeKey::TextSize.range();
        let (sc_min, sc_max, _) = GradeKey::Scale.range();

        // One notch = one step, in either direction, on either channel.
        let step = GradeKey::WHEEL_STEP;
        assert!((GradeKey::TextSize.nudged(1.0, 1.0) - (1.0 + step)).abs() < 1e-6);
        assert!((GradeKey::TextSize.nudged(1.0, -1.0) - (1.0 - step)).abs() < 1e-6);
        assert!((GradeKey::Scale.nudged(1.0, 2.0) - (1.0 + 2.0 * step)).abs() < 1e-6);

        // A fractional notch (a touchpad mid-flick) moves a fraction of a step.
        assert!((GradeKey::TextSize.nudged(1.0, 0.5) - (1.0 + 0.5 * step)).abs() < 1e-6);

        // Each channel stops at its OWN end, not at a shared one — text size
        // reaches 2.0 where the menu bar stops at 1.6.
        assert!((GradeKey::TextSize.nudged(ts_max, 5.0) - ts_max).abs() < 1e-6);
        assert!((GradeKey::TextSize.nudged(ts_min, -5.0) - ts_min).abs() < 1e-6);
        assert!((GradeKey::Scale.nudged(sc_max, 5.0) - sc_max).abs() < 1e-6);
        assert!((GradeKey::Scale.nudged(sc_min, -5.0) - sc_min).abs() < 1e-6);
        assert!(
            ts_max > sc_max,
            "the two size channels are different dials with different reach; if \
             this ever stops being true the per-pane and outer scrubs have been \
             collapsed into one"
        );

        // At the stop the answer IS the input — the caller's "nothing changed".
        assert_eq!(GradeKey::TextSize.nudged(ts_max, 1.0), ts_max);
        assert_eq!(GradeKey::Scale.nudged(sc_min, -1.0), sc_min);

        // A wheel that did not turn changes nothing anywhere in the range.
        assert_eq!(GradeKey::TextSize.nudged(1.13, 0.0), 1.13);
    }

    /// Sizing ONE pane's text leaves every other dial on that pane following
    /// outer, and leaves the outer menu bar alone entirely.
    ///
    /// This is the whole point of the per-pane gesture: the pane the cursor is
    /// over gets bigger text, and nothing else in the window moves. `Scale` is
    /// checked by name because it is the channel the same chord drives on the
    /// cabinet — the one that would be hit if the two scrubs were ever wired to
    /// the same dial.
    #[test]
    fn sizing_one_panes_text_moves_nothing_else() {
        let mut outer = house_outer();
        outer.grade.text_size = 1.0;
        outer.grade.scale = 1.0;
        let mut p = PaneTheme::house();
        assert!(p.follows_outer_grade(), "a fresh pane owns no channel");

        // Three notches up, exactly as the pane's handler does it.
        let mut g = p.effective(&outer).grade;
        let next = GradeKey::TextSize.nudged(g.text_size, 3.0);
        g.set(GradeKey::TextSize, next);
        p.pin_grade(g, GradePins::only(GradeChannel::TextSize));

        let eff = p.effective(&outer);
        assert!((eff.grade.text_size - (1.0 + 3.0 * GradeKey::WHEEL_STEP)).abs() < 1e-6);
        assert!(
            (eff.grade.scale - 1.0).abs() < 1e-6,
            "the pane's chrome must not have moved — that is the cabinet's dial"
        );
        assert_eq!(p.pins, GradePins::only(GradeChannel::TextSize));

        // The cabinet is still free to move, and this pane still follows it
        // everywhere except the one channel a human sized here.
        outer.grade.scale = 1.4;
        outer.grade.text_size = 0.6;
        let eff = p.effective(&outer);
        assert!((eff.grade.scale - 1.4).abs() < 1e-6);
        assert!((eff.grade.text_size - 1.15).abs() < 1e-6);
    }

    /// A bench dial nobody has turned is UNSET, and unset follows the grid.
    ///
    /// This is the upgrade path and the reason the field is an `Option`. The
    /// two faces shared `text_size` until the dials were split, so every
    /// session already on disk describes a bench sized by the grid's dial and
    /// says nothing at all about a bench dial. Reading that silence as neutral
    /// would shrink every one of those benches back to config size the first
    /// time this build opened their session — a regression that looks exactly
    /// like a rendering bug and is nowhere in the diff that caused it.
    #[test]
    fn an_unset_bench_dial_follows_the_grid_and_a_turned_one_does_not() {
        // What a state file written before the split deserialises to: a grid
        // dial with a value on it, and no bench key at all.
        let stored: Grade = toml::from_str("text_size = 1.6").expect("an older grade");
        assert_eq!(stored.bench_size, None, "the field is simply absent");
        assert!(
            (stored.bench_gauge() - 1.6).abs() < 1e-6,
            "so the bench opens at the size that session was actually showing, \
             not at neutral"
        );
        assert!(
            (Grade::neutral().bench_gauge() - 1.0).abs() < 1e-6,
            "…and on a neutral grade that resolves to neutral, which is why \
             the collapse is safe to make HERE and nowhere earlier"
        );

        // Turning it splits the two, in both directions and for good.
        let mut g = stored;
        g.set(GradeKey::BenchSize, 0.9);
        assert_eq!(g.bench_size, Some(0.9));
        assert!((g.bench_gauge() - 0.9).abs() < 1e-6);
        g.set(GradeKey::TextSize, 1.2);
        assert!(
            (g.bench_gauge() - 0.9).abs() < 1e-6,
            "the grid moved and the bench did not — that is what split means"
        );

        // `get` reports the size the bench is DRAWN at, so the tray slider and
        // the MCP percent read the same number a person is looking at.
        assert!((g.get(GradeKey::BenchSize).unwrap() - 0.9).abs() < 1e-6);
        assert!((stored.get(GradeKey::BenchSize).unwrap() - 1.6).abs() < 1e-6);

        // Unset and "set to exactly what unset resolves to" are different
        // states, and nothing in the grade may confuse them.
        let mut same_number = Grade::default();
        same_number.set(GradeKey::BenchSize, Grade::default().text_size);
        assert_ne!(same_number, Grade::default());
        assert!(!same_number.is_default());
        assert!(
            !GradeChannel::BenchSize.same(&same_number, &Grade::default()),
            "a pane that dialled the bench to match the grid has still made a \
             choice, and un-pinning it later must put it back to FOLLOWING"
        );

        // Reset is an explicit "nothing here", and for this dial nothing means
        // following the grid again — not a 1.0 that would outlive the next
        // text-size change.
        assert_eq!(Grade::neutral().bench_size, None);
    }

    /// Three dials on a pane, three independent pins.
    ///
    /// ctrl+wheel resolves to the region under the pointer, so the header, the
    /// grid and the bench each have to be ownable on their own. A person who
    /// grew the bench has said nothing about the grid, and nothing about the
    /// cabinet the pane's header still follows.
    #[test]
    fn a_panes_three_regions_are_sized_independently() {
        let mut outer = house_outer();
        outer.grade.scale = 1.0;
        outer.grade.text_size = 1.0;
        outer.grade.bench_size = None; // this case starts before the two sizes split
        let mut p = PaneTheme::house();

        let turn = |p: &mut PaneTheme, outer: &ThemeChoice, key: GradeKey, notches: f32| {
            let mut g = p.effective(outer).grade;
            let next = key.nudged(g.get(key).unwrap(), notches);
            g.set(key, next);
            p.pin_grade(g, GradePins::only(key.into()));
        };

        // Grow the bench only.
        turn(&mut p, &outer, GradeKey::BenchSize, 4.0);
        let eff = p.effective(&outer);
        assert!((eff.grade.bench_gauge() - (1.0 + 4.0 * GradeKey::WHEEL_STEP)).abs() < 1e-6);
        assert!(
            (eff.grade.text_size - 1.0).abs() < 1e-6,
            "the grid did not move"
        );
        assert!(
            (eff.grade.scale - 1.0).abs() < 1e-6,
            "and neither did the header"
        );
        assert_eq!(p.pins, GradePins::only(GradeChannel::BenchSize));

        // Now the header only. This is the dial the outer cabinet also uses,
        // so owning it here is what lets ONE pane wear a bigger header.
        turn(&mut p, &outer, GradeKey::Scale, -2.0);
        let eff = p.effective(&outer);
        assert!((eff.grade.scale - (1.0 - 2.0 * GradeKey::WHEEL_STEP)).abs() < 1e-6);
        assert!((eff.grade.text_size - 1.0).abs() < 1e-6, "still the grid");
        assert!(p.pins.has(GradeChannel::Scale) && p.pins.has(GradeChannel::BenchSize));
        assert!(
            !p.pins.has(GradeChannel::TextSize),
            "the grid was never touched, so it is still following outer"
        );

        // …and it proves it by following.
        outer.grade.text_size = 1.8;
        outer.grade.scale = 1.5;
        let eff = p.effective(&outer);
        assert!(
            (eff.grade.text_size - 1.8).abs() < 1e-6,
            "the grid followed"
        );
        assert!(
            (eff.grade.scale - 0.9).abs() < 1e-6,
            "the header is this pane's own and ignored the cabinet"
        );
        assert!(
            (eff.grade.bench_gauge() - 1.2).abs() < 1e-6,
            "and the bench, once turned, does NOT chase the grid it used to \
             follow — that is the whole point of having split them"
        );
    }

    /// A pane stamped with the old birth theme is released on load; one that
    /// somebody actually dressed is left exactly alone.
    #[test]
    fn a_birth_stamped_theme_is_released_and_a_chosen_one_is_not() {
        let mut outer = house_outer();
        outer.id = "quiet".into();

        // born under the old rule: pinned to the house Wood group
        let mut born = PaneTheme {
            theme: Some(ThemeGroup::of(&house_terminal())),
            inherit_theme: false,
            ..Default::default()
        };
        born.release_birth_theme();
        assert!(
            born.follows_outer_theme(),
            "nobody chose that, so let it go"
        );
        assert_eq!(born.effective(&outer).id, "quiet");
        // and the Wood group is still retained, so a detach is where it was
        born.toggle_theme(&outer);
        assert_eq!(born.effective(&outer).dynamic, Dynamic::Wood);

        // dressed by a human: one field differs from birth, so it survives
        let mut dressed_group = ThemeGroup::of(&house_terminal());
        dressed_group.id = "tactical".into();
        let mut dressed = PaneTheme {
            theme: Some(dressed_group),
            inherit_theme: false,
            ..Default::default()
        };
        dressed.release_birth_theme();
        assert!(
            !dressed.follows_outer_theme(),
            "a chosen theme is untouched"
        );
        assert_eq!(dressed.effective(&outer).id, "tactical");
    }

    /// Passing the outer theme down re-attaches a detached pane WITHOUT eating
    /// its retained override: the pane wears outer immediately, and detaching
    /// again hands its own look back rather than freezing outer.
    #[test]
    fn pass_down_re_attaches_and_keeps_the_retained_override() {
        let mut outer = house_outer();
        outer.id = "quiet".into();

        let mut p = PaneTheme::default();
        let mut mine = ThemeGroup::of(&outer);
        mine.id = "hacker".into();
        p.set_theme(mine);
        assert!(!p.follows_outer_theme());
        assert_eq!(p.effective(&outer).id, "hacker");

        p.follow_theme();
        assert!(p.follows_outer_theme());
        assert_eq!(p.effective(&outer).id, "quiet", "it wears outer now");

        // and it is idempotent — the gesture hits every pane, following or not
        p.follow_theme();
        assert_eq!(p.effective(&outer).id, "quiet");

        p.toggle_theme(&outer);
        assert_eq!(
            p.effective(&outer).id,
            "hacker",
            "the pane's own theme survived the pass-down"
        );
    }

    #[test]
    fn legacy_group_detach_keeps_only_the_channels_that_differ_from_outer() {
        // An old state file's `inherit_grade = false` pinned all thirteen
        // channels whether or not a human touched them. Migration resolves it
        // against outer: identical channels were birth-copies and are released;
        // the divergences were dialled by somebody and stay.
        let mut outer = house_outer();
        outer.grade.brightness = 0.4;
        let own = Grade {
            brightness: 0.4, // == outer → a birth-copy, release it
            gamma: 0.25,     // != outer, != birth → somebody dialled this, keep it
            ..outer.grade
        };
        let mut p = PaneTheme {
            grade: Some(own),
            inherit_grade: Some(false),
            ..Default::default()
        };
        p.migrate_legacy_grade(&outer);

        assert_eq!(p.pins, GradePins::only(GradeChannel::Gamma));
        assert_eq!(p.inherit_grade, None, "the legacy switch is consumed");
        // The look is byte-identical the moment migration runs...
        let eff = p.effective(&outer);
        assert!((eff.grade.gamma - 0.25).abs() < 1e-6);
        assert!((eff.grade.brightness - 0.4).abs() < 1e-6);
        // ...but brightness now follows outer, where before it never would have.
        outer.grade.brightness = 0.05;
        assert!((p.effective(&outer).grade.brightness - 0.05).abs() < 1e-6);
        assert!(
            (p.effective(&outer).grade.gamma - 0.25).abs() < 1e-6,
            "the deliberate divergence survives"
        );
    }

    #[test]
    fn legacy_migration_releases_channels_still_sitting_at_their_birth_value() {
        // The other half of the provenance proof: a channel differing from outer
        // is NOT automatically human — the old constructor stamped the whole
        // house grade into every pane at birth, so a channel still holding that
        // stamp was never touched, however far outer has drifted from it.
        let mut outer = house_outer();
        outer.grade.brightness = 0.38; // the dim cabinet
        outer.grade.contrast = 0.21;
        let birth = house_terminal().grade; // brightness/contrast at neutral 0.5
        let own = Grade {
            brightness: 0.5, // == birth, != outer → untouched, release it
            contrast: 0.332, // != birth, != outer → hand-dialled, keep it
            ..birth
        };
        let mut p = PaneTheme {
            grade: Some(own),
            inherit_grade: Some(false),
            ..Default::default()
        };
        p.migrate_legacy_grade(&outer);

        assert_eq!(
            p.pins,
            GradePins::only(GradeChannel::Contrast),
            "only the channel that is neither outer's nor the birth stamp"
        );
        let eff = p.effective(&outer);
        assert!(
            (eff.grade.brightness - 0.38).abs() < 1e-6,
            "the untouched channel finally reaches the cabinet's value"
        );
        assert!(
            (eff.grade.contrast - 0.332).abs() < 1e-6,
            "the dialled one is the pane's own"
        );
    }

    #[test]
    fn legacy_inheriting_pane_migrates_to_owning_nothing() {
        // `inherit_grade = true` (or absent) already meant "follow outer" — it
        // must not acquire pins on the way through.
        let mut p = PaneTheme {
            grade: Some(Grade::neutral()),
            inherit_grade: Some(true),
            ..Default::default()
        };
        p.migrate_legacy_grade(&house_outer());
        assert!(p.follows_outer_grade() && p.inherit_grade.is_none());
    }

    #[test]
    fn follow_outer_parks_the_panes_own_channels_and_hands_them_back() {
        let mut outer = house_outer();
        outer.grade.gamma = 0.8;
        let mut p = PaneTheme::house();
        let mut g = p.effective(&outer).grade;
        g.set(GradeKey::Gamma, 0.1);
        p.pin_grade(g, GradePins::only(GradeChannel::Gamma));

        // Release: the pane owns nothing and wears outer whole.
        p.toggle_grade(&outer);
        assert!(p.follows_outer_grade());
        assert!((p.effective(&outer).grade.gamma - 0.8).abs() < 1e-6);

        // Re-detach: it gets back exactly the channel it had, not a freeze of
        // every channel outer happens to be showing.
        p.toggle_grade(&outer);
        assert_eq!(p.pins, GradePins::only(GradeChannel::Gamma));
        assert!((p.effective(&outer).grade.gamma - 0.1).abs() < 1e-6);
    }

    #[test]
    fn grade_pins_round_trip_by_name_and_ignore_unknown_channels() {
        let pins = GradePins::only(GradeChannel::TextSize);
        let wire = toml::to_string(&PaneTheme {
            pins,
            ..Default::default()
        })
        .unwrap();
        assert!(wire.contains("text_size"), "pinned by NAME: {wire}");
        let back: PaneTheme = toml::from_str(&wire).unwrap();
        assert_eq!(back.pins, pins);

        // An empty set is omitted entirely, so a pane that owns nothing writes
        // nothing — and a pin list from a newer build never bricks this one.
        let none = toml::to_string(&PaneTheme::default()).unwrap();
        assert!(
            !none.contains("pins"),
            "an empty pin set is skipped: {none}"
        );
        let future: PaneTheme = toml::from_str("pins = [\"warp\", \"hologram\"]").unwrap();
        assert_eq!(future.pins, GradePins::only(GradeChannel::Warp));
    }

    #[test]
    fn image_glow_keeps_unset_and_explicit_zero_distinct() {
        let old: Grade = toml::from_str("").unwrap();
        assert_eq!(old.image_glow, None);
        assert_eq!(old.get(GradeKey::ImageGlow), None);
        assert!(!toml::to_string(&old).unwrap().contains("image_glow"));
        let mut own = old;
        own.set(GradeKey::ImageGlow, 0.0);
        assert_eq!(own.image_glow, Some(0.0));
        let encoded = toml::to_string(&own).unwrap();
        assert!(encoded.contains("image_glow = 0.0"));
        assert_eq!(
            toml::from_str::<Grade>(&encoded).unwrap().image_glow,
            Some(0.0)
        );
        assert_eq!(old.image_glow_at_edge(TerminalLightPreset::Standard), 0.20);
        assert_eq!(own.image_glow_at_edge(TerminalLightPreset::Standard), 0.0);
        assert!(!GradeChannel::ImageGlow.same(&old, &own));
    }

    #[test]
    fn image_glow_can_follow_outer_or_pin_an_explicit_off() {
        let mut outer = Grade::neutral();
        outer.set(GradeKey::ImageGlow, 0.7);
        let mut own = Grade::neutral();
        own.set(GradeKey::ImageGlow, 0.0);
        assert_eq!(GradePins::NONE.merge(outer, own).image_glow, Some(0.7));
        let pins = GradePins::only(GradeChannel::ImageGlow);
        assert_eq!(pins.merge(outer, own).image_glow, Some(0.0));
        let encoded = toml::to_string(&own).unwrap();
        assert_eq!(
            toml::from_str::<Grade>(&encoded).unwrap().image_glow,
            Some(0.0)
        );
        assert_eq!(own.reset_gauges().image_glow, None);
    }

    #[test]
    fn image_glow_clamps_and_preserves_its_percentage_units() {
        let mut grade = Grade::neutral();
        for pct in [0.0, 25.0, 50.0, 100.0] {
            grade.set(GradeKey::ImageGlow, GradeKey::ImageGlow.from_percent(pct));
            assert!((GradeKey::ImageGlow.to_percent(grade.image_glow.unwrap()) - pct).abs() < 1e-4);
        }
        grade.set(GradeKey::ImageGlow, 9.0);
        assert_eq!(grade.image_glow, Some(1.0));
        grade.set(GradeKey::ImageGlow, -9.0);
        assert_eq!(grade.image_glow, Some(0.0));
        grade.set(GradeKey::ImageGlow, f32::NAN);
        assert_eq!(grade.image_glow, Some(0.0));
    }

    #[test]
    fn every_grade_channel_is_addressable_and_merges_independently() {
        // A channel missing from ALL/name/copy would silently never pin, so walk
        // the whole set: pin exactly one, and only that one may leave `base`.
        let base = Grade::neutral();
        let own = Grade {
            // neutral() has never turned the trail on, so the walk sets one.
            cursor_trail: Some(CursorTrail::first()),
            brightness: 0.1,
            contrast: 0.2,
            colour: 0.3,
            text: 0.4,
            background: 0.6,
            field_colour: Some(0.4),
            gamma: 0.7,
            scale: 1.5,
            text_size: 1.9,
            // Deliberately NOT 1.9: a bench dial that happened to equal the
            // grid's would make this channel's leg of the walk pass on the
            // other one's value.
            bench_size: Some(1.4),
            warp: 2.0,
            // neutral() leaves glare to the theme, so the walk needs one set.
            glare: Some(0.6),
            image_glow: Some(0.7),
            inactive_image_glow: Some(0.9),
            inactive_text: Some(0.3),
            active_brightness: Some(1.3),
            inactive_brightness: Some(0.6),
            inactive_blur: Some(0.5),
            active_opacity: Some(0.7),
            inactive_opacity: Some(0.4),
            afterglow_ms: Some(900.0),
            cursor_linger_ms: Some(123.0),
            off_cursor_linger_ms: Some(456.0),
            inactive_cursor_linger_ms: Some(78.0),
            inactive_off_cursor_linger_ms: Some(321.0),
            crawl_angle: 40.0,
            crawl_depth: 9.0,
            crawl: true,
            tracking: Some([0.3, 0.4, 0.5]),
            // neutral() keeps the tube on, so the walk needs it off here.
            crt: false,
            // and the house glow, so the walk needs another.
            phosphor: 2.5,
            doc_brightness: Some(0.3),
            doc_contrast: Some(0.7),
            doc_clear: Some(0.4),
            doc_glow: Some(2.0),
        };
        for c in GradeChannel::ALL {
            assert_eq!(
                GradeChannel::parse(c.name()),
                Some(c),
                "{} round-trips",
                c.name()
            );
            let merged = GradePins::only(c).merge(base, own);
            assert!(c.same(&merged, &own), "{} came from the pane", c.name());
            for other in GradeChannel::ALL {
                if !GradePins::only(c).has(other) {
                    assert!(
                        other.same(&merged, &base),
                        "pinning {} moved {}",
                        c.name(),
                        other.name()
                    );
                }
            }
        }
        assert_eq!(
            GradePins::differing(&own, &base),
            GradePins::all(),
            "every channel differs here, so every channel is detectable"
        );
    }

    #[test]
    fn pane_theme_follows_outer_live_until_it_diverges() {
        let p = PaneTheme::default();
        assert!(p.is_pristine());
        // A pristine pane mirrors whatever outer currently is — the link is live.
        assert_eq!(p.effective(&outer_named("hacker", 0.5)).id, "hacker");
        assert_eq!(
            p.effective(&outer_named("quiet-command", 0.5)).id,
            "quiet-command"
        );
    }

    #[test]
    fn follow_outer_toggle_is_non_destructive() {
        let outer = outer_named("quiet-command", 0.5);
        let mut p = PaneTheme::default();
        // Diverge to an explicit theme.
        p.set_theme(ThemeGroup {
            id: "hacker".into(),
            ..Default::default()
        });
        assert_eq!(p.effective(&outer).id, "hacker");
        // Toggle ON: follows outer live, but the pick is RETAINED, not discarded.
        p.toggle_theme(&outer);
        assert!(p.inherit_theme);
        assert_eq!(p.effective(&outer).id, "quiet-command");
        assert_eq!(
            p.theme.as_ref().unwrap().id,
            "hacker",
            "retained, not wiped"
        );
        // Toggle OFF again: the pane's own theme returns — nothing was lost.
        p.toggle_theme(&outer);
        assert!(!p.inherit_theme);
        assert_eq!(p.effective(&outer).id, "hacker");
    }

    #[test]
    fn first_detach_freezes_the_current_outer_look() {
        let mut p = PaneTheme::default();
        // Detaching a pristine group freezes outer-at-that-moment so nothing jumps.
        p.toggle_theme(&outer_named("hacker", 0.5));
        assert!(!p.inherit_theme);
        // A later outer change no longer affects this now-detached pane.
        assert_eq!(p.effective(&outer_named("quiet-command", 0.5)).id, "hacker");
    }

    #[test]
    fn warp_is_per_pane_via_the_grade_group_and_does_not_leak_globally() {
        // The reported regression: setting warp on one terminal bent EVERY
        // terminal (warp was a single global). The fix makes warp ride the grade
        // group, so it resolves per-pane (own override else inherited outer) and
        // an override never touches the outer or its siblings.
        let mut outer = outer_named("quiet-command", 0.5);
        outer.grade.warp = 1.2;

        // a pristine pane inherits the outer warp (grade group follows outer)
        let inheriting = PaneTheme::default();
        assert!(
            (inheriting.effective(&outer).grade.warp - 1.2).abs() < 1e-6,
            "an un-overridden pane inherits the outer warp"
        );

        // a pane that pins a flat grade bends by its OWN (zero) warp — and the
        // outer stays bent: warp no longer leaks globally (the whole bug).
        let mut flat = PaneTheme::default();
        flat.set_grade(Grade {
            warp: 0.0,
            ..Grade::default()
        });
        assert!(
            flat.effective(&outer).grade.warp.abs() < 1e-6,
            "an overriding pane bends by its own (flat) warp"
        );
        assert!(
            (outer.grade.warp - 1.2).abs() < 1e-6,
            "the outer warp is untouched — warp no longer leaks across panes"
        );

        // the inverse: a bent pane keeps its bend even beside a FLAT outer cabinet
        let mut bent = PaneTheme::default();
        bent.set_grade(Grade {
            warp: 1.4,
            ..Grade::default()
        });
        let mut flat_outer = outer_named("quiet-command", 0.5);
        flat_outer.grade.warp = 0.0;
        assert!(
            (bent.effective(&flat_outer).grade.warp - 1.4).abs() < 1e-6,
            "a bent pane bends even when the outer cabinet is flat"
        );
    }

    #[test]
    fn tracking_is_per_pane_via_the_grade_group() {
        let mut outer = outer_named("quiet-command", 0.5);
        outer.grade.tracking = Some([0.9, 0.5, 0.3]);

        // inherit: a pristine pane follows the outer roll bar
        assert_eq!(
            PaneTheme::default().effective(&outer).grade.tracking,
            Some([0.9, 0.5, 0.3]),
            "tracking inherits the outer dial"
        );

        // override (drop): a pane can pin a grade that clears the roll override
        // (None) → it defers to its theme's authored roll, not the outer's dial
        let mut quiet = PaneTheme::default();
        quiet.set_grade(Grade {
            tracking: None,
            ..Grade::default()
        });
        assert_eq!(
            quiet.effective(&outer).grade.tracking,
            None,
            "an overriding pane can drop the outer roll dial"
        );

        // override (pin): a pane rolls by its OWN dial while the outer differs
        let mut rolled = PaneTheme::default();
        rolled.set_grade(Grade {
            tracking: Some([0.2, 0.8, 0.1]),
            ..Grade::default()
        });
        assert_eq!(
            rolled.effective(&outer).grade.tracking,
            Some([0.2, 0.8, 0.1]),
            "a pane rolls by its own dial, not the outer's"
        );
    }

    #[test]
    fn grade_default_carries_the_house_warp_and_neutral_resets_flat() {
        // a fresh scope starts at the house bend; reset (neutral) is dead flat.
        assert!((Grade::default().warp - WARP_DEFAULT).abs() < 1e-6);
        assert_eq!(Grade::default().tracking, None);
        assert!(Grade::neutral().warp.abs() < 1e-6, "reset = flat");
        // warp/tracking are NOT paint grades — a curved-but-ungraded pane still
        // takes resolve()'s neutral fast path (is_neutral ignores them).
        let curved = Grade {
            warp: 1.4,
            ..Grade::neutral()
        };
        assert!(
            curved.is_neutral(),
            "warp is excluded from the paint-grade neutral check"
        );
    }

    #[test]
    fn hex_accepts_themed_forms_and_rejects_junk() {
        assert!(hex("#22c55e").is_some());
        assert!(hex("22c55e").is_some());
        assert!(hex("  #22c55e  ").is_some());
        assert!(hex("#22c5").is_none());
        assert!(hex("#22c55ea1").is_none());
        assert!(hex("#zzzzzz").is_none());
        assert!(hex("").is_none());
    }

    #[test]
    fn seed_recolour_moves_hue_and_handles_grey() {
        let base = parse(DEFAULT_THEME_TOML).unwrap();
        let cyan = hex("#31d7ff").unwrap();
        let seeded = apply_seed(&base, cyan);
        assert!((seeded.accent.h - cyan.h).abs() < 0.01);
        assert!((seeded.bg.h - cyan.h).abs() < 0.01);
        let grey = hex("#828282").unwrap();
        let mono = apply_seed(&base, grey);
        assert!(mono.accent.s < 0.01 && mono.bg.s < 0.01);
    }

    /// Shortest distance between two gpui hues (0..1), in degrees.
    fn hue_deg_gap(a: f32, b: f32) -> f32 {
        let d = (a - b).rem_euclid(1.0) * 360.0;
        d.min(360.0 - d)
    }

    #[test]
    fn pineapple_spreads_gold_green_brown_and_travels_with_the_seed() {
        let gold = hex("#ffcc00").unwrap();
        let r = roles(gold, &Dynamic::Pineapple);
        // primary keeps the seed (the gold anchor)
        assert!(hue_deg_gap(r.primary.h, gold.h) < 1.0);
        // green ~70° one way, brown ~22° the other — the pineapple relationship
        assert!((hue_deg_gap(r.secondary.h, gold.h) - 70.0).abs() < 3.0);
        assert!((hue_deg_gap(r.tertiary.h, gold.h) - 22.0).abs() < 3.0);
        // the "brown" tertiary is darker than the gold primary
        assert!(r.tertiary.l < r.primary.l);
        // the SAME relationship applies wherever the seed lands (rotate to blue)
        let blue = hex("#3366ff").unwrap();
        let rb = roles(blue, &Dynamic::Pineapple);
        assert!((hue_deg_gap(rb.secondary.h, blue.h) - 70.0).abs() < 3.0);
    }

    #[test]
    fn mono_colour_sets_are_single_hue_with_blazing_text() {
        // Greenworks / Bolt / Amber all use the monochrome relationship.
        for set in [Dynamic::Greenworks, Dynamic::Bolt, Dynamic::Amber] {
            let r = roles(hex("#22c55e").unwrap(), &set);
            assert!(
                r.secondary.s < 0.02 && r.tertiary.s < 0.02,
                "{} roles are mono",
                set.label()
            );
            assert!(r.text.l > 0.9 && r.text.s < 0.2, "high-intensity letters");
        }
    }

    #[test]
    fn tracking_dial_maps_normalised_dials_to_theme_fields() {
        let mut th = parse(DEFAULT_THEME_TOML).unwrap();
        apply_tracking(&mut th, [1.0, 1.0, 1.0]);
        assert!((th.tracking - 1.0).abs() < 1e-6, "intensity 1");
        assert!(th.tracking_period <= 6.5, "max speed → short period");
        assert!(
            (th.tracking_sweep - 30.0).abs() < 0.5,
            "max size → 30 sweep"
        );
        apply_tracking(&mut th, [0.0, 0.0, 0.0]);
        assert_eq!(th.tracking, 0.0, "intensity 0 = roll off");
        assert!(
            (th.tracking_period - 60.0).abs() < 0.5,
            "speed 0 → long period"
        );
        // round-trips back to dial space (invert)
        apply_tracking(&mut th, [0.4, 0.6, 0.5]);
        let back = [
            th.tracking,
            (60.0 - th.tracking_period) / 54.0,
            (th.tracking_sweep - 1.0) / 29.0,
        ];
        for (a, b) in back.iter().zip([0.4, 0.6, 0.5]) {
            assert!((a - b).abs() < 0.02, "dial round-trips: {a} vs {b}");
        }
    }

    #[test]
    fn named_colour_sets_carry_a_signature_palette() {
        // Greenworks: green seed, white title, no signature mode change (mono).
        let g = Dynamic::Greenworks.signature().unwrap();
        assert_eq!(g.seed, "#22c55e");
        assert_eq!(g.complement, Some("#ffffff"), "white title");
        assert_eq!(g.mode, ColorMode::Monochrome);
        // Bolt: deep purple seed, white-blue text.
        let b = Dynamic::Bolt.signature().unwrap();
        assert_eq!(b.seed, "#7c3aed");
        assert_eq!(b.text, Some("#cdd8ff"));
        // Plain / Custom carry no signature.
        assert!(Dynamic::Plain.signature().is_none());
        assert!(Dynamic::Custom(Box::default()).signature().is_none());
    }

    #[test]
    fn custom_uses_explicit_roles_and_falls_back_for_empty_slots() {
        let c = CustomPalette {
            primary: Some("#ff0000".into()),
            secondary: Some("#00ff00".into()),
            tertiary: None,
            quaternary: None,
        };
        let r = roles(hex("#888888").unwrap(), &Dynamic::Custom(Box::new(c)));
        assert!(hue_deg_gap(r.primary.h, hex("#ff0000").unwrap().h) < 1.0);
        assert!(hue_deg_gap(r.secondary.h, hex("#00ff00").unwrap().h) < 1.0);
        // an empty slot falls back to a derived role — not the explicit red
        assert!(hue_deg_gap(r.tertiary.h, hex("#ff0000").unwrap().h) > 5.0);
    }

    #[test]
    fn apply_dynamic_pops_the_title_off_the_base_and_the_body() {
        let base = parse(DEFAULT_THEME_TOML).unwrap();
        let gold = hex("#ffcc00").unwrap();
        let th = apply_dynamic(&base, gold, &Dynamic::Pineapple);
        // the title (accent) takes the vivid gold anchor, away from the base green
        assert!(hue_deg_gap(th.accent.h, gold.h) < 2.0);
        assert!(hue_deg_gap(th.accent.h, base.accent.h) > 5.0);
        // title and body text stay distinct in lightness so the title reads
        assert!((th.accent.l - th.text.l).abs() > 0.08);
    }

    #[test]
    fn a_dynamic_is_a_layer_that_keeps_the_theme_screen() {
        // The blunder-fix invariant: a dynamic is an orthogonal dimension ON TOP
        // of the theme — it re-maps title/text/accents but must NOT touch the
        // theme's own screen (bg/surface), and Plain must be the identity.
        let base = parse(DEFAULT_THEME_TOML).unwrap();
        let gold = hex("#ffcc00").unwrap();
        let dynamic = apply_dynamic(&base, gold, &Dynamic::Pineapple);
        assert_eq!(
            dynamic.bg, base.bg,
            "dynamic must keep the theme background"
        );
        assert_eq!(
            dynamic.surface, base.surface,
            "dynamic must keep the theme surface"
        );
        assert_ne!(dynamic.accent, base.accent, "but the title is re-mapped");
        assert_ne!(dynamic.text, base.text, "and the body text is re-mapped");
        // Plain leaves the theme exactly itself.
        let plain = apply_dynamic(&base, gold, &Dynamic::Plain);
        assert_eq!(plain.accent, base.accent);
        assert_eq!(plain.text, base.text);
        assert_eq!(plain.bg, base.bg);
    }

    #[test]
    fn text_and_complement_overrides_round_trip_and_ride_the_theme_group() {
        let c = ThemeChoice {
            text: Some("#ff8800".into()),
            complement: Some("#0088ff".into()),
            ..Default::default()
        };
        // wire round-trip
        let back: ThemeChoice = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(back.text.as_deref(), Some("#ff8800"));
        assert_eq!(back.complement.as_deref(), Some("#0088ff"));
        // omitted from the wire when unset
        let d = toml::to_string(&ThemeChoice::default()).unwrap();
        assert!(!d.contains("text") && !d.contains("complement"));
        // they travel with the theme group, so a pane override carries them
        let pane = PaneTheme {
            theme: Some(ThemeGroup::of(&c)),
            inherit_theme: false,
            ..Default::default()
        };
        let eff = pane.effective(&ThemeChoice::default());
        assert_eq!(eff.text.as_deref(), Some("#ff8800"));
        assert_eq!(eff.complement.as_deref(), Some("#0088ff"));
    }

    #[test]
    fn human_override_round_trips_and_rides_the_theme_group() {
        let c = ThemeChoice {
            human: Some("#22e0ff".into()),
            ..Default::default()
        };
        // wire round-trip
        let back: ThemeChoice = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(back.human.as_deref(), Some("#22e0ff"));
        // omitted from the wire when unset (no churn for the common case)
        let d = toml::to_string(&ThemeChoice::default()).unwrap();
        assert!(!d.contains("human"), "default human is omitted: {d}");
        // an explicit override rides the theme group onto a pinned pane
        let pinned = PaneTheme {
            theme: Some(ThemeGroup::of(&c)),
            inherit_theme: false,
            ..Default::default()
        };
        assert_eq!(
            pinned.effective(&ThemeChoice::default()).human.as_deref(),
            Some("#22e0ff"),
            "a pinned pane keeps its own human colour"
        );
        // …and a pane that follows outer INHERITS the outer human colour
        let outer = ThemeChoice {
            human: Some("#abcdef".into()),
            ..Default::default()
        };
        assert_eq!(
            PaneTheme::default().effective(&outer).human.as_deref(),
            Some("#abcdef"),
            "an inheriting pane takes the outer human colour"
        );
    }

    #[test]
    fn parsed_human_defaults_bright_and_honours_the_file() {
        // No `human` key → derived as a bright complement of the accent so the
        // user's input pops against the agent's text.
        let th = parse(DEFAULT_THEME_TOML).expect("parses");
        let comp_h = (th.accent.h + 0.5).rem_euclid(1.0);
        assert!(
            (th.human.h - comp_h).abs() < 1e-4,
            "human takes the complement hue"
        );
        assert!(
            th.human.l > 0.6,
            "derived human is bright (l={})",
            th.human.l
        );
        // A theme file may pin it explicitly under [colors].
        let doctored = DEFAULT_THEME_TOML.replacen("[colors]", "[colors]\nhuman = \"#ff2299\"", 1);
        let th2 = parse(&doctored).expect("parses with explicit human");
        let want = hex("#ff2299").unwrap();
        assert!(
            (th2.human.h - want.h).abs() < 2e-3 && (th2.human.l - want.l).abs() < 2e-3,
            "explicit file human is honoured"
        );
    }

    /// The signed picture readouts and sizes match Parker's approved captures.
    #[test]
    fn a_fresh_install_opens_deco_on_the_tube_in_the_terminal_delight_palette() {
        // the tray's own arithmetic (see the grade row in main::render)
        let dial = |v: f32, neutral: f32| ((v - neutral) * 100.0).round() as i32;
        let (_, _, neutral) = GradeKey::Contrast.range();
        let c = house_outer();
        assert_eq!(
            c.palette.as_deref(),
            Some(crate::palette::TERMINAL_DELIGHT),
            "the 📺 palette"
        );
        assert!(
            c.dynamic.is_plain() && c.seed.is_none(),
            "nothing layered on it"
        );
        assert_eq!(c.id, DECO, "design: deco");
        assert_eq!(c.note, NotePaper::Accent, "the note wears the accent");
        assert_eq!(c.follow_omarchy, Some(true), "inherit the desktop palette");
        assert_eq!(c.color, ColorMode::Default, "program colour: ANSI");
        assert!(
            c.syntax && c.syntax_scheme == SyntaxScheme::Markdown,
            "syntax: Markdown"
        );
        let g = c.grade;
        assert!(g.crt, "the CRT is on");
        assert!(!g.crawl, "and the crawl is off");
        assert_eq!(g.field_colour, Some(1.0), "the field wears the panel");
        assert_eq!(
            g.cursor_trail.map(|t| (t.on, t.style)),
            Some((true, CursorTrailStyle::Afterimage)),
            "the cursor leaves its tracer"
        );
        assert_eq!(dial(g.contrast, neutral), 2);
        assert_eq!(
            dial(g.brightness, neutral),
            -20,
            "the brightness that reads"
        );
        assert_eq!(dial(g.colour, neutral), 25);
        assert_eq!(dial(g.text, neutral), 34);
        assert_eq!(dial(g.background, neutral), 30);
        assert_eq!(dial(g.gamma, neutral), -24);
        assert_eq!((g.scale * 100.0).round(), 100.0);
        assert_eq!((g.text_size * 100.0).round(), 107.0);
        assert_eq!((g.bench_gauge() * 100.0).round(), 76.0);
        assert_eq!((g.phosphor * 100.0).round(), 198.0);
        // …and the tube it would switch on is that machine's, not the old dial.
        assert_eq!(g.warp, WARP_MAX, "warp +150");
        assert_eq!(g.tracking, Some(HOUSE_ROLL), "the roll bar");

        // A grade that differs from Grade::default is written out. An on switch
        // stays unwritten, because a missing key reads as ON.
        assert!(!g.is_default(), "the fresh grade persists");
        let wire = toml::to_string(&g).unwrap();
        assert!(!wire.contains("crt"), "on is the unwritten state:\n{wire}");
        let back: Grade = toml::from_str(&wire).unwrap();
        assert!(back.crt, "and reloads on");
    }

    /// This machine's `[theme.grade]`, verbatim from its session file on
    /// 2026-09-25 — written by a build with no CRT switch.
    const A_GRADE_FROM_BEFORE_THE_SWITCH: &str = r#"
background = 0.5
brightness = 0.2588020861148834
colour = 1.0
contrast = 0.59940105676651
crawl_angle = 12.0
crawl_depth = 2.5
gamma = 0.5
scale = 0.8500000238418579
text = 0.5
text_size = 0.7365000247955322
tracking = [0.5203396081924438, 0.8148148059844971, 0.2068965584039688]
warp = 1.5
"#;

    #[test]
    fn a_saved_grade_without_a_crt_key_keeps_the_tube_on() {
        let g: Grade = toml::from_str(A_GRADE_FROM_BEFORE_THE_SWITCH).unwrap();
        assert!(
            g.crt,
            "every file written before the switch was running the CRT"
        );
        assert_eq!(g.warp, 1.5);
        assert!(g.tracking.is_some_and(|t| (t[0] - 0.5203).abs() < 1e-3));
        // Writing it back must not invent a key the file never had.
        let wire = toml::to_string(&g).unwrap();
        assert!(
            !wire.contains("crt"),
            "an on switch stays unwritten:\n{wire}"
        );
        // A scope with no grade table at all is Grade::default — also on.
        assert!(Grade::default().crt && Grade::neutral().crt);
    }

    #[gpui::test]
    fn crt_off_resolves_a_flat_screen_and_on_restores_the_tube(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::palette::init_shipped(cx);
            init_embedded(cx, house_outer());
            // The switch is Hacker's to obey: Clean holds the tube off whatever
            // it says (see `clean_holds_the_tube_and_the_light_off_and_keeps_the_dials`).
            let mut off = ThemeChoice {
                id: "hacker".into(),
                ..house_outer()
            };
            off.grade.crt = false;
            let flat = resolve(cx, &off);
            for (what, v) in [
                ("warp", flat.warp),
                ("roll", flat.tracking),
                ("scanlines", flat.scanline_opacity),
                ("vignette", flat.vignette),
                ("bloom", flat.bloom),
                ("flicker", flat.flicker),
                ("jiggle", flat.jiggle),
                ("glare", flat.screen_glare),
                ("bezel", flat.bezel),
            ] {
                assert_eq!(v, 0.0, "{what} is off on a flat screen");
            }
            assert!(flat.glow > 0.0, "glow is the chrome's, and stays");
            assert!(!flat.crt, "and the header's bloom can see the tube is off");
            assert_eq!(
                flat.accent,
                hex("#67F454").unwrap(),
                "wearing the Terminal Delight palette"
            );

            // One switch, no slider moved: the tube it was taken from.
            let mut on = off.clone();
            on.grade.crt = true;
            let tube = resolve(cx, &on);
            assert!(tube.crt);
            let hacker = parse(DEFAULT_THEME_TOML).unwrap();
            assert_eq!(tube.warp, WARP_MAX);
            assert!((tube.tracking - HOUSE_ROLL[0]).abs() < 1e-6, "the roll bar");
            assert_eq!(tube.scanline_opacity, hacker.scanline_opacity);
            assert_eq!(tube.screen_glare, hacker.screen_glare);
            assert_eq!(tube.bloom, hacker.bloom);
            assert!(tube.scanline_opacity > 0.0 && tube.screen_glare > 0.0);
        });
    }

    /// The STICKY NOTE choice is part of the theme group: absent is the default
    /// (contrast), it survives the round trip through the state file and
    /// through a pane's pinned group, the first row's words still load, and an
    /// unknown word from another build folds to the default instead of failing
    /// the whole choice.
    #[test]
    fn the_note_paper_choice_persists_and_absent_is_contrast() {
        let old: ThemeChoice = toml::from_str("id = \"hacker\"\n").unwrap();
        assert_eq!(old.note, NotePaper::Contrast, "a file with no note field");

        let c = ThemeChoice {
            note: NotePaper::Mute,
            ..Default::default()
        };
        let wire = toml::to_string(&c).unwrap();
        assert!(wire.contains("note = \"mute\""), "{wire}");
        let back: ThemeChoice = toml::from_str(&wire).unwrap();
        assert_eq!(back.note, NotePaper::Mute);

        let dflt = toml::to_string(&ThemeChoice::default()).unwrap();
        assert!(!dflt.contains("note"), "the default is omitted: {dflt}");

        let g = ThemeGroup::of(&ThemeChoice {
            note: NotePaper::Accent,
            ..Default::default()
        });
        assert_eq!(g.note, NotePaper::Accent, "lifted into the group");
        let pane = PaneTheme {
            theme: Some(g.clone()),
            inherit_theme: false,
            ..Default::default()
        };
        assert_eq!(
            pane.effective(&ThemeChoice::default()).note,
            NotePaper::Accent,
            "a pane's own group carries its note"
        );
        assert_eq!(ThemeChoice::default().with_group(g).note, NotePaper::Accent);

        // The words this morning's build (PR 970) wrote.
        for (word, now) in [
            ("primary", NotePaper::Accent),
            ("complement", NotePaper::Contrast),
            ("contrast", NotePaper::Contrast),
            ("plaid", NotePaper::Contrast),
        ] {
            let c: ThemeChoice =
                toml::from_str(&format!("id = \"hacker\"\nnote = \"{word}\"\n")).unwrap();
            assert_eq!(c.note, now, "{word}");
        }
    }

    /// A stock theme with nothing else changed takes resolve's fast path, which
    /// hands back the authored theme untouched — and the authored theme says
    /// the default. Picking a different paper has to knock it off that path, or
    /// the button lights and the note stays the colour it was.
    #[gpui::test]
    fn a_note_paper_alone_still_resolves(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::palette::init_shipped(cx);
            init_embedded(cx, house_outer());
            let plain = ThemeChoice {
                syntax: false,
                grade: Grade::neutral(),
                ..ThemeChoice::default()
            };
            assert_eq!(resolve(cx, &plain).note_paper, NotePaper::Contrast);
            for mode in NotePaper::ALL {
                let c = ThemeChoice {
                    note: mode,
                    ..plain.clone()
                };
                assert_eq!(resolve(cx, &c).note_paper, mode, "{mode:?}");
            }
        });
    }

    /// The glare slider. Unset shows the theme's glass, so a hacker pane keeps
    /// its reflection on a build that has never seen the dial; a dialled value
    /// wins over the theme, zero included; and the CRT switch still has the
    /// last word.
    #[gpui::test]
    fn glare_follows_the_theme_until_dialled_and_the_switch_still_wins(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            crate::palette::init_shipped(cx);
            init_embedded(cx, house_outer());
            let hacker = parse(DEFAULT_THEME_TOML).unwrap();
            assert!(
                hacker.screen_glare > 0.0,
                "the fixture needs a theme with glass"
            );
            let mut on = ThemeChoice {
                id: "hacker".into(),
                ..house_outer()
            };
            on.grade.crt = true;
            assert_eq!(on.grade.glare, None);
            assert_eq!(
                resolve(cx, &on).screen_glare,
                hacker.screen_glare,
                "unset is the theme's glass"
            );
            on.grade.set(GradeKey::Glare, 0.9);
            assert!(
                (resolve(cx, &on).screen_glare - 0.9).abs() < 1e-6,
                "the dial wins"
            );
            on.grade.set(GradeKey::Glare, 0.0);
            assert_eq!(
                resolve(cx, &on).screen_glare,
                0.0,
                "dialled to clear glass is clear, not the theme's"
            );
            on.grade.glare = Some(0.9);
            on.grade.crt = false;
            assert_eq!(resolve(cx, &on).screen_glare, 0.0, "off is a flat screen");

            // A stock theme with nothing else to restate takes resolve's fast
            // path, which hands back the authored theme untouched — a dialled
            // glare has to knock it off that path or it never draws.
            let mut plain = ThemeChoice {
                syntax: false,
                grade: Grade::neutral(),
                ..ThemeChoice::default()
            };
            plain.grade.glare = Some(0.1);
            assert!(
                (resolve(cx, &plain).screen_glare - 0.1).abs() < 1e-6,
                "a glare alone still resolves"
            );
        });
    }

    /// Glare is the seventeenth channel, one past what the old `u16` pin mask
    /// held, and it pins, inherits and persists like every other.
    #[test]
    fn glare_is_a_channel_that_pins_and_persists() {
        // Every channel still owns a separate bit after extending the set.
        let last = *GradeChannel::ALL.last().unwrap();
        assert_eq!(GradeChannel::ALL.len(), 36);
        assert_eq!(GradePins::all().iter().count(), GradeChannel::ALL.len());
        assert!(!GradePins::only(last).has(GradeChannel::Brightness));
        assert_eq!(GradeChannel::parse("glare"), Some(GradeChannel::Glare));

        // A grade written before the dial existed reads as the theme's glass,
        // and writing it back invents no key.
        let old: Grade = toml::from_str("warp = 1.5").unwrap();
        assert_eq!(old.glare, None);
        assert!(!toml::to_string(&old).unwrap().contains("glare"));

        // A dialled glare survives the file.
        let outer = Grade::default();
        let mut own = outer;
        own.set(GradeKey::Glare, 0.3);
        let back: Grade = toml::from_str(&toml::to_string(&own).unwrap()).unwrap();
        assert_eq!(back.glare, Some(0.3));

        // One drag pins glare and nothing else; the rest follows outer.
        let pins = GradePins::only(GradeKey::Glare.into());
        assert_eq!(GradePins::differing(&own, &outer), pins);
        let mut moved = outer;
        moved.warp = 0.2;
        let pane = pins.merge(moved, own);
        assert_eq!((pane.glare, pane.warp), (Some(0.3), 0.2));
    }

    /// Paint/size channels have stored positions; optional field and light
    /// controls keep their absence and resolve only for drawing.
    #[test]
    fn main_gauges_always_hold_a_position() {
        for g in [
            Grade::default(),
            Grade::neutral(),
            house_outer().grade,
            house_terminal().grade,
        ] {
            for (k, _) in Grade::CHANNELS {
                match k {
                    // The house field wears the panel; see the fresh-install test.
                    GradeKey::FieldColour => {}
                    GradeKey::ImageGlow
                    | GradeKey::InactiveImageGlow
                    | GradeKey::InactiveText
                    | GradeKey::ActiveBrightness
                    | GradeKey::InactiveBrightness
                    | GradeKey::InactiveBlur
                    | GradeKey::ActiveOpacity
                    | GradeKey::InactiveOpacity
                    | GradeKey::AfterglowMs
                    | GradeKey::CursorLingerMs
                    | GradeKey::OffCursorLingerMs
                    | GradeKey::InactiveCursorLingerMs
                    | GradeKey::InactiveOffCursorLingerMs
                    | GradeKey::DocBrightness
                    | GradeKey::DocContrast
                    | GradeKey::DocClear
                    | GradeKey::DocGlow => {
                        assert!(g.get(k).is_none(), "{k:?} remains undeclared");
                    }
                    _ => assert!(g.get(k).is_some(), "{k:?} has a position"),
                }
            }
            assert_eq!(g.get(GradeKey::Glare), None, "unset glare is the theme's");
        }
    }

    #[test]
    fn linger_defaults_and_legacy_zero_resolve_without_filling_stored_absence() {
        let mut grade = Grade::default();
        let maximum = TextLinger {
            cursor_ms: 220.0,
            off_cursor_ms: 650.0,
        };
        for focused in [true, false] {
            assert_eq!(grade.linger_for_focus(focused), maximum);
        }
        for key in [
            GradeKey::CursorLingerMs,
            GradeKey::OffCursorLingerMs,
            GradeKey::InactiveCursorLingerMs,
            GradeKey::InactiveOffCursorLingerMs,
        ] {
            assert_eq!(grade.get(key), None);
        }
        grade.set(GradeKey::AfterglowMs, 0.0);
        assert_eq!(grade.linger_for_focus(true), TextLinger::default());
        assert_eq!(grade.linger_for_focus(false), TextLinger::default());
        grade.set(GradeKey::OffCursorLingerMs, 125.0);
        assert_eq!(
            grade.linger_for_focus(true),
            TextLinger {
                cursor_ms: 0.0,
                off_cursor_ms: 125.0
            }
        );
        assert_eq!(grade.linger_for_focus(false), TextLinger::default());
        grade.set(GradeKey::AfterglowMs, 1200.0);
        assert_eq!(
            grade.off_cursor_linger_ms, None,
            "legacy reset clears new overrides"
        );
        assert_eq!(
            grade.linger_for_focus(true),
            maximum,
            "new maximums bound old large settings"
        );
        grade.set(GradeKey::AfterglowMs, 80.0);
        assert_eq!(
            grade.linger_for_focus(false),
            TextLinger {
                cursor_ms: 80.0,
                off_cursor_ms: 650.0
            }
        );
    }

    #[test]
    fn each_linger_dial_clamps_and_keeps_the_other_three_independent() {
        for key in [
            GradeKey::CursorLingerMs,
            GradeKey::OffCursorLingerMs,
            GradeKey::InactiveCursorLingerMs,
            GradeKey::InactiveOffCursorLingerMs,
        ] {
            let mut grade = Grade::default();
            let (min, max, default) = key.range();
            assert_eq!((min, max), (0.0, default));
            grade.set(key, max / 2.0);
            assert_eq!(grade.get(key), Some(max / 2.0));
            let changed: Vec<_> = GradeChannel::ALL
                .into_iter()
                .filter(|c| !c.same(&grade, &Grade::default()))
                .collect();
            assert_eq!(changed, vec![GradeChannel::from(key)]);
            grade.set(key, -10.0);
            assert_eq!(grade.get(key), Some(0.0));
            grade.set(key, max + 100.0);
            assert_eq!(grade.get(key), Some(max));
            grade.set(key, f32::NAN);
            assert_eq!(grade.get(key), Some(max));
            let wire = toml::to_string(&grade).unwrap();
            let restored: Grade = toml::from_str(&wire).unwrap();
            assert_eq!(restored, grade);
        }
        let mut grade = Grade::default();
        grade.set(GradeKey::CursorLingerMs, 0.0);
        assert_eq!(
            grade.linger_for_focus(true),
            TextLinger {
                cursor_ms: 0.0,
                off_cursor_ms: 650.0
            }
        );
        assert_eq!(
            grade.linger_for_focus(false),
            TextLinger {
                cursor_ms: 220.0,
                off_cursor_ms: 650.0
            }
        );
        let wire = toml::to_string(&grade).unwrap();
        assert!(wire.contains("cursor_linger_ms = 0.0"));
        assert!(!wire.contains("inactive_cursor_linger_ms"));
    }

    #[test]
    fn legacy_timing_ownership_survives_outer_adoption_of_the_four_new_dials() {
        let outer = Grade {
            cursor_linger_ms: Some(120.0),
            off_cursor_linger_ms: Some(300.0),
            inactive_cursor_linger_ms: Some(60.0),
            inactive_off_cursor_linger_ms: Some(400.0),
            ..Grade::default()
        };
        let old: Grade = toml::from_str("afterglow_ms = 0.0").unwrap();
        let pins: GradePins = serde_json::from_str(r#"["afterglow_ms"]"#).unwrap();
        assert_eq!(pins.iter().count(), 5);
        for pins in [pins, GradePins::differing(&old, &Grade::default())] {
            let restored: GradePins =
                serde_json::from_str(&serde_json::to_string(&pins).unwrap()).unwrap();
            let merged = restored.merge(outer, old);
            assert_eq!(merged.linger_for_focus(true), TextLinger::default());
            assert_eq!(merged.linger_for_focus(false), TextLinger::default());
        }
        let mut reset_outer = outer;
        reset_outer.afterglow_ms = Some(0.0);
        let reset = GradePins::main_gauges().merge(reset_outer, old.reset_gauges());
        assert_eq!(
            reset.linger_for_focus(true),
            TextLinger {
                cursor_ms: 220.0,
                off_cursor_ms: 650.0
            }
        );
        assert_eq!(reset.linger_for_focus(false), reset.linger_for_focus(true));
    }

    #[test]
    fn reset_clears_the_main_gauges_and_leaves_the_tube_and_the_crawl() {
        let mut g = house_outer().grade;
        g.crawl = true;
        g.crawl_angle = 40.0;
        g.glare = Some(0.7);
        let r = g.reset_gauges();
        let n = Grade::neutral();
        for (k, _) in Grade::CHANNELS {
            assert_eq!(r.get(k), n.get(k), "{k:?} is back at neutral");
        }
        assert_eq!(r.bench_size, None, "the bench follows the grid again");
        assert_eq!(
            (r.crt, r.warp, r.glare, r.tracking, r.crawl, r.crawl_angle),
            (g.crt, g.warp, g.glare, g.tracking, g.crawl, g.crawl_angle),
            "the collapsed sections keep what they hold"
        );
        // Reset owns the visible gauges and the hidden legacy timing it clears.
        let pins = GradePins::main_gauges();
        for c in GradeChannel::ALL {
            let main = c == GradeChannel::AfterglowMs
                || Grade::CHANNELS
                    .iter()
                    .any(|(k, _)| GradeChannel::from(*k) == c);
            assert_eq!(pins.has(c), main, "{} pinned by reset", c.name());
        }
    }

    #[test]
    fn a_fresh_pane_wears_the_cabinet_it_was_opened_in() {
        // The shipped INNER design: WOOD colour set · HACKER base · AGENTIC
        // syntax · THEME (OnTheme) program colour, GAUGES neutral but warped.
        let t = house_terminal();
        assert_eq!(t.id, "hacker");
        assert!(
            t.seed.is_none(),
            "the Wood set supplies the seed, not an override"
        );
        assert_eq!(t.color, ColorMode::OnTheme, "theme program colour");
        assert!(t.syntax && t.syntax_scheme == SyntaxScheme::Agentic);
        assert_eq!(t.dynamic, Dynamic::Wood);
        assert_eq!(t.grade.warp, WARP_DEFAULT, "carries the house warp");
        assert!(
            (t.grade.brightness - 0.5).abs() < f32::EPSILON,
            "GAUGES sliders start neutral"
        );

        // …but a pane is no longer BORN wearing it. Birth carries nothing:
        // both groups track outer, so the pane wears the cabinet it opened in.
        let p = PaneTheme::house();
        assert!(p.follows_outer_theme(), "the THEME follows the cabinet");
        assert!(
            p.follows_outer_grade() && p.grade.is_none(),
            "the GRADE is owned by nobody — a fresh pane tracks the outer monitor"
        );
        assert!(p.is_pristine(), "nothing of its own, so nothing to save");
        let outer = house_outer();
        let eff = p.effective(&outer);
        assert_eq!(
            eff.dynamic, outer.dynamic,
            "the cabinet's design, not the Wood set"
        );
        assert_eq!(eff.id, outer.id, "and the cabinet's theme id");
        assert_eq!(
            eff.grade, outer.grade,
            "every grade channel comes from outer"
        );
        assert_eq!(
            eff.grade.scale, HOUSE_SCALE,
            "so the menu bar opens at the cabinet's 100%"
        );
        assert_eq!(
            eff.grade.text_size, HOUSE_TEXT_SIZE,
            "and the grid font at 107%"
        );
        assert!(eff.grade.crt, "and on the tube, like the cabinet");
    }

    #[test]
    fn dynamic_round_trips_and_plain_is_omitted() {
        // Plain is the default → skipped on the wire (old state files unchanged)
        let plain = toml::to_string(&ThemeChoice::default()).unwrap();
        assert!(
            !plain.contains("dynamic"),
            "default Plain dynamic is skipped"
        );
        // a named dynamic survives a round-trip
        let named = ThemeChoice {
            dynamic: Dynamic::Pineapple,
            ..Default::default()
        };
        let back: ThemeChoice = toml::from_str(&toml::to_string(&named).unwrap()).unwrap();
        assert_eq!(back.dynamic, Dynamic::Pineapple);
        // a custom palette round-trips with its slots intact
        let cust = ThemeChoice {
            dynamic: Dynamic::Custom(Box::new(CustomPalette {
                primary: Some("#abcdef".into()),
                ..Default::default()
            })),
            ..Default::default()
        };
        let back: ThemeChoice = toml::from_str(&toml::to_string(&cust).unwrap()).unwrap();
        assert!(
            matches!(back.dynamic, Dynamic::Custom(p) if p.primary.as_deref() == Some("#abcdef")),
            "custom palette survives the wire"
        );
    }

    #[test]
    fn a_borrowed_desktop_palette_round_trips_and_is_absent_by_default() {
        // No palette is the overwhelming case and the pre-existing behaviour, so
        // it must not appear on the wire — every old state file stays byte-valid.
        let none = toml::to_string(&ThemeChoice::default()).unwrap();
        assert!(!none.contains("palette"), "no palette → no key");
        let painted = ThemeChoice {
            palette: Some("tokyo-night".into()),
            ..Default::default()
        };
        let back: ThemeChoice = toml::from_str(&toml::to_string(&painted).unwrap()).unwrap();
        assert_eq!(back.palette.as_deref(), Some("tokyo-night"));
        // and it survives the lift into a theme GROUP and back out, which is the
        // path a per-pane paint pick actually travels.
        let pane = PaneTheme {
            theme: Some(ThemeGroup::of(&painted)),
            inherit_theme: false,
            ..Default::default()
        };
        assert_eq!(
            pane.effective(&ThemeChoice::default()).palette.as_deref(),
            Some("tokyo-night"),
            "a painted pane keeps its palette through group lift + resolve"
        );
    }

    #[test]
    fn a_desktop_palette_repaints_colour_and_leaves_the_texture_alone() {
        // The property the palette layer exists for, asserted on the seam it
        // shares with `$TD_PALETTE`: colours move, the look does not.
        let base = parse(DEFAULT_THEME_TOML).expect("base parses");
        let p = crate::palette::from_source(
            "probe",
            "mode = \"dark\"\nbackground = \"#101010\"\nforeground = \"#dddddd\"\n\
             accent = \"#ff0088\"\nmuted = \"#555555\"\nbright_foreground = \"#ffffff\"\n",
        )
        .expect("probe palette builds");
        let out = overlay_palette(&base, &p.toml).expect("palette applies");
        assert_eq!(
            out.bg,
            hex("#101010").unwrap(),
            "the palette owns the screen"
        );
        assert_eq!(out.accent, hex("#ff0088").unwrap());
        assert_eq!(
            out.cursor,
            hex("#ffffff").unwrap(),
            "cursor = bright_foreground"
        );
        assert_eq!(
            (out.scanline_opacity, out.bloom, out.warp, out.font_family),
            (
                base.scanline_opacity,
                base.bloom,
                base.warp,
                base.font_family.clone()
            ),
            "TEXTURE is untouched — that separation is the whole point"
        );
    }

    #[test]
    fn syntax_is_an_orthogonal_axis_and_round_trips() {
        // source + syntax serialise as two independent fields
        let c = ThemeChoice {
            id: "hacker".into(),
            color: ColorMode::OnTheme,
            syntax: true,
            syntax_scheme: SyntaxScheme::Code,
            ..Default::default()
        };
        let toml = toml::to_string(&c).unwrap();
        let back: ThemeChoice = toml::from_str(&toml).unwrap();
        assert_eq!(back.color, ColorMode::OnTheme);
        assert!(back.syntax, "syntax flag survives a round-trip");

        // syntax=false is omitted from the wire form (the serde skip), even
        // though the shipped default is now on
        let off = toml::to_string(&ThemeChoice {
            syntax: false,
            ..Default::default()
        })
        .unwrap();
        assert!(!off.contains("syntax"), "syntax=false is skipped");
    }

    #[test]
    fn default_grade_is_omitted_but_a_neutral_override_persists() {
        // the shipped house grade is deliberately off-neutral, yet it is the
        // default — so it is omitted from the wire form (the is_default skip)
        assert!(
            !Grade::default().is_neutral(),
            "the house grade is off-neutral"
        );
        assert!(Grade::default().is_default());
        let off = toml::to_string(&ThemeChoice::default()).unwrap();
        assert!(
            !off.contains("grade"),
            "the default grade is skipped on the wire"
        );

        // a user who resets to the neutral identity has DIVERGED from the
        // default, so the grade MUST be written — otherwise reload would spring
        // back to the house grade
        let neutral = ThemeChoice {
            grade: Grade::neutral(),
            ..Default::default()
        };
        let wire = toml::to_string(&neutral).unwrap();
        assert!(wire.contains("grade"), "a neutral override is persisted");
        let back: ThemeChoice = toml::from_str(&wire).unwrap();
        assert!(
            back.grade.is_neutral(),
            "neutral round-trips, not the house default"
        );
    }

    #[test]
    fn grade_percent_round_trips_across_every_channel() {
        // The MCP config API's uniform 0..100 unit must round-trip every channel
        // back to its stored value — including the channels with non-`0..1`
        // ranges (text-size 0.6..2, scale 0.7..1.6, warp, crawl angle/depth) —
        // or a `get → set` would silently drift the look.
        let keys = [
            GradeKey::Brightness,
            GradeKey::Contrast,
            GradeKey::Colour,
            GradeKey::Text,
            GradeKey::Background,
            GradeKey::Gamma,
            GradeKey::Scale,
            GradeKey::TextSize,
            GradeKey::Warp,
            GradeKey::Glare,
            GradeKey::CrawlAngle,
            GradeKey::CrawlDepth,
            GradeKey::Phosphor,
            GradeKey::DocBrightness,
            GradeKey::DocContrast,
            GradeKey::DocClear,
            GradeKey::DocGlow,
        ];
        for k in keys {
            let (min, max, _) = k.range();
            // sweep the channel's whole range in stored units
            for i in 0..=20 {
                let stored = min + (max - min) * (i as f32 / 20.0);
                let pct = k.to_percent(stored);
                assert!(
                    (0.0..=100.0).contains(&pct),
                    "{k:?}: percent {pct} out of 0..100 for stored {stored}"
                );
                let back = k.from_percent(pct);
                assert!(
                    (back - stored).abs() < (max - min) * 1e-4 + 1e-6,
                    "{k:?}: round-trip {stored} → {pct}% → {back} drifted"
                );
            }
            // the endpoints map to the bookends, and out-of-range percent saturates
            assert!(k.to_percent(min).abs() < 1e-3, "{k:?}: min should be 0%");
            assert!(
                (k.to_percent(max) - 100.0).abs() < 1e-3,
                "{k:?}: max should be 100%"
            );
            assert!(
                (k.from_percent(-50.0) - min).abs() < 1e-6,
                "{k:?}: below 0% clamps to min"
            );
            assert!(
                (k.from_percent(150.0) - max).abs() < 1e-6,
                "{k:?}: above 100% clamps to max"
            );
        }
    }

    #[test]
    fn grade_round_trips_and_partial_toml_fills_default() {
        // a hand-tuned grade survives a round-trip on ThemeChoice
        let mut g = Grade::default();
        g.set(GradeKey::Brightness, 0.8);
        g.set(GradeKey::Gamma, 0.3);
        let c = ThemeChoice {
            id: "hacker".into(),
            grade: g,
            ..Default::default()
        };
        let back: ThemeChoice = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert!((back.grade.brightness - 0.8).abs() < 1e-6);
        assert!((back.grade.gamma - 0.3).abs() < 1e-6);
        // a partial [grade] table fills the *missing* channels from the house
        // default (Grade::default), not f32's 0.0 — guards the container
        // `#[serde(default)]` wiring.
        let partial: ThemeChoice =
            toml::from_str("id = \"hacker\"\n[grade]\nbrightness = 0.9\n").unwrap();
        let d = Grade::default();
        assert!((partial.grade.brightness - 0.9).abs() < 1e-6);
        assert!(
            (partial.grade.contrast - d.contrast).abs() < 1e-6,
            "omitted channel = house default"
        );
        assert!((partial.grade.colour - d.colour).abs() < 1e-6);
    }

    #[test]
    fn text_size_rides_the_grade_group_under_its_own_range() {
        // The identity scale is 1.0× (Grade::neutral); the shipped house grade
        // sits just under at 0.99× and is the default, not the identity.
        assert!((Grade::neutral().scale - 1.0).abs() < 1e-6);
        assert!(Grade::neutral().is_neutral());
        assert!((Grade::default().scale - 0.99).abs() < 1e-6);
        assert!(!Grade::default().is_neutral());

        // Stored in real units, clamped to 0.7..1.6 (not the colour 0..1).
        let mut g = Grade::neutral();
        g.set(GradeKey::Scale, 1.3);
        assert!((g.get(GradeKey::Scale).unwrap() - 1.3).abs() < 1e-6);
        assert!(!g.is_neutral(), "a non-1.0 scale breaks neutrality");
        g.set(GradeKey::Scale, 9.0);
        assert!((g.scale - 1.6).abs() < 1e-6, "clamps to the 1.6 ceiling");
        g.set(GradeKey::Scale, 0.0);
        assert!((g.scale - 0.7).abs() < 1e-6, "clamps to the 0.7 floor");
        assert_eq!(GradeKey::Scale.range(), (0.7, 1.6, 1.0));

        // A non-neutral scale survives a round-trip; an absent `scale` (legacy
        // state written before this channel existed) defaults to 1.0×.
        let c = ThemeChoice {
            grade: g,
            ..Default::default()
        };
        let back: ThemeChoice = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert!((back.grade.scale - 0.7).abs() < 1e-6);
        let legacy: ThemeChoice =
            toml::from_str("id = \"hacker\"\n[grade]\nbrightness = 0.9\n").unwrap();
        assert!(
            (legacy.grade.scale - Grade::default().scale).abs() < 1e-6,
            "absent scale = house default"
        );

        // A pristine pane inherits the outer text size live (the "Mother" rule);
        // a detached grade keeps its own.
        let mut outer = ThemeChoice::default();
        outer.grade.scale = 1.45;
        let pristine = PaneTheme::default();
        assert!((pristine.effective(&outer).grade.scale - 1.45).abs() < 1e-6);
        let mut own = Grade::default();
        own.set(GradeKey::Scale, 0.85);
        let detached = PaneTheme {
            grade: Some(own),
            pins: GradePins::only(GradeChannel::Scale),
            ..Default::default()
        };
        assert!((detached.effective(&outer).grade.scale - 0.85).abs() < 1e-6);
    }

    #[test]
    fn crawl_rides_the_grade_group_and_clamps() {
        // Off by default; angle/depth start at the shipped neutral look.
        assert!(!Grade::neutral().crawl);
        assert!(!Grade::default().crawl);
        assert!((Grade::neutral().crawl_angle - CRAWL_ANGLE_DEFAULT).abs() < 1e-6);
        assert!((Grade::neutral().crawl_depth - CRAWL_DEPTH_DEFAULT).abs() < 1e-6);
        // Crawl is NOT a paint grade, so it must not break the fast-path neutral
        // check (like warp/tracking) — an otherwise-neutral grade stays neutral.
        let mut g = Grade::neutral();
        g.crawl = true;
        assert!(
            g.is_neutral(),
            "crawl is excluded from the paint-neutral check"
        );
        // ...but it IS a divergence from the default, so the scope persists it.
        assert!(!g.is_default(), "crawl on diverges from the house default");

        // Angle/depth ride their own ranges and clamp.
        assert_eq!(
            GradeKey::CrawlAngle.range(),
            (CRAWL_ANGLE_MIN, CRAWL_ANGLE_MAX, CRAWL_ANGLE_DEFAULT)
        );
        g.set(GradeKey::CrawlAngle, 99.0);
        assert!((g.crawl_angle - CRAWL_ANGLE_MAX).abs() < 1e-6);
        g.set(GradeKey::CrawlDepth, 0.0);
        assert!((g.crawl_depth - CRAWL_DEPTH_MIN).abs() < 1e-6);

        // Round-trips through TOML; an absent crawl flag reads as off.
        let c = ThemeChoice {
            grade: g,
            ..Default::default()
        };
        let back: ThemeChoice = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert!(back.grade.crawl);
        assert!((back.grade.crawl_angle - CRAWL_ANGLE_MAX).abs() < 1e-6);
        let legacy: ThemeChoice =
            toml::from_str("id = \"hacker\"\n[grade]\nbrightness = 0.9\n").unwrap();
        assert!(!legacy.grade.crawl, "absent crawl flag = off");

        // A pristine pane inherits the outer crawl live; a detached pane keeps its own.
        let mut outer = ThemeChoice::default();
        outer.grade.crawl = true;
        assert!(PaneTheme::default().effective(&outer).grade.crawl);
    }

    #[test]
    fn crawl_coeffs_map_angle_to_taper_and_pass_depth() {
        // Bigger angle ⇒ harder convergence (smaller top-edge width ratio).
        let (a_small, _) = crawl_coeffs(2.0, 2.5);
        let (a_big, d) = crawl_coeffs(30.0, 2.5);
        assert!(a_small > a_big, "more angle ⇒ narrower top edge");
        assert!(a_big > 0.2 - 1e-6 && a_small <= 1.0);
        assert!((d - 2.5).abs() < 1e-6, "depth passes straight through");
        // Out-of-range knobs clamp to the band.
        assert!((crawl_coeffs(0.0, 99.0).1 - CRAWL_DEPTH_MAX).abs() < 1e-6);
    }

    // A Rust mirror of the WGSL crawl inverse-map in `fs_crt` (crt_pass.wgsl):
    // given a screen-local point in a crawling tube and the (a, depth) coeffs,
    // return the content texel to sample, or None for the letterboxed starfield.
    // The shader is the runtime authority; this copy locks the math by test.
    fn crawl_sample(lx: f32, ly: f32, a: f32, depth: f32) -> Option<(f32, f32)> {
        let vb = 1.0 - ly; // 0 = bottom/near, 1 = top/far
        let tc = if (depth - 1.0).abs() < 1e-3 {
            vb
        } else {
            (depth.powf(vb) - 1.0) / (depth - 1.0)
        };
        let width = (1.0 - tc) + a * tc;
        let cx = 0.5 + (lx - 0.5) / width;
        if !(0.0..=1.0).contains(&cx) {
            None
        } else {
            Some((cx, 1.0 - tc))
        }
    }

    #[test]
    fn crawl_perspective_inverse_map_is_correct() {
        // Identity: no taper, no foreshortening ⇒ content == screen.
        for &(lx, ly) in &[(0.1f32, 0.2f32), (0.5, 0.5), (0.9, 0.8)] {
            let (cx, cy) = crawl_sample(lx, ly, 1.0, 1.0).unwrap();
            assert!((cx - lx).abs() < 1e-5 && (cy - ly).abs() < 1e-5);
        }

        let (a, depth) = crawl_coeffs(18.0, 3.0);

        // The bottom row (near) samples full width at the very bottom of content.
        let (cx_b, cy_b) = crawl_sample(0.5, 1.0, a, depth).unwrap();
        assert!((cx_b - 0.5).abs() < 1e-5 && (cy_b - 1.0).abs() < 1e-5);
        // Edges of the bottom row are still in-bounds (width == 1 there).
        assert!(crawl_sample(0.0, 1.0, a, depth).is_some());

        // Vertical foreshortening (depth > 1): screen-mid maps PAST content-mid,
        // i.e. rows bunch toward the far (top) edge.
        let (_, cy_mid) = crawl_sample(0.5, 0.5, a, depth).unwrap();
        assert!(
            cy_mid > 0.5,
            "depth>1 bunches rows toward the top, got {cy_mid}"
        );

        // Horizontal taper (a < 1): near the top the sides converge, so the
        // outer columns fall outside the trapezoid and letterbox to black.
        assert!(
            crawl_sample(0.02, 0.0, a, depth).is_none(),
            "top-left letterboxes"
        );
        assert!(
            crawl_sample(0.5, 0.0, a, depth).is_some(),
            "top-centre stays in"
        );

        // cy is monotonic in screen-y (no folding): higher on screen (smaller
        // ly) recedes further toward the content TOP (smaller cy).
        let (_, cy_up) = crawl_sample(0.5, 0.25, a, depth).unwrap();
        let (_, cy_down) = crawl_sample(0.5, 0.75, a, depth).unwrap();
        assert!(
            cy_up < cy_down,
            "screen-up ⇒ nearer the content top (smaller cy)"
        );
    }

    #[test]
    fn legacy_syntax_colour_mode_folds_to_mono() {
        // Old state files stored the retired `color = "syntax"` mode; it must
        // still load (folding onto the monochrome default) rather than erroring.
        let c: ThemeChoice = toml::from_str("id = \"hacker\"\ncolor = \"syntax\"\n").unwrap();
        assert_eq!(c.color, ColorMode::Monochrome);
        assert!(!c.syntax);
    }

    /// A palette as an external theme system would generate one: colours only in
    /// substance, but carrying the `[effects]` and `[font]` tables that a
    /// full-theme template produces — which is exactly the file that used to
    /// flatten the CRT.
    const OMARCHY_PALETTE: &str = r##"
name = "tokyo-night"

[colors]
bg      = "#1a1b26"
surface = "#24283b"
text    = "#c0caf5"
accent  = "#7aa2f7"
faint   = "#414868"
ansi = [
  "#15161e", "#f7768e", "#9ece6a", "#e0af68",
  "#7aa2f7", "#bb9af7", "#7dcfff", "#a9b1d6",
  "#414868", "#ff7a93", "#b9f27c", "#ff9e64",
  "#7da6ff", "#bb9af7", "#0db9d7", "#c0caf5",
]

[effects]
scanline_opacity = 0.0
bloom            = 0.0
flicker          = 0.0

[font]
size = 9.0
"##;

    #[test]
    fn palette_overlay_repaints_colour_and_leaves_the_look_alone() {
        // The whole point of the overlay. A colours-only file rewritten on every
        // theme switch must not decide how much CRT you get.
        let base = parse(DEFAULT_THEME_TOML).expect("parses");
        let out = overlay_palette(&base, OMARCHY_PALETTE).expect("palette applies");

        assert_eq!(out.bg, hex("#1a1b26").unwrap(), "palette owns the colours");
        assert_eq!(out.accent, hex("#7aa2f7").unwrap());
        assert_eq!(out.ansi[1], hex("#f7768e").unwrap());

        assert_eq!(out.scanline_opacity, base.scanline_opacity);
        assert_eq!(out.bloom, base.bloom);
        assert_eq!(out.flicker, base.flicker);
        assert_eq!(out.vignette, base.vignette);
        assert_eq!(out.glow, base.glow);
        assert_eq!(out.jiggle, base.jiggle);
        assert_eq!(out.screen_glare, base.screen_glare);
        assert_eq!(out.font_size, base.font_size, "the theme owns typography");
        assert_eq!(out.cell_h, base.cell_h);
        assert_eq!(out.font_family, base.font_family);
    }

    #[test]
    fn palette_overlay_rederives_the_colours_that_follow_the_accent() {
        // cursor, complement and human are derived from the accent when the file
        // leaves them out. Repainting the accent without recomputing them would
        // strand the old theme's cursor on the new palette.
        let base = parse(DEFAULT_THEME_TOML).expect("parses");
        assert_eq!(
            base.cursor,
            hex("#4ade80").unwrap(),
            "hacker pins its cursor"
        );

        let out = overlay_palette(&base, OMARCHY_PALETTE).expect("palette applies");
        let accent = hex("#7aa2f7").unwrap();
        assert_eq!(
            out.cursor, accent,
            "no cursor in the palette → the new accent"
        );
        let comp_h = (accent.h + 0.5).rem_euclid(1.0);
        assert!((out.complement.h - comp_h).abs() < 1e-4);
        assert!((out.human.h - comp_h).abs() < 1e-4);
    }

    #[test]
    fn palette_overlay_takes_the_label_only_when_the_palette_gives_one() {
        let base = parse(DEFAULT_THEME_TOML).expect("parses");
        let out = overlay_palette(&base, OMARCHY_PALETTE).expect("palette applies");
        assert_eq!(out.name, "tokyo-night", "the palette names itself");
        assert_eq!(
            out.icon, base.icon,
            "but it shipped no glyph, so the theme keeps its own"
        );

        let unnamed = OMARCHY_PALETTE.replacen("name = \"tokyo-night\"\n", "", 1);
        let out = overlay_palette(&base, &unnamed).expect("palette applies");
        assert_eq!(out.name, base.name);
    }

    #[test]
    fn a_broken_palette_is_an_error_rather_than_a_half_painted_theme() {
        // load_custom turns this into a message the reload loop prints while
        // keeping the theme already on screen.
        let base = parse(DEFAULT_THEME_TOML).expect("parses");
        assert!(overlay_palette(&base, "[colors]\nbg = \"#000000\"\n").is_err());
        assert!(overlay_palette(&base, "not toml at all {{{").is_err());

        let short_ansi = OMARCHY_PALETTE.replacen("\"#c0caf5\",\n]", "]", 1);
        let err = overlay_palette(&base, &short_ansi).expect_err("15 ansi entries is not 16");
        assert!(err.contains("16"), "the error names the constraint: {err}");
    }

    #[test]
    fn load_custom_lays_the_palette_over_the_theme_and_survives_its_absence() {
        let dir = std::env::temp_dir().join(format!("td-palette-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let theme = dir.join("theme.toml");
        let palette = dir.join("palette.toml");
        fs::write(&theme, DEFAULT_THEME_TOML).expect("write theme");

        // No palette named: the theme stands on its own, exactly as before.
        let out = load_custom(&theme, None).expect("theme alone loads");
        assert_eq!(out.bg, hex("#03100a").unwrap());

        // Named but not yet written — the external system may not have run. Not
        // an error; the theme's own colours are the right answer until it does.
        let out = load_custom(&theme, Some(&palette)).expect("a missing palette is not fatal");
        assert_eq!(out.bg, hex("#03100a").unwrap());

        // Once it lands, the colour moves and the CRT does not.
        fs::write(&palette, OMARCHY_PALETTE).expect("write palette");
        let out = load_custom(&theme, Some(&palette)).expect("palette applies");
        assert_eq!(out.bg, hex("#1a1b26").unwrap());
        assert_eq!(out.bloom, 0.9);

        // A broken palette says which file is at fault, so the reload loop can
        // print it and keep what is already on screen.
        fs::write(&palette, "[colors]\nbg = \"#000000\"\n").expect("write junk");
        let err = load_custom(&theme, Some(&palette)).expect_err("a broken palette is an error");
        assert!(err.contains("palette"), "the message names the file: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    /// The phosphor gauge's contract, which every border halo in the window
    /// inherits by going through [`phosphor`]: nothing at zero, exactly the
    /// halo as built at one, and at the top four times as hot (capped at fully
    /// lit) and twice as wide — with nothing but heat and width moving.
    #[test]
    fn the_phosphor_gauge_is_none_at_zero_the_house_at_one_and_four_times_at_the_top() {
        let ink = gpui::hsla(0.33, 0.9, 0.6, 1.0);
        let halo = gpui::BoxShadow {
            color: ink.alpha(0.2),
            offset: gpui::point(gpui::px(0.), gpui::px(1.)),
            blur_radius: gpui::px(16.),
            spread_radius: gpui::px(2.),
            inset: false,
        };
        assert_eq!(
            phosphor(0.0, halo.clone()),
            None,
            "all the way down, no halo at all"
        );
        assert_eq!(phosphor(-3.0, halo.clone()), None, "below zero is zero");
        assert_eq!(
            phosphor(1.0, halo.clone()),
            Some(halo.clone()),
            "the house setting is the halo exactly as it was built"
        );
        let top = phosphor(PHOSPHOR_MAX, halo.clone()).expect("lit at the top");
        assert!(
            (top.color.a - 0.8).abs() < 1e-4,
            "four times as hot: {}",
            top.color.a
        );
        assert_eq!(top.blur_radius, gpui::px(32.), "twice as wide");
        assert_eq!(
            (top.offset, top.spread_radius, top.inset),
            (halo.offset, halo.spread_radius, halo.inset),
            "only the heat and the width move"
        );
        let hot = gpui::BoxShadow {
            color: ink.alpha(0.5),
            ..halo.clone()
        };
        assert_eq!(
            phosphor(PHOSPHOR_MAX, hot).map(|s| s.color.a),
            Some(1.0),
            "a hot halo caps at fully lit"
        );
        assert_eq!(
            phosphor(99.0, halo.clone()),
            phosphor(PHOSPHOR_MAX, halo),
            "past the top is the top"
        );
    }

    /// A saved grade has none of the floating document's keys, and that has to
    /// read as the document it drew: as bright, as solid, and lit by the phosphor
    /// it was saved with. Reading its glow as the dial's own neutral would dim
    /// the square of anyone whose phosphor is off the house value.
    #[test]
    fn a_grade_from_before_the_document_gauges_draws_the_document_it_drew() {
        let old: Grade = toml::from_str("brightness = 0.7\nphosphor = 2.5").unwrap();
        assert_eq!(old.doc_grade(), None, "no pass for an undressed document");
        assert_eq!(old.doc_clear_at_edge(), 0.0);
        assert_eq!(old.doc_glow_at_edge(), 2.5, "follows the border gauge");
        for k in [
            GradeKey::DocBrightness,
            GradeKey::DocContrast,
            GradeKey::DocClear,
            GradeKey::DocGlow,
        ] {
            assert_eq!(old.get(k), None, "{k:?} stays unset, not neutral");
        }
        let saved = toml::to_string(&old).unwrap();
        assert!(!saved.contains("doc_"), "and an unset dial writes no key");
    }

    /// Unset follows; set is its own, and zero is a set value that means none.
    #[test]
    fn the_document_glow_leaves_the_border_gauge_only_when_it_is_moved() {
        let mut g = Grade::neutral();
        g.phosphor = 3.0;
        assert_eq!(g.doc_glow_at_edge(), 3.0);
        g.set(GradeKey::DocGlow, 0.0);
        assert_eq!(g.doc_glow_at_edge(), 0.0, "none is not unset");
        let back: Grade = toml::from_str(&toml::to_string(&g).unwrap()).unwrap();
        assert_eq!(back.doc_glow, Some(0.0), "and it survives a save");
        assert_eq!(g.reset_gauges().doc_glow, None, "reset follows again");
    }

    #[test]
    fn the_document_grade_spans_the_cell_grades_range_and_is_off_at_neutral() {
        let mut g = Grade::neutral();
        assert_eq!(g.doc_grade(), None);
        g.set(GradeKey::DocBrightness, 0.5);
        g.set(GradeKey::DocContrast, 0.5);
        assert_eq!(g.doc_grade(), None, "dragged back to the middle is off");
        g.set(GradeKey::DocBrightness, 1.0);
        assert_eq!(g.doc_grade(), Some((2.0, 1.0)));
        g.set(GradeKey::DocBrightness, 0.5);
        g.set(GradeKey::DocContrast, 0.25);
        assert_eq!(g.doc_grade(), Some((1.0, 0.5)));
        g.set(GradeKey::DocBrightness, 0.0);
        g.set(GradeKey::DocContrast, 0.0);
        assert_eq!(
            g.doc_grade(),
            Some((DOC_GAIN_MIN, DOC_GAIN_MIN)),
            "the bottom of the dial is dim, not black"
        );
        g.set(GradeKey::DocClear, 5.0);
        assert_eq!(g.doc_clear_at_edge(), DOC_CLEAR_MAX, "always findable");
        g.doc_clear = Some(f32::NAN);
        assert_eq!(g.doc_clear_at_edge(), 0.0, "a bad file draws solid");
    }

    /// A grade saved before the gauge existed has no `phosphor` key, and must
    /// open on exactly the glow it was drawn with. A turned gauge must survive a
    /// save, a reset must bring back the house glow rather than none, and a pane
    /// must be able to own the dial by name without owning anything else.
    #[test]
    fn a_grade_from_before_the_phosphor_gauge_opens_at_the_house_glow() {
        let old: Grade = toml::from_str("brightness = 0.2\ncontrast = 0.5\n").expect("loads");
        assert_eq!(old.phosphor, 1.0, "no key is the glow it always had");
        assert_eq!(Grade::default().phosphor, 1.0);
        assert_eq!(
            house_outer().grade.phosphor,
            1.98,
            "new defaults leave the legacy fallback unchanged"
        );
        assert_eq!(
            Grade::neutral().phosphor,
            1.0,
            "reset brings back the house glow"
        );

        let mut g = Grade::default();
        g.set(GradeKey::Phosphor, 0.0);
        assert!(
            !g.is_default(),
            "a turned gauge is not the default, so it is written"
        );
        let body = toml::to_string(&g).expect("serializes");
        let back: Grade = toml::from_str(&body).expect("round-trips");
        assert_eq!(back.phosphor, 0.0, "all the way down survives a save");
        assert_eq!(
            g.reset_gauges().phosphor,
            1.0,
            "RESET clears it with the main gauges"
        );
        g.set(GradeKey::Phosphor, 9.0);
        assert_eq!(g.phosphor, PHOSPHOR_MAX, "the dial stops at the top");

        assert_eq!(
            GradeChannel::parse("phosphor"),
            Some(GradeChannel::Phosphor)
        );
        let outer = Grade::default();
        let own = Grade {
            phosphor: 3.0,
            brightness: 0.9,
            ..Grade::default()
        };
        let pane = GradePins::only(GradeChannel::Phosphor).merge(outer, own);
        assert_eq!(
            (pane.phosphor, pane.brightness),
            (3.0, outer.brightness),
            "a pane that owns its phosphor owns nothing else"
        );
    }
}

/// Absolute path of the hot-reloaded "custom" theme file for THIS machine —
/// `$TD_THEME` if set, else `~/.config/terminal-delight/theme.toml`. Public so
/// the UI can show the user exactly where their editable theme lives and open it.
pub fn theme_path() -> PathBuf {
    if let Ok(p) = std::env::var("TD_THEME") {
        return PathBuf::from(p);
    }
    crate::instance::config_dir().join("theme.toml")
}

/// Open a path in the user's default handler (their editor, for a `.toml`).
/// Best-effort and detached — the spawned process outlives this call, and any
/// failure (no `xdg-open`, no handler) is swallowed so the UI never blocks.
/// Linux-only: terminal-delight targets the freedesktop desktop, so the opener
/// is `xdg-open` (macOS would want `open`, Windows `start`). The `cfg` lives in
/// the body — mirroring `apply_warp` — so the signature exists on every target.
pub fn open_in_default_app(path: &std::path::Path) {
    #[cfg(target_os = "linux")]
    let _ = crate::session::spawn_and_reap(std::process::Command::new("xdg-open").arg(path));
    #[cfg(not(target_os = "linux"))]
    let _ = path; // other platforms: no-op (see doc note)
}

/// Absolute path of the optional colour overlay — `$TD_PALETTE`, or `None` when
/// it is unset or empty. Unlike [`theme_path`] there is no default location and
/// no first-run seed: the file belongs to whatever external system writes it, so
/// its absence just means the theme's own colours stand.
pub fn palette_path() -> Option<PathBuf> {
    std::env::var("TD_PALETTE")
        .ok()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

fn mtime(path: &PathBuf) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Read the theme file and, when a palette is named, lay it over the result.
/// The `Err` carries a reason the hot-reload loop can print while keeping the
/// theme it already has, so a half-written file never flashes on screen.
///
/// A palette that is named but missing is not an error: the external system that
/// owns it may simply not have run yet, and the theme's own colours are the right
/// answer until it does.
fn load_custom(path: &PathBuf, palette: Option<&PathBuf>) -> Result<Theme, String> {
    let source = fs::read_to_string(path).map_err(|e| format!("theme {}: {e}", path.display()))?;
    let base = parse(&source)?;
    match palette {
        None => Ok(base),
        Some(pp) => match fs::read_to_string(pp) {
            Err(_) => Ok(base),
            Ok(src) => {
                overlay_palette(&base, &src).map_err(|e| format!("palette {}: {e}", pp.display()))
            }
        },
    }
}

/// Load the theme, seed the user config on first run, start the hot-reload watcher.
pub fn init(cx: &mut App) {
    let path = theme_path();
    let palette = palette_path();
    // first-run seed so "edit your theme" has a file to edit
    if std::env::var("TD_THEME").is_err() && !path.exists() {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        // Seeded from Clean, the design a new window wears, so "edit your
        // theme" starts from what is on screen.
        let _ = fs::write(&path, CLEAN_THEME_TOML);
    }
    let initial = load_custom(&path, palette.as_ref())
        .unwrap_or_else(|_| parse(DEFAULT_THEME_TOML).expect("embedded theme parses"));
    let custom = Arc::new(initial);
    let builtins = BUILTIN_THEMES
        .iter()
        .map(|(id, src)| {
            (
                (*id).to_string(),
                Arc::new(parse(src).expect("embedded theme parses")),
            )
        })
        .collect();
    cx.set_global(ThemeRegistry {
        builtins,
        custom: custom.clone(),
    });
    cx.set_global(OuterChoice(house_outer())); // warm cabinet; state restore may change it
    cx.set_global(ActiveTheme(custom));

    // Either file moving repaints: the theme file is the user's own edit loop,
    // the palette is the external system's. Re-statting the paths rather than
    // watching inodes is deliberate — it survives the staging-directory rename
    // that a theme switch performs.
    let paths: Vec<_> = std::iter::once(path.clone())
        .chain(palette.clone())
        .collect();
    let mut changes = crate::filewatch::Changes::new(&paths);
    let mut last = (mtime(&path), palette.as_ref().and_then(mtime));
    cx.spawn(async move |cx| loop {
        let executor = cx.background_executor().clone();
        changes.wait(&executor).await;
        changes = crate::filewatch::Changes::new(&paths);
        let now = (mtime(&path), palette.as_ref().and_then(mtime));
        if now != last {
            last = now;
            match load_custom(&path, palette.as_ref()) {
                Ok(theme) => {
                    // Warp is a global toggle now, independent of the theme —
                    // a hot-reload only restates colours/effects.
                    cx.update(|cx| {
                        // the user file is the "custom" registry slot; any
                        // scope pointing at it re-resolves on repaint
                        cx.global_mut::<ThemeRegistry>().custom = Arc::new(theme);
                        bump_theme_gen(cx); // invalidate per-pane theme memos
                        let outer = outer_choice(cx);
                        if outer.id == "custom" {
                            let th = resolve(cx, &outer);
                            cx.set_global(ActiveTheme(th));
                        }
                        cx.refresh_windows();
                    });
                }
                Err(err) => eprintln!("theme reload error (keeping current): {err}"),
            }
        }
    })
    .detach();
}

/// What [`init`] installs, from the embedded themes alone, with `outer` as the
/// window's choice: no theme file read or seeded, no hot-reload watcher. For a
/// test that builds a real pane, which must neither read the person's own
/// theme nor write one into their config.
#[cfg(test)]
pub(crate) fn init_embedded(cx: &mut App, outer: ThemeChoice) {
    let builtins = BUILTIN_THEMES
        .iter()
        .map(|(id, src)| {
            (
                (*id).to_string(),
                Arc::new(parse(src).expect("embedded theme parses")),
            )
        })
        .collect();
    cx.set_global(ThemeRegistry {
        builtins,
        custom: Arc::new(parse(DEFAULT_THEME_TOML).expect("embedded theme parses")),
    });
    let active = resolve(cx, &outer);
    cx.set_global(OuterChoice(outer));
    cx.set_global(ActiveTheme(active));
}
