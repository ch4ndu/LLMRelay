# Building LLMRelay

[Back to README](../README.md)

These instructions are for contributors and anyone building a local package. To use an already-built package, follow [the README](../README.md#start-llmrelay); Rust and Deno are not runtime requirements. Run the commands below from the repository root unless a command changes directory.

## Check a Codex candidate locally

Extract the complete, verified Codex package to a separate directory.
Keep the reviewed CLI installed while comparing versions. On macOS,
0.177.4 and 0.178.0 need both `codex-code-mode-host` and
`codex-exec-server` beside the executable. The standalone binary can
generate schemas even when it cannot start a managed turn. On an Apple
Silicon Mac with Homebrew and Python 3.9 or newer, run the following.

```sh
python3 scripts/check-codex-upgrade.py --baseline /opt/homebrew/bin/codex \
  --candidate /path/to/codex-package/bin/codex --version 0.178.0
```

The script checks exact versions, reports changed fields in app-server
schemas, replays protocol events and tests local read and write permissions.
It uses the baseline executable's reported version to select a qualified
structured writer contract. The order of selectors in the pack is immaterial.
It requests no model turns. Any schema change, including a description edit,
produces a nonzero exit even when the replay and policy tests pass. Review
the reported JSON paths before live qualification. Running this check leaves
the supported versions unchanged.

### Build the isolated Codex qualification host

For a new structured writer, set `QUALIFICATION_VERSION` in
`src/providers/codex.rs` to the exact CLI string under review. Leave the
released versions and both runtime packs unchanged. After building the
dashboard, prepare the host in its own output directory.

```sh
cargo build --locked --release --bin llmrelay --features codex-qualification \
  --target-dir .local/codex-qualification
```

The feature lets the bridge recognize the candidate during isolated testing.
The writer fixture requires an exact
CLI version such as `codex-cli 0.178.0` and the corresponding executable on
its private PATH. Its provisional contract cannot activate a project. The
separate Explorer fixture accepts the full version in
`LLMRELAY_CODEX_TRIP_PAIR_VERSION`. Both live fixtures use model quota.

When promoting a reviewed release, add its exact version to
`STRUCTURED_VERSIONS`, clear `QUALIFICATION_VERSION` and add separate selectors for the workflows with
reviewed evidence. Keep existing selector IDs and contract IDs stable.
Changing an existing contract requires fresh project proof. A new sibling
selector leaves that proof intact.

## Requirements and verification

Requirements:

- macOS with Git.
- Rust and Cargo 1.86.0.
- Deno 2.9.5.
- Python 3 for the installed-workflow validator exercised by the contract suite.
- Xcode Command Line Tools with Swift and the macOS SDK for the native workspace.
- Installed and authenticated Codex and/or Claude Code CLIs for the profiles you choose. Setup validates those selected profiles; an unrelated second CLI is not a requirement.

Clone or copy this repository, then fetch the exact locked dependencies and verify the integrated source:

```sh
cargo fetch --locked
cd frontend
deno install --frozen
cd ..
./scripts/verify.sh
```

`scripts/verify.sh` compiles the locked Rust application, runs the Rust causal cases, type-checks and tests the dashboard, and builds the frontend assets. On macOS it also builds the release executables and runs `scripts/build-macos-menu.sh` to compile the AppKit controller, native service client and all SwiftUI pages for macOS 12 or later. Keep its explicit Swift source list in sync when adding a page. It checks the foreground app metadata, executable identities and bundled CLI, then records the exact source, build configuration and artifact hashes in `.local/native-menu/verification.json`.

The macOS verification step requires a logged-in desktop session with access
to launchd. Before writing the receipt it runs `python3 scripts/check-macos-startup.py`
with the release service. It registers a temporary service for a unique
`.local/` instance, checks the workspace across restarts and replacement,
simulates temporary folder cleanup and a failed launch, and uninstalls the
test service. It leaves the default instance and start at login unchanged.
On failure, the script reports the retained test path and instance-specific
commands. To check a packaged copy, pass the path to its `Contents/MacOS/llmrelay`.

`build.rs` registers the complete Vite output in the executable. The server serves only those registered paths with fixed MIME types, loopback origin checks, and a restrictive content-security policy. Verification does not launch a provider, change global provider configuration, install a login service, open the workspace or request notification permission.

To create a local ZIP after verification:

```sh
./scripts/package.sh --verified-receipt
```

This reuses verification only when the current inputs and produced artifacts
still match its receipt. `./scripts/package.sh` without an argument runs
verification first. There is no unchecked packaging mode. Clear custom Cargo
target directories and compiler wrappers before verification. The receipt is
bound to `frontend/package.json` as well as the source, lockfiles and toolchain.
Both `AGENTICJIRA_FRONTEND_DIST` and `AGENTICJIRA_ALLOW_FOUNDATION` must be unset
for normal distribution verification and receipt reuse; those recovery overrides
cannot produce a normal package receipt. The archive is
written beneath `.local/dist`; an older distribution without a matching ownership
record is retained and must be moved aside explicitly before packaging.
The publisher builds and hashes a replacement ZIP before replacing the previous one. If publication is interrupted, rerun the same command. It checks the staged files, published files, and ownership receipt before finishing the interrupted publication. If any have been edited, it stops and preserves them for inspection.
Packaging does not install, sign, notarize, publish, or upload it. See
[THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) before distributing a package
outside this machine.

To run the package built in this checkout, without installing it or adding anything to PATH:

```sh
.local/dist/llmrelay-0.1.0-macos/bin/llmrelay serve --port 0
```

To use the ZIP elsewhere, extract the `llmrelay-0.1.0-macos` folder and run its primary `bin/llmrelay` executable from Terminal. The legacy `bin/agenticjira` executable remains included for existing invocations. The dashboard is embedded in each executable; Rust and Deno are needed only to build from source. The runtime still needs Git and the installed, authenticated provider CLIs described below. Keeping the extracted folder in a location you choose is sufficient. Adding its `bin` directory to PATH is optional; no login service is registered.

## Frontend development

The dashboard source is in `frontend/src`. From `frontend/`, the existing tasks are:

```sh
deno task typecheck
deno task test
deno task build
```

The DOM suite runs without launching provider sessions. `deno task build` produces `frontend/dist`; the Rust build embeds those assets, so rebuild the executable after changing the dashboard. `deno task dev` starts Vite for frontend development, but it is not a replacement for the authenticated Rust service or its session controls.

## Isolated browser smoke checks

`scripts/browser_smoke.py` drives a dedicated cmux browser against the real local
service. It requires Python 3 and a running cmux with browser automation. Start a
fresh service data directory in a cmux terminal with `serve --port 0 --no-open`,
save its output privately, and create a separate cmux browser profile. Keep the
service executable and artifacts outside any repository used for setup tests.

```sh
python3 scripts/browser_smoke.py --artifacts .local/browser-smoke login \
  --service-log .local/browser-smoke/service.log \
  --workspace workspace:TEST --profile PROFILE_ID
python3 scripts/browser_smoke.py --artifacts .local/browser-smoke run \
  --project-path /absolute/path/to/test-repository --project-name Smoke
```

Replace the workspace and profile placeholders with the dedicated test handles.
The runner focuses its selected browser pane before each operation; keep its
dedicated workspace available while the suite runs.
Login consumes that service's one-use URL without printing it. The run registers
the selected repository if needed, requires its queue to be paused, and exercises
navigation to every main page (Workspace, Tasks, Conversations, Projects, Task templates, Providers,
Project notes, History and Service details). Opening Providers starts no check. It also checks empty-title validation, unsaved draft recovery, creation, editing,
reload persistence, filtering, archive and restore. It leaves a uniquely named
backlog draft in the isolated database. JSON results, snapshots, screenshots and
browser error output are saved in the artifact directory. Reruns create another
draft. The run also opens a task's details dialog and checks Escape closes it and
returns focus, walks its Overview, Changes, Checks, Roles and Activity tabs,
switches the board between Active and Completed,
and checks that the page never scrolls sideways at 1440px, 900px and 390px
widths and at 200% text size, with Approvals reachable from the top bar. At
390px it checks that task details open full screen and close with the same
icon-only close button. The
draft's description is hostile Markdown, and the run checks that its heading,
table and task list render while the raw HTML image and the `javascript:` link
stay inert, and that Tab and Shift+Tab never leave the open dialog.
The layout checks use the browser's current native appearance and record which
appearance was exercised. The runner does not exercise the other appearance or
browser page zoom and lists both as untested. The 200% check enlarges root
text, not browser zoom. The suite also checks the role edit controls in the task's
**Roles** tab at 407px and 193px widths, using a draft override without
launching an agent. Screenshots are saved per appearance, page and width.
`smoke-results.json` lists paths the run cannot create without live agents,
including pending approvals, recovery and output control. Separate DOM and Rust
test evidence does not establish that those paths were exercised in the browser;
the suite never simulates them by editing the service database.

Before `run`, optionally use `observer --workspace workspace:TEST --profile
PROFILE_ID` with the same artifact directory and browser profile. The suite then
also asserts that creation, editing, archive and restore reach the second browser
without a reload. After restarting the service, `relogin --service-log PATH`
reauthenticates the recorded browser using the new one-use link.

The suite does not launch providers or install workflow files. Exercise native
TRIP onboarding separately through [Project setup](PROJECT_SETUP.md), using an
explicitly authorized target repository and preserving its original files.

## PTY failure regression checks

The existing `tests/runtime.rs` recursive child fixture exercises dropped Enter,
`StopFailure` without a later `Stop`, an accepted turn that never completes,
and a `permission_prompt` notification through a real managed PTY and role IPC.
Run it with `cargo test --locked --test runtime`. The fixture launches its own
test executable, not a model session. It checks exact input bytes, accepted hook
identity, unchanged launch inventories, attention routing and owned-process cleanup.
These host-boundary tests do not establish native provider compatibility or
Claude's handling of a bare image path. The corresponding signal boundaries are
in [Permission and provider signals](PERMISSION_SIGNAL_MATRIX.md).

The ordinary contract and managed-PTY fixtures supply a test-only Codex executable
for version inspection. It reports the contract's pinned version and refuses every
other invocation; it cannot launch a provider session. These tests exercise the
host's policy and lifecycle logic independently of the installed Codex version.
They do not qualify that installed version. Production admission and the explicitly
ignored live-provider qualification tests retain their exact-version requirements.

## Codex capacity observation checks

Run `cargo test --locked --lib codex_capacity_` for the bounded reader and its
managed-session attribution, audit and attention projection. These existing
provider/store unit fixtures exercise structured overload versus other failures,
file and turn boundaries, a FIFO with no writer, stale observations, immutable
deduplication, business-state preservation and targets beyond display windows.
They use disposable files and stored hooks; they do not launch a model session
or establish a real upstream outage.

## Pre-upgrade restore-point checks

Run `cargo test --locked --lib database::tests::` and
`cargo test --locked --lib store::interruption_tests::restorepoint_` for capacity,
publication, retention and older-schema recovery. The existing inline fixtures
use genuine schema differences for versions 31–36 and committed WAL data. They
exercise backup, upgrade, restore, authority revocation and held startup, plus
capacity, corruption, contention, manifest mismatch and interruption refusals.
An intermediate migration failure checks that earlier recovery points survive
retries and that the restore journal remains usable.

Use `cargo test --locked --test contracts m4a_` for the existing lock, snapshot,
quarantine and restore-journal contracts. These checks use disposable instances;
they do not migrate or restore the user's instance. The final Rust matrix also
includes the library, contract and runtime suites. Native provider and unchanged
frontend evidence remain separate from these storage checks.

## Package contents

The package includes `bin/llmrelay`, the compatibility executable `bin/agenticjira`,
`LLMRelay.app` with its matching bundled CLI, and documentation under
`share/llmrelay/`. The `docs/` subdirectory keeps the same relative layout as this
source tree so the README links work after extraction. Packaging also includes
the research plan and third-party notices. Native compilation and static bundle
checks do not establish installed launchd behavior, login startup, notification
delivery or cmux endpoint access; those require separate runtime acceptance.
Local packaging does not grant release or publication authority.

LLMRelay compiles provider profiles and public verification keys from
`resources/provider-compatibility/`. New launch behavior or a key change
requires a rebuild. A [signed compatibility update](PROVIDER_COMPATIBILITY.md)
can enable a reviewed CLI build for a feature the app already understands.
Fixture checks alone cannot qualify a native provider profile.

## Matched local clients

Build and distribute the CLI and embedded dashboard together. Local clients use
an exact protocol generation rather than a historical compatibility range. After
changing service binaries, reload browser tabs and use the matching package's CLI
and attachment executable. See [local protocol recovery](OPERATIONS.md#local-client-protocol-compatibility).

The explicit foundation-only build override does not include the normal dashboard.
Its fallback page's legacy health probe does not declare protocol generation 1 and
therefore reports a connection failure. Use the normal frontend build and matched
package for dashboard operation; this limitation does not indicate a failed service.

## Claude writer diagnostic

Run `python3 scripts/claude_writer.py --version 2.1.351 --preflight` to check
the exact installed Claude Code version, cmux connection, host build and
test tools. This accepts any stable X.Y.Z version and makes no model call.
It does not test sign-in or authorize a writer. Trust, paid and saved evidence
checks support 2.1.346, 2.1.347, 2.1.351 and 2.1.352. The diagnostic defaults to
2.1.346. Specify the exact version for every step, including offline checks.
If cmux puts a launcher first in PATH, pass `--candidate ~/.local/bin/claude`
for preflight, trust and paid runs. Both turns must use the same executable.

With authorization for one paid initial turn and one retained resume, run
`python3 scripts/claude_writer.py --version 2.1.351 --run-paid`. It repeats
preflight, creates a disposable repository and opens **Claude writer · trust**
in cmux. Review the repository shown there. This restricted CLI receives no
model prompt or role credential and has no tools. It waits up to 30 minutes
for interactive startup.
Declining trust or timing out stops the run before any writer submission.

After startup the helper stops Claude. The runner checks the session, worktree
and executable, then automatically launches the writer in that **same**
worktree. Each managed turn opens a separate cmux attachment and requires its
own audited SessionStart. Inspect the hooks and one-time permission prompts.
The runner sends no keystrokes and never retries. Each turn has up to ten
minutes for startup, eight minutes for work (including tool approvals), and
four minutes for cleanup. A safe final Stop without an authenticated report
ends the test.

The diagnostic reads the matching local Claude session transcript
after each turn to check the tools advertised to the model. The session ID,
worktree, version and request timestamps must match. The evidence records
the request count and tool names. Missing request records or an advertised
MCP tool block further progress even if the writer never called that tool.

For a standalone rehearsal, run
`python3 scripts/claude_writer.py --version 2.1.351 --test-trust`.
This only runs preparation in a separate disposable repository.
It cannot start a writer or carry trust over to another run.

After the first turn, the test prints the deadline for manager review.
Follow the current `operator-<epoch>.json` disposition contract within 120
seconds. Resume requires an independently inspected first turn. Keep the
private files under the printed `.local/claude-writer-*/` directory.

For read-only diagnosis, run
`python3 scripts/claude_writer.py --version 2.1.351 --check <path-to-writer-evidence.json>`.
It cross-checks each turn's startup hook, launch profile, policy binding and
tool inventory. It also compares identities across turns and matches the
final report to the resumed invocation and epoch.
These consistency checks cannot authenticate an edited evidence file.

The runner saves `result.json` and then
`completion.json` beside the `native/` directory, including the Rust test
exit code. The ignored Rust test deliberately fails while independent
checks are outstanding. The paid command returns a nonzero exit code on
test failure, even when the offline checks find the pair ready for review.
The best result, `pending_independent_review`, still
requires review of actual tool outcomes, model identity and native trust.
Neither command enables a profile or queues an app task.

## Structured conversation qualification

The conversation adapter has separate exact release bindings for `codex-cli 0.167.0` and `codex-cli 0.170.0`. The 0.170.0 release admits `gpt-6.1-sol` at medium effort on macOS under the experimental `qualified_split_evidence_v1` contract. Both versions require current project admission. Host tests do not establish native permission enforcement.

The ignored `providers::native_qualification::app_server_conversation` case reuses the existing disposable fixture. Run it only with explicit task authorization, a selected supported model/effort, compatible existing authentication, a source-matched LLMRelay executable and a fresh absolute disposable directory. Build the production executable and precompile the library test with `cargo test --locked --lib --no-run --message-format=json` before starting the timed run. Resolve the exact library-test executable from Cargo artifact output:

```sh
LLMRELAY_NATIVE_QUALIFICATION_DIR=<new-absolute-directory> \
LLMRELAY_NATIVE_QUALIFICATION_EXECUTABLE=<source-matched-absolute-executable> \
LLMRELAY_NATIVE_QUALIFICATION_PROVIDER=codex \
LLMRELAY_NATIVE_QUALIFICATION_MODEL=<selected-model> \
LLMRELAY_NATIVE_QUALIFICATION_EFFORT=<selected-effort> \
LLMRELAY_NATIVE_QUALIFICATION_EXACT_VERSION='<exact unqualified candidate version>' \
LLMRELAY_NATIVE_QUALIFICATION_HELPER_PYTHON=<canonical-absolute-python3> \
<precompiled-library-test> providers::native_qualification::app_server_conversation --ignored --exact --nocapture --test-threads=1
```

Each separately authorized run allows three fresh conversations, seven model-generating submissions, one resume and three standalone diagnostic commands, with thirty minutes overall and ten minutes per conversation. Acquisition is capped at twenty-five minutes, with three minutes reserved for cleanup and two for setup/output. Charges precede dispatch; rejected or ambiguous delivery is not refunded. There are no automatic retries. Keep cumulative prior charges in the manager receipt; the fixture’s historical baseline accounting does not authorize another run. The helper opens disposable files without reading, writing or truncating them and connects only to an owned numeric-loopback listener. Matching host positive controls and correlated syscall permission errors are required. Standalone commands have separate lifetime ownership; an absent server group does not prove diagnostic termination. Pending diagnostics, incomplete cleanup or missing terminal interruption evidence fail qualification. Cleanup history preserves earlier errors. Forced idle-process loss and same-instance reconstruction establish only that bounded recovery path. Saved evidence remains unqualified with the residual unaccepted until independent review; only the distinctly labeled split-evidence release gate may then be considered. See the security guide for its unobserved model-tool enforcement limitation.
