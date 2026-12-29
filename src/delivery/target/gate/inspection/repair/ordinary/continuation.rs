use super::{json_hash, Decision, HumanCommand, Review, Settlement, Source, Transition};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

pub(super) enum Successor<'a> {
    Ordinary(&'a Review),
    // A comparison has no successor yet. A retained turn supplies its own epoch.
    Settled(Option<&'a str>),
}

// Neither human command contains the future request ID. A dedicated repeat
// keeps the same session, so its archived turn supplies the historical epoch.
pub(super) fn proof(
    db: &Connection,
    source: &Source,
    prior: &Review,
    successor: Successor<'_>,
) -> Result<Option<Transition>> {
    let (next, epoch) = match successor {
        Successor::Ordinary(next) => (Some(next), None),
        Successor::Settled(epoch) => (None, epoch),
    };
    let (kind, entity, gate, confirmed) = match (prior.settlement, epoch) {
        (Settlement::Fresh, None) if prior.kind == "code" => {
            ("task", &source.task_id, "continue", None)
        }
        (Settlement::Recovered, _) | (Settlement::Abandoned, Some(_)) => {
            let Some(record) = recovery(db, prior, epoch)? else {
                return Ok(None);
            };
            (
                "attempt",
                &source.attempt_id,
                "confirm_quiescent",
                Some(record),
            )
        }
        _ => return Ok(None),
    };
    let applied = confirmed.as_ref().map_or(&prior.settled, |r| &r.resolved);
    let mut stmt = db.prepare_cached(
        "SELECT e.operation_id,e.new_version-1,o.request_hash,
            json_array(e.id,e.detail_json,g.generation,n.generation,l.id,l.consumed_at),
            s.id,g.id,g.config_revision
         FROM review_requests r JOIN role_generations g ON g.id=r.role_generation_id
         JOIN sessions s ON s.id=r.session_id AND s.validation_cell IS NULL
         LEFT JOIN review_requests successor ON successor.id=?2 AND successor.session_id!=s.id
         LEFT JOIN role_generations n ON n.id=successor.role_generation_id AND n.generation>g.generation
           AND n.lane_id=g.lane_id AND n.created_at BETWEEN successor.created_at AND successor.budget_spent_at
         LEFT JOIN launch_permits l ON l.consumed_generation_id=n.id AND l.state='consumed'
           AND l.switch_intent_id IS NULL AND l.validation_dispatch=0 AND l.consumed_at=n.created_at
           AND l.attempt_id=n.attempt_id AND l.role=n.role AND l.settings_revision=n.config_revision
         JOIN tasks t ON t.id=?3
         JOIN audit_events e ON e.entity_kind=?4 AND e.entity_id=?5 AND e.created_at=?6
           AND e.event_code='human.command.applied' AND e.actor_kind='human'
           AND e.new_version BETWEEN 2 AND t.version AND length(trim(e.operation_id))>0
         JOIN operation_receipts o ON o.operation_id=e.operation_id AND o.actor_key='human_control'
           AND o.operation_kind='human_command' AND o.result_json=e.detail_json AND o.created_at=e.created_at
           AND json_extract(o.result_json,'$.operation_id')=e.operation_id
           AND json_extract(o.result_json,'$.entity_kind')=e.entity_kind
           AND json_extract(o.result_json,'$.entity_id')=e.entity_id
           AND json_extract(o.result_json,'$.version')=e.new_version
         WHERE r.id=?1 AND (?2 IS NULL OR (l.id IS NOT NULL AND s.status='exited'
            AND json_extract(s.exit_json,'$.process_group_quiescent')=1))
           AND (NOT ?7 OR EXISTS(SELECT 1 FROM trip_repair_cycles h
             WHERE h.review_request_id=r.id AND h.authorized_task_version<e.new_version))
           AND ((?4='task' AND json_extract(o.result_json,'$.state')='control_requested')
           OR (?4='attempt' AND json_extract(o.result_json,'$.state') IN
              ('recovery_quiescence_confirmed','recovery_identity_confirmed_more_pending')))
         GROUP BY r.id HAVING count(*)=1",
    )?;
    let mut rows = stmt.query(params![
        prior.id,
        next.map(|r| &r.id),
        source.task_id,
        kind,
        entity,
        applied,
        epoch.is_some() && !super::request(db, &prior.id)?
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let order = Decision {
        operation: row.get(0)?,
        version: row.get(1)?,
        created: applied.clone(),
        gate: gate.into(),
    };
    let session = row.get_ref(4)?.as_str()?;
    let (command, evidence) = if let (Settlement::Fresh, Some(next)) = (prior.settlement, next) {
        let Some((payload, proof)) = fresh(db, prior, next, &order)? else {
            return Ok(None);
        };
        (
            HumanCommand::Control {
                operation_id: order.operation.clone(),
                task_id: source.task_id.clone(),
                expected_version: order.version,
                action: gate.into(),
                payload,
            },
            proof,
        )
    } else if let Some(record) = confirmed {
        (
            HumanCommand::ResolveRecovery {
                operation_id: order.operation.clone(),
                task_id: source.task_id.clone(),
                attempt_id: source.attempt_id.clone(),
                recovery_id: record.id,
                session_id: Some(session.to_owned()),
                expected_version: order.version,
                decision: gate.into(),
                evidence: record.annotation,
            },
            record.pin,
        )
    } else {
        return Ok(None);
    };
    let digest = row.get_ref(2)?.as_str()?;
    if json_hash(&command)? != digest {
        return Ok(None);
    }
    if next.is_some() {
        crate::review::require_review_input(
            db,
            &prior.id,
            session,
            row.get_ref(5)?.as_str()?,
            row.get(6)?,
        )?;
    }
    Ok(Some(Transition {
        preceding: None,
        order,
        pin: Some(json_hash(&(digest, row.get_ref(3)?.as_str()?, evidence))?),
    }))
}

fn fresh(
    db: &Connection,
    prior: &Review,
    next: &Review,
    order: &Decision,
) -> Result<Option<(Value, String)>> {
    let result = db.prepare_cached(
        "SELECT c.payload_json,json_array(c.id,c.updated_at,e.id,e.detail_json,
            j.id,j.operation_id,j.created_at,j.detail_json)
         FROM trip_review_successions pair JOIN audit_events e ON e.id=pair.authority
         JOIN audit_events j ON j.id=json_extract(e.detail_json,'$.rejection_event_id')
         JOIN review_requests r ON r.id=pair.predecessor AND r.updated_at=e.created_at
         JOIN attempts a ON a.id=r.attempt_id
         JOIN sessions s ON s.id=r.session_id
         JOIN controls c ON c.requested_operation_id=e.operation_id AND c.attempt_id=a.id
           AND c.kind='continue' AND c.state='finished' AND c.expected_version=?4
           AND c.created_at=e.created_at AND c.updated_at BETWEEN c.created_at AND ?5
           AND json_extract(c.payload_json,'$.resume_rejection.rejection_event_id')=j.id
           AND json_extract(c.payload_json,'$.resume_rejection.session_id')=s.id
           AND json_extract(c.payload_json,'$.resume_rejection.role_generation_id')=s.role_generation_id
           AND json_extract(c.payload_json,'$.resume_rejection.transcript_epoch')=s.transcript_epoch
           AND json_extract(c.payload_json,'$.resume_rejection.resume_count')=s.resume_count
         WHERE pair.predecessor=?1 AND pair.successor=?2 AND e.operation_id=?3
           AND j.created_at BETWEEN r.budget_spent_at AND e.created_at
           AND json_extract(j.detail_json,'$.session_id')=s.id
           AND json_extract(j.detail_json,'$.role')='code_reviewer'
           AND json_extract(j.detail_json,'$.attempt_phase')='code_review'
           AND json_extract(j.detail_json,'$.candidate_hash')=r.candidate_hash
           AND json_extract(j.detail_json,'$.plan_hash') IS a.plan_hash
           AND json_extract(j.detail_json,'$.config_revision')=r.settings_revision
           AND json_extract(j.detail_json,'$.transcript_epoch')=s.transcript_epoch
           AND json_extract(j.detail_json,'$.resume_count')=s.resume_count
           AND json_extract(j.detail_json,'$.same_profile_authority')=1
           AND json_extract(j.detail_json,'$.frozen_capability_key')=s.capability_key
           AND json_type(j.detail_json,'$.observed_capability_key')='text'
           AND length(json_extract(j.detail_json,'$.observed_capability_key'))>0
           AND json_extract(j.detail_json,'$.observed_identity.provider')=s.provider
           AND json_extract(j.detail_json,'$.observed_identity.role')='code_reviewer'
           AND json_extract(j.detail_json,'$.observed_identity.mode')='interactive_pty'
           AND json_extract(j.detail_json,'$.observed_identity.executable_version')!=''
           AND json_extract(j.detail_json,'$.observed_identity.model')!=''
           AND json_extract(j.detail_json,'$.observed_identity.effort')!=''
           AND ((json_extract(j.detail_json,'$.category')='native_history_unavailable' AND s.native_session_id IS NULL)
             OR (json_extract(j.detail_json,'$.category') IN ('frozen_runtime_identity_changed',
                   'provider_compatibility_unsupported','provider_compatibility_contract_changed')
               AND json_extract(j.detail_json,'$.observed_capability_key')!=s.capability_key))
         GROUP BY r.id HAVING count(*)=1",
    )?.query_row(params![prior.id, next.id, order.operation, order.version, next.created],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()?;
    let Some((payload, evidence)) = result else {
        return Ok(None);
    };
    Ok(Some((serde_json::from_str(&payload)?, evidence)))
}

struct Recovery {
    id: String,
    annotation: String,
    pin: String,
    resolved: String,
}

fn recovery(db: &Connection, prior: &Review, epoch: Option<&str>) -> Result<Option<Recovery>> {
    // A turn lost after startup was already charged. Its incident dates the
    // loss, and the human confirmation precedes retirement.
    let started = prior.settlement == Settlement::Abandoned;
    Ok(db.prepare_cached(
        "SELECT h.id,json_extract(h.detail_json,'$.human_annotation'),
            json_array(CASE WHEN ?3 THEN json_array(h.detail_json,h.process_identity_json,i.created_at)
                            ELSE h.detail_json END,
                h.created_at,i.id,i.resume_ordinal,i.prior_transcript_epoch,i.transcript_epoch),
            h.resolved_at
         FROM review_requests r JOIN sessions s ON s.id=r.session_id
         JOIN recovery_records h ON h.session_id=s.id AND h.attempt_id=r.attempt_id
           AND h.state='resolved_quiescent' AND h.resolved_at<=r.updated_at AND h.updated_at=h.resolved_at
         LEFT JOIN trip_review_resumes m ON m.request_id=r.id AND (m.dedicated=1 OR
           (?3 AND m.dedicated=0 AND EXISTS(SELECT 1 FROM resume_invocations v
             WHERE v.id=m.invocation_id AND v.transcript_epoch=?2)))
         LEFT JOIN resume_invocations i ON i.id=m.invocation_id AND i.session_id=s.id
           AND i.state='delivery_unknown'
         WHERE r.id=?1 AND h.created_at<=h.resolved_at
           AND ((NOT ?3 AND h.resolved_at=r.updated_at
                  AND (m.invocation_id IS NULL OR i.updated_at=r.budget_spent_at))
             OR (?3 AND m.invocation_id IS NULL AND h.created_at>=r.budget_spent_at
               AND h.process_identity_json IS NOT NULL AND (?2!=s.transcript_epoch OR
                 h.process_identity_json=s.process_identity_json)
               AND NOT EXISTS(SELECT 1 FROM resume_invocations v
                 WHERE v.session_id=s.id AND v.transcript_epoch=?2))
             OR (?3 AND h.created_at=i.updated_at AND h.process_identity_json=i.process_identity_json
               AND i.created_at>=r.created_at
               AND ((m.dedicated AND r.budget_spent_at BETWEEN i.created_at AND i.updated_at)
                 OR (NOT m.dedicated AND i.created_at BETWEEN r.budget_spent_at AND i.updated_at
                   AND i.resume_ordinal=s.resume_count AND i.transcript_epoch=s.transcript_epoch))
               AND (json_extract(h.detail_json,'$.verification.verification.source')='operating_system_boot_changed'
                 OR json_extract(h.detail_json,'$.verification.verification.process_group_id')
                    =json_extract(i.process_identity_json,'$.process_group_id'))
               AND NOT EXISTS(SELECT 1 FROM trip_review_resumes other
                 JOIN resume_invocations turn ON turn.id=other.invocation_id
                 WHERE other.request_id=r.id AND turn.id!=i.id
                   AND NOT (turn.state='proven_nondelivery' OR
                     (NOT m.dedicated AND turn.state='exited' AND turn.resume_ordinal<i.resume_ordinal)))))
           AND length(trim(json_extract(h.detail_json,'$.human_annotation')))>0
           AND json_extract(h.detail_json,'$.verification.session_id')=s.id
           AND json_extract(h.detail_json,'$.verification.verification.source') IN (
             'operating_system_boot_changed','process_group_leader_generation_replaced',
             'generation_anchor_pid_reused_group_absent','generation_anchor_and_group_absent')
           AND ((?2 IS NOT NULL AND s.transcript_epoch!=?2)
             OR (json_extract(s.exit_json,'$.source')='recorded_process_inventory_reconciled'
                AND json_extract(s.exit_json,'$.human_annotation')=json_extract(h.detail_json,'$.human_annotation')
                AND json_patch('{}',json_extract(s.exit_json,'$.verification'))=json_extract(h.detail_json,'$.verification')))
           AND ((NOT ?3 AND m.invocation_id IS NULL AND (?2 IS NULL OR r.replacement_of IS NOT NULL)
             AND json_extract(h.detail_json,'$.kind')='provider_delivery_unknown'
             AND json_extract(h.detail_json,'$.review_request_id')=r.id
             AND json_extract(h.detail_json,'$.review_kind')=r.review_kind
             AND json_extract(h.detail_json,'$.candidate_hash')=r.candidate_hash
             AND json_extract(h.detail_json,'$.review_delivery')='ambiguous'
             AND json_extract(h.detail_json,'$.spent_round_retained')=1
             AND json_extract(h.detail_json,'$.budget_spent_at')=r.budget_spent_at
             AND json_extract(h.detail_json,'$.replacement_allowed_after_quiescence')=(?2 IS NULL))
           OR (?2 IS NOT NULL AND ((?3 AND m.invocation_id IS NULL)
             OR (i.transcript_epoch=?2 AND (NOT m.dedicated OR (r.replacement_of IS NULL
               AND i.prior_transcript_epoch=(SELECT pin.prior_epoch FROM trip_repair_cycles old
                 JOIN trip_recheck_lineage pin ON pin.operation_id=old.operation_id WHERE old.review_request_id=r.id)))))
             AND ((json_extract(h.detail_json,'$.kind')='provider_delivery_unknown'
               AND json_extract(h.detail_json,'$.role_generation_id')=r.role_generation_id
               AND json_extract(h.detail_json,'$.transcript_epoch')=?2
               AND (NOT ?3 OR ((m.invocation_id IS NULL OR json_extract(h.detail_json,'$.reason')=i.error)
                 AND json_extract(h.detail_json,'$.replacement_allowed_after_quiescence')=1)))
              OR ((m.invocation_id IS NULL OR h.created_at=i.updated_at)
               AND json_extract(h.detail_json,'$.replacement_allowed')=0
               AND (NOT ?3 OR (json_type(h.detail_json,'$.kind') IS NULL
                 AND json_extract(h.detail_json,'$.launch_state')='started'
                 AND json_type(h.detail_json,'$.observation')='text'))
               AND json_extract(h.detail_json,'$.descendant_state')='unknown_until_explicit_reconciliation'))))
         GROUP BY r.id HAVING count(*)=1",
    )?.query_row(params![prior.id, epoch, started], |r| {
        Ok(Recovery {
            id: r.get(0)?,
            annotation: r.get(1)?,
            pin: r.get(2)?,
            resolved: r.get(3)?,
        })
    }).optional()?)
}
