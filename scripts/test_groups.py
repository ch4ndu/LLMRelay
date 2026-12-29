"""Select exact Rust tests and share one serial roster with the broad Rust run.

Results are development evidence. Only verify.sh can reach the package receipt.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
import time
from typing import NamedTuple


ROOT = Path(__file__).resolve().parent.parent
DEFINITIONS = Path(__file__).resolve().with_suffix(".json")
TARGETS = {
    "lib": ("--lib",),
    "contracts": ("--test", "contracts"),
    "runtime": ("--test", "runtime"),
}
PLATFORMS = ("Darwin", "Linux")
INPUT_FOLDERS = ("src", "tests", "migrations", "resources", "contracts", "scripts", ".cargo")
INPUT_FILES = ("Cargo.toml", "Cargo.lock", "build.rs", "rust-toolchain.toml")
BUILD_SETTINGS = (
    "CARGO_TARGET_DIR", "CARGO_INCREMENTAL", "CARGO_BUILD_JOBS", "RUSTC", "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTUP_TOOLCHAIN",
    "RUST_TEST_THREADS",
)

TEST_NAME = re.compile(r"\w+(?:::\w+)*")
MODULE_PREFIX = re.compile(r"(?:\w+::)+")
LISTED_TEST = re.compile(r"(\S+): test")
LISTED_TOTAL = re.compile(r"(\d+) tests?, 0 benchmarks")
STARTED_TOTAL = re.compile(r"running (\d+) tests?")
PASSED_TEST = re.compile(r"test (\S+)(?: - should panic)? \.\.\. ok")
TEST_STATUS = re.compile(r"\btest \S+(?: - should panic)? \.\.\.")
SUMMARY = re.compile(
    r"test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; "
    r"(\d+) filtered out; finished in ([\d.]+)s")


class SelectionError(Exception):
    pass


class Test(NamedTuple):
    target: str
    name: str

    def __str__(self):
        return f"{self.target} {self.name}"


class Member(NamedTuple):
    test: Test
    platform: str | None = None

    def applies_to(self, system):
        return self.platform in (None, system)


class Module(NamedTuple):
    target: str
    prefix: str
    required: tuple


class Substring(NamedTuple):
    target: str
    text: str


class Group(NamedTuple):
    description: str
    members: tuple = ()
    modules: tuple = ()
    substrings: tuple = ()
    allowed_ignored: dict = {}

    def targets(self):
        return {member.test.target for member in self.members} | {
            selector.target for selector in (*self.modules, *self.substrings, *self.allowed_ignored)}


class Definitions(NamedTuple):
    content: bytes
    serial: tuple
    groups: dict


class Listing(NamedTuple):
    names: tuple
    ignored: frozenset


class Selection(NamedTuple):
    tests: frozenset
    excluded: dict
    matches: dict


class Batch(NamedTuple):
    target: str
    serial: bool
    names: tuple

    @property
    def label(self):
        return f"{self.target}-{'serial' if self.serial else 'parallel'}"

    def command(self):
        if not self.names:
            raise SelectionError("Refusing to run Cargo without a test name.")
        isolation = ("--test-threads=1",) if self.serial else ()
        return ["cargo", "test", "--locked", *TARGETS[self.target], "--", "--exact",
                *isolation, *self.names]


def duplicates(values):
    return sorted(str(value) for value, count in Counter(values).items() if count > 1)


def reject_duplicates(values, where):
    if repeated := duplicates(values):
        raise SelectionError(f"{where} repeats: {', '.join(repeated)}")


def unique_object(pairs):
    reject_duplicates([key for key, _ in pairs], "Test group definition key list")
    return dict(pairs)


def checked_fields(value, where, required, optional=()):
    if not isinstance(value, dict) or not set(required) <= set(value) <= {*required, *optional}:
        raise SelectionError(f"{where} must be an object with {', '.join(required)}"
                             f" and optionally {', '.join(optional) or 'nothing else'}.")
    return value


def checked_list(value, where):
    if not isinstance(value, list):
        raise SelectionError(f"{where} must be a list.")
    return value


def checked_text(value, where, pattern=None):
    if not isinstance(value, str) or not value.strip() or (pattern and not pattern.fullmatch(value)):
        raise SelectionError(f"{where} is invalid: {value!r}")
    return value


def checked_target(value, where):
    if not isinstance(value, str) or value not in TARGETS:
        raise SelectionError(f"{where} names an unknown Cargo target: {value!r}")
    return value


def read_test(entry, where):
    return Test(checked_target(entry["target"], where), checked_text(entry["name"], where, TEST_NAME))


def read_member(entry, where):
    checked_fields(entry, where, ("target", "name"), ("platform",))
    if "platform" in entry and entry["platform"] not in PLATFORMS:
        raise SelectionError(f"{where} names an unknown platform: {entry['platform']!r}")
    return Member(read_test(entry, where), entry.get("platform"))


def read_module(entry, where):
    checked_fields(entry, where, ("target", "prefix", "required"))
    target = checked_target(entry["target"], where)
    prefix = checked_text(entry["prefix"], where, MODULE_PREFIX)
    required = tuple(Test(target, checked_text(name, where, TEST_NAME))
                     for name in checked_list(entry["required"], where))
    if not required or any(not test.name.startswith(prefix) for test in required):
        raise SelectionError(f"{where} needs required tests inside {prefix}")
    return Module(target, prefix, required)


def read_group(name, entry):
    where = f"Test group {name}"
    checked_fields(entry, where, ("description",),
                   ("members", "modules", "substrings", "allowed_ignored"))
    members = tuple(read_member(item, where)
                    for item in checked_list(entry.get("members", []), where))
    modules = tuple(read_module(item, where)
                    for item in checked_list(entry.get("modules", []), where))
    substrings = []
    for item in checked_list(entry.get("substrings", []), where):
        checked_fields(item, where, ("target", "text"))
        substrings.append(Substring(checked_target(item["target"], where),
                                    checked_text(item["text"], where, MODULE_PREFIX)))
    exceptions = []
    for item in checked_list(entry.get("allowed_ignored", []), where):
        checked_fields(item, where, ("target", "name", "reason"))
        exceptions.append((read_test(item, where), checked_text(item["reason"], where)))

    if not (members or modules or substrings):
        raise SelectionError(f"{where} selects nothing.")
    named = [member.test for member in members]
    named += [test for module in modules for test in module.required]
    named += [test for test, _ in exceptions]
    reject_duplicates(named, where)
    reject_duplicates([(module.target, module.prefix) for module in modules], where)
    reject_duplicates(substrings, where)
    for member in members:
        if any(member.test.target == module.target and member.test.name.startswith(module.prefix)
               for module in modules):
            raise SelectionError(f"{where} repeats a module test as a member: {member.test}")
    return Group(checked_text(entry["description"], where), members, modules,
                 tuple(substrings), dict(exceptions))


def read_definitions(path):
    try:
        with open(path, "rb", opener=lambda name, flags: os.open(name, flags | os.O_NOFOLLOW)) as source:
            return source.read()
    except OSError as error:
        raise SelectionError(f"Cannot read test group definitions: {error}") from error


def load_definitions(path):
    content = read_definitions(path)
    try:
        document = json.loads(content.decode("utf-8"), object_pairs_hook=unique_object)
    except ValueError as error:
        raise SelectionError(f"Cannot read test group definitions: {error}") from error
    checked_fields(document, "Test group definitions", ("schema", "serial", "groups"))
    if document["schema"] != 1:
        raise SelectionError("Unsupported test group definition schema.")
    serial = tuple(read_member(item, "Serial roster")
                   for item in checked_list(document["serial"], "Serial roster"))
    if not serial:
        raise SelectionError("The serial roster must not be empty.")
    reject_duplicates([member.test.name for member in serial], "Serial roster")
    if not isinstance(document["groups"], dict) or not document["groups"]:
        raise SelectionError("Test group definitions must name at least one group.")
    return Definitions(content, serial, {name: read_group(name, entry)
                                         for name, entry in document["groups"].items()})


def parse_listing(stdout):
    if not stdout.endswith("\n"):
        raise SelectionError("The test listing ended with a partial line.")
    names, totals = [], []
    for line in stdout.split("\n"):
        if entry := LISTED_TEST.fullmatch(line):
            names.append(entry[1])
        elif total := LISTED_TOTAL.fullmatch(line):
            totals.append(int(total[1]))
        elif line.strip():
            raise SelectionError(f"Unexpected line in the test listing: {line!r}")
    if totals != [len(names)]:
        raise SelectionError(f"The test listing is incomplete. Found {len(names)} names and totals {totals}.")
    reject_duplicates(names, "Test listing")
    return tuple(names)


def reconcile_results(stdout, expected, listed_count):
    """Require one unambiguous pass per expected test and return libtest's own duration."""
    if not stdout.endswith("\n"):
        raise SelectionError("Test output ended with a partial line.")
    passed, started, summaries = [], [], []
    for line in stdout.split("\n"):
        if result := PASSED_TEST.fullmatch(line):
            passed.append(result[1])
        elif TEST_STATUS.search(line):
            raise SelectionError(f"Ambiguous or unsuccessful test result: {line!r}")
        elif total := STARTED_TOTAL.fullmatch(line):
            started.append(int(total[1]))
        elif summary := SUMMARY.fullmatch(line):
            summaries.append(summary)
    reject_duplicates(passed, "Test output")
    if missing := sorted(set(expected) - set(passed)):
        raise SelectionError(f"No result for: {', '.join(missing)}")
    if unexpected := sorted(set(passed) - set(expected)):
        raise SelectionError(f"Unexpected result for: {', '.join(unexpected)}")
    count = len(expected)
    totals = [tuple(map(int, summary.groups()[:5])) for summary in summaries]
    if started != [count] or totals != [(count, 0, 0, 0, listed_count - count)]:
        raise SelectionError(f"Test totals do not match the {count} selected tests. "
                             f"Started {started}, summaries {totals}.")
    return float(summaries[0][6])


