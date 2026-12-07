# Terminal Delight: Project Instructions

Machine-wide agent rules continue to apply. This file contains project-specific release coordination.

Before substantive work, read the current release section of [RELEASING.md](RELEASING.md), follow its release-plan link, and check the live GitHub milestone and the PR’s actual base branch. Older checkouts can have older release notes; the live milestone and published development branch resolve that mismatch.

For each PR:

- Record its intended release with GitHub’s milestone field, or explicitly say `unassigned` when no release has been selected. Missing metadata does not mean approved, deferred or irrelevant.
- Set the base branch to the selected integration branch. Release intent and merge destination are separate facts. Do not retarget another owner’s work merely because it looks related.
- Land on `dev/0.5.6` by the waves rule in RELEASING.md: merging does not wait for CI, so run your own gates, check the branch’s newest CI run first, and fix a red branch before landing more. Outside contributions still wait for green CI and a review.
- Use area labels to describe the work. Release membership belongs in the milestone rather than a second version label.
- Before installing a locally built executable, verify its `--build-info`: `sha` must match the clean source commit, `dirty` must be false, and `opt_level` must be `2` or `3`. A binary name, target directory or release profile name does not establish optimization. Older builds that omit the field have unknown optimization; do not label them optimized from their name.
- State why the change fits the release and preserve its validation evidence. A milestone is a plan; passing review and tests, integration and the tagged candidate determine what actually ships.

For release management, follow the PR-survey procedure in RELEASING.md. Survey unassigned work, readiness, dependencies and changes since the previous candidate. Record inclusion or deferral decisions; do not include every open PR automatically.

## Verification

Before changing a subsystem listed in [verify/README.md](verify/README.md) (keyboard ownership, rest and sleep, worktree cleanup, the overlay stack, the INBOX and Settings flows), read its `SKILL.md` and run its check before and after. Each one says what it covers, the commit it was last confirmed against, and how to tell a real break from a model that has drifted. `scripts/link-verify-skills.sh` links them where Claude Code finds project skills.


## What agents have learned here

Lessons that used to live only in agents' private memory are in [docs/agents/](docs/agents/). Read the page for the area you are about to touch before you start; each bullet there names the failure that taught it.

| Page | Read it before |
|---|---|
| [git-and-landing](docs/agents/git-and-landing.md) | branching, stashing, merging or landing anything; working beside other agents in this repository |
| [builds-and-installs](docs/agents/builds-and-installs.md) | building in a worktree, installing a binary, swapping the live window, touching the session host or the wave follower |
| [tests-and-gates](docs/agents/tests-and-gates.md) | writing a test or a source guard, reading a red run, running the full suite |
| [gpui-and-drawing](docs/agents/gpui-and-drawing.md) | drawing a surface, hit-testing, skins and palettes, overlays, GAUGES |
| [runtime-internals](docs/agents/runtime-internals.md) | keys, rest and sleep, the terminal core, the host, documents in the square |
| [agents-in-panes](docs/agents/agents-in-panes.md) | the Threshing Floor, prompting agents, transcripts and hooks, the surface protocol, MCP |
| [state-and-settings](docs/agents/state-and-settings.md) | adding a field to a saved file, a default, a setting |
| [rigs-and-photographing](docs/agents/rigs-and-photographing.md) | looking at your change in a real window, staging a demo, photographing a pane |
| [product-calls](docs/agents/product-calls.md) | proposing a direction; it lists what Parker decided, shelved or parked on a branch |
| [docs-site-and-kiosk](docs/agents/docs-site-and-kiosk.md) | changing the docs site, the Omarchy kiosk or a page stamped with a commit |

## Rules that bite

Each has cost a lost day, a broken window or work that was somebody else's. The detail is behind the link.

- **Work in your own worktree off the integration branch, never in `~/Work/terminal-delight`.** That checkout is shared and gets switched under you. A worktree builds against the `zed-upstream` beside it and needs its own Cargo target; warm it by reflinking a sibling's. Check `git status` before you build: a gate measures the tree, not your diff. ([git-and-landing](docs/agents/git-and-landing.md), [builds-and-installs](docs/agents/builds-and-installs.md))
- **Never restart the session host.** It owns every pane, and its death takes every agent with it. The window is the part you rebuild and swap. Relaunch a window through Hyprland with `TD_SESSION` in the command, never from an agent's shell. ([builds-and-installs](docs/agents/builds-and-installs.md))
- **"Did my change land?" is three questions: merged, built, running.** Read the source at the built commit, the window's `/proc/<pid>/exe`, and the launcher's target again each time you tell Parker to restart. Merged is not installed. ([builds-and-installs](docs/agents/builds-and-installs.md))
- **Terminal Delight never types into a running terminal on its own initiative.** Every byte that reaches a live pane's pty comes from the person, the program in the pane, or a prompt along a line a person drew. Do not add a timer, plugin or callback that writes to a pty. ([docs/security/terminal-input.md](docs/security/terminal-input.md))
- **No test or check opens a window on Parker's desktop.** Use a hidden rig on its own session, driven by `ctl` and `send_shortcut`, and never probe Hyprland on the live session. ([rigs-and-photographing](docs/agents/rigs-and-photographing.md))
- **A keybinding or a gesture is verified only by pressing it.** Unit tests and source scans have passed for changes Parker then could not see. A new keyboard surface must also join `overlay_owns_keyboard`, or keys fall through to the pane underneath. ([runtime-internals](docs/agents/runtime-internals.md), [rigs-and-photographing](docs/agents/rigs-and-photographing.md))
- **A new field reads absent as the old world.** Saved files written by older builds lack it, and unset is not false or zero. Seed a default only when the file itself is absent. ([state-and-settings](docs/agents/state-and-settings.md))
- **Run the gates CI runs, in a capped scope.** `cargo clippy --locked --all-targets -- -D warnings` and `cargo fmt -- --check` (from `app/`), as in [CONTRIBUTING.md](CONTRIBUTING.md). `cargo test` stops at the first failing target, so a count that looks short is a red run. ([tests-and-gates](docs/agents/tests-and-gates.md))
- **No telemetry, and bug data never carries terminal content.** Logs, crash records and bug reports never hold scrollback, typed input, pane titles, working directories, command lines or screenshots. ([product-calls](docs/agents/product-calls.md))
- **Terminal Delight observes and gives access; it does not judge.** It shows agents and lets people and agents reach each other; it does not budget, score or advise them. ([product-calls](docs/agents/product-calls.md))
