# Product calls and where work lives

Decisions Parker has made about what Terminal Delight is and how it should feel,
and where shelved or unfinished work sits. Read this before proposing a direction:
several ideas have been tried, decided against, or parked on a branch on purpose.

## Where unfinished work lives

- **Agent management is held off every release.** The branch feat/agent-management
  has no release target, Parker's call on 2026-10-21. Its
  PR 1069 targets dev/0.5.0 and stays unmerged until he says otherwise; agents
  continuing it push to that branch only and never install its build over the live
  terminal.
- **The T3-derived surfaces each have a plan with their open calls.** The INBOX spine and the
  Ctrl+Shift+E composer (`app/src/inbox.rs`, `entry.rs`; plan `docs/plans/t3-scuttle-entry/`),
  the right-bar flyout (`flyout.rs`; `docs/plans/right-flyout/`), adding a project from the
  composer (`addproject.rs`; `docs/plans/add-project/`), the pickers under the composer's
  chips (`docs/plans/t3-pickers/`), the UX pass (`docs/plans/t3-polish/`) and the Settings
  book with Code › Worktrees cleanup (`settings.rs`, `settings_view.rs`, `wtclean.rs`;
  `docs/plans/settings-monolith/`). Read the plan's `00-status.md` before touching one of
  them. Parker's direction for the flyout: artifacts are the focal point of the workflow,
  and the flyout plays into that. The LOOK AT ME shelf's order (the rail's, or
  newest-return-first, `inbox::LookOrder`) is still an open call.
- **Multibox: TD across machines.** The far window over ssh, the cross-machine Threshing Floor
  and Settings › Environments (`app/src/far.rs`, `farfloor.rs`; plan and calls in
  `docs/plans/multibox/00-status.md`). The cross-machine Floor has only run with both
  "machines" on one box; the real two-machine run is still open. Do not claim more than was
  run.
- **The phone app is experimental and stays off main.** The gateway and Flutter app live on
  the branch feat/mobile-hello (PR 844, a draft), whose mobile/README.md opens with a
  disclaimer and whose plan is docs/plans/mobile/ on that branch. Parker, 2026-10-19: "Very much in
  the lab … make it available and disclaim it … The GOAL is to make it hit Omarchy mobile!"
  Do not merge it into main or put it in a 0.x release.
- **List the plan folders before writing a plan.** `ls -dt docs/plans/*/` (newest first)
  finds the work yours sits under; `00-status.md` carries its grade, gate state and
  Parker's words. A plan folder states intent, while a pane's auto-generated title states
  whatever was on screen, so searching panes by topic misses it.

## Taste and gestures

- **"Just type" has one destination.** The bench's reply composer opens under the first
  character typed, and Parker loves it for having exactly one destination. Making the
  destination depend on the tab being read swallowed keystrokes meant for the agent; a
  comment requires `alt+m`. Before extending a loved gesture, name the property that
  makes it good and keep it.
- **A new surface hosts the old ones in place.** When the Settings book fronted older
  panels, "Open ↗" closed the book and raised the old panel, and Parker called it jarring:
  "Open SHOULD open it in place". Host older panels on the new container's own page
  (`host_or_root` in `app/src/settings_view.rs`), with a breadcrumb and back, Esc
  returning to the page, and frost the window behind any overlay. Only whole surfaces (the
  composer, the Threshing Floor) may close the container.
- **A pasted picture is an attachment, never a render.** A picture pasted into a note on a
  brief or Markdown document is attached to the element and listed as `[doc-image #n]`,
  numbered per document and never reused, with the path hidden (the map an agent reads
  gives it). Nothing is drawn in the document and nothing is clickable: a thumbnail,
  hover preview, click-to-open or inline image token is the overbuild Parker named. The
  numbering is `doc-image` so it is never mistaken for Claude's own `[Image #n]`.
  Attachments live in a sidecar beside the shared notes format
  (`app/src/docview/doc_images.rs`), not inside it.
- **Clean and UI CONFIG are settled in their plan.** Parker's decisions on the Clean design
  (no tube and no light anywhere, near-square corners, Clean bulldozes Quiet, new windows
  default to Clean, chrome hideable at an OUTER layer and one global PANE layer, a classic
  CONFIG dropdown where menu glyphs go) are in `docs/plans/clean-ui-config/00-status.md`;
  resume from it before changing either. Each design keeps its own look-dial deltas, skin
  pin and UI CONFIG choice (`app/src/looks.rs`); sizes, picture, palette, program colour,
  syntax and note paper stay the person's across designs.
- **One modifier per surface.** Parker's key layout: Ctrl drives the floating document (the
  glow pane), Alt the panes, Ctrl+Alt the left spine; Ctrl+PgUp/PgDn stay tab switching.
  Ctrl+↑/↓ steps the glow pane and Ctrl+Shift+↑/↓ pages it (`keylayer::glow_chord`),
  claimed only while a square floats. A new gesture follows this layout rather than
  inventing a fourth scheme. Collisions with programs in the pane are accepted: do not
  relitigate them or file issues pre-emptively; act when a real report arrives.