def require_active(test, listings):
    listing = listings[test.target]
    if test.name not in listing.names:
        raise SelectionError(f"Required test is missing: {test}")
    if test.name in listing.ignored:
        raise SelectionError(f"Required test is ignored: {test}")


def validate_serial(tests, listings):
    for test in tests:
        require_active(test, listings)
        # Broad --skip arguments apply to every target.
        owners = [target for target, listing in listings.items() if test.name in listing.names]
        if owners != [test.target]:
            raise SelectionError(f"Serial test name is shared by targets: {test.name}")


def resolve_group(name, group, listings, system):
    chosen, candidates, excluded, matches = set(), set(), {}, {}
    for member in group.members:
        if member.applies_to(system):
            require_active(member.test, listings)
            chosen.add(member.test)
        else:
            excluded[member.test] = f"runs only on {member.platform}"
    for module in group.modules:
        for test in module.required:
            require_active(test, listings)
        candidates.update(Test(module.target, found) for found in listings[module.target].names
                          if found.startswith(module.prefix))
    for target, text in group.substrings:
        found = [listed for listed in listings[target].names if text in listed]
        if not found:
            raise SelectionError(f"Test group {name} matched nothing for {text} in {target}.")
        candidates.update(Test(target, listed) for listed in found)
        nested = [listed for listed in found if not listed.startswith(text)]
        matches[f"{target} {text}"] = {"rooted": len(found) - len(nested), "nested": nested}
    for test in group.allowed_ignored:
        if test.name not in listings[test.target].ignored:
            raise SelectionError(f"Test group {name} permits an ignored test that is missing or active: {test}")
    for test in sorted(candidates):
        if test.name not in listings[test.target].ignored:
            chosen.add(test)
        elif test in group.allowed_ignored:
            excluded[test] = f"ignored: {group.allowed_ignored[test]}"
        else:
            raise SelectionError(f"Test group {name} matched an undeclared ignored test: {test}")
    if not chosen:
        raise SelectionError(f"Test group {name} has no test to run on {system}.")
    return Selection(frozenset(chosen), excluded, matches)


