# Code review: `src/`, `scripts/` and `app/tests/` (2026-12-28)

This review was made against `origin/main` at f1b4b22f. Nothing in the source was changed.

## Scope, and how it differs from the request

The request asked for a review of TypeScript in `src/`, `lib/`, `scripts/` and `tests/`. This repository has no TypeScript, no `lib/` and no top-level `tests/`, so the review covers these instead:

| Area | What it is | Report |
|---|---|---|
| `src/` + Node files in `scripts/` | 8-file legacy web prototype, plus `.mjs` tools and tests | [01-js-src-and-scripts.md](01-js-src-and-scripts.md) |
| Shell + Python in `scripts/`, `install.sh` | Dev rigs, gates, installers, lab | [03-shell-python-scripts.md](03-shell-python-scripts.md) |
| `app/tests/` (taken as "tests/") | 12 Rust integration test files, 5k lines | [02-app-tests.md](02-app-tests.md) |

`app/src/` (about 343k lines of Rust) was not reviewed. It was outside the request, and it was read only where a test made a claim about it.

## Fix first (the high-severity findings, each confirmed by hand)

1. **`scripts/publish-robot-faces.mjs:93`, `:123`:** an error path runs `rm -rf` on `assets/robots/` itself.
2. **`app/tests/absent_values.rs:130`:** the guard cuts `main.rs` at `mod testsync;`, so about 56.9k lines are never scanned. Two live violations sit at `main.rs:2846-2847`.
3. **`app/tests/bench_adversarial.rs`:** the whole file never reaches the TDSP parser it claims to test.
4. **`scripts/contract-check.sh:103-112`:** the script can kill a real Local AI window that it matched only by class.
5. **`scripts/land.sh`:** without `set -e`, a failed install still points the launcher at a file that doesn't exist, and a failed checkout installs the wrong tree.
6. **`rm -rf "$OUT"` with `OUT` from the environment:** in five rig scripts.

## Recurring themes

- **Test isolation:** tests leak into the real `~/.local/state`, the cache directory, `/tmp` and live processes. One throwaway-home helper and one kill-on-drop helper would close most of these.
- **Checks that cannot fail:** vacuous assertions in the vitals, ledger and verify-site tests, and in `workbench_surface`. Soak checks print PASS when nothing was measured.
- **Cleanup by pattern:** `pkill -f` and selecting by class or exclusion instead of killing by pid.
- **Copy-pasted rig helpers:** repeated across the `doc-*` scripts.
