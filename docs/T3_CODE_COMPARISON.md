# T3 Code and LLMRelay

Source review, December 17, 2026. The links refer to upstream `main` and can
change. These are proposals. No upstream code was imported or run.

Both apps manage local coding agents, worktrees, approvals and recovery.
[T3 Code](https://github.com/pingdotgg/t3code) organizes work around threads
that multiple clients can control. Its [server](https://github.com/pingdotgg/t3code/blob/main/docs/internals/01_architecture.md)
owns provider processes, Git and checkpoints. Its optional
[workflows](https://github.com/pingdotgg/t3code/blob/main/docs/user/workflows.md)
add scripted steps, approvals and triggers. LLMRelay's [workflows](../README.md#choose-how-you-want-to-work)
tie the decision to a ticket, a specific saved result and its checks. TRIP
also separates planning, implementation and independent review.

## Codex updates before installing

The installed Homebrew CLI reported `0.177.4` on December 17. [Homebrew](https://formulae.brew.sh/cask/codex)
listed `0.178.0`. These two apps would treat an upgrade differently.

- **T3 Code** uses a [version table](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/provider/model-manifest.json#L1-L23)
  specific to the T3 release. In the December 12 manifest, T3 versions
  `>=0.0.44` rate stable Codex versions `>=0.156.0` supported and recommend
  `>=0.159.0`. Both CLIs fall in that range. The [status probe](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/provider/CodexProvider.ts#L743-L781)
  reads the running app server's identity and account before optional discovery.
  The [adapter](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/orchestration-v2/Adapters/CodexAdapter.ts#L2408-L2438)
  enables features by version and refuses known-broken runtimes. The
  [compatibility resolver](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/provider/providerCompatibility.ts#L119-L150)
  can rate the available update separately from the installed version.
- **LLMRelay** has separate exact [Single agent](../resources/provider-compatibility/single-agent-codex.json)
  and [TRIP](../resources/provider-compatibility/codex.json) entries. Its
  [structured adapter](../src/providers/codex/structured_writer.rs) also checks
  the version during startup. Both paths support `0.177.4` in the qualified
  isolated profile. Neither admits `0.178.0`. Running a paid project probe
  cannot add a missing release entry. [Project checks](SECURITY.md) are separate.

### Proposed upgrade check

1. **Before updating**, compare a proposed version with the installed one
   and both local compatibility tables. Show affected projects and roles in
   [Providers](../macos/Providers.swift). This needs no login, installation
   or model call. A range can guide the user without granting write access.
2. **For maintainers**, centralize the reviewed version and derive the expected
   handshake from it. Allow only a test harness to target a candidate binary.
   Compare the [app-server schema](https://developers.openai.com/codex/app-server/)
   used by the bridge, replay short test sequences, then run the existing
   [no-model preflights](../src/providers/codex/structured_writer/tests.rs)
   for read-only and writer policies. Stop on failure before paying for a turn.
3. **For a new executable**, keep live qualification for the affected
   contracts, independent review and matching project proofs. Preserve valid
   unrelated proofs. A matching protocol alone cannot establish filesystem
   isolation or retained-session behavior. The [0.178.0 notes](https://github.com/openai/codex/releases/tag/rust-v0.178.0)
   specifically mention protected workspace metadata on macOS. Exercise that
   boundary, fresh and resumed permissions, and cleanup before admitting it.

## Review changes and request rework

Keep the [native diff window](MILESTONES.md#native-change-review-in-a-separate-window)
as the first deliverable. T3's [diff panel](https://github.com/pingdotgg/t3code/blob/main/apps/web/src/components/DiffPanel.tsx)
and [review controls](https://github.com/pingdotgg/t3code/blob/main/docs/user/diffs.md)
suggest three useful additions.

1. **Find in changes.** Search across files, reveal folded matches and move
   between them with Return and Shift-Return. Say which files were skipped.
   Offer a colorblind-friendly palette and keep the + and − markers.
2. **Collect line comments.** Select a range on either side, add a note, and
   preview all notes together. Record the attempt, snapshot, candidate hash,
   file, side and original line numbers. Layout and whitespace filters must
   never change the target. If the candidate changes, flag the draft for
   review and prevent sending it against the replacement.
3. **Send one request.** Format the file references and notes into the
   existing [review form](../macos/Decisions.swift). Respect the feedback
   size limit and let the user edit before choosing **Request changes**
   (Single agent) or **Request rework** (TRIP). Keep acceptance separate.
   Avoid copying source text into feedback by default.

The [comment model](https://github.com/pingdotgg/t3code/blob/main/apps/web/src/reviewCommentContext.ts)
and [tests](https://github.com/pingdotgg/t3code/blob/main/apps/web/src/reviewCommentContext.test.ts)
are useful references for mixed-side selections and quoted filenames. T3's
renderer uses [@pierre/diffs](https://diffs.com/docs), a JavaScript library.
Using it on macOS would require a web view and a bridge for selections and
file data. Prefer a native viewer backed by read-only Rust comparisons.

T3 captures turn checkpoints in hidden Git refs. Keep LLMRelay's
[saved baselines](../src/review.rs) and [manifests](../src/snapshot.rs).
A live working tree can change after submission. The [state response](../src/workflow.rs)
also caps inventory previews at 100 entries. Follow T3's
[payload testing](https://github.com/pingdotgg/t3code/blob/main/docs/internals/16_performance-regressions.md)
by checking that ordinary refreshes fetch no diff bodies, file 101 remains
reachable and a late file response cannot overwrite a newer selection.

## Other pieces worth adapting

| Priority | Upstream reference | LLMRelay change |
| --- | --- | --- |
| Small usability fix | [Usage limits](https://github.com/pingdotgg/t3code/blob/main/packages/provider-core/src/server/usageLimits.ts) | [AGY inspection](../src/providers/agy.rs) collapses failed usage reads into an empty list. In [Providers](../macos/Providers.swift) separate unsupported, failed, and exhausted states. Show local check and reset times and offer a retry. Never reuse stale quota after an account change. |
| Provider switching | [Handoff selection](https://github.com/pingdotgg/t3code/blob/main/packages/provider-core/src/server/handoffBudget.ts) and [delivery](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/orchestration-v2/ContextHandoffDelivery.ts) | After **Verify checkpoint** in [Sessions](../macos/Sessions.swift), prefill an editable summary from the goal, authorized report, outstanding checks and next action. Show omissions. Retain eligibility, explicit confirmation and uncertain-delivery handling. |
| CLI upgrade testing | [Codex scenarios](https://github.com/pingdotgg/t3code/blob/main/apps/server/scripts/record-codex-app-server-replay-fixture.ts) and [Claude scenarios](https://github.com/pingdotgg/t3code/blob/main/apps/server/scripts/record-claude-agent-sdk-replay-fixture.ts) | Extend [existing tests](../src/providers/codex/structured_writer/tests.rs) with short synthetic sequences for an approval, interruption during a tool call and resume. Catch decoder regressions offline before spending quota. Live checks still establish actual permissions, isolation and compatibility. |

## Reuse boundaries

- T3's [Rust resource monitor](https://github.com/pingdotgg/t3code/blob/main/native/resource-monitor/src/main.rs)
  is a concrete source candidate for bounded history. [Diagnostics](../macos/Diagnostics.swift)
  already shows CPU and memory with process identity checks. Defer a new
  helper process and its dependencies until historical trends are needed.
- Keep sign-in with the user's CLI. T3's [Antigravity setup](https://github.com/pingdotgg/t3code/blob/main/docs/user/providers-antigravity.md)
  manages a separate installation and login. Its adapter does not establish
  compatibility with [LLMRelay's role permissions](../src/providers/agy_launch.rs).
- Keep [scheduled drafts](WORKFLOWS.md) and explicit queueing. Importing a
  script runner or remote control service would change who can start work.
- T3's [MIT license](https://github.com/pingdotgg/t3code/blob/main/LICENSE)
  permits source reuse with its notice requirements. Before copying code,
  pin the revision, review dependency licenses and include applicable notices
  in [third-party notices](../THIRD_PARTY_NOTICES.md). Keep LLMRelay's own
  branding under T3's [trademark policy](https://github.com/pingdotgg/t3code/blob/main/TRADEMARK.md).