def make_batches(tests, serial):
    """Split tests into parallel batches followed by serial ones, omitting empty batches."""
    batches = []
    for isolated in (False, True):
        for target in TARGETS:
            names = tuple(sorted(test.name for test in tests
                                 if test.target == target and (test in serial) == isolated))
            if names:
                batches.append(Batch(target, isolated, names))
    return batches


def broad_command(serial):
    skips = [argument for test in serial for argument in ("--skip", test.name)]
    return ["cargo", "test", "--locked", "--no-fail-fast", "--", "--exact", *skips]


def input_digest(root, definitions_content):
    paths = [root / name for name in INPUT_FILES if (root / name).exists()]
    for folder in INPUT_FOLDERS:
        for directory, folders, files in os.walk(root / folder):
            folders[:] = [name for name in folders if name != "__pycache__"]
            paths += [Path(directory, name) for name in files
                      if name != ".DS_Store" and not name.endswith(".pyc")]
            paths += [Path(directory, name) for name in folders if Path(directory, name).is_symlink()]
    digest = hashlib.sha256(hashlib.sha256(definitions_content).digest())
    for path in sorted(paths):
        linked = path.is_symlink()
        content = os.fsencode(os.readlink(path)) if linked else path.read_bytes()
        entry = [str(path.relative_to(root)), linked, hashlib.sha256(content).hexdigest()]
        digest.update(json.dumps(entry).encode())
    return digest.hexdigest()


