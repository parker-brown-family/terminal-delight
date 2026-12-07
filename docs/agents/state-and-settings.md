# Persisted state, defaults and settings

Terminal Delight saves layouts, settings and per-pane state to disk and reads files
written by older builds. Absence is a value here: a file or field nobody wrote is
not the same as one somebody set to nothing.

## First runs and seeds

- **Seed a default only when the file is absent.** An existing empty file is somebody's
  answer: the logo picker's ✕ on the last mapping leaves exactly that, and reseeding
  it hands back what they removed. Check `path.exists()` before loading
  (`dirlogo::seed_if_absent`; `fav::init` is the precedent), test that an existing
  empty file is never reseeded, and write the seeded file's assets first.

## New fields on old files

- **A new switch reads absent as the old world.** Every saved file lacks a new field, so
  whatever a missing key resolves to becomes the behaviour for every existing user at
  the next launch. Encode what an old file means on the field itself: the CRT switch is
  `#[serde(default = "yes", skip_serializing_if = "is_true")]` in `app/src/theme.rs`, so
  absent means on and only `crt = false` is written; `Default` and `neutral()` keep it
  on; only the fresh-install constructor (`house_outer`) and the GAUGES toggle write
  false. Test against a real old file, not a round trip of the new struct.
- **No backwards-facing code for older builds.** Parker (2026-10-22): do not write extra state
  so an older build or a rollback reads a newer file correctly ("do not write code that
  will generate backwards facing technical debt"). Add the one new key and say the cost
  once in the plan: an older build may read the new state as the old default. Fail-closed
  handling of an unknown word in the current format still stands, and reading an absent
  key as the old world is not a shim.
- **Splitting one setting into two is a migration.** When one dial becomes two, every file on
  disk was written under the old rule and says nothing about the new field, so its absent
  state must mean "as before", never neutral. The worked example is the bench's text size:
  `bench_size: Option<f32>`, where `None` follows `text_size`, collapsed in one accessor
  (`bench_gauge` in `app/src/theme.rs`). Reads return the resolved value and writes store
  `Some`; equality compares the `Option`; Reset releases to `None`, not to a pinned value.
- **Test the default that ships.** `#[serde(default = "…")]` fills a field missing from a
  document being deserialised; it has nothing to do with `Default::default()`. With no
  config file on any machine, `unwrap_or_default()` is the only branch that runs, so a
  switch meant to default on shipped off while eleven tests passed. Write `Default` by hand
  when a serde default exists for the same field, so both read one function, and assert the
  shipped default with no config present.

## One fact, one resolver

- **Two readers of one fact will disagree.** A displayed value with a fallback chain needs one
  resolver every reader calls: the bench's model dial resolved through three rungs (a press,
  the `--model` flag on the resume line, the harness) while the menu it opens lit its row from
  the first rung only, so a pane launched with `--model opus` showed OPUS over a menu with
  nothing marked. Extract `fn <thing>_now(&self) -> (Value, bool)`, the `bool` saying somebody
  chose it, and grep for the second reader whenever you touch a chain. Two affordances for one
  piece of state is a contradiction in whichever mode nobody tested: delete one.
- **Where a leaf sits is the default.** `workbench::resolve_leaf` falls back to the first leaf,
  so a response card's chip order is what it opens on, and a visual reorder silently changes
  every reader's default. When you move a leaf, tab or `Register` variant, say what the card
  now opens on and assert `resolve_leaf(None, &leaves)` in the same test as the order.
- **Correct on the event, not the frame.** The tree once force-expanded the active branch on
  every frame, so folding the branch you were in was silently overruled. A rule that corrects
  state while drawing cannot tell a stale state from one a person just chose; it moved to
  `Workspace::reveal_active_branch`, called where a different tab becomes active. The tell: a
  function joining a persisted flag to a live cursor with `&&`.
- **A slider percent is not a factor.** The tray draws a gauge's track fraction as a percent:
  text size spans 0.6 to 2.0 with neutral at 28.6%, so "65%" is a factor of 1.51. Convert only
  through `GradeKey::to_percent` and `from_percent`; the MCP config API speaks percent, the
  `Grade` stores factors, and nothing between them converts for you.
- **A fallback in an accessor turns its callers' else into never.** When `Bench::showing()`
  gained a default, every `None =>` arm downstream went dead, and the live question drawn there
  vanished while still answerable. Before adding a fallback to an accessor that returns an
  `Option`, grep its call sites for `None`, `else`, `unwrap_or` and `is_none` and read each.
- **An env var that forces a setting is not the setting.** `TD_MCP_WRITE` only forces MCP
  writability on for a headless launch; the real switch is persisted in the session state.
  Before treating a variable as what keeps a setting alive, look for the saved value.
- **A copied default is an override.** A default copied into a pane at birth leaves nothing to
  inherit, so changing the window's value reaches no pane. Parker's rule: the outer scope is the
  default, and an inner value is sticky only if a person set that value. Resolve defaults at
  read time against a live scope, and record provenance per value at the moment of the write.

## Settings Parker has shaped

- **Paint favourites are tagged ids.** The paint overlay's shelves are favourites (first, `f`),
  colour sets and desktop palettes (`z` cycles; `⇧F` stars what the pane wears; `d` hands it
  back to the desktop). `~/.config/terminal-delight/favourites.toml` stores `set:<name>` and
  `palette:<name>` so a desktop theme and a colour set of one name stay distinct; entries that
  do not resolve are skipped and kept. A shelf is an enum, never an index (`theme::shelves`
  returns only what is showable). `f` shadows `flexoki-light`'s letter on the desktop shelf,
  and a test in `palette.rs` asserts that is the only one.
