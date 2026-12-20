"""Exercise a disposable release service, including restart after macOS clears /private/tmp."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def remove_stopped_sockets(directory):
    # Only called after quit confirms process exit and status confirms stopped intent.
    fd = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY)
    try:
        info = os.fstat(fd)
        require(info.st_uid == os.geteuid() and stat.S_IMODE(info.st_mode) == 0o700,
                f"Unexpected socket directory owner or permissions at {directory}")
        entries = os.listdir(fd)
        for name in entries:
            item = os.stat(name, dir_fd=fd, follow_symlinks=False)
            require(name in ("control.sock", "role.sock") and stat.S_ISSOCK(item.st_mode)
                    and item.st_uid == os.geteuid(), f"Unexpected socket entry {directory / name}")
        for name in entries:
            os.unlink(name, dir_fd=fd)
        require(os.path.samestat(info, directory.lstat()), "Socket directory changed")
        directory.rmdir()
    finally:
        os.close(fd)


def exercise(binary, instance):
    key = hashlib.sha256(os.fsencode(instance)).hexdigest()
    sockets = Path("/private/tmp") / f"agenticjira-{key[:20]}"
    require(not os.path.lexists(sockets), f"Socket path already exists at {sockets}")

    command = [binary, "service", "--data-dir", instance, "--expected-instance-key", key]
    executable_hash = hashlib.sha256(binary.read_bytes()).hexdigest()

    def service(action):
        reply = json.loads(subprocess.check_output(
            [*command, action], stdin=subprocess.DEVNULL, timeout=60))
        require(reply["instance_key"] == key, f"{action} returned another instance")
        return reply

    def status(action="status", *, installed=True, running=False):
        reply = service(action)
        expected = dict(data_dir=str(instance), installed=installed, login_enabled=False,
                        login_pending=None, pending_installation=False, desired_running=running,
                        observed="running" if running else "offline_or_unavailable")
        for name, value in expected.items():
            require(reply[name] == value, f"{action} returned unexpected {name}={reply[name]!r}")
        require(bool(reply["generation"]) == installed, f"{action} installation mismatch")
        require(reply["installed_executable_sha256"] == (executable_hash if installed else None),
                f"{action} installed executable mismatch")
        require(bool(reply["incarnation"]) == running, f"{action} boot mismatch")
        return reply

    boots = set()

    def run_and_quit(generation):
        start = status("start", running=True)
        boot = start["incarnation"]
        require(start["generation"] == generation, "Installation changed during startup")
        try:
            require(boot not in boots, "Start reused a previous boot")
            boots.add(boot)
            record = json.loads((instance / "run/instance.json").read_text())
            require(record["boot_id"] == boot, "Instance record refers to another boot")
            require(record["address"] == "unix://" + str(sockets / "control.sock"),
                    "The service advertised a different control endpoint")
            require((sockets / "control.sock").is_socket() and (sockets / "role.sock").is_socket(),
                    "One or both private sockets are missing")
            listeners = subprocess.run(
                ["/usr/sbin/lsof", "-nP", "-a", "-p", str(record["pid"]), "-iTCP", "-sTCP:LISTEN"],
                capture_output=True, timeout=10)
            require(listeners.returncode == 1 and not listeners.stdout and not listeners.stderr,
                    "Could not confirm that the native service has no TCP listener")
            require(service("workspace")["incarnation"] == boot, "Workspace boot mismatch")
        finally:
            current = status(running=True)
            require(current["generation"] == generation and current["incarnation"] == boot,
                    "Service changed during startup. Refusing to stop it.")
            require(service("quit")["stopped"] is True, "Unconfirmed quit")
        require(status()["generation"] == generation, "Installation changed during quit")

    require(service("resolve")["bundled_executable_sha256"] == executable_hash,
            "Bundled executable mismatch")
    status(installed=False)
    first = status("install")["generation"]
    run_and_quit(first)
    database = instance / "state" / "agenticjira.sqlite3"
    original = database.stat()
    remove_stopped_sockets(sockets)
    run_and_quit(first)
    remove_stopped_sockets(sockets)
    replacement = status("install")["generation"]
    require(replacement != first, "Replacement kept the previous generation")

    # A bad endpoint makes the child exit after launchd accepts the start.
    # A reliable Start must report the failure and preserve the unexpected file.
    blocked = sockets / "role.sock"
    with blocked.open("x") as file:
        file.write("preserve")
    failure = subprocess.run([*command, "start"], capture_output=True, timeout=60)
    require(failure.returncode != 0 and b"service-error.log" in failure.stderr,
            f"Start missed the child failure: {failure.stderr.decode(errors='replace')}")
    failed = service("status")
    require(failed["startup_state"] == "exited" and not failed["incarnation"],
            "Service exit was not reported")
    require(blocked.read_text() == "preserve", "Startup overwrote a non-socket")
    blocked.unlink()
    run_and_quit(replacement)
    require(service("uninstall")["uninstalled"] is True, "Unconfirmed uninstall")
    status(installed=False)
    require(os.path.samestat(original, database.stat()), "Instance database was replaced")
    remove_stopped_sockets(sockets)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, nargs="?", default=ROOT / "target/release/llmrelay")
    binary = parser.parse_args().binary.resolve(strict=True)
    scratch = ROOT / ".local"
    require(sys.platform == "darwin" and not scratch.is_symlink(), "Expected a local macOS checkout")
    scratch.mkdir(exist_ok=True)
    instance = Path(tempfile.mkdtemp(prefix="startup-", dir=scratch))
    try:
        exercise(binary, instance)
        shutil.rmtree(instance)
    except BaseException:
        key = hashlib.sha256(os.fsencode(instance)).hexdigest()
        command = shlex.join([str(binary), "service", "--data-dir", str(instance),
                              "--expected-instance-key", key])
        print(f"Startup check failed. Inspect {instance} and check ownership before cleanup.\n"
              f"{command} status\n{command} uninstall", file=sys.stderr)
        raise
    print("macOS service installation, socket recovery, replacement and uninstall passed.")


if __name__ == "__main__":
    main()
