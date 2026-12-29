use super::{hash, json_hash, Decision, Review, Seal, Source, Transition};
use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub(super) fn proof(
    db: &Connection,
    source: &Source,
    seal: &Seal,
    prior: &Review,
    next: &Review,
    preceding: Option<Decision>,
) -> Result<Option<Transition>> {
    // The receipt identifies the requested switch. Its consumed launch permit
    // identifies the generation that actually received this review.
    let mut stmt = db.prepare_cached(
        "SELECT i.id,i.operation_id,i.expected_task_version,i.created_at,i.role,i.old_generation_id,
            i.requested_settings_revision,i.handoff_json,i.profile_binding_hash,o.request_hash,o.result_json,
            json_array(i.config_json,i.authority_fence,i.new_generation_id,l.id,l.consumed_at,
                       old.generation,g.generation) AS binding,r.session_id,r.settings_revision
         FROM trip_review_successions pair
         JOIN switch_intents i ON i.id=pair.authority
         JOIN review_requests r ON r.id=pair.predecessor
         JOIN review_requests n ON n.id=pair.successor AND n.session_id!=r.session_id
           AND n.handoff_json=i.handoff_json AND n.settings_revision=i.requested_settings_revision
         JOIN role_generations old ON old.id=i.old_generation_id AND old.authority_generation=i.authority_fence
         JOIN role_generations g ON g.id=i.new_generation_id AND g.role=i.role
           AND g.generation>old.generation AND g.lane_id=old.lane_id
           AND g.provider=json_extract(i.config_json,'$.provider')
         JOIN sessions s ON s.id=n.session_id AND s.provider=g.provider AND s.validation_cell IS NULL
           AND json_extract(s.launch_config_json,'$.model')=json_extract(i.config_json,'$.model')
           AND json_extract(s.launch_config_json,'$.effort')=json_extract(i.config_json,'$.effort')
         JOIN launch_permits l ON l.switch_intent_id=i.id AND l.state='consumed'
           AND l.validation_dispatch=0 AND l.lane_id=g.lane_id
           AND l.consumed_generation_id=g.id AND l.consumed_at=g.created_at
           AND l.attempt_id=i.attempt_id AND l.role=i.role AND l.settings_revision=g.config_revision
           AND l.created_at>=n.created_at AND l.consumed_at BETWEEN l.created_at AND n.budget_spent_at
         JOIN operation_receipts o ON o.operation_id=i.operation_id AND o.created_at=i.created_at
           AND o.actor_key='human_control' AND o.operation_kind='role_switch'
         JOIN tasks t ON t.id=?4 AND i.expected_task_version BETWEEN 1 AND t.version-1
         WHERE pair.predecessor=?1 AND pair.successor=?2 AND i.checkpoint_snapshot_id=?3
           AND i.created_at BETWEEN r.created_at AND n.created_at
           AND ((r.delivery_state='replaced' AND i.created_at<=r.updated_at)
             OR (r.delivery_state='finished' AND i.created_at>=r.updated_at))
         GROUP BY pair.predecessor HAVING count(*)=1",
    )?;
    let mut rows = stmt.query(params![prior.id, next.id, seal.snapshot, source.task_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let order = Decision {
        operation: row.get("operation_id")?,
        version: row.get("expected_task_version")?,
        created: row.get("created_at")?,
        gate: "role_switch".into(),
    };
    let handoff: Value = serde_json::from_str(row.get_ref("handoff_json")?.as_str()?)?;
    let old = row.get_ref("old_generation_id")?.as_str()?;
    let revision: i64 = row.get("requested_settings_revision")?;
    let request = json!({
        "attempt":source.attempt_id,"role":row.get_ref("role")?.as_str()?,
        "old":old,"revision":revision,
        "snapshot":seal.snapshot,"handoff":handoff,"expected":order.version,
    });
    let profile = row.get::<_, Option<String>>("profile_binding_hash")?;
    let digest = row.get_ref("request_hash")?.as_str()?;
    let result: Value = serde_json::from_str(row.get_ref("result_json")?.as_str()?)?;
    let supplemental = (prior.verdict.as_deref() == Some("approved")).then_some(&prior.kind);
    if order.operation.trim().is_empty()
        || preceding
            .as_ref()
            .is_some_and(|d| d.created > order.created)
        || !profile.as_deref().is_some_and(hash)
        || json_hash(&request)? != digest
        || result
            != json!({"intent_id":row.get_ref("id")?.as_str()?,"state":"stopping_old",
                            "supplemental_review":supplemental})
    {
        return Ok(None);
    }
    if prior.verdict.is_none() {
        crate::review::require_review_input(
            db,
            &prior.id,
            row.get_ref("session_id")?.as_str()?,
            old,
            row.get("settings_revision")?,
        )?;
    }
    Ok(Some(Transition {
        preceding,
        order,
        pin: Some(json_hash(&(
            digest,
            profile,
            result,
            row.get_ref("binding")?.as_str()?,
        ))?),
    }))
}
