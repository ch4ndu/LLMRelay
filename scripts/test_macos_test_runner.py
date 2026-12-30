"""Controls for the Mac test runner. No case here starts Cargo or Git."""
import contextlib
import io
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import macos_test_runner as runner


CLIENT = "/Developer/usr/bin/git"
NATIVE_TOOLS = {
    "sysctl": "hw.optional.arm64: 1\nsysctl.proc_translated: 0",
    "--version": "git version 2.50.1 (Apple Git-155)",
    "--exec-path": "/Developer/usr/libexec/git-core",
    "--find": CLIENT,
    "-archs": "x86_64 arm64",
    "--verify": "",
}
# The sleeping child inherits the lock descriptor, as a fixture that outlives its test would.
HOLDER = """
import os, subprocess, sys
sys.path.insert(0, sys.argv[1])
import macos_test_runner
macos_test_runner.hold_lock(sys.argv[2], 0)
child = subprocess.Popen(["/bin/sleep", "30"], close_fds=False, stdout=subprocess.DEVNULL)
print(child.pid, flush=True)
os.execv("/bin/sleep", ["sleep", "30"])
"""


class MacTestRunner(unittest.TestCase):
    def test_threads_are_limited_without_changing_the_selection(self):
        for arguments, inherited, threads, kept, listing in (
                (["--exact", "a::b"], None, 2, ["--exact", "a::b"], False),
                (["--exact", "--test-threads=1", "a"], "8", 1, ["--exact", "a"], False),
                (["a", "--test-threads", "2", "--list"], "1", 1, ["a", "--list"], True),
                (["--skip", "--list", "-Z", "--list"], "8", 2, ["--skip", "--list", "-Z", "--list"], False),
                (["--", "--list", "--test-threads=9"], None, 2, ["--", "--list", "--test-threads=9"], False)):
            with self.subTest(arguments=arguments, inherited=inherited):
                launch = runner.plan_launch(arguments, inherited)
                self.assertEqual(launch[:3], ([f"--test-threads={threads}", *kept], listing, threads))
        for arguments, inherited in (
                (["--test-threads=3"], None), (["--test-threads=0"], None), (["--test-threads"], None),
                (["--test-threads=1", "--test-threads", "1"], None), ([], "many"), ([], "")):
            with self.subTest(arguments=arguments, inherited=inherited), self.assertRaises(runner.SafetyError):
                runner.plan_launch(arguments, inherited)
        with patch.dict(os.environ, {"RUST_TEST_THREADS": "4"}), \
                self.assertRaisesRegex(runner.SafetyError, "Cargo changed"):
            runner.main("--group-threads=1", "/target/debug/deps/case")

    def check_tools(self, **changes):
        answers = {**NATIVE_TOOLS, **changes}

        def answer(command, environment):
            return next(reply for key, reply in answers.items() if key in (command[1], Path(command[0]).name))

        with patch.object(runner, "probe", answer), \
                patch.object(runner.platform, "machine", return_value="arm64"):
            return runner.check_tools(runner.test_environment({"PATH": "/legacy/bin"}))

    def test_old_foreign_or_translated_git_is_refused(self):
        self.assertEqual(self.check_tools(), {"git": CLIENT, "git_version": "2.50.1", "architecture": "arm64"})
        for expected, changes in (
                ("Apple Git 2.36", {"--version": "git version 2.33.0 (Apple Git-1)"}),
                ("Apple Git 2.36", {"--version": "git version 2.50.1"}),
                ("different developer tools", {"--find": "/usr/local/bin/git"}),
                ("different developer tools", {"--exec-path": "/usr/local/libexec/git-core"}),
                ("not built for this Mac", {"-archs": "x86_64"}),
                ("Rosetta", {"sysctl": "hw.optional.arm64: 1\nsysctl.proc_translated: 1"})):
            with self.subTest(changes=changes), self.assertRaisesRegex(runner.SafetyError, expected):
                self.check_tools(**changes)

    def test_lock_survives_exec_and_ends_with_its_process(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "tests.lock")
            holder = subprocess.Popen([sys.executable, "-B", "-c", HOLDER, str(Path(__file__).parent), path],
                                      stdout=subprocess.PIPE, text=True)
            self.addCleanup(holder.stdout.close)
            self.addCleanup(holder.wait)
            self.addCleanup(holder.kill)
            child = int(holder.stdout.readline())
            self.addCleanup(os.kill, child, signal.SIGKILL)

            notice = io.StringIO()
            with contextlib.redirect_stderr(notice), self.assertRaisesRegex(runner.SafetyError, "still running"):
                runner.hold_lock(path, 0.3)
            self.assertEqual(notice.getvalue().count("Waiting up to"), 1)

            holder.kill()
            holder.wait()
            os.kill(child, 0)
            runner.hold_lock(path, 0)

            os.chmod(path, 0o644)
            with self.assertRaisesRegex(runner.SafetyError, "private regular file"):
                runner.hold_lock(path, 0)


if __name__ == "__main__":
    unittest.main()
