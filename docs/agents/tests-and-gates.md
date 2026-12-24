# Tests, gates and source guards

Terminal Delight leans on source-scanning tests ("guards") as well as behaviour
tests. Both have traps. CI's gates and how to run them locally are in
[RELEASING.md](../../RELEASING.md); this page is what makes a gate lie.

## Source scans

- **Test-only helpers go inside `mod tests`.** Many scans cut a file at the first
  `#[cfg(test)]` so a needle cannot satisfy itself from its own test. A file-scope
  `#[cfg(test)] fn helper()` above `mod tests` moves that cut thousands of lines
  earlier and turns an unrelated gate red (the file-drop test in `app/src/pane.rs`
  once failed for a key change).
- **A source gate passes on its own comment and its own needle.** Strip `//` comments
  from the slice before `contains`, and cut the file before the test module, because a
  test that `include_str!`s its own file finds the needle in its own assertion. Then
  delete the guarded line, run the one test, and read the failure before restoring it.
  A gate nobody has watched fail is not evidence.
- **Assert the property, not the spelling.** A source gate that matches a fixed spelling
  fails on a legal refactor, and a gate that cries wolf gets deleted. Assert the scrutinee
  of a match, the order of two calls, the shape; keep an `expect` on the anchor so a
  vanished anchor fails loudly. Before writing the assertion, name a legal refactor of the
  code: if it would turn the gate red, you have pinned a spelling. The same applies when
  checking whether your own work survived: confirm the property before believing an
  absence.
- **Reach for the compiler before writing a source scanner.** A test that lexes our own source
  is always one syntax case behind the language (attributes, comments, raw strings,
  `#[path]`). Ask first whether a visibility change, a type or a lint can make rustc enforce
  it: unread `pub` fields dodge `dead_code`, and making them `pub(crate)` let the compiler
  name every unread Chrome field under CI's `clippy -D warnings`. A scan stays acceptable
  for one exact, simple pattern.
- **Source scanners find the tests by `mod tests`.** Several guards (in `access.rs`,
  `docview.rs`, `pane.rs`, `main.rs`) read a file with `include_str!` and cut it at the
  exact text `#[cfg(test)]` followed by `mod tests`, to count only live code. Never edit
  that heading (a `pub(crate) mod tests` made test code count as live and failed an
  unrelated guard). To share a fixture, keep `mod tests` and re-export it above:
  `#[cfg(test)] pub(crate) use tests::fixture as <name>;` (`floor_test_fixture` is the
  example).
