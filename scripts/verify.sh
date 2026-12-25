#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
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
        if [ "$(uname -s)" = Darwin ]; then
            /usr/bin/xcrun swiftc -swift-version 5 -parse-as-library -typecheck \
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
if [ "$(uname -s)" = Darwin ]; then
    sh "$root/scripts/build-macos-menu.sh" prepare
fi
python3 -B scripts/test_provider_compatibility.py
cargo fmt --check
cargo check --locked
# Both lesson tests have a 100 ms Git budget. The macOS cleanup cases need exclusive
# file use during review and deletion. Run these once without sibling tests.
trip_lesson=trip_lesson_binds_only_the_reviewed_freeze_even_after_same_byte_repair
single_lesson=single_agent_lesson_requires_the_accepted_authorized_rerun
discard=delivery::tests::cleanup_discard_and_merged_history_survive_restore
open_file=service::reset_tests::workspace_cleanup_holds_an_open_file_at_review_and_unlink
ended=cleanup_ended_copy_rechecks_extras_and_reconciles_restore
cargo test --locked --lib --test contracts -- --exact --test-threads=1 \
    "$trip_lesson" "$single_lesson" "$discard" "$open_file" "$ended"
cargo test --locked -- --exact \
    --skip "$trip_lesson" --skip "$single_lesson" \
    --skip "$discard" --skip "$open_file" --skip "$ended"
if [ "$(uname -s)" = Darwin ]; then
    cargo build --locked --release
    sh "$root/scripts/build-macos-menu.sh" compile
    python3 "$root/scripts/check-macos-startup.py"
    sh "$root/scripts/build-macos-menu.sh" receipt
fi
echo "AgentPane source and Rust tests verified."
