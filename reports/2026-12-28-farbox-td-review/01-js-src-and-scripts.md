# JS review: `src/` and the Node files in `scripts/`

Reviewed at `origin/main` f1b4b22f. This covers every file in `src/` (6 JS, 2 CSS) and every Node file in `scripts/` (8 `.mjs`, `lib/shoot-sheet.mjs`, 3 `*.test.mjs`). The repo has no TypeScript. `node --test` passes: 40/40 for vitals and 31/31 for hooks and ledger.

Finding 1 was spot-checked by hand, and the reviewer reproduced 4 and 8. The rest were checked against the code but not run.

## Findings, most severe first

1. **High: `scripts/publish-robot-faces.mjs:93`, `:123`.** In publish mode `stage === OUT` (line 70), so the error paths call `rmSync(stage, {recursive:true})` on `assets/robots/` itself. One missing art file, or a one-frame scene, deletes every published robot asset (39 tracked files plus `tool-faces.js`) when the script should only abort. **Fix:** always build in a temp stage and copy into `OUT` only on success.
2. **Medium: `scripts/publish-robot-faces.mjs:76-87` vs `:150-157`.** `--check` (run in CI at `ci.yml:312`) reports orphaned files and tells you to run the publisher, but the publisher never prunes. When a tool art is removed, CI goes red and stays red until someone deletes the file by hand. **Fix:** prune orphans in publish mode.
3. **Medium: `scripts/td-agent-vitals.mjs:1182`, `:1419`.** The transcript slug only replaces `/`. Claude Code replaces every non-alphanumeric character, so `/x/_terminal-delight` becomes `-x--terminal-delight`. Agents whose cwd contains `.`, `_` or a space get no transcript and drop off the wall. That includes every worktree under `.worktrees/`. **Fix:** `replace(/[^A-Za-z0-9]/g, "-")` in one shared helper.
4. **Medium: `scripts/sync-tool-props.mjs:407`.** The RMSE regex `\(([\d.]+)\)` misses scientific notation, and ImageMagick prints `(1.96078e-05)`. Near-identical images then get `rmse = 1` and are reported as drift. **Fix:** `/\(([\d.eE+-]+)\)/`.
5. **Medium: `scripts/td-agent-vitals.mjs:1387`.** In `{...prev, ...e}`, a TD entry without `cwd` overwrites the `/proc` cwd with `undefined`, and the pane is dropped. The field is optional on purpose (`skip_serializing_if`, `app/src/mcp.rs:172`). **Fix:** `cwd: e.cwd ?? prev.cwd`, and the same for `startedAt` and `tool`.
6. **Medium (legacy prototype): `src/js/workspace.js:105-109`.** `detachLeaf` closes the pane even when `detachPane` returns `null` because the popup was blocked. The pane is destroyed and no window opens. **Fix:** only close when `win` is truthy.
7. **Low (test asserts the wrong element): `scripts/verify-site.mjs:354-357`.** It presses `k`, which opens `#td-sheet`, then presses Esc and asserts on `#td-keys`, which was already closed. **Fix:** assert on `#td-sheet`.
8. **Low (vacuous test): `scripts/td-agent-vitals.test.mjs:527-530`.** The small-window case hits the earlier `fill>=60 && r<45` COMPACT rung, so it never reaches the ballast rung. It still returns COMPACT with `ballastTokens: 0`. **Fix:** use relevance ≥ 45.
9. **Low (vacuous test): `scripts/td-agent-ledger.test.mjs:192-200`.** The test writes 40 lines against a hard-coded cap of 5000 (`td-agent-ledger:58`), so it can't catch a broken trim. **Fix:** make the cap overridable through the environment and test with a small value.
10. **Low: `scripts/lib/shoot-sheet.mjs:49-55`.** A directory path, including the default `/`, passes `existsSync`. `createReadStream(dir)` then throws EISDIR, which is uncaught. `spawn(chromium)` has no `'error'` handler either. **Fix:** check `isFile()` and add error listeners.
11. **Low: `scripts/td-host-lab.mjs:82-109`.** `control()` never settles when the socket closes cleanly, so `down` can exit 0 without printing anything. `JSON.parse` in the `data` handler is also uncaught. **Fix:** settle the promise on `close`.
12. **Low (security, multi-user hosts): `scripts/td-host-lab.mjs:40-42`, `:130`.** It uses a predictable `/tmp/td-host-lab-<user>` with no owner or mode check, so another user can pre-plant the socket or symlink the log. **Fix:** use `$XDG_RUNTIME_DIR` or `mkdtemp`.
13. **Low: `scripts/td-pane-tools.mjs:82`, `td-agent-vitals.mjs:1254`.** JSON-RPC error replies are read as "0 panes". The 5000 ms client timeout also equals the server's `SNAPSHOT_BUDGET` instead of exceeding it. **Fix:** surface `env.error`, and raise the timeout above the budget.
14. **Low: `src/js/theme-engine.js:119` with `:205`.** A `?theme=` deep link is applied but not persisted, so the next accent pick is saved under the wrong theme.
15. **Low (test can pass without a redraw): `scripts/verify-site.mjs:226`.** It waits for `__tdFrame >= 2` in absolute terms, so it passes without a redraw. **Fix:** compare against the frame count before the click.
16. **Low (architecture): `scripts/verify-kiosks.mjs:24-33`, `verify-site.mjs:24-30`.** Playwright is loaded from hard-coded `/home/parker/...` trees in other repos, and `/usr/bin/chromium` is hard-coded. Unguarded `page.evaluate` bodies abort the whole run on the first missing element.

## Nits

- **`src/js/panes.js:85`, `:135`:** `COMMANDS[name]` and `FACTORIES[type]` walk the prototype chain, so `?type=__proto__` crashes. Use `Object.hasOwn` or a `Map`.
- **`--ui-scale-inverse`:** set but never used.
- **`td-agent-hooks.test.mjs:193`:** the keepalive interval never fires under `spawnSync`, and the async tests have no timeout.
- **`sync-tool-props.mjs`:** no orphan check, a leaked temp stage on the `missing` exit, and `undefined.webp` when `.cap b` is absent.
- **`.robot-faces-check/`:** left behind when `identify` throws, and not gitignored.
- **`askTd`:** joins chunks without `setEncoding('utf8')`, which can split multi-byte characters.
- **`verify-site.mjs:438`:** dead `evaluate(() => 0)`.
- **XSS:** none in `src/js`. Every `innerHTML` is a static literal, and URL or user values go through `textContent`.
