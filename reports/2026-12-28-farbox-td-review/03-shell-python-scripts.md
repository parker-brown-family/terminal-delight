# Shell and Python review: `scripts/` and `install.sh`

Reviewed at `origin/main` f1b4b22f. This covers every shell and Python file under `scripts/` (including `lab/`, `security/`, `tests/` and `lib/`) and `install.sh`. `bash -n` and `sh -n` pass on all of them. shellcheck isn't installed.

Findings 1 and 2 were confirmed by hand. The reviewer rechecked findings 1–18 against the code and corrected the line numbers its helpers had cited. Item 19 is lower-confidence helper output.

## Findings, most severe first

1. **High: `scripts/contract-check.sh:103`, `:108`, `:112`, `:149`.** `launch mark "org.omarchy.local-ai"` takes the first window with that class (`head -1`), and nothing makes that class unique to the run. If a real Local AI window is open, it lands on the wrong workspace check and the script runs `kill "$WIN"; exit 4`, killing Parker's window. Cleanup signals it again through `WINS`. **Fix:** snapshot the existing pids with that class and exclude them, or match a run-unique title, as phase 2 already does with `org.td.tracer$$`.
2. **High: `scripts/land.sh:25`, `:47-48`, `:77-78`.** The script runs `set -uo pipefail` with no `-e`, and fetch, checkout and install are never checked.
   - **Install fails:** `install -m 755` fails when `$LIB` doesn't exist (nothing creates it) or the disk is full. `ln -sfn` still points the launcher at a file that doesn't exist, and the script prints "installed".
   - **Checkout fails:** a failed checkout builds and installs the pre-merge tree under the PR's label. The `--build-info` check passes because it compares against that same HEAD.

   **Fix:** `mkdir -p "$LIB"`, add `|| exit 1` to each step, and swap the symlink atomically (`ln -sfn` to a temp name, then `mv -T`).
3. **High: `rm -rf "$OUT"` with `OUT=${OUT:-…}` taken from the environment.** This appears in `pdf-check.sh:25,31`, `video-check.sh:39-40`, `bench-doc-check.sh:13-14`, `update-e2e-appimage.sh:15-16` and `update-e2e-launcher-host.sh:17-18`. `shift-select-manual.sh:41,46` does the same with `rm -f "$OUT"/*.png`. If a parent shell exports `OUT`, that directory is wiped. **Fix:** always use `mktemp -d`, and refuse a caller-supplied path that already exists and is not empty.
4. **Medium: `scripts/security/application-mutations.py:97-132`.** The script deletes security guards in place in tracked source (`ctl.rs`, `mcp.rs`). The only restore is `finally` plus signal handlers, so a SIGKILL or OOM kill leaves a guard deleted, ready to be committed or built. **Fix:** mutate a copy, as `restricted-mutations.py` does.
5. **Medium: `scripts/td-send:85`, `:111`, `:125`, `:166`.** A tmux tile's command line comes from `/proc/<pid>/cmdline` with NULs turned into spaces (`app/src/session.rs:197`). It is then re-run through `ctl adopt --run` and `bash -lc "$run"`. `tmux new -A -s "my work"` comes back as session `my`, and metacharacters in arguments execute. **Fix:** emit an argv array or a shell-quoted string.
6. **Medium: `scripts/td-send:113-117`, `:165-167`.** `seed_window` gives up after 3 s but leaves its TD process running. The fallback then also resumes the agent, so a slow GPU start resumes one session in two windows.
7. **Medium: `scripts/prepare-gpui.sh:91-97`.** An existing checkout is never compared against `zed_rev`. After a bump, every patch reports "already applied" and the old gpui is linked. An interrupted clone also produces a misleading "does not apply cleanly" error.
8. **Medium: processes killed by pattern.**
   - `shift-select-manual.sh:132-144` kills any process matching `*claude*agent.sh*`.
   - `pkill -f "$OUT/bin/claude"` in five `doc-*`/`video`/`bench` cleanup traps matches `~/.local/bin/claude` when `OUT` is empty.
   - `td-survival-test.sh:306-323`, `:363` picks "our" btop by exclusion, and the `pkill -9` calls are unanchored against a fixed `SESSION=survival`.
   - `contract-check.sh:166` runs `pkill -x grim`, which kills every grim on the machine.

   **Fix:** kill by pid or descendant.
