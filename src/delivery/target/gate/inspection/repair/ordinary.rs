use super::{decision, json_hash, Action, Decision, Review, Seal, Settlement, Source};
use crate::delivery::target::model::hash;
use crate::domain::HumanCommand;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

mod continuation;
mod replacement;
mod switch;

pub(super) fn request(db: &Connection, id: &str) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT NOT EXISTS(SELECT 1 FROM trip_repair_cycles WHERE review_request_id=?1)
            AND NOT EXISTS(SELECT 1 FROM trip_review_resumes WHERE request_id=?1 AND dedicated)",
        )?
        .query_row([id], |r| r.get(0))?)
}

struct Transition {
    preceding: Option<Decision>,
    order: Decision,
    pin: Option<String>,
}

fn transition(
    db: &Connection,
    source: &Source,
    seal: &Seal,
    prior: &Review,
    next: &Review,
    retired: Option<&str>,
) -> Result<Option<Transition>> {
    if let Some(failed) = &next.replacement_of {
        if failed != &prior.id || prior.settlement != Settlement::Abandoned || next.switch_launch {
            return Ok(None);
        }
        let Some(order) = decision(db, source, seal, prior, &next.created, Action::Replace)? else {
            return Ok(None);
        };
        let Some(proof) = replacement::proof(db, seal, prior, next, &order)? else {
            return Ok(None);
        };
        let preceding = if proof.retired || retired == Some(prior.id.as_str()) {
            let Some(closure) = decision(db, source, seal, prior, &prior.settled, Action::Retire)?
            else {
                return Ok(None);
            };
            Some(closure)
        } else {
            None
        };
        return Ok(Some(Transition {
            preceding,
            order,
            pin: Some(proof.pin),
        }));
    }
    if !request(db, &prior.id)? || !request(db, &next.id)? {
        return Ok(None);
    }
    // Switching profiles after a rejection still needs the independent
    // order to review this candidate again.
    let repeat = if matches!(
        prior.verdict.as_deref(),
        Some("request_changes" | "needs_rework")
    ) {
        let Some(order) = decision(db, source, seal, prior, &next.created, Action::Review)? else {
            return Ok(None);
        };
        Some(order)
    } else {
        None
    };
    match prior.settlement {
        Settlement::Verdict | Settlement::Switched if next.switch_launch => {
            switch::proof(db, source, seal, prior, next, repeat)
        }
        Settlement::Verdict => Ok(repeat.map(|order| Transition {
            preceding: None,
            order,
            pin: None,
        })),
        Settlement::Fresh | Settlement::Recovered if !next.switch_launch => {
            continuation::proof(db, source, prior, continuation::Successor::Ordinary(next))
        }
        _ => Ok(None),
    }
}

pub(super) fn confirmation(
    db: &Connection,
    source: &Source,
    prior: &Review,
    epoch: Option<&str>,
) -> Result<Option<(Decision, String)>> {
    let Some(step) =
        continuation::proof(db, source, prior, continuation::Successor::Settled(epoch))?
    else {
        return Ok(None);
    };
    let pin = json_hash(&(&step.order, step.pin))?;
    Ok(Some((step.order, pin)))
}

pub(super) fn repeated(
    db: &Connection,
    source: &Source,
    seal: &Seal,
    paid: &[Review],
    retired: Option<&str>,
    repair: Option<&Decision>,
) -> Result<Option<String>> {
    let mut admissions = Vec::new();
    let mut orders = Vec::new();
    for review in paid {
        let Some(binding) = admission(db, review)? else {
            return Ok(None);
        };
        admissions.push(binding);
    }
    for pair in paid.windows(2) {
        let Some(step) = transition(db, source, seal, &pair[0], &pair[1], retired)? else {
            return Ok(None);
        };
        orders.extend(step.preceding);
        orders.push(step.order);
        admissions.extend(step.pin);
    }
    if orders.windows(2).any(|p| p[0].version >= p[1].version)
        || repair
            .zip(orders.last())
            .is_some_and(|(d, last)| d.version <= last.version)
    {
        return Ok(None);
    }
    Ok(Some(json_hash(&(paid, admissions, orders))?))
}

