# Status: Agent Model Identity

**Difficulty: 5/10** — model choices depend on the installed agent and account; a stale label can remain plausible after an update. One combined plan and one approval.
**Turned out to be:** 5/10. The metadata protocols worked; defaults, observed identity and warped-menu input needed separate handling to avoid plausible but incorrect choices.

- Combined plan: **APPROVED 2026-10-20**. Parker: “GO!” and “approave all”. All planned slices are authorized without further slice approvals.
- Review page: `reports/2026-10-20-agent-model-identity.html`.
- Task: Show installed agent model families, versions and capabilities consistently.

## Review Checks

The installed Codex and Claude metadata probes succeeded without inference prompts. Headless Chromium verified no horizontal overflow at 420, 620 and 1000 pixels, notes on all three figures and the approval question, working detail dialogs, described scalable SVG, embedded note islands and no external scripts or stylesheets. The narrative check scored opening comprehension 0.81 and heading continuity 0.78, classifying the page as an argument. These are editorial judgments from one run, not implementation tests.

## Slices

- [x] Show observed family and version consistently on cards and model dials; preserve unfamiliar IDs.
- [x] Discover Codex and Claude catalogs outside rendering; use them in the launcher, preferences and live model dials.
- [x] Verify version identity, missing discovery, stale preferences, pagination, deadlines and menu-wheel routing in tests; inspect the native launcher at 420 and 620 pixels. Provider acceptance of a live model switch and curved-menu wheel gestures remain unexercised end to end.

## Resume

Implementation: `/home/parker/Work/td-agent-model-identity`, integrated onto repaired release main, with all ten feature files staged. Ready for the coordinator's publication and release build. Formatting, production Clippy in both variants, both full suites and the application build pass: 2,579 default-core tests and 2,532 Alacritty tests, ten ignored in each run. Static native captures pass at 420 and 620 pixels. APES task is in review, not shipped. The coordinator confirmed that the release-candidate tag waits for this feature. Current handoff: `reports/2026-10-20-model-identity-implementation-handoff.md`. Human review: `reports/2026-10-20-agent-model-identity-built.html`. This code is not installed yet. The ten pre-existing test-target Clippy failures are reproduced independently and tracked in the existing follow-up.

## Initial Sibling Repair Assessment

The draft repair at https://github.com/parker-brown-family/terminal-delight/pull/1044 changes the shared model list to a synthetic `configured` entry and forwards four shell-quoted desktop environment variables through new launcher recipes. Live process inspection confirms the affected Codex still carries `--model gpt-5-codex`, the persistent host and that Codex lack both display variables, and the current GUI has them.

The CI run completed: 2,426 tests passed, two launch-preference tests failed and nine were ignored; all 28 launcher tests passed. This is newer evidence than the sibling's account of a locally blocked rebuild. The unchanged live dial reads the shared model list and would send `/model configured`, which is an internal default marker, not a reported model ID. This is a static code-path finding; no command was injected into a running agent.

Keep the sibling's useful default-omission and quoted-environment approach, repair the default marker's live-dial handling and preference integration, then continue the approved catalog work on that same reviewed foundation. Do not merge or install the draft as-is. The broader host/restoration environment gap is already tracked at https://github.com/parker-brown-family/terminal-delight/issues/1043. Original plan approval remains valid; the assessment adds no new approval gate.

The initial checkout had unrelated edits to `app/src/usage.rs` and untracked work from other sessions; leave those alone. No commit, branch, deployment or window restart was requested.

The release coordinator subsequently repaired and merged the narrow launcher change. The model catalog is based on that repaired main, preserves default flag omission and quoted desktop forwarding, and removes the temporary marker rather than exposing it as a model ID. The earlier draft assessment remains historical evidence, not the current merge status.
