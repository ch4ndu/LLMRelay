"""Offline controls for exact Rust test selection. No case here invokes Cargo."""
import contextlib
import io
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import test_groups as groups


SERIAL = "delivery::tests::slow_cleanup"
LIBRARY = ("alpha::tests::first", "alpha::tests::second", "nested::alpha::tests::third", SERIAL)
CONTRACTS = ("contract_serial", "contract_parallel")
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


def results(names, listed, count=None):
    count = len(names) if count is None else count
    lines = "".join(f"test {name} ... ok\n" for name in names)
    return (f"\nrunning {count} tests\n{lines}\ntest result: ok. {count} passed; 0 failed; 0 ignored; "
            f"0 measured; {listed - count} filtered out; finished in 0.25s\n\n")


class FakeCargo:
    def __init__(self):
        self.names = {"lib": LIBRARY, "contracts": CONTRACTS}
        self.ignored = {"lib": (), "contracts": ()}
        self.executed = []
        self.exit_codes = {}
        self.before_reply = lambda phase: None

    def __call__(self, command, cwd, stdout=None, stderr=None, check=False):
        if "--version" in command:
            return SimpleNamespace(returncode=0, stdout=b"tool 1.86.0\n")
        phase, reply = self.answer(command)
        self.before_reply(phase)
        if stdout is not None:
            stdout.write(reply.encode())
        return SimpleNamespace(returncode=self.exit_codes.get(phase, 0))

    def answer(self, command):
        if "--no-run" in command:
            return "compile", ""
        if "--skip" in command:
            self.executed.append(command)
            return "broad", ""
        target = "lib" if "--lib" in command else "contracts"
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
        self.definitions = self.root / "groups.json"
        self.define(DEFINITIONS)
        self.cargo = FakeCargo()
        for patcher in (patch.object(groups.subprocess, "run", self.cargo),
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


class CheckedInDefinitions(unittest.TestCase):
    def test_reviewed_groups_and_platform_roster(self):
        definitions = groups.load_definitions(groups.DEFINITIONS)
        applicable = {system: sum(member.applies_to(system) for member in definitions.serial)
                      for system in groups.PLATFORMS}
        self.assertEqual(applicable, {"Darwin": 9, "Linux": 6})
        self.assertEqual(len(definitions.groups["check-race"].members), 2)
        reconnect = definitions.groups["mobile-reconnect"]
        self.assertEqual([module.prefix for module in reconnect.modules],
                         ["mobile::access::", "mobile::network::"])
        self.assertEqual(sum(len(module.required) for module in reconnect.modules), 7)
        self.assertEqual(len(reconnect.members), 10)
        self.assertEqual([selector.text for selector in definitions.groups["mobile-qualification"].substrings],
                         ["mobile::", "delivery::"])


if __name__ == "__main__":
    unittest.main()