pub(super) fn admission(db: &Connection, review: &Review) -> Result<Option<String>> {
    // A released dedicated request keeps its ID on retry. Only the last
    // admission preceding the paid invocation belongs to that delivery.
    let mut stmt = db.prepare_cached(
        "SELECT json_array(r.created_at,r.session_id,r.role_generation_id,r.settings_revision,
                 r.operation_key,r.review_scope_hash,r.prompt_hash,r.handoff_hash,rr.operation_id,e.id,e.created_at),
                json_extract(e.detail_json,'$.binding'),r.prompt_text,r.handoff_json,
                r.prompt_hash,r.handoff_hash,e.id IS NULL AS missing_admission
         FROM review_requests r LEFT JOIN role_results rr ON rr.id=?2
         JOIN attempts a ON a.id=r.attempt_id
         LEFT JOIN audit_events e ON e.entity_id=r.id
           AND e.entity_kind=CASE WHEN r.replacement_of IS NULL THEN 'review_request' ELSE 'review_replacement' END
           AND e.operation_id=r.id AND e.actor_kind='service' AND e.event_code='target.admission'
           AND e.created_at BETWEEN r.created_at AND r.budget_spent_at
         WHERE r.id=?1 AND (r.replacement_of IS NULL)=(r.replacement_operation IS NULL)
           AND (rr.id IS NOT NULL OR (?2 IS NULL AND r.verdict IS NULL))
           AND r.prompt_text IS NOT NULL AND r.operation_key IS NOT NULL
           AND (e.id IS NULL OR NOT EXISTS(SELECT 1 FROM trip_review_resumes m WHERE m.request_id=r.id AND m.dedicated)
             OR e.rowid=(SELECT max(prior.rowid) FROM audit_events prior
               WHERE prior.entity_kind=e.entity_kind AND prior.entity_id=r.id AND prior.operation_id=r.id
                 AND prior.actor_kind='service' AND prior.event_code='target.admission'
                 AND prior.created_at BETWEEN r.created_at AND r.budget_spent_at))
           AND (json_type(r.handoff_json,'$.plan_hash') IS NULL
                OR json_extract(r.handoff_json,'$.plan_hash') IS a.plan_hash)
         GROUP BY r.id HAVING count(*)=1",
    )?;
    let mut rows = stmt.query(params![review.id, review.result])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let missing_admission = row.get::<_, bool>("missing_admission")?;
    if missing_admission && !inherited_delivery(db, &review.id)? {
        return Ok(None);
    }
    let prompt = row.get_ref(2)?.as_str()?;
    let handoff: Value = serde_json::from_str(row.get_ref(3)?.as_str()?)?;
    if json_hash(&prompt)? != row.get_ref(4)?.as_str()?
        || json_hash(&handoff)? != row.get_ref(5)?.as_str()?
    {
        return Ok(None);
    }
    let binding = row.get_ref(0)?.as_str()?;
    if missing_admission {
        return Ok(Some(json_hash(&("inherited", review, binding))?));
    }
    let pin = row.get_ref(1)?.as_str()?;
    if !hash(pin) {
        return Ok(None);
    }
    Ok(Some(json_hash(&(binding, pin))?))
}

fn inherited_delivery(db: &Connection, request: &str) -> Result<bool> {
    // A read-only connection may still see the preceding extension.
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='target_inherited_reviews')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    Ok(db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM target_inherited_reviews h JOIN review_requests r
           USING(id,attempt_id,review_kind,candidate_hash,created_at,budget_spent_at,
                 session_id,role_generation_id,settings_revision,operation_key,prompt_hash,handoff_hash)
         WHERE h.id=?1 AND h.review_scope_hash IS r.review_scope_hash
           AND h.replacement_of IS r.replacement_of AND h.replacement_operation IS r.replacement_operation
           AND (h.delivery_state='delivered' OR (h.delivery_state=r.delivery_state
             AND h.verdict IS r.verdict AND h.updated_at=r.updated_at))
           AND NOT EXISTS(SELECT 1 FROM audit_events e WHERE e.operation_id=r.id
             AND e.event_code='target.admission'))",
    )?.query_row([request], |row| row.get(0))?)
}