def evidence_folder(root):
    folder = root / ".local" / "test-groups"
    for directory in (folder.parent, folder):
        if directory.is_symlink():
            raise SelectionError(f"Evidence folder must not be a symlink: {directory}")
        directory.mkdir(exist_ok=True)
    return folder


def write_json(path, value):
    with tempfile.NamedTemporaryFile("w", dir=path.parent, prefix=f".{path.name}-",
                                     encoding="utf-8", delete=False) as output:
        json.dump(value, output, indent=2, sort_keys=True)
        output.write("\n")
    os.replace(output.name, path)


def read_inventory(path):
    """Return the earlier names by target. The comparison is informational, so tolerate damage."""
    if path.is_symlink() or not path.is_file():
        return {}
    try:
        stored = json.loads(path.read_text(encoding="utf-8"))
        return {target: {kind: [str(name) for name in stored[target][kind]]
                         for kind in ("names", "ignored")}
                for target in TARGETS if target in stored}
    except (OSError, ValueError, KeyError, TypeError):
        print("The earlier local inventory is unreadable and will be replaced.", flush=True)
        return {}


def compare_inventory(prior, listings):
    comparison = {}
    for target, listing in listings.items():
        if target not in prior:
            comparison[target] = "first use"
            continue
        names, ignored = set(prior[target]["names"]), set(prior[target]["ignored"])
        comparison[target] = {
            "added": sorted(set(listing.names) - names),
            "removed": sorted(names - set(listing.names)),
            "ignore_changed": sorted((listing.ignored ^ ignored) & names & set(listing.names)),
        }
    return comparison


