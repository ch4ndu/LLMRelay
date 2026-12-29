use super::{json_hash, Seal};
use crate::delivery::target::{
    history::{Closure, Retirement, RetirementOrder, Saved},
    model::Source,
    settlement::Turn,
};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

mod ordinary;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Settlement {
    Verdict,
    Abandoned,
    Fresh,
    Switched,
    Recovered,
}

#[derive(serde::Serialize)]
struct Review {
    id: String,
    kind: String,
    verdict: Option<String>,
    spent: String,
    result: Option<String>,
    settled: String,
    // Direct repairs retain their existing pin. Repeat reviews bind the
    // reservation time separately to the preceding decision.
    #[serde(skip)]
    created: String,
    #[serde(skip)]
    settlement: Settlement,
    #[serde(skip)]
    switch_launch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    replacement_of: Option<String>,
}

#[derive(Clone, Copy)]
enum Action {
    Review,
    Repair,
    Retire,
    Replace,
}

#[derive(serde::Serialize)]
struct Decision {
    operation: String,
    version: i64,
    created: String,
    gate: String,
}

pub(super) fn authority(
    db: &Connection,
    source: &Source,
    saved: &Saved,
    closure: Closure,
    seals: &[Seal],
) -> Result<Option<Vec<String>>> {
    let mut pins = Vec::new();
    let mut start = 0;
    for (index, pair) in seals.windows(2).enumerate() {
        // Several freezes can precede the next delivery. Each intervening
        // charged review ends that repair and needs its own authorization.
        if index + 2 < seals.len()
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1
                 AND review_kind IN ('code','final') AND (budget_spent_at IS NOT NULL OR delivery_state='finished')
                 AND created_at>=?2 AND created_at<=?3)",
                params![source.attempt_id, pair[1].completed, seals[index + 2].started],
                |r| r.get::<_, bool>(0),
            )?
        {
            continue;
        }
        let prior = &seals[start];
        let next = &seals[start + 1];
        let paid = reviews(db, source, prior, &next.started, saved.retired_request())?;
        let Some(review) = paid.last() else {
            return Ok(None);
        };
        let (code, finals) = paid.split_at(paid.iter().take_while(|r| r.kind == "code").count());
        if finals.iter().any(|r| r.kind != "final")
            || (review.kind == "final" && review.verdict.is_none())
            || matches!(review.settlement, Settlement::Switched | Settlement::Fresh)
            || review.verdict.as_deref() == Some("approved")
        {
            return Ok(None);
        }
        let approval = match (code.last(), finals.first()) {
            (Some(r), Some(_)) if r.verdict.as_deref() == Some("approved") => Some(r.id.as_str()),
            (Some(_), Some(_)) => return Ok(None),
            _ => None,
        };
        let decision = decision(db, source, prior, review, &next.started, Action::Repair)?;
        // The dedicated receipt binds the approval to the final review.
        // Each successor on this seal needs its own transition proof.
        for group in [code, finals] {
            if group.first().is_some_and(|r| r.replacement_of.is_some()) {
                return Ok(None);
            }
            if group.len() < 2 {
                continue;
            }
            let Some(pin) = ordinary::repeated(
                db,
                source,
                prior,
                group,
                saved
                    .retired_request()
                    .filter(|_| closure == Closure::Manual),
                decision.as_ref(),
            )?
            else {
                return Ok(None);
            };
            pins.push(pin);
        }
        let receipt = if review.kind == "code" && ordinary::request(db, &review.id)? {
            match decision.as_ref() {
                Some(d) if d.gate == "code_review" && review.verdict.is_some() => None,
                None if review.verdict.as_deref() == Some("request_changes") => {
                    let Some(pin) = ordinary::automatic(db, source, prior, review)? else {
                        return Ok(None);
                    };
                    Some(pin)
                }
                _ => return Ok(None),
            }
        } else {
            let Some(pin) = dedicated(
                db,
                source,
                prior,
                &pair[1],
                review,
                approval,
                decision.as_ref(),
            )?
            else {
                return Ok(None);
            };
            Some(pin)
        };
        pins.push(json_hash(&(start, index + 1, review, decision, receipt))?);
        start = index + 1;
    }
    Ok(Some(pins))
}

