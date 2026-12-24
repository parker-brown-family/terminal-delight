# Plan: Agent Model Identity

**Difficulty 5/10.** Combined plan approved on 2026-10-20; Parker authorized every slice with “GO!” and “approave all”.

## What It Is For

Parker sees `GPT` where he needs to distinguish Sol, Astra, Luna and Terra. Versions move with the agent installation and its available catalog. Terminal Delight should identify the model a session actually reports and offer the choices its agent exposes.

## What Was Verified

On 2026-10-20, the installed Codex CLI was 0.162.1 and Claude Code was 2.1.296. Both answered metadata requests without an inference prompt.

- `app/src/vitals.rs::model_name` reduces `gpt-5.6-sol` to `GPT`; its test explicitly expects that loss.
- `app/src/launcher.rs::Harness::models` offers only `gpt-5-codex` and `gpt-5` for Codex, and only three Claude aliases.
- `app/src/workbench.rs::CURRENT_VERSION` says Sonnet 5 and Haiku 4.5. The installed Claude initialization response resolves their aliases to Sonnet 5.5 and Haiku 5.5. The existing alias-table follow-up is now reproducible: https://github.com/parker-brown-family/terminal-delight/issues/716.
- Codex `initialize` followed by `model/list` returned seven visible models: `gpt-6.1-sol`, `gpt-6-astra`, `gpt-6-sol`, `gpt-6-luna`, `gpt-5.6-sol`, `gpt-5.6-terra`, `gpt-5.6-luna`. It returned no next page. Sol 6.1 was the catalog default; the configured user default is a separate fact.
- Codex reports model-specific efforts. Sol 6.1 and Astra 6 include `ultra`; Luna 6 ends at `max`. The current harness-wide list ends at `xhigh`.
- Claude's streaming-input initialization response contains `models`, with `value`, `resolvedModel`, `displayName` and optional effort capabilities. It returned thirteen entries, including defaults, aliases and older explicit versions. Absence of an effort capability on an entry remains unknown unless another field explicitly rules it out.

These are available-catalog observations, not successful-inference or entitlement tests. The probe filtered out account data and did not print credentials.

## The Shape

Add one small `app/src/model_catalog.rs` module for owned catalog values, source identity, discovery state and model naming. Keep subprocess discovery outside the GPUI render path. Reuse the existing background-task and notification patterns.

```rust
struct ModelOption {
    launch_id: String,
    display_name: String,
    resolved_id: Option<String>,
    efforts: Option<Vec<String>>,
    default_effort: Option<String>,
    is_default: Option<bool>,
}

enum CatalogState {
    Loading,
    Ready(Catalog),
    Unavailable { reason: String },
}
```

These are proposed contracts, not implementation. `Catalog` carries its source executable identity, version when available, scope and observation time. A present empty capability list differs from an absent one. Effort words stay strings so a new upstream level does not require a Terminal Delight release.

Use Codex's `model/list` and Claude's metadata-only initialization through the executables the launcher would run, respecting cwd, profile wrappers and config roots. Follow Codex pagination and visibility. Bound subprocess lifetime and output, terminate discovery children, and never start a conversation to discover models. Do not add a JavaScript SDK dependency just to read the installed CLI's metadata.

Keep the initial cache in memory, shared by the three consumers. Refresh when opening a selector after expiry or a source change, and expose retry. Proposed expiry: 60 seconds, a policy choice rather than a measured requirement. Scope the key to the resolved executable and wrapper fingerprint, cwd/profile/config identity; never put tokens or account details into the cache or log. A live pane on an older executable must not inherit a newer installation's catalog as verified; discover against its executable when possible, otherwise disable unverified switching while keeping its observed model visible.

## What The Person Sees

- Cards and closed dials show `SOL 6.1`, `ASTRA 6`, `LUNA 6`, `TERRA 5.6`, `OPUS 5.5` or the other observed family and version. Version comes from the session's raw ID, never the currently installed default.
- Open menus preserve all offered versions and the CLI's ordering. Labels may be compact, but command arguments use the exact `launch_id`. Model details retain the full ID and catalog source.
- Launcher, saved defaults and live dial use the same catalog snapshot. Selection is by ID, never a row index that can move during refresh. A click uses the displayed snapshot, so a background refresh cannot send a different row.
- Offer `Agent default` explicitly; it omits model and effort overrides. A missing saved choice stays missing. A saved ID absent from the current catalog remains visible as unavailable until the user chooses another; it is never silently replaced by the first row.
- A requested live model and a confirmed running model remain distinct until the transcript reports the change. Switching between two versions of Sol must not be treated as already complete merely because both are Sol.
- A bare Claude alias may show the catalog's resolved version as a catalog reading. A running session's transcript overrides that reading. An unresolved alias displays the alias with `version unknown`.
- Other or local agents keep their observed full model ID when Terminal Delight cannot parse a family. Missing discovery says `Models unavailable`, offers retry and preserves launch with agent defaults. A later adapter can supply the same contract; this change does not invent another agent launcher.

## Files And Checks

`vitals.rs` and `workbench.rs` share naming logic rather than maintaining two family parsers. `launcher.rs` accepts owned model IDs and model-specific effort words. `launchpref.rs` resolves stored IDs against a supplied catalog. `main.rs` and `pane/bench.rs` consume the same discovery state and immutable option snapshots. Inspect the existing vitals oracle before deciding whether its output needs any adjustment; do not change its arithmetic.

Add regression cases that fail the current behavior: distinct Codex families; multiple versions of the same family; a pinned old session after a CLI update; unfamiliar IDs; an alias with no resolution; a changed catalog order during a click; removed saved models; missing and empty efforts; Codex pagination; subprocess timeout, malformed output and missing binaries. Verify metadata-only discovery starts no inference turn. Run the focused Rust tests, the project's applicable test gate, formatting and compilation, then inspect cards and selectors at a narrow pane width. Keep evidence of the metadata response separate from proof that a live model switch succeeded.

## Least Confident Decisions

1. Show family and version on the compact card. This provides the distinction Parker requested; the narrow-window check must establish whether the existing chip needs more room.
2. Use the CLI metadata protocols directly. Both work on the installed versions; older releases must fail visibly and preserve agent-default launch.
3. Disable unverified live choices when the running executable cannot be matched to discovery. This avoids treating a newly installed catalog as proof about an older process.

## Slices

1. Correct observed labels end to end, with regression tests and no guessed alias versions.
2. Feed the launcher, saved defaults and live dials from Codex and Claude discovery; support exact IDs and model-specific effort options.
3. Exercise refresh, failure and session-version boundaries; produce the tested change and its human-readable review page.

## Sibling Repair Boundary

Parker requested review of the Codex launch repair before proceeding. The review page is `reports/2026-10-20-launch-repair-assessment.html`. Its draft pull request is https://github.com/parker-brown-family/terminal-delight/pull/1044, checked out in `/home/parker/Work/td-codex-launch-repair`.

Reuse its model-default omission and shell-quoted desktop-variable forwarding. A launcher-default choice must be a typed action separate from an executable model ID: the existing live dial would otherwise send `/model configured`. Cover saved defaults and live dials together; the draft's full CI currently fails two preference tests despite all 28 launcher tests passing. Keep one review path for the overlapping launcher work rather than publishing a competing repair.

The persistent-host environment and session-restoration gap has its own existing issue, https://github.com/parker-brown-family/terminal-delight/issues/1043. Retain that boundary; this model-identity task must not silently broaden into a host-protocol replacement.
