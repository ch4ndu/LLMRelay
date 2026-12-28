#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
host_os=$(uname -s)
if [ -z "$host_os" ]; then
    echo "uname -s returned an empty operating system name." >&2
    exit 1
fi
case "$#:${1:-}" in
    0:) ;;
    1:--quick)
        # Development checks never create or refresh a package receipt.
        python3 -B scripts/test_provider_compatibility.py
        cargo fmt --check
        cargo check --locked
        cargo test --locked --lib -- service::tests:: catalog::tests:: permissions::tests:: task_access_ \
            ledger::tests:: store::manager_notice:: manager_terminal::tests:: \
            snapshot::comparison::tests:: restorepoint_new_current_ interrupted_apply_recovery_tests::
        cargo test --locked --test contracts -- taskdeck_ project_registration_binds_ \
            trip_team_and_parallel_ trip_review_budgets_ single_agent_runs_without_trip_ \
            single_agent_native_permission_ task_access_
        cargo test --locked --test runtime
        if [ "$host_os" = Darwin ]; then
            /usr/bin/xcrun swiftc -swift-version 5 -parse-as-library -typecheck \
                -j 4 -enable-batch-mode -driver-batch-count 16 \
                -target "$(uname -m)-apple-macosx12.0" macos/*.swift
        fi
        echo "AgentPane development checks passed. Release verification is separate."
        exit 0 ;;
    *) echo "Usage: ./scripts/verify.sh [--quick]" >&2; exit 2 ;;
esac
if [ -n "${CARGO_TARGET_DIR:-}" ] || [ -n "${RUSTC_WRAPPER:-}" ] || [ -n "${RUSTC_WORKSPACE_WRAPPER:-}" ]; then
    echo "Exact package verification requires the repository target directory and direct Rust compiler. Clear target/wrapper overrides for this command." >&2
    exit 2
fi
if [ "$host_os" = Darwin ]; then
    sh "$root/scripts/build-macos-menu.sh" prepare
fi
python3 -B scripts/test_provider_compatibility.py
cargo fmt --check
cargo check --locked
# Lesson lookup and delivery share a 100 ms deadline. The macOS cleanup
# cases need exclusive file use during review and deletion.
set -- \
    task_cli::tests::agy_explorer_first_index_includes_lesson_cursor \
    task_cli::tests::lesson_page_survives_unrelated_writes_but_rejects_task_changes \
    task_cli::tests::lesson_receipt_tracks_the_flushed_frame_and_leaves_failed_delivery_unknown \
    trip_lesson_binds_only_the_reviewed_freeze_even_after_same_byte_repair \
    single_agent_lesson_requires_the_accepted_authorized_rerun \
    single_agent_delivered_lesson_recalls_only_the_accepted_rerun
if [ "$host_os" = Darwin ]; then
    set -- "$@" \
        delivery::tests::cleanup_discard_and_merged_history_survive_restore \
        service::reset_tests::workspace_cleanup_holds_an_open_file_at_review_and_unlink \
        cleanup_ended_copy_rechecks_extras_and_reconciles_restore
fi

# The default listing includes ignored tests, which would silently skip execution.
listed=$(cargo test --locked --lib --test contracts -- --exact --list "$@")
ignored=$(cargo test --locked --lib --test contracts -- --exact --list --ignored "$@")
python3 - "$listed" "$ignored" "$@" <<'PY'
import sys

listed, ignored, *names = sys.argv[1:]
if not names or len(names) != len(set(names)):
    sys.exit("The serial test roster must be nonempty and contain distinct names.")
for name in names:
    entry = f"{name}: test"
    count = listed.splitlines().count(entry)
    if count != 1:
        sys.exit(f"Expected exactly one serial test named {name}, found {count}.")
    if entry in ignored.splitlines():
        sys.exit(f"Serial test is ignored: {name}")
PY

# Run the broad checks before the slow cleanup fixtures. Complete each test
# binary in this group so one failure can expose related failures in the others.
run_broad_tests() {
    for name in "$@"; do
        shift
        set -- "$@" --skip "$name"
    done
    cargo test --locked --no-fail-fast -- --exact "$@"
}
run_broad_tests "$@"
cargo test --locked --lib --test contracts -- --exact --test-threads=1 "$@"
if [ "$host_os" = Darwin ]; then
    cargo build --locked --release
    sh "$root/scripts/build-macos-menu.sh" compile
    python3 "$root/scripts/check-macos-startup.py"
    sh "$root/scripts/build-macos-menu.sh" receipt
fi
echo "AgentPane source and Rust tests verified."
