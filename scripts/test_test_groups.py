"""Offline controls for exact Rust test selection. No case here invokes Cargo."""
import contextlib
import io
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import macos_test_runner
import test_groups as groups


SERIAL = "delivery::tests::slow_cleanup"
LIBRARY = ("alpha::tests::first", "alpha::tests::second", "nested::alpha::tests::third", SERIAL)
CONTRACTS = ("contract_serial", "contract_parallel")
MAIN = "unittests src/main.rs"
DOCS = "Doc-tests agentpane"
LABELS = {target: label for label, target in groups.TARGET_LABELS.items()}
MAC_SAFETY = groups.MacSafety(macos_test_runner, {"RUST_TEST_THREADS": "2"}, {
    "git": "/Developer/usr/bin/git", "git_version": "2.50.1", "architecture": "arm64"})
MAC_INPUTS = (".cargo/config.toml", "scripts/macos_test_runner.py", "scripts/macos-test-runner")
DEFINITIONS = {
    "schema": 1,
    "serial": [{"target": "lib", "name": SERIAL},
               {"target": "contracts", "name": "contract_serial", "platform": "Darwin"}],
    "groups": {
        "module": {"description": "One module", "modules": [
            {"target": "lib", "prefix": "alpha::", "required": ["alpha::tests::first"]}]},
        "wide": {"description": "Substring union", "substrings": [
            {"target": "lib", "text": "alpha::"}, {"target": "lib", "text": "delivery::"}]},
    },
}


def listing(names):
    return "".join(f"{name}: test\n" for name in names) + f"\n{len(names)} tests, 0 benchmarks\n"


def results(names, listed, count=None, ignored=()):
    count = len(names) if count is None else count
    lines = "".join([*(f"test {name} ... ok\n" for name in names),
                     *(f"test {name} ... ignored, needs a device\n" for name in ignored)])
    return (f"\nrunning {count + len(ignored)} tests\n{lines}\ntest result: ok. {count} passed; 0 failed; "
            f"{len(ignored)} ignored; 0 measured; {listed - count - len(ignored)} filtered out; "
            "finished in 0.25s\n\n")


class FakeCargo:
    def __init__(self):
        self.names = {"lib": LIBRARY, MAIN: (), "contracts": CONTRACTS, "runtime": ("managed_pty",), DOCS: ()}
        self.ignored = dict.fromkeys(self.names, ())
        self.executed = []
        self.exit_codes = {}
        self.harness_threads = MAC_SAFETY.environment["RUST_TEST_THREADS"]
        self.before_reply = lambda phase: None
        self.rewrite_broad = lambda stdout, stderr: (stdout, stderr)

    def __call__(self, command, cwd, stdout=None, stderr=None, check=False, env=None):
        if "--version" in command:
            return SimpleNamespace(returncode=0, stdout=b"tool 1.86.0\n")
        phase, reply = self.answer(command)
        self.before_reply(phase)
        if stdout is not None:
            launch = macos_test_runner.plan_launch(command[command.index("--") + 1:], self.harness_threads)
            admission = macos_test_runner.admission(launch, MAC_SAFETY.tools) + "\n"
            messages = admission if {"--lib", "--test"} & set(command) else self.target_markers(admission)
            if phase == "broad":
                reply, messages = self.rewrite_broad(reply, messages)
            stdout.write(reply.encode())
            stderr.write(messages.encode())
        return SimpleNamespace(returncode=self.exit_codes.get(phase, 0))

    def target_markers(self, admission):
        return "    Finished `test` profile target(s) in 0.05s\n" + "".join(
            f"   {target}\n" if target.startswith("Doc-tests")
            else f"     Running {LABELS.get(target, target)} (target/debug/deps/case-1f)\n{admission}"
            for target in self.names)

    def broad_results(self, target, command):
        ignored = self.ignored.get(target, ())
        passed = [name for name in self.names[target] if name not in ignored and name not in command]
        return results(passed, len(self.names[target]), ignored=ignored)

    def answer(self, command):
        if "--no-run" in command:
            return "compile", ""
        if "--skip" in command:
            self.executed.append(command)
            return "broad", "".join(self.broad_results(target, command) for target in self.names)
        if "--list" in command and not {"--lib", "--test"} & set(command):
            listed = self.ignored if "--ignored" in command else self.names
            return "list", "".join(listing(listed.get(target, ())) for target in self.names)
        target = "lib" if "--lib" in command else command[command.index("--test") + 1]
        if "--list" in command:
            return "list", listing((self.ignored if "--ignored" in command else self.names)[target])
        self.executed.append(command)
        names = [name for name in self.names[target] if name in command]
        return "tests", results(names, len(self.names[target]))


