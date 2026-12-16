# gpui, drawing and skins

Lessons from drawing Terminal Delight's surfaces with gpui, and from the skin and
palette system. Each one cost a shipped bug or a long hunt.

## Events and hit-testing

- **A capture-phase hook eats bubble-phase gestures.** gpui runs capture-phase
  listeners (`window.on_mouse_event` with `DispatchPhase::Capture`) before every
  bubble listener (`.on_scroll_wheel`, `.on_mouse_down`). The workbench routes the
  wheel by hand in `pointer_hook` → `bench_wheel` (`app/src/pane/bench.rs`) because
  under the barrel warp gpui hit-tests flat while the picture is bent, and it stops
  propagation. A ctrl+wheel wired at the pane root did nothing over the bench and
  shipped green. Before wiring a gesture, grep for the event type
  (`ScrollWheelEvent`, `MouseDownEvent`), not the registration method, and put the
  decision in one method both phases call.
- **A clipped canvas still reports its unclipped bounds.** Hand-recorded click zones
  under an `overflow_hidden` parent keep their full bounds, so content scrolled out of
  sight still takes presses. Intersect with `window.content_mask().bounds` in prepaint
  (`app/src/docview/notes_ui.rs` does). To scroll a bottom-anchored list by hand, use
  `.relative().top(px(back))`; a negative margin shrinks the container to nothing.
