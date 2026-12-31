use super::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub(crate) fn installed(db: &Connection) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT COUNT(*)=8 FROM sqlite_schema WHERE name IN
           ('trip_progression_decisions','trip_review_limits','trip_review_usage','trip_review_resumes',
            'target_links','target_frozen_attempts','trip_review_balances','trip_final_recheck_receipts')",
        )?
        .query_row([], |r| r.get(0))?)
}

pub(crate) fn can_spend(db: &Connection, attempt: &str) -> Result<bool> {
    if !installed(db)? {
        return Ok(false);
    }
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM attempts a WHERE a.id=?1
         AND NOT EXISTS(SELECT 1 FROM target_frozen_attempts WHERE id=a.id)
         AND NOT EXISTS(SELECT 1 FROM target_links l JOIN attempts newer
           ON newer.task_id=l.successor_task_id AND newer.rowid>a.rowid
           WHERE l.successor_task_id=a.task_id))",
        )?
        .query_row([attempt], |r| r.get(0))?)
}

// Copy the residual base and extension separately so revoking a grant still
// works after a replan. Zero is an exhausted allowance, never a new task.
pub(crate) fn seed(tx: &Transaction<'_>, attempt: &str) -> Result<()> {
    ensure!(installed(tx)?, "Open the workspace before starting work.");
    if crate::delivery::target::capacity::seed_link(tx, attempt)? {
        return Ok(());
    }
    ensure!(can_spend(tx, attempt)?, "Choose the current linked task.");
    let previous: Option<String> = tx
        .query_row(
            "SELECT id FROM attempts WHERE task_id=(SELECT task_id FROM attempts WHERE id=?1)
         AND id!=?1 ORDER BY created_at DESC,rowid DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(parent) = &previous {
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts a
             WHERE a.task_id=(SELECT task_id FROM attempts WHERE id=?1)
              AND (EXISTS(SELECT 1 FROM trip_unsettled_reviews r WHERE r.attempt_id=a.id)
                OR EXISTS(SELECT 1 FROM trip_review_resumes m JOIN review_requests r ON r.id=m.request_id
                   JOIN resume_invocations i ON i.id=m.invocation_id WHERE r.attempt_id=a.id
                    AND i.state NOT IN ('exited','proven_nondelivery')
                    AND NOT (i.state IN ('delivery_unknown','proven_nondelivery_cleanup_unknown')
                      AND EXISTS(SELECT 1 FROM recovery_records rc WHERE rc.session_id=i.session_id
                        AND rc.state='resolved_quiescent' AND rc.resolved_at>=i.updated_at)))))",
            [attempt],
            |r| r.get(0),
        )?;
        if pending {
            bail!("Settle pending reviews and resumes before creating a new attempt.")
        }
        tx.execute("UPDATE attempts SET parent_attempt_id=?1 WHERE id=?2 AND parent_attempt_id IS NULL
            AND EXISTS(SELECT 1 FROM trip_progression_decisions WHERE attempt_id=?1 AND action='fresh_plan')",
            params![parent,attempt])?;
    }
    for (kind, default) in crate::workflow_resources::progression_allowances() {
        let (initial, extension) = if let Some(parent) = &previous {
            tx.query_row(
                "SELECT initial_left,extension_left FROM trip_review_balances
                 WHERE attempt_id=?1 AND review_kind=?2",
                params![parent, kind],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
            .unwrap_or((0, 0))
        } else {
            (default, 0)
        };
        tx.execute(
            "INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance,extension_allowance)
             VALUES(?1,?2,?3,?4,?5)",
            params![uuid::Uuid::new_v4().to_string(),attempt,kind,initial,extension],
        )?;
    }
    Ok(())
}

pub(crate) fn extend_review_budget(
    tx: &Transaction<'_>,
    task: &str,
    attempt: &str,
    version: i64,
    kind: &str,
    additional: i64,
) -> Result<i64> {
    ensure!(can_spend(tx, attempt)?, "Choose the current linked task.");
    if !matches!(kind, "plan" | "code" | "final") || additional <= 0 {
        bail!("Choose a positive number of plan, code or final reviews.")
    }
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1
         AND delivery_state='delivered')",
        [attempt],
        |r| r.get::<_, bool>(0),
    )? && unanswered(tx, attempt)?.is_none()
    {
        bail!("Wait for the active review to finish before changing its allowance.")
    }
    let (initial, extension): (i64,i64) = tx.query_row(
        "SELECT b.initial_allowance,b.extension_allowance FROM attempts a
         JOIN tasks t ON t.id=a.task_id JOIN review_budgets b ON b.attempt_id=a.id
         WHERE a.id=?1 AND t.id=?2 AND t.version=?3 AND b.review_kind=?4
           AND t.archived_at IS NULL AND t.lifecycle IN ('in_progress','validation','awaiting_review')
           AND (a.status IN ('running','held','needs_input') OR (a.status='materialization_pending'
             AND a.parent_attempt_id IS NOT NULL AND EXISTS(SELECT 1 FROM rework_intents
              WHERE new_attempt_id=a.id AND state='reserved')))
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings WHERE attempt_id=a.id AND family='single_agent')
           AND NOT EXISTS(SELECT 1 FROM review_requests r WHERE r.attempt_id=a.id
             AND r.delivery_state IN ('launching','ambiguous','reserved'))",
        params![attempt,task,version,kind], |r| Ok((r.get(0)?,r.get(1)?)),
    ).optional()?.context("Refresh the task and choose its current review budget.")?;
    if !tx.query_row(
        "SELECT workflow_version=?2 AND workflow_hash=?3 AND legacy_migration_required=0
         FROM attempts WHERE id=?1",
        params![
            attempt,
            crate::workflow_resources::WORKFLOW_VERSION,
            crate::workflow_resources::workflow_hash()
        ],
        |r| r.get::<_, bool>(0),
    )? {
        bail!("Adopt the current workflow before extending this review allowance.")
    }
    let total = initial
        .checked_add(extension)
        .and_then(|n| n.checked_add(additional))
        .context("Choose a smaller review extension.")?;
    if kind == "final" {
        // Freeze only the unexplained legacy surplus before the first new purchase.
        // Subsequent purchases and revocations then affect ordinary capacity as usual.
        tx.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             SELECT 'final-legacy:'||b.id,?2,'service','attempt.final_legacy.withheld','attempt',?1,
                json_object('withheld',MAX(0,b.extension_allowance-MAX(0,b.ordinary_used-b.initial_allowance
                    -(SELECT COALESCE(SUM(reserved),0) FROM trip_review_calls
                      WHERE attempt_id=?1 AND review_kind='final'))
                    -(SELECT COUNT(*) FROM trip_final_followups WHERE attempt_id=?1))),?3
             FROM trip_review_balances b WHERE b.attempt_id=?1 AND b.review_kind='final'
               AND EXISTS(SELECT 1 FROM trip_final_recheck_receipts r
                 WHERE r.attempt_id=?1 AND NOT r.pending AND NOT r.issued)
               AND NOT EXISTS(SELECT 1 FROM audit_events WHERE id='final-legacy:'||b.id)",
            params![
                attempt,
                uuid::Uuid::new_v4().to_string(),
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
    }
    tx.execute(
        "UPDATE review_budgets SET extension_allowance=extension_allowance+?1,version=version+1
         WHERE attempt_id=?2 AND review_kind=?3",
        params![additional, attempt, kind],
    )?;
    Ok(total)
}

pub(crate) fn has_capacity(db: &Connection, attempt: &str, count: i64) -> Result<bool> {
    if count < 0 || !can_spend(db, attempt)? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN trip_review_usage u ON u.task_id=a.task_id
         LEFT JOIN trip_review_limits l ON l.task_id=a.task_id WHERE a.id=?1
           AND (l.delivery_cap IS NULL OR l.delivery_cap-u.spent-u.reserved>=?2))",
        params![attempt, count],
        |r| r.get(0),
    )?)
}

pub(crate) fn used_repairs(db: &Connection, task: &str) -> Result<i64> {
    Ok(db
        .prepare_cached(
            "SELECT (SELECT COUNT(*) FROM trip_counted_repairs WHERE task_id=?1)
           + COALESCE((SELECT used_repairs FROM target_links
                       WHERE successor_task_id=?1 AND disposition='consumed'),0)",
        )?
        .query_row([task], |r| r.get(0))?)
}

