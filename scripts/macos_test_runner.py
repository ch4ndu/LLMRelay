"""Start one Cargo test harness on macOS with few threads, native Apple Git and a per-user lock."""
import fcntl
from itertools import islice
import os
import platform
import re
import shutil
import signal
import stat
import subprocess
import sys
import time
from typing import NamedTuple


MAX_THREADS = 2
LOCK_WAIT_SECONDS = 5
MINIMUM_GIT = (2, 36)  # Earlier versions run the value of core.fsmonitor=false as a hook program.
SYSTEM_GIT = "/usr/bin/git"
ADMITTED = "Mac test runner admitted: "
APPLE_GIT = re.compile(r"git version ((\d+)\.(\d+)[\d.]*) \(Apple Git-[\d.]+\)")
VALUE_OPTIONS = ("--logfile", "--skip", "--color", "--format", "--shuffle-seed")
SHORT_VALUE_OPTION = re.compile(r"-(?!-)[^Z]*Z")
GROUP_THREADS = "--group-threads="
GROUP_RUNNERS = ("CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER", "CARGO_TARGET_X86_64_APPLE_DARWIN_RUNNER")
# The /usr/bin/python3 shim adds the last five, so the harness must not inherit them either.
TOOL_ROUTING = (*GROUP_RUNNERS, "GIT_EXEC_PATH", "DEVELOPER_DIR", "TOOLCHAINS",
                "SDKROOT", "CPATH", "LIBRARY_PATH", "MANPATH", "__PYVENV_LAUNCHER__")


class SafetyError(Exception):
    pass


class Launch(NamedTuple):
    arguments: list
    listing: bool
    threads: int
    requested: str


def thread_count(value, source):
    if not re.fullmatch(r"[1-9][0-9]*", value):
        raise SafetyError(f"{source} must be a whole number of 1 or more.")
    return int(value)


def plan_launch(arguments, inherited):
    """Apply the thread limit while reading options the way libtest does."""
    kept, explicit, listing = [], [], False
    remaining = iter(arguments)
    for argument in remaining:
        if argument == "--":
            kept += [argument, *remaining]
            break
        name, separator, value = argument.partition("=")
        if name == "--test-threads":
            explicit.append(value if separator else next(remaining, ""))
            continue
        kept.append(argument)
        if argument in VALUE_OPTIONS or SHORT_VALUE_OPTION.fullmatch(argument):
            kept += islice(remaining, 1)
        listing = listing or argument == "--list"

    limits, requested = [MAX_THREADS], []
    if len(explicit) > 1:
        raise SafetyError("Give --test-threads only once.")
    if explicit:
        limits.append(thread_count(explicit[0], "--test-threads"))
        if limits[-1] > MAX_THREADS:
            raise SafetyError(f"Mac tests allow at most --test-threads={MAX_THREADS}.")
        requested.append(f"option {limits[-1]}")
    if inherited is not None:
        limits.append(thread_count(inherited, "RUST_TEST_THREADS"))
        requested.append(f"environment {limits[-1]}")
    threads = min(limits)
    return Launch([f"--test-threads={threads}", *kept], listing, threads,
                  " and ".join(requested) or "default")


def test_environment(inherited):
    environment = {name: value for name, value in inherited.items() if name not in TOOL_ROUTING}
    environment["PATH"] = os.pathsep.join(filter(None, ("/usr/bin", inherited.get("PATH"))))
    return environment


def probe(command, environment):
    try:
        return subprocess.run(command, env=environment, stdin=subprocess.DEVNULL, capture_output=True,
                              encoding="utf-8", timeout=10, check=True).stdout.strip()
    except (OSError, subprocess.SubprocessError, UnicodeDecodeError) as error:
        raise SafetyError(f"The tool check with {command[0]} did not succeed.") from error


def native_architecture(environment):
    facts = dict(line.split(": ", 1) for line in probe(
        ["/usr/sbin/sysctl", "-i", "hw.optional.arm64", "sysctl.proc_translated"],
        environment).splitlines() if ": " in line)
    native = "arm64" if facts.get("hw.optional.arm64") == "1" else "x86_64"
    if facts.get("sysctl.proc_translated", "0") != "0" or platform.machine() != native:
        raise SafetyError("Mac tests cannot run under Rosetta. Use a native terminal and Rust toolchain.")
    return native


def require_native(program, native, environment):
    architectures = probe(["/usr/bin/lipo", "-archs", program], environment).split()
    if not any(architecture.startswith(native) for architecture in architectures):
        raise SafetyError(f"{program} is not built for this Mac ({native}).")


