---
name: verify-layout-writers
description: "Model-check the session host's writers of the session file (a window's save, the checkpoint clock, the twelve-hour idle exit) against a person restoring a backup over the file at any moment, with TLA+. Use before and after changing persist_layout, adopt_a_foreign_write, checkpoint_once or idle_once in app/src/host.rs, or when asked whether the host can undo a restored backup."
---

# Verify the session file's writers

**The promise.** A backup a person copies over the session file is never written over by the host's own clocks once the host could have seen it.

**The harm if it breaks.** Copying a backup over the session file is the documented recovery for a bad save. If the host then writes the layout it was holding, the bad save comes back, and the person concludes the backup was no good. (`rotate_state_backup` copies the restored file into `backups/` first, so it is recoverable, but nothing tells the person that.)

## Run it

```bash
verify/check.sh verify/layout-writers/LayoutWriters.tla
verify/check.sh verify/layout-writers/LayoutWriters.tla verify/layout-writers/LayoutWriters-before.cfg
```
```bash
cd app && cargo test --locked --bin terminal-delight a_restore_made_while_nobody_is_attached_survives_the_idle_exit
```

The first is the code as it stands (`Fixed = TRUE`): `NeverOverwritesARestoreItSaw` holds; `NeverRevertsARestore` reads `breaks (finding)`, the residual below. The second is the code before 2026-12-14 (`Fixed = FALSE`) and must read `breaks (finding)` for both. Results read as in `verify/check.sh`.

## What it found (2026-12-14)

- **`NeverOverwritesARestoreItSaw` broke in the code before 2026-12-14, by two paths.**
  1. *Restore → idle exit.* `idle_once` called `persist_now` with no look at the file, so a host whose twelve hours ran out after a person restored a backup, and before the next checkpoint (up to five minutes when nobody is attached), wrote its old layout over it. **Reproduced on the real host** by `a_restore_made_while_nobody_is_attached_survives_the_idle_exit`, which failed before the fix.
  2. *Checkpoint looks → restore → checkpoint writes.* `checkpoint_once` looked (`adopt_a_foreign_write`) under one hold of `writing` and wrote (`persist_now`) under another; a restore landing between the two was written over. **Model-only**: the gap is two lock acquisitions apart on one thread and no test seam reaches it. Shown with the idle exit removed from the model (mutation M3 below).
- **The fix:** `persist_layout`, when nothing is offered, runs the same adopt rule (`adopt_while_writing`) under the hold it writes under. Both paths close. A window's `save` is unchanged: it shows the live tree and wins by design.
- **`NeverRevertsARestore` still breaks, and is listed in `findings.txt` on purpose.** A restore landing between the host's read of the file and its rename cannot be seen by a writer that takes no lock. Closing it needs the other writer to cooperate (a lock the person's `cp` would also take). The window is the time `persist_layout` takes from its look to `write_atomic`'s rename.

## Coverage

| Model action | Code |
|---|---|
| `Restore` | a person (or any process) writing the file; takes no lock |
| `WindowSave` | `Host::save` → `persist_layout(Some(..))`, one hold of `writing` |
| `CkAdopt` | `checkpoint_once` → `adopt_a_foreign_write` |
| `CkDecide`, `CkWrite` | `checkpoint_once` → `persist_now` → `persist_layout(None)`: take `writing`, (fix) `adopt_while_writing`, read the file for the shrink guard, `write_atomic` |
| `IdleDecide`, `IdleWrite` | `idle_once` → `persist_now` → `persist_layout(None)`, then `stop` |
| `Adopt` | `adopt_while_writing`: a file that differs from `last_written` becomes the layout |

**Sync commit:** the commit that last changed this skill (`git log -1 --format=%h -- verify/layout-writers/SKILL.md`). Run `git diff <that commit> -- app/src/host.rs` first; if the covered functions changed, re-check the table, update the model, then move the commit.

Since 2027-01-02 `persist_layout` fills live readings only into a layout whose pane numbers are its own (`takes_readings`, see `verify/restart`). Who writes the file, and when, is unchanged.

**Left out:** the shrink guard's decision (it reads the same file the fix looks at, so it only refuses writes; it never makes one); a file that does not parse (`adopt_while_writing` keeps the host's layout and the write goes ahead over it, as before; a `cp` caught mid-copy is lost to the rename, a residual of the same kind as `NeverRevertsARestore`); the shutdown verb (it runs `checkpoint_once`, covered); two hosts on one session (the session claim forbids it, `host.rs` `claim_host`).

## It can fail

Each rule was broken on purpose with `verify/mutate.sh` against `LayoutWriters.cfg`:

| Mutation | Rule | Result |
|---|---|---|
| M1: the checkpoint's write does not look (`IF Fixed` → `IF FALSE` in `CkDecide`) | `NeverOverwritesARestoreItSaw` | BREAKS |
| M2: the idle exit does not look (the same in `IdleDecide`) | `NeverOverwritesARestoreItSaw` | BREAKS |
| M3: the code before, with the idle exit removed (`LayoutWriters-before.cfg`) | `NeverOverwritesARestoreItSaw` | BREAKS (the checkpoint's own gap) |
| M4: no person ever restores | `NeverRevertsARestore` | holds (the rules rest on `Restore`, so they are not vacuous) |

`NeverRevertsARestore` fails on the unmutated model; the finding is its demonstration.

## What this does not prove

A model is not the code. The correspondence is the table above, argued by reading, and the one path that matters most is also a test on the real host. Nothing here proves `persist_layout` itself has no other path to a write.