pub(crate) fn repair_available(db: &Connection, attempt: &str) -> Result<bool> {
    if !has_capacity(db, attempt, 2)? {
        return Ok(false);
    }
    let (task, extra): (String, i64) = db.query_row(
        "SELECT a.task_id,COALESCE(l.extra_repairs,0)
         FROM attempts a LEFT JOIN trip_review_limits l ON l.task_id=a.task_id WHERE a.id=?1",
        [attempt],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(used_repairs(db, &task)? <= extra)
}

pub(crate) fn cycles(db: &Connection, task: &str) -> Result<Vec<Value>> {
    if !installed(db)? {
        return Ok(Vec::new());
    }
    json_rows_cached(db,
        "SELECT json_object('attempt_id',attempt_id,'cycle',cycle,'state',state,
            'review_request_id',review_request_id,'spent_at',spent_at,'verdict',verdict,
            'candidate_hash',candidate_hash,'candidate_snapshot_id',candidate_snapshot_id,
            'final_request_id',final_request_id,
            'closed_reason',closed_reason,'reviewer_generation_id',reviewer_generation_id,
            'reviewer_session_id',reviewer_session_id,'reviewer_settings_revision',reviewer_settings_revision)
         FROM trip_counted_repairs WHERE task_id=?1 ORDER BY created_at,cycle", task)
}

// A delivered request may be retired only after its exact session has
// demonstrably stopped. An uncertain launch still belongs to recovery.
fn unanswered(db: &Connection, attempt: &str) -> Result<Option<String>> {
    Ok(db.prepare_cached(
        "SELECT r.id FROM review_requests r JOIN sessions s ON s.id=r.session_id
           AND s.role_generation_id=r.role_generation_id
         JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=r.attempt_id
         WHERE r.attempt_id=?1 AND r.delivery_state='delivered' AND r.budget_spent_at IS NOT NULL
           AND r.verdict IS NULL AND s.status='exited' AND g.status='exited'
           AND json_extract(s.exit_json,'$.process_group_quiescent')=1
           AND r.rowid=(SELECT MAX(rowid) FROM review_requests WHERE attempt_id=?1)
           AND NOT EXISTS(SELECT 1 FROM review_requests other WHERE other.attempt_id=?1
             AND other.id!=r.id AND other.delivery_state IN ('reserved','launching','delivered','ambiguous'))
           AND NOT EXISTS(SELECT 1 FROM role_results rr WHERE rr.session_id=s.id
             AND json_extract(rr.metadata_json,'$.review_request_id')=r.id)
           AND NOT EXISTS(SELECT 1 FROM resume_invocations WHERE session_id=s.id
             AND state NOT IN ('exited','proven_nondelivery')
             AND NOT (state IN ('delivery_unknown','proven_nondelivery_cleanup_unknown')
               AND EXISTS(SELECT 1 FROM recovery_records rc WHERE rc.session_id=s.id
                   AND rc.state='resolved_quiescent' AND rc.resolved_at>=resume_invocations.updated_at)))",
    )?.query_row([attempt], |r| r.get(0)).optional()?)
}

fn blocker(db: &Connection, attempt: &str, unanswered: bool) -> Result<Option<String>> {
    // Reuse the rework guards below, except for the idle Manager and a
    // proven unanswered delivery. Pending results still belong to the provider.
    if !unanswered
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1
            AND delivery_state IN ('reserved','launching','delivered','ambiguous'))",
            [attempt],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(Some(
            "Wait for review delivery or resolve its recovery.".into(),
        ));
    }
    for (reason, sql) in TERMINAL_REPLAN_FENCES.iter().skip(1).take(2) {
        if db.query_row(sql, [attempt], |r| r.get::<_, bool>(0))? {
            return Ok(Some((*reason).into()));
        }
    }
    for (reason, sql) in crate::operations::REWORK_PARENT_FENCES
        .iter()
        .skip(2 + usize::from(unanswered))
    {
        if db.query_row(sql, [attempt], |r| r.get::<_, bool>(0))? {
            return Ok(Some((*reason).into()));
        }
    }
    let unsafe_work: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_results rr JOIN role_generations g ON g.id=rr.role_generation_id
           WHERE g.attempt_id=?1 AND rr.consumed_at IS NULL AND rr.outcome IN ('candidate_ready','plan_ready'))
         OR EXISTS(SELECT 1 FROM resume_invocations ri JOIN sessions s ON s.id=ri.session_id
           JOIN role_generations g ON g.id=s.role_generation_id WHERE g.attempt_id=?1
           AND ri.state NOT IN ('exited','proven_nondelivery') AND s.status!='running'
           AND NOT (ri.state IN ('delivery_unknown','proven_nondelivery_cleanup_unknown')
             AND EXISTS(SELECT 1 FROM recovery_records rc WHERE rc.session_id=s.id
               AND rc.state='resolved_quiescent' AND rc.resolved_at>=ri.updated_at)))
         OR EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=?1 AND required=1 AND state!='yielded')
         OR EXISTS(SELECT 1 FROM role_generations g JOIN sessions s ON s.role_generation_id=g.id
           WHERE g.attempt_id=?1 AND (g.role!='manager' OR COALESCE(s.readiness_state,'')!='idle_candidate')
           AND NOT ((s.status='exited' AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1)
             OR (s.status='launch_failed' AND s.process_identity_json IS NULL)))
         OR EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?1 AND status IN ('launch_reserved','stopping'))
         OR EXISTS(SELECT 1 FROM rework_intents WHERE parent_attempt_id=?1)",
        [attempt], |r| r.get(0),
    )?;
    if unsafe_work
        || db.query_row(crate::review::ACTIVE_WRITER_SQL, [attempt], |r| {
            r.get::<_, bool>(0)
        })?
        || crate::store::provider_failure_hold_in_attempt(db, attempt)?.is_some()
    {
        return Ok(Some(
            "Wait for agents and checks to stop and resolve pending recovery.".into(),
        ));
    }
    Ok(None)
}

// Both the human decision and read-only comparison select the same publication.
// The outer query binds a to the attempt. Repeated freezes can reuse a snapshot.
pub(crate) const PROJECTED_CANDIDATE: &str = "
    SELECT json_object('snapshot_id',s.id,'manifest_hash',s.manifest_hash,
       'freeze_id',f.id,'original_base',s.original_base,'candidate_head',s.candidate_head)
    FROM snapshots s LEFT JOIN freeze_intents f ON f.result_snapshot_id=s.id
      AND f.attempt_id=a.id AND f.state='complete' AND f.kind='candidate'
    WHERE s.attempt_id=a.id AND s.kind='candidate' AND s.complete=1
    ORDER BY f.rowid DESC,s.rowid DESC LIMIT 1";

// A session's mutable epoch belongs to the original request only until its first resume.
fn review_history(db: &Connection, task: &str) -> Result<Vec<Value>> {
    json_rows_cached(
        db,
        "SELECT json_object('id',r.id,'attempt_id',r.attempt_id,'kind',r.review_kind,
            'candidate_hash',r.candidate_hash,'delivery_state',r.delivery_state,'verdict',r.verdict,
            'spent_at',r.budget_spent_at,'cycle',f.cycle,'session_id',r.session_id,
            'generation_id',r.role_generation_id,'revision',r.settings_revision,
            'replacement_of',r.replacement_of,'closed_reason',f.closed_reason,
            'epoch',CASE
              WHEN f.review_request_id IS NOT NULL AND r.replacement_of IS NULL THEN (
                SELECT i.transcript_epoch FROM trip_review_resumes m
                JOIN resume_invocations i ON i.id=m.invocation_id AND i.session_id=r.session_id
                WHERE m.request_id=r.id AND m.dedicated=1 AND i.state NOT LIKE 'proven_nondelivery%'
                ORDER BY i.resume_ordinal LIMIT 1)
              WHEN EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=s.id)
                THEN (SELECT i.prior_transcript_epoch FROM resume_invocations i
                      WHERE i.session_id=s.id AND i.resume_ordinal=1)
              WHEN s.resume_count=0 THEN s.transcript_epoch END)
         FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
         LEFT JOIN trip_repair_cycles f ON f.review_request_id=r.id
         LEFT JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=r.role_generation_id
         WHERE a.task_id=?1 ORDER BY r.rowid",
        task,
    )
}

