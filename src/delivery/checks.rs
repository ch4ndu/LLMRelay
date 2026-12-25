use super::*;

pub(super) fn evidence(db: &Connection, t: &Request) -> Result<(String, Vec<String>)> {
    let family: String = db.query_row(
        "SELECT coalesce(b.family,'trip') FROM attempts a
        LEFT JOIN workflow_run_bindings b ON b.attempt_id=a.id WHERE a.id=?1",
        [&t.attempt_id],
        |r| r.get(0),
    )?;
    let single = family == "single_agent";
    if single {
        let profile = crate::store::single_agent_profile_binding_hash(db, &t.attempt_id)?;
        let (binding,revision):(String,i64)=db.query_row(
        "SELECT b.id,b.selected_check_revision FROM workflow_result_acceptances x JOIN workflow_result_bindings b
         ON b.id=x.result_binding_id AND b.state='accepted' AND x.decision='accepted'
         AND x.candidate_hash=b.candidate_hash AND x.criteria_hash=b.criteria_hash
         AND x.profile_binding_hash=b.profile_binding_hash
         JOIN workflow_run_bindings run ON run.attempt_id=b.attempt_id AND x.definition_hash=run.definition_hash
         AND run.definition_state='available' AND b.profile_binding_hash=?4
         JOIN execution_bindings e ON e.attempt_id=b.attempt_id AND e.role_generation_id=b.role_generation_id
         JOIN workflow_run_profiles rp ON rp.attempt_id=b.attempt_id AND rp.slot_key=e.slot_key
           AND rp.policy_hash=e.policy_hash AND rp.session_contract=e.session_contract
         JOIN profile_admissions pa ON pa.id=rp.admission_id AND pa.state='activated'
           AND pa.profile_revision_id=rp.profile_revision_id AND pa.execution_config_revision_id=run.execution_config_revision_id
         AND json_extract(x.check_receipts_json,'$.execution_config_hash') IS run.execution_config_hash
         WHERE b.attempt_id=?1 AND b.candidate_hash=?2 AND b.snapshot_id=?3
         AND json_array_length(x.check_receipts_json,'$.check_runs')=(SELECT count(*) FROM workflow_check_selections
            WHERE attempt_id=b.attempt_id AND revision=b.selected_check_revision)",
            params![t.attempt_id,t.candidate_hash,t.snapshot_id,profile],|row|Ok((row.get(0)?,row.get(1)?)))?;
        let checks = crate::workflow::accepted_check_evidence(
            db,
            &t.attempt_id,
            &binding,
            &t.candidate_hash,
            revision,
        )?;
        let selected: usize = db.query_row(
            "SELECT count(*) FROM workflow_check_selections WHERE attempt_id=?1 AND revision=?2",
            params![t.attempt_id, revision],
            |r| r.get(0),
        )?;
        ensure!(
            selected <= 64
                && checks.len() == selected
                && checks.iter().all(|c| c.latest_run_passed == Some(true)),
            "Check the accepted Single agent verification results."
        );
        let ids = checks
            .into_iter()
            .map(|c| c.latest_run_id.context("Missing check receipt."))
            .collect::<Result<Vec<_>>>()?;
        return Ok((family, ids));
    }
    let approved = {
        ensure!(family == "trip", "Unsupported workflow.");
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN trip_conformance_receipts c
         ON c.attempt_id=a.id AND c.revision=a.manager_conformance_revision AND c.candidate_hash=?2
         WHERE a.id=?1 AND a.accepted_snapshot_id=?3)
         AND NOT EXISTS(SELECT 1 FROM trip_progression_decisions WHERE attempt_id=?1 AND action='waive')
         AND NOT EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=?1 AND required=1 AND state!='yielded')
         AND (SELECT count(DISTINCT r.review_kind) FROM review_requests r
            JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=r.role_generation_id
            JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=r.attempt_id
            WHERE r.attempt_id=?1 AND r.candidate_hash=?2 AND r.delivery_state='finished'
              AND r.verdict='approved' AND r.ambiguity_state='none'
              AND ((r.review_kind='final' AND g.role='final_verifier') OR (r.review_kind='code' AND g.role='code_reviewer'))
              AND r.rowid=(SELECT max(v.rowid) FROM review_requests v WHERE v.attempt_id=?1
                AND v.candidate_hash=?2 AND v.review_kind=r.review_kind))=2"
    };
    ensure!(
        db.query_row(
            approved,
            params![t.attempt_id, t.candidate_hash, t.snapshot_id],
            |r| r.get::<_, bool>(0)
        )?,
        "The accepted revision lacks complete review evidence."
    );
    let mut stmt=db.prepare("WITH selected AS (
        SELECT s.check_id,s.revision FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
        WHERE a.id=?1 AND s.required=1 AND s.revision=a.selected_checks_revision)
        SELECT c.id FROM selected s LEFT JOIN check_runs c ON c.id=(SELECT id FROM check_runs
        WHERE attempt_id=?1 AND check_id=s.check_id AND candidate_hash=?2
        ORDER BY created_at DESC,rowid DESC LIMIT 1) AND c.selected_check_revision=s.revision
        AND c.status='finished' AND c.exit_code=0 AND c.freshness_state='current' AND c.inputs_hash IS NOT NULL
        ORDER BY s.check_id LIMIT 65")?;
    let ids = stmt
        .query_map(params![t.attempt_id, t.candidate_hash], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("Run the required checks for this revision.")?;
    ensure!(
        !ids.is_empty() && ids.len() <= 64,
        "Check the required verification results."
    );
    Ok((family, ids))
}
