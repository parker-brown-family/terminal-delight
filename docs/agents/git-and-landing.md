# Git, pull requests and landing

How work gets from a worktree onto the integration branch without taking anybody
else's with it. Several agents work in this repository at once, so most of these
rules exist because a shared ref, index or stash moved under someone. Release
policy itself is in [RELEASING.md](../../RELEASING.md); this page is the traps.

## Shared refs, worktrees and stashes

- **Never squash onto a remote-tracking ref.** `td-wave-follow` fetches every five
  minutes into refs that every worktree shares, so `git reset --soft origin/<branch>`
  can land on a newer base than the tree you tested and record a revert of someone
  else's merged work (PR 1336 silently reverted PR 1334 this way). Merge, or pin the
  sha you tested (`base=$(git merge-base HEAD origin/x)`), and read `git diff --stat`
  against it before pushing: every file it names must be one you meant. Never chain
  `gh pr merge` after a test command on one shell line; a red test does not stop it.
- **A clean `git status` in a shared tree can mean a neighbour took your work.** A
  concurrent `git add -A` once pushed 240 lines of another agent's in-flight edits
  inside an unrelated palette commit. Before concluding nothing is outstanding, grep
  for a marker only your change introduced; if it is in the file but status is clean,
  `git log -S <marker> --oneline` names the commit that took it. Re-apply onto your own
  branch with `git show <sha> -- <paths> | git apply -3 --index` rather than rewriting
  someone's pushed commit.
- **A path-scoped diff takes the neighbour's hunk too.** `git diff -- <my files>` in a tree
  another agent is editing captures their uncommitted hunks in those files, and it lands
  in your commit under your name. Read a lifted patch hunk by hunk and count hunks per file
  (`git diff -- <file> | grep -c '^@@'`); `--stat` will not show it. Check
  `git worktree list` before working in a directory: two agents pick the same obvious name.
- **A branch count is not a work count.** Most unmerged branches are squash-merge residue: the
  PR landed as one rebuilt commit and the branch kept its original shas. Settle it in two
  passes: `git cherry origin/<base> <branch>` (a `-` means an equivalent patch is upstream),
  then `git merge-tree --write-tree origin/<base> <branch>` and
  `git diff --shortstat origin/<base>^{tree} <tree>` (empty means merging changes nothing).
  A merge-tree conflict is the normal shape of a stale branch, not evidence of missing work;
  grep the base for the branch's distinctive symbol before spending a merge on it.
- **Check a branch's history before building on it.** Before the first edit on a branch you
  did not create this session, run `git rev-list --left-right --count origin/<base>...HEAD`
  and `gh pr view --json state,baseRefName,headRefName`. A closed PR on the branch, or a diff
  carrying files unrelated to the task, means stop: a whole session once built two features
  on a branch carrying the rejected Jev plugin work.
- **The stash list is shared by every worktree.** The stash ref belongs to the repository, so
  with several agents in worktrees of one repo `stash@{0}` is whoever stashed last; a pop by
  position once applied another agent's edits. To test a base, use
  `git worktree add --detach <dir> <base sha>`, not a stash. If you must stash, record
  `git rev-parse stash@{0}` straight after, `git stash apply <hash>`, and drop by matching
  the hash, never by position.
- **The main checkout and the launcher are contested.** `~/Work/terminal-delight` is one
  checkout every thread uses and can be switched to another branch under you; a worktree you
  created can be taken over or removed within the hour. Commit and push at every natural stop,
  never switch a branch back (that clobbers whoever holds it now), and check
  `git merge-base --is-ancestor <your old tip> HEAD` before committing. Copy a deliverable to
  `~/Work/reports/` the moment you hand it over, since a link into a worktree can rot before
  it is clicked. `~/.local/bin/terminal-delight` gets repointed by other sessions too: check
  `readlink` at tie-off, not only at install.