class Attempt:
    """One invocation with its own evidence folder. Nothing reads it back as a result."""

    def __init__(self, root, definitions_path, arguments):
        self.root = root
        self.definitions_path = definitions_path
        self.folder = evidence_folder(root)
        self.directory = Path(tempfile.mkdtemp(
            prefix=time.strftime("%Y%m%dT%H%M%SZ-", time.gmtime()), dir=self.folder))
        self.record = {"schema": 1, "arguments": arguments, "status": "incomplete",
                       "started_at": time.time(), "commands": []}
        self.save()

    def save(self, **changes):
        self.record.update(changes)
        write_json(self.directory / "record.json", self.record)

    def execute(self, phase, command, **streams):
        started = time.monotonic()
        code = subprocess.run(command, cwd=self.root, **streams).returncode
        entry = {"phase": phase, "command": command, "exit_code": code,
                 "seconds": round(time.monotonic() - started, 3)}
        self.record["commands"].append(entry)
        self.save()
        return entry

    def stream(self, phase, command):
        entry = self.execute(phase, command)
        if entry["exit_code"]:
            raise SelectionError(f"Cargo exited with {entry['exit_code']} during {phase}.")

    def capture(self, phase, command, inspect):
        """Keep stdout separate from stderr and show both only when the phase fails."""
        output, errors = (self.directory / f"{phase}.{name}" for name in ("stdout", "stderr"))
        with output.open("xb") as stdout, errors.open("xb") as stderr:
            entry = self.execute(phase, command, stdout=stdout, stderr=stderr)
        try:
            if entry["exit_code"]:
                raise SelectionError(f"Cargo exited with {entry['exit_code']} during {phase}.")
            return inspect(output.read_text(encoding="utf-8", errors="replace"))
        except SelectionError:
            for path in (output, errors):
                sys.stderr.write(path.read_text(encoding="utf-8", errors="replace"))
            sys.stderr.flush()
            raise

    def tool_version(self, tool):
        result = subprocess.run([tool, "--version", "--verbose"], cwd=self.root,
                                stdout=subprocess.PIPE, check=True)
        return result.stdout.decode("utf-8", "replace").strip()

    def record_configuration(self, inputs, system, targets):
        self.save(
            inputs_sha256=inputs, targets=targets,
            platform={"system": system, "machine": platform.machine()},
            toolchain={tool: self.tool_version(tool) for tool in ("cargo", "rustc")},
            build_settings={name: os.environ[name] for name in BUILD_SETTINGS if name in os.environ},
            build_cache_present=Path(
                self.root, os.environ.get("CARGO_TARGET_DIR", "target"), "debug").is_dir(),
            parallel_test_threads=os.environ.get("RUST_TEST_THREADS", "libtest default"))

    def discover(self, target):
        command = ["cargo", "test", "--locked", *TARGETS[target], "--", "--list"]
        names = self.capture(f"list-{target}", command, parse_listing)
        ignored = self.capture(f"list-{target}-ignored", [*command, "--ignored"], parse_listing)
        if not set(ignored) <= set(names):
            raise SelectionError(f"The ignored listing for {target} names unlisted tests.")
        return Listing(names, frozenset(ignored))

    def require_inputs(self, expected):
        if input_digest(self.root, read_definitions(self.definitions_path)) != expected:
            raise SelectionError("Source, test or build inputs changed during this attempt. Run it again.")

    def report_inventory(self, listings):
        path = self.folder / "inventory.json"
        prior = read_inventory(path)
        comparison = compare_inventory(prior, listings)
        current = {target: {"names": listing.names, "ignored": sorted(listing.ignored)}
                   for target, listing in listings.items()}
        self.save(inventory=current, inventory_comparison=comparison)
        write_json(path, {**prior, **current})
        for target, change in comparison.items():
            if change == "first use":
                print(f"Inventory {target}: first use, no earlier local listing to compare.", flush=True)
                continue
            print(f"Inventory {target}: " + ", ".join(
                f"{len(names)} {kind.replace('_', ' ')}" for kind, names in change.items()), flush=True)
            for kind in ("removed", "ignore_changed"):
                for name in change[kind]:
                    print(f"  {kind.replace('_', ' ')}: {name}", flush=True)

    def run_batches(self, batches, listings, inputs):
        for batch in batches:
            print(f"Running {len(batch.names)} {batch.label} tests. "
                  f"Output: {self.directory.relative_to(self.root)}/{batch.label}.stdout", flush=True)
            duration = self.capture(
                batch.label, batch.command(),
                lambda stdout: reconcile_results(stdout, batch.names, len(listings[batch.target].names)))
            self.record["commands"][-1]["libtest_seconds"] = duration
            self.require_inputs(inputs)
            self.save()


def report_selection(attempt, selections, batches, show_names):
    owners = {}
    for name, selection in selections.items():
        for test in selection.tests:
            owners.setdefault(test, []).append(name)
    overlaps = {str(test): names for test, names in sorted(owners.items()) if len(names) > 1}
    excluded = {name: {str(test): reason for test, reason in selection.excluded.items()}
                for name, selection in selections.items()}
    matches = {name: selection.matches for name, selection in selections.items()}
    attempt.save(selected={name: sorted(map(str, selection.tests))
                           for name, selection in selections.items()},
                 overlaps=overlaps, excluded=excluded, substring_matches=matches)
    for name, selection in selections.items():
        print(f"{name}: {len(selection.tests)} tests", flush=True)
        for test, reason in excluded[name].items():
            print(f"  excluded {test} ({reason})", flush=True)
        for text, match in selection.matches.items():
            print(f"  {text} matches {match['rooted']} rooted and {len(match['nested'])} nested tests", flush=True)
            for nested in match["nested"] if show_names else ():
                print(f"    nested {nested}", flush=True)
    for test, names in overlaps.items():
        print(f"Overlap, runs once: {test} ({', '.join(names)})", flush=True)
    report_batches(batches, show_names)


def report_batches(batches, show_names):
    for batch in batches:
        print(f"{batch.label}: {len(batch.names)} tests", flush=True)
        for name in batch.names if show_names or batch.serial else ():
            print(f"  {name}", flush=True)


