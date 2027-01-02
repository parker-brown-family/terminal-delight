---
name: verify-restart
description: "Check that a Terminal Delight session coming back (a new session host, a new window, a crash of either at any step) starts no agent twice, gives no tab another tab's terminal, and wakes no sleeping agent: a TLA+ model and random orders against the real host and window. Use before and after changing plan_attach, plan_restore, AttachCtx::start, take_pane, build_node or wake_sleeper_as in app/src/main.rs, persist_layout in app/src/host.rs, or Store in app/src/agentrest_io.rs."
---

# Verify a restart

**The promises.**

1. An agent runs at most once.
2. A tab shows the terminal that was started for it, and no other tab's sleep.
3. The session file never gives a tab another tab's conversation.
4. A sleeping agent is started by a person and by nothing else.
5. A restart ends no terminal but one the person closed.

**The harm if one breaks.** Two processes write one conversation. What a person types for one project goes to an agent in another. Every sleeping agent starts at once, and each costs money and memory.

**Why it is hard.** A session host numbers its terminals from 1, and a new host starts again from 1. Two files name terminals by number: the session file (which tab shows which) and the sleeps. So after a host restart, until both files are written again, every number in them means a terminal that is gone, and may be the number of somebody else's.

**The rule that answers it.** Each file says which host's numbers it holds (`host`, `hostctl::run_of`: the boot, the process and when it started). A number is believed only by the host it came from. Failing that, a terminal is found by its conversation. A host marks every layout a window gives it, and says so in its greeting (`marks`), so a file with no mark is read as another host's.

## Run it

```bash
verify/check.sh verify/restart/Restart.tla
verify/check.sh verify/restart/Restart.tla verify/restart/Restart-older.cfg
verify/check.sh verify/restart/Restart.tla verify/restart/Restart-before.cfg
```
```bash
cd app && cargo test --locked --bin terminal-delight verify_restart
TD_RESTART_SEEDS=1000..1060 cargo test --locked --bin terminal-delight any_order_of_restarts
```

The first is the code as it is (`Fixed = TRUE`) and every rule holds: 744,017 states with one lost or refused answer in a session, and 2,714,920 with `Faults = 2`. The second adds files an older build wrote, with no mark, and no lost answers; every rule holds. The third is the code before 2027-01-02 and must read `breaks (finding)` for all five. Results read as in `verify/check.sh`.

The tests (`app/src/verify_restart.rs`) are the real code: a host in a process of its own, which is killed; windows drawn without a display; real sockets, files and shells; and a stand-in `claude` that records each start. Each order runs in its own process with its own home, config and runtime folders, so no session of yours is looked at. The suite runs twelve named cases and three random orders. `TD_RESTART_SEEDS` runs more, at about five seconds an order.

## What it found (2027-01-02)

In the model, the code before broke every rule, the first within three steps. The issues had three of the ways:

- **Two tabs bound to each other's terminals** (issue 1697). The host restarts, a window restores the tabs and dies before it writes them, and the next window believes the old numbers.
- **An agent started twice** (issue 1696). The host starts it and the answer is lost, or its screen cannot be had, and the window starts it again in a terminal of its own.
- **Sleeping agents all started** (issue 1698). A window with no host never read the sleeps.

These were new:

- **The session file itself was swapped.** The host writes what its terminals are running into the file on a clock. Until a window saved, that file was the last host's, and the readings went in by number.
- **A closed tab's number could end another tab's terminal.** The list of closed terminals outlived the host that numbered them.
- **A second key woke an agent twice**, when the answer to the first was lost.
- **Sleeps looked up in the wrong numbering**, after a crash between the two files.

And three came from the real code, where the model could not see them:

- **An agent caught as it ends was saved without its conversation**, in two ways. Its process has a name for a moment after its command line is gone, and that was read as "names no conversation", so the file said `claude --continue`, which resumes the newest one in the folder. And the command line was read in two parts, 32 bytes and then the rest, so a process that ended between them left a line cut inside the id. The random orders hit this twice, the second time after the first way was closed.
- **An agent woken in a window with no host was forgotten** if the window died before the next save, because the save straight after the key came before the agent was up.
- **A pane taken again lost its sleep**, and the next key went to its shell.

A review of the first version of the fix found two more, and the test written for the second found a third:

- **The first host restart after an update could still swap tabs**, because files with no mark were believed.
- **A host that went silent held a reopening window for about 20 seconds a tab.** It is now waited for once.
- **A silent host was read as a dead one**, and every tab waiting for it was dropped (`explain_endings`). This was in the code before.

## Coverage

