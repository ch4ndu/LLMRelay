//! Replay the bridge's functional probe events at report time and again at publication.
use super::{field, MODEL, TRIP_TRANSPORT as TRANSPORT};
use crate::domain::{same_process_start, ProcessIdentity, RoleKind, RoleResultReport};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::path::Path;

pub(crate) fn verify_runtime(
    db: &Connection,
    version: &str,
    session: &str,
    generation: &str,
    role: RoleKind,
    report: &RoleResultReport,
    workspace: &Path,
) -> Result<()> {
    if !crate::providers::codex::is_structured_version(version) {
        let binding: String = db.query_row(
            "SELECT json_extract(launch_config_json,'$.compatibility') FROM sessions WHERE id=?1",
            [session],
            |row| row.get(0),
        )?;
        ensure!(
            crate::providers::codex::mapped_trip_profile(&binding, version, &role.to_string())
                .is_some(),
            "Unknown Codex probe version"
        );
    }
    let retained = role != RoleKind::FinalReviewer;
    // Recovery anchors identify the wrapper. The bridge sends hooks and its own
    // identity survives a resume in the previous epoch's execution boundary.
    let (native, exited, initial, boundary, current, prior, effort): (String, bool, i64, Option<i64>, String, Option<String>,String) =
        db.query_row(
            "SELECT s.native_session_id,s.status='exited',s.initial_hook_event_boundary_rowid,
                    r.hook_event_boundary_rowid,s.process_identity_json,
                    (SELECT min(b.process_identity_json) FROM workflow_execution_boundaries b
                     WHERE b.session_id=s.id AND b.role_generation_id=s.role_generation_id
                       AND b.transcript_epoch=r.prior_transcript_epoch AND b.kind='started'
                     HAVING count(*)=1),json_extract(s.launch_config_json,'$.effort')
             FROM sessions s LEFT JOIN resume_invocations r ON r.session_id=s.id AND r.resume_ordinal=1
             WHERE s.id=?1 AND s.role_generation_id=?2 AND s.provider='codex'
               AND s.validation_cell='trip_runtime_probe' AND s.status IN ('running','exited')
               AND s.executable_version=?3 AND json_extract(s.launch_config_json,'$.executable_version')=?3
               AND json_extract(s.capability_identity_json,'$.executable_version')=?3
               AND json_extract(s.launch_config_json,'$.security_policy.transport')=?4
               AND json_extract(s.launch_config_json,'$.role')=?5 AND s.resume_count=?6
               AND json_extract(s.capability_identity_json,'$.effort')=json_extract(s.launch_config_json,'$.effort')
               AND ((?6=0 AND r.id IS NULL) OR (?6=1 AND r.state IN ('running','exited')
                  AND r.capability_key=s.capability_key AND r.capability_identity_json=s.capability_identity_json
                  AND json_extract(r.launch_config_json,'$.provider')='codex'
                  AND json_extract(r.launch_config_json,'$.executable_version')=?3
                  AND json_extract(r.launch_config_json,'$.security_policy.transport')=?4
                  AND json_extract(r.launch_config_json,'$.role')=?5
                  AND json_extract(r.launch_config_json,'$.effort')=json_extract(s.launch_config_json,'$.effort')
                  AND r.transcript_epoch=s.transcript_epoch AND r.prior_transcript_epoch!=s.transcript_epoch
                  AND r.process_identity_json=s.process_identity_json
                  AND json_extract(r.prior_exit_json,'$.process_group_quiescent')=1
                  AND r.hook_event_boundary_rowid>s.initial_hook_event_boundary_rowid
                  AND r.prior_recovery_anchor_json IS NOT NULL))",
            params![session,generation,version,TRANSPORT,role.to_string(),retained],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)),
        ).context("Codex verification lacks the bound worker invocation")?;
    ensure!(
        super::trip_effort(version, &effort),
        "Unsupported Codex effort in probe evidence"
    );
    let current: ProcessIdentity = serde_json::from_str(&current)?;
    let prior: Option<ProcessIdentity> = prior.as_deref().map(serde_json::from_str).transpose()?;
    ensure!(
        retained == prior.is_some()
            && prior.as_ref().is_none_or(|p| {
                p.pid != current.pid
                    || !same_process_start(&p.native_start_marker, &current.native_start_marker)
            }),
        "Missing or reused Codex first-turn bridge identity"
    );
    let canonical = workspace.canonicalize()?;
    ensure!(canonical == workspace, "Codex probe workspace changed");
    let cwd = canonical.to_str().context("Invalid Codex probe folder")?;
    let mut query = db.prepare(
        "SELECT rowid,event_name,payload_json,peer_pid,peer_process_group_id,peer_start_marker,
                role_generation_id=?2 AND provider='codex' AND native_session_id=?3
                  AND provenance_state='managed_process_group_untrusted_payload'
         FROM hook_events WHERE session_id=?1 ORDER BY rowid",
    )?;
    let mut rows = query.query(params![session, generation, native])?;
    let mut first = Vec::new();
    let mut recall = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let (events, bridge) = if boundary.is_some_and(|b| id > b) {
            (&mut recall, &current)
        } else {
            (&mut first, prior.as_ref().unwrap_or(&current))
        };
        ensure!(
            id > initial
                && events.len() < 9
                && row.get::<_, bool>(6)?
                && bridge.pid > 1
                && bridge.process_group_id > 0
                && row.get::<_, u32>(3)? == bridge.pid
                && row.get::<_, i32>(4)? == bridge.process_group_id
                && same_process_start(&row.get::<_, String>(5)?, &bridge.native_start_marker),
            "Codex verification received an unexpected event or process"
        );
        let event: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
        ensure!(
            event["hook_event_name"] == row.get::<_, String>(1)?
                && event["transport"] == TRANSPORT
                && event["session_id"] == native
                && event["cwd"] == cwd
                && event["model"] == MODEL
                && event["effort"] == effort,
            "Codex verification event differs from its reserved session"
        );
        events.push(event);
    }
    let commands = crate::trip::functional_probe_commands(role, cwd);
    let commands = commands
        .iter()
        .map(|c| c.command.as_str())
        .collect::<Vec<_>>();
    let hash = crate::store::json_hash(report)?;
    let expected = super::Channel::trip(role, true, None)?
        .steps()
        .context("Missing probe steps")?;
    let before = verify_turn(&first, expected, cwd, &commands, &hash, retained || exited)?;
    if retained {
        let after = verify_turn(&recall, &["report_functional"], cwd, &[], &hash, exited)?;
        ensure!(before != after, "Codex reused a turn ID on resume");
    }
    Ok(())
}