- **"Glass" in Parker's mouth is the outer paint card.** When he asks for a surface to sit on
  glass, he means the outer paint card's look (`paint::card`, the menu recipe), not the
  reader's frosted backdrop (`warp::set_focus_blur`). His words name what he sees; find the
  surface on screen that already has the look before reading a word as a renderer
  feature. A proposal needing a shader change for something that already exists is the
  tell.
- **Directory logos: TD's mark for a new install, never Omarchy art.** A new install seeds `/`
  to TD's own mark only when `dir-logos.toml` is absent (`dirlogo::seed_if_absent`).
  Parker's own machine maps `/` to the BFS emblem in his config; client directories wear
  the client's mark; never map an Omarchy wallpaper as a placeholder.
- **"Tabs across the top" names two surfaces.** The window's tab strip and the response
  card's groupings across the top of the workbench are both called tabs. When a complaint
  names a location rather than a symbol, name the candidates back in one line before
  building; likewise "the strip" (the bench's agent strip or the mother bar) and "the chip"
  (the scope chip or a register chip).
- **The machine does not decide an interaction is over.** A place Parker has put himself (the
  workbench face, a selected skin, a highlighted row, an open composer, a scroll position)
  is his until he moves it ("if I am in workbench I should stay locked in unless I
  specifically step out"). Before writing a line that resets person-owned state on a
  machine event, ask who decided; if not a keypress, click or script, do not write it. Gate
  the rule as a place: `nothing_in_the_bench_half_flips_the_pane_off_the_bench` refuses the
  verb anywhere in the bench half of the pane.
- **The Floor's relationship composer is reserved, so it cannot fold.** It holds a fixed row so
  opening a draft never moves the page under the cards a person clicks next
  (`composer_is_reserved_and_filter_stays_editable_while_choosing` pins it). Folding it
  inline moves the page; floating it covers the chart. Do not fold or float it again without
  Parker choosing among a shorter composer with one row of slots, a draft docked over the
  pool, or accepting a page shift.
- **The shortest reading goes last.** In any reading ladder (a response card, a brief) the
  fullest default comes first and the compressions after: somebody who opened a card has
  already decided to read, so the short form is what they drop to. A new register is an
  addition, never a takeover of an existing slot unless asked; and a one-line summary is the
  same text the thing opens on.
- **The shut strip reads project › groups › tabs.** With the tree shut, the mother bar's strip
  is a path: the project, its groups as chips drawn like the project (no tab bezel, the
  current one lit), then your group's sibling tabs, never sibling groups' tabs. A press on a
  chip goes there; it never re-scopes what the strip lists (`strip_chips`,
  `render_strip_head`). A tree row click goes to that branch's first tab (`go_to_branch`)
  and lights nothing; pins were retired.
- **Tokens are the unit, and Ŧ is the symbol.** Parker (2026-12-04): cost is shown in tokens,
  never API dollars ("Token cost means everything"), as Ŧ with a rounded shorthand: Ŧ250k,
  never 238,460 (`app/src/cacheclock.rs` carries the rule).
- **A remark in passing reaches two agents.** Parker runs about twenty panes and says things to
  whichever is in front of him, so the same note may reach a peer, who may have heard the
  fuller sentence. Before building anything he mentioned in passing, run
  `git log --oneline <your base>..<integration branch>` and `git log -S'<the symptom>'`; if a
  peer landed it, take theirs.
- **A page Parker reacts to is commentable.** Any document he is meant to react to (a proposal,
  an audit, options, mockups) ships through the briefing kit with notes on every section and
  figure, decided before the HTML is written, not added after.
- **Carry the decision, show the reasoning.** Handed open questions, Parker often wants the calls
  made, simply, with the reasoning on the page, so overturning one means rejecting a sentence.
  Prefer the answer that deletes work. Before recommending a deletion, check whether there is an
  approved design for the thing and whether its removal was ever recorded.
- **To show a look, convert the shape half first.** When Parker asks to see a look before going
  deep, sweep the shape-carrying properties (radii, boundaries, how selection is signalled,
  what is lit) across every visible surface rather than converting one or two surfaces whole.
  Name the surfaces left, say what the seam will look like, then stop and let him look.
- **Mock, then spec.** For visual work, draw several variants at real size in TD's own idiom
  (today's state as variant zero) with a recommendation; after Parker picks, redraw the winner
  with its measurements, its breaking states (collapsed, too long, empty) and a list of the
  numbers the mock does not decide. A caveat on a drawing says which direction its error runs.
- **Count an element's gestures before adding one.** Two agents on one branch stacked four
  gestures on one tab-strip heading, each change locally correct and the merge clean. Before
  adding a gesture to an element, read every handler already on it and say the count; re-read
  the element at the branch tip when another agent is committing there.
- **No telemetry, ever.** TD counts no installs and sends nothing home; success is what can be
  measured locally and public community signal. Parker vetoed a retention metric on this
  ground.
- **An affordance hidden at zero is never found.** A feature whose controls appear only after
  first use looks exactly like its absence to the one person who has to discover it. Ship the
  entry point visible at zero (a notes bar reading "0 notes", outlines on Alt) and match the
  affordance Parker already uses for the same act elsewhere; hide it only after he says it is
  in the way.

## Privacy

- **Bug data never carries terminal content.** TD's logs, crash records and bug reports may
  never hold scrollback, screen rows, typed input, pane titles (programs set them), cwd,
  command lines or a screenshot of the window. Counts, builds, versions, code locations and
  TD's own fixed-wording diagnostics only. Anything submitted climbs the consent ladder
  (`app/src/diag.rs`): logs stay on the machine; the 🐞 button writes a bundle locally and
  shows what is in it; handing it to an AI agent is a separate yes; filing on GitHub, with
  the exact title and body shown, is another. Check any new log line or report field for
  formatted terminal-derived values; panic text is redacted of quoted spans.

## What TD is

- **TD observes and gives access; it does not decide.** Parker, 2026-09-24: Jev and its
  plugin were removed from TD because "TD shouldn't be making decisions": no hosted-model
  dependency in the binary, and the attention surface stays deterministic, "for at least
  right now". Do not reopen it unprompted. The same line removed the loop engine and team
  budget from High trust agentic (2026-11-16).
- **High trust agentic: promoted orchestrators start teams.** With the per-window switch on,
  only a pane a person promoted (from its Floor card or pane menu) may call `start_team`
  (`app/src/team.rs`, `team_view.rs`; plan and calls in `docs/plans/high-trust-agentic/`).
  This does not loosen the rule that fan-out is Parker's to start in an ordinary session.
  When he says to lean on a Codex pane beside you, he means that visible pane: read
  `floor_position` and the line's direction before reaching for a headless run.
- **MCP ships off; a person opts in.** Parker (2026-10-21): MCP off out of the box is right,
  and MCP security changes are made intentionally and completely in a minor release, never
  trickled into a release candidate.
- **TD's way into Omarchy is Install › AI.** Parker positions TD as an agentic work surface,
  not a minimal terminal, and Omarchy's Install › Terminal is gated to official packages,
  so the pitch is an Install › AI row modelled on the Herdr Desktop and T3 Code entries.
  `install.sh` at the repository root is live on the docs site and follows the latest
  release. The upstream pull request is omacom/omarchy#17625, sent from the
  parker-brown-family/omarchy-contrib fork. Upstream is omacom/omarchy, default branch
  `quattro`.
- **TD is an agentic work surface, not a minimal terminal.** Parker (2026-10-15): "we are the
  new AGENTIC WORK SURFACE ala .. IDES from back in the day." Its weight beside a lean
  terminal is accepted; account for memory by part, never chase it at the cost of features.
  Omarchy-native integration (default terminal, theme following, launch contract) is still
  wanted.
- **TD observes and gives access; it does not judge.** Parker (2026-11-16): "we are NOT
  building a judgement engine", and graph work must "REALLY stay on observability and
  access". Sort every agent feature into access (a person's grant, a launcher that does what
  it is told), observability (who did what, from records that exist), or judgement (decides
  done, refuses on an invented policy, advises agents), and build only the first two. Fixed
  safety walls a person cannot change are fine. The removed loop engine is kept at the ref
  refs/attempts/high-trust/loop-engine in the multibox worktree.
- **Filming tooling stays out of the open-source repository.** The shorts and filming pipeline
  was landed and removed the same day (Parker: "a failed automation experiment that we are
  not ready for and does not belong in the open source repo"), and the film kit lives outside
  the repository too. A skill that names a path the repository lacks is a skill problem, not
  missing work: check whether an absence is a decision before landing something into a
  public repository.

## Settings Parker has shaped

- **Skills are additive, under Agents, with no launcher required.** Parker's Skills Manager
  shape (2026-11-05): global selection under Agents first, session controls second,
  reachable from terminal or workbench; TD additions keep personal skills and explicit
  exclusions; the master switch sits in the main section and hides the list while keeping
  selections; the dialog stays small and the same size across the switch; one import field
  recognises the source. A skill's checkmark means confirmed available, not used by the
  model. No startup line is typed into a shell: he asked for silence.
- **The left bar's usage slot: length is what you chose to see, loudness is what is spent.** One
  row per subscription, the solid rail the week and the notched rail the session, colour
  intensity tracking urgency. Bar length follows the spent/remaining toggle; colour never
  does, so inverting the display cannot make an exhausted allowance look calm. `app/src/slot.rs`
  keeps `Reading` as fresh, stale or unknown, and the hatch is chosen before the colour ramp,
  so an uncollected window never draws as a bar of length zero. The window sweeps usage
  records itself (`USAGE_SWEEP_SECS`), and `adopt_usage_records` swaps records and provider
  marks together. Provider marks are not vendored: they are read from the user's own config
  and drawn as a tinted single-colour mask.
- **Zed's renderer is GPL; TD is MIT.** In the pinned Zed checkout only `gpui` is Apache-2.0;
  `ui`, `theme`, `component`, `markdown` and `acp_thread` are GPL-3.0-or-later and are read as
  reference, never added to `app/Cargo.toml`. Check a crate's `license` before designing
  around it. Markdown in the pane comes from `comrak`. TD has no webview.
