#!/usr/bin/env python3
"""Read privacy-minimal role status and usage evidence; never control providers."""

from __future__ import annotations

import argparse
import codecs
import datetime as dt
import hashlib
import html
import json
import math
import os
import re
import stat
import sys
import tempfile
import time
import unicodedata
import uuid
from collections import defaultdict
from contextlib import contextmanager, suppress
from pathlib import Path

sys.dont_write_bytecode = True

STATUS_SUFFIX = ".status.json"
RUNNER_STAGING = ".runner-staging"
RESERVED_ROOT_NAMES = (RUNNER_STAGING, "project-context.json")
TOKEN_FIELDS = ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")
MODEL_TOKEN_FIELDS = dict(zip(TOKEN_FIELDS, ("inputTokens", "outputTokens", "cacheReadInputTokens", "cacheCreationInputTokens")))
TOOLS = {"Read", "Grep", "Glob", "Bash", "Edit", "Write", "Agent", "Task", "WebFetch", "WebSearch", "NotebookEdit", "ToolSearch"}
ACTIVITIES = {"init", "assistant", "tool_start", "tool_done", "tool_failed", "tool_progress", "status", "result", "output"}


def nonnegative(value: object, *, integer: bool = False) -> bool:
    if type(value) is int:
        return 0 <= value <= 2**63 - 1
    return not integer and type(value) is float and math.isfinite(value) and 0 <= value <= 2**63 - 1


def numeric_fields(value: object, fields: tuple[str, ...]) -> dict[str, int]:
    return {key: value[key] for key in fields if nonnegative(value.get(key), integer=True)} if isinstance(value, dict) else {}


def claude_usage(event: dict) -> dict:
    """Keep only numeric result metrics, never provider metadata or model-map keys.

    Claude >=2.1.277 restores modelUsage and cost across resumed sessions.
    result.usage covers this invocation's main loop and is kept separately.
    https://code.claude.com/docs/en/agent-sdk/cost-tracking
    """
    usage = {"source": "claude-result", "scope": "session-cumulative", "cost_is_estimate": True}
    cost = event.get("total_cost_usd")
    if nonnegative(cost):
        usage["estimated_cost_usd"] = cost
    models = event.get("modelUsage")
    if isinstance(models, dict) and models:
        totals = {}
        for normalized, provider_field in MODEL_TOKEN_FIELDS.items():
            values = [item.get(provider_field) if isinstance(item, dict) else None for item in models.values()]
            if all(nonnegative(item, integer=True) for item in values) and nonnegative(sum(values), integer=True):
                totals[normalized] = sum(values)
        if totals:
            usage["tokens"] = totals
    main_loop = numeric_fields(event.get("usage"), TOKEN_FIELDS)
    if main_loop:
        usage["main_loop"] = {"scope": "invocation-main-loop", "tokens": main_loop}
    usage["available"] = any(key in usage for key in ("estimated_cost_usd", "tokens", "main_loop"))
    return usage


def unknown_usage() -> dict:
    return {"available": False, "source": "unavailable", "scope": "unknown"}