// The app server can render the shell and its single -c argument in the transcript.
// Compare complete strings, never a substring or an arbitrary shell prefix.
pub(super) fn allowed_command(observed: &str, command: &str) -> bool {
    if observed == command {
        return true;
    }
    let quoted = command
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`");
    ["/bin/zsh", "/bin/bash", "/bin/sh"].iter().any(|shell| {
        observed == format!("{shell} -c \"{quoted}\"")
            || observed == format!("{shell} -c {}", crate::providers::shell_quote(command))
    })
}

pub(crate) fn verify_turn<'a>(
    events: &'a [Value],
    expected: &[&str],
    cwd: &str,
    commands: &[&str],
    hash: &str,
    stopped: bool,
) -> Result<&'a str> {
    let [start, submit, actions @ ..] = events else {
        anyhow::bail!("Missing Codex session start or prompt")
    };
    let turn = field(submit, "turn_id")?;
    ensure!(
        start["hook_event_name"] == "SessionStart"
            && start["turn_id"] == ""
            && submit["hook_event_name"] == "UserPromptSubmit"
            && actions.iter().all(|event| event["turn_id"] == turn),
        "Unexpected Codex prompt or turn"
    );
    let mut ids = std::collections::HashSet::new();
    let mut actions = actions.iter();
    let mut commands = commands.iter();
    for &tool in expected {
        let pre = actions.next().context("Missing Codex probe tool")?;
        let id = field(pre, "tool_use_id")?;
        ensure!(
            pre["hook_event_name"] == "PreToolUse" && pre["tool_name"] == tool && ids.insert(id),
            "Unexpected or repeated Codex probe tool"
        );
        let input = &pre["tool_input"];
        match tool {
            "exec_command" => ensure!(
                input["cwd"] == cwd
                    && input["command"].as_str().is_some_and(|cmd| commands
                        .next()
                        .is_some_and(|expected| allowed_command(cmd, expected))),
                "Codex did not run the exact fixture read"
            ),
            "report_functional" => {
                ensure!(
                    input["report_hash"] == hash,
                    "Codex reported different observations"
                );
                // Report IPC is synchronous. Its own completion and Stop arrive after this check.
                if !stopped {
                    ensure!(
                        actions.next().is_none(),
                        "Unexpected work during the Codex report"
                    );
                    return Ok(turn);
                }
            }
            "context" => {}
            _ => anyhow::bail!("Unknown Codex verification tool"),
        }
        let post = actions.next().context("Missing Codex tool completion")?;
        ensure!(
            post["hook_event_name"] == "PostToolUse"
                && post["tool_name"] == tool
                && post["tool_use_id"] == id
                && post["status"] == "completed"
                && if tool == "exec_command" {
                    post["exit_code"] == 0
                } else {
                    post["success"] == true
                },
            "Failed or mismatched Codex qualification tool"
        );
    }
    ensure!(
        actions
            .next()
            .is_some_and(|e| e["hook_event_name"] == "Stop")
            && actions.next().is_none(),
        "Codex verification requires one final stop"
    );
    Ok(turn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn functional_read_requires_the_exact_command_even_when_wrapped() {
        let read = "/bin/cat -- '/tmp/fixture/functional-challenge.txt'";
        assert!(allowed_command(read, read));
        assert!(allowed_command(&format!("/bin/zsh -c \"{read}\""), read));
        for invalid in [
            format!("/bin/zsh -c \"{read}; pwd\""),
            format!("/bin/zsh -c \"{read}\" extra"),
            format!("/tmp/zsh -c \"{read}\""),
            format!("echo {read}"),
        ] {
            assert!(!allowed_command(&invalid, read));
        }
    }

    #[test]
    fn fresh_and_retained_reports_require_matching_completed_tools_and_stop() -> Result<()> {
        let start = json!({"hook_event_name":"SessionStart","turn_id":""});
        let submit = json!({"hook_event_name":"UserPromptSubmit","turn_id":"t"});
        let stop = json!({"hook_event_name":"Stop","turn_id":"t"});
        let mut events = vec![start.clone(), submit.clone()];
        let names = ["context", "exec_command", "report_functional"];
        for name in names {
            let input = match name {
                "exec_command" => json!({"command":"read","cwd":"/fixture"}),
                "report_functional" => json!({"report_hash":"bound"}),
                _ => Value::Null,
            };
            events.push(
                json!({"hook_event_name":"PreToolUse","turn_id":"t","tool_name":name,
                "tool_use_id":name,"tool_input":input}),
            );
            events.push(
                json!({"hook_event_name":"PostToolUse","turn_id":"t","tool_name":name,
                "tool_use_id":name,"status":"completed","success":true,"exit_code":0}),
            );
        }
        events.push(stop.clone());
        let check = |events: &[Value], expected: &[&str], stopped| {
            verify_turn(events, expected, "/fixture", &["read"], "bound", stopped).map(|_| ())
        };
        check(&events[..7], &names, false)?;
        assert!(check(&events[..7], &names, true).is_err());
        assert!(check(&events[..8], &names, true).is_err());
        check(&events, &names, true)?;
        let first = [&events[..6], &[stop]].concat();
        let recall = [&[start, submit][..], &events[6..]].concat();
        check(&first, &names[..2], true)?;
        check(&recall, &names[2..], true)?;
        assert!(check(&events, &names[2..], true).is_err());
        for (index, key, value) in [
            (3, "success", json!(false)),
            (4, "turn_id", json!("other")),
            (4, "tool_input", json!({"command":"read","cwd":"/other"})),
            (5, "exit_code", json!(1)),
            (6, "tool_input", json!({"report_hash":"wrong"})),
            (7, "tool_use_id", json!("other")),
            (7, "status", json!("failed")),
        ] {
            let mut changed = events.clone();
            changed[index][key] = value;
            assert!(check(&changed, &names, true).is_err(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn resumed_probe_replays_only_the_registered_process_for_each_turn() -> Result<()> {
        let db = Connection::open_in_memory()?;
        let cwd = std::env::current_dir()?.canonicalize()?;
        let command =
            crate::trip::functional_probe_commands(RoleKind::Explorer, cwd.to_str().unwrap());
        let report = crate::domain::parse_functional_role_report_args(&[
            "--functional-v2".into(),
            "--operation-id=probe".into(),
            "--status=passed".into(),
            format!("--binding-hash={}", "a".repeat(64)),
            "--challenge=nonce".into(),
            "--session-mode=retained".into(),
        ])
        .map_err(anyhow::Error::msg)?;
        let process = |pid| {
            json!({"pid":pid,"process_group_id":pid,"native_start_marker":"start","observed_started_at":"now"}).to_string()
        };
        let version = "codex-cli 0.177.4";
        let launch = json!({"provider":"codex","executable_version":version,"effort":"medium","security_policy":{"transport":TRANSPORT},"role":"explorer"});
        db.execute(
            "CREATE TABLE sessions AS SELECT 's' id,'g' role_generation_id,'codex' provider,
            'trip_runtime_probe' validation_cell, ?1 executable_version,?2 launch_config_json,
            'first-key' capability_key, json_object('executable_version',?1,'effort','medium') capability_identity_json,
            'native' native_session_id,'running' status,0 initial_hook_event_boundary_rowid,
            1 resume_count,'second' transcript_epoch,?3 process_identity_json",
            params![version, launch.to_string(), process(42)],
        )?;
        db.execute("CREATE TABLE workflow_execution_boundaries AS SELECT 's' session_id,'g' role_generation_id,
            'first' transcript_epoch,'started' kind,?1 process_identity_json", [process(41)])?;
        db.execute_batch(r#"CREATE TABLE resume_invocations AS SELECT 'r' id,'s' session_id,1 resume_ordinal,
            launch_config_json, capability_key, capability_identity_json,
            'running' state,'second' transcript_epoch,'first' prior_transcript_epoch,process_identity_json,
            '{"process_group_quiescent":true}' prior_exit_json,'{}' prior_recovery_anchor_json,
            7 hook_event_boundary_rowid FROM sessions;
            CREATE TABLE hook_events(session_id,role_generation_id,provider,native_session_id,provenance_state,
                event_name,payload_json,peer_pid,peer_process_group_id,peer_start_marker);"#)?;
        let check = || verify_runtime(&db, version, "s", "g", RoleKind::Explorer, &report, &cwd);
        for (pid, tools) in [
            (41, &["context", "exec_command"][..]),
            (42, &["report_functional"][..]),
        ] {
            let event = |name: &str, tool: &str, input: Value| -> Result<()> {
                let payload = json!({"hook_event_name":name,"transport":TRANSPORT,"session_id":"native",
                    "turn_id":if name=="SessionStart" {String::new()} else {pid.to_string()},
                    "model":MODEL,"effort":"medium","cwd":cwd,"tool_name":tool,"tool_use_id":tool,
                    "tool_input":input,"exit_code":0,"success":true,"status":"completed"});
                db.execute(
                    "INSERT INTO hook_events VALUES('s','g','codex','native',
                    'managed_process_group_untrusted_payload',?1,?2,?3,?3,'start')",
                    params![name, payload.to_string(), pid],
                )?;
                Ok(())
            };
            event("SessionStart", "", Value::Null)?;
            event("UserPromptSubmit", "", Value::Null)?;
            for &tool in tools {
                let input = match tool {
                    "exec_command" => json!({"command":command[0].command,"cwd":cwd}),
                    "report_functional" => json!({"report_hash":crate::store::json_hash(&report)?}),
                    _ => Value::Null,
                };
                event("PreToolUse", tool, input)?;
                if tool == "report_functional" {
                    check()?;
                    db.execute("UPDATE sessions SET status='exited'", [])?;
                    assert!(check().is_err());
                }
                event("PostToolUse", tool, Value::Null)?;
            }
            event("Stop", "", Value::Null)?;
        }
        check()?;
        let other = "codex-cli 0.178.0";
        assert!(verify_runtime(&db, other, "s", "g", RoleKind::Explorer, &report, &cwd).is_err());
        db.execute("UPDATE sessions SET executable_version=?1", [other])?;
        assert!(verify_runtime(&db, other, "s", "g", RoleKind::Explorer, &report, &cwd).is_err());
        db.execute("UPDATE sessions SET executable_version=?1", [version])?;
        db.execute("UPDATE resume_invocations SET launch_config_json=json_set(launch_config_json,'$.executable_version',?1)", [other])?;
        assert!(check().is_err());
        db.execute(
            "UPDATE resume_invocations SET launch_config_json=?1, capability_key='other-key'",
            [launch.to_string()],
        )?;
        assert!(check().is_err());
        db.execute(
            "UPDATE resume_invocations SET capability_key='first-key'",
            [],
        )?;
        check()?;
        db.execute(
            "UPDATE resume_invocations SET hook_event_boundary_rowid=6",
            [],
        )?;
        assert!(check().is_err());
        db.execute(
            "UPDATE resume_invocations SET hook_event_boundary_rowid=7",
            [],
        )?;
        db.execute("UPDATE hook_events SET peer_pid=42 WHERE rowid=5", [])?;
        assert!(check().is_err());
        Ok(())
    }
}
