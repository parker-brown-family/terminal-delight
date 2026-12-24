# Reading an artifact from the keyboard — status

**Difficulty: 6/10.** This is one surface, but it reverses the floating square's "read beside the shell" key rule. It also changes which box in a stack hears the keyboard. A routing mistake would show up only when a video sits over a page. That buys one combined plan page and one approval.

- Plan page: `brief.html` (source `brief.src.html`), written 2026-11-02 from `dev/0.5.0` at 08bb6f3b.
- Gate: **awaiting Parker's approval** of the five questions in section 05 of the page:
  1. whether reading takes the keyboard;
  2. whether the frame is measured against the window or the pane;
  3. what Ctrl+C does while reading;
  4. which key sends to the agent;
  5. the slice order.
- Nothing is built.

## Depends on

The sibling plan `docs/plans/hands-on-keyboard/` (Alt+O opens the newest artifact, plus scroll mode's `[` `]`). Both plans edit `LADDER` in `app/src/keylayer.rs`. This work lands on top of that plan's first slice, on branch `hands-on-keyboard`.

## Agreed with the sibling (2026-11-02, by message)

- The Float rung and `Up` belong to this plan. The sibling adds `nav_chord()` to `window_chord`: Alt+O, Alt+Q, Alt+E, Alt+Shift+E, Alt+0, Alt+Shift+0 and Alt+). It renames `TabChord::Position` to `TabChord::Mark`, and adds `shift_page()`.
- The reading frame must never swallow Alt+O, Alt+Q or Alt+digits. Window comes before Float in `LADDER`, so this already holds.
- Parker's rule for Alt+O: with nothing open, it opens the focused pane's newest handover. With any document open, it raises the ARTIFACTS rail numbered 1–9, most recent = 1.
- Plain `[` `]` in the frame do not collide: scroll mode is entered with Alt+[ and acts on terminal scrollback only.
- The sibling will message when slice 1 is committed on `hands-on-keyboard`.

## Facts read from the code (not pressed)

- The floating square opens at `docopen::float_home`: its side is 56% of the pane's width, capped at 84% of its height, right-aligned beside the clicked line.
- The `Float` rung claims only Escape, `glow_chord` (Ctrl+↑/↓) and `send_chord` (Ctrl+Shift+Enter). Everything else reaches the PTY.
- A clip's box is the top `FloatingDoc`, and the page it covers rides in `below`. The pane hands keys to the top box.
- FOCUS (`ReaderGlass::in_window`) is 80% × 80% of the window, centred, and already draws a pane's document.
- Anchor rectangles come from `extract.js` for pages and from `md_notes.rs` blocks for Markdown. Markdown has no CONCUR.

## Calls made without Parker (overturn on the page)

- One reading frame per window, owned by the focused pane. Moving focus away puts the frame away without closing it.
- Images and PDFs keep today's square and today's keys.
- Find-in-page (`/`) is left out until it is known whether the snapshot carries word positions.

## Post-hoc difficulty

Unset.