pub(crate) fn projection(
    db: &Connection,
    attempt: &str,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<Value> {
    if !installed(db)? {
        return Ok(Value::Null);
    }
    let raw: Option<String> = db.prepare_cached(
        &format!("SELECT json_object('task_id',t.id,'attempt_id',a.id,'expected_version',t.version,
           'phase',a.phase,'status',a.status,'attention',t.attention,'base_revision',a.base_revision,
           'workflow_version',a.workflow_version,'workflow_hash',a.workflow_hash,
           'source_hash',a.upstream_source_hash,'overlay_hash',a.overlay_hash,
           'configuration_hash',a.configuration_hash,'legacy',a.legacy_migration_required,
           'active_config',(SELECT active_config_revision_id FROM trip_project_state WHERE project_id=t.project_id),
           'plan_hash',a.plan_hash,'candidate_hash',a.candidate_hash,'accepted_snapshot_id',a.accepted_snapshot_id,
           'checks_revision',a.selected_checks_revision,'conformance_revision',a.manager_conformance_revision,
           'delivery_cap',l.delivery_cap,'spent',u.spent,'reserved',u.reserved,
           'repair_allowance',1+COALESCE(l.extra_repairs,0),
           'live',t.archived_at IS NULL AND t.lifecycle IN ('in_progress','validation','awaiting_review')
               AND a.status IN ('held','needs_input','running') AND a.id=(SELECT id FROM attempts
                 WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1),
           'workspace_mode',COALESCE(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree'),
           'workspace_id',w.id,'workspace_state',w.state,'workspace_identity',w.repository_identity,
           'latest_review',json((SELECT json_object('id',r.id,'kind',r.review_kind,'candidate_hash',r.candidate_hash,
               'verdict',r.verdict,'delivery_state',r.delivery_state,'feedback',r.feedback,
               'session_id',r.session_id,'generation_id',r.role_generation_id,'settings_revision',r.settings_revision,
               'result_id',(SELECT MIN(rr.id) FROM role_results rr WHERE rr.role_generation_id=r.role_generation_id
                 AND rr.session_id=r.session_id AND rr.outcome=r.verdict AND rr.consumed_at IS NOT NULL
                 AND EXISTS(SELECT 1 FROM role_generations g JOIN sessions rs ON rs.role_generation_id=g.id
                   WHERE g.id=r.role_generation_id AND g.attempt_id=r.attempt_id AND rs.id=r.session_id
                     AND g.role=CASE r.review_kind WHEN 'code' THEN 'code_reviewer'
                       WHEN 'plan' THEN 'plan_reviewer' WHEN 'final' THEN 'final_verifier' END)
                 AND NOT EXISTS(SELECT 1 FROM role_result_supersessions superseded WHERE superseded.role_result_id=rr.id)
                 AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
                 AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
                 AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash HAVING COUNT(*)=1))
             FROM review_requests r WHERE r.attempt_id=a.id AND r.id=?2)),
           'candidate',json(({PROJECTED_CANDIDATE})),
           'plan',json((SELECT json_object('id',p.id,'hash',p.plan_hash,'body',json(p.plan_json),
               'snapshot_id',s.id,'approved_at',p.approved_at)
             FROM trip_structured_plans p JOIN snapshots s ON s.attempt_id=p.attempt_id
               AND s.kind='plan' AND s.manifest_hash=p.plan_hash AND s.complete=1
             WHERE p.attempt_id=a.id AND (a.structured_plan_id=p.id OR a.structured_plan_id IS NULL) ORDER BY s.rowid DESC LIMIT 1)))
         FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN trip_review_usage u ON u.task_id=t.id
         LEFT JOIN trip_review_limits l ON l.task_id=t.id LEFT JOIN workspaces w ON w.attempt_id=a.id
         WHERE a.id=?1 AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings
           WHERE attempt_id=a.id AND family='single_agent')"),
    )?.query_row(params![attempt, gate::latest_relevant(db, attempt, None)?], |r| r.get(0)).optional()?;
    let Some(raw) = raw else {
        return Ok(Value::Null);
    };
    let mut view: Value = serde_json::from_str(&raw)?;
    let explorer = pending_explorer(db, attempt)?.map(|(id, _)| id);
    view["explorer_scope"] = match explorer.as_deref() {
        Some(id) => {
            let (stage, question): (String, Option<String>) = db.query_row(
                "SELECT stage,CASE WHEN json_type(limits_json,'$.question')='text'
                    THEN json_extract(limits_json,'$.question') END
                 FROM trip_explorer_decisions WHERE attempt_id=?1 AND id=?2",
                params![attempt, id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            json!({"id":id,"stage":stage,"question":explorer_question(question.as_deref())})
        }
        None => Value::Null,
    };
    view["explorer"] = json!(explorer);
    view["pending_plan_revision"] =
        json!(crate::trip::pending_plan_revision(db, attempt)?.is_some());
    view["policy_version"] = json!(crate::trip::PACKAGE_VERSION);
    view["policy_allowances"] = json!(crate::workflow_resources::progression_allowances());
    let task = view["task_id"].as_str().context("Missing task")?.to_owned();
    if !can_spend(db, attempt)? {
        view["live"] = json!(0);
    }
    view["budgets"] = json!(json_rows_cached(db,
        "SELECT json_object('kind',review_kind,'initial',initial_allowance,'extension',extension_allowance,
           'spent',spent,'remaining',initial_left+extension_left+followup,'version',version)
         FROM trip_review_balances WHERE attempt_id=?1 ORDER BY review_kind", attempt)?);
    view["checks"] = json!(json_rows(db,
        "SELECT json_object('id',id,'check_id',check_id,'status',status,'exit_code',exit_code,
          'inputs_hash',inputs_hash,'finished_at',finished_at,
          'candidate_hash',candidate_hash,'revision',selected_check_revision,'freshness',freshness_state)
         FROM check_runs WHERE attempt_id=?1 ORDER BY rowid",attempt)?);
    view["profiles"] =
        json!(json_rows(db,
        "SELECT json_array(role,settings_revision,profile_hash,capability_id,capability_proof_hash)
         FROM trip_attempt_profiles WHERE attempt_id=?1 ORDER BY role",attempt)?);
    view["repair_cycles"] = json!(cycles(db, &task)?);
    view["selected_checks"] = json!(json_rows(db,
        "SELECT json_array(check_id,revision,required) FROM trip_selected_checks s
         WHERE attempt_id=?1 AND revision=(SELECT selected_checks_revision FROM attempts WHERE id=?1)
         ORDER BY check_id",attempt)?);
    view["profile_activations"] = json!(json_rows(db,
        "SELECT json_array(role,settings_revision,project_config_revision_id,profile_hash,capability_id)
         FROM trip_task_profile_activations WHERE task_id=?1 ORDER BY rowid",&task)?);
    view["review_history"] = json!(review_history(db, &task)?);
    view["review_resumes"] = json!(json_rows_cached(db,
        "SELECT json_object('invocation_id',i.id,'request_id',r.id,'attempt_id',r.attempt_id,
            'epoch',i.transcript_epoch,'state',i.state,
            'dedicated',json(CASE WHEN m.dedicated THEN 'true' ELSE 'false' END),
            'charged',json(CASE WHEN NOT m.dedicated AND i.state IN ('running','exited','delivery_unknown')
                THEN 'true' ELSE 'false' END))
         FROM trip_review_resumes m JOIN resume_invocations i ON i.id=m.invocation_id
         JOIN review_requests r ON r.id=m.request_id JOIN attempts a ON a.id=r.attempt_id
         WHERE a.task_id=?1 ORDER BY i.rowid", &task)?);
    view["decisions"] = json!(json_rows(
        db,
        "SELECT detail_json FROM trip_progression_decisions WHERE task_id=?1 ORDER BY rowid",
        &task
    )?);
    let same_identity = view["workflow_version"] == crate::workflow_resources::WORKFLOW_VERSION
        && view["workflow_hash"] == crate::workflow_resources::workflow_hash()
        && view["source_hash"] == crate::trip::source_hash()
        && view["overlay_hash"] == crate::trip::overlay_hash();
    view["same_identity"] = json!(same_identity);
    view["current_policy"] = json!(same_identity && view["legacy"] == 0);
    let missing = unanswered(db, attempt)?;
    let unlaunched: Option<String> = db.prepare_cached(
        "SELECT r.id FROM review_requests r WHERE r.attempt_id=?1 AND r.delivery_state='reserved'
           AND r.session_id IS NULL AND r.role_generation_id IS NULL AND r.budget_spent_at IS NULL
           AND r.rowid=(SELECT MAX(rowid) FROM review_requests WHERE attempt_id=?1)
           AND NOT EXISTS(SELECT 1 FROM trip_repair_cycles f WHERE f.review_request_id=r.id)
           AND NOT EXISTS(SELECT 1 FROM review_requests other WHERE other.attempt_id=?1 AND other.id!=r.id
             AND other.delivery_state IN ('reserved','launching','delivered','ambiguous'))",
    )?.query_row([attempt], |r| r.get(0)).optional()?;
    view["unlaunched_request"] = json!(unlaunched);
    view["repair_remaining"] = json!((view["repair_allowance"].as_i64().unwrap_or_default()
        - used_repairs(db, &task)?)
    .max(0));
    view["delivery_remaining"] = json!(view["delivery_cap"].as_i64().map(|limit| (limit
        - view["spent"].as_i64().unwrap_or_default()
        - view["reserved"].as_i64().unwrap_or_default())
    .max(0)));
    if view["live"] == 1 {
        view["blocker"] = json!(blocker(
            db,
            attempt,
            missing.is_some() || unlaunched.is_some()
        )?);
    }
    view["unanswered_request"] = json!(missing);
    view["acceptance_outcome"] = view["decisions"]
        .as_array()
        .and_then(|items| {
            items.iter().rev().find(|d| {
                d["decision"]["attempt_id"] == attempt && d["decision"]["action"] == "accept"
            })
        })
        .map(|d| d["effect"]["outcome"].clone())
        .unwrap_or(Value::Null);
    if view["status"] == "done" && view["acceptance_outcome"].is_null() {
        let waived = view["decisions"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["decision"]["attempt_id"] == attempt && item["decision"]["action"] == "waive"
            })
        });
        view["acceptance_outcome"] = if waived {
            json!("accepted_with_exceptions")
        } else {
            json!("accepted")
        };
    }
    view["prospective_acceptance_outcome"] = json!(prospective_acceptance_outcome(&view));
    view["actions"] = actions(&view);
    if super::checkout_authorization_problem(db, &task)?.is_some() {
        view["actions"]
            .as_array_mut()
            .context("Missing progression actions")?
            .retain(|item| {
                item["action"]
                    .as_str()
                    .is_some_and(|action| !requires_execution(action))
            });
    } else if let Some(offer) = crate::review::replacement::offer(db, bundles, &view)? {
        let actions = view["actions"]
            .as_array_mut()
            .context("Missing progression actions")?;
        actions.push(json!({
            "action":"replace_reviewer", "gate":offer.gate(),
            "potential_paid_work":"One new independent review delivery",
            "replacement":offer,
        }));
    }
    view["revision"] = json!(json_hash(&view)?);
    Ok(view)
}

/// Returns whether the verdict must wait for human input. Final repair
/// authorization and verdict consumption share the caller's transaction.
pub(crate) fn prepare_correction(
    db: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt: &str,
    kind: &str,
    verdict: &str,
    request: &str,
    result: &str,
    now: &str,
) -> Result<bool> {
    crate::review::replacement::require_independent_reviewer(db, bundles, attempt, kind, request)?;
    if verdict == "approved" {
        return Ok(false);
    }
    if super::attempt_checkout_problem(db, attempt)?.is_some() {
        return Ok(true);
    }
    if kind == "final" {
        return Ok(verdict == "request_changes"
            && !crate::review::try_begin_normal_final_repair(
                db,
                Some(bundles),
                attempt,
                request,
                result,
                now,
            )?);
    }
    // Settle the verdict without opening a correction against a moved target.
    if gate::poll(db, attempt, TargetStep::FreshWork) != gate::Status::Ordinary {
        return Ok(true);
    }
    ordinary_correction_held(db, attempt, kind)
}

pub(crate) fn ordinary_correction_held(db: &Connection, attempt: &str, kind: &str) -> Result<bool> {
    if !has_capacity(db, attempt, 1)? {
        return Ok(true);
    }
    Ok(!crate::review::review_available(db, attempt, kind)?)
}

fn plan_checks_match(v: &Value) -> bool {
    use std::collections::BTreeSet;
    let Some(matrix) = v["plan"]["body"]["verification_matrix"].as_array() else {
        return false;
    };
    let Some(selected) = v["selected_checks"].as_array() else {
        return false;
    };
    let planned = matrix
        .iter()
        .map(|entry| entry["check_id"].as_str())
        .collect::<Option<BTreeSet<_>>>();
    let required = selected
        .iter()
        .filter(|entry| entry[2] == 1)
        .map(|entry| entry[0].as_str())
        .collect::<Option<BTreeSet<_>>>();
    planned.is_some() && planned == required
}

pub(super) fn requires_execution(action: &str) -> bool {
    !matches!(action, "accept" | "refresh" | "retire" | "revoke")
}

fn actions(v: &Value) -> Value {
    let mut list = Vec::new();
    let mut offer = |action: &str, gate: &str, paid: &str| {
        list.push(json!({"action":action,"gate":gate,"potential_paid_work":paid}));
    };
    if v["live"] != 1
        || !v["blocker"].is_null()
        || !matches!(
            v["attention"].as_str(),
            Some("none" | "needs_input" | "needs_review_budget" | "paused" | "needs_human_review")
        )
    {
        return json!([]);
    }
    if v["unlaunched_request"].is_string() {
        offer(
            "retire",
            "acceptance",
            "none, release the unlaunched reservation",
        );
        return json!(list);
    }
    if v["unanswered_request"].is_string() {
        offer(
            "retire",
            "acceptance",
            "none, keep the delivery charge and missing verdict",
        );
        return json!(list);
    }
    let phase = v["phase"].as_str().unwrap_or_default();
    let review = &v["latest_review"];
    let candidate = &v["candidate"];
    let saved = candidate["snapshot_id"].is_string()
        && (v["candidate_hash"].is_null() || v["candidate_hash"] == candidate["manifest_hash"])
        && (review["delivery_state"] != "finished" || review["result_id"].is_string())
        && (v["candidate_hash"].is_string()
            || !matches!(review["kind"].as_str(), Some("code" | "final"))
            || review["candidate_hash"] == candidate["manifest_hash"]);
    if v["workspace_mode"] == "main_checkout" && candidate.is_object() {
        offer(
            "refresh",
            "acceptance",
            "none, save Main files for inspection",
        );
    }
    if saved {
        offer("accept", "acceptance", "none");
        offer(
            "replan",
            "planning",
            "Manager and planning team, with remaining task allowances",
        );
    }
    if candidate.is_null() || v["current_policy"] != true {
        offer(
            "fresh_plan",
            "planning",
            "Queue a new plan without copying prior files",
        );
    }
    if v["current_policy"] != true {
        if v["same_identity"] == true {
            offer(
                "adopt",
                "planning",
                "retain existing allowances and profile bindings",
            );
        }
        return json!(list);
    }
    for gate in ["plan_review", "code_review", "final_review", "final_repair"] {
        offer("grant", gate, "capacity only");
        offer(
            "until_approved",
            gate,
            "capacity up to the task delivery limit",
        );
        offer("revoke", gate, "none");
    }
    offer("set_cap", "acceptance", "capacity only");
    if v["explorer"].is_string() {
        offer("waive", "exploration", "next workflow step");
    }
    if (matches!(phase, "planning" | "plan_review" | "awaiting_plan_approval")
        || (phase == "needs_input"
            && review["kind"] == "plan"
            && review["candidate_hash"] == v["plan"]["hash"]))
        && v["pending_plan_revision"] == false
        && v["plan"]["id"].is_string()
        && v["plan"]["approved_at"].is_null()
        && (v["plan_hash"].is_null() || v["plan_hash"] == v["plan"]["hash"])
    {
        if plan_checks_match(v) {
            offer(
                "waive",
                "plan_review",
                "none, file changes still require authorization",
            );
            offer("review", "plan_review", "plan reviewer");
        }
        if review["kind"] == "plan"
            && review["candidate_hash"] == v["plan"]["hash"]
            && review["result_id"].is_string()
            && matches!(
                review["verdict"].as_str(),
                Some("request_changes" | "needs_rework")
            )
        {
            offer(
                "repair",
                "plan_review",
                "Manager revision and plan reviewer",
            );
        }
    }
    if saved {
        let same = review["candidate_hash"] == candidate["manifest_hash"];
        let retired = same
            && review["delivery_state"] == "abandoned"
            && review["verdict"].is_null()
            && v["review_history"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|r| r["id"] == review["id"] && r["spent_at"].is_string())
            });
        let rejected = same
            && matches!(
                review["verdict"].as_str(),
                Some("needs_rework" | "request_changes")
            );
        let cycle = v["repair_cycles"].as_array().and_then(|items| {
            items
                .iter()
                .rev()
                .find(|item| item["attempt_id"] == v["attempt_id"])
        });
        if cycle.is_none()
            && (phase == "code_review"
                || phase == "implementation"
                || (phase == "needs_input" && same && review["kind"] == "code"))
        {
            if !(retired && review["kind"] == "code") {
                offer("review", "code_review", "code reviewer");
            }
            offer("waive", "code_review", "checks and final review");
            if rejected && review["kind"] == "code" && review["result_id"].is_string() {
                offer("repair", "code_review", "implementation and code review");
            }
        }
        if phase == "checks" {
            offer(
                "waive",
                "checks",
                "final reviewer after conformance and exploration",
            );
        }
        if phase == "final_review" || (same && review["kind"] == "final" && phase == "needs_input")
        {
            if !(retired && review["kind"] == "final") {
                offer("review", "final_review", "fresh final reviewer");
            }
            offer("waive", "final_review", "none, human acceptance remains");
        }
        if (rejected && review["kind"] == "final" && phase == "needs_input")
            || cycle.is_some_and(|c| {
                same && c["state"] == "closed"
                    && c["review_request_id"] == review["id"]
                    && c["candidate_snapshot_id"] == candidate["snapshot_id"]
                    && c["candidate_hash"] == candidate["manifest_hash"]
            })
        {
            if !rejected || review["result_id"].is_string() {
                offer(
                    "repair",
                    "final_repair",
                    "implementation, retained recheck and fresh final review",
                );
            }
            offer("waive", "final_repair", "none, human acceptance remains");
        }
        if phase == "manager_handoff" {
            offer("waive", "manager_handoff", "none, human acceptance remains");
        }
    }
    json!(list)
}

fn budget_kind(gate: &str) -> Result<&'static str> {
    match gate {
        "plan_review" | "planning" => Ok("plan"),
        "code_review" => Ok("code"),
        "final_review" => Ok("final"),
        _ => bail!("Choose a review allowance."),
    }
}

fn change_capacity(
    tx: &Transaction<'_>,
    v: &Value,
    action: &str,
    gate: &str,
    additional: i64,
    cap: Option<i64>,
) -> Result<()> {
    let task = v["task_id"].as_str().context("Missing task")?;
    let attempt = v["attempt_id"].as_str().context("Missing attempt")?;
    let version = v["expected_version"].as_i64().context("Missing version")?;
    ensure!(can_spend(tx, attempt)?, "Choose the current linked task.");
    let used = v["spent"]
        .as_i64()
        .context("Missing spend")?
        .checked_add(v["reserved"].as_i64().context("Missing reservations")?)
        .context("Invalid review spend")?;
    if let Some(limit) = cap {
        if limit <= 0 || limit < used {
            bail!("The task review limit must cover all delivered and reserved reviews.")
        }
        tx.execute(
            "INSERT INTO trip_review_limits(task_id,delivery_cap) VALUES(?1,?2)
            ON CONFLICT(task_id) DO UPDATE SET delivery_cap=excluded.delivery_cap",
            params![task, limit],
        )?;
    } else if matches!(action, "until_approved" | "set_cap") {
        bail!("Choose a positive task review limit.")
    }
    if additional < 0
        || (action == "grant" && additional == 0)
        || (additional != 0 && !matches!(action, "grant" | "review" | "repair" | "replan"))
    {
        bail!("Choose a valid number of additional rounds.")
    }
    if matches!(
        action,
        "set_cap" | "accept" | "waive" | "retire" | "refresh" | "adopt"
    ) {
        return Ok(());
    }
    if gate == "final_repair" {
        let cycles = used_repairs(tx, task)?;
        let allowance = v["repair_allowance"]
            .as_i64()
            .context("Missing repair allowance")?;
        let next = match action {
            "revoke" => cycles.max(1),
            "until_approved" => allowance.max(
                cycles
                    .checked_add((cap.context("Missing cap")? - used) / 2)
                    .context("Choose a smaller review limit.")?,
            ),
            _ => allowance
                .checked_add(additional)
                .context("Choose fewer repair rounds.")?,
        };
        tx.execute(
            "INSERT INTO trip_review_limits(task_id,extra_repairs) VALUES(?1,?2)
            ON CONFLICT(task_id) DO UPDATE SET extra_repairs=excluded.extra_repairs",
            params![task, next - 1],
        )?;
        return Ok(());
    }
    let kind = budget_kind(gate)?;
    if action == "revoke" {
        tx.execute(
            "UPDATE review_budgets SET extension_allowance=extension_allowance-(
                SELECT extension_left FROM trip_review_balances WHERE attempt_id=?1 AND review_kind=?2),
            version=version+1 WHERE attempt_id=?1 AND review_kind=?2",
            params![attempt, kind],
        )?;
        return Ok(());
    }
    if matches!(action, "replan" | "fresh_plan") {
        return Ok(());
    }
    let remaining: i64 = tx.query_row(
        "SELECT initial_left+extension_left+CASE WHEN a.candidate_hash=?3 THEN followup ELSE 0 END
         FROM trip_review_balances b JOIN attempts a ON a.id=b.attempt_id
         WHERE b.attempt_id=?1 AND b.review_kind=?2",
        params![attempt, kind, v["candidate"]["manifest_hash"].as_str()],
        |r| r.get(0),
    )?;
    let extra = if action == "until_approved" {
        (cap.context("Missing cap")? - used - remaining).max(0)
    } else {
        additional
    };
    if extra > 0 {
        extend_review_budget(tx, task, attempt, version, kind, extra)?;
    }
    if matches!(action, "review" | "repair")
        && (remaining + extra <= 0 || !has_capacity(tx, attempt, 1)?)
    {
        bail!("Add review capacity and check the task delivery limit.")
    }
    Ok(())
}

pub(super) struct Publication {
    path: PathBuf,
    committed: bool,
}

impl Drop for Publication {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

impl Publication {
    pub(super) fn commit(&mut self) {
        self.committed = true;
    }
}

fn main_baseline(
    db: &Connection,
    task: &str,
    id: &str,
    artifacts: &Path,
) -> Result<crate::snapshot::SnapshotManifest> {
    let root = artifacts.join("snapshots");
    if Path::new(id).file_name().and_then(|name| name.to_str()) != Some(id)
        || !std::fs::symlink_metadata(&root)?.is_dir()
    {
        bail!("Unsafe Main baseline location")
    }
    let (raw, hash): (String, String) = db.query_row(
        "SELECT s.manifest_json,s.manifest_hash FROM snapshots s JOIN attempts a ON a.id=s.attempt_id
         WHERE s.id=?1 AND s.kind='baseline' AND s.complete=1 AND a.task_id=?2",
        params![id, task],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let baseline = serde_json::from_str(&raw)?;
    crate::snapshot::verify_saved(&baseline, &hash, &root.join(id), None)?;
    Ok(baseline)
}

// Keep the original source and ownership checks on both sides of the Git
// inspection. A desktop repair authorizes more work on a rejected candidate.
// Publication, acceptance, Main and mobile requests use their existing paths.
pub(super) struct InspectedRepair {
    workspace: crate::workspace::admission::Inspected,
    source: CandidateSource,
}

#[derive(PartialEq, Eq)]
struct CandidateSource {
    manifest: String,
    policy: String,
    path: String,
    repository: String,
}

fn require_current_action(
    view: &Value,
    task: &str,
    revision: &str,
    gate: &str,
    action: &str,
) -> Result<()> {
    if view["task_id"].as_str() != Some(task)
        || view["revision"].as_str() != Some(revision)
        || !view["actions"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item["gate"] == gate && item["action"] == action)
        })
    {
        bail!("The task, evidence or available actions changed. Refresh and review the decision.")
    }
    Ok(())
}

impl InspectedRepair {
    pub(super) fn read(
        db: &mut Connection,
        command: &HumanCommand,
        bundles: &crate::provider_compatibility::BundleSet,
        artifacts: Option<&Path>,
    ) -> Result<Option<Self>> {
        let HumanCommand::Progression {
            task_id,
            attempt_id,
            expected_version,
            action,
            gate,
            revision,
            accept_saved_bytes: false,
            ..
        } = command
        else {
            return Ok(None);
        };
        if action != "repair" || gate != "code_review" {
            return Ok(None);
        }
        let read = db.transaction()?;
        task_version(&read, task_id, *expected_version)?;
        let view = projection(&read, attempt_id, bundles)?;
        require_current_action(&view, task_id, revision, gate, action)?;
        if view["workspace_mode"] != "isolated_worktree"
            || crate::workspace::reservation::input(&read, task_id)?.is_some()
        {
            return Ok(None);
        }
        let workspace = super::inspect_review_workspace(&read, attempt_id)?;
        let source = candidate_source(&read, &view)?;
        verify_source(
            &read,
            &view,
            &source,
            artifacts.context("Use the service to verify the candidate.")?,
            false,
        )?;
        read.rollback()?;
        Ok(Some(Self { workspace, source }))
    }

    fn recheck(self, tx: &Transaction<'_>, view: &Value, task: &str) -> Result<()> {
        if self.source != candidate_source(tx, view)?
            || crate::workspace::reservation::input(tx, task)?.is_some()
        {
            bail!("The review source changed. Refresh the task before repairing it.")
        }
        validate_workspace_checkout(tx, task, &serde_json::from_str(&self.source.policy)?)
    }
}

fn candidate_source(db: &Connection, v: &Value) -> Result<CandidateSource> {
    let snapshot = &v["candidate"];
    let id = snapshot["snapshot_id"]
        .as_str()
        .context("No saved candidate")?;
    let hash = snapshot["manifest_hash"]
        .as_str()
        .context("Missing snapshot binding")?;
    let task = v["task_id"].as_str().context("Missing task")?;
    db.query_row(
        "SELECT s.manifest_json,w.policy_json,w.path,p.repository_path FROM snapshots s
         JOIN attempts a ON a.id=s.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN projects p ON p.id=t.project_id JOIN workspaces w ON w.attempt_id=a.id AND w.id=s.workspace_id
         JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id AND c.state='running'
         WHERE s.id=?1 AND s.attempt_id=?2 AND t.id=?3 AND s.kind='candidate' AND s.complete=1
           AND s.manifest_hash=?4 AND s.workspace_hash=?4 AND s.original_base=a.base_revision
           AND w.state='ready' AND w.base_revision=a.base_revision AND w.repository_identity=p.repository_identity
           AND c.repository_identity=p.repository_identity AND s.snapshot_base=s.candidate_head",
        params![id,v["attempt_id"].as_str(),task,hash],|r| Ok(CandidateSource {
            manifest: r.get(0)?, policy: r.get(1)?, path: r.get(2)?, repository: r.get(3)?,
        }),
    ).optional()?.context("The candidate no longer belongs to the current workspace.")
}

pub(crate) fn checked_source(
    db: &Connection,
    v: &Value,
    artifacts: &Path,
    allow_drift: bool,
) -> Result<(crate::snapshot::SnapshotManifest, PathBuf, bool)> {
    verify_source(db, v, &candidate_source(db, v)?, artifacts, allow_drift)
}

fn verify_source(
    db: &Connection,
    v: &Value,
    candidate: &CandidateSource,
    artifacts: &Path,
    allow_drift: bool,
) -> Result<(crate::snapshot::SnapshotManifest, PathBuf, bool)> {
    let snapshot = &v["candidate"];
    let id = snapshot["snapshot_id"]
        .as_str()
        .context("No saved candidate")?;
    let hash = snapshot["manifest_hash"]
        .as_str()
        .context("Missing snapshot binding")?;
    let task = v["task_id"].as_str().context("Missing task")?;
    let policy: Value = serde_json::from_str(&candidate.policy)?;
    validate_workspace_checkout(db, task, &policy)?;
    let manifest: crate::snapshot::SnapshotManifest = serde_json::from_str(&candidate.manifest)?;
    let live = crate::workspace::inspect(Path::new(&candidate.path))?;
    let project = crate::workspace::inspect(Path::new(&candidate.repository))?;
    let main = v["workspace_mode"] == "main_checkout";
    if main {
        crate::workspace::require_checkout_environment()?;
        let id = policy["baseline_snapshot_id"]
            .as_str()
            .context("Missing Main baseline")?;
        let baseline = main_baseline(db, task, id, artifacts)?;
        if crate::snapshot::task_changed_paths(&baseline, &manifest)? != manifest.task_changed_paths
        {
            bail!("The Main baseline or changed paths no longer match.")
        }
        if policy["checkout_authorization"]["checkout_root"].as_str() != live.root.to_str() {
            bail!("The original checkout moved. Refresh the task.")
        }
    }
    let input = crate::workspace::reservation::input(db, task)?;
    if let Some(input) = &input {
        let id = policy["baseline_snapshot_id"]
            .as_str()
            .context("Missing selected input baseline.")?;
        let baseline = crate::workspace::overlay::baseline(db, task, id, &input.commit)?;
        let root = artifacts.join("snapshots");
        if uuid::Uuid::parse_str(id)?.to_string() != id || root.canonicalize()? != root {
            bail!("Unsafe selected input baseline location.")
        }
        crate::snapshot::verify_saved(
            &baseline,
            &crate::store::json_hash(&baseline)?,
            &root.join(id),
            None,
        )?;
        crate::snapshot::verify_tree_coverage(&baseline, &project.root)?;
        if main
            || input.commit != manifest.original_base
            || crate::snapshot::clean_candidate_commit(&project, &baseline)?.as_ref()
                != Some(&input.commit)
            || crate::snapshot::task_changed_paths(&baseline, &manifest)?
                != manifest.task_changed_paths
        {
            bail!("The selected input baseline or changed paths no longer match.")
        }
    }
    if manifest.repository_identity != live.identity
        || project.identity != live.identity
        || v["workspace_identity"] != live.identity
        || v["base_revision"] != manifest.original_base
        || snapshot["candidate_head"] != manifest.candidate_head
        || !crate::workspace::is_ancestor(
            &project,
            &manifest.original_base,
            &manifest.candidate_head,
        )?
        || (main
            && (live.root != project.root
                || crate::workspace::checkout_identity(&live)? != policy["checkout_identity"]))
        || (!main
            && (live.root == project.root
                || (input.is_none()
                    && (!manifest.task_changed_paths.is_empty()
                        || manifest.baseline_snapshot_id.is_some()))))
        || json!(manifest.baseline_snapshot_id) != policy["baseline_snapshot_id"]
    {
        bail!("The checkout or original base changed. Review a new snapshot.")
    }
    let root = artifacts.join("snapshots");
    if Path::new(id).file_name().and_then(|name| name.to_str()) != Some(id)
        || !std::fs::symlink_metadata(&root)?.is_dir()
    {
        bail!("Unsafe snapshot location")
    }
    let source = root.join(id);
    crate::snapshot::verify_saved(&manifest, hash, &source, None)?;
    crate::snapshot::verify_tree_coverage(&manifest, &project.root)?;
    let drift = !crate::snapshot::verify_materialized(&manifest, &live.root)?;
    if drift && main {
        bail!("Main changed. Refresh and review a new candidate before accepting.")
    }
    if drift && !allow_drift {
        bail!("The isolated workspace changed. Confirm that you want only the saved files. Later edits will stay in the workspace.")
    }
    Ok((manifest, source, drift))
}

fn prospective_acceptance_outcome(v: &Value) -> &'static str {
    let review = &v["latest_review"];
    let refreshed = v["decisions"].as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item["decision"]["action"] == "refresh"
                && item["effect"]["snapshot_id"] == v["candidate"]["snapshot_id"]
                && item["latest_review"]["id"] == review["id"]
        })
    });
    if !refreshed
        && review["kind"] == "final"
        && review["verdict"] == "approved"
        && review["delivery_state"] == "finished"
        && review["result_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
        && review["candidate_hash"].is_string()
        && review["candidate_hash"] == v["candidate"]["manifest_hash"]
    {
        "accepted_with_exceptions"
    } else {
        "accepted_without_independent_verification"
    }
}

fn accept(
    tx: &Transaction<'_>,
    v: &Value,
    artifacts: &Path,
    saved_only: bool,
    target: &target_admission::Proof,
    publication: &mut Option<Publication>,
    now: &str,
) -> Result<Value> {
    let (manifest, source, drift) = checked_source(tx, v, artifacts, saved_only)?;
    let hash = v["candidate"]["manifest_hash"]
        .as_str()
        .context("Missing hash")?;
    let attempt = v["attempt_id"].as_str().context("Missing attempt")?;
    let existing: Option<(String,String)> = tx.query_row(
        "SELECT id,manifest_json FROM snapshots WHERE attempt_id=?1 AND kind='accepted' AND manifest_hash=?2
           AND complete=1 AND workspace_id=?3 AND workspace_hash=?2 AND original_base=?4
           AND candidate_head=?5 AND snapshot_base=candidate_head",
        params![attempt,hash,v["workspace_id"].as_str(),manifest.original_base,manifest.candidate_head],|r| Ok((r.get(0)?,r.get(1)?)),
    ).optional()?;
    let root = artifacts.join("snapshots");
    let copy_candidate = existing.is_none();
    let accepted = if let Some((id, raw)) = existing {
        if Path::new(&id).file_name().and_then(|n| n.to_str()) != Some(id.as_str())
            || serde_json::from_str::<Value>(&raw)? != json!(manifest)
        {
            bail!("The prior accepted snapshot changed.")
        }
        crate::snapshot::verify_saved(&manifest, hash, &root.join(&id), None)?;
        id
    } else {
        let id = uuid::Uuid::new_v4().to_string();
        let path = root.join(&id);
        std::fs::create_dir(&path)?;
        *publication = Some(Publication {
            path: path.clone(),
            committed: false,
        });
        crate::snapshot::verify_saved(&manifest, hash, &source, Some(&path))?;
        id
    };
    let (_, _, changed) = checked_source(tx, v, artifacts, saved_only)?;
    if blocker(tx, attempt, false)?.is_some() {
        bail!("Workspace ownership changed before acceptance.")
    }
    let owner = crate::workspace::branch::prepare_acceptance(tx, attempt)?;
    if owner.is_some() {
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sealed_local_candidates s
                 WHERE s.attempt_id=?1 AND s.snapshot_id=?2 AND s.candidate_hash=?3
                   AND s.snapshot_id=(SELECT snapshot_id FROM local_review_rounds
                     WHERE attempt_id=?1 ORDER BY rowid DESC LIMIT 1))",
                params![attempt, v["candidate"]["snapshot_id"].as_str(), hash],
                |row| row.get::<_, bool>(0),
            )?,
            "Review the current saved candidate before accepting."
        );
    }
    target.recheck(tx, attempt, TargetStep::Accept)?;
    if copy_candidate {
        if tx.execute(
            "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,
               created_at,original_base,candidate_head,source_role_generation_id,source_settings_revision,
               workspace_id,workspace_hash)
             SELECT ?1,attempt_id,'accepted',snapshot_base,manifest_hash,manifest_json,complete,
               ?2,original_base,candidate_head,source_role_generation_id,source_settings_revision,
               workspace_id,workspace_hash FROM snapshots WHERE id=?3 AND attempt_id=?4 AND complete=1",
            params![accepted,now,v["candidate"]["snapshot_id"].as_str(),attempt],
        )? != 1 {
            bail!("The saved candidate changed before acceptance.")
        }
    }
    tx.execute(
        "UPDATE attempts SET accepted_snapshot_id=?1,candidate_hash=?2,status='done',
        human_acceptance_at=?3,updated_at=?3 WHERE id=?4",
        params![accepted, hash, now, attempt],
    )?;
    tx.execute(
        "UPDATE tasks SET lifecycle='done',attention='none' WHERE id=?1",
        [v["task_id"].as_str()],
    )?;
    tx.execute(
        "UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN
        (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL",
        params![now, attempt],
    )?;
    tx.execute(
        "UPDATE role_generations SET status='stopping',updated_at=?1
        WHERE attempt_id=?2 AND status='running'",
        params![now, attempt],
    )?;
    crate::workspace::branch::accept(tx, attempt, now, owner)?;
    let outcome = prospective_acceptance_outcome(v);
    Ok(json!({"accepted_snapshot_id":accepted,"live_drift":drift || changed,"outcome":outcome}))
}

