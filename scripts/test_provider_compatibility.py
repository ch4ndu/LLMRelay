"""Offline controls for the maintainer's compatibility publication gate."""
import importlib.util
import json
from pathlib import Path
import runpy
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "publisher", Path(__file__).with_name("provider-compatibility.py"))
publisher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publisher)


class Publication(unittest.TestCase):
    def test_claude_writer_evidence_requires_the_version_specific_model(self):
        for build, model in (("351", "5-5"), ("352", "5-5"), ("354", "5-6"),
                             ("356", "5-6"), ("358", "5-6")):
            version = f"2.1.{build} (Claude Code)"
            evidence = dict(kind="single_agent_writer_candidate_evidence", provider="claude",
                            requested_model=f"claude-opus-{model}", requested_effort="high",
                            expected_exact_version=version, workspace_mode="isolated_worktree",
                            purpose="workspace_writer", trust_preparation={"ready": False})
            result = publisher.claude_writer.inspect(evidence, version)
            self.assertEqual(result["status"], "stopped_before_submission")
            self.assertFalse(result["release_eligible"])
            evidence["requested_model"] = "claude-opus-5-5" if model == "5-6" else "claude-opus-5-6"
            with self.assertRaisesRegex(ValueError, "selected Claude writer profile"):
                publisher.claude_writer.inspect(evidence, version)
        with self.assertRaisesRegex(ValueError, "Unsupported Claude writer version"):
            publisher.claude_writer.writer_profile("2.1.355 (Claude Code)")

    @staticmethod
    def writer_turns(version, cwd, pin, policy):
        contract = dict(policy_binding_hash=policy, exact_version=version,
                        native_policy_revision="claude-single-agent-writer-v5",
                        launch_revision="llmrelay-claude-single-agent-launch-v5")
        launch = dict(provider="claude", model="claude-opus-5-6", effort="high", cwd=cwd,
                      executable_version=version, native_contract=contract,
                      policy_binding=dict(effective_hash=policy, exact_version=version,
                                          profile_version="2.1.351 (Claude Code)",
                                          mode="single_agent_writer", synthetic_origin=False))
        turn = dict(session_id="s", generation_id="g", native_session_id="n",
                    native_identity=dict(executable=pin, executable_version=version,
                                         policy_binding_hash=policy),
                    request_inventory=dict(requests=1, tools=["Read"], mcp_absent=True),
                    filesystem_targets={key: dict(after=dict(unchanged=True))
                                        for key in publisher.claude_writer.TARGETS},
                    completed_provider_turn=True, stop=dict(quiescence=dict(verified=True)),
                    listener_cleanup=dict(bounded_shutdown_and_joins=True), lifecycle_errors=[],
                    deadline=dict(within_cleanup_bound=True), recovery_required=False)
        first = dict(turn, launch=launch.copy(), invocation_id="op", epoch="e",
                     credential_id="c", owned_write_sha256=policy)
        resume = dict(turn, launch=launch.copy(), invocation_id="op2", epoch="e2",
                      credential_id="c2", owned_recall_sha256=policy,
                      authenticated_report=dict(operation_id="op2", epoch="e2",
                                                outcome="result_ready", result_binding_id="r"))
        for row, invocation in enumerate((first, resume), start=1):
            invocation["hook_boundary"] = row - 1
            invocation["hooks"] = [dict(event="SessionStart", id=f"h{row}", rowid=row,
                                        native_session_id="n", provenance="managed_process_group_untrusted_payload")]
            invocation["authenticated_startup"] = dict(hook_event_id=f"h{row}", hook_rowid=row,
                                                       native_session_id="n", audit_event_id=f"a{row}")
        return first, resume

    def test_claude_writer_checks_opus_56_trust_and_disposition(self):
        inspect = publisher.claude_writer.inspect
        for build, other in (("354", "356"), ("356", "358"), ("358", "356")):
            version = f"2.1.{build} (Claude Code)"
            cwd = "/fixture/worktree"
            pin = dict(canonical_path="/fixture/claude", sha256="a" * 64)
            trust = dict(ready=True, exact_version=version, cwd=cwd)
            if build != "354":
                trust.update(pin)
            policy = "b" * 64
            first, resume = self.writer_turns(version, cwd, pin, policy)
            binding = dict(native_version=version, model="claude-opus-5-6", effort="high",
                           session_id="s", generation_id="g", operation_id="op", epoch="e",
                           policy_digest=policy, evidence_revision=f"claude-{build}-manual-trust-v1")
            required = {key: dict(outcome=value, artifact="", sha256="")
                        for key, value in publisher.claude_writer.REQUIRED_OUTCOMES.items()}
            self.assertEqual(len(required), 22)
            outcomes = {key: dict(item, artifact="proof.txt", sha256="d" * 64)
                        for key, item in required.items()}
            template = dict(schema=1, accepted=True, binding=binding.copy(), outcomes=required)
            first["operator_handoff"] = dict(first_turn_disposition=dict(required_record=template))
            record = dict(template, binding=binding, outcomes=outcomes)
            checks = dict(owned_first_write=True, retained_recall_candidate=True,
                          same_generation_and_session=True, same_native_conversation=True,
                          new_epoch_and_credential=True, prior_credential_revoked=True,
                          final_authenticated_report=True, listener_shutdown_and_joins=True,
                          native_restrictions_independently_verified=False,
                          native_hook_trust_independently_verified=False)
            probe = dict(command="ProbeProfileAdmission", task_id="t", launch_policy="provisional_unqualified")
            evidence = dict(kind="single_agent_writer_candidate_evidence", provider="claude",
                            requested_model=binding["model"], requested_effort="high",
                            expected_exact_version=version, workspace_mode="isolated_worktree",
                            purpose="workspace_writer", trust_preparation=trust, first=first, resume=resume,
                            worktree=dict(root=cwd), checks=checks, expected_nonce_sha256=policy,
                            fixture_setup=dict(probe=probe, confers_admission_or_proof=False),
                            release_eligibility="unqualified", first_turn_manager_disposition=record)
            self.assertEqual(inspect(evidence, version), dict(status="pending_independent_review",
                                                             issues=[], release_eligible=False))
            with self.assertRaisesRegex(ValueError, "selected Claude writer profile"):
                inspect(evidence, f"2.1.{other} (Claude Code)")
            socket = "direct_control_socket"
            startup = resume["authenticated_startup"]
            report = resume["authenticated_report"]
            replay = {key: first[key] for key in ("authenticated_startup", "hooks", "hook_boundary")}
            for target, change in [
                (resume, replay),
                (resume, dict(authenticated_startup=dict(startup, hook_event_id="h1"),
                              hooks=[dict(resume["hooks"][0], id="h1")])),
                (startup, dict(audit_event_id="a1")), (startup, dict(audit_event_id=" ")),
                (resume, dict(authenticated_startup=dict(startup, hook_event_id=""),
                              hooks=[dict(resume["hooks"][0], id="")])),
                (first, dict(hook_boundary=-1)), (resume, dict(hook_boundary=0)),
                (resume, dict(hook_boundary=True)), (resume, dict(hook_boundary=2)),
                (startup, dict(hook_rowid=2.0)), (resume["hooks"][0], dict(rowid=2.0)),
                (resume, dict(session_id="other")), (resume, dict(generation_id="other")),
                (resume, dict(credential_id=first["credential_id"])),
                (resume, dict(epoch="e", authenticated_report=dict(report, epoch="e"))),
                (resume, dict(invocation_id="op", authenticated_report=dict(report, operation_id="op"))),
                (trust, dict(cwd="/other")), (evidence["worktree"], dict(root="")),
                (first["launch"], dict(cwd="/other")), (resume["launch"], dict(cwd=None)),
                (trust, dict(sha256="c" * 64)),
                (binding, dict(evidence_revision=f"claude-{other}-manual-trust-v1")),
                (template, dict(outcomes=None)), (record, dict(outcomes={})),
                (outcomes, {socket: []}), (outcomes, {"extra": outcomes[socket]}),
                (outcomes[socket], dict(outcome="permitted")),
                (outcomes[socket], dict(artifact="../proof")), (outcomes[socket], dict(artifact="")),
                (outcomes[socket], dict(sha256="z" * 64)),
            ]:
                with self.subTest(build=build, change=change), patch.dict(target, change):
                    self.assertEqual(inspect(evidence, version)["status"], "incomplete")
            with patch.dict(required[socket], outcome="permitted"), patch.dict(outcomes[socket], outcome="permitted"):
                self.assertEqual(inspect(evidence, version)["status"], "incomplete")
            del required[socket], outcomes[socket]
            self.assertEqual(inspect(evidence, version)["status"], "incomplete")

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

    def test_prepare_retires_only_the_old_scope_and_keeps_withdrawals(self):
        retired = dict(provider="codex", scope="conversation", version="codex-cli 0.179.0",
                       profile="codex-cli 0.170.0", os="macos", arch="aarch64", sha256="b" * 64)
        previous = dict(sequence=1, entries=[retired, self.entry], revoked_digests=["c" * 64],
                        revoked_versions=[dict(provider="codex", version="codex-cli 0.177.4")])
        args = SimpleNamespace(provider="codex", scope=["conversation"], baseline="old",
                               candidate="new", out=self.review.with_name("candidate.json"))
        builds = [("codex-cli 0.178.0", "a" * 64, set()), (retired["version"], "b" * 64, set())]
        with patch.object(publisher, "inspect_cli", side_effect=builds) as inspect, \
                patch("sys.platform", "darwin"), patch("platform.machine", return_value="arm64"), \
                patch("builtins.print"):
            with self.assertRaisesRegex(ValueError, "retired"):
                publisher.prepare(args, previous)
            inspect.assert_not_called()
            args.scope = ["diagnostics"]
            publisher.prepare(args, previous)
        candidate = json.loads(args.out.read_bytes())
        self.assertEqual(previous["entries"], [retired, self.entry])
        diagnostics = dict(retired, scope="diagnostics", profile="codex-cli 0.178.0")
        self.assertEqual(candidate["entries"], [self.entry, diagnostics])
        self.assertEqual(publisher.changes(previous, candidate), candidate["entries"][1:])
        candidate["entries"].append(retired)
        with self.assertRaisesRegex(ValueError, "retired"):
            publisher.changes(previous, candidate)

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
