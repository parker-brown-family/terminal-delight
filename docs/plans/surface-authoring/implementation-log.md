# Surface authoring implementation

Parker approved all three asks on 2026-10-20: complete the existing vocabulary, make the catalogue and native proof part of authoring, and ship the skill after a second file-only look works. His note was “Basically concur all”; he also warned that the sibling had done substantial work and the refactor must account for it.

## Baseline and coordination

The sibling's OPS implementation adds cut corners, bars, pip gauges, heading/data fonts, a grid, chevrons and focus hatch. The source branch incorporates that implementation rather than recreating it. The confirmed sibling pane received a note that the approved refactor is building on OPS in `td-surface-authoring`. The bound TD connector later closed; the local control socket delivered the note. A send is not an acknowledgement.

The first two source checks passed before the later document/menu adoption. The first complete suite passed 2,557 tests across seven targets, with ten ignored. Later native-driven corrections still require another check. Builds are serial, capped at two jobs and run at low CPU and I/O priority after the machine's cleanup agent reported pressure. No normal TD window or session host is restarted by this work.

## Changes in progress

- Optical font fitting is specified independently of material. Caveat retains its legacy fallback; Chalk states it explicitly. The existing type ramp remains the source of reading sizes.
- Choices, actions, captions, meters, scrubbers and frame treatment dispatch through the skin. Stateless palette/switch controls live under `skin/parts.rs`; application renderers no longer import the paper backend or ask its material predicate.
- Terminal glass/stock and note decoration/Contrast stock are explicit policies, with defaults preserving existing files.
- Existing stock grain, roughness, lift and marker opacity are bounded data. The grain atlas remains shared. An explicit button-colour recipe is honoured; Chalk expresses its previous resolved colour through the palette's lighter foreground/background role.
- Document backends receive UI skin separately from authored-content theme. Notes controls, reading rails, video transport, PDF counters and floating frames use native chrome policy; authored content remains its own renderer's responsibility.
- `app/skin-surfaces.json` contains the original 46 families and 18 child entries. The binary exports JSON and Markdown from that source. It records routing rather than a coverage percentage, and native receipts remain separate.
- The native atlas runner is exported by the binary, so its version travels with the vocabulary and catalogue. Its default backend uses a private hidden Hyprland window; a visible private-window fallback accepts an explicit capture argv. The runner records actual build identity and leaves visual verdict/state review absent.
- The public skill is staged in the isolated `td-skin-skill` worktree. It has not been activated or shipped. The native second-look proof remains a prerequisite.

## Checks still required

Complete the Rust checks and native dark/pale, narrow, actual-grade, warp, zero/unavailable and content-boundary reviews. Use the resulting captures to correct geometry and record only the states actually inspected. Exercise valid/invalid reload, persistence and restore in an isolated session. Then publish the skill and update the review page with the implementation evidence. No current entry in this log establishes zero overhead or full native certification.

## Native checks changed the implementation

The capture runner initially treated a control command's enqueue acknowledgement as an applied MCP exposure policy. It now polls the UI's status mirror (`enabled=on writes=on expose=all`) before issuing tools. This is a readiness check, not a fixed sleep.

The first successfully captured Subscriptions scene failed visual review. The agent wall behind it kept registering its narrower backdrop mask, so the wider foreground panel was blurred and cut off at both sides. The wall now yields both frost and focus-tube registration while Subscriptions is in front. Both failed captures and their failed verdicts are retained under the private native evidence root. A new binary is being built for the corrected comparison.
