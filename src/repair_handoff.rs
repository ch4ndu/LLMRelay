use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

// Source directions survive a retained resume. Native invocation authority is
// checked separately; an epoch or task version must not pin the next turn.
pub(crate) fn bindings(connection: &Connection, attempt: &str) -> Result<Option<Value>> {
    let text: Option<String> = connection.query_row(
        "SELECT json_object('task_id',t.id,'attempt_id',a.id,'source_phase',a.phase,
          'approved_plan_hash',a.plan_hash,'approved_plan_record_id',p.id,
          'candidate_hash',a.candidate_hash,'base_revision',a.base_revision,
          'scope_hash',a.scope_hash,'attempt_configuration_hash',a.configuration_hash,
          'config_revision_id',config.id,'project_configuration_hash',config.configuration_hash,
          'lane_id','default','implementer_role_generation_id',g.id,'session_id',s.id)
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN trip_structured_plans p ON p.id=a.structured_plan_id AND p.attempt_id=a.id AND p.plan_hash=a.plan_hash
         JOIN trip_config_revisions config ON config.id=p.profile_revision_id
         JOIN trip_project_state state ON state.project_id=t.project_id AND state.active_config_revision_id=config.id
         JOIN role_settings settings ON settings.task_id=t.id AND settings.role='implementer'
         JOIN role_generations g ON g.id=settings.effective_generation_id AND g.attempt_id=a.id
           AND g.role='implementer' AND g.lane_id='default' AND g.status NOT IN ('replaced','revoked')
         JOIN sessions s ON s.role_generation_id=g.id AND s.validation_cell IS NULL
         WHERE a.id=?1 AND a.phase='implementation' AND t.lifecycle!='validation'
           AND p.approved_at IS NOT NULL AND p.implementation_authorized_at IS NOT NULL
         ORDER BY s.created_at DESC,s.rowid DESC LIMIT 1",
        params![attempt], |row| row.get(0),
    ).optional()?;
    let Some(text) = text else { return Ok(None) };
    let mut value: Value = serde_json::from_str(&text)?;
    if let Some(review) = latest_repair_review(connection, attempt)? {
        value["review_request_id"] = review["request_id"].clone();
        value["review_report_id"] = review["result_id"].clone();
        if review["delivery_state"] == "abandoned" {
            value["repair_authorization_id"] = review["authorization_id"].clone();
            value["review_candidate_hash"] = review["candidate_hash"].clone();
            value["review_delivery_state"] = review["delivery_state"].clone();
            value["review_verdict"] = Value::Null;
        } else {
            value["rejected_candidate_hash"] = review["candidate_hash"].clone();
        }
    }
    Ok(Some(value))
}

