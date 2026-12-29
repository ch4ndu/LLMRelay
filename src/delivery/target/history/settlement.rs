use super::{super::settlement::Turn, json_hash, Value};
use crate::domain::{same_process_start, ObservedProcessIdentity, ProcessGenerationAnchor};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;

// The coordinator's event names a reason, not a request. Only a unique closed
// cycle and its exact paid turn can attribute it to this candidate.
pub(in crate::delivery::target) struct Cycle {
    pub binding: String,
    pub epoch: String,
    pub invocation: Option<String>,
    pub prior: Option<String>,
    pub lost: bool,
}

pub(in crate::delivery::target) fn cycle(
    db: &Connection,
    request: &str,
    snapshot: &str,
    repeat: Option<&str>,
) -> Result<Option<Cycle>> {
    let mut statement = db.prepare_cached(
        "SELECT json_array(h.operation_id,h.request_hash,h.authorized_task_version,h.cycle,h.detail_json,
            h.approved_code_request_id,h.final_request_id,h.final_result_id,h.reviewer_profile_hash,
            h.plan_hash,h.configuration_hash,h.created_at,h.closed_reason,p.native_session_id,p.prior_epoch,
            i.resume_ordinal,i.created_at,i.updated_at,i.state,i.process_identity_json,i.error,
            e.id,e.operation_id,e.detail_json),
            coalesce(i.transcript_epoch,p.prior_epoch),i.id,i.prior_transcript_epoch,
            i.state IS 'delivery_unknown' OR (r.replacement_of IS NOT NULL AND EXISTS(
              SELECT 1 FROM recovery_records incident WHERE incident.session_id=s.id
                AND incident.attempt_id=a.id AND incident.created_at BETWEEN r.budget_spent_at AND r.updated_at)),
            h.operation_id,h.request_hash,h.detail_json,r.replacement_of IS NOT NULL
         FROM trip_repair_cycles h JOIN attempts a ON a.id=h.attempt_id AND a.task_id=h.task_id
         JOIN review_requests final ON final.id=h.final_request_id AND final.attempt_id=a.id
           AND final.review_kind='final' AND final.candidate_hash=h.prior_candidate_hash
           AND final.delivery_state='finished' AND final.budget_spent_at IS NOT NULL
           AND final.verdict='request_changes'
         JOIN role_results returned ON returned.id=h.final_result_id AND returned.session_id=final.session_id
           AND returned.role_generation_id=final.role_generation_id AND returned.outcome=final.verdict
           AND returned.consumed_at IS NOT NULL AND returned.consumed_at<=h.created_at
           AND json_extract(returned.metadata_json,'$.review_request_id')=final.id
           AND json_extract(returned.metadata_json,'$.candidate_hash')=final.candidate_hash
           AND json_extract(returned.metadata_json,'$.review_kind')='final'
           AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=returned.id)
         JOIN review_requests r ON r.id=h.review_request_id AND r.attempt_id=a.id AND r.review_kind='code'
           AND r.session_id=h.reviewer_session_id AND r.role_generation_id=h.reviewer_generation_id
           AND r.settings_revision=h.reviewer_settings_revision AND r.candidate_hash=h.candidate_hash
           AND r.budget_spent_at=h.spent_at AND r.updated_at=h.updated_at
         JOIN sessions s ON s.id=r.session_id
         JOIN trip_recheck_lineage p ON p.operation_id=h.operation_id
           AND p.prior_epoch=json_extract(h.detail_json,'$.reviewer_epoch')
         LEFT JOIN trip_review_resumes m ON m.request_id=r.id AND m.dedicated=1
           AND EXISTS(SELECT 1 FROM resume_invocations v WHERE v.id=m.invocation_id
             AND v.state NOT IN ('proven_nondelivery','proven_nondelivery_cleanup_unknown'))
         LEFT JOIN resume_invocations i ON i.id=m.invocation_id AND i.session_id=s.id
           AND i.prior_transcript_epoch=p.prior_epoch AND i.transcript_epoch!=p.prior_epoch
           AND i.state IN ('exited','delivery_unknown') AND i.updated_at<=h.updated_at
         JOIN audit_events e ON e.entity_kind='attempt' AND e.entity_id=a.id AND e.actor_kind='service'
           AND e.event_code='attempt.final_repair_recheck.closed' AND e.created_at=h.updated_at
           AND json_extract(e.detail_json,'$.closed_reason')=h.closed_reason
         WHERE h.review_request_id=?1 AND h.candidate_snapshot_id=?2 AND h.state='closed' AND h.verdict IS NULL
           AND h.provenance_kind='normal_final_request_changes'
           AND length(trim(p.prior_epoch))>0
           AND NOT EXISTS(SELECT 1 FROM trip_review_resumes other
             JOIN resume_invocations v ON v.id=other.invocation_id
             WHERE other.request_id=r.id AND other.invocation_id IS NOT i.id
               AND v.state!='proven_nondelivery')
           AND h.plan_hash=a.plan_hash AND h.configuration_hash IS a.configuration_hash
           AND h.cycle BETWEEN 1 AND a.final_repair_round AND h.cycle=json_extract(h.detail_json,'$.cycle')
           AND (?3 IS NULL OR coalesce(i.transcript_epoch,p.prior_epoch)=(
             SELECT prior_epoch FROM trip_recheck_lineage WHERE operation_id=?3))
           AND ((r.replacement_of IS NULL AND s.native_session_id=p.native_session_id
             AND length(trim(p.native_session_id))>0
             AND h.spent_at BETWEEN i.created_at AND i.updated_at)
            OR (r.replacement_of IS NOT NULL AND m.invocation_id IS NULL AND p.native_session_id IS NULL
             AND r.replacement_operation=h.operation_id AND json_extract(h.detail_json,'$.replacement_of')=r.replacement_of
             AND json_extract(h.detail_json,'$.replacement_session_id')=s.id
             AND json_extract(h.detail_json,'$.replacement_generation_id')=s.role_generation_id
             AND EXISTS(SELECT 1 FROM trip_progression_decisions d
               JOIN trip_repair_history old ON old.review_request_id=r.replacement_of
                 AND old.attempt_id=h.attempt_id AND old.cycle=h.cycle AND old.state='closed'
                 AND old.candidate_snapshot_id=h.candidate_snapshot_id AND old.candidate_hash=h.candidate_hash
                 AND old.reviewer_session_id!=s.id AND old.reviewer_generation_id!=s.role_generation_id
                 AND old.reviewer_profile_hash=h.reviewer_profile_hash
               WHERE d.operation_id=h.operation_id
               AND d.attempt_id=a.id AND d.action='replace_reviewer' AND d.gate='final_repair'
               AND json_extract(d.detail_json,'$.effect.request_id')=r.id
               AND json_extract(d.detail_json,'$.effect.replacement.consent_hash')=h.request_hash)))
           AND ((r.ambiguity_state='none' AND h.closed_reason='reviewer_exited_without_result'
             AND json_type(e.detail_json,'$.review_request_id') IS NULL
             AND NOT EXISTS(SELECT 1 FROM trip_repair_cycles other
               WHERE other.attempt_id=h.attempt_id AND other.updated_at=e.created_at
                 AND other.closed_reason=h.closed_reason AND other.operation_id!=h.operation_id))
            OR (r.ambiguity_state='human_abandoned_after_verified_quiescence'
             AND h.closed_reason='ambiguous_delivery_resolved' AND e.operation_id=h.operation_id
             AND json_extract(e.detail_json,'$.review_request_id')=r.id
             AND json_extract(e.detail_json,'$.spent_at')=h.spent_at
             AND json_extract(e.detail_json,'$.cycle')=h.cycle))
         GROUP BY r.id HAVING count(*)=1",
    )?;
    let mut rows = statement.query(params![request, snapshot, repeat])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    if !row.get::<_, bool>(8)? {
        let operation = row.get_ref(5)?.as_str()?;
        let mut detail: Value = serde_json::from_str(row.get_ref(7)?.as_str()?)?;
        let authorized = if let Some(previous) = detail["prior_request"].as_str() {
            let ordered: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM trip_repair_cycles h
                 JOIN trip_repair_history prev ON prev.attempt_id=h.attempt_id AND prev.cycle=h.cycle-1
                   AND prev.review_request_id=?2 AND prev.state='closed' AND prev.updated_at<=h.created_at
                   AND prev.reviewer_session_id=h.reviewer_session_id
                   AND prev.reviewer_generation_id=h.reviewer_generation_id
                   AND prev.reviewer_profile_hash=h.reviewer_profile_hash
                 JOIN trip_progression_decisions d ON d.operation_id=h.operation_id
                   AND d.task_id=h.task_id AND d.attempt_id=h.attempt_id AND d.created_at=h.created_at
                   AND d.action='repair' AND d.gate='final_repair'
                   AND json_extract(d.detail_json,'$.latest_review.id')=?2
                   AND json_extract(d.detail_json,'$.decision.expected_version')=h.authorized_task_version
                 WHERE h.operation_id=?1)",
                params![operation, previous], |r| r.get(0),
            )?;
            let Some(fields) = detail.as_object_mut() else {
                return Ok(None);
            };
            fields.remove("reviewer_epoch");
            ordered && detail["operation_id"] == operation
        } else {
            super::super::gate::inspection::repair::direct(db, operation, None)?
        };
        if !authorized || json_hash(&detail)? != row.get_ref(6)?.as_str()? {
            return Ok(None);
        }
    }
    Ok(Some(Cycle {
        binding: row.get(0)?,
        epoch: row.get(1)?,
        invocation: row.get(2)?,
        prior: row.get(3)?,
        lost: row.get(4)?,
    }))
}

