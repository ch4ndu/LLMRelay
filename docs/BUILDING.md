# Building AgentPane

[Back to README](../README.md)

These instructions are for contributors and anyone building a local package. To use an already-built package, follow [the README](../README.md#start-agentpane). The Mac package includes the local service. Run the commands below from the repository root unless a command changes directory.

## Requirements and verification

- macOS 12 or later with Git. Build separately on each target architecture.
- Rust and Cargo 1.86.0. `rust-toolchain.toml` requests this exact version with rustfmt. Provision it before offline work. A rustup override takes precedence, so check `rustc --version` and `cargo --version` in the checkout.
- Python 3 for the installed-workflow validator exercised by the contract suite.
- Xcode Command Line Tools with Swift and the macOS SDK for the native workspace.

Ordinary verification needs no signed-in provider. For real tasks or live
qualification, install and sign in through each selected CLI (Codex, Claude
Code or Google Antigravity). Start a task from the board and review checks
for the chosen provider, role and workspace. See [Workflows](WORKFLOWS.md).

### Day-to-day checks

For a fix, start with the failing test and the related behavior. For example,
to check the original-folder queue, use `cargo test --locked --test contracts
original_queue_`. Confirm that the intended tests actually ran.

Use `./scripts/verify.sh --quick` for a broader development check. It covers
project import, team selection, queue order, task-scoped access, review and permissions, provider
compatibility, session control, recovery, the project ledger and saved changes.
Quick and full verification both run `python3 -B scripts/test_provider_compatibility.py`. Quick verification includes the local terminal tests and type-checks Swift on macOS. It skips
release compilation, live service installation and the full Rust suite.
It cannot issue a release receipt.

### Checking the bundled TRIP policy

The 0.17.0 directory is a local snapshot. Its `source-manifest.json`
records the upstream base, local changes and exact file hashes. Keep prior
snapshots intact. Compare the policy in
`skills/trip-explorer-workflow/assets/progression-policy.json` under that
directory with the upstream template, the AgentPane workflow definition
and new task allowances. Run `cargo test --locked --test contracts progression`
for the decision paths and check the number of matching tests.
A global skill update leaves the bundled files unchanged.

### Lesson timing

The full script runs `trip_lesson_binds_only_the_reviewed_freeze_even_after_same_byte_repair`
once by itself, then runs the remaining tests. This case rebuilds missing
file evidence with Git under the real 100 ms deadline. Parallel Git work can
consume that budget. To diagnose a failure, inspect the frozen selection
before checking immediate recall. See [missing lessons](OPERATIONS.md#diagnosing-missing-lessons).

### Release verification

Fetch the locked dependencies. Run the full check once the code and documentation are ready.

```sh
cargo fetch --locked
./scripts/verify.sh
```

Without arguments, the verification script checks formatting, compiles locked Rust dependencies and runs the Rust suites. On macOS it also builds the optimized `agentpane` executable, runs a terminal screen replay and compiles the Swift sources under `macos/` for macOS 12 or later. Bundle verification checks the foreground app metadata, executable identities and bundled CLI, then records source, build configuration and artifact hashes in `.local/native-menu/verification.json`.

The macOS verification step requires a logged-in desktop session with access
to launchd. Before writing the receipt it runs `python3 scripts/check-macos-startup.py`
with the release service. It registers a temporary service for a unique
`.local/` instance, checks the workspace across restarts and replacement,
simulates temporary folder cleanup and a failed launch, and uninstalls the
test service. It leaves the default instance and start at login unchanged.
On failure, the script reports the retained test path and instance-specific
commands. To check a packaged copy, pass the path to `AgentPane.app/Contents/Helpers/agentpane`.

The app bundles the six icon palettes in `macos/Icons/`. Flare is the default
in `macos/Info.plist`. The bundle check compares each packaged icon with its
source and records its hash in the verification receipt. When replacing a
palette, export the standalone ICNS from Icon Composer with
`xcrun actool --standalone-icon-behavior all` to include all ten sizes.
Check the file icon in Finder on macOS 26 for an extra frame around the tile.

The service communicates through private local sockets. Building AgentPane requires no JavaScript toolchain or web assets.

Reuse a successful verification to create the local ZIP.

```sh
./scripts/package.sh --verified-receipt
```

This reuses verification only when the current inputs and produced artifacts
still match its receipt. `./scripts/package.sh` without an argument runs
verification first. There is no unchecked packaging mode. Clear custom Cargo
target directories and compiler wrappers before verification. The receipt is
bound to the source, resources, lockfile, toolchain and packaged documentation.
Editing the README, research plan, notices or files in `docs/` invalidates it.
The archive is
written beneath `.local/dist`; an older distribution without a matching ownership
record is retained and must be moved aside explicitly before packaging.
The publisher builds and hashes a replacement ZIP before replacing the previous one. If publication is interrupted, rerun the same command. It checks the staged files, published files, and ownership receipt before finishing the interrupted publication. If any have been edited, it stops and preserves them for inspection.
The ZIP command does not install, sign, notarize, publish, or upload the app. See
[THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) before distributing a package
outside this machine.

Open `.local/dist/AgentPane-0.1.0-macos/AgentPane.app` from Finder or extract the matching ZIP. The first beta starts with a new data folder. See [data and command-line tools](../README.md#data-and-command-line-tools).

### Local disk image

After full verification, run `./scripts/package.sh --verified-dmg` to create
`.local/dist/AgentPane-<version>-macOS-<architecture>.dmg`. It uses the same
receipt as the ZIP. It ad hoc signs a separate copy for local testing, adds an
Applications shortcut and verifies the image. Move any existing image with the
same name aside first. The image has no Developer ID signature or notarization.

## Check a Codex candidate locally

This comparison is for maintainers preparing a release. For normal use,
choose **AI tools → Overview → Check again** in AgentPane. The service can
[check an installed CLI](PROVIDER_COMPATIBILITY.md#check-an-installed-cli)
without a separate baseline installation or a model request.

Extract the complete, verified Codex package to a separate directory.
For both the baseline and candidate on macOS, keep `codex-code-mode-host`
and `codex-exec-server` beside the resolved CLI. Each helper must be an
executable file. The check rejects symlinked helpers. The standalone CLI
can generate schemas even when it cannot start a managed turn.
This example compares a 0.179.0 candidate with an installed 0.178.0
baseline on an Apple Silicon Mac with Homebrew and Python 3.9 or newer.

```sh
python3 scripts/check-codex-upgrade.py --baseline /opt/homebrew/bin/codex \
  --candidate /path/to/codex-package/bin/codex --version 0.179.0
```

The script checks exact versions, reports changed fields in app-server
schemas, replays protocol events and tests local read and write permissions.
It uses the baseline executable's reported version to select a qualified
structured writer contract. The order of selectors in the pack is immaterial.
It requests no model turns. Any schema change, including a description edit,
produces a nonzero exit even when the replay and policy tests pass. Review
the reported JSON paths before live qualification. Running this check leaves
the supported versions unchanged.

If the candidate uses an existing contract, follow the [signed catalog
process](PROVIDER_COMPATIBILITY.md#prepare-and-review). Keep the embedded
versions and selectors unchanged. Verify each feature against the exact
candidate and both helpers. For interactive Watch on 0.179.0, test the
updated app and service with the 0.178.0 Manager profile and a rechecked team.

### Build the isolated Codex qualification host

For a new structured writer, set `QUALIFICATION_VERSION` in
`src/providers/codex.rs` to the exact CLI string under review. Leave the
released versions and both runtime packs unchanged. Prepare the host in its own output directory.

```sh
cargo build --locked --release --bin agentpane --features codex-qualification \
  --target-dir .local/codex-qualification
```

For a candidate mapped to the current structured profile, set
`AGENTPANE_NATIVE_QUALIFICATION_CATALOG` to the absolute path of the
signed test catalog. Use an isolated copy with the same test public key
for the fixture and the host. Keep that key out of production builds.
The writer fixture imports the catalog into its disposable instance and
checks the exact CLI version, both helpers and the expected policy hash
before the first turn. Put the matching package on its private PATH.
The provisional contract cannot activate a project. The separate Explorer
fixture accepts the full version in
`AGENTPANE_CODEX_TRIP_PAIR_VERSION`. Both live fixtures use model quota.

When shipping a new built-in contract, add its reviewed version to
`STRUCTURED_VERSIONS`, clear `QUALIFICATION_VERSION` and add separate selectors for the workflows with
reviewed evidence. Keep existing selector IDs and contract IDs stable.
Changing an existing contract requires fresh project proof. A new sibling
selector leaves that proof intact.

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

The separate `native_manager_steer_and_follow_up` fixture is ignored by
default. It exercises the installed Codex terminal against a simulated
session with an isolated home, outbound network disabled and a PTY driver.
It cannot establish live [Manager behavior in Watch](TASKDECK_MANAGER.md).
See the [native release walkthrough](NEXT_MILESTONE_PLAN.md#native-release-walkthrough)
for the task-level checks.

## Codex capacity observation checks

Run `cargo test --locked --lib codex_capacity_` for the bounded reader and its
managed-session attribution, audit and attention projection. These existing
provider/store unit fixtures exercise structured overload versus other failures,
file and turn boundaries, a FIFO with no writer, stale observations, immutable
deduplication, business-state preservation and targets beyond display windows.
They use disposable files and stored hooks; they do not launch a model session
or establish a real upstream outage.

## Fresh database and restore checks

The initial beta creates schema 1 from `migrations/001_initial.sql`.
Use disposable instances for startup and recovery checks. Cover a fresh
database, reopening current data and refusing incompatible files. Earlier
development schemas have no upgrade path or test matrix.

Run `cargo test --locked --lib database::tests::` for backup and storage
checks and `cargo test --locked --lib store::interruption_tests::restorepoint_new_current_`
for startup and locking. Use `cargo test --locked --test contracts m4a_`
for snapshot verification, quarantine and interrupted restore.

## Package contents

Both the ZIP and disk image include `AgentPane.app` with bundle identifier
`com.agentpane.menu`. The app runs `AgentPane.app/Contents/Helpers/agentpane`.
The ZIP also provides the CLI as `bin/agentpane`. Both formats keep the
README, selected user guides, MIT license, third-party notices and
`licenses/index.json` with available dependency texts in `share/agentpane/`
outside the app. References to source files, plans and qualification records
appear as plain text in these copies. Consult the checkout for those records.
Private plans and audits stay in the checkout.

Run `./scripts/package.sh --check-materials` to stage these inputs temporarily
and print their digest without publishing. Populate the locked Cargo cache
first. The collector uses offline metadata for the target Mac. Inspect review
flags and third-party permissions before distribution. The verification
receipt binds the license and material digest as well as the source inputs.

Native compilation and static bundle
checks do not establish installed launchd behavior, login startup, notification
delivery or cmux endpoint access; those require separate runtime acceptance.
Local packaging does not grant release or publication authority.

AgentPane compiles provider profiles and public verification keys from
`resources/provider-compatibility/`. New launch behavior or a key change
requires a rebuild. Local compatibility checks can match newer Mac builds
to existing profiles on the checking Mac. A [signed compatibility update](PROVIDER_COMPATIBILITY.md)
can distribute a reviewed mapping for an exact build and feature. Local
and fixture checks alone cannot qualify a new profile for release.

## Matched local clients

Build and distribute the native app with its matching CLI. The service negotiates protocol features on the private socket. For a version mismatch, check that the app and service came from the same build. See [local protocol recovery](OPERATIONS.md#local-client-protocol-compatibility).

## Claude writer diagnostic

Run `python3 scripts/claude_writer.py --version 2.1.356 --preflight` to check
the exact installed Claude Code version, cmux connection, host build and
test tools. This accepts any stable X.Y.Z version and makes no model call.
It does not test sign-in or authorize a writer. Trust, paid and offline diagnostic modes accept
2.1.346, 2.1.347, 2.1.351, 2.1.352, 2.1.354 and 2.1.356. The default is 2.1.346. Specify the exact version for every step, including offline checks.
If cmux puts a launcher first in PATH, pass `--candidate ~/.local/bin/claude`
for preflight, trust and paid runs. Both turns must use the same executable.

The examples use 2.1.356. For 2.1.354, use `--version 2.1.354` consistently,
including when checking saved evidence. On Apple Silicon, both versions
request `claude-opus-5-6` at High with the 2.1.351 policy. The diagnostic
queues its disposable task through the current probe command,
replaces the task instructions for the writer test and
leaves the admission pending. Earlier versions use Opus 5.5 and can stop
before submission because their old fixtures lack the queue receipt.
Historical evidence remains readable. An offline check never approves a release.

With authorization for one paid initial turn and one retained resume, run
`python3 scripts/claude_writer.py --version 2.1.356 --run-paid`. It repeats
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
`python3 scripts/claude_writer.py --version 2.1.356 --test-trust`.
This only runs preparation in a separate disposable repository.
It cannot start a writer or carry trust over to another run.

After the first turn, the test prints the deadline for manager review.
Follow the current `operator-<epoch>.json` disposition contract within 120
seconds. Resume requires an independently inspected first turn. Keep the
private files under the printed `.local/claude-writer-*/` directory.

For read-only diagnosis, run
`python3 scripts/claude_writer.py --version 2.1.356 --check <path-to-writer-evidence.json>`.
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

The conversation adapter has separate exact release bindings for `codex-cli 0.167.0` and `codex-cli 0.170.0`. The 0.170.0 release admits `gpt-6.1-sol` at medium effort on macOS under the experimental `qualified_split_evidence_v1` contract. Only this second profile can cover eligible newer builds. Each installation requires matching project admission. Host tests do not establish native permission enforcement.

The ignored `providers::native_qualification::app_server_conversation` case reuses the existing disposable fixture. Run it only with explicit task authorization, a selected supported model/effort, compatible existing authentication, a source-matched AgentPane executable and a fresh absolute disposable directory. Build the production executable and precompile the library test with `cargo test --locked --lib --no-run --message-format=json` before starting the timed run. Resolve the exact library-test executable from Cargo artifact output:

```sh
AGENTPANE_NATIVE_QUALIFICATION_DIR=<new-absolute-directory> \
AGENTPANE_NATIVE_QUALIFICATION_EXECUTABLE=<source-matched-absolute-executable> \
AGENTPANE_NATIVE_QUALIFICATION_PROVIDER=codex \
AGENTPANE_NATIVE_QUALIFICATION_MODEL=<selected-model> \
AGENTPANE_NATIVE_QUALIFICATION_EFFORT=<selected-effort> \
AGENTPANE_NATIVE_QUALIFICATION_EXACT_VERSION='<exact unqualified candidate version>' \
AGENTPANE_NATIVE_QUALIFICATION_HELPER_PYTHON=<canonical-absolute-python3> \
<precompiled-library-test> providers::native_qualification::app_server_conversation --ignored --exact --nocapture --test-threads=1
```

Each separately authorized run allows three fresh conversations, seven model-generating submissions, one resume and three standalone diagnostic commands, with thirty minutes overall and ten minutes per conversation. Acquisition is capped at twenty-five minutes, with three minutes reserved for cleanup and two for setup/output. Charges precede dispatch; rejected or ambiguous delivery is not refunded. There are no automatic retries. Keep cumulative prior charges in the manager receipt; the fixture’s historical baseline accounting does not authorize another run. The helper opens disposable files without reading, writing or truncating them and connects only to an owned numeric-loopback listener. Matching host positive controls and correlated syscall permission errors are required. Standalone commands have separate lifetime ownership; an absent server group does not prove diagnostic termination. Pending diagnostics, incomplete cleanup or missing terminal interruption evidence fail qualification. Cleanup history preserves earlier errors. Forced idle-process loss and same-instance reconstruction establish only that bounded recovery path. Saved evidence remains unqualified with the residual unaccepted until independent review; only the distinctly labeled split-evidence release gate may then be considered. See the security guide for its unobserved model-tool enforcement limitation.