fn latest_repair_review(connection: &Connection, attempt: &str) -> Result<Option<Value>> {
    // Resolve the latest human repair first. An abandoned recheck can be
    // its source even though the previous final is still the last verdict.
    let decision = if crate::workflow::progression::installed(connection)? {
        "SELECT operation_id,gate,detail_json,created_at FROM trip_progression_decisions
         WHERE attempt_id=?1 AND action='repair' AND gate IN ('code_review','final_repair')
         ORDER BY rowid DESC LIMIT 1"
    } else {
        "SELECT NULL AS operation_id,NULL AS gate,NULL AS detail_json,NULL AS created_at WHERE 0"
    };
    let text: Option<String> = connection.query_row(
        &format!("WITH decisions AS ({decision})
         SELECT json_object('request_id',r.id,'candidate_hash',r.candidate_hash,
          'delivery_state',r.delivery_state,'authorization_id',d.operation_id,
          'result_id',(SELECT MIN(rr.id) FROM role_results rr
            JOIN role_generations g ON g.id=rr.role_generation_id AND g.attempt_id=r.attempt_id
              AND g.role=CASE r.review_kind WHEN 'code' THEN 'code_reviewer' ELSE 'final_verifier' END
            JOIN sessions s ON s.id=rr.session_id AND s.role_generation_id=g.id
            WHERE rr.session_id=r.session_id AND rr.role_generation_id=r.role_generation_id
              AND rr.outcome=r.verdict AND rr.consumed_at IS NOT NULL
              AND NOT EXISTS(SELECT 1 FROM role_result_supersessions x WHERE x.role_result_id=rr.id)
              AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
              AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
              AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
            HAVING COUNT(*)=1 AND (d.detail_json IS NULL
              OR MIN(rr.id)=json_extract(d.detail_json,'$.latest_review.result_id'))
              AND (r.review_kind!='final' OR (r.id=f.final_request_id AND MIN(rr.id)=f.final_result_id))),
          'updated_at',COALESCE(d.created_at,r.updated_at))
         FROM review_requests r LEFT JOIN decisions d ON json_extract(d.detail_json,'$.latest_review.id')=r.id
           AND json_extract(d.detail_json,'$.latest_review.candidate_hash')=r.candidate_hash
           AND json_extract(d.detail_json,'$.latest_review.verdict') IS r.verdict
         LEFT JOIN final_repair_rechecks f ON f.attempt_id=r.attempt_id
         WHERE r.rowid=(SELECT MAX(rowid) FROM review_requests WHERE attempt_id=?1
             AND review_kind IN ('code','final') AND delivery_state IN ('finished','abandoned'))
           AND CASE WHEN r.delivery_state='abandoned' THEN
             r.review_kind='code' AND r.verdict IS NULL AND r.budget_spent_at IS NOT NULL
             AND d.gate='final_repair' AND d.operation_id=f.operation_id
             AND json_extract(f.detail_json,'$.prior_request')=r.id
             AND r.session_id=f.reviewer_session_id AND r.role_generation_id=f.reviewer_generation_id
             AND json_extract(d.detail_json,'$.latest_review.session_id')=r.session_id
             AND json_extract(d.detail_json,'$.latest_review.generation_id')=r.role_generation_id
             AND json_extract(d.detail_json,'$.latest_review.delivery_state')='abandoned'
             AND json_extract(d.detail_json,'$.latest_review.result_id') IS NULL
           WHEN d.operation_id IS NOT NULL THEN r.verdict IN ('request_changes','needs_rework')
           WHEN r.review_kind='final' THEN r.verdict='request_changes' AND f.final_request_id=r.id
           ELSE r.verdict='request_changes' AND f.review_request_id IS NOT r.id
             AND NOT EXISTS(SELECT 1 FROM audit_events e WHERE e.entity_id=r.id
               AND e.event_code='review.result.applied' AND json_extract(e.detail_json,'$.repair_held')=1)
           END"),
        [attempt], |row| row.get(0),
    ).optional()?;
    text.map(|text| serde_json::from_str(&text).map_err(Into::into))
        .transpose()
}

pub(crate) fn validate(connection: &Connection, attempt: &str, metadata: &Value) -> Result<()> {
    let capsule = metadata.get("implementation_capsule").context(
        "repair handoff requires implementation_capsule; copy the current repair_handoff_template from role context",
    )?;
    let supplied = capsule.get("bindings").and_then(Value::as_object).context(
        "repair handoff requires implementation_capsule.bindings (not durable_bindings); copy repair_handoff_template.bindings from current role context",
    )?;
    let expected = bindings(connection, attempt)?.context(
        "repair handoff has no current approved plan and default writer; refresh role context before submitting source directions",
    )?;
    for field in ["task_version", "transcript_epoch", "resume_count"] {
        if supplied.contains_key(field) {
            bail!("repair handoff bindings.{field} is invocation-specific; keep historical observations outside bindings and use current authenticated context on resume")
        }
    }
    for (field, value) in expected
        .as_object()
        .context("repair binding template is not an object")?
    {
        if supplied.get(field) != Some(value) {
            bail!("repair handoff implementation_capsule.bindings.{field} is missing or stale; copy the current repair_handoff_template.bindings before resubmitting")
        }
    }
    for field in ["approved_plan_hash", "candidate_hash"] {
        if metadata.get(field) != expected.get(field) {
            bail!("repair handoff metadata.{field} is missing or stale; refresh role context")
        }
    }
    if expected.get("review_request_id").is_some()
        && expected["review_report_id"].is_null()
        && !expected["repair_authorization_id"].is_string()
    {
        bail!("repair handoff is waiting for the exact accepted review result")
    }
    Ok(())
}

pub(crate) struct Feedback {
    pub result: Option<Value>,
    pub blocker: Option<Value>,
}

pub(crate) fn feedback(connection: &Connection, attempt: &str) -> Result<Feedback> {
    // Choose the latest intended handoff before validating it. Filtering invalid
    // bindings in SQL would silently resurrect an older review's directions.
    let text: Option<String> = connection
        .query_row(
            "SELECT json_object('result_id',r.id,'outcome',r.outcome,'summary',r.summary,
          'metadata',json(r.metadata_json),'created_at',r.created_at)
         FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id
         JOIN role_settings settings ON settings.task_id=a.task_id AND settings.role='manager'
           AND settings.effective_generation_id=g.id
         WHERE a.id=?1 AND a.phase='implementation' AND g.role='manager' AND r.outcome='needs_input'
           AND (json_type(r.metadata_json,'$.approved_plan_hash') IS NOT NULL
             OR json_type(r.metadata_json,'$.implementation_capsule') IS NOT NULL)
         ORDER BY r.created_at DESC,r.rowid DESC LIMIT 1",
            params![attempt],
            |row| row.get(0),
        )
        .optional()?;
    let Some(text) = text else {
        return Ok(Feedback {
            result: None,
            blocker: None,
        });
    };
    let result: Value = serde_json::from_str(&text)?;
    let metadata = &result["metadata"];
    let (plan, candidate): (Option<String>, Option<String>) = connection.query_row(
        "SELECT plan_hash,candidate_hash FROM attempts WHERE id=?1",
        params![attempt],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if metadata.get("approved_plan_hash") != Some(&json!(plan))
        || metadata.get("candidate_hash") != Some(&json!(candidate))
    {
        return Ok(Feedback {
            result: None,
            blocker: None,
        });
    }
    // An unanswered recheck has no report to bind. Only directions issued
    // against the new human authorization can apply to that repair.
    if let Some(review) = latest_repair_review(connection, attempt)? {
        let bindings = &metadata["implementation_capsule"]["bindings"];
        let superseded = if review["delivery_state"] == "abandoned" {
            bindings["repair_authorization_id"] != review["authorization_id"]
        } else {
            review["result_id"].is_null()
        };
        if superseded
            || result["created_at"].as_str() < review["updated_at"].as_str()
            || (bindings["review_request_id"].is_string()
                && bindings["review_request_id"] != review["request_id"])
        {
            return Ok(Feedback {
                result: None,
                blocker: None,
            });
        }
    }
    if metadata.get("implementation_capsule").is_some() {
        if let Err(error) = validate(connection, attempt, metadata) {
            return Ok(Feedback {
                result: None,
                blocker: Some(json!({
                    "code":"invalid_repair_handoff","result_id":result["result_id"],
                    "reason":format!("{error:#}"),"owner":"manager",
                    "action":"Correct the current handoff using repair_handoff_template; no new plan approval is needed."
                })),
            });
        }
    }
    Ok(Feedback {
        result: Some(result),
        blocker: None,
    })
}

#[cfg(test)]
#[test]
fn explicit_structural_repair_supersedes_prior_review_instructions() -> Result<()> {
    use crate::server::web_operation_tests::{seed_binding, server_test_application};

    let (root, app, _, _) = server_test_application();
    let reviewer = seed_binding(&app, "code_reviewer", 1, "review");
    let db = app.store.lock()?;
    for (id, verdict) in [("first", "request_changes"), ("second", "needs_rework")] {
        db.execute(
            "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
                session_id,prompt_hash,handoff_hash,delivery_state,verdict,created_at,updated_at)
             VALUES(?1,'attempt','code','same',?2,?3,'p','h','finished',?4,'now','now')",
            params![id, reviewer.role_generation_id, reviewer.session_id, verdict],
        )?;
        db.execute(
            "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,
                evidence_json,metadata_json,created_at,consumed_at)
             VALUES(?1||'-result',?1,?2,?3,?4,'repair','[]',
                json_object('review_request_id',?1,'review_kind','code','candidate_hash','same'),'now','now')",
            params![id, reviewer.session_id, reviewer.role_generation_id, verdict],
        )?;
    }
    assert!(latest_repair_review(&db, "attempt")?.is_none());
    let detail = json!({"latest_review":{"id":"second","candidate_hash":"same",
        "verdict":"needs_rework","result_id":"second-result"}});
    db.execute(
        "INSERT INTO trip_progression_decisions(operation_id,task_id,attempt_id,action,gate,detail_json,created_at)
         VALUES('repair','task','attempt','repair','code_review',?1,'later')",
        [detail.to_string()],
    )?;
    let review = latest_repair_review(&db, "attempt")?.context("Missing authorized repair")?;
    assert_eq!(review["request_id"], "second");
    assert_eq!(review["result_id"], "second-result");
    drop(db);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(test)]