fn replan(
    tx: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    v: &Value,
    runtime: Option<&crate::trip::CapabilityRuntime>,
    operation: &str,
    note: &str,
    now: &str,
) -> Result<Value> {
    let task = v["task_id"].as_str().context("Missing task")?;
    let attempt = v["attempt_id"].as_str().context("Missing attempt")?;
    let base = v["base_revision"].as_str().context("Missing base")?;
    let snapshot = v["candidate"]["snapshot_id"]
        .as_str()
        .context("Missing snapshot")?;
    let revision = tx.query_row(
        "SELECT configuration_revision FROM attempts WHERE id=?1",
        [attempt],
        |r| r.get(0),
    )?;
    let scope = current_lineage_scope(tx, task, base, revision)?;
    let review = &v["latest_review"];
    let (child, intent) = stage_rework_lineage(
        tx,
        bundles,
        &LineageChild {
            task_id: task,
            parent_attempt_id: attempt,
            operation_id: operation,
            phase: "planning",
            base_revision: base,
            scope: &scope,
            carried_plan_hash: None,
            carry_plan_approval: false,
            accepted_snapshot_id: None,
            source_snapshot_id: snapshot,
            feedback: note,
            continuation_kind: "terminal_replan",
            result_binding: review["result_id"].as_str().unwrap_or(snapshot),
            review_binding: review["id"].as_str(),
        },
        now,
    )?
    .context("Prepare knowledge for the new planning attempt.")?;
    if v["current_policy"] != true
        || tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM trip_attempt_profiles WHERE attempt_id=?1
           AND project_config_revision_id IS NOT ?2)",
            params![child, v["active_config"].as_str()],
            |r| r.get::<_, bool>(0),
        )?
    {
        let root: String = tx.query_row(
            "SELECT repository_path FROM projects p JOIN tasks t
            ON t.project_id=p.id WHERE t.id=?1",
            [task],
            |r| r.get(0),
        )?;
        tx.execute(
            "DELETE FROM trip_attempt_profiles WHERE attempt_id=?1",
            [&child],
        )?;
        crate::trip::bind_attempt_profiles(
            tx,
            task,
            &child,
            Path::new(&root),
            runtime.context("Use the active service to verify the current team.")?,
            now,
        )?;
    }
    crate::trip::require_attempt_writer(tx, bundles, &child)?;
    Ok(
        json!({"child_attempt_id":child,"intent_id":intent,"outcome":"replan_created_pending_quiescence"}),
    )
}