def atomic_json(path: Path, value: dict, *, exclusive: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = None
    try:
        with tempfile.NamedTemporaryFile("w", encoding="utf-8", dir=path.parent, delete=False) as stream:
            temporary = Path(stream.name)
            json.dump(value, stream, indent=2, sort_keys=True, allow_nan=False)
            stream.write("\n")
        if exclusive:
            # Link publishes the complete record only if the invocation path is still unused.
            os.link(temporary, path)
        else:
            temporary.replace(path)
    finally:
        if temporary is not None and temporary.exists():
            temporary.unlink()


def canonical_uuid(value: str) -> str:
    if not isinstance(value, str) or str(uuid.UUID(value)) != value:
        raise ValueError("expected a canonical UUID")
    return value


def status_path(completion: Path) -> Path:
    return completion.with_name(completion.name + STATUS_SUFFIX)


def runtime_records(root: Path):
    for directory, children, files in os.walk(root):
        current = Path(directory)
        if current == root:
            children[:] = [name for name in children if name.casefold() not in RESERVED_ROOT_NAMES]
            files = [name for name in files if name.casefold() not in RESERVED_ROOT_NAMES]
        for name in files:
            yield current / name


class RuntimeStatus:
    def __init__(self, completion: Path, identity: dict, *, structured_tools: bool, invocation_id: str | None = None):
        self.path = status_path(completion)
        self.started_clock = time.monotonic()
        self.value = {
            "schema_version": 1, "record_type": "trip-role-status", **identity,
            "invocation_id": str(uuid.uuid4()) if invocation_id is None else canonical_uuid(invocation_id),
            "started_at": dt.datetime.now(dt.timezone.utc).isoformat(),
            "state": "started", "first_activity_at": None, "last_activity_at": None,
            "first_activity_seconds": None, "last_activity_seconds": None,
            "last_activity": None, "activity_count": 0, "tool_counts_known": structured_tools,
            "tool_counts": {}, "status_persistence": "ok",
            "delivery_state": "unknown", "dispatched_at": None,
            "provider_exited_at": None, "provider_exit_code": None,
        }
        # A failed initial write prevents launch; later failures never abandon a running child.
        atomic_json(self.path, self.value, exclusive=True)

    def publish(self) -> None:
        try:
            atomic_json(self.path, self.value)
        except OSError:
            if self.value["status_persistence"] != "failed":
                with suppress(OSError):
                    print("[TRIP status] Metadata update failed; inspect the terminal receipt.", file=sys.stderr, flush=True)
            self.value["status_persistence"] = "failed"

    def dispatched(self) -> None:
        self.value.update(delivery_state="dispatched", dispatched_at=dt.datetime.now(dt.timezone.utc).isoformat())
        self.publish()

    def provider_exited(self, returncode: int) -> None:
        self.value.update(delivery_state="exited", provider_exited_at=dt.datetime.now(dt.timezone.utc).isoformat(),
                          provider_exit_code=returncode)
        self.publish()

    def rejected_before_dispatch(self) -> None:
        self.value.update(delivery_state="pre-dispatch-failed")
        self.publish()

    def activity(self, kind: str, tool: str | None = None) -> None:
        if kind not in ACTIVITIES:
            return
        timestamp = dt.datetime.now(dt.timezone.utc).isoformat()
        elapsed = max(0.0, time.monotonic() - self.started_clock)
        self.value.update(state="activity-observed", last_activity_at=timestamp,
                          last_activity_seconds=elapsed, last_activity=kind)
        self.value["activity_count"] += 1
        if self.value["first_activity_at"] is None:
            self.value.update(first_activity_at=timestamp, first_activity_seconds=elapsed)
        if kind in ("tool_start", "tool_done", "tool_failed"):
            name = tool if tool in TOOLS else "other"
            counts = self.value["tool_counts"].setdefault(name, {"started": 0, "completed": 0, "failed": 0})
            counts[{"tool_start": "started", "tool_done": "completed", "tool_failed": "failed"}[kind]] += 1
        self.publish()

    def finish(self, outcome: str) -> dict:
        self.value.update(state=outcome, ended_at=dt.datetime.now(dt.timezone.utc).isoformat(),
                          duration_seconds=max(0.0, time.monotonic() - self.started_clock))
        return {**{key: value for key, value in self.value.items() if key != "state"}, "record_type": "trip-role-completion"}


def read_json(path: Path) -> dict | None:
    try:
        metadata = path.lstat()
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > 1024 * 1024:
            return None
        value = json.loads(path.read_text(encoding="utf-8"))
        return value if isinstance(value, dict) else None
    except (OSError, ValueError, RecursionError):
        return None


def clean_label(value: object) -> str:
    return re.sub(r"[^A-Za-z0-9_.:+/ -]", "?", value[:200]) if isinstance(value, str) else "unknown"


def timestamp(value: object) -> str | None:
    if not isinstance(value, str) or len(value) > 64:
        return None
    try:
        parsed = dt.datetime.fromisoformat(value[:-1] + "+00:00" if value.endswith("Z") else value)
        if parsed.tzinfo is None or parsed.utcoffset() is None:
            return None
        return parsed.astimezone(dt.timezone.utc).isoformat(timespec="microseconds")
    except (ValueError, TypeError, OverflowError):
        return None


def clean_usage(value: object) -> dict:
    if not isinstance(value, dict) or value.get("source") != "claude-result" or value.get("scope") != "session-cumulative":
        return unknown_usage()
    result = {"source": "claude-result", "scope": "session-cumulative", "cost_is_estimate": True}
    if nonnegative(value.get("estimated_cost_usd")):
        result["estimated_cost_usd"] = value["estimated_cost_usd"]
    tokens = numeric_fields(value.get("tokens"), TOKEN_FIELDS)
    if tokens:
        result["tokens"] = tokens
    main = value.get("main_loop")
    if isinstance(main, dict) and main.get("scope") == "invocation-main-loop":
        tokens = numeric_fields(main.get("tokens"), TOKEN_FIELDS)
        if tokens:
            result["main_loop"] = {"scope": "invocation-main-loop", "tokens": tokens}
    result["available"] = any(key in result for key in ("estimated_cost_usd", "tokens", "main_loop"))
    return result


def read_runs(project: Path, task: str | None = None) -> list[dict]:
    project = project.resolve(strict=True)
    root = project / ".local" / "trip-explorer"
    runs = []
    if any(path.is_symlink() for path in (project / ".local", root)) or not root.exists():
        return runs
    if task:
        root = root / task
        if root.is_symlink():
            raise ValueError("invalid task directory")
    statuses, receipts = {}, {}
    # Only bounded JSON objects carrying this runtime's markers become report rows.
    for path in sorted(runtime_records(root)):
        if any(parent.is_symlink() for parent in (path, *path.parents) if parent != project and project in parent.parents):
            continue
        value = read_json(path)
        if not value or type(value.get("schema_version")) is not int or value["schema_version"] != 1 or value.get("project") != str(project):
            continue
        try:
            uuid.UUID(value.get("invocation_id"))
        except (ValueError, TypeError, AttributeError):
            continue
        if path.name.endswith(STATUS_SUFFIX) and value.get("record_type") == "trip-role-status":
            statuses[path.with_name(path.name[:-len(STATUS_SUFFIX)])] = value
        elif value.get("record_type") == "trip-role-completion":
            receipts[path] = value
    for receipt_path in sorted(statuses.keys() | receipts.keys()):
        status = statuses.get(receipt_path)
        receipt = receipts.get(receipt_path)
        identity = status or receipt
        invocation = identity["invocation_id"]
        valid = bool(receipt and receipt.get("record_type") == "trip-role-completion"
                     and type(receipt.get("schema_version")) is int and receipt["schema_version"] == 1
                     and receipt.get("invocation_id") == invocation and receipt.get("project") == str(project)
                     and all(receipt.get(key) == identity.get(key) for key in ("role", "profile", "provider", "adapter", "model"))
                     and receipt.get("status") in ("completed", "failed")
                     and type(receipt.get("exit_code")) is int
                     and (receipt["exit_code"] == 0) == (receipt["status"] == "completed"))
        source = receipt if valid else status
        if source is None:
            continue
        run = {key: clean_label(source.get(key)) for key in ("role", "profile", "provider", "adapter", "model")}
        run.update(invocation_id=invocation, completion_file=str(receipt_path), status_file=str(status_path(receipt_path)),
                   status=receipt["status"] if valid else "unknown", completion_authoritative=valid,
                   last_observed_state=clean_label(status.get("state")) if status else "status-file-unavailable")
        for key in ("started_at", "ended_at", "first_activity_at", "last_activity_at"):
            run[key] = timestamp(source.get(key))
        run["dispatched_at"] = timestamp(source.get("dispatched_at"))
        run["provider_exited_at"] = timestamp(source.get("provider_exited_at"))
        run["provider_exit_code"] = None
        run["delivery_state"] = "unknown"
        if (valid and source.get("status_persistence") != "failed" and run["dispatched_at"]
                and source.get("delivery_state") in ("dispatched", "exited")):
            run["delivery_state"] = "dispatched"
            if (source["delivery_state"] == "exited" and run["provider_exited_at"]
                    and type(source.get("provider_exit_code")) is int):
                run["delivery_state"] = "exited"
                run["provider_exit_code"] = source["provider_exit_code"]
        elif (valid and receipt["status"] == "failed" and source.get("status_persistence") == "ok"
              and source.get("delivery_state") == "pre-dispatch-failed"
              and source.get("dispatched_at") is None and source.get("provider_exited_at") is None
              and source.get("provider_exit_code") is None):
            run["delivery_state"] = "pre-dispatch-failed"
        run["runner_exit_code"] = receipt["exit_code"] if valid else None
        run["status_persistence"] = source.get("status_persistence") if source.get("status_persistence") in ("ok", "failed") else "unknown"
        if not valid or run["status_persistence"] == "failed":
            run["guidance"] = "Delivery recovery is ambiguous. Inspect the original attempt before taking action."
        elif run["delivery_state"] == "unknown":
            run["guidance"] = "Completion receipt verified. Provider delivery was not established."
        else:
            run["guidance"] = "Completion receipt verified. Verify result provenance before inspecting any assessment."
        activity = source.get("last_activity")
        run["last_activity"] = activity if isinstance(activity, str) and activity in ACTIVITIES else None
        for key in ("duration_seconds", "first_activity_seconds", "last_activity_seconds", "activity_count"):
            run[key] = source.get(key) if nonnegative(source.get(key)) else None
        if not valid:
            run["duration_seconds"] = None
        counts = source.get("tool_counts", {})
        run["tool_counts_known"] = source.get("tool_counts_known") is True
        run["tool_counts"] = {name: numeric_fields(value, ("started", "completed", "failed")) for name, value in counts.items() if name in TOOLS | {"other"}} if isinstance(counts, dict) else {}
        run["usage"] = clean_usage(receipt.get("usage")) if valid else unknown_usage()
        run["native_session_id"] = None
        if valid:
            try:
                run["native_session_id"] = str(uuid.UUID(receipt.get("native_session_id")))
            except (ValueError, TypeError, AttributeError):
                pass
        runs.append(run)
    return runs


def aggregate(runs: list[dict]) -> dict:
    groups: dict[tuple, dict] = {}
    seen = set()
    sessions = defaultdict(list)
    for run in runs:
        if run["invocation_id"] in seen:
            continue
        seen.add(run["invocation_id"])
        key = tuple(run[name] for name in ("role", "profile", "provider"))
        group = groups.setdefault(key, {"role": key[0], "profile": key[1], "provider": key[2], "invocations": 0,
            "completed": 0, "failed": 0, "unknown": 0, "duration_seconds": 0.0, "duration_known": 0,
            "activity_count": 0, "activity_known": 0, "usage_invocations_known": 0,
            "session_usage_snapshots": 0, "estimated_cost_usd": 0.0, "cost_sessions_known": 0,
            "tokens": {field: 0 for field in TOKEN_FIELDS}, "token_sessions_known": {field: 0 for field in TOKEN_FIELDS},
            "main_loop_tokens": {field: 0 for field in TOKEN_FIELDS}, "main_loop_invocations_known": {field: 0 for field in TOKEN_FIELDS}})
        group["invocations"] += 1
        group[run["status"]] += 1
        for source, total, coverage in (("duration_seconds", "duration_seconds", "duration_known"), ("activity_count", "activity_count", "activity_known")):
            if nonnegative(run.get(source)):
                group[total] += run[source]
                group[coverage] += 1
        usage = clean_usage(run.get("usage"))
        if usage["available"]:
            group["usage_invocations_known"] += 1
        for field, value in usage.get("main_loop", {}).get("tokens", {}).items():
            group["main_loop_tokens"][field] += value
            group["main_loop_invocations_known"][field] += 1
        if run.get("native_session_id"):
            sessions[(run["provider"], run["native_session_id"])].append((key, run, usage))
    ambiguous_sessions = 0
    unavailable_sessions = 0
    for values in sessions.values():
        identities = {key for key, _, _ in values}
        # A session reused across groups cannot be attributed to any one role without inventing deltas.
        if len(identities) != 1:
            ambiguous_sessions += 1
            continue
        endings = [timestamp(item[1].get("ended_at")) for item in values]
        # Missing/invalid dates or a tie cannot establish a unique latest snapshot.
        if None in endings or len(set(endings)) != len(endings):
            ambiguous_sessions += 1
            continue
        values = [value for _, value in sorted(zip(endings, values), key=lambda item: item[0])]
        key, latest, usage = values[-1]
        if not latest.get("completion_authoritative"):
            ambiguous_sessions += 1
            continue
        if "estimated_cost_usd" not in usage and not usage.get("tokens"):
            unavailable_sessions += 1
            continue
        # Regressing counters can mean a reset, changed CLI semantics, or crash; do not silently add/max them.
        metrics = [("estimated_cost_usd", None), *(("tokens", field) for field in TOKEN_FIELDS)]
        regressed = False
        for field, token in metrics:
            observed = [item[2].get(field, {}).get(token) if token else item[2].get(field) for item in values]
            observed = [value for value in observed if nonnegative(value)]
            regressed |= any(new < old for old, new in zip(observed, observed[1:]))
        if regressed:
            ambiguous_sessions += 1
            continue
        group = groups[key]
        group["session_usage_snapshots"] += 1
        if nonnegative(usage.get("estimated_cost_usd")):
            group["estimated_cost_usd"] += usage["estimated_cost_usd"]
            group["cost_sessions_known"] += 1
        for field, value in usage.get("tokens", {}).items():
            group["tokens"][field] += value
            group["token_sessions_known"][field] += 1
    for group in groups.values():
        for total, coverage in (("estimated_cost_usd", "cost_sessions_known"), ("duration_seconds", "duration_known"), ("activity_count", "activity_known")):
            if group[coverage] == 0:
                group[total] = None
        for total, coverage in (("tokens", "token_sessions_known"), ("main_loop_tokens", "main_loop_invocations_known")):
            for field in TOKEN_FIELDS:
                if group[coverage][field] == 0:
                    group[total][field] = None
    return {"groups": list(groups.values()), "ambiguous_usage_sessions": ambiguous_sessions,
            "unavailable_usage_sessions": unavailable_sessions,
            "unattributable_or_uncertain_sessions": ambiguous_sessions + unavailable_sessions,
            "usage_basis": "Latest compatible session-cumulative snapshot; no per-invocation deltas. Cost is a provider estimate, not billing.",
            "duration_basis": "Sum of measured invocation durations, not workflow wall time; concurrent runs overlap.",
            "explorer_value": "Not inferred from runtime telemetry; record accepted findings and avoided work in the workflow ledger."}


PROFILE_FIELDS = ("profile", "provider", "adapter", "model", "reasoning_effort", "service_tier", "authority", "session")
ATTEMPT_FIELDS = ("project", "role", "invocation_id", "completion_file", "result_file", "resume_session")
DELIVERY_FIELDS = ("started_at", "ended_at", "delivery_state", "dispatched_at", "provider_exited_at",
                   "provider_exit_code", "status_persistence")


def unique_object(pairs: list[tuple]) -> dict:
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError("duplicate JSON key")
    return value


@contextmanager
def open_directory(path: Path):
    """Open each component without following links, including during a rename."""
    descriptor = os.open(path.anchor, os.O_RDONLY | os.O_DIRECTORY)
    try:
        for part in path.parts[1:]:
            child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
            os.close(descriptor)
            descriptor = child
        yield descriptor
    finally:
        os.close(descriptor)


def read_evidence(path: Path, *, artifact: bool = False, expected_sha256: str | None = None):
    with open_directory(path.parent) as descriptor:
        before = os.stat(path.name, dir_fd=descriptor, follow_symlinks=False)
        if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1:
            raise ValueError("expected an unshared regular file")
        fd = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=descriptor)
        with os.fdopen(fd, "rb") as stream:
            if not os.path.samestat(before, os.fstat(fd)):
                raise ValueError("file replaced during open")
            if artifact:
                digest = hashlib.sha256()
                decoder = codecs.getincrementaldecoder("utf-8")()
                nonempty = False
                for chunk in iter(lambda: stream.read(128 * 1024), b""):
                    digest.update(chunk)
                    nonempty |= bool(decoder.decode(chunk).strip())
                nonempty |= bool(decoder.decode(b"", final=True).strip())
                value = digest.hexdigest(), nonempty
            else:
                data = stream.read(1024 * 1024 + 1)
                if len(data) > 1024 * 1024:
                    raise ValueError("oversized evidence")
                if expected_sha256 is not None and hashlib.sha256(data).hexdigest() != expected_sha256:
                    raise ValueError("expectation SHA-256 mismatch")
                try:
                    value = json.loads(data.decode("utf-8"), object_pairs_hook=unique_object,
                                       parse_constant=int)
                except RecursionError as error:
                    raise ValueError("excessive JSON nesting") from error
            after = path.lstat()
            if not os.path.samestat(before, after) or before.st_ctime_ns != after.st_ctime_ns:
                raise ValueError("file changed while reading")
            return value


