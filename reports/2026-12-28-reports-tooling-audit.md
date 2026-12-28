# Audit: the scripts under `reports/` and the `tools/` directories

Date: 2026-12-28. Base: `origin/main` @ `f1b4b22f`. Read-only audit; nothing in scope was changed.

## Scope

There is no top-level `tools/` directory. The audited code is:

- every script under `reports/`: 100 files and about 8,900 lines of `.py`, `.sh`, `.mjs` and `.rs`, including `reports/adversarial/host_lab.py`, which exists only on `main`;
- `docsite/tools/*.mjs` and `web-warp-lab/tools/*.mjs`;
- `scripts/lib/hidden-window.sh`, because most evidence scripts source it.

Every one of those files was read in full. The other ~740 files in `reports/` are generated output: 128 HTML reports, images, JSONL, logs, 130 MB in total. Those were checked for client-side injection points with `git grep`, plus a close read of the shared notes template in two of its versions. They were not read byte for byte.

**Verified** below means one of three things: the reviewer reproduced the problem in `/tmp` with crafted input, found it in committed output, or confirmed it against the live repo. **Read** means it was established from the code alone.

## Summary

- **No shell injection anywhere.** Every Python `subprocess` call passes an argument list; none uses `shell=True` or `os.system`. The shell risks that do exist need operator-supplied arguments (§ Low).
- **XSS exists in exactly two places.** One is real: PR titles and bodies are written raw into the rodeo board. The other is self-XSS: 49 older reports use a note-saving template from before the escaping fix. Every other builder escapes its dynamic text or inserts constants only.
- **The most dangerous script is `_cleanup.py --apply`.** Today it would delete 305 remote branches, including every earlier `dev/*` integration branch, every release branch, and the base branch of an open PR. The current integration branch, `dev/0.5.7`, survives only while it is ahead of `main`: 24 hours after its next merge to main, the script would delete it too.
- **The statistics are correct.** Four headline numbers were recomputed independently from raw `/proc` ticks, and all four match their reports. The weakness is inference, not arithmetic: the pane-sleep headline sits inside its own control's noise.
- **Test coverage is close to zero.** Only `install-candidate.py` has tests: 2 tests, both passing, covering the happy path and two refusals. Nothing else in scope has tests, CI never runs any of it, and the rodeo-table bug below was committed to a report without being caught.

## High

### H1. `_cleanup.py --apply` deletes the integration and release branches on GitHub
`reports/_cleanup.py:120-143`. Category: destructive. **Verified** against the live repo.

The remote-branch filter keeps a branch only if one of these holds: it is the head of one of the first 80 open PRs, it is checked out locally, it has patches `main` lacks, or its tip commit is less than 24 hours old. It never protects a branch that PRs merge *into*, and it never protects `dev/*` or `release*`.

| Branch | Commits ahead of main | Commits not in main (`git cherry` +) | Tip age (h) |
|---|---|---|---|
| `dev/0.5.0` | 0 | 0 | 1295 |
| `dev/0.5.1` | 0 | 0 | 1216 |
| `release-0.5.2` | 0 | 0 | 1273 |

`dev/0.5.6` (0 ahead, 131 h) would go too. `dev/0.5.7` is 2 commits ahead today, so it is protected only until those commits reach main. `dev/0.5.0` is the base of open PR #1069, and `plan/program-pixels` is the base of #793. Deleting a PR's base branch closes the PR. A copy of the filter with the delete step removed selected 305 branches: `dev/0.5.0`, `dev/0.5.1`, `dev/0.5.6`, `release-0.5.1`, `release-0.5.2`, the three `release-*-stable` branches, `release/0.4`, `release/0.5` and `main-forward-0.5.2`.

Related problems in the same block:
- **L120-124, fails open.** `sh()` ignores the exit code. If `gh` fails (auth, network, a rotated token), `open_prs` is an empty set and no PR protection applies. `--limit 80` also drops protection for any PR past the 80th.
- **L137-139, wrong age.** The age guard reads the tip commit's committer date (`%ct`), not when the branch was pushed. A branch pushed five minutes ago that points at an old commit on main passes the guard.
- **L128-131, `origin/HEAD`.** `%(refname:short)` prints `origin/HEAD` as `origin`, so the exclusion never matches. `br` becomes `""`, the count is one too high, and the script runs `git push --delete ""`, which fails harmlessly.

**Fix:** protect every `baseRefName` from `gh pr list --state open --limit 1000`, plus `dev/*`, `release*` and `main*`. Abort if `gh` exits non-zero. Measure age from the reflog or the push event, not the commit date.