fn reopen_recheck(
    tx: &Transaction<'_>,
    attempt: &str,
    request: &str,
    op: &str,
    now: &str,
) -> Result<()> {
    let round: i64 = tx.query_row(
        "SELECT final_repair_round FROM attempts WHERE id=?1",
        [attempt],
        |r| r.get(0),
    )?;
    crate::review::archive_repair(tx, attempt, round)?;
    let cycle = round
        .checked_add(1)
        .context("Repair history is out of range.")?;
    let detail = json!({"operation_id":op,"prior_request":request,"cycle":cycle});
    if tx.execute(
        "INSERT INTO final_repair_rechecks(attempt_id,task_id,provenance_kind,operation_id,
           request_hash,authorized_task_version,plan_hash,configuration_hash,approved_code_request_id,
           prior_candidate_hash,final_request_id,final_result_id,rejected_code_request_id,rejected_code_result_id,
           reviewer_generation_id,reviewer_session_id,reviewer_settings_revision,reviewer_profile_hash,
           detail_json,state,created_at,updated_at)
         SELECT f.attempt_id,f.task_id,f.provenance_kind,?1,?2,t.version,f.plan_hash,f.configuration_hash,
           f.approved_code_request_id,f.prior_candidate_hash,f.final_request_id,f.final_result_id,
           f.rejected_code_request_id,f.rejected_code_result_id,g.id,s.id,f.reviewer_settings_revision,
           f.reviewer_profile_hash,json_set(?3,'$.reviewer_epoch',s.transcript_epoch),'authorized',?4,?4
         FROM trip_repair_history f JOIN tasks t ON t.id=f.task_id
         JOIN review_requests r ON r.id=f.review_request_id AND r.attempt_id=f.attempt_id
           AND r.settings_revision=f.reviewer_settings_revision AND r.candidate_hash=f.candidate_hash
         JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=f.attempt_id AND g.role='code_reviewer'
         JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id
         WHERE f.attempt_id=?5 AND f.cycle=?6 AND f.state='closed' AND f.review_request_id=?7",
        params![op,json_hash(&detail)?,detail.to_string(),now,attempt,round,request],
    )? != 1 {
        bail!("The last recheck no longer matches its retained reviewer.")
    }
    tx.execute(
        "UPDATE attempts SET final_repair_round=final_repair_round+1 WHERE id=?1",
        [attempt],
    )?;
    Ok(())
}