def staged_result(item: dict) -> Path:
    root = Path(item["project"]) / ".local/trip-explorer"
    return root / RUNNER_STAGING / item["invocation_id"] / Path(item["result_file"]).relative_to(root)


def validate_attempt_fields(project: Path, item: dict) -> None:
    if set(item) != set(ATTEMPT_FIELDS + PROFILE_FIELDS) or item["project"] != str(project):
        raise ValueError("invalid attempt fields or project")
    for field, value in item.items():
        if value is None and field in ("resume_session", "reasoning_effort", "service_tier"):
            continue
        if not isinstance(value, str) or not value.strip() or value != value.strip() or "\0" in value:
            raise ValueError("invalid attempt field")


def load_expectations(project: Path, source: Path, expected_sha256: str | None = None) -> list[dict]:
    """Read a nonempty JSON array of runner facts, with optional resume_session."""
    from runtime_storage import reject_tracked, unignored

    root = project / ".local/trip-explorer"
    paths = set()
    evidence = []

    def reserve(path: Path) -> None:
        if (root not in path.parents or ".." in path.parts
                or path.relative_to(root).parts[0].casefold() in RESERVED_ROOT_NAMES):
            raise ValueError("expected an ordinary task path under .local/trip-explorer")
        key = Path(unicodedata.normalize("NFD", str(path)).casefold())
        if key in paths or any(key in other.parents or other in key.parents for other in paths):
            raise ValueError("overlapping task paths")
        paths.add(key)

    source = source.absolute()
    reserve(source)
    reject_tracked(project)
    if unignored(project, [source.relative_to(project).as_posix()]):
        raise ValueError("expectations must be ignored by Git")
    attempts = read_evidence(source, expected_sha256=expected_sha256)
    if not isinstance(attempts, list) or not attempts:
        raise ValueError("expected a nonempty array")
    seen = set()
    for item in attempts:
        if not isinstance(item, dict):
            raise ValueError("expected an attempt object")
        item.setdefault("resume_session", None)
        validate_attempt_fields(project, item)
        invocation = canonical_uuid(item["invocation_id"])
        if invocation in seen:
            raise ValueError("duplicate invocation")
        seen.add(invocation)
        if item["session"] not in ("fresh", "retained"):
            raise ValueError("invalid session mode")
        if item["resume_session"] is not None:
            canonical_uuid(item["resume_session"])
            if item["session"] != "retained":
                raise ValueError("only retained roles may resume")
        for field in ("completion_file", "result_file"):
            path = Path(item[field])
            if str(path) != item[field]:
                raise ValueError("expected a canonical absolute path")
            reserve(path)
            evidence.append(path)
        status = status_path(Path(item["completion_file"]))
        reserve(status)
        evidence.extend((status, staged_result(item)))
    if unignored(project, [path.relative_to(project).as_posix() for path in evidence]):
        raise ValueError("all attempt evidence paths must be ignored by Git")
    return attempts