### H2. PR titles and bodies go into the rodeo board as raw HTML
`reports/_assemble_rodeo.py:312-323` (`render_item`). Category: XSS. **Verified** in isolation.

`title` (the PR title) goes into `<h4>` and `why` (the first paragraph of the PR body) goes into `<p>`, both without `E()`. A PR titled `Fix <img src=x onerror=…>` runs script in the operator's browser, on a `file://` page whose notes live in localStorage. `_rodeo_watch.sh` rebuilds the board automatically. Lines 328-334 also leave `do`, `pass`, `note` and `relayed` unescaped; those come from the curated in-repo `_rodeo_items.json`. The committed output is clean today because every title in it is curated.

A related problem is at L636-640: placeholders are replaced one after another, so a PR body containing `__SEC_D__` gets expanded, and a body containing `__FILE__` aborts the build.

### H3. The rodeo board's PR merge table shows the fleet map instead
`reports/_assemble_rodeo.py:365` vs `:478`. Category: correctness. **Verified** in committed output.

L365 builds the PR merge-check rows into `rows`. The fleet-map loop reuses the name at L478 (`rows = []`), so `__PRROWS__` (L572) emits fleet tabs. `reports/2026-09-19-the-rodeo-checklist.html` contains `<tbody><div class="fl-tab s-me">…OVERSEER!…</div></tbody>`, and the merge-check table is gone.

### H4. `host_lab.py` sends SIGKILL to whatever PID the binary under test reports
`reports/adversarial/host_lab.py:257` (`concurrent_lifecycle`). Category: kill hazard. **Read.**

`os.kill(p["shell_pid"], signal.SIGKILL)` uses the protocol field directly. It skips the `_owned_start_ticks` check that `Host.close()` (L141-150) applies, and that check exists precisely because "a protocol field is not ownership" (L119-121). This lab exists to test binaries that may be faulty. A bad reply of `-1` would kill every process this user owns, including the master Terminal Delight window and every Claude session in it. `0` would kill the harness's process group, and a recycled PID would kill a stranger. This contradicts the README's claim that "Cleanup addresses only the processes the experiment created."

**Fix:** kill only panes whose `process_identity()` matches the recorded `_owned_start_ticks`, and reject `shell_pid <= 1`.

## Medium

### Security and safety

