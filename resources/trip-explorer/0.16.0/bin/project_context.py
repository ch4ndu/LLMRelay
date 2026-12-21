#!/usr/bin/env python3
"""List current project discovery leads. Review scoped guidance, callers, tests
and actual command definitions manually before selecting any checks.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import stat
import sys
from contextlib import contextmanager

sys.dont_write_bytecode = True
import runtime_storage

CACHE = "project-context.json"
MAX_HINTS = 32
MAX_BYTES = 16384
ROOT_FILES = {
    "guidance": ("AGENTS.override.md", "AGENTS.md", "CLAUDE.md", "GEMINI.md", "CONTRIBUTING.md"),
    "readme": ("README", "README.md", "README.rst", "README.txt"),
    "manifest": ("package.json", "pyproject.toml", "setup.cfg", "requirements.txt",
                 "Cargo.toml", "go.mod", "pom.xml", "Package.swift", "pubspec.yaml"),
    "build": ("Makefile", "CMakeLists.txt", "build.gradle", "build.gradle.kts",
              "settings.gradle", "settings.gradle.kts", "gradlew", "mvnw"),
    "ci": (".gitlab-ci.yml", "azure-pipelines.yml", "Jenkinsfile", ".circleci/config.yml"),
}


def _candidates(project: Path):
    for kind, names in ROOT_FILES.items():
        for name in names:
            if "/" in name and (project / name).parent.is_symlink():
                continue
            yield kind, name
    workflows = project / ".github/workflows"
    if not workflows.parent.is_symlink() and not workflows.is_symlink() and workflows.is_dir():
        for path in sorted(workflows.iterdir()):
            if re.fullmatch(r"[A-Za-z0-9_.-]{1,96}\.ya?ml", path.name):
                yield "ci", path.relative_to(project).as_posix()


def _census(project: Path) -> dict:
    found = {kind: [] for kind in ROOT_FILES}
    for kind, name in _candidates(project):
        path = project / name
        try:
            info = path.lstat()
        except (FileNotFoundError, NotADirectoryError):
            continue
        if stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
            found[kind].append(name)
    return found


@contextmanager
def _directory(project: Path, relative: Path):
    # Pin each directory so a concurrent symlink swap cannot redirect I/O.
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    fd = os.open(project, flags)
    try:
        for part in relative.parts:
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


def _read(directory: int, name: str, limit: int) -> bytes:
    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise RuntimeError("Unsafe file")
        return stream.read(limit + 1)


def _observations(project: Path, found: dict) -> list:
    hints = []
    remaining = MAX_HINTS
    for kind, names in found.items():
        for name in names:
            if not remaining:
                return hints
            remaining -= 1
            source = Path(name)
            with _directory(project, source.parent) as directory:
                data = _read(directory, source.name, 256 * 1024)
            if len(data) <= 256 * 1024:
                hints.append([kind, name, hashlib.sha256(data).hexdigest()])
    return hints


def _storage(project: Path) -> Path:
    root = runtime_storage.check_local_ignore(project)
    if not root.is_dir() or runtime_storage.unignored(project, [f"{runtime_storage.RUNTIME}/{CACHE}"]):
        raise RuntimeError("Cache requires prepared, ignored task storage")
    path = root / CACHE
    try:
        info = path.lstat()
    except FileNotFoundError:
        return path
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise RuntimeError("Unsafe project cache")
    return path


def _matches(directory: int, current: list) -> int:
    # Never use a cached value to select a file to open or a path to display.
    try:
        data = _read(directory, CACHE, MAX_BYTES)
        if len(data) > MAX_BYTES:
            return 0
        obj = json.loads(data)
    except (FileNotFoundError, ValueError, RecursionError):
        return 0
    if type(obj) is not dict or set(obj) != {"version", "hints"} or type(obj["version"]) is not int:
        return 0
    hints = obj["hints"]
    if obj["version"] != 1 or type(hints) is not list or len(hints) > MAX_HINTS:
        return 0
    if any(type(row) is not list or len(row) != 3 or not all(isinstance(s, str) for s in row)
           for row in hints):
        return 0
    return sum(row in hints for row in current)


def _save(project: Path, directory: int, hints: list) -> None:
    if not hints:
        return
    temp = f".context-{secrets.token_hex(12)}"
    fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=directory)
    try:
        with os.fdopen(fd, "w") as stream:
            json.dump({"version": 1, "hints": hints}, stream)
        if not os.path.samestat(os.fstat(directory), _storage(project).parent.stat()):
            raise RuntimeError("Storage changed during refresh")
        os.replace(temp, CACHE, src_dir_fd=directory, dst_dir_fd=directory)
    finally:
        try:
            os.unlink(temp, dir_fd=directory)
        except FileNotFoundError:
            pass


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True, type=Path)
    parser.add_argument("--refresh", action="store_true", help="Replace hints only after write authorization")
    args = parser.parse_args()
    try:
        project = runtime_storage.repository(args.project)
        found = _census(project)
    except (OSError, RuntimeError, ValueError) as error:
        print(f"Discovery failed: {error}. Inspect manually.", file=sys.stderr)
        return 1

    result = {"sources": found, "unchanged": 0}
    try:
        path = _storage(project)
        if args.refresh or path.exists():
            hints = _observations(project, found)
            with _directory(project, Path(runtime_storage.RUNTIME)) as directory:
                result["unchanged"] = _matches(directory, hints)
                if args.refresh:
                    _save(project, directory, hints)
    except (OSError, RuntimeError, ValueError, AttributeError, NotImplementedError):
        print("Cache unavailable. Use current discovery only.", file=sys.stderr)
        if args.refresh:
            print(json.dumps(result))
            return 1
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