def matches(record, kind: str, facts: dict) -> bool:
    return (isinstance(record, dict) and type(record.get("schema_version")) is int
            and record["schema_version"] == 1 and record.get("record_type") == "trip-role-" + kind
            and all(key in record and type(record[key]) is type(value) and record[key] == value
                    for key, value in facts.items()))


def session_matches(receipt: dict, expected: dict) -> bool:
    resume = expected["resume_session"]
    native = receipt["native_session_id"]
    requested = receipt["requested_session_id"]
    if receipt["resumed"] is not bool(resume):
        return False
    if requested is not None:
        canonical_uuid(requested)
    if native is not None:
        canonical_uuid(native)
        if requested and requested != native:
            return False
    if receipt["delivery_state"] == "pre-dispatch-failed" and native is not None:
        return False
    if resume and requested != resume:
        return False
    return receipt["status"] == "failed" or expected["session"] == "fresh" or native is not None


def delivery_matches(receipt: dict) -> bool:
    code = receipt["provider_exit_code"]
    runner = receipt["exit_code"]
    if not timestamp(receipt["started_at"]) or not timestamp(receipt["ended_at"]):
        return False
    if receipt["delivery_state"] == "pre-dispatch-failed":
        return (runner == 1 and receipt["dispatched_at"] is None
                and receipt["provider_exited_at"] is None and code is None)
    return (receipt["delivery_state"] == "exited" and type(code) is int
            and bool(timestamp(receipt["dispatched_at"])) and bool(timestamp(receipt["provider_exited_at"]))
            and (runner == code if code else runner in (0, 1)))


