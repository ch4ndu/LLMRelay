use super::*;

// A bridge may never wake again after exit or revocation. These transitions
// can settle a queued answer, but can never claim it or change a handoff.
enum Retired<'a> {
    Session(&'a str),
    Grant(&'a str),
    PriorBoot(&'a str),
}

fn cancel_unclaimed(tx: &Transaction<'_>, id: &str) -> Result<()> {
    use crate::mobile::actions;
    tx.execute(
        "UPDATE guidance_messages AS m SET state='cancelled',
           reason=CASE WHEN EXISTS(
             SELECT 1 FROM switch_intents sw WHERE sw.attempt_id=m.attempt_id
               AND sw.role='manager' AND sw.old_generation_id=m.role_generation_id
               AND sw.new_generation_id IS NULL
               AND sw.state IN ('stopping_old','ready_for_dispatch','validation_reserved')
           ) THEN ?3 ELSE ?2 END
         WHERE id=?1 AND state='queued' AND reason='mobile_manager_reply' AND message_revision=1
           AND delivery_session_id IS NULL AND delivery_transcript_epoch IS NULL
           AND delivery_resume_invocation_id IS NULL AND written_at IS NULL
           AND submitted_text IS NULL AND submitted_digest IS NULL
           AND submitted_at IS NULL AND acknowledged_at IS NULL",
        params![id, actions::MAC_REPLY, actions::MANAGER_REPLACED],
    )?;
    Ok(())
}

// The canonical action hash verifies the original opaque binding even after
// credential rotation. The audit and receipt must also agree on the author,
// operation, exact task, authored revision and message. Never infer ownership
// from a generation or the message text alone.
fn retire_replies(tx: &Transaction<'_>, retired: Retired<'_>) -> Result<()> {
    use crate::mobile::actions;
    use crate::mobile::transport::{Action, Change, Kind, Operation, Recipient};
    let (session, actor, boot) = match retired {
        Retired::Session(session) => {
            // Most session transitions have no mobile work. Use the generation index.
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM guidance_messages WHERE role_generation_id=
                   (SELECT role_generation_id FROM sessions WHERE id=?1)
                   AND state='queued' AND reason='mobile_manager_reply')",
                [session],
                |row| row.get::<_, bool>(0),
            )? {
                return Ok(());
            }
            (Some(session), None, None)
        }
        Retired::Grant(grant) => (None, Some(format!("mobile:{grant}")), None),
        Retired::PriorBoot(boot) => (None, None, Some(boot)),
    };
    let mut query = tx.prepare(
        "SELECT m.id,m.body,m.attempt_id,g.generation,rr.session_id,t.project_id,t.id,
                r.operation_id,r.actor_key,r.request_hash,r.result_json,e.actor_id
         FROM guidance_messages m
         JOIN role_generations g ON g.id=m.role_generation_id AND g.attempt_id=m.attempt_id
         JOIN attempts a ON a.id=m.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN audit_events e ON e.entity_kind='task' AND e.entity_id=t.id
           AND e.event_code='human.command.applied' AND e.actor_kind='human'
           AND e.actor_id GLOB 'mobile:*' AND (?2 IS NULL OR e.actor_id=?2)
         JOIN operation_receipts r ON r.operation_id=e.operation_id AND r.result_json=e.detail_json
           AND r.operation_kind='human_command' AND json_extract(r.result_json,'$.detail.guidance')=m.id
           AND json_extract(r.result_json,'$.state')='guidance_queued'
           AND json_extract(r.result_json,'$.detail.message_revision')=1
           AND json_type(r.result_json,'$.detail.reply_boot')='text'
           AND (?3 IS NULL OR json_extract(r.result_json,'$.detail.reply_boot')!=?3)
         JOIN role_results rr ON rr.id=json_extract(r.result_json,'$.detail.question')
           AND rr.role_generation_id=g.id AND rr.outcome='needs_input'
         JOIN sessions s ON s.id=rr.session_id AND s.role_generation_id=g.id
         WHERE m.state='queued' AND m.reason='mobile_manager_reply' AND m.message_revision=1
           AND g.role='manager' AND g.provider='codex' AND (?1 IS NULL OR s.id=?1)",
    )?;
    let mut rows = query.query(params![session, actor, boot])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        let Ok(result) =
            serde_json::from_str::<crate::domain::OperationResult>(&row.get::<_, String>(10)?)
        else {
            continue;
        };
        let detail = &result.detail;
        let (Some(question), Some(binding), Some(version)) = (
            detail["question"].as_str(),
            detail["reply_binding"].as_str(),
            result.version.filter(|v| *v > 0),
        ) else {
            continue;
        };
        let Ok(operation) = uuid::Uuid::parse_str(&row.get::<_, String>(7)?) else {
            continue;
        };
        let project: String = row.get(5)?;
        let task: String = row.get(6)?;
        let body: String = row.get(1)?;
        let author: String = row.get(11)?;
        let Some(grant) = author.strip_prefix("mobile:") else {
            continue;
        };
        if result.operation_id != operation.to_string()
            || result.entity_id != task
            || result.entity_kind != "task"
            || detail["reply_digest"] != json_hash(&body)?
            || actions::grant_actor(grant, &project, Kind::Reply)? != row.get::<_, String>(8)?
        {
            continue;
        }
        let action = Action {
            key: Operation {
                operation,
                project,
                task,
                kind: Kind::Reply,
            },
            change: Change::Reply {
                recipient: Recipient {
                    attempt: row.get(2)?,
                    generation: row.get(3)?,
                    session: row.get(4)?,
                    task_version: version - 1,
                    binding: Some(binding.into()),
                },
                question: question.into(),
                text: body,
            },
        };
        if json_hash(&action)? == row.get::<_, String>(9)? {
            ids.push(row.get::<_, String>(0)?);
        }
    }
    drop(rows);
    for id in ids {
        cancel_unclaimed(tx, &id)?;
    }
    Ok(())
}