9. **Medium: `scripts/td-survival-test.sh:138-153`.** `trap cleanup EXIT INT TERM` never exits. Ctrl+C deletes `$RUN`, the loop keeps running against the deleted sandbox, and cleanup runs a second time on exit.
10. **Medium: checks that pass without measuring anything.**
    - `doc-float-soak.sh:85-86`, `:115-130` and `doc-page-soak.sh:110`, `:184-203`: if `nvidia-smi` doesn't list the pid, the script prints `PASS: 0 MiB of growth`.
    - `td-vitals-oracle.sh:60-62`, `:77`: if the Rust side fails on every transcript, the result is "0 agree, 0 differ" and exit 0.
11. **Medium: `scripts/lab/record.py:236`.** The IPv4 leak gate ends with `(?![\d.])`, so `Connected to 192.168.1.20.` slips through into a corpus meant for public CI artifacts. **Fix:** `(?!\.?\d)`, plus a test case that ends in a period.
12. **Medium: `scripts/lab/run.py`.**
    - `:1010-1011`: `--show` raises an IndexError when the two checkpoint counts differ.
    - `:423-425`: `fingerprint()` leaves out specs `a` and `b`, so two findings can overwrite each other's `failures/<fp>/`.
13. **Medium: `scripts/release-meta.sh:79-80`.** `git diff … | grep -Ev … || true` swallows a `git diff` failure, so the stable gate fails open.
14. **Medium-low: processes and files left behind on failure.**
    - `update-e2e-launcher-host.sh` has no trap, so a failure leaves two hosts running.
    - `workbench-smoke.sh` leaves `wbsmoke<pid>` session files in the real config.
    - `probe-capture.py` orphans its host and exits 0 on "NOT ALIGNED".
15. **Low: `scripts/appimage-smoke.sh:81-85`, `:103`, `:139-141`.** The script can reuse an existing display and type `exit` and Return into the first visible window. **Fix:** find the window with `xdotool search --pid`.
16. **Low: `install-agent-hooks.sh:40`, `install-recovery-hook.sh:34`.** The "already wired" check is a substring grep, so a re-run never adds newer hook events and records a misleading receipt.
17. **Low: `scripts/td-agent-ledger:48`, `:169`.** `set -e` contradicts the header's promise that a hook never breaks a session. A corrupt pid file appends a blank lineage line.
18. **Low: `scripts/tests/uninstall-e2e.sh:144`.** `grep -qv "Protected"` passes if any one line lacks the word. It should be `! grep -q`.
19. **Low (helper-sourced, lower confidence):**
    - `i18n-batch.py:107`: false drift on `Plural` values containing `},`.
    - `grep -c … || echo 0` prints `0` twice.
    - `shift-select-manual.sh:38` looks in the wrong target directory.
    - `reading-smoke.py` relies on bare `assert`.
    - `translation-suggest.py:52` drops git's exit status.
    - `window-bench.py` checks `opt_level` from `--build-info` but not `sha` or `dirty`.

## Nits

- **`install.sh:38`:** `claim()` hides a `sha256sum` failure inside a nested `$()`.
- **Unquoted paths** in the launch scripts generated by `restricted-native.sh`.
- **`sync-brief-*`:** `git fetch || true` and a hard-coded agent-skills path. `sync-brief-fixtures` rewrites `SOURCE` even if `cp` failed.
- **`/tmp` names:** built from `date`, or fixed, instead of `mktemp -d`.
- **`prepare-gpui.sh`:** the header's patch list is stale.
- **Duplication:** the stand-in `claude` script and the `rpc`/`check` helpers are copied across 4–9 `doc-*` scripts. Moving them into `lib/` would fix findings 8 and 10 in one place.
- **Probably dead:**
  - `setup-deps.sh` (apt only)
  - `install-hotkey.sh` (GNOME only)
  - `doc-open-check.sh` (nothing references it)
  - `bench-doc-check.sh` (always exits 0)

## Overall

The user-facing path fails closed: `install.sh`, `lib/uninstall.sh`, the receipts, the pinned and digest-checked appimagetool, and the known-hashes check. No `eval` touches untrusted input. The risk is in the dev and test rigs, which clean up by process pattern and by running `rm -rf` on paths taken from the environment. Fix findings 1–3 first.
