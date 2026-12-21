# start_team can start an agent as a fork of a saved conversation

Issue 1529 (start_team cannot start an agent as a fork of a prepared session, so every agent buys its opening again).

**Grade 4/10:** one optional field on a verb that writes a command line, so the line is a security surface; cheap to undo; the risk that hides is the saving not showing up in a real pane. That buys one gate. The gates are the agent's to decide (Parker, 2026-12-14); this one was decided by the agent on 2026-12-21.

## Product

An orchestrator that has prepared a conversation (read the repository, the plan, the house rules) can start a team member that begins with all of it, instead of a cold agent that reads it all again. Measured result: the member's first turn reads the parent from the cache and writes a few hundred to a thousand tokens, where a cold start writes several thousand to tens of thousands. Nothing a person looks at changes: the member is an ordinary pane in the team's tab.

## Architecture

The path is the one every member already takes: the `start_team` schema (`app/src/mcp.rs`) → `team::parse` (`app/src/team.rs`) → `team_request` (`app/src/team_view.rs`) → `launcher::Recipe::command_line` (`app/src/launcher.rs`) → the line typed into the new pane. One field rides it: `fork`, a Claude conversation id, becoming `--resume <id> --fork-session` on the Claude line.

Security surface: the id lands on a command line after `--resume`, whose value is optional, and names a file. Only the 36-character session id form passes (`team::session_id_ok`). The check the wake path uses, `session::safe_resume_id`, lets a leading dash through, so it was not reused. Codex and local agents refuse the field.

Judgement surface: none. Which conversation to fork is the coordinator's choice, as its prompt and model already are.

## Program design

- `launcher::Recipe::fork: Option<String>`; Claude only, flags before `--model`.
- `team::Member::fork`, parsed from the agent's `fork`; `team::session_id_ok`; `team::forks_saved(spec, claude_home)` refuses a fork whose transcript is not saved, non-empty, in any folder under `$CLAUDE_CONFIG_DIR/projects` (else `~/.claude/projects`). It does not guess the folder from the project path: Claude forks a conversation had in another folder, and shortens the folder name of a long path.
- `team_view::member_recipe` builds a member's recipe, so the join from field to line is tested.
- Tests: `a_claude_agent_can_start_as_a_fork_of_a_conversation`, `only_a_session_id_can_be_forked`, `a_fork_needs_its_conversation_saved_in_some_project_folder` (team); `a_fork_resumes_its_conversation_as_a_new_one_and_the_prompt_follows` (launcher); `a_member_asked_to_fork_is_started_as_the_fork`, `a_fork_of_a_conversation_not_saved_here_is_refused_before_anything_starts` (team_view).

Least sure of: (1) whether a model that differs from the parent's is common enough to say more than the schema does; (2) a fork of a conversation still mid-turn, such as the coordinator forking itself while it calls `start_team`. Claude resumes what is written so far; not measured.

## Slices

One slice: the field end to end, with its refusal.

## Tracer round, 2026-12-21

Claude Code 2.1.347, Haiku, interactive sessions in a hidden pseudoterminal, no hooks or MCP servers (`--setting-sources project --strict-mcp-config`), the same appended system prompt throughout:

| Turn | Read from cache | Written to cache |
|---|---|---|
| Parent: first prompt carrying `team.rs` (27 KB) | 24,255 | 42,001 |
| Fork of the parent (`--resume <id> --fork-session`) | 66,255 | 1,338 |
| Cold start, same flags, short prompt (control) | 48,287 | 8,469 |

An earlier pair against a one-line parent showed a fork with a different appended system prompt still read 56,769 and wrote 1,042, against 565 with the same one: a briefing that differs costs its own few hundred tokens, not the cache. So Claude forks an interactive session into a pane, and the issue's invalidation does not hold. What was not measured: a forked agent working to a finished task, against a cold one doing the same.

## Decided by the agent

| Decision | Chosen | Passed over | Undo |
|---|---|---|---|
| Where the field lives | per agent, `fork` | one per team | rename the key |
| Id check | strict session id | `safe_resume_id` (lets `--flag` through) | none needed |
| Missing conversation | refused before anything is queued | let the pane fail | drop `forks_saved` |
| Where the transcript is looked for | every project folder under Claude's config folder | the team's folder only (first build) | Codex review round, confirmed by a fork across folders |
| Briefing on a fork | kept, as every member gets it | dropped to match a parent started by hand | the tracer shows it costs only its own tokens |

## Second opinion, 2026-12-21

One round from Codex (`gpt-6.1-sol`, read-only, handed the diff). It found no way for `fork` to reach the shell or the argument list beyond one id. Its findings, as handled:

1. The first build refused a conversation had in another folder. Checked: a print-mode fork started in folder B from a parent had in folder A answered with 20,454 tokens read from cache and 207 written. Fixed by looking in every project folder.
2. The check read `~/.claude` where the launched Claude might read `$CLAUDE_CONFIG_DIR`. Fixed: the window resolves it the same way the skills bridge does.
3. A long project path is filed under a shortened folder name the old guess could not make. Fixed by the same search.
4. A transcript holding no conversation (corrupt, metadata only) passes the check. Not fixed: the check stops the common mistake, a wrong or unused id; a damaged transcript fails in the pane as Claude reports it.
