"""Prepare, review, sign or publish a complete AgentPane compatibility catalog."""
import argparse
import base64
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
from tempfile import TemporaryDirectory

import claude_writer

ROOT = Path(__file__).resolve().parents[1]
REPO = "ch4ndu/LLMRelay-Compatibility"
ASSET = "compatibility.signed.json"
DOWNLOAD = f"https://github.com/{REPO}/releases/latest/download/{ASSET}"
HELPERS = ("codex-code-mode-host", "codex-exec-server")
IDENTITY = ("provider", "version", "profile", "scope", "os", "arch")
RETIRED_SCOPE = ("codex", "conversation")


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def file_digest(path):
    value = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            value.update(block)
    return value.hexdigest()


def run(*args, timeout=30):
    return subprocess.check_output(args, timeout=timeout, stdin=subprocess.DEVNULL)


def inspect_file(host, path, *, signed, previous=False):
    # Match the exact bytes that passed the service's schema and trust checks.
    data = path.read_bytes()
    mode = "validate" if signed else "review"
    options = ["--allow-expired"] if previous else []
    result = json.loads(run(host, "compatibility", mode, *options, path))
    require(result["signature_verified"] is signed and result["sha256"] == digest(data),
            "Catalog changed during inspection or the wrong verifier was used.")
    body = base64.b64decode(json.loads(data)["payload"], validate=True) if signed else data
    payload = json.loads(body)
    hashes = result.get("writer_hashes", [])
    require(previous or len(hashes) == len(payload["entries"]), "Incomplete writer policy list.")
    return payload, body, data, hashes


def inspect_cli(executable):
    require(executable.is_file() and os.access(executable, os.X_OK),
            f"Check the installed CLI path {executable}. No comparison can run without both builds.")
    path = executable.resolve(strict=True)
    require("cmux-cli-shims" not in path.parts, "Choose the installed executable, not a cmux wrapper.")
    sha = file_digest(path)
    env = dict(os.environ, DISABLE_AUTOUPDATER="1", DISABLE_UPDATES="1")

    def query(arg):
        return subprocess.check_output([path, arg], env=env, cwd="/", text=True,
                                       stdin=subprocess.DEVNULL, timeout=15).strip()

    version = query("--version")
    options = set(re.findall(r"(?<![\w-])--[a-z][a-z0-9-]*", query("--help")))
    require(options and sha == file_digest(path), "CLI changed or did not report options.")
    return version, sha, options


def prepare(args, previous):
    require(all((args.provider, scope) != RETIRED_SCOPE for scope in args.scope),
            "This compatibility scope is retired.")
    baseline, _, old_options = inspect_cli(args.baseline)
    version, sha, new_options = inspect_cli(args.candidate)
    require(version != baseline, "Choose a different CLI version from the embedded baseline.")
    print("Added flags", sorted(new_options - old_options))
    print("Removed flags", sorted(old_options - new_options))
    arch = {"arm64": "aarch64", "x86_64": "x86_64"}.get(platform.machine())
    require(sys.platform == "darwin" and arch, "Run the comparison on the target Mac.")
    entries = [e for e in previous["entries"] if (e["provider"], e["scope"]) != RETIRED_SCOPE]
    for scope in args.scope:
        entry = dict(provider=args.provider, version=version, profile=baseline,
                     os="macos", arch=arch, scope=scope, sha256=sha)
        if args.provider == "codex" and (scope == "writer" or scope.startswith("trip:")):
            files = [args.candidate.resolve().with_name(name) for name in HELPERS]
            require(all(os.access(p, os.X_OK) and p.is_file() and not p.is_symlink() for p in files),
                    "Expected both executable Codex helpers beside the candidate.")
            entry["helpers"] = {p.name: file_digest(p) for p in files}
        entries.append(entry)
    now = datetime.now(timezone.utc).replace(microsecond=0)
    payload = dict(previous, sequence=previous["sequence"] + 1, entries=entries,
                   issued_at=now.isoformat(), expires_at=(now + timedelta(days=30)).isoformat())
    with args.out.open("x") as out:
        json.dump(payload, out, indent=2, sort_keys=True)
        out.write("\n")


def changes(previous, candidate):
    require(candidate["sequence"] == previous["sequence"] + 1, "Use the next catalog sequence.")
    require(all((e["provider"], e["scope"]) != RETIRED_SCOPE for e in candidate["entries"]),
            "Remove the retired compatibility scope from the new catalog.")
    for key in ("revoked_versions", "revoked_digests"):
        require(all(r in candidate[key] for r in previous[key]), "Restore prior revocations.")
    return [e for e in candidate["entries"] if e not in previous["entries"]]


