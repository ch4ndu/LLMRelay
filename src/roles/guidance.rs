use super::{GuidanceNotDeliverable, RoleService};
use anyhow::{bail, Result};
use chrono::Utc;
use rusqlite::{params, OptionalExtension};

const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";
const MAX_GUIDANCE_INPUT_BYTES: usize = 64 * 1024;

struct GuidancePick {
    id: String,
    revision: i64,
    generation: String,
    session: String,
    epoch: String,
    resume: Option<String>,
}

impl GuidancePick {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            revision: row.get(1)?,
            generation: row.get(2)?,
            session: row.get(3)?,
            epoch: row.get(4)?,
            resume: row.get(5)?,
        })
    }
}

#[derive(Debug)]
struct GuidanceEffect(serde_json::Value);

impl std::fmt::Display for GuidanceEffect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Guidance delivery needs confirmation")
    }
}

fn guidance_outcome(db: &rusqlite::Connection, id: &str) -> Result<serde_json::Value> {
    let reminder = crate::store::is_report_reminder(db, id)?;
    Ok(db.query_row("SELECT attempt_id,state,delivery_session_id,message_revision FROM guidance_messages WHERE id=?1",
        [id], |row| {
            let state: String = row.get(1)?;
            let action = match state.as_str() {
                "cancelled" => "guidance_cancelled",
                "queued" => "guidance_deferred",
                _ => "guidance_delivery_already_claimed",
            };
            Ok(serde_json::json!({"action":action,"guidance_id":id,"state":state,
                "attempt_id":row.get::<_,String>(0)?,"session_id":row.get::<_,Option<String>>(2)?,
                "message_revision":row.get::<_,i64>(3)?,"report_reminder":reminder,"engine_generated":reminder}))
        })?)
}

pub(crate) fn guidance_submission(
    provider: &str,
    capability_identity: Option<&str>,
    body: &str,
) -> Result<String> {
    let submitted = match provider.parse::<crate::domain::Provider>() {
        Ok(crate::domain::Provider::Claude) => {
            let compatibility = capability_identity
                .and_then(|identity| serde_json::from_str::<serde_json::Value>(identity).ok())
                .and_then(|identity| {
                    serde_json::from_value::<crate::provider_compatibility::AuthorityBinding>(
                        identity["compatibility"].clone(),
                    )
                    .ok()
                });
            crate::providers::claude::literal_guidance_submission(compatibility.as_ref(), body)
                .map_err(|error| GuidanceNotDeliverable(format!("{error:#}")))?
        }
        Ok(crate::domain::Provider::Codex) => body.to_owned(),
        Ok(crate::domain::Provider::Agy) => {
            if body.trim_start().starts_with('/')
                || body.chars().any(|c| c.is_control() && c != '\n')
            {
                return Err(GuidanceNotDeliverable("AGY terminal guidance must be literal text without a leading slash command or terminal controls".into()).into());
            }
            body.to_owned()
        }
        Err(_) => {
            return Err(GuidanceNotDeliverable(format!(
                "guidance delivery is undefined for provider {provider}"
            ))
            .into())
        }
    };
    if submitted.len() + BRACKETED_PASTE_START.len() + BRACKETED_PASTE_END.len() + 1
        > MAX_GUIDANCE_INPUT_BYTES
    {
        return Err(GuidanceNotDeliverable(
            "guidance exceeds the 64 KiB input limit in the form its provider must submit".into(),
        )
        .into());
    }
    Ok(submitted)
}

impl RoleService {
    pub fn deliver_guidance(&self, guidance_id: &str) -> Result<serde_json::Value> {
        self.deliver_pick(guidance_id, None)
    }