// Select the interval before checking any identity. Filtering out a bad
// intermediate delivery would join two unrelated reviews across it.
fn reviews(
    db: &Connection,
    s: &Source,
    seal: &Seal,
    before: &str,
    retired: Option<&str>,
) -> Result<Vec<Review>> {
    let inspected = seal.freeze == s.round_id;
    let anchor = if inspected {
        s.review.as_ref().map(|r| r.request_id.as_str()).or(retired)
    } else {
        None
    };
    // The inspected request can itself be a replacement. Follow only its
    // paid predecessors, never a review superseded by a newer comparison.
    let mut stmt = db.prepare_cached(
        "WITH RECURSIVE chain(ordinal,failed) AS (
           SELECT rowid,replacement_of FROM review_requests WHERE id=?8 AND attempt_id=?1
           UNION ALL
           SELECT r.rowid,r.replacement_of FROM chain c JOIN review_requests r ON r.id=c.failed
           WHERE r.attempt_id=?1 AND r.rowid<c.ordinal AND r.created_at>=?2
         )
         SELECT r.id,r.review_kind,r.verdict,r.budget_spent_at,r.updated_at,
           (SELECT min(rr.id) FROM role_results rr WHERE rr.session_id=r.session_id
             AND rr.role_generation_id=r.role_generation_id AND rr.outcome=r.verdict
             AND rr.consumed_at=r.updated_at
             AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
             AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
             AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
             AND NOT EXISTS(SELECT 1 FROM role_result_supersessions x WHERE x.role_result_id=rr.id)
             HAVING count(*)=1),r.created_at,
           x.id IS NOT NULL AND r.budget_spent_at BETWEEN r.created_at AND r.updated_at
           AND r.candidate_hash=?4 AND r.updated_at<=?3
           AND json_type(r.handoff_json)='object'
           AND (json_type(r.handoff_json,'$.task_id') IS NULL OR json_extract(r.handoff_json,'$.task_id')=?5)
           AND (json_type(r.handoff_json,'$.attempt_id') IS NULL OR json_extract(r.handoff_json,'$.attempt_id')=r.attempt_id)
           AND (json_type(r.handoff_json,'$.candidate_hash') IS NULL OR json_extract(r.handoff_json,'$.candidate_hash')=r.candidate_hash)
           AND (json_type(r.handoff_json,'$.snapshot_id') IS NULL OR json_extract(r.handoff_json,'$.snapshot_id')=?6)
           AND (json_type(r.handoff_json,'$.round_id') IS NULL OR json_extract(r.handoff_json,'$.round_id')=?7)
           AND ((r.delivery_state='finished' AND r.verdict IN ('needs_rework','request_changes','approved'))
             OR (r.delivery_state!='finished' AND r.verdict IS NULL
               AND NOT EXISTS(SELECT 1 FROM role_results WHERE session_id=r.session_id
                 AND json_extract(metadata_json,'$.review_request_id')=r.id))) AS valid,
           r.replacement_of,r.delivery_state,r.ambiguity_state,
           json_type(r.handoff_json,'$.task_id') IS NOT NULL
             AND json_type(r.handoff_json,'$.attempt_id') IS NOT NULL
             AND json_type(r.handoff_json,'$.candidate_hash') IS NOT NULL AS scoped,
           g.created_at>=r.created_at AND (EXISTS(SELECT 1 FROM launch_permits l
             WHERE l.consumed_generation_id=g.id AND l.switch_intent_id IS NOT NULL)
             OR EXISTS(SELECT 1 FROM switch_intents i WHERE i.new_generation_id=g.id)) AS switched
         FROM review_requests r LEFT JOIN role_generations g ON g.id=r.role_generation_id
           AND g.attempt_id=r.attempt_id AND g.config_revision=r.settings_revision
           AND g.role=CASE r.review_kind WHEN 'code' THEN 'code_reviewer' ELSE 'final_verifier' END
         LEFT JOIN sessions x ON x.id=r.session_id AND x.role_generation_id=g.id
         WHERE r.attempt_id=?1 AND r.created_at BETWEEN ?2 AND ?3
           AND (?8 IS NULL OR r.rowid>=(SELECT min(ordinal) FROM chain))
           AND (r.budget_spent_at IS NOT NULL OR r.delivery_state NOT IN ('nondelivered','abandoned')
                OR r.ambiguity_state<>'proven_nondelivery' OR r.verdict IS NOT NULL)
         ORDER BY r.rowid",
    )?;
    let mut rows = stmt.query(params![
        s.attempt_id,
        seal.completed,
        before,
        seal.hash,
        s.task_id,
        seal.snapshot,
        seal.freeze,
        anchor,
    ])?;
    let mut paid: Vec<Review> = Vec::new();
    while let Some(r) = rows.next()? {
        if r.get::<_, Option<bool>>("valid")? != Some(true) {
            return Ok(Vec::new());
        }
        let settlement = match (
            r.get_ref("delivery_state")?.as_str()?,
            r.get_ref("ambiguity_state")?.as_str()?,
        ) {
            ("finished", "none") => Settlement::Verdict,
            ("abandoned", "none") => Settlement::Abandoned,
            ("superseded_after_rejected_resume", "none") => Settlement::Fresh,
            ("replaced", "interrupted_replacement") => Settlement::Switched,
            ("abandoned", "human_abandoned_after_verified_quiescence") => Settlement::Recovered,
            _ => return Ok(Vec::new()),
        };
        let review = Review {
            id: r.get(0)?,
            kind: r.get(1)?,
            verdict: r.get(2)?,
            spent: r.get(3)?,
            settled: r.get(4)?,
            result: r.get(5)?,
            created: r.get(6)?,
            settlement,
            switch_launch: r.get("switched")?,
            replacement_of: r.get("replacement_of")?,
        };
        // A switch can supply scope through its checkpoint. An explicit
        // replacement must then carry forward the identical handoff.
        if !r.get::<_, bool>("scoped")?
            && !((review.switch_launch || review.replacement_of.is_some())
                && paid.last().is_some_and(|p| p.kind == review.kind))
        {
            return Ok(Vec::new());
        }
        if review.verdict.is_some() != review.result.is_some()
            || paid
                .last()
                .is_some_and(|prior| prior.settled > review.created)
        {
            return Ok(Vec::new());
        }
        paid.push(review);
    }
    if inspected {
        let Some(original) = paid.iter().find(|r| Some(r.id.as_str()) == anchor) else {
            return Ok(Vec::new());
        };
        let verdict = serde_json::to_value(s.review.as_ref().map(|r| r.verdict))?;
        if verdict.as_str() != original.verdict.as_deref() {
            return Ok(Vec::new());
        }
    }
    Ok(paid)
}

