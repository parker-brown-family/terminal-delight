# Host handover: the design, and the first slice

Issue 388, "A session host cannot be replaced without ending every terminal it
holds", invariant I6 in `00-status.md`. `01-plan.md` argues for the mechanism.
This page settles what that plan left open, then names the slices. The gates were
handed to the agent (Parker, 2026-12-14), so each decision below is the agent's,
dated 2026-12-21, with what was passed over and how to undo it.

**Grade 8/10**, the same as `00-status.md`. This is a lifecycle invariant. Done
wrong, it loses live conversations, and nobody finds out until a handover is
tried on a real session. Undoing a shipped handover protocol means supporting
it, so the build is in slices that each prove one property.

## What happens, end to end

```
old host (running)                               new host (new build)
 1. receives `hand-over {binary}` from a tool
 2. makes a socketpair, starts the new binary
    as its child with one end on fd 3 ------------>  3. says hello: proto, build
 4. pauses every pane's reader at a turn
    boundary (reader keeps its Term)
 5. sends a manifest, every master fd and
    pidfd, the listening socket and the lock ---->  6. STAGES each pane: checks
                                                       tcgetsid(master) == pid and
                                                       the pidfd, holds the fds.
                                                       Reads nothing, writes
                                                       nothing, accepts nothing.
                                           <------  7. acks: every pane staged
 8. commits: ends its paused readers for good,
    sends each core's state ------------------->    9. rebuilds each Term, starts
                                                       its readers, accepts on the
                                                       listening socket
                                           <------ 10. acks: active
11. drops its fds, exits. The kernel keeps
    each terminal open through the new copies.
 Windows see the control connection drop and reconnect to the same path,
 where the new host is already accepting.

 On any failure before 8 (the binary will not start, hello is wrong, a pane
 will not stage, the ack never comes): the old host kills the child, then
 resumes every reader. The child read nothing, so nothing was consumed, and
 dropping its staged terminals signals nobody. Exactly one reader is live for
 each terminal at every moment: the old one up to 8, the new one from 9.
```

## Decisions

| # | Decided | Passed over | Undo |
|---|---|---|---|
| D1 | **The old host starts the new one as its child** and talks over a socketpair. | `execve` in place (01-plan: it cannot fail safe); a separate tool starting both (a third process that can die mid-way). | Local to the trigger verb. |
| D2 | **The new host never becomes the shells' parent.** It watches each program through `pidfd_open`, which works for non-children. Exit status of an adopted program is **unknown** (`None`), never 0. When the old host exits, its children go to the nearest subreaper (systemd's user manager), which reaps them. | Making the new host a subreaper. The shells are its siblings, not descendants, so that does not reach them. | None needed: an unknown status is already an `Option`. |
| D3 | **A reader stops at a turn boundary** (`Msg::Release`). Every byte it read has been parsed; every byte it did not read stays in the kernel's buffer for the next reader. Nothing is lost or read twice. | Stopping mid-read: it would split a chunk between two parsers. | One message variant. |
| D4 | **Pause, stage, commit, activate.** Slice 2 splits release into *pause* (stop reading, keep `Term` and source) and *commit* (hand over, end). The new host only *stages* what it receives until the old one commits: no reads, no writes, no clients. A failure before commit kills the new host and resumes the old readers with nothing changed. Slice 1's `Release` is the commit half. (Changed after the second opinion, finding 3: activating the new readers before commit would let an abort lose what they had read.) | Releasing at once, or activating before commit: a failed handover would lose terminals or bytes. | — |
| D5 | **Adoption checks identity**: `tcgetsid(master) == pid` or it is refused. A pid from a manifest is a claim; the terminal says who leads it. | Trusting the manifest. | — |
| D6 | **The grid moves as the core's own state, not a snapshot**, as 01-plan says. Slice 3. Until then the new reader starts from an empty `Term`. A program caught mid-escape-sequence, or the screen as it stood, is not carried. That is why slice 1 is not wired to anything a person can trigger. | Re-encoding with `encode_snapshot`: it puts the handover behind the code most likely to be the thing upgraded. | — |
| D7 | **The listening socket and the host's lock move too**, as two more descriptors: the same open, locked file, so no third host can claim the session between the two. The new host skips its own claim and bind, and the old host skips its socket cleanup after commit, which would otherwise unlink the path the new host is serving. (The lock was added after the second opinion, finding 9.) | Unlink and rebind (01-plan step 4): a window reconnecting in the gap would start a second host. | — |
| D8 | **The window reconnects on a dropped host**, the same work as #369. Slice 4. | — | — |
| D9 | **Transport is `rustix::net` `sendmsg`/`recvmsg`**: a dependency already in the tree, with its `net` feature on. A message is a 4-byte length plus a JSON manifest, at most 253 descriptors and 1 MiB. A message whose descriptors were cut off (`MSG_CTRUNC`) is refused, never handed back short. | Hand-written `libc` cmsg code (unsafe, longer); a new crate. | Revert the feature flag. |

## The judgement surface

