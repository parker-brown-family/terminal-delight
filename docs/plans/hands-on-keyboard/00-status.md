# Hands on Keyboard — status

**Difficulty: 6/10.** Keyboard routing in Terminal Delight runs through one precedence ladder (`LADDER` in `app/src/keylayer.rs`), and that ladder has a history of chords going silently dead on one face. Pane marks also have to survive sleep and wake. That buys one combined plan page and one approval.

- Plan page: `brief.html` (source `brief.src.html`), written 2026-11-02 from the `dev/0.5.0` branch.
- Gate: **awaiting Parker's approval** of the four decisions in section 05 of the page (open-artifact key, Alt+digits as pane marks, hold-to-set vs hold-to-peek, slice order).
- Nothing is built yet, and none of the proposed chords has been pressed.

## Proposed slices (pending approval)

1. Shift+PgUp/PgDn in shell panes, plus the open-artifact key (Alt+O recommended, Alt+B requested).
2. Pane marks on Alt+1–9 (tap on release = go, hold = set) and Alt+0 = back.
3. Scroll mode on Alt+[ with block motion (j/k, [ ], { }, e, a, /, o, y, q).
4. The Constellation overview (Alt+Space), then the afterglow trail and lookup-by-work (Alt+L), with Alt+Q = next pane waiting on you.

## Facts to verify before slice 2

- Can the workbench shelf (Alt+1–4) fire at all while tab digits are on? The Window rung comes before the Bench rung in `keylayer::LADDER`, so it looks dead. This was read from the code and has not been tested.
- Terminal Delight does not parse shell prompt marks (OSC 133). They appear only in the `vt/lab` fixtures, so command blocks in shell panes are new work.

## Post-hoc difficulty

Unset. It gets filled in when the work is done.