pub(in crate::delivery::target) enum Resume {
    Original,
    Pending {
        request: String,
        refused: Vec<ObservedProcessIdentity>,
        predecessor: Option<Box<Predecessor>>,
    },
    Advanced,
}

// These fields describe the paid turn only. They never identify the new child.
#[derive(serde::Serialize)]
pub(in crate::delivery::target) struct Predecessor {
    invocation: String,
    capture: crate::store::PriorCapture,
    boot: String,
    anchor: String,
    root: i64,
    group: i64,
}

// Reopening a recheck archives the predecessor. Only the adjacent cycle may
// replace its session input, including when a refused resume restores its exit.
pub(in crate::delivery::target) fn resume(
    db: &Connection,
    request: &str,
    turn: &Turn,
) -> Result<Option<Resume>> {
    let position = db
        .query_row(
            "SELECT coalesce(i.resume_ordinal,0),s.resume_count,s.transcript_epoch
         FROM sessions s LEFT JOIN resume_invocations i ON i.id=?2 AND i.session_id=s.id
           AND i.transcript_epoch=?3
         WHERE s.id=?1 AND (?2 IS NULL OR i.id IS NOT NULL)
           AND NOT EXISTS(SELECT 1 FROM resume_invocations extra
             WHERE extra.session_id=s.id AND extra.resume_ordinal>s.resume_count)",
            params![turn.session, turn.invocation, turn.epoch],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((prior, count, epoch)) = position else {
        return Ok(None);
    };
    if prior == count {
        return Ok((epoch == turn.epoch).then_some(Resume::Original));
    }
    let mut stmt = db.prepare_cached(
        "SELECT r.id,r.attempt_id,r.delivery_state,r.prompt_text,r.handoff_json,
                r.prompt_hash,r.handoff_hash,r.operation_key,r.candidate_hash,
                json_extract(d.detail_json,'$.decision') AS command,o.request_hash
         FROM trip_repair_history h JOIN trip_repair_cycles f ON f.attempt_id=h.attempt_id
           AND f.task_id=h.task_id AND f.cycle=h.cycle+1 AND f.authorized_task_version>h.authorized_task_version
           AND f.reviewer_session_id=h.reviewer_session_id AND f.reviewer_generation_id=h.reviewer_generation_id
           AND f.reviewer_settings_revision=h.reviewer_settings_revision AND f.reviewer_profile_hash=h.reviewer_profile_hash
           AND json_extract(f.detail_json,'$.prior_request')=h.review_request_id
         JOIN trip_recheck_lineage p ON p.operation_id=f.operation_id AND p.prior_epoch=?3
         JOIN sessions s ON s.id=f.reviewer_session_id AND s.native_session_id=p.native_session_id
           AND s.role_generation_id=f.reviewer_generation_id
         JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=f.attempt_id
           AND g.config_revision=f.reviewer_settings_revision AND g.role='code_reviewer'
         JOIN trip_progression_decisions d ON d.operation_id=f.operation_id AND d.created_at=f.created_at
           AND d.task_id=f.task_id AND d.attempt_id=f.attempt_id AND d.action='repair' AND d.gate='final_repair'
           AND json_extract(d.detail_json,'$.effect.outcome')='repair'
           AND json_extract(d.detail_json,'$.latest_review.id')=h.review_request_id
           AND json_extract(d.detail_json,'$.decision.expected_version')=f.authorized_task_version
         JOIN operation_receipts o ON o.operation_id=d.operation_id AND o.actor_key='human_control'
           AND o.operation_kind='human_command' AND o.created_at=d.created_at
           AND json_extract(o.result_json,'$.operation_id')=d.operation_id
           AND json_extract(o.result_json,'$.entity_kind')='task'
           AND json_extract(o.result_json,'$.entity_id')=d.task_id
           AND json_extract(o.result_json,'$.detail')=d.detail_json
           AND json_extract(o.result_json,'$.version')=f.authorized_task_version+1
           AND json_extract(o.result_json,'$.state')='repair'
         JOIN review_requests r ON r.id=f.review_request_id AND r.attempt_id=f.attempt_id
           AND r.review_kind='code' AND r.session_id=s.id AND r.role_generation_id=f.reviewer_generation_id
           AND r.settings_revision=f.reviewer_settings_revision AND r.candidate_hash=f.candidate_hash
           AND r.replacement_of IS NULL AND r.budget_spent_at IS f.spent_at AND r.created_at>=f.created_at
         WHERE h.review_request_id=?1 AND h.reviewer_session_id=?2 AND h.state='closed'
           AND ((f.state='reserved' AND f.spent_at IS NULL AND r.verdict IS NULL
             AND r.candidate_hash=(SELECT candidate_hash FROM attempts WHERE id=r.attempt_id)
             AND NOT EXISTS(SELECT 1 FROM role_results rr WHERE rr.session_id=s.id
               AND json_extract(rr.metadata_json,'$.review_request_id')=r.id)
             AND ((r.delivery_state='nondelivered' AND r.ambiguity_state='proven_nondelivery'
               AND s.status='exited' AND s.launch_state='finished' AND s.transcript_epoch=?3)
               OR (r.delivery_state='launching' AND r.ambiguity_state='none' AND s.status='launch_reserved')))
             OR (f.spent_at IS NOT NULL AND r.ambiguity_state='none' AND s.transcript_epoch!=?3
               AND r.verdict IS f.verdict AND (
                 (f.state='spent' AND r.delivery_state='delivered' AND r.verdict IS NULL)
                 OR (f.state='approved' AND r.delivery_state='finished' AND r.verdict='approved')
                 OR (f.state='closed' AND ((r.delivery_state='abandoned' AND r.verdict IS NULL)
                   OR (r.delivery_state='finished' AND r.verdict IN ('request_changes','needs_rework')))))))
         GROUP BY h.review_request_id HAVING count(*)=1",
    )?;
    let mut rows = stmt.query(params![request, turn.session, turn.epoch])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let next: String = row.get("id")?;
    let attempt = row.get_ref("attempt_id")?.as_str()?;
    let delivery = row.get_ref("delivery_state")?.as_str()?;
    let prompt = row.get_ref("prompt_text")?.as_str()?;
    let handoff: Value = serde_json::from_str(row.get_ref("handoff_json")?.as_str()?)?;
    let decision: crate::domain::HumanCommand =
        serde_json::from_str(row.get_ref("command")?.as_str()?)?;
    let key = serde_json::json!({
        "attempt_id":attempt, "kind":"code", "candidate":row.get_ref("candidate_hash")?.as_str()?,
        "prompt":prompt, "handoff":handoff,
    });
    if json_hash(&decision)? != row.get_ref("request_hash")?.as_str()?
        || json_hash(&prompt)? != row.get_ref("prompt_hash")?.as_str()?
        || json_hash(&handoff)? != row.get_ref("handoff_hash")?.as_str()?
        || json_hash(&key)? != row.get_ref("operation_key")?.as_str()?
    {
        return Ok(None);
    }
    let pending = matches!(delivery, "launching" | "nondelivered");
    if pending && !crate::review::reservation_current(db, attempt, &next, "code")? {
        return Ok(None);
    }
    let Some((refused, predecessor)) = chain(db, turn, &next, prior, count, delivery)? else {
        return Ok(None);
    };
    Ok(Some(if pending {
        Resume::Pending {
            request: next,
            refused,
            predecessor,
        }
    } else {
        Resume::Advanced
    }))
}

fn chain(
    db: &Connection,
    turn: &Turn,
    next: &str,
    prior: i64,
    count: i64,
    delivery: &str,
) -> Result<Option<(Vec<ObservedProcessIdentity>, Option<Box<Predecessor>>)>> {
    // Ordinals are unique per session. Every intervening invocation must be
    // a refusal of this request with the very same predecessor evidence.
    let mut stmt = db.prepare_cached(
        "SELECT i.resume_ordinal,i.state,i.transcript_epoch=s.transcript_epoch,
           json_array(i.prior_launch_boot_identity,i.prior_recovery_anchor_json,
              i.prior_recovery_root_pid,i.prior_recovery_process_group_id),r.settings_revision,
           m.dedicated AND s.id=?2 AND i.prior_transcript_epoch=?3
           AND i.transcript_epoch!=?3 AND i.created_at>=r.created_at
           AND i.capability_key=s.capability_key AND i.capability_identity_json=s.capability_identity_json
           AND CASE WHEN json_valid(i.prior_exit_json) THEN
             json_extract(i.prior_exit_json,'$.process_group_quiescent')=1
             AND (i.state='spawning' OR json_type(i.prior_exit_json,'$._prior_capture') IS NULL) END
           AND (i.state NOT IN ('running','exited') OR (
             r.budget_spent_at BETWEEN i.created_at AND i.updated_at
             AND (s.transcript_epoch!=i.transcript_epoch OR i.process_identity_json=s.process_identity_json)))
           AND (i.state NOT IN ('reserved','spawning') OR (
             i.state=s.launch_state AND i.process_identity_json IS NULL AND s.exit_json IS NULL
             AND i.error IS NULL AND s.capture_error IS NULL AND i.updated_at>=i.created_at
             AND length(trim(i.prior_launch_boot_identity))>0 AND i.prior_recovery_anchor_json IS NOT NULL
             AND i.prior_recovery_root_pid>1 AND i.prior_recovery_process_group_id=i.prior_recovery_root_pid
             AND (i.state='reserved' OR (s.process_identity_json IS NULL
               AND s.recovery_anchor_json IS NULL AND s.recovery_root_pid IS NULL
               AND s.recovery_process_group_id IS NULL AND s.capture_state='capturing'
               AND NOT EXISTS(SELECT 1 FROM session_processes p
                 WHERE p.session_id=s.id AND p.last_seen_at>=i.created_at)))))
           AND (i.state!='proven_nondelivery' OR (i.error IS NOT NULL
             AND i.created_at<=i.updated_at AND (r.budget_spent_at IS NULL OR i.updated_at<=r.budget_spent_at)
             AND (i.resume_ordinal!=s.resume_count OR r.updated_at=i.updated_at)))
           AND (r.budget_spent_at IS NOT NULL OR s.transcript_epoch!=?3 OR (
             i.prior_exit_json=s.exit_json
             AND i.prior_launch_boot_identity=s.launch_boot_identity
             AND i.prior_recovery_anchor_json=s.recovery_anchor_json
             AND i.prior_recovery_root_pid=s.recovery_root_pid
             AND i.prior_recovery_process_group_id=s.recovery_process_group_id)) AS valid,
           i.created_at,i.updated_at,i.process_identity_json,i.prior_recovery_anchor_json,i.prior_launch_boot_identity,
           i.id,i.transcript_epoch,i.prior_exit_json,i.prior_recovery_root_pid,i.prior_recovery_process_group_id,
           s.transcript_last_sequence
         FROM trip_review_resumes m JOIN resume_invocations i ON i.id=m.invocation_id
         JOIN sessions s ON s.id=i.session_id
         JOIN review_requests r ON r.id=m.request_id
         WHERE m.request_id=?1
         ORDER BY i.resume_ordinal",
    )?;
    let mut rows = stmt.query(params![next, turn.session, turn.epoch])?;
    let mut ordinal = prior;
    let mut evidence = None;
    let mut refused = Vec::new();
    let mut restored: Option<String> = None;
    while let Some(row) = rows.next()? {
        let current = row.get::<_, i64>(0)?;
        let state = row.get_ref(1)?.as_str()?;
        let created = row.get_ref("created_at")?.as_str()?;
        if row.get::<_, Option<bool>>("valid")? != Some(true)
            || ordinal.checked_add(1) != Some(current)
            || current > count
            || restored.as_deref().is_some_and(|end| end > created)
        {
            return Ok(None);
        }
        // Only the last invocation can project the reserved or snapshotted
        // fields. Compare every earlier refusal with that same original exit.
        let predecessor = if matches!(state, "reserved" | "spawning") {
            if delivery != "launching" || current != count || !row.get::<_, bool>(2)? {
                return Ok(None);
            }
            let capture = crate::store::PriorCapture::predecessor(
                db,
                &turn.session,
                row.get_ref("transcript_epoch")?.as_str()?,
            )?;
            if capture.error.is_some()
                || capture.sequence != row.get::<_, i64>("transcript_last_sequence")?
            {
                return Ok(None);
            }
            Some(Box::new(Predecessor {
                invocation: row.get("id")?,
                capture,
                boot: row.get("prior_launch_boot_identity")?,
                anchor: row.get("prior_recovery_anchor_json")?,
                root: row.get("prior_recovery_root_pid")?,
                group: row.get("prior_recovery_process_group_id")?,
            }))
        } else {
            None
        };
        let exit = match &predecessor {
            Some(prior) => prior.capture.exit.clone(),
            None => row.get("prior_exit_json")?,
        };
        let proof = (row.get::<_, String>(3)?, exit);
        if evidence.as_ref().is_some_and(|old| old != &proof) {
            return Ok(None);
        }
        ordinal = current;
        evidence = Some(proof);
        if state == "proven_nondelivery" {
            let Some(members) = refused_members(db, &turn.session, row)? else {
                return Ok(None);
            };
            refused.extend(members);
            restored = Some(row.get("updated_at")?);
            continue;
        }
        let live = row.get::<_, bool>(2)?;
        let valid = match delivery {
            "launching" => predecessor.is_some(),
            "delivered" | "finished" | "abandoned" if live && current == count => {
                matches!(state, "running" | "exited")
                    && crate::review::require_review_input(
                        db,
                        next,
                        &turn.session,
                        &turn.generation,
                        row.get(4)?,
                    )
                    .is_ok()
            }
            "finished" | "abandoned" => !live && current < count && state == "exited",
            _ => false,
        };
        return Ok((valid && rows.next()?.is_none()).then_some((refused, predecessor)));
    }
    Ok(
        (delivery == "nondelivered" && ordinal == count && ordinal > prior)
            .then_some((refused, None)),
    )
}

// Both uncertain and refused launches write this inventory. Only the restored
// proven_nondelivery transition checked by chain establishes quiescence.
#[derive(serde::Deserialize, serde::Serialize)]
struct SpawnEvidence {
    provider_spawned: bool,
    wrapper_anchor: Option<ProcessGenerationAnchor>,
    launch_boot_identity: Option<String>,
    root_pid: Option<u32>,
    process_group_id: Option<i32>,
    observed_members: Vec<ObservedProcessIdentity>,
}

impl SpawnEvidence {
    fn consistent(&self, prior: &ProcessGenerationAnchor) -> bool {
        let Some(launch) = self.launch_boot_identity.as_deref() else {
            return false;
        };
        let reboot = crate::supervisor::boot_identity_proves_reboot(&prior.boot_identity, launch);
        if self.provider_spawned
            || launch.trim().is_empty()
            || (launch != prior.boot_identity && !reboot)
            || prior.native_start_marker.trim().is_empty()
        {
            return false;
        }
        let Some(pid) = self.root_pid else {
            // Older childless receipts retained the exact predecessor anchor.
            return self.process_group_id.is_none()
                && self.wrapper_anchor.as_ref().is_none_or(|old| old == prior)
                && self.observed_members.is_empty();
        };
        let Some(anchor) = &self.wrapper_anchor else {
            return false;
        };
        pid > 1
            && pid == anchor.pid
            && i32::try_from(pid) == Ok(anchor.process_group_id)
            && self.process_group_id == Some(anchor.process_group_id)
            && launch == anchor.boot_identity
            && !anchor.native_start_marker.trim().is_empty()
            && (reboot
                || prior.pid != pid
                || !same_process_start(&prior.native_start_marker, &anchor.native_start_marker))
            // A reboot distinguishes leaders, but session_processes has no boot in its key.
            && !self.observed_members.iter().any(|member| {
                member.pid == prior.pid
                    && same_process_start(&member.native_start_marker, &prior.native_start_marker)
            })
            && self.owns_inventory(anchor)
    }

    fn owns_inventory(&self, anchor: &ProcessGenerationAnchor) -> bool {
        // The supervisor inventories group members and their descendants. The
        // wrapper itself can already be gone when cleanup takes its first sample.
        let mut owned = HashSet::new();
        for member in &self.observed_members {
            if member.pid == 0
                || member.process_group_id <= 0
                || member.native_start_marker.trim().is_empty()
                || (member.pid == anchor.pid
                    && (member.process_group_id != anchor.process_group_id
                        || !same_process_start(
                            &member.native_start_marker,
                            &anchor.native_start_marker,
                        )))
            {
                return false;
            }
            if member.process_group_id == anchor.process_group_id {
                owned.insert(member.pid);
            }
        }
        while owned.len() < self.observed_members.len() {
            let before = owned.len();
            for member in &self.observed_members {
                if owned.contains(&member.parent_pid) {
                    owned.insert(member.pid);
                }
            }
            if owned.len() == before {
                return false;
            }
        }
        true
    }
}

fn inventory(invocation: &rusqlite::Row<'_>) -> Result<Option<Vec<ObservedProcessIdentity>>> {
    let Some(raw) = invocation.get::<_, Option<String>>("process_identity_json")? else {
        // Restart before spawning and synthetic admission refusal write no inventory.
        return Ok(Some(Vec::new()));
    };
    let Ok(proof) = serde_json::from_str::<SpawnEvidence>(&raw) else {
        return Ok(None);
    };
    let prior = invocation.get::<_, Option<String>>("prior_recovery_anchor_json")?;
    let Ok(Some(anchor)) = prior
        .as_deref()
        .map(serde_json::from_str::<ProcessGenerationAnchor>)
        .transpose()
    else {
        return Ok(None);
    };
    let boot = invocation.get::<_, Option<String>>("prior_launch_boot_identity")?;
    // The Store always emits the full object, including explicit nulls.
    if serde_json::to_value(&proof)?.to_string() != raw
        || boot.as_deref() != Some(anchor.boot_identity.as_str())
        || invocation.get::<_, Option<u32>>("prior_recovery_root_pid")? != Some(anchor.pid)
        || invocation.get::<_, Option<i32>>("prior_recovery_process_group_id")?
            != Some(anchor.process_group_id)
    {
        return Ok(None);
    }
    Ok(proof.consistent(&anchor).then_some(proof.observed_members))
}

fn refused_members(
    db: &Connection,
    session: &str,
    invocation: &rusqlite::Row<'_>,
) -> Result<Option<Vec<ObservedProcessIdentity>>> {
    // A single write upserts every member. A reused or overwritten key cannot
    // stand in for a missing observation from an earlier refusal.
    let Some(mut members) = inventory(invocation)? else {
        return Ok(None);
    };
    members.sort_unstable_by_key(|m| m.pid);
    let mut stmt = db.prepare_cached(
        "SELECT pid,native_start_marker,process_group_id,parent_pid,last_seen_at
         FROM session_processes WHERE session_id=?1 AND last_seen_at BETWEEN ?2 AND ?3 ORDER BY pid",
    )?;
    let mut rows = stmt.query(params![
        session,
        invocation.get_ref("created_at")?.as_str()?,
        invocation.get_ref("updated_at")?.as_str()?,
    ])?;
    let mut observed: Option<String> = None;
    for member in &members {
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let time = row.get_ref(4)?.as_str()?;
        if row.get::<_, i64>(0)? != i64::from(member.pid)
            || row.get_ref(1)?.as_str()? != member.native_start_marker
            || row.get::<_, i64>(2)? != i64::from(member.process_group_id)
            || row.get::<_, Option<i64>>(3)? != Some(i64::from(member.parent_pid))
            || observed.as_deref().is_some_and(|first| first != time)
            || (observed.is_none() && chrono::DateTime::parse_from_rfc3339(time).is_err())
        {
            return Ok(None);
        }
        observed.get_or_insert_with(|| time.to_owned());
    }
    Ok(rows.next()?.is_none().then_some(members))
}
