# Steer prompts: a coordinator's order reaches a worker mid-turn

Issue 1515, "prompt_agent refuses a busy pane, so an urgent order can wait 20 to 50 minutes; a pinned note does not reach the agent".

## Product (decided by the agent, 2026-12-21)

Parker, 2026-11-19, on the REACH handoff: *"agent to be abel to steeer - coordinator can prompt while a worker is working"*. So the done-when is steering: a coordinator's prompt reaches a worker mid-turn, surfaced at its next tool call the way a person typing into a busy Claude pane steers it. A queue behind the turn is the lesser fallback.

Measure: a steer sent to a working worker is pasted and entered on the next look, not after the turn ends (which took 20 to 50 minutes in the REACH run).

## Architecture

All of it is in `app/src/prompt.rs`, the prompt book's timing and rules, plus the wiring that carries one flag from `prompt_agent` to the book (`mcp.rs` → `PromptRequest` → `Workspace::prompt_request` → `NewPrompt` → `Sent`).

- `prompt_agent` takes `steer: true`. Without it nothing changes.
- A steer is typed while the worker is **working** as well as at rest. Claude Code takes a message typed during a turn and hands it to the model at its next tool call (its transcript records it as a `queued_command` attachment). Codex does the same with a message entered mid-turn.
- Every other rule of typing holds unchanged: never while a person typed in the last minute, never over a picker, a permission prompt, a dialog, an error or a screen nobody can read, only into a prompt that asked for bracketed paste, Enter only on proof the paste showed, Enter once.
- A steer is admitted beside the sender's own open prompt to that worker (that prompt is usually the turn being steered). One untyped steer per sender and worker; a second is `prompt_busy`.
- A steer does not wait behind the worker's queue while a turn is running, but it never shares the keyboard: no prompt is pasted while another prompt to the same worker sits pasted and not yet entered. Behind the head and with the worker at rest or asleep, it waits its place (review finding: otherwise its turn's answer could be read as the head's reply).
- The pasted header gains a line saying it arrived mid-turn, so the worker weighs it in the work it is doing.
- The reply reader learns Claude Code's `queued_command` attachment as the prompt's own turn, so `prompt_status` can hand back the worker's reply.
- Far-machine prompts do not take `steer` (refused by name): the far path is another machine's book.

Judgement surface: whether an order is urgent enough to interrupt is the sender's call, made per prompt.

## Program design

- `NewPrompt.steer`, `Sent.steer`, `PromptRequest.steer`: `bool`.
- `prompt::STEER_NOTE`: the header's second line.
- `PromptBook::send`: the busy rule above. `PromptBook::tick`: the head of each worker's queue as before, plus one steer per worker per look; nothing in `Waiting` is looked at while another prompt to that worker is in `Typing`. `step`: a steer may paste at `Working`; `Working` is not a reason to hold Enter for a steer.
- `is_user_turn`: `attachment` / `queued_command`.

Tests (prompt.rs): a steer goes paste, Enter, working, finished into a working worker; a steer is never typed over a person, a picker, a dialog, an error or a prompt without bracketed paste; a plain prompt still waits for rest; the busy rule; a steer overtakes a waiting queue but never shares the keyboard; a queued-command attachment anchors the reply. mcp.rs: `steer` reaches the request, and a far target refuses it.

## Slices

1. The book: send, tick, step, reply reader, with their tests.
2. The wire: `prompt_agent` schema and parsing, `PromptRequest`, the header line, docs (`docs/mcp.md`, `docs/agents/agents-in-panes.md`).

## Left out, on purpose

- **The queue fallback** (one prompt per sender waiting behind the turn, replaceable before delivery). Parker named steering as the done-when and queueing as the lesser fallback; another sender's prompts already queue. It can follow as its own change.
- **Pinned notes reaching the agent.** A note stays a mark on the glass; steering is the way an order reaches a busy agent now.
- **Interrupting the turn (Escape).** Steering surfaces the order at the next tool call without throwing away work in progress.