| Model action | Code |
|---|---|
| `OpenOnHost`, `Plan`, `ByNumber`, `ByWork` | `main.rs` `plan_attach`, `plan_restore`; `hostctl::same_run` |
| `SleepOf` | `agentrest_io.rs` `Store::sleep_of`, and `alike` in `plan_restore` |
| `Buried` | `main.rs` `still_closed` |
| `Build`, an answer lost or refused | `AttachCtx::start` (`Unmade::NotStarted`, `Unmade::Unknown`), `make_pane_hosted_or_local` |
| `Build`, a screen that cannot be had | `take_pane` |
| `OpenAlone` | `build_node`, `make_pane_for_own_sleeper` |
| `WriteRest` | `refile`, `Store::refiled` |
| `OlderFiles` | `HostLink::numbered_by`, and the unmarked store in `build_attached` |
| `WriteLayout`, `Checkpoint` | `host.rs` `persist_layout`, `takes_readings` |
| `Wake`, `WakeAlone` | `wake_sleeper_as`, `waking_already` |

**Sync commit:** the commit that last changed this skill (`git log -1 --format=%h -- verify/restart/SKILL.md`). Run `git diff <that commit> -- app/src/main.rs app/src/host.rs app/src/hostctl.rs app/src/agentrest_io.rs` first. If a function above changed, check its row, update the model, then move the commit.

**Left out of the model:** a file with no mark under a host that does not mark either, where a number is believed unless the two conversations differ (`another_hosts_pane_numbers_bind_nothing`); an older build that died between writing its two files; a host that is silent and not gone, which only the named cases cover; plain shells found again by their folder (`untouched_shell`), which only saves a spare tab; two windows on one session; splits inside a tab; Codex. **Left out of the random orders:** two faults at once, and a host that dies while a window is still building its tabs.

## It can fail

Each fix was taken out of the real code, and the tests named here failed:

| Taken out | Caught by |
|---|---|
| A number is believed only by its own host | `a_host_restart_gives_no_tab_another_tabs_terminal`, and the random restores in `verify_sleep.rs` |
| The host fills in only its own layout | the same named case, and `a_checkpoint_writes_no_reading_into_another_hosts_layout` |
| Closed numbers count only on their own host | `another_hosts_pane_numbers_bind_nothing` only. Binding by conversation leaves nothing for a whole session to lose here, so `a_tab_closed_before_a_host_restart_ends_no_terminal_after_it` passes without it |
| A lost answer is not a no | `an_agent_whose_start_was_answered_late_is_not_started_again` |
| Silence is not a no | `an_agent_the_host_will_not_speak_of_is_not_started_again` |
| A refused screen does not start the agent again | `a_running_agent_whose_pane_is_attached_late_is_not_started_again` |
| A key asks the host first | `a_second_key_after_a_lost_answer_wakes_nothing_twice` |
| A window with no host reads the sleeps | `a_window_with_no_host_leaves_sleeping_agents_asleep`, and two random orders of eight |
| A woken agent's line is kept until it is up | the same named case |
| A pane taken again keeps its sleep | `a_sleeping_agents_pane_taken_again_is_still_asleep`, and three random orders of eight |
| An unused shell is found again | `a_host_restart_gives_no_tab_another_tabs_terminal` |
| Another host's sleep records are dropped | the random restores in `verify_sleep.rs` |
| A file with no mark is another host's | `a_host_restart_over_an_older_builds_files_swaps_nothing` |
| A sleep record with no mark is numbered as its layout is | the same named case |
| A silent host is waited for once | `a_silent_host_holds_a_reopening_window_once` |
| A silent host is not a dead one | the same named case, and `a_silent_host_that_is_gone_keeps_no_tabs` |

An agent is kept from starting twice by three guards: the host's own answer, the host's list, and a look for a process with the conversation open. The third hides a fault in the first two unless the agent is slow to say that it is up, so in those cases the stand-in stays quiet for forty seconds.

The model's rules were broken with `verify/mutate.sh`, each with a config that holds only that rule:

| Broken in the model | Rule | Result |
|---|---|---|
| Numbers of any host believed (`ByNumber`) | `OwnTerminal` | BREAKS |
| Closed numbers of any host (`Buried`) | `NothingKilled` | BREAKS |
| No host: the sleeps are not read (`OpenAlone`) | `StaysAsleep` | BREAKS |
| A key asks nothing first (`Wake`) | `AtMostOnce` | BREAKS |
| A lost answer is a no (`Build`) | `AtMostOnce` | BREAKS |
| A refused screen starts it again (`Build`) | `AtMostOnce` | BREAKS |
| The host fills any layout (`Checkpoint`) | `FileNamesItsOwn` | BREAKS |
| Sleeps looked up in another numbering (`SleepOf`) | `StaysAsleep` | holds |
| The same | `OwnTerminal` | BREAKS |

## What this does not prove

A model is not the code. The table above is argued by reading, and the random orders are a sample: a race that needs one exact moment can be missed by any number of them.