fn decision(
    db: &Connection,
    s: &Source,
    seal: &Seal,
    review: &Review,
    before: &str,
    action: Action,
) -> Result<Option<Decision>> {
    let (action, outcome) = match action {
        Action::Review => ("review", "review"),
        Action::Repair => ("repair", "repair"),
        Action::Retire => ("retire", "review_retired"),
        Action::Replace => ("replace_reviewer", "reviewer_replacement_reserved"),
    };
    Ok(db.prepare_cached(
        "SELECT d.operation_id,json_extract(d.detail_json,'$.decision.expected_version'),d.created_at,d.gate
         FROM trip_progression_decisions d JOIN tasks t ON t.id=d.task_id
         JOIN attempts a ON a.id=d.attempt_id AND a.task_id=t.id
         JOIN review_requests r ON r.id=?3 AND r.attempt_id=d.attempt_id
           AND json_extract(d.detail_json,'$.latest_review.session_id')=r.session_id
           AND json_extract(d.detail_json,'$.latest_review.generation_id')=r.role_generation_id
           AND json_extract(d.detail_json,'$.latest_review.settings_revision')=r.settings_revision
           AND (json_extract(d.detail_json,'$.latest_review.delivery_state')=r.delivery_state
             OR (d.action IN ('retire','replace_reviewer') AND d.created_at=r.updated_at
               AND json_extract(d.detail_json,'$.latest_review.delivery_state')='delivered'))
           AND json_extract(d.detail_json,'$.latest_review.candidate_hash')=r.candidate_hash
         WHERE d.task_id=?1 AND d.attempt_id=?2 AND d.action=?11
           AND d.created_at BETWEEN r.updated_at AND ?10
           AND ((d.action='review' AND d.gate=r.review_kind||'_review')
             OR (d.action='repair' AND d.gate IN ('code_review','final_repair'))
             OR (d.action='retire' AND d.gate='acceptance'
               AND json_extract(d.detail_json,'$.latest_review.delivery_state')='delivered')
             OR d.action='replace_reviewer')
           AND json_extract(d.detail_json,'$.actor')='human_control'
           AND json_extract(d.detail_json,'$.effect.outcome')=?13
           AND ((d.action='replace_reviewer' AND json_extract(d.detail_json,'$.decision.kind')=d.action)
             OR (d.action!='replace_reviewer' AND json_extract(d.detail_json,'$.decision.kind')='progression'
               AND json_extract(d.detail_json,'$.decision.action')=d.action
               AND json_extract(d.detail_json,'$.decision.gate')=d.gate))
           AND json_extract(d.detail_json,'$.decision.operation_id')=d.operation_id
           AND json_extract(d.detail_json,'$.decision.task_id')=d.task_id
           AND json_extract(d.detail_json,'$.decision.attempt_id')=d.attempt_id
           AND json_extract(d.detail_json,'$.decision.expected_version') BETWEEN 1 AND t.version-1
           AND json_extract(d.detail_json,'$.latest_review.id')=?3
           AND json_extract(d.detail_json,'$.latest_review.kind')=?4
           AND json_extract(d.detail_json,'$.latest_review.result_id') IS ?5
           AND json_extract(d.detail_json,'$.latest_review.verdict') IS ?6
           AND json_extract(d.detail_json,'$.candidate.freeze_id')=?7
           AND json_extract(d.detail_json,'$.candidate.snapshot_id')=?8
           AND json_extract(d.detail_json,'$.candidate.manifest_hash')=?9
           AND json_extract(d.detail_json,'$.candidate.original_base')=a.base_revision
           AND json_extract(d.detail_json,'$.candidate.candidate_head')=?12
           AND (json_extract(d.detail_json,'$.plan_hash') IS NULL
                OR json_extract(d.detail_json,'$.plan_hash')=a.plan_hash)
         ORDER BY d.rowid DESC LIMIT 1",
    )?.query_row(
        params![s.task_id, s.attempt_id, review.id, review.kind, review.result, review.verdict,
            seal.freeze, seal.snapshot, seal.hash, before, action, seal.commit, outcome],
        |r| Ok(Decision { operation: r.get(0)?, version: r.get(1)?, created: r.get(2)?, gate: r.get(3)? }),
    ).optional()?)
}