    fn deliver_pick(
        &self,
        guidance_id: &str,
        pick: Option<&GuidancePick>,
    ) -> Result<serde_json::Value> {
        if let Some(cancelled) = self.store.cancel_stale_report_reminder(guidance_id)? {
            return Ok(cancelled);
        }
        self.store.require_execution_unheld("guidance delivery")?;
        let (
            session,
            provider,
            capability_identity,
            body,
            reason,
            attention,
            attempt,
            transcript_epoch,
            resume_invocation,
            message_revision,
        ): (
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            String,
            String,
            String,
            Option<String>,
            i64,
        ) = {
            let connection = self.store.lock()?;
            let delivery = connection
                .query_row(
                    "SELECT s.id,s.provider,s.capability_identity_json,g.body,g.reason,t.attention,a.id,
                       s.transcript_epoch,
                       (SELECT ri.id FROM resume_invocations ri
                        WHERE ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
                        ORDER BY ri.resume_ordinal DESC LIMIT 1),g.message_revision
                     FROM guidance_messages g
                 JOIN sessions s ON s.role_generation_id=g.role_generation_id
                 JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
                 WHERE g.id=?1 AND g.state='queued' AND s.status='running'
                   AND s.readiness_state='idle_candidate'
                   AND (?2 IS NULL OR (s.id=?2 AND g.message_revision=?3 AND g.role_generation_id=?4
                     AND s.transcript_epoch=?5 AND (SELECT ri.id FROM resume_invocations ri WHERE ri.session_id=s.id
                      AND ri.transcript_epoch=s.transcript_epoch ORDER BY ri.resume_ordinal DESC LIMIT 1) IS ?6))
                 ORDER BY s.created_at DESC LIMIT 1",
                    params![guidance_id,pick.map(|p|&p.session),pick.map(|p|p.revision),pick.map(|p|&p.generation),
                            pick.map(|p|&p.epoch),pick.and_then(|p|p.resume.as_deref())],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                            row.get(7)?,
                            row.get(8)?,
                            row.get(9)?,
                        ))
                    },
                )
                .optional()?;
            match delivery {
                Some(current) => current,
                None => return guidance_outcome(&connection, guidance_id),
            }
        };
        let report_reminder = {
            let connection = self.store.lock()?;
            crate::store::is_report_reminder(&connection, guidance_id)?
        };
        if reason.as_deref() == Some("mobile_manager_reply") {
            bail!("Only the waiting Manager can claim this phone reply.")
        }
        let manager_notice = matches!(
            reason.as_deref(),
            Some("engine_manager_notice")
                | Some("engine_plan_rejection_notice")
                | Some("engine_plan_rejection_notice_blocked_hold")
        );
        let engine_generated = report_reminder || manager_notice;
        let target_wait = || {
            serde_json::json!({
                "action":"guidance_queued","guidance_id":guidance_id,"session_id":session,
                "attempt_id":attempt,"state":"queued","reason":"target_review_required",
                "engine_generated":engine_generated
            })
        };
        if !report_reminder {
            use crate::delivery::target::gate::{self, Status, Step};
            if !matches!(
                gate::poll(&*self.store.lock()?, &attempt, Step::InitialWork),
                Status::Ordinary | Status::FinishRound
            ) {
                return Ok(target_wait());
            }
        }
        if engine_generated
            && matches!(
                attention.as_str(),
                "paused" | "pause_requested" | "needs_recovery"
            )
        {
            let connection = self.store.lock()?;
            connection.execute(
                "UPDATE guidance_messages SET reason='engine_plan_rejection_notice_blocked_hold'
                 WHERE id=?1 AND state='queued'
                   AND reason IN ('engine_plan_rejection_notice','engine_plan_rejection_notice_blocked_hold')",
                params![guidance_id],
            )?;
            return Ok(serde_json::json!({
                "action":"guidance_queued",
                "guidance_id":guidance_id,
                "session_id":session,
                "attempt_id":attempt,
                "state":"queued",
                "reason":"engine_notice_blocked_by_task_hold",
                "engine_generated":true
            }));
        }
        let held_queued = |held: &crate::store::ProviderFailureHeld| {
            serde_json::json!({"action":"guidance_queued","guidance_id":guidance_id,"session_id":session,"attempt_id":attempt,
                "state":"queued","reason":"provider_failure_hold","hold_id":held.hold_id,"engine_generated":engine_generated})
        };
        let held = {
            let connection = self.store.lock()?;
            crate::store::provider_failure_hold_for_session(&connection, &session)?
        };
        if let Some(held) = held {
            return Ok(held_queued(&held));
        }
        let notify_bridge = {
            let connection = self.store.lock()?;
            manager_notice && crate::store::interactive_codex_manager(&connection, &session)?
        };
        if notify_bridge {
            // The structured bridge and its display are long-lived children.
            // Wake the authenticated idle bridge without pasting into the TUI.
            // The claim rechecks the obligation, Stop and input ownership.
            if self.store.active_input_lease_owner(&session)?.is_none() {
                self.supervisor.notify_manager_notice(&session)?;
            }
            return Ok(serde_json::json!({
                "action":"guidance_queued","guidance_id":guidance_id,
                "attempt_id":attempt,"session_id":session,"state":"queued",
                "reason":"awaiting_manager_turn","engine_generated":true
            }));
        }
        if !self.supervisor.native_idle_ready(&session)? {
            return Ok(
                serde_json::json!({"action":"guidance_queued","guidance_id":guidance_id,"session_id":session,"attempt_id":attempt,"state":"queued","reason":"native_hook_or_tool_descendants_active","engine_generated":engine_generated}),
            );
        }
        let submitted = guidance_submission(&provider, capability_identity.as_deref(), &body)?;
        let submitted_digest = crate::store::json_hash(&submitted)?;
        let (lease, _) = match self.supervisor.acquire_input_for(
            crate::store::InputLeasePurpose::AutomatedGuidance,
            &session,
            &format!("guidance:{guidance_id}"),
            30,
        ) {
            Ok(lease) => lease,
            Err(error) => {
                if let Some(held) = crate::store::ProviderFailureHeld::in_error(&error) {
                    return Ok(held_queued(held));
                }
                return Ok(
                    serde_json::json!({"action":"guidance_queued","guidance_id":guidance_id,"session_id":session,"attempt_id":attempt,
                "state":"queued","reason":"input_owned_or_process_not_ready","detail":format!("{error:#}"),"engine_generated":engine_generated}),
                );
            }
        };
        // All work after acquisition stays in this scope so the exact lease is released on every exit.
        let mut reserved = false;
        let mut pasted = false;
        let delivery = (|| -> Result<Option<serde_json::Value>> {
            reserved = match self.store.reserve_leased_guidance(
                guidance_id,
                &session,
                &transcript_epoch,
                resume_invocation.as_deref(),
                &submitted,
                message_revision,
                Some(&lease),
            ) {
                Ok(crate::store::GuidanceReservation::Reserved) => true,
                Ok(
                    outcome @ (crate::store::GuidanceReservation::Edited
                    | crate::store::GuidanceReservation::Cancelled),
                ) => {
                    let cancelled = outcome == crate::store::GuidanceReservation::Cancelled;
                    return Ok(Some(
                        serde_json::json!({"action":if cancelled {"guidance_cancelled"} else {"guidance_deferred"},"guidance_id":guidance_id,"attempt_id":attempt,"session_id":session,"state":if cancelled {"cancelled"} else {"queued"},"reason":"human_guidance_changed_before_reservation"}),
                    ));
                }
                Ok(crate::store::GuidanceReservation::Conflict) => false,
                Err(error) if crate::delivery::target::gate::held(&error) => {
                    return Ok(Some(target_wait()));
                }
                Err(error) => {
                    return match crate::store::ProviderFailureHeld::in_error(&error) {
                        Some(held) => Ok(Some(held_queued(held))),
                        None => Err(error),
                    }
                }
            };
            if !reserved {
                let connection = self.store.lock()?;
                let held: bool = connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM guidance_messages g
                     JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
                     WHERE g.id=?1 AND g.state='queued'
                       AND g.reason IN ('engine_plan_rejection_notice','engine_plan_rejection_notice_blocked_hold')
                       AND t.attention IN ('paused','pause_requested','needs_recovery'))",
                    params![guidance_id],
                    |row| row.get(0),
                )?;
                if !held {
                    return guidance_outcome(&connection, guidance_id).map(Some);
                }
                connection.execute(
                    "UPDATE guidance_messages SET reason='engine_plan_rejection_notice_blocked_hold'
                     WHERE id=?1 AND state='queued'",
                    params![guidance_id],
                )?;
                return Ok(Some(serde_json::json!({
                    "action":"guidance_queued",
                    "guidance_id":guidance_id,
                    "session_id":session,
                    "attempt_id":attempt,
                    "state":"queued",
                    "reason":"engine_notice_blocked_by_task_hold",
                    "engine_generated":true
                })));
            }
            let mut bytes = Vec::with_capacity(
                BRACKETED_PASTE_START.len() + submitted.len() + BRACKETED_PASTE_END.len(),
            );
            bytes.extend_from_slice(BRACKETED_PASTE_START);
            bytes.extend_from_slice(submitted.as_bytes());
            bytes.extend_from_slice(BRACKETED_PASTE_END);
            self.supervisor
                .write_guidance_input(&session, &lease, guidance_id, &bytes)?;
            pasted = true;
            {
                let connection = self.store.lock()?;
                let changed = connection.execute(
                    "UPDATE guidance_messages SET state='written_awaiting_submit',reason='written_through_verified_input_lease',written_at=?1
                     WHERE id=?2 AND state='delivery_reserved' AND submitted_digest=?3",
                    params![Utc::now().to_rfc3339(),guidance_id,submitted_digest],
                )?;
                if changed != 1 {
                    bail!("guidance delivery reservation changed before submit")
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            self.supervisor
                .write_guidance_input(&session, &lease, guidance_id, b"\r")?;
            Ok(None)
        })();
        let release = if report_reminder {
            self.store
                .release_report_reminder_input(&session, &lease, guidance_id)
        } else {
            self.supervisor.release_input(&session, &lease)
        };
        let delivery = match delivery {
            Err(error)
                if report_reminder
                    && !pasted
                    && error.is::<crate::store::ReportReminderRefused>() =>
            {
                self.store
                    .cancel_report_reminder_before_write(guidance_id, &error.to_string())
                    .map(Some)
            }
            Err(error) if reserved => {
                let recorded = self.store.lock().and_then(|connection| {
                    connection.execute(
                        "UPDATE guidance_messages SET state='delivery_unknown',reason=?1 WHERE id=?2 AND state IN ('delivery_reserved','written_awaiting_submit')",
                        params![format!("{error:#}"),guidance_id],
                    )?;
                    Ok(())
                });
                Err(match recorded {
                    Ok(()) => error.context("guidance write outcome is not confirmed"),
                    Err(recording_error) => error.context(format!(
                        "guidance failure-state recording also failed: {recording_error:#}"
                    )),
                })
            }
            delivery => delivery,
        };
        let outcome = (|| match (delivery, release) {
            (Ok(Some(queued)), Ok(())) => Ok(queued),
            (Ok(None), Ok(())) => {
                let state: String = self.store.lock()?.query_row(
                    "SELECT state FROM guidance_messages WHERE id=?1",
                    params![guidance_id],
                    |row| row.get(0),
                )?;
                let acknowledged = state == "acknowledged";
                Ok(
                    serde_json::json!({"action":"guidance_delivered","guidance_id":guidance_id,"session_id":session,"attempt_id":attempt,"state":state,"acknowledged":acknowledged,"engine_generated":engine_generated,"report_reminder":report_reminder}),
                )
            }
            (Ok(_), Err(release_error)) => {
                Err(release_error.context("failed to release the guidance input lease"))
            }
            (Err(error), Ok(())) => Err(error),
            (Err(error), Err(release_error)) => Err(error.context(format!(
                "the guidance input lease was also not released: {release_error:#}"
            ))),
        })();
        if !reserved || pick.is_none() {
            return outcome;
        }
        outcome.map_err(|error| {
            error.context(GuidanceEffect(serde_json::json!({
                "guidance_id":guidance_id,"message_revision":message_revision,
                "role_generation_id":pick.map(|p|&p.generation),"session_id":session,
                "transcript_epoch":transcript_epoch,"resume_invocation_id":resume_invocation,
                "submitted_digest":submitted_digest,"report_reminder":report_reminder
            })))
        })
    }

    pub fn deliver_next_for_session(&self, session_id: &str) -> Result<Option<serde_json::Value>> {
        self.deliver_next_after_selection(session_id, || {})
    }

    pub(crate) fn deliver_next_after_selection(
        &self,
        session_id: &str,
        selected: impl FnOnce(),
    ) -> Result<Option<serde_json::Value>> {
        let mut selected = Some(selected);
        for _ in 0..4 {
            let guidance = {
                let connection = self.store.lock()?;
                if crate::store::interactive_codex_manager(&connection, session_id)? {
                    let attempt: String = connection.query_row(
                        "SELECT rg.attempt_id FROM sessions s JOIN role_generations rg
                         ON rg.id=s.role_generation_id WHERE s.id=?1",
                        [session_id],
                        |row| row.get(0),
                    )?;
                    let Some(body) = crate::coordinator::current_manager_notice(
                        &connection,
                        &self.store.compatibility_bundles,
                        &attempt,
                    )?
                    else {
                        return Ok(None);
                    };
                    connection.query_row(
                        "SELECT g.id,g.message_revision,g.role_generation_id,s.id,s.transcript_epoch,
                          (SELECT ri.id FROM resume_invocations ri WHERE ri.session_id=s.id
                           AND ri.transcript_epoch=s.transcript_epoch ORDER BY ri.resume_ordinal DESC LIMIT 1)
                         FROM guidance_messages g JOIN sessions s
                           ON s.role_generation_id=g.role_generation_id
                         WHERE s.id=?1 AND s.status='running' AND s.readiness_state='idle_candidate'
                           AND g.state='queued' AND g.body=?2
                           AND g.reason IN ('engine_manager_notice','engine_plan_rejection_notice','engine_plan_rejection_notice_blocked_hold')
                         ORDER BY g.created_at,g.rowid LIMIT 1",
                        params![session_id,body], GuidancePick::read,
                    ).optional()?
                } else {
                    connection.query_row(
                        "SELECT g.id,g.message_revision,g.role_generation_id,s.id,s.transcript_epoch,
                           (SELECT ri.id FROM resume_invocations ri WHERE ri.session_id=s.id
                            AND ri.transcript_epoch=s.transcript_epoch ORDER BY ri.resume_ordinal DESC LIMIT 1)
                         FROM guidance_messages g JOIN sessions s ON s.role_generation_id=g.role_generation_id
                         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
                         WHERE s.id=?1 AND s.status='running' AND s.readiness_state='idle_candidate' AND g.state='queued'
                         ORDER BY CASE WHEN g.reason IN ('engine_plan_rejection_notice','engine_plan_rejection_notice_blocked_hold')
                           AND t.attention IN ('paused','pause_requested','needs_recovery') THEN 1 ELSE 0 END,
                           g.created_at,g.rowid LIMIT 1",
                        params![session_id],GuidancePick::read,
                    ).optional()?
                }
            };
            let Some(pick) = guidance else {
                return Ok(None);
            };
            if let Some(callback) = selected.take() {
                callback();
            }
            let result = self.deliver_pick(&pick.id, Some(&pick))?;
            if result["action"] != "guidance_cancelled" {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    pub fn retry_ready_guidance(&self) -> Result<Vec<serde_json::Value>> {
        self.retry_ready_guidance_excluding(&std::collections::HashSet::new())
    }

    pub(crate) fn retry_ready_guidance_excluding(
        &self,
        excluded_attempts: &std::collections::HashSet<String>,
    ) -> Result<Vec<serde_json::Value>> {
        let sessions = {
            let connection = self.store.lock()?;
            let mut statement=connection.prepare(&format!("SELECT DISTINCT s.id,rg.attempt_id FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id JOIN guidance_messages g ON g.role_generation_id=s.role_generation_id WHERE s.status='running' AND s.readiness_state='idle_candidate' AND g.state='queued' AND {} AND NOT {}", crate::coordinator::coordinator_hold_absent("rg.attempt_id"), crate::store::provider_failure_hold_restricts("rg.attempt_id", "rg.role", "rg.lane_id")))?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut outcomes = Vec::new();
        for (session, attempt) in sessions {
            if excluded_attempts.contains(&attempt) {
                continue;
            }
            let outcome = self.deliver_next_for_session(&session).map_err(|error| {
                let (effect, identity) = match error.downcast_ref::<GuidanceEffect>() {
                    Some(held) => (crate::coordinator::StepEffect::Possible, held.0.clone()),
                    None => (
                        crate::coordinator::StepEffect::None,
                        serde_json::json!({"session_id":session}),
                    ),
                };
                crate::coordinator::subject_failure(
                    error,
                    &attempt,
                    crate::coordinator::SubjectStep::GuidanceDelivery,
                    effect,
                    identity,
                )
            })?;
            if let Some(outcome) = outcome {
                let delivered = match outcome.get("action").and_then(|action| action.as_str()) {
                    Some(
                        "guidance_cancelled"
                        | "guidance_deferred"
                        | "guidance_queued"
                        | "guidance_delivery_already_claimed",
                    ) => false,
                    _ => outcome.get("state").and_then(|state| state.as_str()) != Some("queued"),
                };
                outcomes.push(outcome);
                if delivered {
                    break;
                }
            }
        }
        Ok(outcomes)
    }
}