- **Three ways a source gate passes on broken code.** A loose disjunction ("asks the chord or
  forwards to something that does") passes on a rarely-taken forwarding arm; a body slice that
  starts at the signature matches the function's own name; "contains X after Y" is satisfied
  by an X the code returns before reaching. Require the thing by name, slice past the
  signature, and assert between two anchors. Never ship a source gate without applying the
  actual defect and watching it go red, and list the mutations exercised in the test's doc
  comment.
- **A guard that names call sites guards only those.** A test listing the functions you already
  fixed encodes your search, not the invariant: two of four counts it forbade stayed on screen
  in functions it had never heard of. Scan the region (from one function's start to the
  next's) for every needle, and mutation-test it. The opposite failure: a scan that flags
  every conditional cries wolf and gets switched off. Run a new rule against the current file
  first; if a file you believe clean shows hits, narrow the rule to the defect's shape and
  write the allowed shapes into the test's doc comment.
- **A mutation that cannot bite proves nothing.** A mutation is evidence only if it changes
  behaviour on the input the test supplies (swapping `position` for `rposition` over unique
  ids changes nothing). Prove the effect on that fixture first, and never write
  "mutation-tested" into a commit before reading the output. Two mutations failing disjoint
  sets of tests is a stronger result than one that fails everything.
- **A source-order guard tests the file, not the program.** Asserting one call precedes another
  in source text found one of four instances of the bug and broke on a comment. When the
  invariant is a precedence, make it a value: an enum whose declaration order is the order, one
  resolver every caller goes through, then a pairwise order test on the resolver. Keep text
  scans for properties with no runtime form, comments stripped.
- **A mutation rig needs three verdicts: caught, survived, never ran.** Assert the edit landed
  (`grep -F`, then `cmp`) before believing a verdict; require a `test result:` line before
  parsing a count, so a mutation that does not compile reads NO BUILD, not zero failures;
  edit with something literal (Python's `str.replace`), not `sed`, where `\|` is
  alternation; scope the substitution to the subject so it does not rewrite the test's own
  needle; restore by file copy, never `git checkout`, which deletes the uncommitted fix
  under test. `scripts/mutate-slot.sh` carries these in its header. Run new tests against the
  parent commit too, and classify a surviving mutant as a gap or an equivalent mutant.
- **"Mentions the constant" is not an assertion.** A `contains` on an identifier is satisfied by
  any use of it in a function that has several; assert the exact expression at the exact site
  (`px(CHROME_NAME_PT * ts)`), plus the negative. A `contains` on an element id passes a
  rename to a superstring, so mutate by deleting the line. Cut the file before its tests with
  `shipped_src()` and spell a negative needle in pieces. A loop bounded by the constant under
  test (`for _ in 0..SETTLE_SWEEPS`) asserts nothing when the constant is zero: write the
  count as a literal and pin the constant beside it.
- **A scan of "every X" must find its own files.** A hand-written file list goes quiet when code
  moves or a module is added: the pty-write manifest test once read only `pane.rs` while the
  bench wrote from `app/src/pane/bench.rs`. Prefer a glob; where a guard keeps a list, add a check that
  the directory has no file missing from it (`every_document_view_file_is_scanned` in
  `app/src/docview.rs`). When adding or moving a module beside scanned ones, widen the scans in
  the same change and plant one violation per rule in the new file.

## Keys in tests

- **Drive ctrl chords in the desktop's spelling.** The Linux desktop names a shifted
  symbol by what it types and drops the shift (ctrl+shift+= arrives as ctrl + `+`),
  and fills `key_char` under ctrl; gpui's `Keystroke::parse`, which `pane.keys(...)`
  uses, keeps shift and leaves `key_char` empty. A "nothing reached the shell" test
  through `pane.keys` therefore passes on the bug. Match both spellings in one table
  (`keylayer::size_chord` is the worked example) and test with
  `Pane::keystroke(gpui::Keystroke { modifiers, key, key_char })` on an `exec cat`
  pane, after `settle()`: a pane refuses every key for its first 150 ms. Read the
  result after each press; two presses that cancel prove nothing.
- **gpui's `simulate_keystrokes` sends key-down only.** A gesture decided on key-up needs
  `cx.simulate_event(gpui::KeyUpEvent { keystroke })` sent by hand, and a hold measured
  with `Instant::now()` reads as a tap under the fake clock: let the timer firing be the
  hold.
- **Warm the terminal before typing in a window test.** `terminal_key` drops every key for
  a pane's first 150 ms by the real clock (`Instant`), which the fake executor clock does
  not move; a fast CI runner once typed a control inside that window and the failure was
  blamed on a slow one. Sleep about 200 ms of real time, type a marker and wait for its
  echo, then do the real step. A control that never echoes may have been dropped, not
  delayed.

## Terminal Lab

- **Two cores disagreeing do not say which is wrong.** The Terminal Lab compares
  rio-vt with alacritty; get a third opinion (headless tmux:
  `tmux -L <sock> -f /dev/null`, `window-size manual`, `capture-pane -S -`) and the
  spec before fixing a finding, and record who is wrong and how it was settled in
  `scripts/lab/known.json`. Of four early "rio-vt defects", one was fixable here, two
  only upstream, and one was TD's own deliberate guard against a dropped zero-width
  mark.

## Races in the test binary

- **A drop is not a close while anything forks.** In the test binary, `drop(fd)`
  releases a lock or socket only in this process; any test on another thread that
  starts a process copies every open descriptor into the child until it execs (the
  engine-state scan runs `git`). A test asserting "gone after drop" uses
  `testsync::soon(|| …)` (`app/src/testsync.rs`), never a bare assert. To find which
  module brings the strays, loop the flaky module beside each suspect
  (`cargo test --bin terminal-delight -- instance:: engstate::`); a full suite needs
  about forty runs to show one failure, the pairing shows it in ten.
- **A lock another thread will ask for without waiting is unlocked by name.** The same fork
  means a `flock` that is only closed stays taken for a moment, in the product and not only
  in tests: the reading journal skipped a finished session because its lock looked held, so
  that session's time stayed unsaved. Call `flock(fd, LOCK_UN)` in the guard's `Drop`
  (`ReviewLock` in `app/src/docview/reading.rs`), which frees it whoever holds a copy.
- **Assert what arrived, not that nothing did.** A fork can hold a file open for writing past
  the write, so its close-write event lands in a watch opened later. Read the events and
  check their names (`queued` in `app/src/filewatch.rs`).
- **A process test starts from a parent of its own.** The whole suite is one process, so a
  walk from `std::process::id()` finds other tests' children. Start a shell and walk from it.
- **A script written and run at once can fail with ETXTBSY** for the same reason: another
  test's fork holds the written file open until it execs. Write it with
  `testsync::write_program` and copy a binary with `testsync::copy_program`, so a child
  process holds the file and has ended before the test runs it. Never `fs::write` or
  `fs::copy` a program a test then runs.
- **A deadline inside the code under test counts the wrong clock on a busy machine.** The
  pty close's `/proc` scan had a 100 ms wall-clock budget, and at load 24 it gave up
  part-way and left jobs unsignalled. Bound work by the thread's own processor time
  (`CLOCK_THREAD_CPUTIME_ID`, `session_jobs` in `app/src/vt/pty.rs`), and test it the way
  `a_process_scan_counts_its_own_work_not_the_wait_for_a_processor` does: nice 19, pinned
  beside spinning threads that stop on their own, so the busy machine is inside the test.
  An idle-priority thread is the wrong tool: an unprivileged thread cannot leave
  `SCHED_IDLE`, and on a loaded machine it starved for half a minute.
- **A test clock that never moves hides a timeout bug.** The gpui test executor's clock moves
  only on `advance_clock`, so consecutive redraws are 0 ms apart and any "within N ms" rule
  passes. Add `cx.executor().advance_clock(...)` past the threshold between the frames that
  matter, and run a failing control. When a native result disagrees with a passing test,
  log the decision inputs from the real binary before guessing again.
- **A view drawn in two places hangs a gpui test.** A view that measures its own box
  ping-pongs between two boxes forever; in a test build that loop runs inside
  `App::flush_effects`, so `run_until_parked` hangs and no bounded tick can stop it.
  `DocumentView` counts flips and after `TWO_PLACES` in a row says `DRAWN_TWICE`
  (`app/src/docview.rs`); reuse the pattern for any view that measures itself.
- **A pane harness test already holds `WARP_SERIAL`.** `take_the_turn` keeps it for the test,
  so taking it again self-deadlocks: the suite sits at 1% CPU printing nothing. Pipe
  `cargo test` to a file under a `timeout`; stuck test threads are named in
  `/proc/<pid>/task/*/comm`.
- **A dropped listener is not dead in a suite that forks.** Another test's fork holds the
  descriptor until exec, so a real refusal comes back as a timeout. Hand the function the
  error instead. A test with a wall-clock budget needs room for a load of 35.
- **A cat pane prints every line twice.** The host tests run `cat` in every pane
  (`TD_HOST_SHELL=/bin/cat`, `host_with_cat_pane()`), so a typed line comes back as the
  pseudoterminal's echo and again as cat's print; under load the two land in different reader
  cycles. Wait for the second copy (`text.matches(line).count() >= 2`, or rows 0 and 1) before
  the next step. Reproduce a flake under load before theorising: a dozen `yes > /dev/null`
  beside eight runs of the prebuilt test binary printed the real assertion in minutes.
- **Two tested halves, one untested join.** When one tested function's output is another's
  input in production, assert the pair: a restart is `dedupe_resumes` then `plan_attach`, and
  only the pair showed panes coming back with the wrong work in them. Assert the verb, not
  only the result (each leaf is bound, respawned or a duplicate), and run the cycle twice
  asserting the second pass is a no-op, because drift is the shape of this bug class.
- **Unique by construction, not by luck.** A temp-file name derived from a surface id collided
  when two writers updated one id; a nanosecond timestamp still lost three writes of sixteen.
  `drop_surface` names its part file with a process-local `AtomicU64` counter beside the pid.
  A race only shows when the suite runs concurrently: if concurrency is reachable in
  production, the test has to be concurrent.

## Reading a red run

- **A loaded machine fails a different timing test each run.** At load averages of 40 to
  70 the full suite fails one or two deadline or PTY-timing tests, a different one each
  run, in code nobody touched. Before calling a red run a regression, check `uptime`,
  confirm with `git diff --stat <base> -- <area>` that the change did not touch it, rerun
  each failure alone three times, and file only the one that fails alone. Say in the
  report that the suite ran under load.
- **A test that fails only in the follower reads its environment.** The wave follower runs
  under systemd with `WAYLAND_DISPLAY` and `DISPLAY`; a pane on an old session host has
  neither. A paste test once read Parker's real clipboard through `wl-paste` there. When a
  gate fails and a local run passes, diff the two environments, then run one binary under
  both. Never clear Parker's clipboard to pass a gate. A loop that counts passes must
  require `test result: ok. 1 passed` and pick the binary with `--list`.
- **A scheduled workflow is read from its log, not its colour.** GitHub runs main's copy of a
  schedule, and a name written into it goes stale in silence: the nightly AppImage was green
  for four weeks on a branch nobody was working on (#1605). Look a branch up (`git ls-remote`,
  newest `dev/*`), and when checking on a schedule read which commit it built.
- **`cargo test` stops at the first failing target.** A known flake in the unit suite hides
  every integration target after it. Gates run `--no-fail-fast` (`scripts/land.sh`'s merged
  suite does; `scripts/lib/merged-suite.test.sh` pins it) and print every target's
  `test result` line. Re-run a failure alone before calling it flaky.

## Tests that touch the real machine

- **A test of the real account home runs in a bubblewrap sandbox.** The uninstall engine
  calls agent CLIs, systemd and the desktop only when `HOME` is the passwd home, so a
  fixture home never proves the whole removal, and the development machine must never
  lose TD. `scripts/tests/uninstall-e2e-sandbox.sh` binds a scratch directory over `$HOME`
  and the runtime dir under `bwrap --unshare-pid --unshare-net --unshare-ipc --ro-bind / /`;
  passwd still agrees it is the account home. Probe the isolation before running anything
  destructive in it. In CI a user made for the job does the same, with `env -i`.
- **A third instance is the safe rig for multi-instance changes.** Never cut over one of
  Parker's running instances. `TD_SESSION=<throwaway> TD_MCP=1 TD_MCP_WRITE=1 TD_MCP_SCRIPTED=1 nohup <binary> &`
  (without `TD_MCP_SCRIPTED=1` the `mcp` policy verbs and `adopt` below are refused). As
  written this opens a real window on Parker's live desktop: do it only when he has asked
  for the seat, or start it through `agent-gui` so it lands on an unseen workspace. Then
  poll for `$XDG_RUNTIME_DIR/terminal-delight/ctl-<pid>.sock`, open the surface with
  `ctl --pid <pid> mcp on`, `mcp writes on`, `mcp expose all`, and run code inside a real
  pane with `ctl --pid <pid> adopt '{"cwd":"/tmp","run":"bash /tmp/probe.sh"}'`. Socket
  files are never unlinked, so they prove nothing about liveness. A probe's `$$` is a child
  of the pane shell. Tear down the window and `serve --session <throwaway>`.
- **A test that drives a UI verb must aim at nothing.** An unpinned `ctl` resolves its target
  by walking the process tree for an enclosing window, so `cargo test` run from inside a pane
  typed "half a sentence" into Parker's live composer for an afternoon; clearing `DISPLAY`
  and `TD_SESSION` is not isolation, and CI (no window open) can never see it. Pin `--pid` to
  `u32::MAX` in the shared helper and assert the failure names that pid
  (`a_scripted_verb_never_reaches_a_window_a_person_is_using` in
  `app/tests/workbench_surface.rs`).
- **A sandboxed harness sandboxes every shell TD opens.** Pointing `XDG_*` at a sandbox hands
  every spawned shell a home where mise has never trusted the config, so the shell blocks on a
  trust prompt and mise aborts with a core dump when the window is killed.
  `scripts/td-host-lab.mjs` and `scripts/td-survival-test.sh` pin the four `MISE_*_DIR`
  variables from the outer environment before sandboxing; a new harness does the same.

## Fakes and fixtures

- **A fake of a per-frame caller must stop when the real one stops.** A stand-in that keeps
  calling a reconciler repairs the very bug the test exists to catch (a reader that
  forgot to take its document back passed because the fake overlay asked again). Give the
  fake a `close()` that tears it down when the real caller would stop, assert after it,
  and mutate the cleanup to prove the test sees it.
- **A surviving mutation can indict the rule.** Before writing the test that kills a
  survivor, count the rule's case in real data (a script over real transcripts, not one
  grep): if it never fires, or fires on the wrong thing, the rule goes. For any parser of
  agent transcripts, run that census before the first commit; tidy fixtures miss the
  shapes real files hold (task notifications, command output, queued prompts as blocks).
- **A tidy fixture is a blind fixture.** Sequential zero-padded ids are the one shape where
  sort-by-name and sort-by-time agree, so an ordering test built on them passes against a
  broken sort. Build fixtures where the natural-looking key and the real key disagree. Real
  ids here are hashes or agent-chosen slugs. For agent-output features, print with
  `claude_rows()` in `app/src/pane/behaviour.rs`: every Claude Code row starts two columns
  in.
- **A wrap-around primitive must refuse landing on itself.** A "next sibling, wrapping, `None`
  when exhausted" function returns `Some(current)` on a one-element list unless it checks
  (`tree::sibling_landing`). Test at length 1, and thread a caller's policy into the pure
  primitive as a parameter rather than duplicating a guard at each call site, where it
  cannot be unit-tested.
- **A refusal test must reach the guard it names.** A permission-refusal test can pass because
  its payload was malformed (wrong enum casing, a wrong field name). Prove the input
  otherwise reaches the operation: keep a baseline, one guard removed, and exact-byte
  restoration as controls; a compile error is an invalid mutation, not a kill. The
  portable checks live in `scripts/security/`.
- **Seed the demo with the shape that broke.** `surfacefeed::demo_surfaces()` is what
  `TD_WORKBENCH_DEMO=1` puts on the bench, the one screen anybody opens to look at surfaces.
  Seeded the happy-path way (the one spelling the parser accepted, two-word table cells) it
  hid two defects for weeks. When a defect reaches Parker through a surface the demo
  covers, fix the fixture in the same sitting to the shape that broke;
  `the_demos_artifact_is_shaped_like_the_ones_that_broke` keeps it from drifting back.
- **A press test does not prove the draw.** A test that presses where a control should be can pass
  on a build that never draws it: per-frame state (hit zones, measured boxes) can be full when the
  press runs and empty when the paint ran. Make the overlay report what it painted (the notes
  layer's report counts the buttons and boxes drawn) and assert that count, then put the bug back
  and watch the count assertion fail.
- **Keep the first implementation as an oracle.** The agent vitals were built twice
  (`scripts/td-agent-vitals.mjs`, then `app/src/vitals.rs`), and `scripts/td-vitals-oracle.sh`
  diffs the two over real transcripts. It found six divergences no unit test could, because
  each implementation was consistent with itself (seconds against milliseconds, `app/src/`
  against `app/src`, and so on). When porting or rewriting a metric, diff old against new on
  real inputs and insist on exact agreement: a tolerance is where a one-point regression hides.

## Running the suite

- **Run the full suite and release builds in a capped scope.** On 2026-11-09 the box froze
  during an uncapped full `cargo test` beside about fifteen awake agents (cause unproven; it
  was the heaviest thing running). Run it as
  `systemd-run --user --scope --quiet -p MemoryMax=8G -p MemorySwapMax=0 -p CPUWeight=20 -- nice -n 10 cargo test --locked --no-fail-fast -j 4 -- --test-threads=4`
  (10G for `--release` builds): a transient scope inside `app.slice`, never a cap on
  `app.slice` itself. The gates CI runs (fmt, clippy with `-D warnings`, the suite) are in
  CONTRIBUTING.md; `cargo test` alone is not the gate.
- **The deps folder holds the app beside the tests.** `target/debug/deps/terminal_delight-*`
  holds the app binary as well as the unit-test binary; "the newest one" picked the app. Take
  the test binary's path from cargo's own `Running unittests src/main.rs (…)` line, or from
  `cargo test --no-run --message-format=json` (`.profile.test == true`, as `td-lab.yml`
  does), and confirm with `<bin> --list | tail -1` before looping it.
- **`/tmp` has a per-user quota.** It is a 16 GB tmpfs mounted `usrquota`, shared by every
  agent session, and the session scratchpad lives under it. `os error 122`, `EDQUOT`, or a log
  that ends mid-word is the quota, not the code: check `df -h /tmp`, rerun with
  `TMPDIR=~/.cache/<task>-tmp`, and keep binaries, lab output and recordings under `~/.cache`
  (stage release binaries in a folder of your own there). Never delete other sessions' `/tmp`
  directories to make room.
- **A pure module tests in a second.** `app/src/tree.rs` has no `use` statements, so
  `rustc --test --edition 2021 tree.rs` runs its tests standalone in about a second, against
  minutes for cargo's cold build. That makes mutation-testing a rule there cheap. Check a
  module for imports (`grep -n '^use ' <file>`) before assuming it needs cargo.
- **A red gate names its target.** When clippy goes red, read which target the error names
  (`bin "terminal-delight" test` is the test target) and check the same line on the base
  before assuming your change caused it. A gate run stricter than CI needs provenance before
  it blocks a ship.
- **Gate on the tool's exit code, not a grep.** `cargo clippy … | grep error; echo OK` committed a
  clippy failure: grep succeeds when it finds the error, and echo always prints. Capture each
  tool's status (`cargo fmt --check; F=$?` and so on), print the verdicts, and commit only
  when all are zero. Never pipe a gate into `grep`, `tail` or `head` before deciding.
- **Keep a test `TMPDIR` short.** The host integration tests open sockets under `TMPDIR`, and a
  long path passes the 108-byte socket-path limit.