- **Bench controls are rectangles resolved by one listener on the pane root.**
  They are recorded during paint and read by a single listener behind everything, so
  `.occlude()` on a flyout over the bench cuts its own buttons off from the only
  handler that can read them (the review gallery's close button was dead this way).
  On that surface treat any occlude, block-mouse or stop-propagation as a bug by
  construction, and say "I read the wiring, I did not see it fire" until you have.
- **A fix on one face owes the other faces.** The floating document square shows on the
  Terminal and Workbench faces (`float_shows_on` in `app/src/pane.rs`), and the
  bench's capture-phase wheel hook runs before the pane root hears anything. Before
  fixing pointer or wheel behaviour, list every face the surface can appear on and
  every handler that sees the event, put the decision in the one function they all
  call (`size_by_wheel`), add a behaviour test per face, and say in the reply that the
  sibling face was fixed too.
- **gpui filters mouse events by the button a listener registered.** A handler that
  branches on `ev.button == MouseButton::Right` while its element registers only
  `Left` is dead code that reads like working code (it once killed the pane's
  right-click tray for months). Check the registration first; the guard is
  `pane_registers_every_button_its_mouse_handler_branches_on` in `app/src/pane.rs`.
- **gpui hover never says the pointer left the window.** `on_hover` fires on mouse move only;
  a pointer leaving the window (Wayland `Leave` arrives as `MouseExited` alone) or an
  element that stops being drawn sends no "left", so a hover bool copied into model state
  can stick true. For any hover-driven state, handle both exits: gate on
  `window.is_window_hovered()` or register `window.on_mouse_event::<MouseExitEvent>` (as
  the pane does), and clear the flag when the element is hidden. Re-entry over the same
  element sends no fresh "entered" either.
- **A control under the CRT warp needs its own hit test.** The barrel warp is a pixel post-pass
  and gpui hit-tests the flat tree, so a control in a bent tube is clicked where it is not
  (more than 60 px off at a corner). The bench records flat zones at paint
  (`benchdraw::zone`), un-bends the pointer with the pane's own coefficients
  (`workbench::unwarp`, the shader's inverse), and looks the point up last-painted-wins
  (`workbench::hit_at`). The wheel and the cursor go through one capture-phase hook painted last
  over the bench. `TD_HITDEBUG=1` prints each click's chain. Test it by finding where the tube
  shows a flat point (fixed-point iteration on the inverse) and asserting the flat lookup misses
  while the un-bent one lands; the miss stops the test passing vacuously.
- **A negative API claim is a grep away.** "The API cannot" and "small" read as measurements to
  the next agent. Before writing that gpui has no setter, grep the checkout TD builds
  (`ScrollHandle::set_offset` exists); before writing "negligible", compute the number, or say
  "unmeasured".
- **Key precedence is a table.** `app/src/keylayer.rs` decides what a keystroke on a pane is for:
  `Layer`'s declaration order is the precedence, topmost first (Help, Face, Window, Paint, the
  menus, …), and `route` walks the `LADDER` in that order. A surface that wants a key is a new
  `Layer` variant plus a rung. The bench is a base surface: Escape never leaves it (alt+k and
  the TERM chip do). The module has no `use` statements, so `rustc --test app/src/keylayer.rs`
  runs its tests in about a second; mutate the table, don't just read it.
- **Where a gesture starts from is not where it lands.** A Ctrl+Alt+↑/↓ walk of the left bar is
  seeded at the active task but steps off it (`tree::walk`): landing on the row the person is
  already on spends a press and reads as a dead key. →/← deliberately land on the seed, because
  there the seeded row is the thing being opened. For any gesture that re-enters a list, ask
  separately where it starts and where it lands.
- **gpui fills `key_char` for an alt chord.** `alt+r` arrives with `key_char` `"r"`, so a
  "printable" test that reads `key_char` without checking modifiers treats the chord as a
  letter; use `workbench::types_a_character`. A handler that ends every path with
  `stop_propagation` and runs before the workspace eats any chord it does not hand back, so
  the window's chords are one table (`keylayer::window_chord`) consulted on both faces.
- **Focus is not visibility.** In gpui a focus handle on a background tab's pane keeps answering
  `is_focused` while nothing draws it, so keystrokes go into a terminal nobody can see. Do not
  audit every producer of focus; recompute the invariant each frame from facts never in doubt:
  `plan_focus(active, focused pane's tab, overlay owns the keyboard)` in `app/src/main.rs`. The
  hand-kept list of overlays that own the keyboard is the part most likely to be incomplete.

## Skins and palettes

- **When no colour recipe clears a skin test on every palette, change the shape.**
  `no_state_ink_collapses_onto_the_accent_in_any_builtin_pairing` in
  `app/src/skin.rs` fails a skin whose `select` resolves to the accent, because an
  edge drawn in the accent vanishes into accent furniture. A filled slab is a
  different shape: draw it in `mark` with `ink_on_mark` text (`Emphasis::Bar`) and keep
  `select` for edges. Never exempt the skin or loosen the floor. Run the arithmetic
  over every palette first; the Omarchy palettes are in `app/palettes/omarchy`.
- **A palette role is not a text ink.** Of the palette roles (`bg`, `surface`, `text`,
  `accent`, `complement`, `human`, `faint`, `cursor`) only `text`, `accent`, `complement`
  and `human` are ink; `faint` is what a divider is mixed from and measures 1.2 to 1.6:1
  against its ground. Small print uses the skin token `ink_faint` (`app/src/skin.rs`,
  "meta text: counts, ages, paths"). Audit a surface with `grep -n 'th\.<role>'`: if nearly
  every hit is a `text_color`, the whole surface has the wrong token. The gate is
  `the_benchs_meta_ink_is_readable_on_every_builtin_palette`. And a number on chrome says
  what it counts, or it does not go on chrome.
- **Contrast is luminance only.** WCAG contrast answers "can I read this"; whether two
  meaning-colours are the same colour is CIE ΔE in Lab (about 2.3 is just noticeable,
  under about 10 reads as one colour). Two colours 1.1:1 apart in contrast were 107 ΔE
  apart. Both run headless off `terminal-delight skin`. A browser contrast probe must parse
  `color(srgb …)` (channels 0–1) and composite translucent backgrounds down to the root.
- **Most themes are one hue, so a hue rule is a tie.** A theme's `text` and `accent` are
  usually two shades of one hue, and `complement` and `human` are derived as the opposite,
  so any "farthest hue" rule meets a near-exact tie and the tie-break decides. Pick from the
  theme's own named colours instead (`app/src/notepaper.rs` does for sticky notes), weight
  hue distance by chroma, and test with a theme file's real hex values.
- **Ops overlay bases use the spine's material.** In the Ops look, every overlay base matches
  the left navigation spine (opaque smoked glass with its own grid softened underneath),
  while foreground cards use the desktop-facing glass of Config › Surfaces. Judge the two
  roles separately in populated native previews (Parker, 2026-10-22).
- **The active theme is shown by the tile's border and material.** Parker rejected a summary
  block and check badges for the palette's active theme: a thicker existing border with a
  light phosphor glow (Chalk: more contact-shadow depth), marking the theme actually running
  at that scope, inherited colours included.
- **Chalk's material is separate from the theme.** One Chalk surface follows the selected
  palette; a choice is shown by one centred highlighter strike; actions may have raised
  tactile stock; labels stay centred with no handwriting clipping. Terminal and document
  content keep their own look. A new surface is authored with its real inventory and a
  bounded native proof matrix, batched rather than looped for hours.
- **The robot stamp is authorship, so every skin wears it.** An agent's sticky note carries the
  robot stamp on every skin and note design, TERMINIMALIST included: `sticky::paint_stamp`
  is called from both paint paths and only `sticky::stamped` (the writer is an agent)
  decides it. No skin property may gate it. Check with `scripts/skin-atlas.py`, which posts
  an agent note through `leave_note` (export `HYPRLAND_INSTANCE_SIGNATURE` and
  `WAYLAND_DISPLAY` first).
- **The skin verb is a headless instrument.**
  `terminal-delight skin --theme <id|path> [--skin <id|path>] [--scale n]` prints every
  resolved ink and metric as JSON, so a legibility question becomes a contrast ratio with no
  window. `Skin::ring` is the one chrome-emphasis lever (chips, tabs, active rows), and the
  model/effort strip (`benchdraw::strip_face`) is the house reference for a readable control,
  its numbers kept as the `edge_rest`, `face_rest` and `ink_lit` tokens. Palettes Parker
  names by ear (tide, retro, last horizon) are user palettes under
  `~/.local/share/terminal-delight/palettes/`, not builtins: `--theme` cannot reach them and
  no in-repo test can gate them.
- **A data layer ships with a read-back verb.** A layer that resolves declarations into values
  (a theme, a token system, a config merge) gets a headless command printing the resolved
  values in the same commit: `terminal-delight skin` found two collisions on its first run
  (a state ink resolving to the accent's exact hex) that no reading of the source showed.
  Print values, not structure; warnings on stderr so stdout stays JSON; then turn the catch
  into a test over the whole cross product
  (`no_state_ink_collapses_onto_the_accent_in_any_builtin_pairing`). A doc or mockup takes
  its values from the verb, never from a second implementation.
- **A pane wears the program, not only its theme.** `TerminalView::resolved_theme` resolves the
  pane's theme and then `maybe_mode_theme` repaints it by what is running (Claude amber, Codex
  cyan, remote violet) only when the pane follows the outer theme and the window's AGENT THEME
  preference is on. For "why is this pane that colour", start at `resolved_theme`, not the
  launch path, and ask for two photographs (a shell pane beside an agent pane) before
  theorising.
- **Attention is not size.** Asked for more emphasis, do not scale: open the code of the surface
  Parker names as the standard (the right attention spine) and reuse its parts. Two levels,
  not a dial: raised is depth only, aglow is phosphor; most things are raised and one thing is
  aglow (`benchdraw::spine_frame` is built from the spine's own primitives; `SPINE_SHARE` keeps
  the agent bar kin to the spine, not a rival). Keep a budget (at most one lit row per shelf)
  and give glow a meaning: "glow should MEAN something, this is noise." Then take light away
  from everything that is not the point.
- **One resolver for state and appearance.** Any new visual state on the bench or the chrome is
  resolved in one function with a documented precedence, tested so that a later layer
  overrides only the fields it sets (`app/src/emphasis.rs`, after gpui-kit's
  `resolve_style`). A renderer never picks an ink from a bare boolean.
- **An SVG in gpui is a mask.** `gpui::svg().external_path(p).text_color(c)` rasterises a path to
  an alpha mask and tints it, which suits a one-colour mark and flattens anything with more
  colours. One colour: `svg()`, tinted. More: raster it at about seven times the drawn size and
  embed it (TD's own mark is `app/assets/img/logo-mark.png`, through `art::runtime_asset` and
  `gpui::img()`).
- **Vendor marks are never committed.** TD is public and MIT and a vendor's logo is its
  trademark, so provider marks are read from the user's config (`marks/<provider-id>.svg`),
  with initials as the fallback; a hand-drawn approximation of someone's logo is worse than
  none.
- **A container's size is not its contents' size.** `pane::HICON` is the header bar's height
  budget; glyphs inside it use `pane::CHROME_GLYPH`, derived beside it. An emphasis ratio
  survives a rescale and an emphasis offset does not, so size a dominant glyph as a multiple.
- **Chrome is written through the skin, never with literals.** Shape is data (`app/src/skin.rs`
  plus `app/skins/*.toml`, hot-reloaded). Resolve once per region (`skin::skin(cx, scale)`, or
  `skin::for_theme(cx, &th, scale)` inside a pane) and ask for elements: `sk.panel()`,
  `sk.row()`, `sk.chip()`, `sk.tab()`, `sk.btn()`, `sk.field()` and so on. Never write
  `px(9. * s)`, `.rounded_sm()` or `th.text.alpha(0.45)` into new chrome, and never branch a
  call site on which skin is active: a strategy is missing a value, and the fix belongs in
  `skin.rs`. Corners, borders and rules do not take the UI scale and lengths do
  (`sk.radius()`, `sk.rad_raw(v)` unscaled; `sk.px(v)`, `sk.rad(v)` scaled). A shape that
  is the data (the hue wheel's circle) may keep a literal, with a comment saying so. To look
  without a live window: `TD_SCRATCH=1 TD_SKIN=<path> terminal-delight`, with
  `TD_TRAY_DEMO=1` for the densest tree.
- **Never copy a tuned metric between skins.** A number is only meaningful against the ink
  density around it: a 2 px rail reads in a skin full of lines and reads as a scratch in one
  with no panel edges. Write what a tuned constant was tuned against in its comment, and
  expect a sparse new surface to want the larger values.
- **The bench has one attention resolver.** `app/src/emphasis.rs`: `Emphasis` runs
  Quiet < Reading < Active < Escalated, `facet(tier, theme)` is the only place a tier becomes
  colour (waiting-red is the escalation and nothing else; the accent is the active register
  and nothing else), and `clothe` fixes the precedence shape, then tier, then runtime. A new
  visual state is a rung or a `Facet` field, never a boolean at a call site.
  `emphasis::meta()` is the readable secondary ink; `th.faint` is for marks, never words.
- **Judge small things at their real size.** A mockup is drawn big enough to look at, which
  flatters anything that depends on scale (corner-tick brackets read as debris at a real tab's
  size). Draw markers, badges and dividers at their shipping pixel size or say the mockup does
  not settle them, and get the build on screen before asking for sign-off.
- **The bench wears the pane's gauges.** Type goes through `Skin` (`sk.pt(Step::…)`,
  `sk.tpx(base)`, `sk.with_type`), chosen at the call site; ink is applied once to the whole
  palette (`pane::graded_palette`, short-circuited by `Grade::colour_is_neutral`), so call
  sites keep spelling `th.faint`. Chrome takes the scale gauge and content takes the text-size
  gauge. Crawl is excluded from the bench by design.
  `every_size_on_the_bench_goes_through_the_gauge` guards it.

## The workbench and questions

- **A question is drawn in two places by one builder.** `answer_chips`
  (`app/src/pane/bench.rs`) builds controls for both the card opened from the rail and
  the block pinned under the body when an agent stops to ask; the pinned one is
  commoner and has nothing selected. A control gated on `selected()` alone is missing
  from it (SUBMIT ANSWERS once was). Resolve through
  `self.bench.selected().or_else(|| self.bench.waiting_question())`, as `Bench::act`
  does. Tests over `Round` and `Bench` cannot see a draw call; stage a real round to
  look.
- **A text helper covers the small inks, not the content.** In
  `app/src/benchdraw.rs`, `micro()` has about eighty call sites but draws only
  secondary inks (subtitles, origins, tags); a card's real content is direct
  `.child(<string>)` leaves. To make a whole surface do something (selectable text,
  say), enumerate the leaves mechanically
  (`grep -nE '\.child\((&?[a-z_]+\.(clone|to_string)|"|format!|clip\()'`) and print
  what each one says, not how many there are.
- **A clear on an edge must clear every field keyed by the same id.** `Bench::clear_surfaces`
  destructures the whole struct, but per-surface state also lives on `TerminalView`
  (`wb_live_q`, `wb_queued`). Clearing the bench and not those left a pane reporting
  "waiting on you" forever, and would type a line meant for a departed agent into its
  replacement. Grep for every field keyed by the id type, not just the struct.
- **Do not construct what you will not draw.** Building a UI element can have side effects:
  `benchdraw::sel` registers a text run into the selection sink when the element is
  constructed, and `benchdraw::resolve` later asks every run for bounds, which panics for
  a run nothing painted. When one surface replaces another, make them arms of one match so
  the unchosen one is never built; an override applied after the fact cannot avoid it.
- **A control has two gates: draw and press.** One decides whether it is drawn, one whether
  the press runs. Fixing only the draw gate turns a missing button into a dead one, which
  is worse. When a fix changes which surface a control asks about, change every site that
  asks the same question, or route them through one accessor, and assert in one test that
  it draws and that the press resolves to the same subject.
- **Legibility is not permission.** A control that cannot be pressed still carries a fact
  someone needs: the bench's MODEL and EFFORT dials went blank for every working turn because
  "not pressable" and "nobody chose this" shared one ink. Liveness belongs to the affordance
  (caret, cursor, border), never to the value, and the chip keeps its place either way.
  `benchdraw::dial_ink` takes no liveness argument, so the regression cannot come back
  through it.
- **A renderer contains no decisions.** Decisions on the bench are pure tables in `workbench.rs`
  (`shows`, `peel`, `live_move`, `hit_at`, `unwarp` …) and `benchdraw.rs` only draws;
  `benchdraw::tests::a_renderer_contains_no_decisions` guards it. The bench is a child module
  of the pane (`app/src/pane/bench.rs`, `use super::*`), so it reads the view's private fields without
  widening them, and a scan fails if a `fn bench_` grows back in `pane.rs`. The bench draws
  with no vignette (`workbench::vignette_on`) and no sticky note; Escape peels overlays
  outermost first and never takes the question.

## Layout

- **Hold a wrapping row at its height with a grid cell, not a number.** gpui cannot
  report an element's height mid-layout, but it has CSS grid: put the row and an
  invisible stack of two empty chips (built by the same `control_chip`, `opacity(0.)`)
  in one cell (`.grid().grid_cols(1)`, `col_start(1).row_start(1)` on both). The cell
  is as tall as the taller in every skin's own metrics. Give the real row
  `.self_start()`, or the grid stretches it and the chips grow.
- **Give a card a definite width.** A card laid out as `div().w_full().max_w(px(N))` is
  measured at the page's width, where its text wraps less, so it comes out a line short
  and its shrinkable children (an `overflow_hidden` list has a minimum size of zero)
  absorb the difference: a list loses its last row. Use `.w(px(N)).max_w(gpui::relative(1.))`
  and mark lists and fields `.flex_shrink_0()`. The same holds for any reading column of
  wrapping text (the Settings book computes its column width). Photograph a new card
  before trusting it.
- **A tooltip is prepainted after everything else.** gpui prepaints the root, then deferred
  draws, then the tooltip, so a frame-global flag set from a tooltip's `render` arrives
  after every pane registered its warp tube. `warp::flatten()` clears and re-pushes the tube
  list for that reason. The `.tooltip()` builder runs once when hover starts and its view
  is cached, so per-frame work belongs in the view's `render`; `.tooltip()` needs an element
  with an `.id()`.
- **Half the ancestor is not half the box.** A pixel size computed from an ancestor's width
  is off by every border and padding between them. An absolutely positioned child's
  `gpui::relative(f)` resolves against its own container, so `.w(relative(0.5))` on two
  opposed `.absolute()` children meets exactly at the centre at any width; centre a line
  with an `inset_0` flex row and `justify_center`. A derived pixel number is fine for
  travel, where overshooting is free.
- **A container a UI set can empty needs its own collapse rule.** Hiding every child leaves
  the container's `min_h`, padding and a corner child's minimum holding the space open
  (`top_bar_is_empty` folds the empty top bar). Photograph the hide-everything combination,
  including hand flips layered on the set, before calling a hide feature done.
- **Before narrowing a rect, find what hangs from it.** Narrowing the bench's Alt outline to a
  link's words pushed the chip anchored to its right end off the card. Search for children
  positioned against the element (`.right(`, `.left(`) and photograph the smallest and
  edge-most case.
- **Text in a flex row never wraps.** gpui measures text in a `flex_row` at full length.
  Wrapping text is one `StyledText` per line in a width-bounded block (`div().w_full()`), and
  a caret is a `HighlightStyle` on the character it sits on, with a space appended to hold it
  at the end of a line (`notes_ui::caret_span`). A symptom that changes with the cursor's
  position means the cursor is a layout participant. Prove it by recording the element's
  zone and asserting its drawn height in the pane harness.
- **An exact flex fit wraps down.** A gpui `flex_wrap` row whose children sum to precisely the
  container width wraps one item early. Size columns with slack and make any row-count model
  demand the same slack (`TRAY_FIT_SLACK` is added to the column width and subtracted in the
  tray's wrap count): both halves or neither. Arithmetic over an inventory cannot see a
  renderer's rounding, so ask for a photograph of any layout claim.
- **`flex_none` wins, and that can be the bug.** `flex_none` is grow 0 and shrink 0, so when a
  column runs short its `flex_1` sibling absorbs the whole deficit, down to zero (the left
  bar's tree vanished behind the usage slot on a short window). Give the flexible child a
  `min_h` floor and let the declaring child shrink (`.flex_shrink(1.).min_h(px(0.))
  .overflow_hidden()`). The check on any column with one declared-height child: at half the
  height, which child goes to zero?
- **A row `gap` goes between every pair.** In a row whose left edge is measured (the mother bar's
  tabs line up with the terminals below by the same arithmetic), a `gap` silently adds terms
  to the sum. Such a row gets no `gap`; put the spacing on the child that wants it.
- **Check a chrome glyph against the font actually resolved.** TD wears the desktop's font
  (`fc-match monospace`, what `omarchy font set` writes) unless a theme names a family, and a
  glyph that font lacks renders as blank space, which reads as a missing affordance. Check with
  `fc-list ":charset=25be" file` against `fc-match monospace file`; an emoji is not a safe
  fallback. Prefer ASCII, a verified Nerd Font icon, or a shape drawn from primitives
  (`Workspace::triangle`).

## GAUGES and the grade

- **A new grade channel hides behind catch-all arms.** Adding a GAUGES channel, the
  compiler finds the exhaustive matches but not: the tray's label map and the slider
  readout's `_ =>` arms, `PANEL_H_EST` beside the tray in `app/src/main.rs`, and the
  literal key lists in `grade_percent_round_trips_across_every_channel` and
  `every_grade_channel_is_addressable_and_merges_independently` (the second fails only in
  the test build, so run `cargo test --no-run` as well as `cargo check`).
  `glare_is_a_channel_that_pins_and_persists` asserts the channel count as a literal.
  Grep for `_ =>` arms over `GradeKey` before the first build, add `g_<name>` to all nine
  language tables, update the MCP `GradeReport` and `ConfigPatch`, and decide on purpose
  whether the channel belongs in `is_neutral` and what `neutral()` returns, which is what
  RESET restores.
- **A post-process grade takes whatever stands over its rect.** The glow pane's brightness
  and contrast run in the CRT pass, which cannot tell what painted a pixel, so anything
  over the document is graded too (the GAUGES tray once dimmed with it). Keep a rect out
  with `keep_from_doc_grade` (its own list, composed after the grades);
  full-window click-catchers use `keep_panels_from_doc_grade`. gpui's
  `on_children_prepainted` fires before the children prepaint, despite its name, so a
  keep-out that relies on order is silently dropped. A gpui shadow fills the box it is
  cast from, so a shadow between a see-through document and the terminal hides the text.
  `scripts/doc-grade-check.sh` is the pixel check; photograph over real text, not only a
  darker pixel.
- **A pane's opacity is a desktop cutout.** `active_opacity`/`inactive_opacity` paint the
  field with `Background::desktop_cutout` (`pane::field_fill`), and patch `0014-tube-alpha`
  keeps alpha through the bent tube; fullscreen stays solid. Xvfb has no compositor, so
  measure alpha in a hidden window on Hyprland (`grim -T`, read the PNG's alpha inside the
  field, against a solid control), cropping inside the pane.
- **Classify an effect by where it paints.** When switching a visual layer off, list each
  effect with the surface it draws on, not its category: "glow is chrome" kept the pane
  header's bloom, which is a shadow cast down onto the screen. An artefact in your own
  photograph that you have not traced is yours until one `rg` says otherwise.

## Trays and menus

- **Shape a rule's accessor to the weakest call site.** Only one tray had a height cap
  because only it held the `Window` the old cap needed. `Workspace::tray_band()` reads a
  band measured off the previous paint, reachable from `&self` everywhere, and a census
  test counts the call sites of `tray_max_h`/`tray_card_h`, so a new tray that skips the
  rule fails.

## Overlays over the panes

- **Build an overlay's scrim with `Workspace::over_the_glass`.** The barrel warp is a
  screen-space post-pass that asks only whether a pixel is in a registered tube rect, so
  any overlay drawn over a pane is bent however flat it was built. `over_the_glass(panel,
  on_close, cx)` calls `warp::flatten()`, flat by construction; never hand-write
  `.absolute().inset_0().occlude()`. The guard
  `a_scrim_over_the_glass_flattens_it_by_construction` walks every `.occlude()` in
  `main.rs` and fails by name on any built elsewhere (legacy sites frozen by count). The
  price: the whole screen goes flat while an overlay is up. Verify by photograph on a rig
  whose session has a non-zero warp.
- **A surface over the panes wears the menu recipe.** Flat stops the bend; the chrome makes
  it read as floating rather than as a sticker. `rail_panel` is the reference: `.rounded(sk.rad_raw(8.))`,
  `.border_2()`, an accent border at 0.85, a fill of `darken(th.surface, 0.45)`, and the
  `float_shadows` phosphor glow. Put the recipe in the builder (`over_the_glass_tip` for
  hover cards; `paint::card` for paint cards), and have its test read the expected tokens
  out of `rail_panel` rather than a frozen copy (`a_hover_card_over_the_glass_flattens_it_too`).
  Resolve theme, grade and skin in the surface's own `render` so it follows a theme change
  while open.