- **Undo only your own hunks.** `git checkout -- <path>` is scoped by path, never by author: in a
  shared tree it discards a neighbour's uncommitted work too. Save your diff, regenerate it and
  compare (a mismatch means someone else is editing those files), then reverse only yours with
  `git apply -R` after `git apply -R --check`. Never `git checkout --`, `git stash` or
  `git restore` on a shared path.
- **"Ahead of main" is three questions.** Ancestry over-reports (squash merges rewrite
  commits), patch-id (`git cherry`) over-reports (the same work can land in another shape),
  and only a trial merge with its staged diff cannot lie. Expect the count to fall at each
  step, never quote the first two to a person as outstanding work, and merge an empty one
  anyway so it stops being offered.
- **Read past the conflict to the end of the function.** When both sides rewrote one predicate,
  the danger is the code below the conflict markers that the resolution silently makes
  unreachable (a folded `if card || offering` killed the `else if offering` arm main had just
  added). After resolving, ask which branches can still be reached; a table test asserting every
  combination catches it. Resolve per hunk, never `git checkout --ours <file>`, which discards
  everything the branch auto-merged elsewhere in the file.
- **Verify a branch agreement on the branch.** An agreement between agents about what a branch
  contains can be undone by an aborted merge or a reset that only one pane saw. Before building
  from it, and after any message mentioning a rebase, reset, force-push or abort, check
  `git merge-base --is-ancestor <sha> <their branch>` and state any loss as a commit list. On a
  branch other agents commit to, read `git log --oneline -3` before patching and again before
  committing; a failed patch anchor may be somebody else's good work.

## Releases

- **After a candidate tag, main is frozen beyond app code.** `scripts/release-meta.sh`
  refuses a stable tag whose tree differs from the last candidate anywhere except
  `app/Cargo.toml`, `app/Cargo.lock`, `CHANGELOG.md`, `docs/release-notes/` and
  `docsite/`. The root kiosk pages (`info.html`, `start-crawl.html`) and test-only
  changes are outside that list. Cut `release/X.Y` at the candidate as soon as main
  takes anything after the tag, and put stable's version and notes there. The local
  check reads the working tree, so run it in a checkout of the ref being tagged.
- **Land a batch as one.** When more than two PRs go out together: owners stop at green
  and do not run `scripts/land.sh` (it lands one PR per run); one coordinator simulates
  the batch with chained `git merge-tree --write-tree` and `commit-tree`, merges the
  green ones, then runs `scripts/land.sh <last PR>` once under the lock. One suite, one
  build, one install, one relaunch. Keep a launch board file as the single state
  everyone reads.
- **A release page's Fixes lists only bugs the last stable had.** A bug introduced and fixed
  inside the cycle stays in the changelog only; to a reader of the previous stable, "X
  works again" says their version was broken when it was not. Before a Fixes clause goes
  into `docs/release-notes/`, check the bug exists at the previous stable tag
  (`git show vPREV:<file>`). Release pages are written in Writers Block from a brief, not by
  the agent that did the work; put this rule in the brief.
- **Before 1.0 the candidate hold is waived.** Parker, 2026-11-17: a stable release follows
  its candidate as soon as the candidate publishes green; the seven-day hold in
  `RELEASING.md` is not asked about, and the window cutover needs no booking. A session-host
  restart, which ends every agent's terminal, is still his to time. Revisit at 1.0.
- **Release-day traps from 0.5.0 to 0.5.3.** Pages whose hashes are in
  `scripts/known-hashes.sh` (the keys and info pages, the README) cannot be edited in a
  stable PR: land them after the tag or before the candidate. `gh pr merge` from a
  worktree can exit non-zero after merging, so check state before chaining with `&&`;
  `gh pr merge --auto` is off in this repository. main requires review threads resolved,
  so a bot's inline comment blocks the merge: reproduce it, file it, reply, resolve. The
  marketing site is GitHub Pages from main's root, so merging is its deploy; the docs site
  is not auto-deployed (`docsite/deploy.sh`, after a dry run). A stable PR's red check is
  read, not re-rolled.

## Pull requests and CI