#[test]
fn unanswered_recheck_uses_the_new_repair_authorization_without_a_verdict() -> Result<()> {
    use crate::server::web_operation_tests::{seed_binding, server_test_application};

    let (root, app, manager, _) = server_test_application();
    let code = seed_binding(&app, "code_reviewer", 1, "code");
    let verifier = seed_binding(&app, "final_verifier", 1, "final");
    let db = app.store.lock()?;
    db.execute_batch(
        "UPDATE attempts SET phase='implementation',plan_hash='plan' WHERE id='attempt'",
    )?;
    for (id, kind, owner, verdict) in [
        ("approval", "code", &code, Some("approved")),
        ("final", "final", &verifier, Some("request_changes")),
        ("unanswered", "code", &code, None),
    ] {
        db.execute(
            "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
                session_id,prompt_hash,handoff_hash,delivery_state,verdict,budget_spent_at,created_at,updated_at)
             VALUES(?1,'attempt',?2,'same',?3,?4,'p','h',
                CASE WHEN ?5 IS NULL THEN 'abandoned' ELSE 'finished' END,?5,'1','1','1')",
            params![id, kind, owner.role_generation_id, owner.session_id, verdict],
        )?;
    }
    db.execute(
        "INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
         VALUES('manager','task','manager',1,'{}',?1,'1')",
        [&manager.role_generation_id],
    )?;
    db.execute(
        "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,
            evidence_json,metadata_json,created_at,consumed_at) VALUES
          ('negative','review',?1,?2,'request_changes','repair','[]',json_object(
            'review_request_id','final','review_kind','final','candidate_hash','same'),'1','1'),
          ('old','instructions',?3,?4,'needs_input','old directions','[]',
            json_object('approved_plan_hash','plan','candidate_hash',NULL),'2','2')",
        params![
            verifier.session_id,
            verifier.role_generation_id,
            manager.session_id,
            manager.role_generation_id
        ],
    )?;
    db.execute(
        "INSERT INTO final_repair_rechecks(attempt_id,task_id,provenance_kind,operation_id,request_hash,
            authorized_task_version,plan_hash,approved_code_request_id,prior_candidate_hash,final_request_id,
            final_result_id,reviewer_generation_id,reviewer_session_id,reviewer_settings_revision,
            reviewer_profile_hash,detail_json,state,created_at,updated_at)
         VALUES('attempt','task','normal_final_request_changes','again','request',2,'plan','approval','same',
            'final','negative',?1,?2,1,'profile',json_object('prior_request','unanswered'),'authorized','3','3')",
        params![code.role_generation_id, code.session_id],
    )?;
    let detail = json!({"latest_review":{"id":"unanswered","candidate_hash":"same",
        "session_id":code.session_id,"generation_id":code.role_generation_id,
        "delivery_state":"abandoned","verdict":null,"result_id":null}});
    db.execute(
        "INSERT INTO trip_progression_decisions(operation_id,task_id,attempt_id,action,gate,detail_json,created_at)
         VALUES('again','task','attempt','repair','final_repair',?1,'3')",
        [detail.to_string()],
    )?;
    let review = latest_repair_review(&db, "attempt")?.context("Missing repair authorization")?;
    assert_eq!(review["request_id"], "unanswered");
    assert_eq!(review["authorization_id"], "again");
    assert!(review["result_id"].is_null());
    assert!(feedback(&db, "attempt")?.result.is_none());
    drop(db);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
