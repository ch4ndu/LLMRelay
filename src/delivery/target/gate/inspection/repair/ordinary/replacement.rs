use super::{hash, json_hash, request, Decision, HumanCommand, Review, Seal};
use crate::{
    domain::ReviewFailure,
    review::{self, replacement::Offer},
};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

pub(super) struct Proof {
    pub retired: bool,
    pub pin: String,
}

fn consent(
    offer: &Offer,
    raw: &str,
    digest: &str,
    failed: &Review,
    order: &Decision,
) -> Result<bool> {
    let command: HumanCommand = serde_json::from_str(raw)?;
    let HumanCommand::ReplaceReviewer {
        failed_request_id,
        reason,
        handoff_hash,
        consent_hash,
        ..
    } = &command
    else {
        return Ok(false);
    };
    Ok(offer.gate() == order.gate
        && offer.failed_request_id == failed.id
        && failed_request_id == &failed.id
        && offer.reason == ReviewFailure::ReviewerExitedWithoutResult
        && reason == &offer.reason
        && handoff_hash == &offer.handoff_hash
        && consent_hash == &offer.consent_hash
        && hash(consent_hash)
        && json_hash(&command)? == digest)
}

// The offer was checked against the live profile and allowance at reservation.
// Once spent, its immutable receipt and the two deliveries own that evidence.
pub(super) fn proof(
    db: &Connection,
    seal: &Seal,
    failed: &Review,
    next: &Review,
    order: &Decision,
) -> Result<Option<Proof>> {
    let mut stmt = db.prepare_cached(
        "WITH receipt AS (
           SELECT d.*,json_extract(d.detail_json,'$.effect.replacement') AS offer
           FROM trip_progression_decisions d WHERE d.operation_id=?3
         )
         SELECT d.offer,json_extract(d.detail_json,'$.decision'),o.request_hash,
            json_extract(d.detail_json,'$.latest_review.delivery_state'),
            old.session_id,old.role_generation_id,old.settings_revision,
            json_array(p.native_session_id,s.native_session_id,p.provider)
         FROM receipt d JOIN operation_receipts o ON o.operation_id=d.operation_id
           AND o.actor_key='human_control' AND o.operation_kind='human_command' AND o.created_at=d.created_at
           AND json_extract(o.result_json,'$.detail')=d.detail_json
           AND json_extract(o.result_json,'$.operation_id')=d.operation_id
           AND json_extract(o.result_json,'$.entity_kind')='task'
           AND json_extract(o.result_json,'$.entity_id')=d.task_id
           AND json_extract(o.result_json,'$.state')='reviewer_replacement_reserved'
           AND json_extract(o.result_json,'$.version')=?4+1
         JOIN review_requests r ON r.replacement_operation=d.operation_id AND r.created_at=d.created_at
           AND r.id=json_extract(d.detail_json,'$.effect.request_id') AND r.attempt_id=d.attempt_id
         JOIN review_requests old ON old.id=r.replacement_of AND old.attempt_id=r.attempt_id
           AND old.review_kind=r.review_kind AND old.candidate_hash=r.candidate_hash
           AND old.review_scope_hash=r.review_scope_hash AND old.operation_key=r.operation_key
           AND old.prompt_hash=r.prompt_hash AND old.handoff_hash=r.handoff_hash
           AND old.settings_revision=r.settings_revision AND old.role_generation_id!=r.role_generation_id
           AND length(CAST(old.prompt_text AS BLOB))<=262144 AND length(CAST(old.handoff_json AS BLOB))<=262144
         JOIN role_generations g ON g.id=old.role_generation_id AND g.status='exited'
         JOIN sessions p ON p.id=old.session_id AND p.status='exited' AND p.provider=g.provider
           AND json_extract(p.exit_json,'$.process_group_quiescent')=1
           AND p.transcript_epoch=json_extract(d.offer,'$.transcript_epoch')
           AND p.capability_key=json_extract(d.offer,'$.capability_key')
         JOIN sessions s ON s.id=r.session_id AND s.id!=p.id AND s.provider=p.provider
           AND s.capability_key=p.capability_key AND s.transcript_epoch!=p.transcript_epoch
           AND (r.verdict IS NULL OR length(trim(s.native_session_id))>0)
         JOIN attempts a ON a.id=r.attempt_id AND a.plan_hash=json_extract(d.offer,'$.plan_hash')
         WHERE old.id=?1 AND r.id=?2 AND json_extract(d.detail_json,'$.effect.version')=1
           AND json_extract(d.offer,'$.version')=1 AND json_extract(d.offer,'$.role')=g.role
           AND json_extract(d.offer,'$.session_id')=p.id AND json_extract(d.offer,'$.generation_id')=g.id
           AND json_extract(d.offer,'$.settings_revision')=old.settings_revision
           AND json_extract(d.offer,'$.checks_revision')=json_extract(d.detail_json,'$.checks_revision')
           AND json_extract(d.offer,'$.candidate_hash')=r.candidate_hash
           AND json_extract(d.offer,'$.snapshot_id')=?5
           AND json_extract(d.offer,'$.scope_hash')=r.review_scope_hash
           AND json_extract(d.offer,'$.handoff_hash')=r.handoff_hash
           AND json_extract(d.offer,'$.prompt_hash')=r.prompt_hash
           AND NOT EXISTS(SELECT 1 FROM role_results rr WHERE rr.session_id=p.id
             AND (rr.consumed_at IS NULL OR json_extract(rr.metadata_json,'$.review_request_id')=old.id))
           AND NOT EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=p.id
             AND i.state NOT IN ('exited','proven_nondelivery'))
           AND NOT EXISTS(SELECT 1 FROM role_generations other JOIN sessions x ON x.role_generation_id=other.id
             WHERE other.attempt_id=a.id AND x.id!=s.id AND x.provider=s.provider
               AND x.native_session_id=s.native_session_id AND s.native_session_id!='')",
    )?;
    let mut rows = stmt.query(params![
        failed.id,
        next.id,
        order.operation,
        order.version,
        seal.snapshot
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let offer: Offer = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
    let digest = row.get_ref(2)?.as_str()?;
    if !consent(&offer, row.get_ref(1)?.as_str()?, digest, failed, order)? {
        return Ok(None);
    }
    review::require_review_input(
        db,
        &failed.id,
        row.get_ref(4)?.as_str()?,
        row.get_ref(5)?.as_str()?,
        row.get(6)?,
    )?;
    let state = row.get_ref(3)?.as_str()?;
    let cycle = if order.gate == "final_repair" {
        if state != "abandoned" {
            return Ok(None);
        }
        let Some(pin) = cycle(db, failed, next, order)? else {
            return Ok(None);
        };
        Some(pin)
    } else {
        if !request(db, &failed.id)? || !request(db, &next.id)? {
            return Ok(None);
        }
        None
    };
    Ok(Some(Proof {
        retired: cycle.is_none() && state == "abandoned",
        pin: json_hash(&(offer, digest, state, row.get_ref(7)?.as_str()?, cycle))?,
    }))
}

// A replacement archives the failed recheck and stays in its cycle. Only
// the original retained delivery has a resume invocation in that cycle.
fn cycle(
    db: &Connection,
    failed: &Review,
    next: &Review,
    order: &Decision,
) -> Result<Option<String>> {
    Ok(db.prepare_cached(
        "SELECT json_array(h.operation_id,h.request_hash,h.cycle,h.closed_reason,h.updated_at,
                old.native_session_id,old.prior_epoch,e.id,f.operation_id,f.request_hash,
                f.authorized_task_version,f.reviewer_profile_hash,pin.native_session_id,pin.prior_epoch)
         FROM trip_repair_history h JOIN trip_repair_cycles f ON f.attempt_id=h.attempt_id
           AND f.task_id=h.task_id AND f.cycle=h.cycle AND f.plan_hash=h.plan_hash
           AND f.configuration_hash IS h.configuration_hash AND f.provenance_kind=h.provenance_kind
           AND f.approved_code_request_id=h.approved_code_request_id AND f.prior_candidate_hash=h.prior_candidate_hash
           AND f.final_request_id=h.final_request_id AND f.final_result_id IS h.final_result_id
           AND f.candidate_hash=h.candidate_hash AND f.candidate_snapshot_id=h.candidate_snapshot_id
           AND f.reviewer_profile_hash=h.reviewer_profile_hash
         JOIN attempts a ON a.id=f.attempt_id AND a.task_id=f.task_id AND f.cycle BETWEEN 1 AND a.final_repair_round
           AND f.plan_hash=a.plan_hash AND f.configuration_hash IS a.configuration_hash
         JOIN trip_progression_decisions d ON d.operation_id=f.operation_id AND d.task_id=f.task_id
           AND d.attempt_id=f.attempt_id AND f.cycle=json_extract(d.detail_json,'$.effect.replacement.repair_round')
           AND f.reviewer_profile_hash=json_extract(d.detail_json,'$.effect.replacement.profile_hash')
           AND f.request_hash=json_extract(d.detail_json,'$.effect.replacement.consent_hash')
         JOIN review_requests r ON r.id=f.review_request_id AND r.candidate_hash=f.candidate_hash
           AND f.candidate_snapshot_id=json_extract(d.detail_json,'$.candidate.snapshot_id')
           AND r.session_id=f.reviewer_session_id AND r.role_generation_id=f.reviewer_generation_id
           AND r.settings_revision=f.reviewer_settings_revision AND r.budget_spent_at=f.spent_at
           AND f.verdict IS r.verdict AND f.state=CASE r.verdict WHEN 'approved' THEN 'approved' ELSE 'closed' END
         JOIN review_requests prior ON prior.id=h.review_request_id AND prior.session_id=h.reviewer_session_id
           AND prior.role_generation_id=h.reviewer_generation_id AND prior.settings_revision=h.reviewer_settings_revision
           AND h.spent_at=prior.budget_spent_at AND h.updated_at=prior.updated_at
         JOIN trip_recheck_lineage old ON old.operation_id=h.operation_id
           AND old.prior_epoch=json_extract(h.detail_json,'$.reviewer_epoch')
         JOIN sessions s ON s.id=prior.session_id
         JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
           AND pin.prior_epoch=json_extract(f.detail_json,'$.reviewer_epoch')
         JOIN sessions replacement ON replacement.id=r.session_id
           AND pin.prior_epoch!=s.transcript_epoch
           AND ((f.state='approved' AND pin.native_session_id=replacement.native_session_id)
             OR (f.state='closed' AND pin.native_session_id IS NULL))
         JOIN audit_events e ON e.entity_kind='attempt' AND e.entity_id=h.attempt_id AND e.actor_kind='service'
           AND e.event_code='attempt.final_repair_recheck.closed' AND e.created_at=h.updated_at
           AND json_extract(e.detail_json,'$.closed_reason')=h.closed_reason
         WHERE h.review_request_id=?1 AND f.review_request_id=?2 AND f.operation_id=?3
           AND f.authorized_task_version=?4+1 AND h.authorized_task_version<f.authorized_task_version
           AND h.state='closed' AND h.verdict IS NULL AND h.closed_reason='reviewer_exited_without_result'
           AND json_extract(f.detail_json,'$.replacement_of')=prior.id
           AND json_extract(f.detail_json,'$.replacement_generation_id')=r.role_generation_id
           AND json_extract(f.detail_json,'$.replacement_session_id')=r.session_id
           AND ((prior.replacement_operation=h.operation_id AND s.transcript_epoch=old.prior_epoch)
             OR (prior.replacement_of IS NULL AND s.native_session_id=old.native_session_id AND EXISTS(
               SELECT 1 FROM trip_review_resumes m JOIN resume_invocations i ON i.id=m.invocation_id
               WHERE m.request_id=prior.id AND m.dedicated=1 AND i.session_id=s.id AND i.state='exited'
                 AND i.prior_transcript_epoch=old.prior_epoch AND i.transcript_epoch=s.transcript_epoch
                 AND i.resume_ordinal=s.resume_count)))
         GROUP BY h.review_request_id HAVING count(*)=1",
    )?.query_row(params![failed.id, next.id, order.operation, order.version], |r| r.get(0)).optional()?)
}
