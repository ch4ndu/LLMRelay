#!/usr/bin/env python3
"""Check TRIP task storage, or prepare it before the first authorized write."""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

RUNTIME = ".local/trip-explorer"
RULE = f"/{RUNTIME}/"
RECORDS = ("report.md", "report.html", "context.md")


def _git(project: Path, *args: str, data: bytes | None = None) -> subprocess.CompletedProcess:
    try:
        return subprocess.run(["git", "-C", str(project), *args], input=data, capture_output=True, timeout=5)
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(f"Timed out checking task storage with git {args[0]}") from error


def repository(path: Path) -> Path:
    project = path.resolve(strict=True)
    top = _git(project, "rev-parse", "--show-toplevel")
    if (top.returncode or not top.stdout.strip() or project == project.parent
            or Path(os.fsdecode(top.stdout).rstrip("\n")).resolve(strict=True) != project):
        raise RuntimeError("--project must be the Git repository root")
    return project


def reject_tracked(project: Path) -> None:
    # check-ignore alone can miss tracked children of an ignored directory.
    tracked = _git(project, "ls-files", "-z", "--", RUNTIME)
    if tracked.returncode:
        raise RuntimeError(f"Cannot check tracked files under {RUNTIME}/")
    if tracked.stdout:
        raise RuntimeError(f"Git tracks files under {RUNTIME}/. Resolve the conflict before writing.")


def _target(project: Path, context_id: str | None) -> Path:
    root = project / RUNTIME
    target = root
    if context_id is not None:
        if (not context_id or Path(context_id).name != context_id or context_id.casefold() in (".", "..", ".runner-staging")
                or "/" in context_id or "\\" in context_id):
            raise RuntimeError("context ID must be one non-reserved directory name")
        target = root / context_id
    for path in (root.parent, root, root / ".runner-staging", target):
        if path.is_symlink() or (path.exists() and not path.is_dir()):
            raise RuntimeError(f"Expected a directory without symlinks: {path}")
    for name in RECORDS:
        path = target / name
        if path.is_symlink() or (path.exists() and not path.is_file()):
            raise RuntimeError(f"Unsafe task record: {path}")
    reject_tracked(project)
    parent = target
    while not parent.exists():
        parent = parent.parent
    if not os.access(parent, os.W_OK | os.X_OK):
        raise RuntimeError(f"Runtime storage is not writable: {parent}")
    return target


def unignored(project: Path, paths: list[str]) -> list[str]:
    checked = _git(project, "check-ignore", "--verbose", "-z", "--stdin",
                   data=b"\0".join(map(os.fsencode, paths)) + b"\0")
    if checked.returncode not in (0, 1):
        raise RuntimeError(f"Cannot verify Git ignore coverage for {RUNTIME}/")
    # Verbose output can include negated matches. Only positive patterns establish coverage.
    fields = checked.stdout.split(b"\0")
    ignored = {path for pattern, path in zip(fields[2::4], fields[3::4])
               if pattern and not pattern.startswith(b"!")}
    return [path for path in paths if os.fsencode(path) not in ignored]


def _exposed(project: Path, target: Path) -> list[str]:
    # A pattern like "trip-explorer/**" may match the trailing slash but expose a report.
    paths = [RUNTIME + "/"]
    if (project / RUNTIME).is_dir():
        paths.append(RUNTIME)
    paths.extend((target / name).relative_to(project).as_posix() for name in RECORDS)
    return unignored(project, paths)


def _ensure_excluded(project: Path, target: Path) -> None:
    if not _exposed(project, target):
        return
    # Linked worktrees share info/exclude. Ask Git instead of assuming .git is a directory.
    location = _git(project, "rev-parse", "--git-path", "info/exclude")
    if location.returncode or not location.stdout.strip():
        raise RuntimeError("Cannot locate Git's repository exclude file")
    exclude = project / os.fsdecode(location.stdout).rstrip("\n")
    if any(p.is_symlink() for p in (project / ".git", exclude.parent, exclude)):
        raise RuntimeError(f"Refusing to update a symlinked Git exclude path: {exclude}")
    if exclude.exists() and (not exclude.is_file() or exclude.stat().st_nlink != 1):
        raise RuntimeError(f"Expected a regular, unshared Git exclude file: {exclude}")
    exclude.parent.mkdir(exist_ok=True)
    with exclude.open("a+b") as stream:
        stream.seek(0)
        existing = stream.read()
        if RULE.encode() in existing.splitlines():
            raise RuntimeError(f"An existing Git rule overrides {RULE}")
        separator = b"\n" if existing and not existing.endswith(b"\n") else b""
        addition = separator + RULE.encode() + b"\n"
        stream.write(addition)
        stream.flush()
        try:
            exposed = _exposed(project, target)
            if exposed:
                raise RuntimeError(f"Git still exposes {exposed[0]}. Check for conflicting ignore rules.")
        except (RuntimeError, OSError):
            # Undo only our own append, and only if no other writer changed the file.
            stream.seek(0)
            if stream.read() == existing + addition:
                stream.truncate(len(existing))
            raise


def ensure_local_ignore(project: Path) -> None:
    """Installer entry point. Defer directory creation until a task needs it."""
    _ensure_excluded(project, _target(project, None))


def check_local_ignore(project: Path, context_id: str | None = None) -> Path:
    """Check safety without creating storage. Installation can precede the first task."""
    target = _target(project, context_id)
    exposed = _exposed(project, target)
    if exposed:
        raise RuntimeError(f"Git does not ignore {exposed[0]}")
    return target


def prepare_runtime(project: Path, context_id: str | None = None) -> Path:
    project = repository(project)
    target = _target(project, context_id)
    _ensure_excluded(project, target)
    root = project / RUNTIME
    if not root.exists():
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        # Git can distinguish the directory itself from a wildcard over its contents now.
        _ensure_excluded(project, target)
    if target != root:
        target.mkdir(mode=0o700, exist_ok=True)
    return target


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True, type=Path)
    parser.add_argument("--context-id")
    parser.add_argument("--prepare", action="store_true", help="Allow local exclusion and directory creation")
    args = parser.parse_args()
    try:
        if args.prepare:
            target = prepare_runtime(args.project, args.context_id)
        else:
            project = repository(args.project)
            target = check_local_ignore(project, args.context_id)
            if not target.is_dir():
                raise RuntimeError(f"Storage needs preparation before writing: {target}")
        print(target)
        return 0
    except (OSError, RuntimeError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