pub(super) fn retire_session(tx: &Transaction<'_>, session: &str) -> Result<()> {
    retire_replies(tx, Retired::Session(session))
}

impl Store {
    fn retire_mobile_replies(&self, retired: Retired<'_>) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        retire_replies(&tx, retired)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn retire_phone_grant(&self, grant: &str) -> Result<()> {
        self.retire_mobile_replies(Retired::Grant(grant))
    }

    pub(crate) fn retire_prior_phone_boots(&self, current: &str) -> Result<()> {
        self.retire_mobile_replies(Retired::PriorBoot(current))
    }
}

impl Store {
    /// The bridge pulls an engine notice between turns. Never replay an uncertain
    /// delivery. Only a matching native UserPromptSubmit confirms the new turn.
    pub(crate) fn claim_codex_manager_notice(
        &self,
        context: &RoleContext,
    ) -> Result<Option<String>> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !ready(&transaction, context)? {
            return Ok(None);
        }
        let Some(body) = crate::coordinator::current_manager_notice(
            &transaction,
            &self.compatibility_bundles,
            &context.attempt_id,
        )?
        else {
            return Ok(None);
        };
        let claimed = bind_notice(&transaction, context, &body)?;
        transaction.commit()?;
        Ok(claimed.then_some(body))
    }
}

fn ready(db: &Connection, context: &RoleContext) -> Result<bool> {
    safe_boundary(db, context, false)
}