class Selection(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        (self.root / "src").mkdir()
        (self.root / "src/lib.rs").write_text("// source\n")
        (self.root / ".local").mkdir()
        for name in MAC_INPUTS:
            (self.root / name).parent.mkdir(exist_ok=True)
            (self.root / name).touch(mode=0o755)
        self.definitions = self.root / "groups.json"
        self.define(DEFINITIONS)
        self.cargo = FakeCargo()
        for patcher in (patch.object(groups.subprocess, "run", self.cargo),
                        patch.object(groups, "mac_safety", return_value=(MAC_SAFETY, {})),
                        patch.object(groups.platform, "system", return_value="Darwin")):
            patcher.start()
            self.addCleanup(patcher.stop)

    def define(self, document):
        self.definitions.write_text(json.dumps(document))

    def invoke(self, *arguments):
        output = io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            code = groups.main(list(arguments), self.root, self.definitions)
        return code, output.getvalue()

    def records(self):
        return [json.loads(path.read_text())
                for path in (self.root / ".local/test-groups").glob("*/record.json")]

    def test_selection_keeps_modules_rooted_and_partitions_the_substring_union(self):
        self.assertEqual(self.invoke("run", "module")[0], 0)
        self.assertEqual(self.cargo.executed, [
            ["cargo", "test", "--locked", "--lib", "--", "--exact", *LIBRARY[:2]]])
        self.cargo.executed.clear()

        code, output = self.invoke("run", "module", "wide")
        self.assertEqual(code, 0)
        self.assertEqual(self.cargo.executed, [
            ["cargo", "test", "--locked", "--lib", "--", "--exact", *LIBRARY[:3]],
            ["cargo", "test", "--locked", "--lib", "--", "--exact", "--test-threads=1", SERIAL]])
        self.assertIn("lib alpha:: matches 2 rooted and 1 nested tests", output)
        self.assertIn("Overlap, runs once: lib alpha::tests::first (module, wide)", output)

    def test_selector_and_definition_errors_run_nothing(self):
        self.cargo.before_reply = lambda phase: self.fail(f"Cargo ran during {phase}")
        first, second = LIBRARY[:2]
        for arguments in (["run"], ["run", "unknown"], ["run", "module", "module"],
                          ["run", "--exact", "alpha::tests::first"], ["run", "module", "--broad"],
                          ["run", "--target", "lib", "--exact", "bad name"],
                          ["run", "--target", "lib", "--exact", first, "--exact", second],
                          ["run", "--target", "lib", "--exact", first, "--exact", first],
                          ["run", "--target", "lib", "--target", "lib", "--exact", first],
                          ["run", "--target", "lib", "--exact", first,
                           "--target", "contracts", "--exact", "contract_parallel"]):
            with self.subTest(arguments=arguments), self.assertRaises(SystemExit):
                self.invoke(*arguments)
        with patch.object(groups.subprocess, "run", side_effect=AssertionError("Cargo ran")):
            for system in ("", "FreeBSD"):
                with self.subTest(system=system), patch.object(groups.platform, "system", return_value=system):
                    code, output = self.invoke("run", "--broad")
                    self.assertEqual(code, 1)
                    self.assertIn("Unsupported operating system", output)
        repeated = json.loads(json.dumps(DEFINITIONS))
        repeated["groups"]["module"]["members"] = [{"target": "lib", "name": "alpha::tests::first"}]
        for text in ('{"schema": 1, "schema": 1}', json.dumps(repeated)):
            self.definitions.write_text(text)
            code, output = self.invoke("run", "module")
            self.assertEqual(code, 1)
            self.assertIn("repeats", output)

    def test_missing_or_ignored_requirements_stop_before_execution(self):
        self.cargo.ignored["lib"] = ("alpha::tests::second",)
        self.assertIn("undeclared ignored", self.invoke("run", "module")[1])

        permitted = json.loads(json.dumps(DEFINITIONS))
        permitted["groups"]["module"]["allowed_ignored"] = [
            {"target": "lib", "name": "alpha::tests::second", "reason": "needs a device"}]
        self.define(permitted)
        code, output = self.invoke("plan", "module")
        self.assertEqual(code, 0)
        self.assertIn("excluded lib alpha::tests::second (ignored: needs a device)", output)

        self.cargo.ignored["lib"] = ("alpha::tests::first",)
        self.assertIn("Required test is ignored", self.invoke("run", "module")[1])
        self.cargo.ignored["lib"] = ()
        self.assertIn("Required test is missing",
                      self.invoke("run", "--target", "lib", "--exact", "alpha::tests")[1])
        self.assertEqual(self.cargo.executed, [])

    def test_failed_or_partial_discovery_stops_before_execution(self):
        self.cargo.exit_codes["list"] = 101
        self.assertEqual(self.invoke("run", "module")[0], 1)
        self.cargo.exit_codes.clear()
        answer = self.cargo.answer

        def cut_ignored_listing(command):
            phase, reply = answer(command)
            return phase, reply.rstrip("\n") if "--ignored" in command else reply

        with patch.object(self.cargo, "answer", cut_ignored_listing):
            self.assertIn("partial line", self.invoke("run", "module")[1])
        self.assertEqual(self.cargo.executed, [])
        for output in ("", listing(["a"]).rstrip("\n"), "a: test\n", "a: test\n\n2 tests, 0 benchmarks\n", listing(["a", "a"]),
                       "noise\n" + listing(["a"])):
            with self.subTest(output=output), self.assertRaises(groups.SelectionError):
                groups.parse_listing(output)

    def test_mac_safety_mismatch_or_redirected_inputs_fail_the_attempt(self):
        self.cargo.harness_threads = "1"
        for selection in ("module", "--broad"):
            self.assertIn("Each program should report", self.invoke("run", selection)[1])
        self.cargo.harness_threads = "2"
        policy, launcher = (self.root / name for name in MAC_INPUTS[1:])

        def redirect_policy(phase):
            if phase == "list" and not policy.is_symlink():
                policy.symlink_to(policy.rename(self.root / "moved.py"))

        self.cargo.before_reply = redirect_policy
        self.assertIn("as regular files", self.invoke("run", "module")[1])
        groups.mac_safety.reset_mock()
        with patch.object(groups, "input_digest") as inventory:
            self.assertIn("as regular files", self.invoke("run", "module")[1])
        inventory.assert_not_called()
        groups.mac_safety.assert_not_called()
        self.assertEqual(self.cargo.executed, [])

        (self.root / "moved.py").replace(policy)
        self.cargo.before_reply = lambda phase: phase == "tests" and launcher.chmod(0o644)
        code, output = self.invoke("run", "module")
        self.assertEqual(code, 1)
        self.assertIn("as regular files", output)

    def test_results_require_one_unambiguous_pass_each(self):
        noise = "fixture output\ntest a has been running for over 60 seconds\n"
        self.assertEqual(groups.reconcile_results(noise + results(["a", "b"], 5), ["a", "b"], 5), 0.25)
        passing = results(["a"], 5)
        for output in (
                passing.rstrip("\n"),
                passing.replace("... ok", "... fixture output\nok"),
                passing.replace("test a", "fixture output test a"),
                passing.replace("... ok", "... ignored, reason"),
                passing.replace("... ok", "... FAILED"),
                results(["a", "a"], 5, 1),
                results(["a", "b"], 5, 1),
                results([], 5, 1),
                results(["a"], 5, 2),
                results(["a"], 6),
                passing + passing.replace("test a ... ok\n", "")):
            with self.subTest(output=output), self.assertRaises(groups.SelectionError):
                groups.reconcile_results(output, ["a"], 5)

    def test_changed_inputs_and_failed_tests_keep_separate_evidence(self):
        self.cargo.exit_codes["tests"] = 101
        self.assertEqual(self.invoke("run", "module")[0], 1)
        self.cargo.exit_codes.clear()
        for phase in ("list", "tests"):
            self.cargo.before_reply = lambda current, phase=phase: current == phase and (
                self.root / "src/lib.rs").write_text(f"// changed during {phase}\n")
            code, output = self.invoke("run", "module")
            self.assertEqual(code, 1)
            self.assertIn("inputs changed", output)
        self.cargo.before_reply = lambda phase: None
        self.assertEqual(self.invoke("run", "module")[0], 0)
        self.assertEqual(sorted(record["status"] for record in self.records()),
                         ["failed", "failed", "failed", "passed"])

    def test_manifest_changes_cannot_pass_with_the_parsed_selection(self):
        replacement = {**DEFINITIONS, "groups": {"module": DEFINITIONS["groups"]["wide"]}}
        parse_arguments = groups.parse_arguments

        def replace_after_parsing(arguments, definitions):
            self.define(replacement)
            return parse_arguments(arguments, definitions)

        with patch.object(groups, "parse_arguments", replace_after_parsing):
            code, output = self.invoke("run", "module")
        self.assertEqual(code, 1)
        self.assertIn("inputs changed", output)
        self.assertEqual(self.cargo.executed, [])

        self.define(DEFINITIONS)
        self.cargo.before_reply = lambda phase: phase == "tests" and self.define(replacement)
        code, output = self.invoke("run", "module")
        self.assertEqual(code, 1)
        self.assertIn("inputs changed", output)

        self.define(DEFINITIONS)
        self.cargo.executed.clear()

        def link_same_content(phase):
            if phase == "list" and not self.definitions.is_symlink():
                self.definitions.symlink_to(self.definitions.rename(self.root / "moved.json"))

        self.cargo.before_reply = link_same_content
        for moment in ("during discovery", "before parsing"):
            with self.subTest(moment=moment):
                code, output = self.invoke("run", "module")
                self.assertEqual(code, 1)
                self.assertIn("Cannot read test group definitions", output)
        self.assertEqual(self.cargo.executed, [])

    def test_inventory_differences_are_informational(self):
        self.assertIn("Inventory lib: first use", self.invoke("plan", "module")[1])
        self.cargo.names["lib"] = tuple(name for name in LIBRARY if name != "alpha::tests::second")
        code, output = self.invoke("run", "module")
        self.assertEqual(code, 0)
        self.assertIn("removed: alpha::tests::second", output)
        (self.root / ".local/test-groups/inventory.json").write_text("{")
        code, output = self.invoke("run", "module")
        self.assertEqual(code, 0)
        self.assertIn("first use", output)

    def test_evidence_refuses_a_symlinked_folder(self):
        with tempfile.TemporaryDirectory() as outside:
            (self.root / ".local/test-groups").symlink_to(outside)
            self.assertEqual(self.invoke("run", "module")[0], 1)
            self.assertEqual(list(Path(outside).iterdir()), [])
        self.assertEqual(self.cargo.executed, [])

    def test_broad_run_checks_serial_tests_first_and_stops_on_failure(self):
        broad = ["cargo", "test", "--locked", "--no-fail-fast", "--", "--exact",
                 "--skip", SERIAL, "--skip", "contract_serial"]
        self.cargo.names["contracts"] = ("contract_parallel",)
        self.assertEqual(self.invoke("run", "--broad")[0], 1)
        self.cargo.names["contracts"] = (*CONTRACTS, SERIAL)
        self.assertIn("shared by targets", self.invoke("run", "--broad")[1])
        self.cargo.names["contracts"] = CONTRACTS
        self.cargo.ignored["contracts"] = ("contract_serial",)
        self.assertEqual(self.invoke("run", "--broad")[0], 1)
        self.assertEqual(self.cargo.executed, [])

        self.cargo.ignored["contracts"] = ("contract_parallel",)
        self.cargo.exit_codes["broad"] = 101
        self.assertEqual(self.invoke("run", "--broad")[0], 1)
        self.assertEqual(self.cargo.executed, [broad])

        self.cargo.executed.clear()
        self.cargo.exit_codes.clear()
        self.assertEqual(self.invoke("run", "--broad")[0], 0)
        self.assertEqual(self.cargo.executed, [
            broad,
            ["cargo", "test", "--locked", "--lib", "--", "--exact", "--test-threads=1", SERIAL],
            ["cargo", "test", "--locked", "--test", "contracts", "--", "--exact",
             "--test-threads=1", "contract_serial"]])

    def test_complete_target_and_name_filters_keep_serial_isolation(self):
        document = json.loads(json.dumps(DEFINITIONS))
        document["groups"]["mixed"] = {
            "description": "Filters and one whole target", "complete_targets": ["runtime"],
            "substrings": [{"target": "lib", "text": "third"}, {"target": "lib", "text": "slow_"}]}
        self.define(document)
        self.assertEqual(self.invoke("run", "mixed")[0], 0)
        self.assertEqual(self.cargo.executed, [
            ["cargo", "test", "--locked", "--lib", "--", "--exact", LIBRARY[2]],
            ["cargo", "test", "--locked", "--test", "runtime", "--", "--exact", "managed_pty"],
            ["cargo", "test", "--locked", "--lib", "--", "--exact", "--test-threads=1", SERIAL]])

        self.cargo.executed.clear()
        self.cargo.ignored["runtime"] = ("managed_pty",)
        self.assertIn("undeclared ignored", self.invoke("run", "mixed")[1])
        self.cargo.names["runtime"] = self.cargo.ignored["runtime"] = ()
        self.assertIn("none are listed", self.invoke("run", "mixed")[1])
        document["groups"]["mixed"]["complete_targets"] = ["runtime", "lib"]
        self.define(document)
        self.assertIn("repeats: lib", self.invoke("run", "mixed")[1])
        self.assertEqual(self.cargo.executed, [])

    def test_broad_run_requires_each_planned_result_in_its_own_target(self):
        compiled = "src/lib.rs - Pane::open (line 9)"
        self.cargo.names.update({"contracts": (*CONTRACTS, "shared"), "runtime": ("managed_pty", "shared"),
                                 DOCS: ("src/lib.rs - (line 3)", compiled, "src/lib.rs - skipped (line 20)")})
        self.cargo.ignored[DOCS] = ("src/lib.rs - skipped (line 20)",)

        def realistic(stdout, stderr):
            return (stdout.replace(f"{compiled} ...", f"{compiled} - compile ...").replace(
                        "test shared", "test shared has been running for over 60 seconds\ntest shared"),
                    stderr.replace("     Running tests/runtime", "fixture noise     Running tests/runtime"))

        self.cargo.rewrite_broad = realistic
        code, output = self.invoke("run", "--broad")
        self.assertEqual(code, 0, output)
        self.assertEqual(output.count("fixture noise"), 1)
        self.assertEqual(len(self.cargo.executed), 3)

        def without_docs(stdout, stderr):
            return stdout[:stdout.rindex("\nrunning ")], stderr.replace(f"   {DOCS}\n", "")

        def swapped(stdout, stderr):
            return stdout, stderr.replace("tests/contracts", "tests/x").replace(
                "tests/runtime", "tests/contracts").replace("tests/x", "tests/runtime")

        for expected, rewrite in (
                ("contracts: No passing result for: shared",
                 lambda stdout, stderr: (stdout.replace("test shared ... ok\n", "", 1), stderr)),
                ("announced 4 targets but 5",
                 lambda stdout, stderr: (stdout, stderr.replace(f"   {DOCS}\n", ""))),
                ("different targets", without_docs),
                ("different targets", swapped),
                ("reserved names: contracts",
                 lambda stdout, stderr: (stdout, stderr.replace("tests/contracts.rs", "contracts"))),
                ("Unexpected passing result",
                 lambda stdout, stderr: (stdout.replace("ignored, needs a device", "ok"), stderr)),
                ("unsuccessful test result",
                 lambda stdout, stderr: (stdout.replace(f"{compiled} ... ok", f"{compiled} ... FAILED"), stderr))):
            with self.subTest(expected=expected):
                self.cargo.executed.clear()
                self.cargo.rewrite_broad = rewrite
                code, output = self.invoke("run", "--broad")
                self.assertEqual(code, 1)
                self.assertIn(expected, output)
                self.assertEqual(len(self.cargo.executed), 1)

    def test_broad_discovery_covers_targets_outside_the_serial_roster(self):
        extra = "tests/extra.rs"
        self.cargo.names[extra] = (SERIAL,)
        self.assertIn("shared by targets", self.invoke("run", "--broad")[1])
        self.cargo.names[extra] = ("added",)
        code, output = self.invoke("plan", "--broad")
        self.assertEqual(code, 0)
        self.assertIn(f"{extra}: 1 parallel and 0 ignored tests\n  added\n", output)
        self.assertNotIn("target removed", self.invoke("plan", "module")[1])
        del self.cargo.names[extra]
        self.assertIn(f"target removed since the earlier listing: {extra}", self.invoke("plan", "--broad")[1])
        del self.cargo.names[MAIN]
        self.assertIn(f"did not list required targets: {MAIN}", self.invoke("run", "--broad")[1])
        self.assertEqual(self.cargo.executed, [])

    def test_checked_in_race_groups_require_and_select_exact_cases(self):
        observation = {
            f"checks::tests::observation_races::{mode}_before_{window}_{action}"
            for mode in ("trip", "single")
            for window in ("reload", "reserve")
            for action in ("grant", "reselect", "direct", "completion", "delete", "edit")
        }
        handoff = {
            f"checks::tests::handoff_races::{mode}_{window}_{change}"
            for mode, changes in (
                ("trip", ("deny", "rule", "grant", "selection", "end", "delete", "edit")),
                ("single", ("deny", "grant", "selection", "end", "delete", "edit")))
            for window in ("before_marker", "after_marker")
            for change in changes
        } | {f"checks::tests::handoff_races::{mode}_before_final_files_deny" for mode in ("trip", "single")}
        self.assertEqual((len(observation), len(handoff)), (24, 28))

        document = json.loads(groups.DEFINITIONS.read_text())
        self.define(document)
        serial = [entry["name"] for entry in document["serial"] if entry["target"] == "lib"]
        self.cargo.names["lib"] = (*LIBRARY, *serial, *sorted(observation | handoff))
        for name, expected in (
                ("checks::tests::observed_check_loses_to_exact_competing_work_at_each_window", observation),
                ("checks::tests::marker_and_final_handoff_recheck_selected_authority", handoff),
                ("check-race", observation | handoff)):
            with self.subTest(group=name):
                group = document["groups"][name]
                required = [member["name"] for member in group.get("members", ())]
                required += [case for module in group.get("modules", ()) for case in module["required"]]
                self.assertCountEqual(required, expected)
                self.cargo.executed.clear()
                code, output = self.invoke("run", name)
                self.assertEqual(code, 0, output)
                (command,) = self.cargo.executed
                self.assertEqual(command[:6], ["cargo", "test", "--locked", "--lib", "--", "--exact"])
                self.assertCountEqual(command[6:], expected)


class CheckedInDefinitions(unittest.TestCase):
    def test_reviewed_groups_and_platform_roster(self):
        definitions = groups.load_definitions(groups.DEFINITIONS)
        applicable = {system: sum(member.applies_to(system) for member in definitions.serial)
                      for system in groups.PLATFORMS}
        self.assertEqual(applicable, {"Darwin": 22, "Linux": 9})
        decisions = [member for member in definitions.serial
                     if member.test.name.startswith("task_cli::decision_tests::")]
        self.assertCountEqual([member.test for member in decisions], [
            groups.Test("lib", f"task_cli::decision_tests::{label}") for label in (
                "lesson_direct_rebuilds_across_peer_commits_without_decision_writes",
                "decision_socket_reserves_exact_mixed_frame_and_requires_all_task_pages",
                "code_reviewer_hint_survives_peer_commits_but_not_changed_authority")])
        self.assertTrue(all(member.applies_to(system) for member in decisions for system in groups.PLATFORMS))
        cleanup = [groups.Member(groups.Test("lib", f"delivery::tests::cleanup::{label}"), "Darwin") for label in (
            "discard", "automatic_cleanup", "archive_inspecting", "drain_inspecting", "drain_removing",
            "rework_removing", "legacy_settlement", "settling_delete", "settling_discard", "settling_held", "cleanup")]
        former_name = "delivery::tests::cleanup_discard_and_merged_history_survive_restore"
        self.assertCountEqual(definitions.groups[former_name].members, cleanup)
        self.assertCountEqual([member for member in definitions.serial
                               if member.test.name.startswith("delivery::")], cleanup)
        reconnect = definitions.groups["mobile-reconnect"]
        self.assertEqual([module.prefix for module in reconnect.modules],
                         ["mobile::access::", "mobile::network::"])
        self.assertEqual(sum(len(module.required) for module in reconnect.modules), 7)
        self.assertEqual(len(reconnect.members), 10)
        self.assertEqual([selector.text for selector in definitions.groups["mobile-qualification"].substrings],
                         ["mobile::", "delivery::"])
        quick = definitions.groups["quick"]
        self.assertEqual({target: sum(selector.target == target for selector in quick.substrings)
                          for target in ("lib", "contracts")}, {"lib": 10, "contracts": 7})
        self.assertEqual(quick.complete_targets, ("runtime",))


if __name__ == "__main__":
    unittest.main()