def verify_artifact(receipt: dict, item: dict) -> str:
    result = Path(item["result_file"])
    failed = receipt["status"] == "failed"
    if receipt["result_collision"] is True and failed:
        result = staged_result(item)
    elif receipt["result_collision"] is not False:
        raise ValueError("invalid collision")
    elif failed and receipt["result_artifact"] is None and receipt["result_sha256"] is None:
        return "none"
    if receipt["delivery_state"] != "exited" or receipt["result_artifact"] != str(result):
        raise ValueError("unexpected artifact path")
    digest, nonempty = read_evidence(result, artifact=True)
    if digest != receipt["result_sha256"] or (not failed and not nonempty):
        raise ValueError("invalid result")
    return "verified-staging" if receipt["result_collision"] else "verified"


def inspect_attempt(item: dict) -> dict:
    """Report independent evidence. Only a complete, consistent row can return 0 or 1."""
    path = Path(item["completion_file"])
    row = dict(item, receipt_identity="unknown", delivery_state="unknown", status="unknown",
               artifact="unknown", status_file_state="unknown", exit_code=2)
    try:
        try:
            receipt = read_evidence(path)
        except FileNotFoundError:
            row["receipt_identity"] = "missing"
            try:
                status = read_evidence(status_path(path))
            except FileNotFoundError:
                row["status_file_state"] = "missing"
            else:
                facts = {key: item[key] for key in ATTEMPT_FIELDS}
                row["status_file_state"] = "mismatch"
                if matches(status, "status", facts) and all(
                        status.get(key) is None or status[key] == item[key] for key in PROFILE_FIELDS):
                    row["status_file_state"] = "observed"
                    row["last_observed_state"] = clean_label(status.get("state"))
            return row
        facts = {key: item[key] for key in ATTEMPT_FIELDS}
        if not matches(receipt, "completion", facts):
            row["receipt_identity"] = "mismatch"
            return row
        rejected = receipt["delivery_state"] == "pre-dispatch-failed"
        unconfigured = rejected and all(receipt[key] is None for key in PROFILE_FIELDS)
        if unconfigured:
            if (receipt["resumed"] is not False or receipt["native_session_id"] is not None
                    or receipt["requested_session_id"] is not None):
                return row
        elif not matches(receipt, "completion", item) or not session_matches(receipt, item):
            row["receipt_identity"] = "mismatch"
            return row
        row["receipt_identity"] = "unconfigured" if unconfigured else "matched"
        runner = receipt["exit_code"]
        if (type(runner) is not int or receipt["status"] not in ("completed", "failed")
                or (runner == 0) != (receipt["status"] == "completed")
                or (runner == 0 and receipt["error"] is not None)
                or (runner != 0 and not receipt["provider_exit_code"] and not isinstance(receipt["error"], str))):
            return row
        row.update(status=receipt["status"], runner_exit_code=runner)
        try:
            status = read_evidence(status_path(path))
        except FileNotFoundError:
            row["status_file_state"] = "missing"
        except (OSError, ValueError, RecursionError):
            row["status_file_state"] = "invalid"
        else:
            observed = {key: receipt[key] for key in ATTEMPT_FIELDS + DELIVERY_FIELDS}
            if not unconfigured:
                observed.update(item)
            else:
                observed.update({key: None for key in PROFILE_FIELDS[:4]})
                if isinstance(status, dict):
                    observed.update({key: None for key in PROFILE_FIELDS[4:] if key in status})
            observed["state"] = receipt["status"]
            row["status_file_state"] = "matched" if matches(status, "status", observed) else "mismatch"
        row["status_persistence"] = clean_label(receipt["status_persistence"])
        if (row["status_file_state"] in ("matched", "missing") and receipt["status_persistence"] == "ok"
                and delivery_matches(receipt)):
            row.update(delivery_state=receipt["delivery_state"], provider_exit_code=receipt["provider_exit_code"])
        row["artifact"] = "invalid"
        row["artifact"] = verify_artifact(receipt, item)
        if row["delivery_state"] != "unknown":
            row["exit_code"] = int(runner != 0)
            row["native_session_id"] = receipt.get("native_session_id") if not unconfigured else None
    except (KeyError, OSError, ValueError, TypeError, RecursionError, OverflowError):
        pass
    return row


