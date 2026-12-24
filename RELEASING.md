# Releasing Terminal Delight

Terminal Delight ships as one file, `terminal-delight-x86_64.AppImage`, attached
to a GitHub release. This page is how a release gets from `main` to the people
downloading it, and when.

## Current release context

0.5.5 is frozen at the commit it was tagged from, and its
[milestone](https://github.com/parker-brown-family/terminal-delight/milestone/7) is closed.
The next release is **0.5.6**, a placeholder with no objectives yet: new work
lands on `dev/0.5.6`, with the 0.5.6
[milestone](https://github.com/parker-brown-family/terminal-delight/milestone/8).

A PR’s **milestone** records its intended release. Its **base branch** records
where it will merge. **Area labels** describe the work; `area:agent-comms`
identifies communication work without duplicating the release number. Missing
release metadata means **unassigned**, not automatically included or excluded.
Review, tests, integration and the tagged candidate determine the shipped contents.

## PR surveys

Declare release intent when work is opened, then survey the landscape weekly
during development and again before each candidate. These checks complement each
other: declarations guide the work; surveys catch omissions and changing readiness.

1. Read the release plan and all open PRs, including work without milestones.
2. Compare the milestone, actual base branch, scope, dependencies and evidence.
   Identify unassigned work and mismatches; do not infer release membership from
   a title, label, draft state or green checks alone.
3. Record **include**, **defer** or **needs a scope decision**, with a reason.
   Check with the owning agent before retargeting its work.
4. Review merged changes on the integration branch since the previous release
   or candidate. A scan of open PRs alone misses code already integrated.
5. Reconcile the milestone and release notes with the candidate’s exact commit,
   validation and hold evidence. A planned item that did not land is still planned.

The survey is a release-management routine, not a background job installed by
this document. Run it when managing the release; do not assume a timer ran it.

## Two channels

| Channel | Tag | What it is | Who gets it |
|---|---|---|---|
| **Stable** | `v0.4.0` | The release the install page serves | Everyone following the install instructions (`releases/latest`) |
| **Candidate** | `v0.4.0-rc.1` | A preview of the next stable, marked *pre-release* on GitHub | People who pick it from the releases page on purpose |
| **Dev build** | `dev-build` (moves) | The newest green commit of a `dev/*` branch, a *pre-release* replaced on every push | People who choose the Dev channel in ⚙ CONFIG › UPDATES |

`main` is where finished work is integrated. It is kept buildable and green, and
it is not a channel: nobody outside the project is pointed at it. A release is a
chosen, tested snapshot of it.

## Waves on the development branch

Since 2026-11-02 the development branch takes work in waves. Parker: *"smash
work into that branch and keep our local machine AGGRESSIVELY up to date with
work going in for manual testing and cut the next RC after each wave."* Every
change waiting on a 37-minute CI run against the newest branch head had made
eight small changes take about five hours to land, one after another.

- **Landing does not wait for CI.** `dev/0.5.6` has no required checks, no
  up-to-date rule and no required review; it still refuses force-pushes and
  deletion, as `main` and every `dev/*` branch do, for administrators too. Land with a merge commit once your own gates pass: for anything
  under `app/`, `cargo fmt --check`, `cargo clippy --locked -- -D warnings` and
  `cargo test --locked --no-fail-fast`.
- **CI still runs on every push, and reports.** A red run names the push that
  broke the branch. Before landing, look at the branch's newest run; if it is
  red, fix that first. The Dev channel's `dev-build` is published only from a
  green run, so a red push reaches nobody outside this machine.
- **Outside contributions still wait for green CI and a review**, because the
  branch is installed on Parker's machine within minutes of landing.
- **Parker's machine follows the branch.** A user timer runs `td-wave-follow`
  every five minutes: it builds the branch head, runs the tests, installs the
  build and, once he has stepped away from the desk, swaps his window onto it,
  keeping the session host and every pane. A build that changes how the window
  talks to its terminals is installed and waits for a restart he chooses. Its
  state is `~/.local/state/terminal-delight/wave-follow.json`.
- **A wave ends when Parker says cut.** The development branch goes into `main`
  as one pull request. `main` keeps its required checks, so the full CI gates
  the wave there, once. Green, it is tagged as the next candidate, as below.

## Schedule

A **minor release every four weeks**, on Mondays:

1. **Week 0, Monday — candidate.** `vX.Y.0-rc.1` is tagged from `main`.
2. **Week 0 → 1 — hold.** The candidate is used for at least seven days and run
   through the checklist below. A fix for something the candidate broke lands on
   `main` (or on `release/X.Y` if `main` has moved on with unrelated work) and goes
   out as `rc.2`, which restarts the hold for whatever it touched.
3. **Week 1, Monday — stable**, if the newest candidate held and its checklist
   passed. Otherwise stable waits for one that does; the date moves, and the bar
   does not.

| Release | Candidate | Stable, at the earliest |
|---|---|---|
| 0.4.0 | 2026-10-20 | 2026-10-27 |
| 0.5.0 | 2026-11-13 | 2026-11-20 |
| 0.6.0 | 2026-12-14 | 2026-12-21 |

0.5.0 targets Friday, November 20 at Parker’s request on 2026-10-20. Its
candidate target moves to Friday, November 13 to preserve the seven-day hold.
This is an exception to the usual Monday schedule; the hold and checklist still
determine whether stable ships. Development and local experiments take place on
`dev/0.5.0`, focused on [agent-to-agent communication hardening](docs/plans/release-0.5.0/00-status.md).

0.4.0 is the first release cut this way. It goes out as soon as this process
lands, which is why its dates fall on a Tuesday.

**Patch releases** (`X.Y.1`, …) go out whenever a stable release has a regression
or a security problem worth not waiting four weeks for. They follow the same
path, candidate first, with a hold measured in hours rather than days when the
fix is small. They are cut from `release/X.Y`, so only the fix ships.

Security fixes follow [SECURITY.md](SECURITY.md): an embargoed problem is not
described in the changelog, the release notes or a commit message until its
disclosure date, even when the fix ships before it.

## What CI enforces

The `publish` job in [`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs
only on a version tag, and only after every check passed for that same commit:
Rust (both terminal cores), the browser prototype, supply chain, the release
policy and the AppImage build. It then applies
[`scripts/release-meta.sh`](scripts/release-meta.sh):

- The tag must be `vMAJOR.MINOR.PATCH` or `vMAJOR.MINOR.PATCH-rc.N`. Any other tag
  publishes nothing.
- The tagged commit must be on `main` or a `release/*` branch.
- `app/Cargo.toml`'s version must equal the tag, so the app reports the version
  its download page names.
- `docs/release-notes/vX.Y.Z.md` must exist. It becomes the release page.
- `CHANGELOG.md` must carry the release: a `## [X.Y.Z]` section for stable, or
  that or `## [Unreleased]` for a candidate.
- A **candidate** is published as a pre-release and never as *latest*.
- A **stable** tag needs a candidate of the same version before it, and may differ
  from the newest candidate only in `app/Cargo.toml`, `app/Cargo.lock`,
  `CHANGELOG.md`, `docs/release-notes/` and `docsite/`. Stable then ships the code
  the candidate was checked with. It is created as a **draft**, not *latest*,
  until a person promotes it.

Every release carries the AppImage's SHA-256 and the commit it was built from.

The `dev-build` job runs on every push to a `dev/*` branch, after the same
checks. It replaces the files of the rolling `dev-build` pre-release, moves its
tag, and uploads `build.json` last. That file names the commit, its date and the
branch. The Dev channel in the app reads it, and refuses a download whose build
names a different commit. The stable channel skips `dev-build` twice over: it is
a pre-release, and it is never *latest*.

**A release that fixes something inside the session host** (a parsing guard, a
host-side security fix) says so with the line `TD-Host-Restart: recommended` in
its notes. The UPDATES panel then tells the person that their terminals are
covered only once the session host restarts, because a window-only update leaves
the old host parsing, and after the install it offers Restart the session host.
The notes name that action, or `terminal-delight update restart-host` from a
shell, never "restart everything" or "quit every window": closing every window
leaves the host running for hours.
`bash scripts/test-release-meta.sh` proves the policy against fixtures. CI runs it
on every pull request, so the policy can change only by changing that test too.

## Cutting a candidate

From an up-to-date `main` with green CI:

1. **Changelog.** Every user-visible change since the last stable is under
   `## [Unreleased]` in [CHANGELOG.md](CHANGELOG.md). Add an *Upgrading from
   X.Y* note for anything an existing user has to do or will notice: a moved
   config file, a changed default, a removed key.
2. **Release notes.** Write `docs/release-notes/vX.Y.0.md`: a short page of
   highlights, install and upgrade steps, and thanks to outside contributors by
   name. The full list stays in the changelog. GitHub appends the merged pull
   requests on its own.
3. **Version.** Set `version = "X.Y.0-rc.1"` in `app/Cargo.toml`, then run
   `cargo check` in `app/` so `Cargo.lock` follows.
4. Land those as one pull request. Once it merges:

```bash
git fetch origin && git tag -a vX.Y.0-rc.1 origin/main -m "Terminal Delight X.Y.0-rc.1" && git push origin vX.Y.0-rc.1
```

5. Watch the run. If any check fails, nothing is published. Delete the tag, fix
   the problem on `main`, and tag again:

```bash
git push origin :refs/tags/vX.Y.0-rc.1 && git tag -d vX.Y.0-rc.1
```

## The candidate checklist

Run against the **downloaded candidate asset**, after checking its digest
(`sha256sum --check terminal-delight-x86_64.AppImage.sha256`), in a home
directory that has never run Terminal Delight:

- [ ] It starts on a clean home, X11 and Wayland, and the first window is usable.
- [ ] A shell takes input, scrolls and copies; a resize re-wraps.
- [ ] Quit and reopen: tabs, panes and their working directories come back.
- [ ] A Markdown file and an HTML brief open in the document square; a note on
      the brief is saved and read back.
- [ ] An agent in a pane reaches the MCP server and the workbench.
- [ ] **Upgrade:** over a home last run by the previous stable, it starts and
      keeps that home's layout and settings.
- [ ] `terminal-delight --version` prints the candidate's version.

Record the result in the candidate's release notes on GitHub, with the digest it
was run against. A failed item is either fixed in the next candidate or written
up as a known issue in the release notes. It is never left unmentioned.

## Promoting to stable

1. Rename `## [Unreleased]` to `## [X.Y.0] — YYYY-MM-DD` and open a new empty
   `## [Unreleased]` above it. Set `version = "X.Y.0"`. Update the version facts on
   the install page (`docsite/pages/install.html`). These are the only files
   allowed to differ from the candidate. Land them as one pull request.
2. Tag the merged commit:

```bash
git fetch origin && git tag -a vX.Y.0 origin/main -m "Terminal Delight X.Y.0" && git push origin vX.Y.0
```

3. CI creates a **draft**. Download its asset, check the digest, and confirm that
   it starts and reports `X.Y.0`.
4. Publish it as latest. This is the moment the install page changes:

```bash
gh release edit vX.Y.0 --draft=false --latest
```

## Versions

Terminal Delight is `0.x`: a minor release may change behaviour that someone
relied on, and its changelog says so under *Upgrading*. Patch releases only fix.
From `1.0` the project follows [Semantic Versioning](https://semver.org/).
