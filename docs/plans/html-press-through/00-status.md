# Status: let a press reach the page (HTML press-through in the document reader)

Grade: 6/10 — changes how the reader treats presses and saves what the page's own script records; wrong for a while before anyone notices, and behind one documents.toml setting so cheap to switch off. The document reader's own first plan graded itself 7 and recorded that a 5–6 with one plan would have done (`docs/plans/gui-in-the-tui/00-status.md`), so this gets one plan page and one approval.
Stage: 8 build
Turned out to be: (filled in at the end)

- [x] 1 grade — 2026-12-10
- [x] 2 tracer round — headless Chromium set up as the reader sets it up; evidence/tracer.mjs, evidence/motion.mjs. A CDP click into a choice card: 56 ms, the page's notes script recorded the pick, no errors. Card-area re-photograph 8–13 fps on screen, 762 ms off screen. Census: 707 briefs, 8,251 pressable or hoverable things, 4,408 (53%) usable in the reader.
- [x] 3–6 combined plan — [brief](01-plan.html) — approved 2026-12-10 in chat, Parker: "hover would be super nice to have, let's get it in as well! <3" = presses and hover cards (slices 1–3); motion (slice 4) not in this build
- [ ] 7 second opinion
- [ ] 8 build
  - [ ] slice 1 — presses reach the page (an expandable section, end to end)
  - [ ] slice 2 — the page's notes are saved through the existing notes write
  - [ ] slice 3 — hover cards appear
  - [~] slice 4 — motion: DROPPED. Parker, note on sec-build 2026-12-10: "animation in TD are basically a hard no at this point. we already have video, but animations inside html are just not that important."
- [ ] 9 two reviews
- [ ] 10 completion brief

## For a fresh session
- Parker asked on 2026-12-10, right after the choice-card work (PR #1566, issue #1565): "it seems like it could come through with some additional richness and interactability with html - assess and improve the html interaction surface in terminal delight if it makes sense".
- He said NO CUTOVER that day: merge, never restart or reinstall the running TD.
- The architecture this extends: `docs/plans/gui-in-the-tui/02-architecture.md` (least-confident decision 2, and the amendment that a live engine would be Chromium over DevTools, never Servo).
- Parker's notes on 01-plan.html (2026-12-10): picked "Presses and hover cards (recommended)"; asked "can i see and try and play in a different td?" — hand him a separately launched build of this branch to play with, never a cutover of his running one.

## Built (2026-12-10)

- Slices 1 to 3 merged into `dev/0.5.6` as pull request 1567 (merge 354f8d78). Slice 4, motion, dropped at Parker's word.
- Far box on a939021: fmt, clippy `-D warnings`, full suite twice, 7,709 passed, 0 failed. Clippy `--all-targets` here, exit 0 after 75a1371f.
- Mutation-checked: no `home()` before a band; a press that never re-reads the page; a hover on every move; the setting ignored. Unguarded: the two-frame wait in `arm()`.
- Removed the probe's own `confirm()` override: `cdp.rs` already answers every dialog.
- Not cut over. A demo window of this build runs on workspace 9 under `TD_SESSION=presstry` from `~/.cache/td-press-tracer/demo/`.
- Completion brief: `02-built.html`.

## Faster, and shipped (2026-12-11)

- Pull request 1569 merged into `dev/0.5.6` (merge e6a379bf): hover cards photographed ahead, the first press warmed, ticks and select lists answering, choice-card picks and pick-backs drawn from pictures taken ahead, and no status line on the notes bar for a save that works. Briefs `03-faster` to `08-shipped`.
- **Cutover planned for Monday 2026-12-14, Parker's word: "not urgent at all".** It is a session host restart, not a window swap: dev/0.5.6 has spoken wire 7b443117 since ca0ca364, and the running host (a47eabf8) and window (54a04905) speak 6a41b933. A host restart ends every agent in every pane; they resume from their saved lines. The comp-manager GPU jobs run on Nebius and are unaffected. `td-wave-follow` has `td-e6a379bf-wave` installed and holds at `waiting-restart`.
- The demo on workspace 9 (`TD_SESSION=presstry3`, `~/.cache/td-press-tracer/demo/`) can be stopped once the cutover is done. It has drifted to workspace 19 by itself twice; cause not found.
- Disk: this branch's and td-choice-press's build folders and six unused week-old installs were deleted (188 → 193 GiB free). Older Terminal Delight scratch, about 18 GiB by file size, waits for Parker's word.