def check_tools(environment):
    """Return the Git that tests will use, or refuse one that is old, foreign or translated."""
    native = native_architecture(environment)
    shim = os.lstat(SYSTEM_GIT)
    if (shutil.which("git", path=environment["PATH"]) != SYSTEM_GIT
            or not stat.S_ISREG(shim.st_mode) or shim.st_uid != 0 or shim.st_mode & 0o022):
        raise SafetyError(f"Mac tests need the system {SYSTEM_GIT}.")

    reported = probe([SYSTEM_GIT, "--version"], environment)
    version = APPLE_GIT.fullmatch(reported)
    if not version or (int(version[2]), int(version[3])) < MINIMUM_GIT:
        raise SafetyError("Mac tests need Apple Git {}.{} or later. Update the Xcode Command Line Tools."
                          .format(*MINIMUM_GIT))

    helpers = os.path.realpath(probe([SYSTEM_GIT, "--exec-path"], environment))
    prefix, separator, rest = helpers.rpartition("/usr/libexec/git-core")
    client = f"{prefix}/usr/bin/git"
    selected = os.path.realpath(probe(["/usr/bin/xcrun", "--find", "git"], environment))
    if not separator or rest or selected != client:
        raise SafetyError("Git and its helpers come from different developer tools. "
                          "Check the folder shown by xcode-select -p.")
    probe(["/usr/bin/codesign", "--verify", "--strict",
           '-R=anchor apple and identifier "com.apple.git"', client], environment)
    if probe([client, "--version"], environment) != reported:
        raise SafetyError(f"{SYSTEM_GIT} does not run the selected developer Git.")
    require_native(client, native, environment)
    return {"git": client, "git_version": version[1], "architecture": native}


def lock_path():
    # TMPDIR and HOME vary between runs, so they cannot name a lock shared by every checkout.
    folder = "/private/tmp"
    details = os.lstat(folder)
    if not stat.S_ISDIR(details.st_mode) or details.st_uid != 0 or not details.st_mode & stat.S_ISVTX:
        raise SafetyError(f"{folder} is not the protected system folder.")
    return f"{folder}/agentpane-rust-tests-{os.geteuid()}.lock"


def hold_lock(path, wait_seconds):
    """Lock until this process ends, including after exec.

    A POSIX lock belongs to the process, so a surviving fixture child cannot keep it as it could with
    flock. Closing any descriptor for this file would release it, so open the file only once.
    """
    descriptor = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    details = os.fstat(descriptor)
    if (not stat.S_ISREG(details.st_mode) or details.st_uid != os.geteuid()
            or details.st_nlink != 1 or stat.S_IMODE(details.st_mode) != 0o600):
        raise SafetyError(f"The test lock is not a private regular file: {path}")
    os.set_inheritable(descriptor, True)
    deadline = time.monotonic() + wait_seconds
    announced = False
    while True:
        try:
            fcntl.lockf(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return
        except BlockingIOError:
            if time.monotonic() >= deadline:
                raise SafetyError("Another Rust test program is still running for this user. "
                                  "Wait for it to finish, then run this command again.") from None
        if not announced:
            print(f"Another Rust test program is running. Waiting up to {wait_seconds} seconds.",
                  file=sys.stderr, flush=True)
            announced = True
        time.sleep(0.1)


def admission(launch, tools):
    return (f"{ADMITTED}{'list' if launch.listing else 'run'}, threads {launch.threads} "
            f"(requested {launch.requested}), Apple Git {tools['git_version']} "
            f"{tools['architecture']} at {tools['git']}")


def main(*arguments):
    inherited = os.environ.get("RUST_TEST_THREADS")
    if arguments[0].startswith(GROUP_THREADS):
        # Cargo passes the same changed value to doctests, which this runner cannot limit.
        if arguments[0] != f"{GROUP_THREADS}{inherited}":
            raise SafetyError("Cargo changed the RUST_TEST_THREADS value set by the test group. "
                              "Remove it from the [env] section of your Cargo configuration.")
        arguments = arguments[1:]
    harness, *options = arguments
    launch = plan_launch(options, inherited)
    environment = test_environment(os.environ)
    tools = check_tools(environment)
    require_native(harness, tools["architecture"], environment)
    if not launch.listing:
        hold_lock(lock_path(), LOCK_WAIT_SECONDS)
    environment["RUST_TEST_THREADS"] = str(launch.threads)
    sys.stderr.write(f"{admission(launch, tools)}\n")
    sys.stderr.flush()
    # Python ignores these signals, and an ignored signal stays ignored after exec.
    for ignored in (signal.SIGPIPE, signal.SIGXFSZ):
        signal.signal(ignored, signal.SIG_DFL)
    os.execve(harness, [harness, *launch.arguments], environment)


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (SafetyError, OSError) as error:
        sys.exit(f"Mac test runner stopped before any test: {error}")