// Both consumers run prepare_correction in the verdict transaction. The
// coordinator always records its outcome. Human review records a service
// event only for a hold, and otherwise needs its own exact command receipt.
pub(super) fn automatic(
    db: &Connection,
    source: &Source,
    seal: &Seal,
    review: &Review,
) -> Result<Option<String>> {
    let mut stmt = db.prepare(
        "SELECT json_array(r.session_id,r.role_generation_id,r.settings_revision,r.prompt_hash,
                  r.handoff_hash,r.review_scope_hash,rr.operation_id),r.feedback,rr.metadata_json,
                e.operation_id,e.detail_json,
                e.actor_kind='service' AND e.created_at=r.updated_at AND r.feedback=rr.summary
         FROM review_requests r JOIN role_results rr ON rr.id=?2 AND rr.session_id=r.session_id
           AND rr.role_generation_id=r.role_generation_id
         LEFT JOIN audit_events e ON e.entity_kind='review_request' AND e.entity_id=r.id
           AND e.event_code='review.result.applied'
         WHERE r.id=?1 AND r.budget_spent_at BETWEEN r.created_at AND r.updated_at
         GROUP BY r.id HAVING count(*)=1",
    )?;
    let mut rows = stmt.query(params![review.id, review.result])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let binding: String = row.get(0)?;
    if let Some(operation) = row.get::<_, Option<String>>(3)? {
        let event: Value = serde_json::from_str(row.get_ref(4)?.as_str()?)?;
        if operation.trim().is_empty()
            || !row.get::<_, bool>(5)?
            || event["kind"] != "code"
            || event["verdict"] != "request_changes"
            || event["repair_held"] != false
            || event["metadata"] != serde_json::from_str::<Value>(row.get_ref(2)?.as_str()?)?
        {
            return Ok(None);
        }
        return Ok(Some(json_hash(&(binding, operation, event))?));
    }
    let Some(feedback) = row.get::<_, Option<String>>(1)? else {
        return Ok(None);
    };
    let Some(hash) = human_verdict(db, source, seal, &review.settled, feedback)? else {
        return Ok(None);
    };
    Ok(Some(json_hash(&(binding, hash))?))
}

fn human_verdict(
    db: &Connection,
    source: &Source,
    seal: &Seal,
    settled: &str,
    feedback: String,
) -> Result<Option<String>> {
    let receipt = db.query_row(
        "SELECT e.operation_id,e.new_version,o.request_hash
         FROM audit_events e JOIN tasks t ON t.id=e.entity_id
         JOIN operation_receipts o ON o.operation_id=e.operation_id AND o.actor_key='human_control'
           AND o.operation_kind='human_command' AND o.created_at=e.created_at AND o.result_json=e.detail_json
         WHERE e.entity_kind='task' AND e.entity_id=?1 AND e.created_at=?2
           AND e.event_code='human.command.applied' AND e.actor_kind='human'
           AND e.new_version BETWEEN 2 AND t.version
           AND json_extract(o.result_json,'$.operation_id')=e.operation_id
           AND json_extract(o.result_json,'$.entity_kind')='task'
           AND json_extract(o.result_json,'$.entity_id')=t.id
           AND json_extract(o.result_json,'$.version')=e.new_version
           AND json_extract(o.result_json,'$.state')='request_changes'
           AND NOT EXISTS(SELECT 1 FROM audit_events held WHERE held.operation_id=e.operation_id
             AND held.event_code='review.result.applied')
         GROUP BY t.id HAVING count(*)=1",
        params![source.task_id, settled],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
    ).optional()?;
    let Some((operation_id, version, hash)) = receipt else {
        return Ok(None);
    };
    let command = HumanCommand::ReviewVerdict {
        operation_id,
        task_id: source.task_id.clone(),
        attempt_id: source.attempt_id.clone(),
        expected_version: version - 1,
        review_kind: "code".into(),
        candidate_hash: seal.hash.clone(),
        verdict: "request_changes".into(),
        feedback,
    };
    Ok((json_hash(&command)? == hash).then_some(hash))
}
