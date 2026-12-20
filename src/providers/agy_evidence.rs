//! Verify AGY's actual native callbacks for the disposable functional qualification.
use crate::domain::{RoleKind, RoleResultReport};
use crate::store::json_hash;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::HashSet;

pub(crate) fn verify_runtime(
    db: &Connection,
    session: &str,
    generation: &str,
    role: RoleKind,
    report: &RoleResultReport,
) -> Result<()> {
    let (native, current, prior, exited): (String,String,Option<String>,bool) = db.query_row(
        "SELECT s.native_session_id,s.transcript_epoch,r.prior_transcript_epoch,s.status='exited'
         FROM sessions s LEFT JOIN resume_invocations r ON r.session_id=s.id AND r.resume_ordinal=1
           AND r.transcript_epoch=s.transcript_epoch AND r.process_identity_json=s.process_identity_json
           AND r.state IN ('running','exited') AND json_extract(r.prior_exit_json,'$.process_group_quiescent')=1
         WHERE s.id=?1 AND s.role_generation_id=?2 AND s.provider='agy' AND s.validation_cell='trip_runtime_probe'",
        params![session,generation], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let retained = role != RoleKind::FinalReviewer;
    ensure!(
        prior.is_some() == retained && prior.as_ref() != Some(&current),
        "AGY qualification lacks the expected native invocation history"
    );
    let mut statement = db.prepare(
        "SELECT event_name,payload_json,native_session_id=?3 AND provenance_state='managed_process_group_untrusted_payload'
           AND peer_pid>0 AND peer_process_group_id>0 AND TRIM(peer_start_marker)!=''
         FROM hook_events WHERE session_id=?1 AND role_generation_id=?2 AND provider='agy' ORDER BY rowid")?;
    let mut rows = statement.query(params![session, generation, native])?;
    let mut first = Vec::new();
    let mut recall = Vec::new();
    while let Some(row) = rows.next()? {
        ensure!(
            row.get::<_, bool>(2)?,
            "AGY native session or hook provenance changed"
        );
        let event: String = row.get(0)?;
        let payload: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
        ensure!(
            payload["matched"] == true,
            "AGY callback does not match the reserved conversation"
        );
        if payload["epoch"] == current && retained {
            recall.push((event, payload));
        } else {
            ensure!(
                recall.is_empty()
                    && payload["epoch"] == prior.as_ref().unwrap_or(&current).as_str(),
                "Unexpected AGY qualification epoch"
            );
            first.push((event, payload));
        }
    }
    let hash = json_hash(report)?;
    let mut expected = vec!["mcp_agentpane_context", "read_file"];
    if role == RoleKind::Implementer {
        expected.push("write_file");
    }
    if !retained {
        expected.push("mcp_agentpane_report_functional");
    }
    // Only the first invocation starts the conversation. Resume is established
    // above by the exact process, prior epoch and native conversation ID.
    ensure!(
        first.iter().any(|(name, _)| name == "SessionStart"),
        "Missing native AGY conversation start"
    );
    verify_turn(&first, &expected, &hash, retained || exited)?;
    if retained {
        verify_turn(&recall, &["mcp_agentpane_report_functional"], &hash, exited)?;
    }
    Ok(())
}

fn verify_turn(
    events: &[(String, Value)],
    expected: &[&str],
    report_hash: &str,
    stopped: bool,
) -> Result<()> {
    let mut started = false;
    let mut released = false;
    let mut idle = false;
    let mut ids = HashSet::new();
    let mut calls = 0;
    let mut pending: Option<&Value> = None;
    for (name, payload) in events {
        ensure!(
            !idle,
            "AGY emitted another callback after finishing the qualification turn"
        );
        match name.as_str() {
            "SessionStart" => {
                ensure!(!started && !released, "AGY session started twice");
                started = true;
            }
            "PreInvocation" if payload["task_release"] == true => {
                ensure!(
                    !released && payload["invocationNum"] == 0,
                    "Unexpected AGY qualification task release"
                );
                released = true;
            }
            "PreToolUse" if payload["allowed"] == false => {}
            "PreToolUse" => {
                let call = &payload["toolCall"];
                let id = call["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .context("Missing AGY tool call ID")?;
                let tool = call["name"].as_str().context("Missing AGY tool name")?;
                ensure!(
                    released
                        && payload["active_turn"] == true
                        && payload["allowed"] == true
                        && pending.is_none()
                        && ids.insert(id)
                        && expected.get(calls) == Some(&tool),
                    "AGY qualification tool order or authorization differs"
                );
                if tool == "mcp_agentpane_report_functional" {
                    let native_hash = payload["report_hash"]
                        .as_str()
                        .context("AGY native report arguments could not be decoded")?;
                    ensure!(
                        native_hash == report_hash,
                        "AGY native report differs from the received report"
                    );
                }
                ensure!(
                    call["arguments_hash"]
                        .as_str()
                        .is_some_and(|v| v.len() == 64),
                    "Missing AGY argument digest"
                );
                pending = Some(call);
                calls += 1;
            }
            "PostToolUse" => {
                ensure!(
                    payload["active_turn"] == true
                        && payload["tool_error"] == false
                        && pending.take() == Some(&payload["toolCall"]),
                    "AGY native tool failed or its completion differs"
                );
            }
            "Stop" => {
                ensure!(
                    payload["terminationReason"] != "ERROR",
                    "AGY reported a turn error. Check the session output before retrying verification."
                );
                ensure!(
                    released
                        && payload["active_turn"] == true
                        && payload["fullyIdle"] == true
                        && pending.is_none(),
                    "AGY turn did not reach its native idle boundary"
                );
                idle = true;
            }
            "PreInvocation" | "PostInvocation" => {}
            _ => anyhow::bail!("Unexpected event in the AGY qualification"),
        }
    }
    // The report arrives over MCP between its native PreToolUse and PostToolUse.
    // Publication repeats this check after exit and requires both the completion and Stop.
    ensure!(
        released
            && calls == expected.len()
            && (!stopped || idle)
            && (pending.is_none()
                || (!stopped && expected.last() == Some(&"mcp_agentpane_report_functional"))),
        "AGY qualification is missing a required tool completion or stop"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn publication_requires_successful_matched_tool_completions_and_native_idle() -> Result<()> {
        let hash = "a".repeat(64);
        let mut events = vec![
            ("SessionStart".into(), json!({})),
            (
                "PreInvocation".into(),
                json!({"task_release":true,"invocationNum":0}),
            ),
        ];
        let expected = [
            "mcp_agentpane_context",
            "read_file",
            "mcp_agentpane_report_functional",
        ];
        for (id, name) in expected.iter().enumerate() {
            let call = json!({"id":id.to_string(),"name":name,"arguments_hash":hash});
            events.push((
                "PreToolUse".into(),
                json!({"active_turn":true,"allowed":true,"toolCall":call,"report_hash":hash}),
            ));
            events.push((
                "PostToolUse".into(),
                json!({"active_turn":true,"toolCall":call,"tool_error":false}),
            ));
        }
        let in_report = &events[..events.len() - 1];
        verify_turn(in_report, &expected, &hash, false)?;
        assert!(verify_turn(in_report, &expected, &hash, true).is_err());
        events.push(("Stop".into(), json!({"active_turn":true,"fullyIdle":true})));
        verify_turn(&events, &expected, &hash, true)?;
        let mut recall = [&events[1..2], &events[6..]].concat();
        let recall_tools = ["mcp_agentpane_report_functional"];
        verify_turn(&recall, &recall_tools, &hash, true)?;
        recall.last_mut().unwrap().1["terminationReason"] = "ERROR".into();
        let error = verify_turn(&recall, &recall_tools, &hash, true).unwrap_err();
        assert!(error.to_string().contains("AGY reported a turn error"));
        assert!(verify_turn(&events, &expected, "different report", true).is_err());
        events[3].1["tool_error"] = true.into();
        assert!(verify_turn(&events, &expected, &hash, true).is_err());
        events[3].1["tool_error"] = false.into();
        events[3].1["toolCall"]["id"] = "another call".into();
        assert!(verify_turn(&events, &expected, &hash, true).is_err());
        Ok(())
    }
}