fn advance(
    tx: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    v: &Value,
    action: &str,
    gate: &str,
    op: &str,
    now: &str,
) -> Result<()> {
    let attempt = v["attempt_id"].as_str().context("Missing attempt")?;
    crate::scheduler::run_controls::reacquire(tx, attempt)?;
    let plan = &v["plan"];
    let review = &v["latest_review"];
    let hash = v["candidate"]["manifest_hash"].as_str();
    if matches!(
        gate,
        "code_review" | "checks" | "final_review" | "manager_handoff" | "final_repair"
    ) && crate::workspace::branch::managed(tx, attempt)?
    {
        let sealed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sealed_local_candidates WHERE attempt_id=?1 AND candidate_hash=?2)",
            params![attempt,hash],|row|row.get(0))?;
        if !sealed {
            bail!("Finish the local review commit before continuing.")
        }
    }
    let phase = match (action, gate) {
        ("waive", "exploration" | "checks") => v["phase"].as_str().context("Missing phase")?,
        ("waive" | "review", "plan_review") => {
            if !plan_checks_match(v) {
                bail!("The required checks changed. Request a revised plan before continuing.")
            }
            if action == "waive" && tx.execute("UPDATE trip_structured_plans SET approved_at=?1
                    WHERE attempt_id=?2 AND id=?3 AND plan_hash=?4 AND approved_at IS NULL
                      AND implementation_authorized_at IS NULL AND workflow_id=?5 AND profile_revision_id=?6",
                    params![now,attempt,plan["id"].as_str(),plan["hash"].as_str(),
                        crate::workflow_resources::WORKFLOW_VERSION,v["active_config"].as_str()])? != 1 {
                bail!("Refresh the structured plan before approving it.")
            }
            tx.execute(
                "UPDATE attempts SET plan_hash=?1,structured_plan_id=?2,plan_approved_at=?3
                WHERE id=?4",
                params![
                    plan["hash"].as_str(),
                    plan["id"].as_str(),
                    (action == "waive").then_some(now),
                    attempt
                ],
            )?;
            if action == "review" {
                "plan_review"
            } else {
                "awaiting_implementation_authorization"
            }
        }
        ("repair", "plan_review") => {
            crate::store::record_plan_rejection(
                tx,
                attempt,
                review["id"].as_str().context("Missing plan review")?,
                plan["hash"].as_str().context("Missing plan")?,
                review["verdict"].as_str().context("Missing verdict")?,
                review["feedback"].as_str().unwrap_or_default(),
                now,
            )?;
            tx.execute(
                "UPDATE attempts SET plan_hash=NULL,structured_plan_id=NULL,plan_approved_at=NULL
                WHERE id=?1",
                [attempt],
            )?;
            "planning"
        }
        ("review", "code_review") => "code_review",
        ("waive", "code_review") => "checks",
        ("review", "final_review") => "final_review",
        ("waive", "final_review" | "manager_handoff" | "final_repair") => "exception_review",
        ("repair", "code_review") => "implementation",
        ("repair", "final_repair") => {
            if !repair_available(tx, attempt)? {
                bail!("Authorize another repair and allow two review deliveries.")
            }
            let request = review["id"].as_str().context("Missing prior review")?;
            if review["kind"] == "code" {
                reopen_recheck(tx, attempt, request, op, now)?;
            } else {
                tx.execute(
                    "UPDATE attempts SET candidate_hash=?1 WHERE id=?2",
                    params![hash, attempt],
                )?;
                if !crate::review::try_begin_normal_final_repair(
                    tx,
                    Some(bundles),
                    attempt,
                    request,
                    review["result_id"]
                        .as_str()
                        .context("Missing final result")?,
                    now,
                )? {
                    bail!(
                        "The original reviewer is unavailable. Review the task before continuing."
                    )
                }
            }
            if let crate::review::RecheckBinding::Held(reason) =
                crate::review::final_repair_code_review_binding(tx, Some(bundles), attempt, None)?
            {
                bail!("Resolve the retained reviewer binding first. {reason}")
            }
            "implementation"
        }
        _ => bail!("Refresh the available actions."),
    };
    tx.execute(
        "UPDATE attempts SET phase=?1,status=?2,
           candidate_hash=CASE WHEN ?3 THEN NULL WHEN ?4 THEN ?5 ELSE candidate_hash END,
           accepted_snapshot_id=CASE WHEN ?3 OR ?4 THEN NULL ELSE accepted_snapshot_id END,
           updated_at=?6 WHERE id=?7",
        params![
            phase,
            if phase == "exception_review" {
                "needs_input"
            } else {
                "running"
            },
            action == "repair",
            matches!(gate, "code_review" | "final_review" | "final_repair"),
            hash,
            now,
            attempt
        ],
    )?;
    tx.execute(
        "UPDATE tasks SET attention=?1 WHERE id=?2",
        params![
            if phase == "exception_review" {
                "needs_input"
            } else {
                "none"
            },
            v["task_id"].as_str()
        ],
    )?;
    tx.execute(
        "UPDATE controls SET state='superseded',updated_at=?1
        WHERE attempt_id=?2 AND kind='transition_proposal' AND state='proposed'",
        params![now, attempt],
    )?;
    Ok(())
}