| # | Where | Problem | Status |
|---|---|---|---|
| M1 | 49 reports dated 2026-09-08 to 2026-09-24 (`git grep -L 'function islandJson'` among those that use localStorage) | Old notes template: "save into file" writes `island.textContent = JSON.stringify(N)`, then serialises `outerHTML`. A note containing `</script><img onerror=…>` breaks out of the island when the saved copy is reopened. The 52 newer reports carry the fix (`islandJson` escapes `</` and `<!`, see agent-skills#25). Self-XSS, but it also loses every note after the breakout. | Read; the fix comment in the newer template describes this exact failure |
| M2 | `_cleanup.py:100-116` | Worktree removal counts dirty files from stdout only. If `git status` fails, the worktree counts as clean and `worktree remove --force` deletes staged work. `--force` also discards ignored files (`.env`, notes) and anything written between the check and the removal. | Verified in `/tmp` (corrupted index; the staged file was lost) |
| M3 | `_cleanup.py` occupancy check | Only each process's current directory counts as occupancy. Agents that work through absolute paths from elsewhere (Claude Code subagents do) and open files inside the worktree are not detected. | Read |
| M4 | `scripts/lib/hidden-window.sh:42`, via 7 evidence scripts (pane-sleep `run.sh` and `native-smoke.sh`, td-styling `run.sh` and `profile.sh`, redraw `run-hidden.sh`, `run-visible.sh` and `native-smoke.sh`) | Fixture sessions are written into the **real** `~/.config/terminal-delight/sessions`. `instance.rs` `adopt_or_fresh` adopts any unheld `<id>.toml` there, so a plain launch during the gap, or after a SIGKILL skips the EXIT trap, opens a fixture with Codex or `emit.py` resume commands. The chalk, ops-skin and uninstall rigs isolate with `XDG_CONFIG_HOME` or `HOME`; these seven don't. | Read |
| M5 | `2026-10-30-uninstall-implementation-evidence/admin/qualify.sh:70-77` | Runs the real `uninstall run` with only `env -i HOME=$F` as isolation. Nothing checks first that the binary matches processes by fixture path. The before/after relay count only detects collateral kills after they happen. | Read |
| M6 | `restricted-commands-proof/install-candidate.py:19-38` | It never checks `--build-info` (`sha`, `dirty=false`, `opt_level` 2 or 3), which CLAUDE.md requires before installing. An existing destination with matching bytes is reused without checking its mode or owner: a 0644 or 0777 file was accepted and the launcher switched to a non-executable target. | Verified in `/tmp` |
| M7 | `_assemble_rodeo.py:161-168`, `152-158` | `git merge-tree` errors (rc ≠ 1) are shown as "conflicts" with an empty file list. A `gh` failure renders as "Nothing here right now". `TimeoutExpired` crashes the build. | Read |

### Tests and evidence that can pass when they should fail

| # | Where | Problem | Status |
|---|---|---|---|
| M8 | `2026-10-25-mcp-security-battery-evidence/mcp-security-battery.py:93`, same code in `2026-10-26-agaro-followthrough-evidence/native-battery.py` | `call()` returns `reply.get('rpc', reply)`. When the binary crashes, times out or prints nothing, `denied()` gets `{'exit':…}` or `{'exception':…}` and returns False, so every check that expects "allowed" passes: "own note allowed", "permission proposal still reaches caller rail", "opening proposal acknowledged". `check()` relies on `assert`, which `python -O` strips. | Verified by reading the lines |
| M9 | `_await_checks.sh:150-166` | No checks registered yet prints ALL GREEN and exits 0. `ACTION_REQUIRED` and `STARTUP_FAILURE` also count as green. Legacy `StatusContext` FAILURE (which uses `state`, not `conclusion`) stays pending until the timeout. | Verified with `jq` |
| M10 | `2026-10-19-chalk-surface-v02-evidence/report-qa.mjs:4,21-22` | The downloads directory is never cleared. On a rerun Chrome saves "… (1).html" and the check reads the previous run's file. | Read; the later chalk-marker copy fixes it |
| M11 | Both chalk `report-qa.mjs:10`; `td-styling-evidence/qa.mjs`; `redraw-efficiency-evidence/qa.mjs` | `ev` ignores `exceptionDetails`. td-styling and redraw collect no exceptions and no console errors at all. Readiness polls fall through silently on timeout. No QA script tests a note containing `</script>`, `<img onerror>` or quotes, which is exactly the case M1 gets wrong. | Read |
| M12 | `_changelog_union.py:32-34` | Only identical sides are deduplicated, and diff3/zdiff3 base sections aren't trimmed, so a line both sides changed the same way appears twice. The docstring's ordering claim reverses on rebase or merge-into-main. | Verified with a real diff3 merge |
| M13 | `_assemble_monday_rodeo.py:42-49` | `--since=2026-09-21` with no `--until`: "the day's numbers" now cover the day plus everything since. A rerun today reports 381 PRs where the day had 35. | Verified |
| M14 | `_assemble_rodeo.py:381-384` | Any curated PR that is no longer open is labelled "already in the build you are running", including PRs that were closed without merging. | Read |

### Inference

| # | Where | Problem | Status |
|---|---|---|---|
| M15 | `2026-10-17-pane-sleep-evidence/analyse.py`; `2026-10-18-pane-sleep-preview.html` | The headline "3.7% lower while quiet" is a 1.4-point drop. The identical-binary control (`control-summary.json`) differs by −3.29 and −1.80 points at idle and +3.19 and +1.80 points while working. The reversed-order run had the candidate worse while working (44.8 vs 44.0). The report mentions the control range but still leads with a number this design can't tell apart from zero. | Verified (recomputed from `samples.jsonl`) |
| M16 | `pane-sleep sample.py:21`, `redraw sample.py:9` | Both windows sit at the same `at` position on the same workspace. Position and stacking order are never compared, so compositor throttling of the window underneath is an unrecorded confound. | Hunch, unmeasured |
| M17 | pane-sleep `mutate.py:66-95`, td-styling `mutate.py:31-51`, redraw `fault-controls.py:13-37` | These edit tracked source files in the shared checkout and rely on `finally` to restore them. That block doesn't run on SIGHUP (closing the pane), SIGTERM or SIGKILL. The restore also overwrites any edit another agent made during the multi-minute `cargo test`. | Read |

## Low

- **Fragile template splicing.** Notes markup is sliced on exact strings (`_assemble_qdup.py:226`) and guarded by `assert`. `_assemble_needle.py:23` and `_assemble_ws.py:23` get their CSS by string-splitting another script's source. The `</script` guard in `_assemble_pause_turn.py:31-33` never checks `body`.
- **The mockup iframes have no `sandbox` attribute** (`_assemble_ten_slices.py:31-38`, `_assemble_documents_in_the_pane.py`). The `srcdoc` escaping is correct, but the guard blocks only `<script`, so `on*=` attributes would run. The mockups are repo-authored.
- **Shell values reach scripts unvalidated, operator input only.** `$OUT` goes inside a Lua string sent to `hyprctl dispatch` (`hidden-window.sh:52`). Arguments containing `../` reach `rm -rf "$HIDDEN_SESSION_DIR/backups/$s"` (`hidden-window.sh:101`, via chalk and ops-skin `capture.sh`). `$((…))` on `$1`/`$2` in `_rodeo_watch.sh:110` and `_await_checks.sh:146` executes `a[$(cmd)]`. Generated `launch.sh` files paste `$TD`/`$OUT` unquoted.
- **`/tmp` inputs.** World-writable `/tmp` paths are inlined into reports unescaped: td-styling `build-brief.py:84` and chalk-marker `assemble.py:132-150`, the second of which copies `/tmp/chalk-marker-capture.sh` in as "the reusable native recipe".
- **Hardcoded paths and values.** `/home/parker` paths in rodeo, pause_turn, wfa, rename, bench_rodeo, pass, consolidation and every `CARGO_TARGET_DIR`. Five builders use the skill path `~/.codex/skills/decision-brief` or `~/.local/share/terminal-delight/skills/decision-brief`; neither exists on this box, so those builders fail today. A pinned `HYPRLAND_INSTANCE_SIGNATURE` in 5 scripts. `/run/user/1000`, `eDP-1`, and sibling repos (`td-chalk-flower`, `td-uninstall-lab`).
- **Offline ask scanners** (`_askhook.py`, `_codexask.py`, `_askscan.py`). They crash on a JSON line that isn't an object. They read `~/.lean-ctx/context_radar*.jsonl`, which is gone since lean-ctx moved to XDG paths, and `_codexask.py` reports the missing file as "CONTROL FAILED … the store filters".
- **`host_lab.py`.** If `Host.__init__` fails after `Popen`, the `serve` process and the temp directory leak (`host` stays `None`, so `close()` never runs). A `BaseException` makes the `finally` at L468 hit an unbound `evidence`.
- **Data details.** `assemble.py:183` reuses Rio's ignored-test count for Alacritty and hardcodes "Clippy, formatting, release build passed". td-styling `build-brief.py:12-13` drops the second PID's CPU. `_audit_clean.sh:61` hides every branch starting with `main`. `_rodeo_watch.sh` raises a false "BOARD CHANGED" on any transient `gh` failure. `ship-report.py:102` has the typo "producing22".
- **Duplication.** `verdict_js` is copied verbatim between the rodeo and monday assemblers. `dialog_js` exists in about 6 versions with different close behaviour; one closes the notes dialog on a backdrop click, which can lose a note. Five pairs of assemblers differ only in name. One `assemble(name, body, css, title, extra_js)` helper and a shared process-scan module would replace most of this.

## Checked and found sound

- Every number recomputed from raw ticks matches its report: the pane-sleep, td-styling and redraw medians and paired savings, and the CRT/crawl figure constants against `theme.rs`. The CPU arithmetic (`100·Δticks / (CLK_TCK·elapsed)`), the PID start-time checks and the PSS from `smaps_rollup` are all correct.
- The newer notes template (52 reports) escapes notes with `esc()` in text context, escapes the JSON island for `</` and `<!`, and makes the comment mirror safe.
- The alt-r builders, `build-report.py`, `ship-report.py` and both SVG figure generators insert only escaped values or constants.
- The kill paths in the evidence scripts target exact PIDs. None uses `pkill`, and nothing can match the master Terminal Delight window by name. Local branch deletion in `_cleanup.py` only deletes branches already contained in `origin/main`.
- `test-install-candidate.py` passes 2/2 using temp directories only. It doesn't cover: a filename the pattern rejects, an existing destination with different bytes or a symlink, the mode check (M6), lock contention or a missing lock directory, a launcher that is a regular file, re-applying the same install, a relative library path, or `--build-info`.

## Suggested order

1. **H1.** Fix or quarantine `_cleanup.py` remote deletion before anyone runs `--apply`.
2. **H4.** Gate the SIGKILL in `host_lab.py` on the ownership check.
3. **H2 and M1.** Escape PR text in the rodeo board, and decide whether to regenerate the 49 old-template reports or mark them read-only.
4. **M8 and M9.** These are false passes in security and CI gating.
5. **M4 and M17.** These leak test state into the operator's real session directory and source tree.