fn safe_boundary(db: &Connection, context: &RoleContext, phone: bool) -> Result<bool> {
    use crate::workflow::SETTLED_FAILED_MAIN_VERIFICATION_SQL;
    if context.role != RoleKind::Manager
        || context.provider != Provider::Codex
        || context.lane_id != "default"
        || !interactive_codex_manager(db, &context.session_id)?
        || failure_stop_fence(db, &context.attempt_id)?.is_some()
        || provider_failure_hold_in_attempt(db, &context.attempt_id)?.is_some()
    {
        return Ok(false);
    }
    let Some((accepted, stopped)) = crate::workflow::report_reminder_turn(db, &context.session_id)?
    else {
        return Ok(false);
    };
    Ok(db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM sessions s
             JOIN role_generations g ON g.id=s.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id
             JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role
               AND rs.effective_generation_id=g.id AND rs.revision=g.config_revision
             JOIN role_credentials rc ON rc.role_generation_id=g.id AND rc.revoked_at IS NULL
             LEFT JOIN resume_invocations ri ON ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
             WHERE s.id=?1 AND s.transcript_epoch=?2 AND g.id=?3 AND rc.id=?4
               AND a.id=?5 AND t.id=?6 AND p.id=?7 AND a.configuration_revision=?8
               AND g.role='manager' AND g.provider='codex' AND g.status='running'
               AND g.lane_id='default' AND s.lane_id=g.lane_id
               AND EXISTS(SELECT 1 FROM json_each(rc.permissions_json) WHERE value='read_context')
               AND s.status='running' AND s.launch_state='started' AND s.readiness_state='idle_candidate'
               AND s.process_identity_json IS NOT NULL AND s.native_session_id!=''
               AND EXISTS(SELECT 1 FROM hook_events submit JOIN hook_events stop
                 ON stop.session_id=submit.session_id
                 WHERE submit.id=?9 AND stop.id=?10 AND submit.session_id=s.id
                   AND json_type(submit.payload_json,'$.turn_id')='text'
                   AND json_extract(submit.payload_json,'$.turn_id')!=''
                   AND json_extract(stop.payload_json,'$.turn_id')=json_extract(submit.payload_json,'$.turn_id'))
               AND ((s.resume_count=0 AND ri.id IS NULL) OR (ri.resume_ordinal=s.resume_count
                 AND ri.state='running' AND ri.process_identity_json=s.process_identity_json
                 AND ri.capability_key=s.capability_key))
               AND s.setup_permit_id IS NULL AND a.setup_operation_id IS NULL AND p.internal_purpose IS NULL
               AND t.archived_at IS NULL AND t.lifecycle IN ('in_progress','validation')
               AND ((NOT ?11 AND t.attention='none' AND a.status='running')
                 OR (?11 AND t.attention='needs_input' AND a.status='needs_input'
                     AND EXISTS(SELECT 1 FROM json_each(rc.permissions_json) WHERE value='report_hook')
                     AND EXISTS(SELECT 1 FROM json_each(rc.permissions_json) WHERE value='report_result')
                     AND t.lifecycle='in_progress' AND s.interrupt_requested_at IS NULL))
               AND a.legacy_migration_required=0
               AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
               AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings run
                 WHERE run.attempt_id=a.id AND run.family!='trip')
               AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id
                 AND (c.state NOT IN ('finished','cancelled','superseded','rejected','failed','abandoned')
                   OR (c.kind='main_checkout_verify' AND c.state='failed'
                       AND NOT ({SETTLED_FAILED_MAIN_VERIFICATION_SQL}))))
               AND NOT EXISTS(SELECT 1 FROM recovery_records r WHERE r.state='attention_required'
                 AND (r.attempt_id=a.id OR r.session_id=s.id OR r.id='database-restore-hold'))
               AND NOT EXISTS(SELECT 1 FROM switch_intents sw WHERE sw.attempt_id=a.id
                 AND sw.state NOT IN {SWITCH_NON_HOLD_STATES_SQL})
               AND NOT EXISTS(SELECT 1 FROM restart_candidates restart WHERE restart.attempt_id=a.id
                 AND restart.state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
               AND NOT EXISTS(SELECT 1 FROM freeze_intents f WHERE f.attempt_id=a.id
                 AND f.state IN ('reserved','capturing','recovery_required'))
               AND NOT EXISTS(SELECT 1 FROM check_runs checks WHERE checks.attempt_id=a.id
                 AND checks.status IN ('running','launch_reserved','launch_ambiguous','recovery_required'))
               AND NOT EXISTS(SELECT 1 FROM permission_requests pr WHERE pr.attempt_id=a.id
                   AND (pr.state='pending' OR (pr.consumed_at IS NULL
                     AND pr.delivery_state NOT IN ('expired','not_delivered')))
                   AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
                     WHERE native.permission_request_id=pr.id))
               AND NOT EXISTS(SELECT 1 FROM input_leases lease WHERE lease.session_id=s.id
                 AND lease.revoked_at IS NULL AND julianday(lease.expires_at)>julianday('now'))
               AND NOT EXISTS(SELECT 1 FROM guidance_messages pending WHERE pending.attempt_id=a.id
                 AND pending.state IN ('delivery_reserved','written_awaiting_submit','delivery_unknown')))"
        ),
        params![
            context.session_id,
            context.transcript_epoch,
            context.role_generation_id,
            context.credential_id,
            context.attempt_id,
            context.task_id,
            context.project_id,
            context.configuration_revision,
            accepted,
            stopped,
            phone
        ],
        |row| row.get(0),
    )?)
}