pub(super) fn replace_reviewer(
    tx: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    command: &HumanCommand,
    artifacts: &Path,
    inherited: gate::inherited::Inspection,
    now: &str,
) -> Result<OperationResult> {
    let HumanCommand::ReplaceReviewer {
        operation_id,
        task_id,
        attempt_id,
        expected_version,
        revision,
        failed_request_id,
        reason,
        handoff_hash,
        consent_hash,
        note,
    } = command
    else {
        bail!("Expected a reviewer replacement.")
    };
    if note.trim().is_empty()
        || note.len() > 4096
        || note.contains('\0')
        || operation_id.len() > 128
        || failed_request_id.len() > 128
        || revision.len() != 64
        || handoff_hash.len() != 64
        || consent_hash.len() != 64
    {
        bail!("Use the inspected replacement and include a reason of 1 to 4096 bytes.")
    }
    task_version(tx, task_id, *expected_version)?;
    let view = projection(tx, attempt_id, bundles)?;
    let action = view["actions"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["action"] == "replace_reviewer")
        })
        .context("A fresh reviewer is unavailable. Refresh the task.")?;
    let offer: crate::review::replacement::Offer =
        serde_json::from_value(action["replacement"].clone())?;
    if view["task_id"] != task_id.as_str()
        || view["revision"] != revision.as_str()
        || offer.failed_request_id != *failed_request_id
        || offer.reason != *reason
        || offer.handoff_hash != *handoff_hash
        || offer.consent_hash != *consent_hash
    {
        bail!("The failed request or its handoff changed. Review the current replacement.")
    }
    checked_source(tx, &view, artifacts, false)?;
    inherited.recheck(tx, bundles, attempt_id)?;
    crate::scheduler::run_controls::reacquire(tx, attempt_id)?;
    let request_id = crate::review::replacement::reserve(tx, &offer, operation_id, now)?;
    bump_task(tx, task_id, *expected_version, now)?;
    let effect = crate::review::replacement::ReplacementReceipt {
        version: 1,
        outcome: "reviewer_replacement_reserved",
        request_id,
        replacement: offer,
    };
    record_decision(tx, command, &view, serde_json::to_value(effect)?, now)
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    command: &HumanCommand,
    runtime: Option<&crate::trip::CapabilityRuntime>,
    artifacts: Option<&Path>,
    inspected_repair: Option<InspectedRepair>,
    target: Option<&target_admission::Proof>,
    publication: &mut Option<Publication>,
    now: &str,
) -> Result<OperationResult> {
    let HumanCommand::Progression {
        operation_id,
        task_id,
        attempt_id,
        expected_version,
        revision,
        gate,
        action,
        additional,
        delivery_cap,
        accept_saved_bytes,
        note,
    } = command
    else {
        bail!("Expected a human progression decision.")
    };
    if note.trim().is_empty()
        || note.len() > 4096
        || note.contains('\0')
        || (*accept_saved_bytes && !matches!(action.as_str(), "accept" | "replan"))
        || (delivery_cap.is_some()
            && matches!(
                action.as_str(),
                "waive" | "accept" | "revoke" | "retire" | "refresh" | "adopt"
            ))
    {
        bail!("Check the decision scope and include a reason of 1 to 4096 bytes.")
    }
    task_version(tx, task_id, *expected_version)?;
    let view = projection(tx, attempt_id, bundles)?;
    require_current_action(&view, task_id, revision, gate, action)?;
    if *accept_saved_bytes && view["workspace_mode"] == "main_checkout" {
        bail!("Main must match the selected candidate. Refresh Main before continuing.")
    }
    if view["current_policy"] != true
        && !matches!(action.as_str(), "replan" | "fresh_plan")
        && (*additional != 0 || delivery_cap.is_some())
    {
        bail!("Adopt the current workflow before changing review limits.")
    }
    if !matches!(
        action.as_str(),
        "accept" | "replan" | "fresh_plan" | "revoke" | "retire" | "refresh" | "adopt"
    ) {
        super::recheck_review_workspace(
            tx,
            attempt_id,
            inspected_repair.as_ref().map(|repair| &repair.workspace),
        )?;
    }
    if matches!(action.as_str(), "review" | "repair" | "waive") {
        if gate == "plan_review" {
            let id = view["plan"]["snapshot_id"]
                .as_str()
                .context("Missing saved plan")?;
            let root = artifacts
                .context("Use the service to verify the saved plan.")?
                .join("snapshots");
            let path = root.join(id);
            if path.parent() != Some(root.as_path())
                || !std::fs::symlink_metadata(&path)?.is_dir()
                || !std::fs::symlink_metadata(path.join("plan.md"))?.is_file()
                || view["plan"]["hash"]
                    != hex::encode(Sha256::digest(std::fs::read(path.join("plan.md"))?))
            {
                bail!("The saved plan changed. Review the current plan.")
            }
        } else if let Some(inspection) = inspected_repair {
            ensure!(
                action == "repair" && gate == "code_review",
                "Invalid repair inspection"
            );
            inspection.recheck(tx, &view, task_id)?;
        } else if gate != "exploration" {
            checked_source(
                tx,
                &view,
                artifacts.context("Use the service to verify the candidate.")?,
                false,
            )?;
        }
    }
    if action == "replan" {
        checked_source(
            tx,
            &view,
            artifacts.context("Use the service to verify the planning source.")?,
            *accept_saved_bytes,
        )?;
    }
    if let Some(step) = target_admission::progression_step(action, gate) {
        if action == "review" {
            target_admission::review(target, tx, attempt_id, step)?;
        } else if step != TargetStep::Accept {
            target_admission::recheck(target, tx, attempt_id, step)?;
        }
    }
    if gate == "plan_review" && matches!(action.as_str(), "review" | "repair" | "waive") {
        tx.execute(
            "UPDATE guidance_messages SET state='cancelled',reason='human_plan_decision'
            WHERE attempt_id=?1 AND state='queued' AND reason IN
            ('engine_plan_rejection_notice','engine_plan_rejection_notice_blocked_hold')",
            [attempt_id],
        )?;
    }
    change_capacity(tx, &view, action, gate, *additional, *delivery_cap)?;
    let effect = match action.as_str() {
        "adopt" => {
            crate::operations::require_schedule_member_effects_quiescent_in(tx, attempt_id)?;
            tx.execute(
                "UPDATE attempts SET legacy_migration_required=0,updated_at=?1 WHERE id=?2",
                params![now, attempt_id],
            )?;
            crate::trip::require_attempt_ready(tx, attempt_id, None)?;
            json!({"outcome":"policy_adopted"})
        }
        "refresh" => refresh_main(
            tx,
            &view,
            artifacts.context("Use the service to refresh Main.")?,
            publication,
            now,
        )?,
        "retire" if view["unlaunched_request"].is_string() => {
            if tx.execute(
                "UPDATE review_requests SET delivery_state='abandoned',
                ambiguity_state='proven_nondelivery',updated_at=?1
                WHERE id=?2 AND attempt_id=?3 AND delivery_state='reserved' AND session_id IS NULL",
                params![now, view["unlaunched_request"].as_str(), attempt_id],
            )? != 1
            {
                bail!("The review already started. Check its status.")
            }
            tx.execute(
                "UPDATE tasks SET attention='needs_input' WHERE id=?1",
                [task_id],
            )?;
            json!({"outcome":"reservation_retired"})
        }
        "retire" => {
            let request = view["unanswered_request"]
                .as_str()
                .context("Missing review request")?;
            if crate::review::close_unanswered_final_repair_recheck(tx, attempt_id, now)?.is_none()
            {
                if tx.execute(
                    "UPDATE review_requests SET delivery_state='abandoned',updated_at=?1
                    WHERE id=?2 AND attempt_id=?3 AND delivery_state='delivered'",
                    params![now, request, attempt_id],
                )? != 1
                {
                    bail!("The reviewer state changed. Refresh the task.")
                }
                tx.execute(
                    "UPDATE tasks SET attention='needs_input' WHERE id=?1",
                    [task_id],
                )?;
            } else {
                // The existing recheck closure already advanced the task version.
                return record_decision(
                    tx,
                    command,
                    &view,
                    json!({"outcome":"review_retired"}),
                    now,
                );
            }
            json!({"outcome":"review_retired"})
        }
        "accept" => accept(
            tx,
            &view,
            artifacts.context("Use the service to accept saved files.")?,
            *accept_saved_bytes,
            target.context(gate::Held)?,
            publication,
            now,
        )?,
        "replan" => {
            let staged = replan(tx, bundles, &view, runtime, operation_id, note, now)?;
            if *additional > 0 {
                let child = staged["child_attempt_id"]
                    .as_str()
                    .context("Missing planning child")?;
                extend_review_budget(
                    tx,
                    task_id,
                    child,
                    expected_version + 1,
                    "plan",
                    *additional,
                )?;
            }
            staged
        }
        "fresh_plan" => {
            crate::operations::require_schedule_member_effects_quiescent_in(tx, attempt_id)?;
            crate::workspace::branch::require_fresh_plan(tx, attempt_id)?;
            task_access::end_for_child_in(tx, attempt_id)?;
            tx.execute(
                "UPDATE attempts SET status='cancelled',updated_at=?1 WHERE id=?2",
                params![now, attempt_id],
            )?;
            tx.execute("UPDATE claims SET state='cancelled',updated_at=?1 WHERE attempt_id=?2 AND state='running'",
                params![now,attempt_id])?;
            tx.execute(
                "UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN
                (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL",
                params![now, attempt_id],
            )?;
            tx.execute(
                "UPDATE tasks SET lifecycle='backlog',attention='none',ready_at=NULL WHERE id=?1",
                [task_id],
            )?;
            json!({"outcome":"queue_required_without_file_carryover"})
        }
        "review" | "waive" | "repair" => {
            advance(tx, bundles, &view, action, gate, operation_id, now)?;
            json!({"outcome":action})
        }
        "grant" | "until_approved" | "set_cap" | "revoke" => {
            if view["attention"] == "none"
                && matches!(
                    view["phase"].as_str(),
                    Some("code_review" | "final_review" | "plan_review")
                )
            {
                tx.execute(
                    "UPDATE tasks SET attention='needs_input' WHERE id=?1",
                    [task_id],
                )?;
            }
            json!({"outcome":"capacity_updated"})
        }
        _ => bail!("Unknown workflow decision."),
    };
    if action != "replan" {
        bump_task(tx, task_id, *expected_version, now)?;
    }
    record_decision(tx, command, &view, effect, now)
}

fn record_decision(
    tx: &Transaction<'_>,
    command: &HumanCommand,
    view: &Value,
    effect: Value,
    now: &str,
) -> Result<OperationResult> {
    let (operation_id, task_id, attempt_id, action, gate, expected_version) = match command {
        HumanCommand::Progression {
            operation_id,
            task_id,
            attempt_id,
            action,
            gate,
            expected_version,
            ..
        } => (
            operation_id,
            task_id,
            attempt_id,
            action.as_str(),
            gate.as_str(),
            expected_version,
        ),
        HumanCommand::ReplaceReviewer {
            operation_id,
            task_id,
            attempt_id,
            expected_version,
            ..
        } => {
            let gate = view["actions"]
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .find(|item| item["action"] == "replace_reviewer")
                })
                .and_then(|action| action["gate"].as_str())
                .context("Missing reviewer replacement gate")?;
            (
                operation_id,
                task_id,
                attempt_id,
                "replace_reviewer",
                gate,
                expected_version,
            )
        }
        _ => bail!("Missing human decision."),
    };
    let detail = json!({"decision":command,"actor":"human_control","at":now,
        "policy":view["workflow_version"],"policy_hash":view["workflow_hash"],
        "base_revision":view["base_revision"],"candidate":view["candidate"],
        "plan_hash":view["plan"]["hash"],"latest_review":view["latest_review"],
        "checks_revision":view["checks_revision"],"checks":view["checks"],"selected_checks":view["selected_checks"],
        "explorer":view["explorer"],"explorer_scope":view["explorer_scope"],
        "spent":view["spent"],"reserved":view["reserved"],
        "budgets":view["budgets"],"effect":effect});
    tx.execute("INSERT INTO trip_progression_decisions(operation_id,task_id,attempt_id,action,gate,detail_json,created_at)
        VALUES(?1,?2,?3,?4,?5,?6,?7)",params![operation_id,task_id,attempt_id,action,gate,detail.to_string(),now])?;
    let mut applied = result(
        operation_id,
        "task",
        task_id.clone(),
        Some(expected_version + 1),
        effect["outcome"]
            .as_str()
            .context("Missing decision outcome")?,
    );
    applied.detail = detail;
    Ok(applied)
}

fn explorer_question(question: Option<&str>) -> String {
    const MAX_CHARS: usize = 512;
    let text = question
        .unwrap_or_default()
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
        .take(MAX_CHARS)
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() {
        return "No question was recorded.".into();
    }
    let mut chars = text.chars();
    let mut preview: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        preview.pop();
        preview.push('…');
    }
    preview
}

pub(crate) struct ExplorerObligation {
    pub id: String,
    pub generation: Option<String>,
    pub quiesce: bool,
}

