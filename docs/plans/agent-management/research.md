# Existing Seams and Constraints

- `app/src/channel.rs`: `Outbound::Say`, `say_bytes` and `Delivery` encode whole messages and paste/flat/held records. A journal entry does not acknowledge recipient consumption.
- `app/src/pane/bench.rs`: `bench_say` replaces the draft. `bench_deliver`, `bench_channel_open` and `bench_may_write` require visibility, agent mode and no dial picker. Reuse needs a separate management operation preserving draft and recipient identity.
- `docs/spec/td-agent-channel.md`: journal-before-delivery and unconfirmed consumption are explicit. Prompt/reply hooks provide evidence but do not establish correlation to management requests.
- `app/src/mcp_transport.rs`: `UiReq` supports snapshot, appearance, search and document opening, with no delivery operation.
- `app/src/mcp.rs`: tool definitions and dispatch expose no agent communication. Caller metadata is optional.
- `app/src/ctl.rs`: caller identity is asserted local routing metadata, not authenticated process identity.
- `docs/decisions/0002-an-agent-acting-for-you-is-you.md`: preserve accepted cooperative local trust. Outside-user/network callers invalidate its premise.
- `docs/plans/workbench-drives-the-agent/00-status.md`: existing approved channel work. Reuse mechanisms and explicitly review the management-specific visibility amendment.

Architecture must settle host versus window ownership, recipient generation, Claude/Codex acknowledgement, safe readiness and drafts, bounded durable queues, cancellation, replay after reconnect, retention and incremental receipt reads. These are open design questions, not implemented guarantees.

## Architecture Direction

See 02-architecture.md. Native agent connections avoid introducing management commands into the terminal stream. Keep the existing persistent host unchanged and pause the window's delivery worker while it is absent; durable receipt history survives. Adapter conformance, especially existing-process-only connection and uncertainty recovery, remains required before any recipient advertises support.

## Established Messaging and Identity Sources

Official RabbitMQ confirms/reliability/RPC/prefetch/TTL/dead-letter documentation was read for the established handoff semantics. Official SQLite atomic-commit and synchronous-setting documentation supports choosing an embedded transactional event journal. The schema and source mapping are in 03-program-design.md; no RabbitMQ service is installed or proposed under the approved architecture.

Read the existing model-identity sibling's model_catalog.rs and vitals.rs. The catalog contains available/alias-resolved choices and vitals exposes a compact model label. Neither is an audit record of the raw reported model. Program Design proposes exposing raw observations and their provenance through the existing parser, with no sibling source edited in this turn.