- **A PR that shows only the `cla` check is conflicting.** GitHub runs no
  `pull_request` workflow while a PR conflicts with its base. Check
  `gh pr view N --json mergeable,mergeStateStatus` before waiting on CI; merge the
  base in, run the gates on the merged tree, push.
- **A guard is fixed, never walked around.** When required CI blocks a merge for a
  reason outside the PR, find and fix the cause with whichever agent owns it; never
  offer an admin bypass (Parker: "The guards were put there on purpose"). In
  cargo-audit output the `error: N vulnerability found` block is the failure;
  "unmaintained" entries are allowed warnings. If two fixes are each red on the other's
  check, ship them in one PR.
- **A job that runs only on push hides breakage until the branch is red.** The AppImage job
  once failed six merges in a row while every PR was green, because it ran only on push
  and fetched appimagetool's floating `continuous` build, which changed upstream. When a
  development branch goes red after green PRs, list the push-only jobs first, and line up
  the first red run against upstream release times of anything fetched by a floating name.
  Pin downloaded tools to a tag and a sha256 (`scripts/build-appimage.sh` does).
- **A push cancels the branch's running CI.** CI cancels a pull request's in-flight run
  when a new commit lands (`cancel-in-progress` in `.github/workflows/ci.yml`), so a
  review loop that pushes every round never gets a verdict, and "CI green" silently refers
  to an old head. Keep commits local while a fix-and-review loop runs and push once it
  settles. Before saying CI is green, find a `success` for the current head sha in
  `gh run list --branch <b> --workflow CI`. A watcher started right after a push must wait
  for checks to register: `gh pr checks --watch` exits at once when only `cla` has
  appeared.
- **Retarget a stacked PR before deleting its base.** Merging a parent with
  `--delete-branch`, or deleting its ref directly, has closed the child rather than
  retargeting it, and a closed PR's base cannot be changed. Merge the parent without
  deleting, `gh pr edit <child> --base <integration branch>`, rebase the rest with
  `git rebase --update-refs`, then delete. If the child already closed: push the parent's
  merged commit back to its branch name, `gh pr reopen`, retarget, delete again.
- **Many ready PRs can land as one consolidation PR.** Build the branch with
  `git merge-tree --write-tree` and `git commit-tree` (no checkout), one merge commit per PR
  head in stack order, then one CI run and
  `gh pr merge --merge --match-head-commit <full sha>`; GitHub marks each PR whose head is
  in the branch as merged. Ask owners to freeze their heads first. A head that moved
  afterwards adds nothing if `git merge-tree --write-tree <consolidation> <new head>`
  gives the same tree: close it with a note saying so. A trailer an owner needs (such as
  `TD-Host-Restart: recommended`) goes in that PR's merge commit and the final body.
- **Never soft-reset across a fetch.** `git reset --soft` onto an integration head that moved
  records your old tree on the new head, so the commit reverts whatever landed in between.
  Re-seat work by applying `git diff <old-base> <mine>` with `git apply --3way` on a fresh
  branch, or rebase; before pushing, read `git show --stat` and ask whether every file is
  one you changed.
- **A second workflow borrows CI's cargo cache by job id.** Swatinem/rust-cache keys on the
  job id, OS, toolchain and `CARGO_*`/`RUST_*` env, not the workflow file. A new workflow
  that compiles the app names its job `rust`, pins the same `RUST_TOOLCHAIN` as `ci.yml`
  and sets `save-if: false` (`.github/workflows/td-lab.yml`); check its log for
  `full match: true`. Renaming the job or adding a `CARGO_*` variable silently turns every
  run cold.
- **Build the merge before it merges.** `git merge-tree --write-tree origin/<base> origin/<branch>`
  prints the merged tree's hash with no checkout (non-zero on conflict). Build a worktree of
  that merge ahead of time, and after the merge compare `git rev-parse HEAD^{tree}` with
  `origin/<base>^{tree}`: identical means the binary you built is the branch, with no
  rebuild. Then prove the install with a literal only the new build carries.