pub(crate) fn explorer_obligation(
    db: &Connection,
    attempt: &str,
) -> Result<Option<ExplorerObligation>> {
    // A live turn owns the slot until it stops, even after a report or waiver.
    let mut statement = db.prepare(
        "SELECT d.id,d.role_generation_id,d.outcome_json IS NOT NULL,
            COALESCE(g.status IN ('launch_reserved','running','stopping'),0)
              OR EXISTS(SELECT 1 FROM sessions s WHERE s.role_generation_id=g.id
                AND (s.status IN ('launch_reserved','running','stopping','recovery_required')
                  OR (s.status='exited' AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)!=1))) AS live
         FROM trip_explorer_decisions d JOIN attempts a ON a.id=d.attempt_id
         LEFT JOIN role_generations g ON g.id=d.role_generation_id
         WHERE d.attempt_id=?1 AND d.activated=1 AND d.candidate_hash IS a.candidate_hash
           AND (d.outcome_json IS NULL OR live)
         ORDER BY live DESC,d.created_at DESC,d.id DESC",
    )?;
    let mut rows = statement.query([attempt])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let settled = row.get::<_, bool>(2)? || waived(db, attempt, "exploration", &id)?;
        if !settled || row.get::<_, bool>(3)? {
            return Ok(Some(ExplorerObligation {
                id,
                generation: row.get(1)?,
                quiesce: settled,
            }));
        }
    }
    Ok(None)
}

pub(crate) fn pending_explorer(
    db: &Connection,
    attempt: &str,
) -> Result<Option<(String, Option<String>)>> {
    Ok(explorer_obligation(db, attempt)?
        .filter(|decision| !decision.quiesce)
        .map(|decision| (decision.id, decision.generation)))
}

pub(crate) fn waived(db: &Connection, attempt: &str, gate: &str, subject: &str) -> Result<bool> {
    if !installed(db)? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_progression_decisions d JOIN attempts a ON a.id=d.attempt_id
         WHERE d.attempt_id=?1 AND d.gate=?2 AND d.action='waive'
           AND CASE ?2 WHEN 'exploration' THEN json_extract(d.detail_json,'$.explorer')=?3
             WHEN 'plan_review' THEN json_extract(d.detail_json,'$.plan_hash')=?3
             ELSE json_extract(d.detail_json,'$.candidate.manifest_hash')=?3
              AND json_extract(d.detail_json,'$.checks_revision')=a.selected_checks_revision
              AND json_extract(d.detail_json,'$.latest_review.id') IS ?4
              AND json_extract(d.detail_json,'$.candidate.freeze_id') IS
                  (SELECT id FROM freeze_intents WHERE attempt_id=a.id AND kind='candidate'
                    AND state='complete' ORDER BY rowid DESC LIMIT 1) END)",
        params![attempt,gate,subject,gate::latest_relevant(db, attempt, None)?],|r| r.get(0),
    )?)
}

// Refresh is a separate inspection decision. It cannot complete the task or
// attach any earlier reviewer, check, or manager result to changed Main files.
fn refresh_main(
    tx: &Transaction<'_>,
    v: &Value,
    artifacts: &Path,
    publication: &mut Option<Publication>,
    now: &str,
) -> Result<Value> {
    let attempt = v["attempt_id"].as_str().context("Missing attempt")?;
    let task = v["task_id"].as_str().context("Missing task")?;
    let (path, policy, base, identity): (String, String, String, String) = tx.query_row(
        "SELECT w.path,w.policy_json,a.base_revision,p.repository_identity FROM attempts a
         JOIN workspaces w ON w.attempt_id=a.id AND w.base_revision=a.base_revision
         JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
         WHERE a.id=?1 AND w.state='ready' AND w.repository_identity=p.repository_identity
           AND EXISTS(SELECT 1 FROM claims c WHERE c.attempt_id=a.id AND c.task_id=t.id
             AND c.repository_identity=p.repository_identity AND c.state='running')",
        [attempt],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let policy: Value = serde_json::from_str(&policy)?;
    crate::workspace::require_checkout_environment()?;
    validate_workspace_checkout(tx, task, &policy)?;
    let mut repository = crate::workspace::inspect(Path::new(&path))?;
    if policy["checkout_identity"] != crate::workspace::checkout_identity(&repository)?
        || repository.identity != identity
        || repository.root.to_str() != Some(path.as_str())
        || policy["checkout_authorization"]["checkout_root"] != path
    {
        bail!("The original checkout moved. Inspect the workspace before continuing.")
    }
    let baseline = policy["baseline_snapshot_id"]
        .as_str()
        .context("Missing Main baseline")?;
    let original = main_baseline(tx, task, baseline, artifacts)?;
    repository.head = base;
    let root = artifacts.join("snapshots");
    crate::snapshot::require_artifacts_excluded(&repository.root, &root)?;
    let id = uuid::Uuid::new_v4().to_string();
    let destination = root.join(&id);
    std::fs::create_dir(&destination)?;
    *publication = Some(Publication {
        path: destination.clone(),
        committed: false,
    });
    let (mut manifest, _) = crate::snapshot::capture(&repository, &repository.root, &destination)?;
    manifest.task_changed_paths = crate::snapshot::task_changed_paths(&original, &manifest)?;
    manifest.baseline_snapshot_id = Some(baseline.into());
    let hash = crate::snapshot::write_manifest(&manifest, &destination)?;
    crate::snapshot::verify_saved(&manifest, &hash, &destination, None)?;
    if !crate::snapshot::verify_materialized(&manifest, &repository.root)?
        || crate::workspace::checkout_identity(&repository)? != policy["checkout_identity"]
    {
        bail!("Main changed while saving the candidate. Refresh again.")
    }
    if v["candidate"]["manifest_hash"] == hash {
        bail!("Main still matches the saved version. Review that candidate.")
    }
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT id,manifest_json FROM snapshots WHERE attempt_id=?1 AND kind='candidate'
           AND manifest_hash=?2 AND complete=1 AND workspace_id=?3 AND workspace_hash=?2
           AND original_base=?4 AND candidate_head=?5 AND snapshot_base=candidate_head",
            params![
                attempt,
                hash,
                v["workspace_id"].as_str(),
                manifest.original_base,
                manifest.candidate_head
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let id = if let Some((saved, raw)) = existing {
        if Path::new(&saved).file_name().and_then(|n| n.to_str()) != Some(saved.as_str())
            || serde_json::from_str::<Value>(&raw)? != json!(manifest)
        {
            bail!("The previous Main snapshot changed. Inspect the saved files.")
        }
        crate::snapshot::verify_saved(&manifest, &hash, &root.join(&saved), None)?;
        // Drop only the unpublished duplicate created by this refresh.
        drop(publication.take());
        saved
    } else {
        tx.execute(
            "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,
            complete,created_at,original_base,candidate_head,workspace_id,workspace_hash)
            VALUES(?1,?2,'candidate',?3,?4,?5,1,?6,?7,?3,?8,?4)",
            params![
                id,
                attempt,
                manifest.snapshot_base,
                hash,
                serde_json::to_string(&manifest)?,
                now,
                manifest.original_base,
                v["workspace_id"].as_str()
            ],
        )?;
        id
    };
    tx.execute("INSERT INTO freeze_intents(id,attempt_id,kind,state,result_snapshot_id,created_at,updated_at)
        VALUES(?1,?2,'candidate','complete',?3,?4,?4)",
        params![uuid::Uuid::new_v4().to_string(),attempt,id,now])?;
    tx.execute(
        "UPDATE attempts SET candidate_hash=?1,accepted_snapshot_id=NULL,phase='exception_review',
        status='needs_input',updated_at=?2 WHERE id=?3",
        params![hash, now, attempt],
    )?;
    tx.execute(
        "UPDATE tasks SET attention='needs_input' WHERE id=?1",
        [task],
    )?;
    Ok(json!({"outcome":"inspect_refreshed_main","snapshot_id":id,"manifest_hash":hash}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_plan_requires_the_same_required_checks() {
        let mut view = json!({
            "plan":{"body":{"verification_matrix":[{"check_id":"A"}]}},
            "selected_checks":[["A",2,1],["B",2,0]]
        });
        assert!(plan_checks_match(&view));
        view["selected_checks"] = json!([["B", 3, 1]]);
        assert!(!plan_checks_match(&view));
    }

    #[test]
    fn refreshed_publication_does_not_restore_an_earlier_approval() {
        let mut view = json!({
            "candidate":{"snapshot_id":"A","manifest_hash":"same"},
            "latest_review":{"id":"final","kind":"final","candidate_hash":"same",
                "verdict":"approved","delivery_state":"finished"}
        });
        assert_eq!(
            prospective_acceptance_outcome(&view),
            "accepted_without_independent_verification"
        );
        view["latest_review"]["result_id"] = json!("consumed-final-result");
        assert_eq!(
            prospective_acceptance_outcome(&view),
            "accepted_with_exceptions"
        );
        view["decisions"] = json!([{
            "decision":{"action":"refresh"},"effect":{"snapshot_id":"A"},"latest_review":{"id":"final"}
        }]);
        assert_eq!(
            prospective_acceptance_outcome(&view),
            "accepted_without_independent_verification"
        );
    }

    #[test]
    fn waived_explorer_loses_dispatch_and_resume_authority() -> Result<()> {
        use crate::server::web_operation_tests::server_test_application;
        let (root, app, _, explorer) = server_test_application();
        let db = app.store.lock()?;
        db.execute(
            "INSERT INTO trip_explorer_decisions(id,attempt_id,stage,census_json,trigger,activated,
                limits_json,role_generation_id,created_at)
             VALUES('decision','attempt','final','{}','final',1,'{}',?1,'now')",
            [&explorer.role_generation_id],
        )?;
        assert!(pending_explorer(&db, "attempt")?.is_some());
        db.execute(
            "INSERT INTO trip_progression_decisions(operation_id,task_id,attempt_id,action,gate,detail_json,created_at)
             VALUES('waiver','task','attempt','waive','exploration',json_object('explorer','decision'),'now')",
            [],
        )?;
        db.execute(
            "INSERT INTO trip_explorer_decisions(id,attempt_id,stage,census_json,trigger,activated,
                limits_json,created_at) VALUES('rescue','attempt','rescue','{}','rescue',1,'{}','earlier')",
            [],
        )?;
        assert!(pending_explorer(&db, "attempt")?.is_none());
        db.execute_batch(
            "UPDATE sessions SET status='exited',exit_json=json_object('process_group_quiescent',1);
             UPDATE role_generations SET status='exited';",
        )?;
        assert_eq!(
            pending_explorer(&db, "attempt")?,
            Some(("rescue".into(), None))
        );
        let bundles = crate::provider_compatibility::BundleSet::embedded();
        assert_eq!(projection(&db, "attempt", &bundles)?["explorer"], "rescue");
        assert!(crate::store::require_restart_role_authority(
            &db,
            "attempt",
            &explorer.role_generation_id
        )
        .is_err());
        drop(db);
        drop(app);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
