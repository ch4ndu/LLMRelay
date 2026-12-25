#!/usr/bin/env python3
"""Freeze an entry or review inventory. Compare against its manager-held SHA-256.

Scope JSON requires owned, shared, protected and reviewable lists of literal
root-relative files. Reviewable authorizes disclosure of ALL three versions,
including removed and new text. Leave sensitive files out of that list.
"""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys

sys.dont_write_bytecode = True
from runtime_storage import check_local_ignore, repository, unignored

LIMIT = 8 * 1024 * 1024
GROUPS = ("owned", "shared", "protected")
LAYERS = ("HEAD", "index", "worktree")


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def validate(scope: dict) -> list[str]:
    if not isinstance(scope, dict) or set(scope) != {*GROUPS, "reviewable"}:
        raise ValueError("Expected owned, shared, protected and reviewable")
    for paths in scope.values():
        if not isinstance(paths, list):
            raise ValueError("Expected file lists")
        for name in paths:
            if (not isinstance(name, str) or not name.isprintable() or "\\" in name
                    or any(part.casefold() in ("", ".", "..", ".git", ".local")
                           for part in name.split("/"))):
                raise ValueError(f"Unsafe scope path: {name!r}")
    names = [name for group in GROUPS for name in scope[group]]
    if not names or len(set(map(str.casefold, names))) != len(names):
        raise ValueError("Expected nonempty, disjoint scope")
    if not set(scope["reviewable"]).issubset(names):
        raise ValueError("Reviewable files must be scoped")
    return sorted(names)


def read_file(root: Path, name: str) -> tuple[str, bytes]:
    # Walk via directory descriptors so substituted symlinks cannot redirect reads.
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        *parents, leaf = name.split("/")
        for part in parents:
            child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            os.close(fd)
            fd = child
        info = os.stat(leaf, dir_fd=fd, follow_symlinks=False)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError(f"Expected unshared regular file: {name}")
        with os.fdopen(os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
                               dir_fd=fd), "rb") as stream:
            if info != os.fstat(stream.fileno()):
                raise ValueError(f"Changing input: {name}")
            data = stream.read(LIMIT + 1)
        if len(data) > LIMIT:
            raise ValueError(f"Input too large: {name}")
        return ("100755" if info.st_mode & stat.S_IXUSR else "100644"), data
    finally:
        os.close(fd)


def git(root: Path, *args: str) -> bytes:
    result = subprocess.run(
        ["git", "--no-optional-locks", "--literal-pathspecs", "--no-replace-objects",
         "-c", "core.fsmonitor=false", "-C", str(root), *args],
        capture_output=True, timeout=20, env=dict(os.environ, GIT_NO_LAZY_FETCH="1",
                                                GIT_TERMINAL_PROMPT="0"))
    if result.returncode:
        raise RuntimeError(f"Git {args[0]} failed")
    return result.stdout


def objects(root: Path, names: list[str], head: str = "") -> dict:
    command = ("ls-tree", "-z", head) if head else ("ls-files", "--stage", "-z")
    entries = {}
    for row in git(root, *command, "--", *names).split(b"\0")[:-1]:
        fields, path = row.split(b"\t", 1)
        name = path.decode()
        mode, second, third = fields.decode().split()
        if name not in names or mode not in ("100644", "100755") or (not head and third != "0"):
            raise ValueError(f"Unsupported Git entry: {name!r}")
        entries[name] = mode, third if head else second
    return entries


def blob(root: Path, entry: tuple[str, str]) -> tuple[str, bytes]:
    mode, oid = entry
    if int(git(root, "cat-file", "-s", oid)) > LIMIT:
        raise ValueError("Git blob exceeds packet input limit")
    return mode, git(root, "cat-file", "blob", oid)


def render(name: str, versions: list, authorized: bool, patch: bytearray) -> dict:
    record = {}
    texts = []
    for layer, version in zip(LAYERS, versions):
        record[layer] = None
        lines = []
        if version is not None:
            mode, data = version
            record[layer] = {"mode": mode, "sha256": digest(data)}
            if authorized:
                try:
                    text = data.decode()
                except UnicodeDecodeError:
                    text = "\0"
                if "\0" in text or len(data) > 256 * 1024 or text.count("\n") > 5000:
                    record["omitted"] = "Binary or large input requires separate authorized inspection"
                    authorized = False
                else:
                    lines = text.splitlines(keepends=True)
        texts.append(lines)
    if not authorized:
        record.setdefault("omitted", "Content requires separate disclosure authorization")
        return record
    for i in (0, 1):
        labels = [f"{LAYERS[j]}/{name}" if versions[j] else "/dev/null" for j in (i, i + 1)]
        for line in difflib.unified_diff(texts[i], texts[i + 1], *labels):
            patch.extend(line.encode())
            if not line.endswith("\n"):
                patch.extend(b"\n\\ No newline at end of file\n")
            if len(patch) > LIMIT:
                raise ValueError("Patch exceeds packet limit")
    return record


