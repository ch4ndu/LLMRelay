# AgentPane code and documentation audit

Date: 2026-12-21. Audited commit: `429a90b` on `master`. No code was changed.

The audit found one privacy leak, two workflow bugs that block tasks, three
terminal display bugs, and many out-of-date button names in the docs.

**Coverage gap:** `coordinator.rs`, `operations.rs` and nearly all the Swift
screens were read closely. About a third of `store.rs` and half of `trip.rs` and
`workflow.rs` had only automated checks, so bugs could remain there. See
[Coverage](#coverage).

## Main issues

### 1. Sanitized diagnostics export leaks task access details

- **Where:** `src/export.rs:245`, `sanitize_state`
- **Problem:** the export removes a list of known-bad fields. `task_access` is not
  on the list, so its folder, checks and agents are exported. Any new field leaks
  by default.
- **Evidence:** unit test in a separate clone.
- **Suggested fix:** use an allow-list of fields that may be exported.

### 2. Dependent tasks can fail to start

- **Where:** `src/scheduler.rs:1740`
- **Problem:** the SQL updates `evidence_json`, but the column is
  `verification_json` (`migrations/001_initial.sql:42-53`). The error is
  `dependency integration became stale: no such column: evidence_json`.
- **When:** the earlier task's accepted result is already in the base branch, but
  its integration was not recorded by hand.
- **Evidence:** reproduced end to end.
- **Workaround:** use Record integration before starting the dependent task.
- **Suggested fix:** use the correct column name, as the manual path does
  (`src/workflow.rs:3259`).

### 3. One failed Main folder check stalls every task

- **Where:** `src/operations.rs:846-869` and `7404`; similar exits near `7275`,
  `7495`, `7545` and `7561`
- **Problem:** if the verification session exits before a complete turn, each
  coordinator tick errors before reaching other work, until the deadline of about
  5 minutes (`src/workflow.rs:16119`).
- **Evidence:** the stall was reproduced. That Pause and Cancel on other tasks are
  also delayed comes from reading the code.
- **Workaround:** pause or cancel the task being verified.
- **Suggested fix:** contain the error to that task, as `subject_failure` does
  elsewhere. `single_agent_step` at `src/coordinator.rs:5885` also lacks it.

### 4. Watch terminal text can jump to the top-left

- **Where:** `macos/TerminalScreen.swift:207-265`
- **Problem:** `ESC[>1u` and `ESC[<u` (keyboard protocol) are misread as "restore
  cursor". `ESC[>4;2m` and colon-separated colour and style codes also reset or
  lose formatting.
- **Evidence:** ran the screen code alone. Not observed with a live agent.
- **Suggested fix:** ignore sequences with a `>`, `<` or `=` prefix, and parse
  colon-separated parameters.

### 5. Wide characters misalign in Watch

- **Where:** `macos/TerminalScreen.swift:143`
- **Problem:** the app never sets a UTF-8 locale, so `wcwidth` fails for Chinese,
  Japanese and Korean text, emoji and accents. Every character counts as one column.
- **Evidence:** small AppKit test program.
- **Suggested fix:** set a UTF-8 `LC_CTYPE` at launch, or use a built-in width table.

## Smaller issues

### Confirmed by a test

- Recorded output shows a blank line after every Windows-style line ending
  (`macos/History.swift`, `RecordedDecoder`).
- Projects under `/tmp` or `/var` can report "The saved project no longer matches…"
  after being added (`macos/Projects.swift:314`). The path mismatch was confirmed,
  but the screen was not run. Normal `/Users` paths are unaffected.

### Found by reading

- **Lessons:** recall silently skips lessons after 100 ms, with only a log line
  (`src/ledger.rs:1057`). This probably explains the flaky test below.
- **Resume eligible:** one invalid session fails the whole batch
  (`src/operations.rs`, about line 1844).
- **Rework:** the policy-failure path makes three separate database updates, so a
  crash could leave them half done (`src/operations.rs:5826`).
- **Setup errors:** several commands probably show a raw "Query returned no rows"
  (`src/trip.rs`, about lines 4437, 4866, 8005, 8113 and 8601).
- **Setup folders:** a failed start may leave an orphan folder (`src/trip.rs`,
  about line 3341).

### Build and release

- `scripts/verify.sh` never runs `scripts/test_provider_compatibility.py`.
- Rust 1.86.0 is required but not pinned with `rust-toolchain.toml`.
- `scripts/package.sh:133` ships all docs, including ones that contain a personal
  home folder path.
- There is no LICENSE file, and THIRD_PARTY_NOTICES says licence texts are still
  needed.

## Check results

| Check | Result |
| --- | --- |
| Formatting | Passed |
| Rust library tests | 487 passed, 12 ignored |
| Contract tests | 372 passed, **1 failed** |
| Runtime tests | 3 passed |
| Swift type check | Passed, no warnings |
| Python tests | 10 passed |
| Clippy | Passed, about 334 warning lines |
| SQL statements | 3,288 of 3,415 valid; 125 built at run time not checked; 1 real failure (issue 2) |
| App-to-service commands | None missing |
| Dependency vulnerabilities | **Not checked**; `cargo-audit` is not installed |

The failing test is
`trip_lesson_binds_only_the_reviewed_freeze_even_after_same_byte_repair`. It passed
3 out of 3 times when run alone.

## Documentation

### Missing

- System requirements: macOS 12+, Git, and that builds only support the
  architecture they were built on.
- How to open the app the first time, since it is not notarized.
- Full uninstall, including data and backups.
- The limit of 4,096 events per conversation.
- About 38 `agentpane` commands; roughly 30 also have no help text.

### Wrong or outdated

- **Old dashboard:** `CODING_STANDARDS.md` and `AGENTS.md:11` still give rules for
  the removed TypeScript dashboard. `NEXT_MILESTONE_PLAN.md` mixes current and
  dashboard-era plans.
- **Provider versions:** outdated in `PROJECT_SETUP.md:442` and `SECURITY.md`.
- **Broken links:** `RESEARCH_AND_PLAN.md:615`, `:617` and
  `MULTI_WORKFLOW_FEASIBILITY.md:121`.
- **Local-only files:** `ENGINEERING_WORKFLOW.md:47` relies on files that are not in
  the repository.
- **Wrong product name:** `.agents/skills/workflow-audit/SKILL.md` says "LLMRelay".
- **Not linked from anywhere:** `AGENT_WORKSPACE_PLAN`, `MILESTONE_6_PLAN`,
  `MILESTONE_8A_PLAN` and `V1_CODE_AUDIT_2026-09-26`.

### Button names that changed

| Docs say | App says | Where |
| --- | --- | --- |
| Save copy… | Save project copy… | README:87, WORKFLOWS:226, PROJECT_SETUP:382, LEDGER_DELIVERY:138 |
| Side question | Ask separately | README:82, OPERATIONS:439 |
| Evidence by requirement | Checks by requirement… | README:83, WORKFLOWS:328 |
| Lesson delivery history | Lesson delivery for this task | README:95, WORKFLOWS:807, LEDGER_DELIVERY:72 |
| Release provider hold | Lift AgentPane hold… | WORKFLOWS:449, OPERATIONS:1259 |
| Allow future commands | Allow matching commands in future… | SECURITY:388, PROJECT_SETUP:233 |
| Allow for this run | Allow for this task run… | WORKFLOWS:205 |
| Hold new AgentPane builds and tests | Pause new builds and tests run by AgentPane | WORKFLOWS:317 |
| Customize for this task | Customize team… | WORKFLOWS:278 |
| Save and continue rework | Save notes and start a new run… | WORKFLOWS:841 |
| Open Externally | Open copy in another app | WORKFLOWS:563 |
| Verify and cancel reservation | Check workspace and cancel reservation | OPERATIONS:716, PROJECT_SETUP:671, 674 |
| Validate and relink | Review folder change… | PROJECT_SETUP:664, OPERATIONS:716 |
| Load local models | Find model suggestions | PROJECT_SETUP:140 |
| Check AGY session status | Check Antigravity status | OPERATIONS:89, PROJECT_SETUP:315 |
| Turn on automatic resume | Resume interrupted sessions automatically | OPERATIONS:477 |
| Discard unknown reservation | Clear unconfirmed connection record… | OPERATIONS:406 |
| Allow one more code review | Allow one more paid code review | OPERATIONS:713 |
| Continue with fresh dispatch | Continue with a new session | OPERATIONS:784 |
| Start fresh accounted session | Start a fresh session | OPERATIONS:880 |
| Clear learned lessons | Withdraw all lessons… | SECURITY:124, LEDGER_DELIVERY:106 |
| Stop using selection | Stop using selected lessons… | LEDGER_DELIVERY:98 |
| Use in new task | Reference in new task | LEDGER_DELIVERY:19, 54 |
| Clarify with Manager | Clarify task with Manager | LEDGER_DELIVERY:23 |
| Resume Apply / Undo | Continue applying / undoing changes | LEDGER_DELIVERY:152 |
| Keep current files and stop delivery | Stop and keep current files… | LEDGER_DELIVERY:154 |
| Check new CLI versions on this Mac | Test new tool versions on this Mac | PROVIDER_COMPATIBILITY:19 |
| Check for compatibility updates | Check for updates | PROVIDER_COMPATIBILITY:25 |
| Import signed update… | Import signed file… | PROVIDER_COMPATIBILITY:27 |

No exact match was found in the app for these:

- Service details (README:118)
- Workflow reports / Generated documents (WORKFLOWS:540)
- Verify checkpoint (OPERATIONS:449), probably now "Check saved files"
- Refresh session state / Check previous stop request (OPERATIONS:759-760),
  possibly now "Check again"
- Having trouble? (OPERATIONS:1308)
- Check previous release request (OPERATIONS:1321)

## Coverage

- **No defects found in the parts read of:** delivery of file changes, permission
  handling, the private control connection, Git handling, startup and shutdown,
  stopping processes, review and handoff logic, stuck-task detection, terminal
  attachment records and token usage totals.
- **Automated checks only:** the rest of `store.rs`, `trip.rs`, `workflow.rs` and
  `scheduler.rs`, including attachment control, inbox item building and legacy setup
  packaging.
- **Swift not fully read:** Studio, AppIcon, RequirementEvidenceView, and parts of
  TaskDocuments, ReviewDraft and `NativeClient.swift`.

## Suggested order

1. Issues 1 to 3, which affect privacy and whether tasks can run.
2. Terminal issues 4 and 5.
3. Documentation corrections and the missing sections.
4. Smaller issues, then a close read of the remaining Rust code.