impl Store {
    pub(crate) fn phone_reply_binding(
        db: &Connection,
        session: &str,
        question: &str,
    ) -> Result<Option<String>> {
        let Some((context, binding)) = Self::reported_question(db, session, question)? else {
            return Ok(None);
        };
        Ok(safe_boundary(db, &context, true)?.then_some(binding))
    }

    // The report must have been recorded between this invocation's submit
    // and safe Stop. An earlier question on a resumed thread is insufficient.
    fn reported_question(
        db: &Connection,
        session: &str,
        question: &str,
    ) -> Result<Option<(RoleContext, String)>> {
        let Some((submit, stop)) = crate::workflow::report_reminder_turn(db, session)? else {
            return Ok(None);
        };
        let row = db.query_row(
            "SELECT t.project_id,t.id,a.id,g.id,c.id,s.transcript_epoch,a.configuration_revision,
                json_array(s.native_session_id,s.process_identity_json,s.resume_count,ri.id,
                           s.launch_config_json,rr.summary,reported.id)
             FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN role_credentials c ON c.role_generation_id=g.id AND c.revoked_at IS NULL
             LEFT JOIN resume_invocations ri ON ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
             JOIN role_results rr ON rr.session_id=s.id AND rr.role_generation_id=g.id
             JOIN audit_events reported ON reported.operation_id=rr.operation_id
                AND reported.entity_id=s.id AND reported.event_code='role.result.recorded'
                AND reported.actor_kind='role' AND reported.actor_id=g.id
                AND json_extract(reported.detail_json,'$.result_id')=rr.id
             JOIN audit_events started ON started.entity_id=s.id AND started.event_code='provider.hook.received'
                AND json_extract(started.detail_json,'$.hook_event_id')=?3
             JOIN audit_events ended ON ended.entity_id=s.id AND ended.event_code='provider.hook.received'
                AND json_extract(ended.detail_json,'$.hook_event_id')=?4
             WHERE s.id=?1 AND rr.id=?2 AND rr.outcome='needs_input'
               AND json_type(rr.metadata_json,'$.implementation_capsule') IS NULL
               AND reported.rowid>started.rowid AND reported.rowid<ended.rowid
               AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=rr.id)",
            params![session, question, submit, stop],
            |r| Ok((RoleContext {
                project_id: r.get(0)?, task_id: r.get(1)?, attempt_id: r.get(2)?,
                role_generation_id: r.get(3)?, session_id: session.into(), credential_id: r.get(4)?,
                transcript_epoch: r.get(5)?, configuration_revision: r.get(6)?,
                role: RoleKind::Manager, provider: Provider::Codex, lane_id: "default".into(),
                permissions: Vec::new(),
            }, r.get::<_,String>(7)?)),
        ).optional()?;
        let Some((context, identity)) = row else {
            return Ok(None);
        };
        let binding = json_hash(&(&context, identity, question, submit, stop))?;
        Ok(Some((context, binding)))
    }

    pub(crate) fn claim_phone_reply(
        &self,
        context: &RoleContext,
        scope: &crate::mobile::access::Scope,
        boot: &str,
        live: &crate::supervisor::ProcessSnapshot,
    ) -> Result<Option<serde_json::Value>> {
        use crate::mobile::{access::Feature, actions, transport::Kind};
        use serde_json::{json, Value};
        let mut db = self.lock()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Revocation can win between the wake and the claim. Leave the
        // Manager waiting for ordinary input in that case.
        let Ok(_grant) = scope.authorize() else {
            return Ok(None);
        };
        if !scope.allows(&context.project_id, Feature::Guidance)
            || context.role != RoleKind::Manager
            || context.provider != Provider::Codex
            || context.lane_id != "default"
        {
            return Ok(None);
        }
        let actor = actions::actor(scope, &context.project_id, Kind::Reply)?;
        let row = tx.query_row(
            "SELECT m.id,m.body,r.operation_id,r.result_json,s.native_session_id,
                    json_extract(stop.payload_json,'$.turn_id')
             FROM guidance_messages m JOIN operation_receipts r
               ON r.actor_key=?1 AND r.operation_kind='human_command'
               AND json_extract(r.result_json,'$.detail.guidance')=m.id
             JOIN audit_events e ON e.operation_id=r.operation_id AND e.detail_json=r.result_json
               AND e.entity_id=?2 AND e.event_code='human.command.applied'
               AND e.actor_kind='human' AND e.actor_id=?6
             JOIN sessions s ON s.role_generation_id=m.role_generation_id
             JOIN hook_events stop ON stop.session_id=s.id AND stop.id=?5
             WHERE m.role_generation_id=?3 AND s.id=?4 AND m.state='queued'
               AND m.reason='mobile_manager_reply' AND m.message_revision=1
               AND m.attempt_id=?7 AND s.transcript_epoch=?8
               AND s.native_session_id IS NOT NULL AND json_type(stop.payload_json,'$.turn_id')='text'
               AND m.delivery_session_id IS NULL AND m.delivery_transcript_epoch IS NULL
               AND m.delivery_resume_invocation_id IS NULL AND m.written_at IS NULL
               AND m.submitted_text IS NULL AND m.submitted_digest IS NULL
               AND m.submitted_at IS NULL AND m.acknowledged_at IS NULL",
            params![actor,context.task_id,context.role_generation_id,context.session_id,
                crate::workflow::report_reminder_turn(&tx, &context.session_id)?.map(|p|p.1),
                format!("mobile:{}",scope.grant),context.attempt_id,context.transcript_epoch],
            |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
                    r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?)),
        ).optional()?;
        let Some((id, body, operation, raw, thread, prior)) = row else {
            return Ok(None);
        };
        if !crate::mobile::summary::text(&body)
            || body.trim_start().starts_with('/')
            || [&id, &thread, &prior]
                .iter()
                .any(|s| s.is_empty() || s.len() > 256)
        {
            return Ok(None);
        }
        let result: Value = serde_json::from_str(&raw)?;
        let detail = &result["detail"];
        let digest = json_hash(&body)?;
        if detail["message_revision"] != 1
            || detail["reply_boot"] != boot
            || detail["reply_digest"] != digest
        {
            return Ok(None);
        }
        let target = if safe_boundary(&tx, context, true)? {
            actions::manager_for_reply(
                &tx,
                &context.project_id,
                &context.task_id,
                live,
                Some((&operation, &id)),
            )?
        } else {
            None
        };
        if !target.is_some_and(|target| {
            target.generation_id == context.role_generation_id
                && target.recipient.session == context.session_id
                && result["version"] == target.recipient.task_version
                && target.recipient.binding.is_some()
                && detail["reply_binding"] == json!(target.recipient.binding)
                && target.question.is_some_and(|q| detail["question"] == q.0)
        }) {
            // This invocation consumed the only wake. A competing wait or
            // unavailable process table cannot authorize a turn. Retire only
            // the untouched answer proven to belong to this exact report.
            let Some(question) = detail["question"].as_str() else {
                return Ok(None);
            };
            let Some((owner, binding)) =
                Self::reported_question(&tx, &context.session_id, question)?
            else {
                return Ok(None);
            };
            if owner.credential_id != context.credential_id
                || owner.configuration_revision != context.configuration_revision
                || owner.project_id != context.project_id
                || owner.task_id != context.task_id
                || owner.attempt_id != context.attempt_id
                || detail["reply_binding"] != binding
            {
                return Ok(None);
            }
            cancel_unclaimed(&tx, &id)?;
            tx.commit()?;
            return Ok(None);
        }
        // This is the irreversible handoff. A lost bridge response must never
        // allow another claim, even if the next user message is identical.
        let nonce = uuid::Uuid::new_v4().to_string();
        let reason = format!(
            "phone_claim:{}",
            json_hash(&(&nonce, &thread, &prior, &digest))?
        );
        if tx.execute(
            "UPDATE guidance_messages SET state='delivery_unknown',reason=?1,written_at=?2,
               delivery_session_id=?3,delivery_transcript_epoch=?4,
               delivery_resume_invocation_id=(SELECT id FROM resume_invocations
                 WHERE session_id=?3 AND transcript_epoch=?4 ORDER BY resume_ordinal DESC LIMIT 1),
               submitted_text=body,submitted_digest=?5 WHERE id=?6 AND state='queued'",
            params![
                reason,
                Utc::now().to_rfc3339(),
                context.session_id,
                context.transcript_epoch,
                digest,
                id
            ],
        )? != 1
        {
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some(
            json!({"id":id,"nonce":nonce,"thread":thread,"prior":prior,"text":body}),
        ))
    }
}