def check_review(approval_file, approved_digest, body, added, hashes):
    review = json.loads(approval_file.read_bytes())
    require(review["approved"] is True and approved_digest == digest(body) == review["payload_sha256"]
            and isinstance(review["reviewer"], str) and review["reviewer"].strip(),
            "Independent approval must identify the reviewer and the exact reviewed catalog.")
    entries = json.loads(body)["entries"]
    for entry in added:
        matches = [item for item in review["evidence"] if all(
            item[k] == entry[k] for k in IDENTITY)]
        require(len(matches) == 1, f"Missing or ambiguous qualification for {entry['scope']}.")
        item = matches[0]
        evidence = (approval_file.parent / item["path"]).read_bytes()
        require(item["sha256"] == digest(evidence), "Qualification evidence changed after review.")
        data = json.loads(evidence)
        policy = hashes[entries.index(entry)]
        if entry["scope"] == "writer":
            require(isinstance(policy, str) and re.fullmatch("[0-9a-f]{64}", policy),
                    "No writer policy hash from this release build.")
        if entry["provider"] == "claude" and entry["scope"] == "writer":
            result = claude_writer.inspect(data, entry["version"])
            require(result["status"] == "pending_independent_review" and not result["issues"]
                    and data["os"] == entry["os"] and data["arch"] == entry["arch"]
                    and all(data[turn]["native_identity"]["executable"]["sha256"] == entry["sha256"]
                            and data[turn]["launch"]["policy_binding"]["profile_version"] == entry["profile"]
                            and data[turn]["launch"]["policy_binding"]["effective_hash"] == policy
                            for turn in ("first", "resume")), "Claude pair evidence is incomplete.")
        else:
            require(data["passed"] is True and all(data[key] == entry[key]
                    for key in IDENTITY + ("sha256",))
                    and (entry["scope"] != "writer" or data["policy_binding_hash"] == policy)
                    and data.get("helpers", {}) == entry.get("helpers", {}),
                    "The qualification record does not cover this exact build and scope.")


def asset_directory():
    scratch = ROOT / ".local"
    scratch.mkdir(mode=0o700, exist_ok=True)
    return TemporaryDirectory(dir=scratch)


def sign(args, path, body):
    signed = run(args.signer, "sign", args.slot, path, digest(body), timeout=90)
    with asset_directory() as directory:
        asset = Path(directory) / ASSET
        asset.write_bytes(signed)
        _, verified, _, _ = inspect_file(args.host, asset, signed=True)
        require(body == verified, "Signature covers a different payload.")
        with args.out.open("xb") as output:
            output.write(signed)


def gh(*args):
    return run("gh", "release", *args, "--repo", f"github.com/{REPO}", timeout=90)


def download():
    return run("/usr/bin/curl", "-qfsSL", "--proto", "=https", "--proto-redir", "=https",
               "--max-filesize", "524288", "--max-time", "30", DOWNLOAD, timeout=40)


def publish(payload, data, previous_bytes):
    published = json.loads(gh("list", "--exclude-drafts", "--exclude-pre-releases",
                              "--limit", "1", "--json", "tagName"))
    if published:
        require(previous_bytes is not None and download() == previous_bytes,
                "The public catalog differs from --previous. Review the current release first.")
    else:
        require(previous_bytes is None, "No published baseline found. Verify the repository.")
    number = payload["sequence"]
    tag = f"catalog-{number}"
    with asset_directory() as directory:
        # Upload only the exact bytes already verified, never the review or its input paths.
        asset = Path(directory) / ASSET
        asset.write_bytes(data)
        print("Creating draft", tag, flush=True)
        gh("create", tag, str(asset), "--draft", "--title", f"Compatibility update {number}",
           "--notes", f"Signed AgentPane compatibility catalog, sequence {number}.")
        gh("edit", tag, "--draft=false", "--latest")
        require(download() == data, "Public download differs. Inspect the published release.")
    print("Verified anonymous download", DOWNLOAD)


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--host", type=Path, default=ROOT / "target/release/agentpane")
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("prepare", "review", "sign", "publish"):
        command = commands.add_parser(name, allow_abbrev=False)
        command.add_argument("--previous", type=Path, help="Previous signed release, unless first")
        if name == "prepare":
            command.add_argument("--provider", choices=("agy", "codex", "claude"), required=True)
            command.add_argument("--baseline", type=Path, required=True)
            command.add_argument("--candidate", type=Path, required=True)
            command.add_argument("--scope", action="append", required=True)
        else:
            command.add_argument("catalog", type=Path)
        if name in ("sign", "publish"):
            command.add_argument("--approve", required=True, metavar="PAYLOAD_SHA256")
            command.add_argument("--review", type=Path, required=True)
        if name == "sign":
            command.add_argument("--slot", required=True)
            command.add_argument("--signer", type=Path, default=ROOT / ".local/compatibility-signer")
        if name in ("prepare", "sign"):
            command.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def main():
    args = parse_args()
    previous = dict(schema=1, sequence=0, entries=[], revoked_versions=[], revoked_digests=[])
    previous_bytes = None
    if args.previous:
        previous, _, previous_bytes, _ = inspect_file(args.host, args.previous, signed=True, previous=True)
    if args.command == "prepare":
        prepare(args, previous)
        args.catalog = args.out
    payload, body, data, hashes = inspect_file(args.host, args.catalog, signed=args.command == "publish")
    added = changes(previous, payload)
    print(json.dumps(payload, indent=2, sort_keys=True))
    print("Changed or new entries", len(added), "Payload SHA-256", digest(body))
    if args.command in ("prepare", "review"):
        return
    check_review(args.review, args.approve, body, added, hashes)
    if args.command == "sign":
        sign(args, args.catalog, body)
        print("Signed and verified", args.out)
    else:
        publish(payload, data, previous_bytes)


if __name__ == "__main__":
    os.umask(0o077)
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError) as error:
        sys.exit(f"Compatibility operation stopped. Inspect the files and release before retrying. {error}")
