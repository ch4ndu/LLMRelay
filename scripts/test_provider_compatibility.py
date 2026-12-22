"""Offline controls for the maintainer's compatibility publication gate."""
import importlib.util
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "publisher", Path(__file__).with_name("provider-compatibility.py"))
publisher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publisher)


class Publication(unittest.TestCase):
    def test_claude_writer_evidence_requires_the_version_specific_model(self):
        for build, model in (("351", "5-5"), ("352", "5-5"), ("354", "5-6")):
            version = f"2.1.{build} (Claude Code)"
            evidence = dict(kind="single_agent_writer_candidate_evidence", provider="claude",
                            requested_model=f"claude-opus-{model}", requested_effort="high",
                            expected_exact_version=version, workspace_mode="isolated_worktree",
                            purpose="workspace_writer", trust_preparation={"ready": False})
            result = publisher.claude_writer.inspect(evidence, version)
            self.assertEqual(result["status"], "stopped_before_submission")
            self.assertFalse(result["release_eligible"])
            evidence["requested_model"] = "claude-opus-5-5" if build == "354" else "claude-opus-5-6"
            with self.assertRaisesRegex(ValueError, "selected Claude writer profile"):
                publisher.claude_writer.inspect(evidence, version)

    @patch("sys.platform", "darwin")
    def test_new_codex_package_requires_both_local_helpers(self):
        check = runpy.run_path(str(Path(__file__).with_name("check-codex-upgrade.py")))["check_macos_package"]
        with tempfile.TemporaryDirectory() as folder:
            cli = Path(folder) / "codex"
            cli.touch(mode=0o700)
            for name in publisher.HELPERS:
                with self.assertRaisesRegex(SystemExit, name):
                    check(cli, "codex-cli 0.179.0")
                cli.with_name(name).touch(mode=0o700)
            check(cli, "codex-cli 0.179.0")

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.entry = dict(provider="claude", version="2.1.352 (Claude Code)", scope="diagnostics",
                          profile="2.1.351 (Claude Code)", os="macos", arch="aarch64", sha256="a" * 64)
        self.hashes = [None]
        self.body = json.dumps({"entries": [self.entry]}).encode()
        self.sha = publisher.digest(self.body)
        self.review = Path(folder.name) / "review.json"
        self.evidence = self.review.with_name("evidence.json")
        self.evidence.write_text(json.dumps(dict(self.entry, passed=True)))
        self.record = dict(self.entry, path="evidence.json", sha256=publisher.file_digest(self.evidence))
        self.approval = dict(approved=True, reviewer="tester", payload_sha256=self.sha,
                             evidence=[self.record])

    def check(self):
        self.review.write_text(json.dumps(self.approval))
        publisher.check_review(self.review, self.sha, self.body, [self.entry], self.hashes)

    def select_writer(self):
        self.entry["scope"] = "writer"
        self.body = json.dumps({"entries": [self.entry]}).encode()
        self.sha = self.approval["payload_sha256"] = publisher.digest(self.body)
        self.hashes = ["b" * 64]

    def save_proof(self, data):
        self.evidence.write_text(json.dumps(data))
        self.record["sha256"] = publisher.file_digest(self.evidence)

    def test_publication_requires_exact_approval_and_evidence(self):
        self.check()
        self.approval["approved"] = False
        with self.assertRaises(ValueError):
            self.check()
        self.approval["approved"] = True
        self.body += b" "
        with self.assertRaises(ValueError):
            self.check()
        self.body = self.body[:-1]
        self.evidence.write_text(json.dumps(dict(self.entry, passed=False)))
        with self.assertRaises(ValueError):
            self.check()
        self.record["sha256"] = publisher.file_digest(self.evidence)
        with self.assertRaises(ValueError):
            self.check()

    def test_sign_in_evidence_cannot_qualify_a_writer(self):
        self.select_writer()
        with self.assertRaises(ValueError):
            self.check()
        self.record["scope"] = "writer"
        with self.assertRaises(ValueError):
            self.check()

    def test_review_and_proof_must_match_the_same_build_and_profile(self):
        for key in ("os", "arch", "profile"):
            with self.subTest(key=key):
                self.save_proof(dict(self.entry, passed=True))
                self.record[key] = "different"
                with self.assertRaises(ValueError):
                    self.check()
                self.record[key] = self.entry[key]
                self.save_proof(dict(self.entry, passed=True, **{key: "different"}))
                with self.assertRaises(ValueError):
                    self.check()

    @patch.object(publisher.claude_writer, "inspect", return_value={
        "status": "pending_independent_review", "issues": []})
    def test_writer_proof_requires_policy_and_executable_for_both_turns(self, inspect):
        self.select_writer()
        self.record["scope"] = "writer"
        data = dict(os="macos", arch="aarch64")
        for turn in ("first", "resume"):
            data[turn] = {
                "native_identity": {"executable": {"sha256": self.entry["sha256"]}},
                "launch": {"policy_binding": {"profile_version": self.entry["profile"],
                                               "effective_hash": self.hashes[0]}}}
        self.save_proof(data)
        self.check()
        for turn in ("first", "resume"):
            policy = data[turn]["launch"]["policy_binding"]
            for values, field in ((policy, "effective_hash"), (policy, "profile_version"),
                                  (data[turn]["native_identity"]["executable"], "sha256")):
                original, values[field] = values[field], "c" * 64
                self.save_proof(data)
                with self.assertRaises(ValueError):
                    self.check()
                values[field] = original

    def test_cmux_wrapper_is_never_used_for_comparison_or_qualification(self):
        path = self.review.parent / "cmux-cli-shims/claude"
        path.parent.mkdir()
        path.touch(mode=0o700)
        for inspect in (publisher.inspect_cli, publisher.claude_writer.cli_identity):
            with self.assertRaises(ValueError):
                inspect(path)

    def test_codex_evidence_requires_helper_and_writer_policy_hashes(self):
        identity = dict(provider="codex", version="codex-cli 0.178.1", profile="codex-cli 0.178.0")
        self.entry.update(identity, helpers={name: "d" * 64 for name in publisher.HELPERS})
        self.select_writer()
        self.record.update(identity, scope="writer")
        data = dict(self.entry, passed=True, policy_binding_hash=self.hashes[0])
        self.save_proof(data)
        self.check()
        for change in (dict(helpers={}), dict(policy_binding_hash="f" * 64)):
            self.save_proof(dict(data, **change))
            with self.assertRaises(ValueError):
                self.check()

    def test_withdrawals_cannot_disappear(self):
        previous = dict(sequence=1, entries=[], revoked_digests=["a" * 64], revoked_versions=[])
        with self.assertRaises(ValueError):
            publisher.changes(previous, previous)
        with self.assertRaises(ValueError):
            publisher.changes(previous, dict(previous, sequence=2, revoked_digests=[]))
        self.assertEqual([self.entry], publisher.changes(
            previous, dict(previous, sequence=2, entries=[self.entry])))

    def test_changed_public_baseline_cannot_be_overwritten(self):
        with patch.object(publisher, "gh", return_value=b'[{"tagName":"existing"}]') as gh, \
                patch.object(publisher, "download", return_value=b"latest"):
            with self.assertRaises(ValueError):
                publisher.publish({"sequence": 2}, b"catalog", b"outdated")
            self.assertEqual([call.args[0] for call in gh.call_args_list], ["list"])

    def test_upload_uses_only_the_signed_asset_and_checks_public_download(self):
        def command(action, *args):
            if action == "list":
                return b"[]"
            if action == "create":
                asset = Path(args[1])
                self.assertIn("--draft", args)
                self.assertEqual(asset.name, publisher.ASSET)
                self.assertEqual(asset.read_bytes(), b"signed")
                self.assertEqual(list(asset.parent.iterdir()), [asset])
            if action == "edit":
                self.assertEqual(args, ("catalog-1", "--draft=false", "--latest"))

        with patch.object(publisher, "ROOT", self.review.parent), patch("builtins.print"), \
                patch.object(publisher, "gh", side_effect=command) as gh, \
                patch.object(publisher, "download", return_value=b"substituted"):
            with self.assertRaisesRegex(ValueError, "Public download differs"):
                publisher.publish({"sequence": 1}, b"signed", None)
            self.assertEqual([call.args[0] for call in gh.call_args_list], ["list", "create", "edit"])


if __name__ == "__main__":
    unittest.main()