// Reservation fills in the request and candidate. Validate those when present,
// but pin only the authorization fields that must survive that transition.
fn dedicated(
    db: &Connection,
    s: &Source,
    prior: &Seal,
    repaired: &Seal,
    review: &Review,
    approval: Option<&str>,
    decision: Option<&Decision>,
) -> Result<Option<String>> {
    let explicit = match decision {
        Some(d) if d.gate == "final_repair" => Some(d),
        None if review.kind == "final" && review.verdict.as_deref() == Some("request_changes") => {
            None
        }
        _ => return Ok(None),
    };
    let created = explicit.map_or(&review.settled, |d| &d.created);
    let cycle = db.query_row(
        "SELECT f.operation_id,f.request_hash,f.detail_json,
            json_array(f.operation_id,f.request_hash,f.cycle,f.authorized_task_version,f.created_at,
              f.plan_hash,f.configuration_hash,f.approved_code_request_id,f.prior_candidate_hash,
              f.final_request_id,f.final_result_id,f.reviewer_generation_id,f.reviewer_session_id,
              f.reviewer_settings_revision,f.reviewer_profile_hash,pin.native_session_id,pin.prior_epoch,
              r.id,r.budget_spent_at)
         FROM trip_repair_cycles f JOIN attempts a ON a.id=f.attempt_id AND a.task_id=f.task_id
         JOIN tasks t ON t.id=f.task_id AND f.authorized_task_version<t.version
         JOIN final_repair_rechecks live ON live.attempt_id=a.id AND live.task_id=t.id
           AND (live.operation_id=f.operation_id OR (f.state IN ('approved','closed') AND f.spent_at IS NOT NULL))
           AND (live.state='authorized' OR live.candidate_snapshot_id=(
             SELECT snapshot_id FROM local_review_rounds WHERE attempt_id=a.id ORDER BY rowid DESC LIMIT 1))
         JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
           AND pin.prior_epoch=json_extract(f.detail_json,'$.reviewer_epoch')
         JOIN sessions x ON x.id=f.reviewer_session_id AND x.role_generation_id=f.reviewer_generation_id
           AND x.native_session_id=pin.native_session_id AND length(trim(pin.native_session_id))>0
         JOIN review_requests r ON r.attempt_id=a.id AND r.review_kind='code'
           AND r.session_id=x.id AND r.role_generation_id=f.reviewer_generation_id
           AND r.settings_revision=f.reviewer_settings_revision AND r.candidate_hash=?3
           AND (r.ambiguity_state='none' OR (?8='code' AND r.ambiguity_state='human_abandoned_after_verified_quiescence'))
           AND r.budget_spent_at IS NOT NULL
         WHERE f.attempt_id=?1 AND f.task_id=?2 AND f.created_at=?4
           AND f.authorized_task_version=coalesce(?5,json_extract(f.detail_json,'$.task_version'))
           AND f.plan_hash=a.plan_hash AND f.configuration_hash IS a.configuration_hash
           AND f.cycle=json_extract(f.detail_json,'$.cycle') AND f.cycle BETWEEN 1 AND a.final_repair_round
           AND ((f.state='authorized' AND NOT EXISTS(SELECT 1 FROM review_requests n
                 WHERE n.attempt_id=a.id AND n.review_kind='code' AND n.created_at>=?13))
             OR (f.candidate_hash=?6 AND f.candidate_snapshot_id=?7
             AND EXISTS(SELECT 1 FROM review_requests n WHERE n.id=f.review_request_id
               AND n.attempt_id=a.id AND n.review_kind='code' AND n.candidate_hash=f.candidate_hash
               AND n.created_at>=?13 AND n.budget_spent_at IS f.spent_at)))
           AND ((?8='final' AND f.final_request_id=?9 AND f.final_result_id=?10
             AND f.provenance_kind='normal_final_request_changes'
             AND f.operation_id='final-repair:'||f.final_result_id AND f.prior_candidate_hash=r.candidate_hash
             AND r.id=f.approved_code_request_id AND r.verdict='approved' AND r.delivery_state='finished'
             AND (?11 IS NULL OR r.id=?11) AND r.rowid<(SELECT rowid FROM review_requests WHERE id=?9))
             OR (?8='code' AND f.operation_id=?12 AND r.id=?9
               AND f.operation_id=json_extract(f.detail_json,'$.operation_id')
               AND json_extract(f.detail_json,'$.prior_request')=r.id))",
        params![s.attempt_id, s.task_id, prior.hash, created, explicit.map(|d| d.version),
            repaired.hash, repaired.snapshot, review.kind, review.id, review.result, approval,
            explicit.map(|d| &d.operation), repaired.completed],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
            r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
    ).optional()?;
    let Some((operation, hash, raw, mut pin)) = cycle else {
        return Ok(None);
    };
    let mut detail: Value = serde_json::from_str(&raw)?;
    if review.kind == "final" {
        if !direct(db, &operation, Some(&prior.completed))? {
            return Ok(None);
        }
    } else {
        // reopen_recheck adds the retained epoch after hashing the decision.
        if let Some(fields) = detail.as_object_mut() {
            fields.remove("reviewer_epoch");
        }
        let closure = if review.verdict.is_none() {
            let Some(order) = explicit else {
                return Ok(None);
            };
            let reviewed = Source {
                round_id: prior.freeze.clone(),
                snapshot_id: prior.snapshot.clone(),
                candidate_hash: prior.hash.clone(),
                head: prior.commit.clone(),
                ..s.clone()
            };
            let Some(recorded) = Retirement::recorded(
                db,
                &reviewed,
                &review.id,
                Some((&order.operation, order.version)),
            )?
            else {
                return Ok(None);
            };
            Some(recorded)
        } else {
            None
        };
        let service = closure
            .as_ref()
            .is_some_and(|(_, origin)| matches!(origin, Closure::Coordinator | Closure::Ambiguous));
        if !repeat(db, &operation, prior, review, service)? {
            return Ok(None);
        }
        if let Some((closure, _)) = closure.filter(|(c, _)| c.turn.is_some()) {
            pin = json_hash(&(pin, closure.binding))?;
        }
    }
    Ok((json_hash(&detail)? == hash).then_some(pin))
}

