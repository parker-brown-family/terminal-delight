---
name: verify-keys-in-a-pane
description: "Model-check which surface inside one Terminal Delight pane gets a typed letter when a sticky note being written and the header's rename box could both hold a caret, and who gets a plain Enter while the pane's terminal is shown in another window, with TLA+ and a pane replay. Use before and after changing keylayer::LADDER or route in app/src/keylayer.rs, or sticky_open, sticky_commit, rename_open, commit_rename or layers_up in app/src/pane.rs, or when a letter is reported landing in the wrong box inside a pane."
---

# Verify keys inside a pane

**The promise.** A pane shows one caret, and a letter goes to the caret the person opened last. A note or a name being written keeps its Enter; with neither open, a plain Enter in a pane whose terminal another window is showing asks for the terminal back.

**The harm if it breaks.** A person double-clicks a pane's title to rename it while a sticky note is being written, types the name, and the letters go into the note instead. Or a person presses Enter to finish a note, and the pane is pulled back from the other window with the note still open; or presses Enter to get the terminal back, and scroll mode swallows it.

## Run it

```bash
verify/check.sh verify/keys-in-a-pane/KeysInAPane.tla
verify/check.sh verify/keys-in-a-pane/KeysInAPane.tla verify/keys-in-a-pane/KeysInAPane-before.cfg
```
```bash
cd app && cargo test --locked --bin terminal-delight the_surface_opened_last_holds_the_caret
```

The first is the code as it stands (`OneCaret = TRUE`): both rules hold and `findings.txt` is empty. The second keeps the code before 2026-11-11 and must still read `breaks (finding)` for both. The replay in `app/src/pane/behaviour.rs` drives a real pane.

## What it found (2026-11-11), and what fixed it

- **Both rules broke.** Path: you press Alt+S and write a note → you double-click the pane's title → you type a letter. The header opened the rename box without looking at the note, and `keylayer::route` puts `Sticky` above `Rename`, so the letter went into the note behind the name's caret. Replayed on a real pane before the fix: the name did not get the letter.
- **The fix:** `TerminalView::rename_open` (now the one door for the header's double-click and right-click) posts a note being written first, as a click away from the note posts it; `sticky_open` commits a name being written first, as a click out of the rename box commits it.
- The owner of a key was already one type: `keylayer::Layer`, picked by `route` from one ordered `LADDER`. What the fifteen booleans in `keylayer::Up` allowed was two caret surfaces up at once, which the ladder then settled by order rather than by what the person opened.

## The Elsewhere rung (added to the model 2026-12-21)

`keylayer::LADDER` grew a seventeenth rung on 2026-11-16: `Layer::Elsewhere` takes a plain Enter while `Up::elsewhere` (another window is showing this pane's terminal), and asks for it back. It sits below the sticky note and the rename box, which keep their Enter, and above scroll mode, which would swallow it with nothing to scroll. The model routes a plain Enter down the same order and checks two rules: `ACaretKeepsItsEnter` and `EnterTakesBackAPaneShownElsewhere`. Both hold. The rung never takes a letter, so the two letter rules are untouched. The code-side test is `keylayer::tests::a_plain_enter_takes_back_a_pane_shown_elsewhere_and_nothing_above_it_loses_its_enter`.

## Coverage

| Model action | Code |
|---|---|
| `YouPressAltS` | `keylayer::pane_chord` (Alt+S) → `TerminalView::sticky_open` |
| `YouOpenTheRenameBox` | the header's double-click and right-click → `TerminalView::rename_open` |
| `YouTypeALetter` | `keylayer::route` over `LADDER` (`Sticky` above `Rename`) |
| `YouFinishTheNote`, `YouFinishTheName` | `sticky_commit`, `commit_rename` (Enter, Escape, a click away) |
| `YouPressEnter` | `keylayer::route` for a plain Enter: `Sticky`, `Rename`, then `Elsewhere`, then `Scroll`, then the terminal |
| `AnotherWindowTakesIt` | `Up::elsewhere`, set while another window shows the pane's terminal |
| `YouToggleScrollMode` | `Up::scroll` (Alt+[, then q or Escape) |

**Sync commit:** the commit that last changed this skill (`git log -1 --format=%h -- verify/keys-in-a-pane/SKILL.md`). Check `git diff <that commit> -- app/src/keylayer.rs app/src/pane.rs` for the functions above.

**Left out:** the floating document's and the Document face's note carets (`float_caret`, `doc_caret`, below both on the ladder), the menus (Escape only), the reading, document and bench rungs (each keeps its Enter above `Elsewhere`, as the carets do, and the keylayer test checks them), and every key that is not a letter or a plain Enter. A next round would add the two document carets as variables.

## It can fail

```bash
verify/mutate.sh verify/keys-in-a-pane/KeysInAPane.tla verify/keys-in-a-pane/KeysInAPane.cfg TypingGoesToTheCaretOpenedLast "s/    \/\\\\ sticky' = IF OneCaret THEN FALSE ELSE sticky/    \/\\\\ sticky' = sticky/"
```

Opening the rename box without putting the note away reads `BREAKS`. On the Enter path:

```bash
verify/mutate.sh verify/keys-in-a-pane/KeysInAPane.tla verify/keys-in-a-pane/KeysInAPane.cfg ACaretKeepsItsEnter "s/enterTo' = CASE sticky -> \"sticky\"/enterTo' = CASE elsewhere -> \"elsewhere\" [] sticky -> \"sticky\"/"
verify/mutate.sh verify/keys-in-a-pane/KeysInAPane.tla verify/keys-in-a-pane/KeysInAPane.cfg EnterTakesBackAPaneShownElsewhere 's/\[\] elsewhere -> "elsewhere"/[] scroll -> "scroll" [] elsewhere -> "elsewhere"/'
verify/mutate.sh verify/keys-in-a-pane/KeysInAPane.tla verify/keys-in-a-pane/KeysInAPane.cfg EnterTakesBackAPaneShownElsewhere '/\[\] elsewhere -> "elsewhere"/d'
```

The `Elsewhere` rung moved above the sticky note, scroll mode moved above `Elsewhere` (the order the cross-provider review of 2026-11-16 changed), and the rung dropped: each reads `BREAKS`. In the real code, the replay failed on the code before the fix.