pub(super) fn confirm_reply(
    tx: &Transaction<'_>,
    context: &crate::domain::HookInvocation,
    proof: &serde_json::Value,
    event: &serde_json::Value,
    now: &str,
) -> Result<()> {
    let id = proof["id"].as_str().context("Missing phone reply")?;
    let nonce = proof["nonce"].as_str().context("Missing claim")?;
    let prior = proof["prior"].as_str().context("Missing previous turn")?;
    let digest = proof["digest"].as_str().context("Missing submitted form")?;
    let thread = event["session_id"].as_str().context("Missing thread")?;
    let turn = event["turn_id"].as_str().context("Missing turn")?;
    let reason = format!(
        "phone_claim:{}",
        json_hash(&(nonce, thread, prior, digest))?
    );
    let body: String = tx.query_row(
        "SELECT body FROM guidance_messages WHERE id=?1 AND body=submitted_text",
        [id],
        |r| r.get(0),
    )?;
    if turn.is_empty() || turn == prior || json_hash(&body)? != digest || tx.execute(
        &format!("UPDATE guidance_messages SET state='submitted',reason='matched_phone_turn',submitted_at=?3
           WHERE role_generation_id=?1 AND {CURRENT_GUIDANCE_DELIVERY} AND id=?4
             AND delivery_transcript_epoch=?5 AND submitted_digest=?6 AND message_revision=1
             AND state='delivery_unknown' AND reason=?7
             AND EXISTS(SELECT 1 FROM sessions WHERE id=?2 AND status='running'
               AND native_session_id=?8 AND interrupt_requested_at IS NULL)"),
        params![context.role_generation_id,context.session_id,now,id,context.transcript_epoch,
                digest,reason,thread],
    )? != 1 {
        bail!("The Manager reply does not match the claimed turn")
    }
    Ok(())
}

fn bind_notice(tx: &Transaction<'_>, context: &RoleContext, body: &str) -> Result<bool> {
    if body.trim().is_empty() || body.len() > 64 * 1024 || body.contains('\0') {
        bail!("The Manager update cannot be sent as plain text. Review the task in Watch.")
    }
    let now = Utc::now().to_rfc3339();
    let claimed = tx.execute(
        "UPDATE guidance_messages SET state='written_awaiting_submit',written_at=?1,
           delivery_session_id=?2,delivery_transcript_epoch=?3,
           delivery_resume_invocation_id=(SELECT id FROM resume_invocations
             WHERE session_id=?2 AND transcript_epoch=?3 ORDER BY resume_ordinal DESC LIMIT 1),
           submitted_text=?4,submitted_digest=?5
         WHERE id=(SELECT id FROM guidance_messages
           WHERE attempt_id=?6 AND role_generation_id=?7 AND state='queued'
             AND reason IN ('engine_manager_notice','engine_plan_rejection_notice','engine_plan_rejection_notice_blocked_hold')
             AND message_revision=1 AND body=?4
             AND delivery_session_id IS NULL AND delivery_transcript_epoch IS NULL
             AND delivery_resume_invocation_id IS NULL AND written_at IS NULL
             AND submitted_text IS NULL AND submitted_digest IS NULL
             AND NOT EXISTS(SELECT 1 FROM guidance_messages previous
               WHERE previous.role_generation_id=?7 AND previous.delivery_session_id=?2
                 AND previous.delivery_transcript_epoch=?3 AND previous.submitted_text=?4
                 AND previous.state IN ('submitted','acknowledged','delivery_unknown'))
           ORDER BY created_at,rowid LIMIT 1)",
        params![
            now,
            context.session_id,
            context.transcript_epoch,
            body,
            json_hash(&body)?,
            context.attempt_id,
            context.role_generation_id
        ],
    )?;
    if claimed == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE sessions SET readiness_state='idle_verified',updated_at=?1 WHERE id=?2",
        params![now, context.session_id],
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator::running_attempt_store;
    use crate::providers::codex::{
        structured_writer::{MANAGER_TERMINAL, MODEL, TRIP_TRANSPORT},
        CATALOG_BRIDGE_VERSION,
    };
    use serde_json::json;

    const NOTICE: &str = "Implementation candidate is frozen. Inspect the evidence and propose phase code_review. Current candidate candidate.";

    fn manager(store: &Store, root: &std::path::Path, resumed: bool) -> Result<RoleContext> {
        let workspace = root.canonicalize()?.join("worktree");
        std::fs::create_dir(&workspace)?;
        let guide = b"Manager notice fixture";
        std::fs::write(workspace.join("guide"), guide)?;
        let policy = json!({
            "workspace_mode":"isolated_worktree", "workspace_ownership":"owned_worktree",
            "workflow_id":crate::trip::WORKFLOW_ID, "upstream_source_hash":crate::trip::source_hash(),
            "overlay_hash":crate::trip::overlay_hash(), "kind":"setup_fixture", "target_files_copied":false,
            "files":{"guide":hex::encode(Sha256::digest(guide))}
        });
        let launch = json!({
            "provider":"codex", "role":"manager", "model":MODEL, "effort":"high", "cwd":workspace,
            "argv":[crate::providers::CODEX_TRIP_BRIDGE], "executable_version":CATALOG_BRIDGE_VERSION,
            "security_policy":{"transport":TRIP_TRANSPORT, "manager_terminal":MANAGER_TERMINAL,
                "denied_read_floor":{"additional_denied_roots":[]}}
        });
        let db = store.lock()?;
        db.execute(
            "INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,
               workflow_id,package_version,upstream_source_hash,overlay_hash,updated_at)
             VALUES('p','ready','fixture','compatible',?1,?2,?3,?4,'now')",
            params![
                crate::trip::WORKFLOW_ID,
                crate::trip::PACKAGE_VERSION,
                crate::trip::source_hash(),
                crate::trip::overlay_hash()
            ],
        )?;
        db.execute(
            "UPDATE attempts SET workflow_version=?1,workflow_hash=?2,legacy_migration_required=0,
               phase='implementation',candidate_hash='candidate' WHERE id='a'",
            params![
                crate::trip::WORKFLOW_ID,
                crate::workflow_resources::workflow_hash()
            ],
        )?;
        db.execute(
            "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
               policy_json,state,created_at,updated_at)
             VALUES('workspace','a','identity',?1,'base','base',?2,'ready','now','now')",
            params![workspace.to_str(), policy.to_string()],
        )?;
        db.execute_batch(
            "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,
               status,authority_generation,created_at,updated_at)
             VALUES('g','a','manager','codex',1,1,'running','g','now','now');
             INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
             VALUES('manager','t','manager',1,'{}','g','now');",
        )?;
        db.execute(
            "INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
             VALUES('credential','g',?1,?2,'now')",
            params![
                auth::hash_secret("notice"),
                json!(role_permissions(RoleKind::Manager)).to_string()
            ],
        )?;
        db.execute(
            "INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,
               executable_version,transcript_epoch,readiness_state,created_at,updated_at,launch_state,
               process_identity_json,native_session_id,capability_key,resume_count)
             VALUES('s','g','codex','running',?1,?2,'epoch','idle_candidate','now','now','started',
               '{}','thread','profile',?3)",
            params![launch.to_string(), CATALOG_BRIDGE_VERSION, resumed],
        )?;
        if resumed {
            db.execute_batch(
                "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,
                   launch_config_json,capability_key,capability_identity_json,state,process_identity_json,
                   hook_event_boundary_rowid,created_at,updated_at)
                 SELECT 'resume',id,1,transcript_epoch,launch_config_json,capability_key,'{}','running',
                   process_identity_json,0,'now','now' FROM sessions WHERE id='s';",
            )?;
        }
        for hook in ["SessionStart", "UserPromptSubmit", "Stop"] {
            db.execute(
                "INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,
                   payload_json,peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
                 VALUES(?1,'s','g','codex',?1,'thread',?2,42,42,'now','managed_process_group_untrusted_payload','now')",
                params![hook, json!({"turn_id":"turn"}).to_string()],
            )?;
        }
        db.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,actor_id,event_code,entity_kind,
               entity_id,detail_json,created_at)
             VALUES('event','event','hook','g','provider.hook.received','session','s',?1,'now')",
            params![json!({"hook_event_id":"Stop","safe_idle_boundary":true}).to_string()],
        )?;
        db.execute(
            "INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at)
             VALUES ('other','a','g',?1,'queued','awaiting_supported_idle_boundary','now'),
                    ('reminder','a','g',?1,'queued','engine_role_report_reminder','now'),
                    ('stale','a','g','prior obligation','queued','engine_manager_notice','now'),
                    ('first','a','g',?1,'queued','engine_manager_notice','now'),
                    ('second','a','g',?1,'queued','engine_manager_notice','now')",
            params![NOTICE],
        )?;
        drop(db);
        let context = store.role_context("notice")?;
        let db = store.lock()?;
        crate::trip::require_attempt_ready(&db, &context.attempt_id, None)?;
        assert!(ready(&db, &context)?);
        assert_eq!(
            crate::coordinator::current_manager_notice(
                &db,
                &store.compatibility_bundles,
                &context.attempt_id
            )?
            .as_deref(),
            Some(NOTICE)
        );
        Ok(context)
    }

    #[test]
    fn manager_notice_requires_current_idle_authority_and_yields_to_keyboard_control() -> Result<()>
    {
        let (root, _, store) = running_attempt_store("manager-claim");
        let context = manager(&store, &root, false)?;
        for stale in [
            RoleContext {
                credential_id: "revoked".into(),
                ..context.clone()
            },
            RoleContext {
                transcript_epoch: "prior".into(),
                ..context.clone()
            },
        ] {
            assert_eq!(store.claim_codex_manager_notice(&stale)?, None);
        }
        for sql in [
            "UPDATE sessions SET validation_cell='trip_runtime_probe'",
            "UPDATE sessions SET launch_config_json=json_remove(launch_config_json,'$.security_policy.manager_terminal')",
            "UPDATE sessions SET readiness_state='busy'",
            "UPDATE role_credentials SET revoked_at='now'",
            "UPDATE tasks SET attention='paused'",
            "UPDATE role_settings SET effective_generation_id=NULL",
            "UPDATE guidance_messages SET state='delivery_unknown' WHERE id='other'",
            "UPDATE guidance_messages SET reason='human_guidance_edited' WHERE id IN ('first','second')",
            "DELETE FROM audit_events WHERE id='event'",
            "UPDATE hook_events SET payload_json=json_object('turn_id','previous') WHERE id='Stop'",
            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
             VALUES('pause','a','manager_stop','requested',1,'{}','now','now')",
            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
             VALUES('unsettled','a','main_checkout_verify','failed',1,'{}','now','now')",
            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
             VALUES('prior','a','main_checkout_verify','failed',1,
               json_object('actor','explorer','launch_disposition','not_started'),'now','now')",
            "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,
               project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,
               native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,
               created_at,deadline_at,state,updated_at)
             VALUES('permission','hook','connection','codex','p','t','a','s','g','manager','boot',
               'thread',(SELECT path FROM workspaces WHERE attempt_id='a'),'policy','tool','digest','{}','now','later','pending','now')",
            "INSERT INTO input_leases(session_id,lease_id_hash,owner_kind,owner_id,role_generation_id,
               process_identity_json,expires_at,created_at,updated_at)
             VALUES('s','hash','human','owner','g','{}','2999-01-01','now','now')",
        ] {
            let mut db = store.lock()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(sql, [])?;
            assert!(
                !ready(&tx, &context)? || !bind_notice(&tx, &context, NOTICE)?,
                "{sql}"
            );
            tx.rollback()?;
        }
        assert_eq!(
            store.claim_codex_manager_notice(&context)?.as_deref(),
            Some(NOTICE)
        );
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn resumed_manager_claims_once_and_only_a_matching_submit_confirms_delivery() -> Result<()> {
        let (root, _, store) = running_attempt_store("manager-submit");
        let context = manager(&store, &root, true)?;
        assert_eq!(
            store.claim_codex_manager_notice(&context)?.as_deref(),
            Some(NOTICE)
        );
        assert_eq!(store.claim_codex_manager_notice(&context)?, None);
        {
            let mut db = store.lock()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            match_submitted_guidance(&tx, "g", "s", "different", "now", "test")?;
            assert!(tx.query_row(
                "SELECT state='written_awaiting_submit' AND delivery_session_id='s'
                   AND delivery_transcript_epoch='epoch' AND delivery_resume_invocation_id='resume'
                   AND (SELECT COUNT(*) FROM guidance_messages WHERE state='queued')=4
                 FROM guidance_messages WHERE id='first'",
                [],
                |row| row.get::<_, bool>(0),
            )?);
            match_submitted_guidance(&tx, "g", "s", NOTICE, "now", "test")?;
            tx.commit()?;
        }
        assert_eq!(
            store.acknowledge_guidance(&context, "first")?["state"],
            "acknowledged"
        );
        let mut db = store.lock()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        assert!(!bind_notice(&tx, &context, NOTICE)?);
        tx.rollback()?;
        drop(db);
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