def perform(attempt, options, definitions, requested):
    system = platform.system()
    serial = [member.test for member in definitions.serial if member.applies_to(system)]
    if not serial:
        raise SelectionError(f"The serial roster has no test for {system}.")
    needed = ({test.target for test in serial} if options.broad
              else set().union(*(group.targets() for group in requested.values())))
    targets = [target for target in TARGETS if target in needed]
    inputs = input_digest(attempt.root, definitions.content)
    attempt.record_configuration(inputs, system, targets)

    attempt.stream("compile", ["cargo", "test", "--locked", "--no-run",
                               *(argument for target in targets for argument in TARGETS[target])])
    listings = {target: attempt.discover(target) for target in targets}
    attempt.require_inputs(inputs)
    attempt.report_inventory(listings)
    validate_serial([test for test in serial if test.target in listings], listings)

    planning = options.operation == "plan"
    if options.broad:
        batches = make_batches(serial, set(serial))
        print(f"Broad: every Cargo target and doctest except {len(serial)} serial tests", flush=True)
        report_batches(batches, planning)
    else:
        selections = {name: resolve_group(name, group, listings, system)
                      for name, group in requested.items()}
        tests = frozenset().union(*(selection.tests for selection in selections.values()))
        batches = make_batches(tests, set(serial))
        report_selection(attempt, selections, batches, planning)
    attempt.save(batches=[{"label": batch.label, "names": batch.names,
                           "threads": 1 if batch.serial else attempt.record["parallel_test_threads"]}
                          for batch in batches])
    attempt.require_inputs(inputs)
    if planning:
        attempt.save(status="planned")
        return
    if options.broad:
        attempt.stream("broad-compile-and-execution", broad_command(serial))
        attempt.require_inputs(inputs)
    attempt.run_batches(batches, listings, inputs)
    attempt.save(status="passed")


class SingleUse(argparse.Action):
    """Refuse a repeated option, which argparse would otherwise overwrite."""

    def __call__(self, parser, namespace, values, option_string=None):
        if getattr(namespace, self.dest) is not None:
            raise argparse.ArgumentError(self, "may be given only once")
        setattr(namespace, self.dest, values)


def parse_arguments(arguments, definitions):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("operation", choices=("plan", "run"))
    parser.add_argument("groups", nargs="*", metavar="group",
                        help=f"named groups: {', '.join(definitions.groups)}")
    parser.add_argument("--target", action=SingleUse, choices=tuple(TARGETS),
                        help="Cargo target for --exact")
    parser.add_argument("--exact", action=SingleUse, nargs="+", metavar="name",
                        help="fully qualified test names")
    parser.add_argument("--broad", action="store_true",
                        help="every Cargo target, then the serial roster")
    options = parser.parse_args(arguments)
    if sum((bool(options.groups), bool(options.exact), options.broad)) != 1:
        parser.error("Choose named groups, --target with --exact, or --broad.")
    if bool(options.target) != bool(options.exact):
        parser.error("Use --target and --exact together.")
    if unknown := [name for name in options.groups if name not in definitions.groups]:
        parser.error(f"Unknown test group: {', '.join(unknown)}")
    if invalid := [name for name in options.exact or () if not TEST_NAME.fullmatch(name)]:
        parser.error(f"Not a fully qualified test name: {', '.join(invalid)}")
    if repeated := duplicates([*options.groups, *(options.exact or ())]):
        parser.error(f"Selected more than once: {', '.join(repeated)}")
    return options


def requested_groups(options, definitions):
    if options.exact:
        members = tuple(Member(Test(options.target, name)) for name in options.exact)
        return {"exact": Group("Tests named on the command line", members)}
    return {name: definitions.groups[name] for name in options.groups}


def main(arguments=None, root=ROOT, definitions_path=DEFINITIONS):
    arguments = sys.argv[1:] if arguments is None else arguments
    try:
        definitions = load_definitions(definitions_path)
        options = parse_arguments(arguments, definitions)
        attempt = Attempt(root, definitions_path, arguments)
    except (SelectionError, OSError) as error:
        print(f"Test selection failed: {error}", file=sys.stderr)
        return 1
    location = attempt.directory.relative_to(root)
    try:
        perform(attempt, options, definitions, requested_groups(options, definitions))
    except (SelectionError, OSError, subprocess.SubprocessError) as error:
        attempt.save(status="failed", error=str(error))
        print(f"Test selection failed: {error}\nEvidence: {location}", file=sys.stderr)
        return 1
    for entry in attempt.record["commands"]:
        print(f"{entry['phase']}: {entry['seconds']}s", flush=True)
    outcome = "Planned only, no tests ran." if options.operation == "plan" else "Requested Rust tests passed."
    print(f"{outcome} This step alone is not release qualification.\nEvidence: {location}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
