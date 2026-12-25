"""Private qualification history. Only the last attempt for an identity can authorize use."""

from __future__ import annotations

import fcntl
import hashlib
import json
import os
import pwd
import stat
import tempfile
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Iterator


def digest(value: Any) -> str:
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()).hexdigest()


def _directory(project: Path) -> Path:
    try:
        home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    except KeyError as error:
        raise ValueError("no registered user home") from error
    root = home / ".trip-explorer-qualification"
    if (not home.is_absolute() or home.resolve(strict=True) != home or root.is_relative_to(project.resolve())
            or root.is_relative_to(Path(__file__).resolve().parents[1])):
        raise ValueError("capability store requires a canonical home outside the checkout")
    if home.stat().st_uid != os.getuid():
        raise ValueError("unsafe home owner")
    for parent in (home, *home.parents):
        info = parent.stat()
        if info.st_uid not in (0, os.getuid()) or info.st_mode & 0o022:
            raise ValueError("unsafe capability store parent")
    return root


def _private(path: Path, directory: bool = False) -> bool:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    mode = info.st_mode
    valid = stat.S_ISDIR(mode) if directory else stat.S_ISREG(mode) and info.st_nlink == 1
    if not valid or info.st_uid != os.getuid() or stat.S_IMODE(mode) != (0o700 if directory else 0o600):
        raise ValueError("unsafe capability store permissions or link")
    return True


def _unique(items: list) -> dict:
    value = dict(items)
    if len(value) != len(items):
        raise ValueError("conflicting capability store entries")
    return value


def _read(root: Path) -> dict:
    path = root / "capabilities.json"
    if _private(root, True):
        _private(root / "update.lock")
    if not _private(path):
        return {"version": 1, "batches": {}, "history": {}}
    state = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=_unique)
    if (not isinstance(state, dict) or state.get("version") != 1
            or not all(isinstance(state.get(key), dict) for key in ("batches", "history"))):
        raise ValueError("invalid capability store")
    return state


@contextmanager
def _update(project: Path) -> Iterator[dict]:
    root = _directory(project)
    root.mkdir(mode=0o700, exist_ok=True)
    _private(root, True)
    lock = root / "update.lock"
    _private(lock)
    with os.fdopen(os.open(lock, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600), "r+") as stream:
        _private(lock)
        fcntl.flock(stream, fcntl.LOCK_EX)
        state = _read(root)
        yield state
        with tempfile.NamedTemporaryFile(dir=root, mode="w", delete=False) as output:
            path = Path(output.name)
            try:
                json.dump(state, output, sort_keys=True, allow_nan=False)
                output.flush()
                os.fsync(output.fileno())
                os.replace(path, root / "capabilities.json")
            finally:
                path.unlink(missing_ok=True)


def _latest(state: dict, identity: dict) -> dict | None:
    key = digest(identity)
    if key not in state["history"]:
        return None
    history = state["history"][key]
    if not isinstance(history, list) or not history:
        raise ValueError("invalid capability history")
    previous = {}
    for record in history:
        if not isinstance(record, dict) or record.get("identity") != identity or "tested_effort" not in record:
            raise ValueError("invalid capability record")
        approval = record.get("approval")
        result = record.get("result")
        if (not isinstance(approval, str) or not isinstance(state["batches"].get(approval), dict)
                or key in state["batches"][approval] or record.get("attempt") != digest([approval, key])):
            raise ValueError("unknown qualification attempt")
        if result == "pending":
            if (record.get("previous") != previous.get("attempt")
                    or previous.get("result") in ("pending", "ambiguous")
                    or previous.get("approval") == approval):
                raise ValueError("conflicting qualification attempts")
        elif (result not in ("ambiguous", "pass", "fail") or previous.get("result") not in ("pending", "ambiguous")
              or previous["approval"] != approval or previous["tested_effort"] != record["tested_effort"]
              or "observed_effort" not in record):
            raise ValueError("invalid qualification outcome")
        previous = record
    return previous


def latest(project: Path, identity: dict) -> dict | None:
    return _latest(_read(_directory(project)), identity)


def _reservations(state: dict, key: str) -> list[str]:
    return sorted(approval for approval, remaining in state["batches"].items() if key in remaining)


def reservations(project: Path, identity: dict) -> list[str]:
    """Return all approvals still holding this undispatched capability."""
    return _reservations(_read(_directory(project)), digest(identity))


def claim(project: Path, approval: str, preview: dict) -> None:
    """Consume the exact preview once. Each group binds identity, effort and previous attempt."""
    groups = preview.get("groups")
    if (approval != digest(preview) or not isinstance(groups, list) or not groups
            or preview.get("calls") != 2 * len(groups)):
        raise ValueError("approval does not match preview")
    with _update(project) as state:
        if approval in state["batches"]:
            raise ValueError("approval already consumed")
        remaining = {}
        for group in groups:
            identity = group["identity"]
            scope = identity["effort_scope"]
            if not isinstance(scope, list) or group["effort"] not in scope:
                raise ValueError("unapproved effort")
            key = digest(identity)
            prior = _latest(state, identity) or {}
            if (key in remaining or prior.get("attempt") != group["previous"]
                    or prior.get("result") in ("pending", "ambiguous")
                    or (prior.get("result") == "pass" and group.get("supersede") is not True)):
                raise ValueError("duplicate, covered or unresolved capability")
            reserved = _reservations(state, key)
            if reserved != group.get("replaces", []):
                raise ValueError("capability reservations changed after preview")
            # Keep each spent digest and its unrelated groups, even for older batches.
            for old in reserved:
                del state["batches"][old][key]
            remaining[key] = digest(group)
        state["batches"][approval] = remaining


def start(project: Path, approval: str, group: dict) -> str:
    identity = group["identity"]
    key = digest(identity)
    attempt = digest([approval, key])
    with _update(project) as state:
        remaining = state["batches"].get(approval)
        if not isinstance(remaining, dict) or remaining.pop(key, None) != digest(group):
            raise ValueError("unapproved or already dispatched capability")
        prior = _latest(state, identity) or {}
        if prior.get("attempt") != group["previous"]:
            raise ValueError("capability changed after approval")
        state["history"].setdefault(key, []).append(dict(
            identity=identity, approval=approval, previous=group["previous"], attempt=attempt,
            result="pending", tested_effort=group["effort"]))
    return attempt


def finish(project: Path, identity: dict, attempt: str, result: str, *, observed_effort: str | None = None) -> None:
    """Only the original attempt may settle a pending or ambiguous dispatch."""
    with _update(project) as state:
        current = _latest(state, identity)
        if (not current or current["attempt"] != attempt or current["result"] not in ("pending", "ambiguous")
                or result not in ("pass", "fail", "ambiguous")):
            raise ValueError("invalid qualification transition")
        if result == "pass" and observed_effort is not None and observed_effort != current["tested_effort"]:
            raise ValueError("qualification effort mismatch")
        state["history"][digest(identity)].append(dict(current, result=result, observed_effort=observed_effort))