// Automatic correction and explicit repair both issue the service receipt.
// Only automatic correction shares the final result's consumption time.
pub(in crate::delivery::target) fn direct(
    db: &Connection,
    operation: &str,
    completed: Option<&str>,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_repair_cycles f JOIN audit_events e
           ON e.operation_id=f.operation_id AND e.event_code='attempt.final_repair_recheck.authorized'
           AND e.entity_kind='attempt' AND e.entity_id=f.attempt_id AND e.actor_kind='service'
           AND e.created_at=f.created_at AND e.detail_json=f.detail_json
         JOIN review_requests r ON r.id=f.approved_code_request_id AND (?2 IS NULL OR r.created_at>=?2)
           AND r.attempt_id=f.attempt_id AND r.delivery_state='finished' AND r.verdict='approved'
           AND r.candidate_hash=f.prior_candidate_hash AND r.budget_spent_at IS NOT NULL
         JOIN role_results result ON result.session_id=r.session_id AND result.role_generation_id=r.role_generation_id
           AND result.outcome='approved' AND result.consumed_at IS NOT NULL
           AND json_extract(result.metadata_json,'$.review_request_id')=r.id
           AND json_extract(result.metadata_json,'$.review_kind')='code'
           AND json_extract(result.metadata_json,'$.candidate_hash')=r.candidate_hash
           AND NOT EXISTS(SELECT 1 FROM role_result_supersessions x WHERE x.role_result_id=result.id)
         WHERE f.operation_id=?1 AND f.authorized_task_version=json_extract(f.detail_json,'$.task_version')
           AND f.plan_hash=json_extract(f.detail_json,'$.plan_hash')
           AND f.configuration_hash IS json_extract(f.detail_json,'$.configuration_hash')
           AND f.approved_code_request_id=json_extract(f.detail_json,'$.prior_code_approval.review_request_id')
           AND f.prior_candidate_hash=json_extract(f.detail_json,'$.prior_code_approval.candidate_hash')
           AND f.final_request_id=json_extract(f.detail_json,'$.final_request_changes.review_request_id')
           AND f.final_result_id=json_extract(f.detail_json,'$.final_request_changes.role_result_id')
           AND f.reviewer_generation_id=json_extract(f.detail_json,'$.retained_code_reviewer.role_generation_id')
           AND f.reviewer_session_id=json_extract(f.detail_json,'$.retained_code_reviewer.session_id')
           AND f.reviewer_settings_revision=json_extract(f.detail_json,'$.retained_code_reviewer.settings_revision')
           AND f.reviewer_profile_hash=json_extract(f.detail_json,'$.retained_code_reviewer.profile_hash'))",
        params![operation, completed], |r| r.get(0),
    )?)
}