- **When CI fails on lines nobody touched, check the date and the toolchain.** The toolchain is
  pinned in `rust-toolchain.toml`, with `RUST_TOOLCHAIN` in `.github/workflows/ci.yml` kept
  in step, so a new stable no longer moves under CI; a pin bump can still bring new clippy
  lints. Reproduce a version side by side with
  `rustup toolchain install 1.xx.0 --profile minimal --component clippy --component rustfmt`
  and a target directory outside the repository, with and without
  `--features core-alacritty`.
- **Grep the code for an issue before fixing it.** Fixes have landed without closing their
  issue. Search for its number first (`git grep -n -E "(issue |#)<n>\b" origin/<integration branch> -- app/src scripts .github`)
  and run the issue's own verify step against today's branch. The `close-fixed-issues`
  workflow closes "Fixes #N" issues on merges into `dev/` branches, so write the keyword in
  the PR body; close by hand only for a fork PR or an issue named without a keyword.
- **`git merge-tree` answers "will this merge" without a checkout.**
  `git merge-tree --write-tree --name-only origin/<base> HEAD`: exit 0 and the output is the
  merged tree id; exit 1 and the lines after the tree id, up to a blank line, are the
  conflicting files; anything else is not an answer. A runner that treats any non-zero
  exit as failure throws the answer away (`engstate::git_status` keeps the code). It wants
  commits, not trees: to ask whether B merges on top of A, merge B against A's head
  commit. Never `git merge --no-commit` in somebody's worktree.
- **Outside contributions land as they are.** Merge an outside contributor's ready PR with a
  merge commit: no squash, no stripping their trailers (the no-AI-credit rule binds our own
  commits only). A small defect found in review is fixed by us as a commit on their branch
  while the context is open, rather than requested back. With several outside PRs, merge
  the base into the next branch instead of rebasing it. Their PRs still wait for green CI
  and a review.
- **Never name a working branch `release/*`.** CI treats that namespace as release branches,
  and renaming an open PR's head branch through GitHub's rename API closed the PR rather than
  retargeting it. Choose the branch name before `gh pr create`.
- **Runs queued through a GitHub outage are ghosts.** After an Actions outage, runs queued
  during it can stay `queued` and refuse both cancel and re-run. Check
  GitHub's status API (githubstatus.com) first; once Actions is back, replace a
  PR's stuck run with `gh pr close N` then `gh pr reopen N` (a branch push run needs a new
  push).
- **The known-hashes check reads history, so a merge can trip it.** `scripts/known-hashes.sh
  --check` (CI's uninstall fixtures step) hashes every version of a few tracked files
  (`docsite/pages/keys.html`, the `scripts/td-*` helpers, the desktop file and icon) and
  requires each version reachable from `HEAD` and the tags to be in
  `app/src/uninstall/known_hashes.txt`. A merge that brings another branch's version of one
  of those files fails until it runs `scripts/known-hashes.sh` and commits the table. Before
  regenerating, check whether an open PR into the same base already adds the rows; if so,
  wait and rebase.
- **Verify a merge against the merged tree.** A guard that scans a whole file is meaningful only
  where both changes coexist: green CI on the branch and on the base covers neither. Merge the
  base in yourself (name it: bare `git merge` merges the upstream and can say "Already up to
  date" while the base is ahead) and re-run the gates. Age is the trigger: check
  `git rev-list --count origin/<branch>..origin/<base>` before trusting any green you did not
  just watch, and re-run a failure on the plain base before blaming the merge.
- **Grep the reports and issues before writing a finding.** Several agents often find the same
  defect on a hot branch in one day. Before writing one up, grep `~/Work/reports` and the open
  issues for the symbol it anchors on; if it is there, cite it and report only the delta.
- **The bug may be this afternoon's decision.** When Parker reports a shipped surface as broken,
  read the day's merged pull requests for that surface first (`gh pr list --state merged
  --limit 8`, `git log --grep`): the state may be deliberate, and the PR body may quote the
  older complaint your fix must not re-break. Quote it in your commit and satisfy both. Diff
  the installed sha's copy of the call site, and fetch again before opening and before
  merging.
