use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::Value;

// Ancestry inventories uncertainty only. Every returned member must independently
// satisfy the immutable root/receipt predicate before it can authorize an effect.
fn schedule_member_candidates_in(connection: &Connection, occurrence: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare(
        "WITH RECURSIVE lineage(id) AS (
           SELECT attempt_id FROM recipe_schedule_fires WHERE id=?1 AND attempt_id IS NOT NULL
           UNION SELECT a.id FROM attempts a JOIN lineage p ON a.parent_attempt_id=p.id)
         SELECT id FROM lineage UNION SELECT g.attempt_id FROM sessions s
           JOIN role_generations g ON g.id=s.role_generation_id WHERE s.schedule_occurrence_id=?1",
    )?;
    let members = statement
        .query_map([occurrence], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(members)
}

pub(crate) fn schedule_members_in(
    connection: &Connection,
    occurrence: &str,
) -> Result<Vec<String>> {
    let members = schedule_member_candidates_in(connection, occurrence)?;
    for member in &members {
        if !schedule_attempt_member_in(connection, occurrence, member)? {
            bail!("An unrecognized scheduled descendant requires recovery; no process authority can be inferred")
        }
    }
    Ok(members)
}

pub(super) fn schedule_occurrence_stop_intent_in(
    connection: &Connection,
    occurrence: &str,
) -> Result<Option<crate::domain::ScheduleOccurrenceStopIntent>> {
    connection
        .query_row(
            "SELECT s.project_id,s.id,s.version,f.id,a.id
         FROM recipe_schedule_fires f JOIN recipe_schedules s ON s.id=f.schedule_id
         JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
           AND a.schedule_id=s.id AND a.project_id=s.project_id
           AND a.recipe_revision_id=f.recipe_revision_id
         JOIN projects p ON p.id=s.project_id AND p.internal_purpose IS NULL
         WHERE f.id=?1 AND f.allowance_reserved=1 AND f.stop_requested_at IS NULL
           AND f.outcome IN ('waiting','reserved','running','recovery_required')
           AND a.restore_invalidated_at IS NULL
           AND NOT EXISTS(SELECT 1 FROM recovery_records
             WHERE id='database-restore-hold' AND state='attention_required')",
            [occurrence],
            |row| {
                Ok(crate::domain::ScheduleOccurrenceStopIntent {
                    project_id: row.get(0)?,
                    schedule_id: row.get(1)?,
                    expected_version: row.get(2)?,
                    occurrence_id: row.get(3)?,
                    authorization_id: row.get(4)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

pub(crate) fn persist_schedule_stop_intent_in(
    tx: &Transaction<'_>,
    occurrence: &str,
    reason: &str,
    now: &str,
) -> Result<()> {
    let changed = tx.execute(
        "UPDATE recipe_schedule_fires SET outcome='stop_requested',
           stop_requested_at=COALESCE(stop_requested_at,?1),stop_reason=COALESCE(stop_reason,?2)
         WHERE id=?3 AND authorization_id IS NOT NULL AND allowance_reserved=1
           AND outcome NOT IN ('held','missed','finished')
           AND EXISTS(SELECT 1 FROM recipe_schedule_authorizations a WHERE a.id=authorization_id
             AND a.restore_invalidated_at IS NULL)",
        params![now, reason, occurrence],
    )?;
    if changed != 1 {
        bail!("The occurrence cannot acquire stop authority; retain its recovery fence")
    }
    crate::permissions::invalidate_schedule_in(tx, occurrence, reason, now)?;
    // Readiness is fenced in the same transaction as intent, including null-root waiting work.
    tx.execute(
        "UPDATE tasks SET lifecycle='cancelled',version=version+1,updated_at=?1
        WHERE id=(SELECT task_id FROM recipe_schedule_fires WHERE id=?2 AND attempt_id IS NULL)
          AND lifecycle IN ('backlog','draft','ready')",
        params![now, occurrence],
    )?;
    Ok(())
}

pub(crate) fn snapshot_schedule_stop_targets_in(
    tx: &Transaction<'_>,
    occurrence: &str,
    now: &str,
) -> Result<Vec<crate::domain::ScheduleNativeStopTarget>> {
    let members = schedule_member_candidates_in(tx, occurrence)?;
    for attempt in members {
        match schedule_attempt_member_in(tx, occurrence, &attempt) {
            Ok(true) => {}
            evidence => {
                tx.execute("UPDATE recipe_schedule_fires SET outcome='recovery_required',reason=?1 WHERE id=?2",
                    params![format!("Unrecognized occurrence member cannot authorize a stop target: {evidence:?}"),occurrence])?;
                continue;
            }
        }
        let mut statement = tx.prepare(
            "SELECT s.id,s.role_generation_id,s.transcript_epoch,r.id,
                CASE WHEN s.launch_state='reserved' THEN NULL WHEN s.resume_count>0 THEN r.process_identity_json ELSE s.process_identity_json END,
                s.schedule_authorization_id
             FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             LEFT JOIN resume_invocations r ON r.session_id=s.id AND r.transcript_epoch=s.transcript_epoch
             WHERE g.attempt_id=?1 AND s.schedule_occurrence_id=?2
               AND NOT (s.status='launch_failed' OR (s.status='exited'
                 AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1))",
        )?;
        let sessions = statement
            .query_map(params![attempt, occurrence], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        for (session, generation, epoch, resume, process, grant) in sessions {
            tx.execute("INSERT INTO recipe_schedule_stop_targets(id,occurrence_id,authorization_id,attempt_id,
                target_kind,session_id,role_generation_id,resume_invocation_id,transcript_epoch,process_identity_json,created_at,observed_at)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11) ON CONFLICT DO NOTHING",
                params![uuid::Uuid::new_v4().to_string(),occurrence,grant,attempt,
                    if resume.is_some() { "resume" } else { "session" },session,generation,resume,epoch,process,now])?;
        }
        tx.execute("INSERT INTO recipe_schedule_stop_targets(id,occurrence_id,authorization_id,attempt_id,
            target_kind,session_id,role_generation_id,resume_invocation_id,transcript_epoch,process_identity_json,created_at,observed_at)
            SELECT lower(hex(randomblob(16))),?2,r.schedule_authorization_id,?1,'resume',s.id,s.role_generation_id,r.id,
              r.transcript_epoch,r.process_identity_json,?3,?3 FROM resume_invocations r
            JOIN sessions s ON s.id=r.session_id JOIN role_generations g ON g.id=s.role_generation_id
            WHERE g.attempt_id=?1 AND r.schedule_occurrence_id=?2 AND r.transcript_epoch!=s.transcript_epoch
              AND r.state NOT IN ('exited','proven_nondelivery') ON CONFLICT DO NOTHING",params![attempt,occurrence,now])?;
        tx.execute("INSERT INTO recipe_schedule_stop_targets(id,occurrence_id,authorization_id,attempt_id,
            target_kind,check_run_id,process_identity_json,created_at,observed_at)
            SELECT lower(hex(randomblob(16))),f.id,f.authorization_id,c.attempt_id,'check',c.id,c.recovery_anchor_json,?3,?3
            FROM check_runs c JOIN recipe_schedule_fires f ON f.id=?2 WHERE c.attempt_id=?1
              AND c.status IN ('launch_reserved','running','recovery_required','launch_ambiguous')
            ON CONFLICT DO NOTHING", params![attempt,occurrence,now])?;
    }
    // A null target owns an invocation, but grants no signal authority. Bind only
    // its exact durable publication, including one that exited before this pass.
    let pending = {
        let mut statement = tx.prepare("SELECT target.id,target.attempt_id,
            CASE target.target_kind WHEN 'check' THEN c.recovery_anchor_json
              WHEN 'resume' THEN r.process_identity_json ELSE s.process_identity_json END
            FROM recipe_schedule_stop_targets target
            JOIN recipe_schedule_fires f ON f.id=target.occurrence_id
            JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
            LEFT JOIN sessions s ON s.id=target.session_id
            LEFT JOIN role_generations g ON g.id=s.role_generation_id
            LEFT JOIN resume_invocations r ON r.id=target.resume_invocation_id
            LEFT JOIN check_runs c ON c.id=target.check_run_id
            WHERE target.occurrence_id=?1 AND target.process_identity_json IS NULL
              AND target.status!='quiescent' AND target.restore_invalidated_at IS NULL
              AND a.restore_invalidated_at IS NULL AND f.authorization_id=target.authorization_id
              AND f.stop_requested_at IS NOT NULL AND f.outcome IN ('stop_requested','recovery_required')
              AND ((target.target_kind='check' AND c.attempt_id=target.attempt_id
                    AND c.recovery_anchor_json IS NOT NULL)
                OR (s.role_generation_id=target.role_generation_id AND g.attempt_id=target.attempt_id
                  AND s.schedule_occurrence_id=f.id AND s.schedule_authorization_id=a.id
                  AND s.transcript_epoch=target.transcript_epoch
                  AND ((target.target_kind='session' AND s.resume_count=0
                        AND s.launch_state!='reserved' AND s.process_identity_json IS NOT NULL)
                    OR (target.target_kind='resume' AND r.session_id=s.id
                      AND r.transcript_epoch=s.transcript_epoch AND r.state!='reserved'
                      AND r.schedule_occurrence_id=f.id AND r.schedule_authorization_id=a.id
                      AND r.process_identity_json IS NOT NULL))))")?;
        let rows = statement
            .query_map([occurrence], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (target, attempt, identity) in pending {
        if schedule_attempt_member_in(tx, occurrence, &attempt)? {
            tx.execute(
                "UPDATE recipe_schedule_stop_targets SET process_identity_json=?1,observed_at=?2
                WHERE id=?3 AND process_identity_json IS NULL",
                params![identity, now, target],
            )?;
        }
    }
    tx.execute("UPDATE recipe_schedule_stop_targets SET status='quiescent',observed_at=?2
        WHERE occurrence_id=?1 AND target_kind='check' AND restore_invalidated_at IS NULL
          AND EXISTS(SELECT 1 FROM check_runs c WHERE c.id=check_run_id AND c.attempt_id=recipe_schedule_stop_targets.attempt_id
            AND c.status NOT IN ('launch_reserved','running','recovery_required','launch_ambiguous')
            AND COALESCE(json_extract(c.evidence_json,'$.capture_incomplete'),0)=0
            AND c.recovery_anchor_json IS recipe_schedule_stop_targets.process_identity_json)",params![occurrence,now])?;
    let mut statement = tx.prepare("SELECT id,authorization_id,attempt_id,session_id,role_generation_id,
        transcript_epoch,resume_invocation_id,process_identity_json FROM recipe_schedule_stop_targets
        WHERE occurrence_id=?1 AND target_kind IN ('session','resume') AND status!='quiescent'
          AND restore_invalidated_at IS NULL ORDER BY created_at,id")?;
    let rows = statement
        .query_map([occurrence], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(
            |(
                id,
                authorization_id,
                attempt_id,
                session_id,
                role_generation_id,
                transcript_epoch,
                resume_invocation_id,
                process,
            )| {
                Ok(crate::domain::ScheduleNativeStopTarget {
                    id,
                    binding: crate::domain::ScheduleStopBinding {
                        occurrence_id: occurrence.into(),
                        authorization_id,
                        attempt_id,
                        session_id,
                        role_generation_id,
                        transcript_epoch,
                        resume_invocation_id,
                        process: process
                            .map(|value| serde_json::from_str(&value))
                            .transpose()?,
                    },
                })
            },
        )
        .collect()
}

pub(crate) fn schedule_native_target_quiescent_in(
    connection: &Connection,
    binding: &crate::domain::ScheduleStopBinding,
) -> Result<bool> {
    if !schedule_stop_is_current_in(connection, binding)? {
        return Ok(false);
    }
    Ok(connection.query_row(
        "SELECT status='launch_failed' OR (status='exited'
        AND COALESCE(json_extract(exit_json,'$.process_group_quiescent'),0)=1)
        FROM sessions WHERE id=?1 AND transcript_epoch=?2",
        params![binding.session_id, binding.transcript_epoch],
        |row| row.get(0),
    )?)
}

pub(crate) fn schedule_occurrence_quiescence_in(
    connection: &Connection,
    occurrence: &str,
    stopping: bool,
) -> Result<()> {
    for attempt in schedule_members_in(connection, occurrence)? {
        crate::workflow::single_agent_quiescence(connection, &attempt)?;
        crate::operations::require_schedule_member_effects_quiescent_in(connection, &attempt)?;
        let pending: bool = connection.query_row("SELECT
            EXISTS(SELECT 1 FROM rework_intents WHERE (parent_attempt_id=?1 OR new_attempt_id=?1)
              AND state NOT IN ('completed','cancelled'))
            OR EXISTS(SELECT 1 FROM single_agent_review_deliveries WHERE attempt_id=?1
              AND state IN ('reserved','materializing','ready','launched'))
            OR EXISTS(SELECT 1 FROM workspaces WHERE attempt_id=?1
              AND state IN ('reserved','unknown','recovery_required'))
            OR EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND status IN ('workspace_reserved','materialization_pending','needs_recovery'))
            OR (?2=0 AND EXISTS(SELECT 1 FROM workflow_result_bindings WHERE attempt_id=?1
              AND state IN ('awaiting_checks','awaiting_review','review_running','review_changes_requested')))
            OR (?2=1 AND EXISTS(SELECT 1 FROM claims WHERE attempt_id=?1
              AND state IN ('reserved','launching','running','unknown','stopping')))",
            params![attempt,stopping], |row| row.get(0))?;
        if pending {
            bail!("Occurrence preparation, transition, or workspace ownership has not settled")
        }
    }
    let unbound: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM recipe_schedule_fires f
        JOIN attempts a ON a.task_id=f.task_id WHERE f.id=?1 AND f.attempt_id IS NULL)",
        [occurrence],
        |row| row.get(0),
    )?;
    if unbound {
        bail!("Waiting occurrence has unexpected attempt ownership; recovery is required")
    }
    Ok(())
}

pub(crate) fn schedule_stop_binding_in(
    connection: &Connection,
    occurrence: &str,
) -> Result<Option<crate::domain::ScheduleStopBinding>> {
    let frozen: Option<String> = connection
        .query_row(
            "SELECT stop_process_identity_json FROM recipe_schedule_fires WHERE id=?1",
            [occurrence],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    if let Some(frozen) = frozen {
        return Ok(Some(serde_json::from_str(&frozen)?));
    }
    let binding = connection.query_row(
        "SELECT f.authorization_id,f.attempt_id,s.id,s.role_generation_id,s.transcript_epoch,
                CASE WHEN s.launch_state='reserved' THEN NULL WHEN s.resume_count>0 THEN r.process_identity_json ELSE s.process_identity_json END,
                r.id FROM recipe_schedule_fires f JOIN role_generations g ON g.attempt_id=f.attempt_id
         JOIN sessions s ON s.role_generation_id=g.id AND s.schedule_occurrence_id=f.id
         LEFT JOIN resume_invocations r ON r.session_id=s.id AND r.transcript_epoch=s.transcript_epoch
         WHERE f.id=?1 AND f.invocations_spent>0
           AND (f.stop_session_id IS NULL OR (f.stop_session_id=s.id
             AND f.stop_transcript_epoch=s.transcript_epoch AND f.stop_resume_invocation_id IS r.id))
         ORDER BY s.created_at DESC LIMIT 1", [occurrence],
        |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,
            row.get::<_,String>(4)?,row.get::<_,Option<String>>(5)?,row.get::<_,Option<String>>(6)?)),
    ).optional()?;
    binding
        .map(
            |(
                authorization_id,
                attempt_id,
                session_id,
                role_generation_id,
                transcript_epoch,
                process,
                resume_invocation_id,
            )| {
                Ok(crate::domain::ScheduleStopBinding {
                    occurrence_id: occurrence.into(),
                    authorization_id,
                    attempt_id,
                    session_id,
                    resume_invocation_id,
                    role_generation_id,
                    transcript_epoch,
                    process: process
                        .map(|value| serde_json::from_str(&value))
                        .transpose()?,
                })
            },
        )
        .transpose()
}

pub(crate) fn persist_schedule_stop_in(
    tx: &Transaction<'_>,
    binding: &crate::domain::ScheduleStopBinding,
    reason: &str,
    now: &str,
) -> Result<()> {
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM recipe_schedule_fires f JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
         WHERE f.id=?1 AND a.id=?2 AND f.attempt_id=?3 AND a.restore_invalidated_at IS NULL)",
        params![binding.occurrence_id,binding.authorization_id,binding.attempt_id], |row| row.get(0),
    )?;
    if !valid {
        bail!("Restored or changed schedule authority cannot authorize process signals")
    }
    let stopping: bool = tx.query_row(
        "SELECT stop_session_id IS NOT NULL FROM recipe_schedule_fires WHERE id=?1",
        [&binding.occurrence_id],
        |row| row.get(0),
    )?;
    if stopping && !schedule_stop_is_current_in(tx, binding)? {
        bail!("The immutable scheduled stop belongs to an earlier invocation identity")
    }
    tx.execute(
        "UPDATE recipe_schedule_fires SET outcome='stop_requested',
           stop_requested_at=COALESCE(stop_requested_at,?1),stop_reason=COALESCE(stop_reason,?2),
           stop_session_id=COALESCE(stop_session_id,?3),stop_resume_invocation_id=COALESCE(stop_resume_invocation_id,?4),
           stop_transcript_epoch=COALESCE(stop_transcript_epoch,?5),
           stop_process_identity_json=COALESCE(stop_process_identity_json,?6)
         WHERE id=?7 AND outcome NOT IN ('held','missed','finished')",
        params![now,reason,binding.session_id,binding.resume_invocation_id,binding.transcript_epoch,
            if binding.process.is_some() { Some(serde_json::to_string(binding)?) } else { None },binding.occurrence_id],
    )?;
    crate::permissions::invalidate_schedule_in(tx, &binding.occurrence_id, reason, now)?;
    Ok(())
}

pub(crate) fn schedule_stop_is_current_in(
    connection: &Connection,
    binding: &crate::domain::ScheduleStopBinding,
) -> Result<bool> {
    let target: Option<(Option<String>,Option<String>)> = connection.query_row(
        "SELECT target.process_identity_json,
           CASE WHEN target.target_kind='resume' THEN r.process_identity_json
             WHEN s.launch_state='reserved' THEN NULL ELSE s.process_identity_json END
         FROM recipe_schedule_stop_targets target
         JOIN recipe_schedule_fires f ON f.id=target.occurrence_id
         JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
         JOIN sessions s ON s.id=target.session_id JOIN role_generations g ON g.id=s.role_generation_id
         LEFT JOIN resume_invocations r ON r.id=target.resume_invocation_id
         WHERE target.occurrence_id=?1 AND target.authorization_id=?2 AND target.attempt_id=?3
           AND target.session_id=?4 AND target.role_generation_id=?5 AND target.transcript_epoch=?6
           AND target.resume_invocation_id IS ?7
           AND target.restore_invalidated_at IS NULL AND a.restore_invalidated_at IS NULL
           AND f.authorization_id=target.authorization_id AND f.stop_requested_at IS NOT NULL
           AND f.outcome IN ('stop_requested','recovery_required') AND g.attempt_id=target.attempt_id
           AND s.schedule_occurrence_id=f.id AND s.schedule_authorization_id=a.id
           AND s.transcript_epoch=target.transcript_epoch AND s.role_generation_id=target.role_generation_id
           AND ((target.target_kind='session' AND s.resume_count=0)
             OR (target.target_kind='resume' AND r.session_id=s.id AND r.transcript_epoch=s.transcript_epoch
                 AND r.schedule_occurrence_id=f.id AND r.schedule_authorization_id=a.id
                 ))",
        params![binding.occurrence_id,binding.authorization_id,binding.attempt_id,binding.session_id,
            binding.role_generation_id,binding.transcript_epoch,binding.resume_invocation_id],
        |row|Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    if let Some((frozen, current)) = target {
        let parse = |value: Option<String>| -> Result<Option<crate::domain::ProcessIdentity>> {
            Ok(value.map(|text| serde_json::from_str(&text)).transpose()?)
        };
        return Ok(parse(frozen)? == binding.process
            && parse(current)? == binding.process
            && schedule_attempt_member_in(
                connection,
                &binding.occurrence_id,
                &binding.attempt_id,
            )?);
    }
    // A known expanded target that failed exact validation cannot fall back to
    // the legacy root binding, including after target-only restore invalidation.
    let known: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM recipe_schedule_stop_targets
        WHERE occurrence_id=?1 AND session_id=?2 AND transcript_epoch=?3)",
        params![
            binding.occurrence_id,
            binding.session_id,
            binding.transcript_epoch
        ],
        |row| row.get(0),
    )?;
    if known {
        return Ok(false);
    }
    let current: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM recipe_schedule_fires f JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
         JOIN sessions s ON s.id=f.stop_session_id JOIN role_generations g ON g.id=s.role_generation_id
         WHERE f.id=?1 AND f.authorization_id=?2 AND f.attempt_id=?3 AND s.id=?4
           AND g.id=?5 AND s.transcript_epoch=?6 AND s.schedule_occurrence_id=f.id
           AND s.schedule_authorization_id=a.id AND g.attempt_id=f.attempt_id
           AND f.stop_transcript_epoch=s.transcript_epoch AND f.stop_resume_invocation_id IS ?7
           AND f.stop_requested_at IS NOT NULL AND a.restore_invalidated_at IS NULL
           AND f.outcome IN ('stop_requested','recovery_required')
           AND (?7 IS NULL OR EXISTS(SELECT 1 FROM resume_invocations r WHERE r.id=?7
             AND r.session_id=s.id AND r.transcript_epoch=s.transcript_epoch AND r.schedule_occurrence_id=f.id)))",
        params![binding.occurrence_id,binding.authorization_id,binding.attempt_id,binding.session_id,
            binding.role_generation_id,binding.transcript_epoch,binding.resume_invocation_id], |row| row.get(0),
    )?;
    if !current {
        return Ok(false);
    }
    let process: Option<String> = connection.query_row(
        "SELECT CASE WHEN s.launch_state='reserved' THEN NULL WHEN s.resume_count>0 THEN r.process_identity_json ELSE s.process_identity_json END
         FROM sessions s LEFT JOIN resume_invocations r ON r.session_id=s.id AND r.transcript_epoch=s.transcript_epoch WHERE s.id=?1",
        [&binding.session_id], |row| row.get(0))?;
    Ok(process
        .map(|value| serde_json::from_str::<crate::domain::ProcessIdentity>(&value))
        .transpose()?
        == binding.process)
}

pub(crate) fn schedule_attempt_member_in(
    connection: &Connection,
    occurrence: &str,
    attempt: &str,
) -> Result<bool> {
    let frozen: Option<(String, String, String, String, String)> = connection
        .query_row(
            "SELECT a.project_id,f.task_id,f.attempt_id,a.scope_json,a.scope_hash
         FROM recipe_schedule_fires f JOIN recipe_schedule_authorizations a
           ON a.id=f.authorization_id AND a.schedule_id=f.schedule_id
         JOIN tasks t ON t.id=f.task_id AND t.project_id=a.project_id
         WHERE f.id=?1 AND f.attempt_id IS NOT NULL",
            [occurrence],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((project, task, root, scope, hash)) = frozen else {
        return Ok(false);
    };
    let scope: Value = serde_json::from_str(&scope)?;
    if crate::store::json_hash(&scope)? != hash {
        bail!("Stored schedule authority does not match its immutable digest")
    }
    crate::workflow::single_agent_schedule_attempt_member(
        connection, &project, &task, &root, attempt, &scope,
    )
}