// A replacement has its own paid predecessor. At comparison there is no
// following freeze yet, so end the interval at the closed request itself.
fn replacement_chain(db: &Connection, s: &Source, review: &Review) -> Result<Option<String>> {
    let seal = db.query_row(
        "SELECT f.created_at,f.updated_at,f.source_role_generation_id,r.parent,r.tree,r.proof
         FROM freeze_intents f JOIN local_review_rounds r ON r.freeze_id=f.id AND r.attempt_id=f.attempt_id
         WHERE f.id=?1 AND f.attempt_id=?2 AND f.state='complete' AND r.snapshot_id=?3
           AND r.candidate_hash=?4 AND r.commit_oid=?5",
        params![s.round_id, s.attempt_id, s.snapshot_id, s.candidate_hash, s.head],
        |row| Ok(Seal {
            freeze: s.round_id.clone(),
            snapshot: s.snapshot_id.clone(),
            commit: s.head.clone(),
            hash: s.candidate_hash.clone(),
            started: row.get(0)?,
            completed: row.get(1)?,
            generation: row.get(2)?,
            parent: row.get(3)?,
            tree: row.get(4)?,
            proof: row.get(5)?,
        }),
    ).optional()?;
    let Some(seal) = seal else {
        return Ok(None);
    };
    let paid = reviews(db, s, &seal, &review.settled, Some(&review.id))?;
    if paid.len() < 2
        || paid[0].replacement_of.is_some()
        || paid.last().is_none_or(|r| r.id != review.id)
    {
        return Ok(None);
    }
    ordinary::repeated(db, s, &seal, &paid, None, None)
}