Nothing here needs taste. Each failure is mechanical and testable. The one call a
person makes is **when** to hand over, and that stays a deploy step a person
starts, never automatic.

## Slices

1. **A terminal moves between readers** (this PR). `vt::handover` (the message
   carrying descriptors), `Msg::Release` / `Notifier::release`,
   `Source::hand_over`, and `AdoptedPty`. Proven by a program that keeps its pid
   and answers through a second reader after its terminal crossed a real unix
   socket, beside a floor test where the same program dies when its reader closes
   without a handover.
2. **Host to host, in one process.** `Host::hand_over` / `Host::adopt` over a
   socketpair: the manifest (pane id, recipe, cwd, geometry, mode, note), pause
   and resume (D4), the ack, and an abort that leaves the old host whole. Tested
   with two `Host` values.
3. **The grid and the parser move** (D6). Rebuild the `Term` in the new host so
   the screen and any half-read escape sequence carry over. A grid hash alone
   cannot prove the parser moved, since a half-read sequence leaves the grid
   unchanged until the next byte (second opinion, finding 11). So the test feeds
   the same suffix (the rest of a split escape, a split UTF-8 character, the end
   of a synchronized update) to an uninterrupted core and a restored one, and
   compares the grids and events that follow.
4. **A real second process.** The `hand-over` verb, the child started on the
   socketpair (D1), the listening socket moved (D7), the old host exiting, and
   the window reconnecting (D8).
5. **The survival harness leg** the issue asks for: a different build takes
   over, pids and grid hashes are unchanged, a printing pane loses no bytes, a
   broken binary leaves the old host alive, and with handover disabled the panes
   are lost.

## Tests by name (slice 1)

- `vt::handover::tests::a_terminal_moves_to_another_reader_and_its_program_never_notices`:
  a program printing numbered lines without pause is moved mid-stream. Every
  line reaches exactly one reader, in order (1..N with no gap or repeat across
  the seam). Input sent as the release is asked for is answered exactly once.
  Same pid, the next line answered through the new reader, and the close is a
  hangup through the pidfd.
- `vt::handover::tests::a_release_nobody_takes_leaves_the_terminal_with_its_reader`:
  a reply nobody receives gives the terminal back to its reader (finding 1).
- `vt::handover::tests::an_adopted_terminal_dropped_unused_leaves_its_program_alone`:
  a staged adoption abandoned signals nobody (finding 4).
- `vt::handover::tests::without_a_handover_the_old_reader_takes_the_program_with_it`:
  the floor. Without the release, the program dies.
- `vt::handover::tests::a_terminal_is_adopted_only_for_the_process_that_leads_it`: D5.
- `vt::handover::tests::descriptors_and_their_manifest_arrive_together`,
  `two_messages_sent_back_to_back_arrive_as_two` (with and without
  descriptors, finding 8), `a_large_manifest_with_no_descriptors_arrives_whole`,
  `a_message_too_large_is_refused_before_anything_is_sent`: D9.

## Second opinion (2026-12-21)

One round, Codex `gpt-6.1-sol`, handed this page and the slice 1 diff. Eleven
findings, every one answered:

| # | Finding | Answer |
|---|---|---|
| 1 | A release whose caller stopped waiting dropped the terminal | `Notifier::release` waits with no deadline; a reply nobody receives is taken back and read again (`take_back`). Tested. |
| 2 | Input or a resize sent during release could vanish | The reader's channel goes with the release (`Released::later`). Slice 2 stops the host's producers before releasing. |
| 3 | Rollback after the new host had read | D4 now stages without reading and activates only after commit. |
| 4 | Dropping a provisional adoption killed the program | `AdoptedPty` has no destructive drop; only `close` ends a program. Tested. |
| 5 | Group signals by number could hit a reused number | Every signal from an adopted terminal goes through a pidfd. The original pidfd travels with the terminal (`Handover::pidfd`). |
| 6 | A job surviving its shell escaped the close | Jobs are gathered before the hangup and signalled through their own pidfds. |
| 7 | A failed duplicate left an empty source | The duplicate happens before anything is taken; on failure the reader keeps reading. |
| 8 | Two short messages could be read as one | `recv` reads only the length with `recvmsg`, then exactly the payload. Tested with and without descriptors. |
| 9 | The host's lock was not moved | D7 moves it with the listening socket. |
| 10 | The move was tested only at an idle moment | The test now moves a program mid-stream and checks every line arrives exactly once, in order. Forcing a partial write is not covered. |
| 11 | A grid hash cannot prove the parser moved | Slice 3's test compares what follows a common suffix. |

## Least sure of

1. That the session jobs of an adopted program are found reliably. The scan
   matches by session number, and only the leader's pidfd says that number
   still means this session. Its result is discarded if the leader went during
   the scan, which can leave a job unsignalled rather than signalling a wrong
   one.
2. That systemd's user manager is the subreaper on every install. If it is init
   instead, reaping still happens, but nothing a person can see shows it.
3. That one `SCM_RIGHTS` message is enough. With the pane cap far below 253 it
   is today; slice 2 should batch anyway.
