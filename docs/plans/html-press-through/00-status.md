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