pub(in crate::delivery::target) fn closed(
    db: &Connection,
    source: &Source,
    request: &str,
    repeat: Option<(&str, i64)>,
    manual: Option<&RetirementOrder>,
) -> Result<Option<(Turn, String)>> {
    let mut stmt = db.prepare_cached(
        "SELECT r.review_kind,r.created_at,r.budget_spent_at,r.updated_at,r.replacement_of,
            r.session_id,r.role_generation_id,r.ambiguity_state!='none' AS ambiguous,
            json_array(r.candidate_hash,r.feedback,r.replacement_operation,g.provider,g.generation,
              s.capability_key,r.ambiguity_state),s.transcript_epoch
         FROM review_requests r JOIN role_generations g ON g.id=r.role_generation_id
           AND g.attempt_id=r.attempt_id AND g.config_revision=r.settings_revision
           AND g.role=CASE r.review_kind WHEN 'code' THEN 'code_reviewer' WHEN 'final' THEN 'final_verifier' END
         JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id AND s.provider=g.provider
           AND s.validation_cell IS NULL AND length(trim(s.transcript_epoch))>0
         WHERE r.id=?1 AND r.attempt_id=?2 AND r.candidate_hash=?3 AND r.verdict IS NULL
           AND r.delivery_state='abandoned' AND r.ambiguity_state IN ('none','human_abandoned_after_verified_quiescence')
           AND r.budget_spent_at BETWEEN r.created_at AND r.updated_at
           AND NOT EXISTS(SELECT 1 FROM role_results WHERE session_id=r.session_id
             AND json_extract(metadata_json,'$.review_request_id')=r.id)
           AND NOT EXISTS(SELECT 1 FROM trip_progression_decisions d WHERE d.attempt_id=r.attempt_id
             AND d.action='retire' AND json_extract(d.detail_json,'$.latest_review.id')=r.id
             AND d.operation_id IS NOT ?5)
           AND NOT EXISTS(SELECT 1 FROM audit_events e WHERE e.entity_kind='task' AND e.entity_id=?4
             AND e.event_code='human.command.applied' AND json_extract(e.detail_json,'$.detail.decision.action')='retire'
             AND json_extract(e.detail_json,'$.detail.latest_review.id')=r.id AND e.operation_id IS NOT ?5)",
    )?;
    let mut rows = stmt.query(params![
        request,
        source.attempt_id,
        source.candidate_hash,
        source.task_id,
        manual.map(|order| &order.operation)
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let ambiguous: bool = row.get(7)?;
    let mut turn = Turn {
        session: row.get(5)?,
        generation: row.get(6)?,
        epoch: row.get(9)?,
        invocation: None,
        prior: None,
        recovered: ambiguous || manual.is_some(),
        coordinated: !ambiguous && manual.is_none(),
        retirement: manual.map(|order| order.pin.clone()),
        physical: String::new(),
    };
    let dedicated = !ordinary::request(db, request)?;
    let mut receipt = None;
    if dedicated {
        let Some(cycle) = crate::delivery::target::history::settlement::cycle(
            db,
            request,
            &source.snapshot_id,
            repeat.map(|r| r.0),
        )?
        else {
            return Ok(None);
        };
        turn.epoch = cycle.epoch;
        turn.invocation = cycle.invocation;
        turn.prior = cycle.prior;
        turn.recovered |= cycle.lost;
        receipt = Some(cycle.binding);
    } else if repeat.is_some() || (!ambiguous && manual.is_none()) {
        return Ok(None);
    } else if manual.is_some() {
        if let Some((id, prior)) = db
            .query_row(
                "SELECT i.id,i.prior_transcript_epoch FROM trip_review_resumes m
             JOIN resume_invocations i ON i.id=m.invocation_id AND i.session_id=?2
             WHERE m.request_id=?1 AND NOT m.dedicated AND i.transcript_epoch=?3
               AND i.state='delivery_unknown' AND length(i.prior_transcript_epoch)>0",
                params![request, turn.session, turn.epoch],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        {
            turn.invocation = Some(id);
            turn.prior = Some(prior);
        }
    }
    let review = Review {
        id: request.into(),
        kind: row.get(0)?,
        created: row.get(1)?,
        spent: row.get(2)?,
        settled: row.get(3)?,
        replacement_of: row.get(4)?,
        verdict: None,
        result: None,
        settlement: if ambiguous {
            Settlement::Recovered
        } else {
            Settlement::Abandoned
        },
        switch_launch: false,
    };
    let admission = if review.replacement_of.is_some() && repeat.is_none() {
        replacement_chain(db, source, &review)?
    } else {
        ordinary::admission(db, &review)?
    };
    let Some(admission) = admission else {
        return Ok(None);
    };
    let confirmation = if turn.recovered {
        let epoch = (dedicated || manual.is_some()).then_some(turn.epoch.as_str());
        let Some((recovery, pin)) = ordinary::confirmation(db, source, &review, epoch)? else {
            return Ok(None);
        };
        if let Some(order) = manual {
            if recovery.operation == order.operation
                || recovery.version >= order.version
                || repeat.is_some_and(|(_, next)| next <= order.version)
            {
                return Ok(None);
            }
        } else if repeat
            .is_some_and(|(_, next)| next <= recovery.version + i64::from(turn.coordinated))
        {
            return Ok(None);
        }
        Some(pin)
    } else {
        None
    };
    let binding = json_hash(&(
        &review,
        &turn,
        row.get_ref(8)?.as_str()?,
        receipt,
        admission,
        confirmation,
    ))?;
    Ok(Some((turn, binding)))
}

fn repeat(
    db: &Connection,
    operation: &str,
    prior: &Seal,
    review: &Review,
    service_closed: bool,
) -> Result<bool> {
    // A replacement's native ID is recorded in its lineage only on approval.
    // On rejection the next authorization must retain that same session and
    // generation at the independent launch epoch proven by the replacement.
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_repair_cycles f JOIN trip_repair_history h
           ON h.attempt_id=f.attempt_id AND h.task_id=f.task_id AND h.cycle=f.cycle-1
           AND h.approved_code_request_id=f.approved_code_request_id AND h.final_request_id=f.final_request_id
           AND h.final_result_id IS f.final_result_id AND h.prior_candidate_hash=f.prior_candidate_hash
           AND h.reviewer_session_id=f.reviewer_session_id AND h.reviewer_generation_id=f.reviewer_generation_id
           AND h.reviewer_settings_revision=f.reviewer_settings_revision AND h.reviewer_profile_hash=f.reviewer_profile_hash
           AND h.plan_hash=f.plan_hash AND h.configuration_hash IS f.configuration_hash
         JOIN trip_recheck_lineage old ON old.operation_id=h.operation_id
           AND old.prior_epoch=json_extract(h.detail_json,'$.reviewer_epoch')
         JOIN trip_recheck_lineage next_pin ON next_pin.operation_id=f.operation_id
           AND ((?10 IS NULL AND next_pin.native_session_id=old.native_session_id)
             OR (json_extract(h.detail_json,'$.replacement_of')=?10
               AND old.native_session_id IS NULL AND next_pin.prior_epoch=old.prior_epoch))
         WHERE f.operation_id=?1 AND h.review_request_id=?2 AND h.state='closed'
           AND h.spent_at=?3 AND h.verdict IS ?4 AND h.candidate_hash=?5 AND h.candidate_snapshot_id=?6
           AND ((h.verdict IS NOT NULL AND h.closed_reason='nonapproval')
             OR (h.verdict IS NULL AND h.closed_reason=?11
               AND h.updated_at=?8 AND h.updated_at<=f.created_at
               AND h.authorized_task_version<f.authorized_task_version
               AND (?9 OR EXISTS(SELECT 1 FROM trip_progression_decisions d WHERE d.attempt_id=h.attempt_id
                 AND d.task_id=h.task_id AND d.action='retire' AND d.gate='acceptance'
                 AND d.created_at=h.updated_at
                 AND json_extract(d.detail_json,'$.effect.outcome')='review_retired'
                 AND json_extract(d.detail_json,'$.latest_review.id')=h.review_request_id
                 AND json_extract(d.detail_json,'$.latest_review.delivery_state')='delivered'
                 AND json_extract(d.detail_json,'$.candidate.freeze_id')=?7
                 AND json_extract(d.detail_json,'$.candidate.snapshot_id')=h.candidate_snapshot_id
                 AND json_extract(d.detail_json,'$.candidate.manifest_hash')=h.candidate_hash)))))",
        params![operation, review.id, review.spent, review.verdict, prior.hash, prior.snapshot,
            prior.freeze, review.settled, service_closed, review.replacement_of,
            if review.settlement == Settlement::Recovered {
                "ambiguous_delivery_resolved"
            } else {
                "reviewer_exited_without_result"
            }],
        |r| r.get(0),
    )?)
}
