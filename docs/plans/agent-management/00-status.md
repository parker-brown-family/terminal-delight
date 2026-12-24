# Status: Managing agents through Terminal Delight MCP

**Difficulty: 8/10** — a communication contract orchestrators will rely on; wrong-target delivery and ambiguous retries can cause work after a caller reports success. Raised from 5 after Parker clarified the management role.
**Turned out to be:** pending.

- Gate 1 — Product: APPROVED 2026-10-20 through both concur stamps. Parker clarified: existing agent processes only; never launch a new agent.
- Gate 2 — Architecture: APPROVED 2026-10-20 through both concur stamps; existing native connections and window-owned durable scheduling.
- Gate 3 — Program Design: APPROVED 2026-10-20; Parker: “COncur all - keep rolling”.
- Gate 4 — Vertical Slices: execution checklist written from the approved design; proceeding under “Concur all - keep rolling”.

## User intent

“Think hard as this will be HOW an orchestrator / managing agent talks and manages other agetns...”

The trigger: prompt the Claude agent in the task 1 tab to create one Markdown file with one short Lorem ipsum paragraph. A sticky note did not satisfy it.

## Established evidence

A fresh MCP connection returned 17 tools and no prompt-delivery verb. The existing channel journals messages but gates delivery on pane visibility. Its record does not confirm recipient consumption. The accepted local trust decision permits agents acting for Parker to act as him.

## Brief Verification

Chromium at 390px and 968px: no horizontal overflow; all five figures and both decision questions are annotatable; no external resources. The narrative gate classified the page as a journey, cold-reader opening 0.75 and heading continuity 0.89. It flagged the transition into recipient binding; the figure caption was revised to lead into retry behavior. These are brief checks, not implementation tests.

## Resume

Product, Architecture and Program Design approved. Execute 04-slices.md under Parker’s instruction to keep rolling; implementation checkout is /home/parker/Work/td-agent-management. The selected proposal uses native recipient connections and a window-owned durable journal; it does not upgrade the host, type into a PTY, or launch any agent. Implementation begins in the isolated checkout; keep this status current. Preserve unrelated working-tree changes. Existing workbench-channel approvals remain settled; management needs an explicit amendment to its visibility requirement.

## Product Approval

Both product questions received CONCUR. Parker: “This does NOT mean starting a new agent... this means an agent process already runing in another TERMINAL DELIGHT tab / pane / process.” New turns in the existing conversation are permitted; new agent processes, forks, automatic resume and replacement launches are outside this feature.

## Architecture Review Evidence

- Opened existing host, identity, tenancy, channel and MCP boundaries; inspected installed Codex/Claude help and native protocol surfaces.
- Codex CLI 0.162.1, running daemon 0.163.0. Generated schemas from the running daemon binary expose queue add/list/delete/start with client message identity. Native deduplication remains unproven.
- Claude 2.1.296 peer handling exposes correlated held/denied/expired/delivered/refused/dropped outcomes. Authentication and TD sender registration remain conformance questions.
- Two read-only Codex direct/proxy attempts did not complete initialization. No agent was started and no message sent. Resolve the connect-only route in the adapter conformance work; do not infer that help text is a delivery proof.
- Architecture brief: Chromium 968px and a true 390px iframe viewport both show no page overflow. Six of six figures and two of two decision questions accept notes. All three detail-dialog references resolve, with no external resources.
- Revised narrative gate: cold-reader opening 0.37 to 0.81, heading story 0.89, arc argument. Replaced the remaining task-label heading after that run. These are document checks, not adapter tests.

## Architecture Approval and Program-Design Steering

Parker concurred with both architecture questions. He accepts experimental risk and requests good record keeping, particularly the relationship between agents, their models, versions and processes. He points to RabbitMQ and similar services as established sources for handoff, acknowledgement and management semantics. Preserve the approved architecture; apply those patterns rather than introducing an unapproved broker service.

## Program-Design Review

Program Design records continuing conversation identity, exact process run, immutable model/version observations and per-attempt adapter/native/TD evidence. Relationships derive from request parent/cause links rather than permanent agent ownership. It maps RabbitMQ confirms, consumer acknowledgements, correlation, credit, retries, expiry and inspection dispositions to the approved local design.

The append-only journal is proposed as an embedded SQLite event store with a transactional outbox. Local read-only inspection verified SQLite 3.53.4 and headers, cached rusqlite 0.37.0, and existing locked SHA-256/UUID dependencies. SQLite is a new direct crate dependency, not a broker daemon. No implementation dependency or source files were changed.

The review page has six figures. Chromium at 968px and a true 390px iframe viewport: no horizontal overflow; six of six figures and two of two decisions annotatable; all three modal references resolve; no external assets. Visual capture inspected. Narrative gate: journey, opening comprehension 0.81, heading story 0.59. These are document checks; the 21 planned checks and native delivery have not run.

## Implementation handoff — 2026-10-20

The implementation is committed in the isolated `/home/parker/Work/td-agent-management` checkout, branch `feat/agent-management`, and is in draft RC.2 review: https://github.com/parker-brown-family/terminal-delight/pull/1069. Product, Architecture and Program Design are approved; do not restart those gates. The canonical implementation status, technical contract and conformance exports are in that branch.

Both terminal-core workspace suites passed, including 28 new management-core tests and four new MCP checks. Two existing-process Claude tasks completed, including public MCP result and separate manager verification. Unproven Codex pane binding and stale runtime routing remain explicitly unsupported. Default installation and release tags were not changed.

Human review page: `/home/parker/Work/td-agent-management/reports/2026-10-20-agent-management-implementation.html`.

## Updated release target — 2026-10-20

Parker wants local experimental use and integration through the next development branch after 0.4.0 wraps. The feature is now proposed for 0.5.0, superseding the earlier RC.2 framing. Draft PR 1069 and the canonical feature-checkout status carry this target. No next-development branch exists remotely yet; retarget when established. No current-release manifest or default-installation change was made.

## November 20 Target and Development Branch

The branch `dev/0.5.0` is now published with the dated release plan at `/home/parker/Work/td-dev-0.5.0/docs/plans/release-0.5.0/00-status.md`. It targets Friday, November 20, 2026, with a November 13 candidate and the existing seven-day hold. Agent-to-agent communication hardening is the release focus. PR 1069 now targets that branch and remains draft; its feature code has not been merged into the development baseline. Milestone: https://github.com/parker-brown-family/terminal-delight/milestone/2. Qualification work: https://github.com/parker-brown-family/terminal-delight/issues/1071.