def snapshot(root: Path, scope: dict) -> tuple[dict, bytes]:
    names = validate(scope)
    head = git(root, "rev-parse", "--verify", "HEAD^{commit}").decode().strip()
    # Status can run clean filters even without a diff. Inventory raw bytes only.
    overrides = []
    for key in git(root, "config", "--name-only", "--list", "-z").split(b"\0"):
        if key.startswith(b"filter.") and key.endswith((b".clean", b".process", b".required")):
            overrides.extend(["-c", os.fsdecode(key) + ("=false" if key.endswith(b".required") else "=")])
    status = git(root, *overrides, "status", "--porcelain=v1", "-z", "--no-renames",
                 "--untracked-files=all", "--ignore-submodules=all")
    inventory = {}
    for row in status.split(b"\0")[:-1]:
        code = row[:2].decode()
        if "U" in code or code in ("AA", "DD"):
            raise ValueError("Resolve merges before freezing")
        inventory[os.fsdecode(row[3:])] = code
    base, index = objects(root, names, head), objects(root, names)
    files = {}
    patch = bytearray()
    for name in names:
        versions = [blob(root, table[name]) if name in table else None for table in (base, index)]
        try:
            work = read_file(root, name)
        except FileNotFoundError:
            work = None
        if work is not None and name not in index and inventory.get(name) != "??":
            raise ValueError(f"Unrecognized or ignored input: {name}")
        files[name] = render(name, [*versions, work], name in scope["reviewable"], patch)
        files[name]["status"] = inventory.get(name)
    return {"head": head, "files": files, "inventory": inventory}, bytes(patch)


def changed(before: dict, after: dict) -> list[str]:
    return sorted(key for key in before.keys() | after.keys() if before.get(key) != after.get(key))


def capture(root: Path, scope: dict) -> tuple[dict, bytes]:
    first, _ = snapshot(root, scope)
    current, patch = snapshot(root, scope)
    if first["head"] != current["head"] or first["files"] != current["files"]:
        raise ValueError("Scoped inputs changed during capture")
    return current, patch


def freeze(root: Path, packet: Path, scope: dict) -> dict:
    """Reserve a new packet directory. Only a complete manifest is a publication."""
    current, patch = capture(root, scope)
    manifest = json.dumps(dict(current, scope=scope, project=str(root),
                               patch="changes.patch", patch_sha256=digest(patch)),
                          sort_keys=True, indent=2).encode()
    if len(manifest) > LIMIT:
        raise ValueError("Inventory exceeds packet limit")
    packet.mkdir(mode=0o700)
    with (packet / "changes.patch").open("xb") as stream:
        stream.write(patch)
    temporary = packet / ".pending"
    with temporary.open("xb") as stream:
        stream.write(manifest)
    os.link(temporary, packet / "manifest.json")
    temporary.unlink()
    return {"packet": str(packet), "sha256": digest(manifest)}


def compare(root: Path, packet: Path, sha256: str, phase: str) -> dict:
    """Only owned changes are permitted at handoff. Frozen evidence permits none."""
    raw = read_file(packet, "manifest.json")[1]
    if digest(raw) != sha256:
        raise ValueError("Manifest digest mismatch")
    saved = json.loads(raw)
    patch = read_file(packet, "changes.patch")[1]
    if saved["project"] != str(root) or digest(patch) != saved["patch_sha256"]:
        raise ValueError("Project or patch mismatch")
    scope = saved["scope"]
    current, _ = capture(root, scope)
    delta = changed(saved["files"], current["files"])
    blocked = sorted(set(delta) - set(scope["owned"])) if phase == "handoff" else delta
    unrelated = changed(saved["inventory"], current["inventory"])
    base_changed = saved["head"] != current["head"]
    return {"phase": phase, "base_changed": base_changed, "changed": delta, "blocked": blocked,
            "unrelated": {p: [saved["inventory"].get(p), current["inventory"].get(p)]
                          for p in unrelated if p not in current["files"]},
            "ok": not (blocked or base_changed)}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", type=Path, required=True)
    parser.add_argument("--context-id", required=True)
    parser.add_argument("--packet", required=True, help="Unique packet ID in prepared task storage")
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("freeze").add_argument("--scope", type=Path, required=True)
    comparison = commands.add_parser("compare")
    comparison.add_argument("--phase", choices=("handoff", "frozen"), required=True)
    comparison.add_argument("--sha256", required=True)
    args = parser.parse_args()
    try:
        if any(key in os.environ for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR")):
            raise ValueError("Unset Git repository overrides")
        if not re.fullmatch(r"[A-Za-z0-9_-]+", args.packet):
            raise ValueError("Invalid packet ID")
        root = repository(args.project)
        task = check_local_ignore(root, args.context_id)
        packet = task / ("candidate-" + args.packet)
        paths = [str((packet / leaf).relative_to(root)) for leaf in ("manifest.json", "changes.patch", ".pending")]
        if not task.is_dir() or packet.is_symlink() or unignored(root, paths):
            raise ValueError("Expected prepared, ignored task storage")
        if args.action == "freeze":
            scope = read_file(args.scope.parent, args.scope.name)[1]
            result = freeze(root, packet, json.loads(scope))
        else:
            result = compare(root, packet, args.sha256, args.phase)
        print(json.dumps(result, sort_keys=True))
        return 0 if result.get("ok", True) else 2
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired, KeyError, TypeError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