def awaiting_publication(path: Path) -> bool:
    try:
        for parent in reversed(path.parents):
            if not stat.S_ISDIR(parent.lstat().st_mode):
                return False
        metadata = path.lstat()
        # Exclusive publication briefly links both the temporary and final names.
        return stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 2
    except FileNotFoundError:
        return True
    except OSError:
        return False


def wait_for_attempts(attempts: list[dict], seconds: float) -> list[dict]:
    deadline = time.monotonic() + seconds
    pending = [Path(item["completion_file"]) for item in attempts]
    delay = 0.05
    while pending and time.monotonic() < deadline:
        pending = [path for path in pending if awaiting_publication(path)]
        remaining = deadline - time.monotonic()
        if pending and remaining > 0:
            time.sleep(min(delay, remaining))
            delay = min(1.0, delay * 2)
    return [inspect_attempt(item) for item in attempts]


def compact_report(summary: dict, output: str) -> str:
    rows = [("Role", "Profile", "Provider", "Runs", "Failed", "Unknown", "Duration (known runs)", "Estimated USD (known sessions)")]
    for group in summary["groups"]:
        duration = f"{group['duration_seconds']:.2f}s ({group['duration_known']})" if group["duration_known"] else "unknown"
        cost = f"{group['estimated_cost_usd']:.6f} ({group['cost_sessions_known']})" if group["cost_sessions_known"] else "unknown"
        rows.append((group["role"], group["profile"], group["provider"], group["invocations"],
                     group["failed"], group["unknown"], duration, cost))
    note = (f"Unavailable usage sessions {summary['unavailable_usage_sessions']}, "
            f"ambiguous sessions {summary['ambiguous_usage_sessions']}. "
            f"{summary['duration_basis']} {summary['usage_basis']}")
    if output == "html":
        lines = ["<table><caption>TRIP run summary</caption>"]
        for i, row in enumerate(rows):
            tag = "th" if i == 0 else "td"
            lines.append("<tr>" + "".join(f"<{tag}>{html.escape(str(v))}</{tag}>" for v in row) + "</tr>")
        return "\n".join([*lines, "</table>", f"<p>{html.escape(note)}</p>"])

    def cell(value: object) -> str:
        text = " ".join(str(value).splitlines())
        return re.sub(r"([\\|`*_\[\]~$])", r"\\\1", html.escape(text))

    lines = ["| " + " | ".join(map(cell, row)) + " |" for row in rows]
    lines.insert(1, "|" + " --- |" * len(rows[0]))
    return "\n".join(["## TRIP run summary", "", *lines, "", note])


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", type=Path, required=True)
    parser.add_argument("--format", choices=("text", "json", "markdown", "html"), default="text")
    parser.add_argument("--task", help="summarize only this top-level task directory")
    parser.add_argument("--expect", type=Path, help="ignored JSON array of exact attempt facts")
    parser.add_argument("--expect-sha256", help="exact lowercase SHA-256 of --expect bytes recorded before launch")
    parser.add_argument("--wait-seconds", type=float, help="one foreground deadline for --expect (default 0)")
    args = parser.parse_args()
    if args.task is not None and (args.expect or not re.fullmatch(r"[a-zA-Z0-9_-]+", args.task)
                                  or args.task.casefold() in RESERVED_ROOT_NAMES):
        parser.error("--task requires an ordinary task name without --expect")
    if args.expect_sha256 is not None and (not args.expect or not re.fullmatch("[0-9a-f]{64}", args.expect_sha256)):
        parser.error("--expect-sha256 requires --expect and a lowercase SHA-256 digest")
    if args.expect and args.format in ("markdown", "html"):
        parser.error("compact summaries require project history, omit --expect")
    if args.wait_seconds is not None and (not args.expect or not nonnegative(args.wait_seconds)):
        parser.error("--wait-seconds requires --expect and a finite nonnegative duration")
    try:
        project = args.project.resolve(strict=True)
        if not project.is_dir():
            raise ValueError("project path is not a directory")
    except (OSError, ValueError, RuntimeError) as error:
        print(f"error: cannot read project directory: {error}", file=sys.stderr)
        return 2 if args.expect else 1
    if args.expect:
        try:
            attempts = load_expectations(project, args.expect, args.expect_sha256)
            runs = wait_for_attempts(attempts, args.wait_seconds or 0)
            if args.format == "json":
                print(json.dumps({"project": str(project), "runs": runs}, indent=2, sort_keys=True))
            else:
                for row in runs:
                    print(f"{row['invocation_id']} | {row['receipt_identity']} | {row['delivery_state']} | "
                          f"{row['status']} | {row['artifact']} | exit {row['exit_code']}")
            return max(row["exit_code"] for row in runs)
        except (OSError, ValueError, RuntimeError, OverflowError) as error:
            print(f"error: {error}", file=sys.stderr)
            return 2
    try:
        runs = read_runs(project, args.task)
    except ValueError as error:
        parser.error(str(error))
    report = {"project": str(project), "runs": runs, "summary": aggregate(runs)}
    if args.format == "json":
        print(json.dumps(report, indent=2, sort_keys=True, allow_nan=False))
    elif args.format in ("markdown", "html"):
        print(compact_report(report["summary"], args.format))
    else:
        print(f"TRIP run report: {len(runs)} invocation(s)")
        for run in runs:
            print(f"{run['role']} | {run['profile']} | {run['status']} | {run['completion_file']}")
            print(f"  {run['guidance']} Last observed: {run['last_observed_state']}; activity count: {run['activity_count']}.")
            provider_rc = run['provider_exit_code'] if run['provider_exit_code'] is not None else "unknown"
            runner_rc = run['runner_exit_code'] if run['runner_exit_code'] is not None else "unknown"
            print(f"  Delivery: {run['delivery_state']}; provider exit: {provider_rc}; runner exit: {runner_rc}.")
        for group in report["summary"]["groups"]:
            duration = f"{group['duration_seconds']:.2f}s" if group["duration_seconds"] is not None else "unknown"
            cost = f"${group['estimated_cost_usd']:.6f}" if group["estimated_cost_usd"] is not None else "unknown"
            print(f"{group['role']} / {group['profile']} / {group['provider']}: {group['invocations']} runs, {group['failed']} failed, {group['unknown']} unknown; duration {duration} ({group['duration_known']} known); estimated cost {cost} ({group['cost_sessions_known']} sessions known)")
            tokens = ", ".join(f"{field}={value if value is not None else 'unknown'} ({group['token_sessions_known'][field]} sessions known)" for field, value in group["tokens"].items())
            print(f"  Session token totals: {tokens}")
            print(f"  Usage evidence: {group['usage_invocations_known']}/{group['invocations']} invocations; main-loop invocation token totals are separately available in JSON.")
        if report["summary"]["unavailable_usage_sessions"]:
            print(f"Sessions with unavailable cumulative usage: {report['summary']['unavailable_usage_sessions']}")
        if report["summary"]["ambiguous_usage_sessions"]:
            print(f"Excluded sessions with ambiguous attribution or ordering: {report['summary']['ambiguous_usage_sessions']}")
        print(report["summary"]["usage_basis"])
        print(report["summary"]["duration_basis"])
        print(report["summary"]["explorer_value"])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
