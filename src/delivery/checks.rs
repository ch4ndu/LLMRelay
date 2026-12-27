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
    ensure!(
        crate::checks::trip_checks_passed(db, &t.attempt_id, &t.candidate_hash)?,
        "Review the current checks before delivery."
    );
    let mut stmt=db.prepare(&format!("WITH selected AS (
        SELECT s.check_id,s.revision FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
        WHERE a.id=?1 AND s.required=1 AND s.revision=a.selected_checks_revision)
        SELECT c.id FROM selected s LEFT JOIN check_runs c ON c.id=(SELECT c.id FROM check_runs c
        WHERE attempt_id=?1 AND check_id=s.check_id AND candidate_hash=?2
        AND c.selected_check_revision=s.revision {})
        AND ({})
        ORDER BY s.check_id LIMIT 65", crate::checks::effective_run_order(), crate::checks::trip_pass_sql()))?;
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

#[test]
fn trip_delivery_requires_inputs_on_the_effective_run() -> Result<()> {
    let (root, _cleanup) = crate::checks::temp_root("delivery-check-inputs");
    let app = crate::checks::sealed_check(&root, false, "/usr/bin/true", "reusable")?;
    let db = app.store.admission_connection()?;
    let result = app.checks.run_selected("a", "local")?;
    let first = result["check_id"].as_str().unwrap();
    let candidate = result["candidate_hash"].as_str().unwrap();
    // Preserve the older passing row while the newer receipt loses just
    // its input hash. Exercise only the local delivery evidence reader.
    db.execute("INSERT INTO check_runs(id,attempt_id,candidate_hash,check_id,selected_check_revision,
            executable,arguments_json,cwd,status,launch_state,exit_code,freshness_state,inputs_hash,created_at,finished_at)
        SELECT 'latest',attempt_id,candidate_hash,check_id,selected_check_revision,
            executable,arguments_json,cwd,status,launch_state,exit_code,freshness_state,inputs_hash,created_at,finished_at
        FROM check_runs WHERE id=?1", [first])?;
    let snapshot: String = db.query_row(
        "SELECT snapshot_id FROM sealed_local_candidates
        WHERE attempt_id='a' AND candidate_hash=?1",
        [candidate],
        |row| row.get(0),
    )?;
    db.execute(
        "UPDATE attempts SET manager_conformance_revision=1,accepted_snapshot_id=?1 WHERE id='a'",
        [&snapshot],
    )?;
    db.execute(
        "INSERT INTO trip_conformance_receipts(id,attempt_id,revision,candidate_hash,config_hash,
            acceptance_json,ownership_json,documentation_json,test_policy_json,readability_json,
            submitted_by_generation_id,created_at)
         VALUES('conformance','a',1,?1,'configuration','[]','{}','{}','{}','{}','manager','now')",
        [candidate],
    )?;
    for (kind, role) in [("code", "code_reviewer"), ("final", "final_verifier")] {
        db.execute("INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
            authority_generation,created_at,updated_at) VALUES(?1,'a',?2,'codex',1,1,'exited',?1,'now','now')",
            params![kind, role])?;
        db.execute("INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,
            executable_version,transcript_epoch,exit_json,created_at,updated_at)
            VALUES(?1,?1,'codex','exited','finished','{}','fixture',?1,json_object('process_group_quiescent',1),'now','now')",
            [kind])?;
        db.execute("INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
            prompt_hash,handoff_hash,delivery_state,verdict,created_at,updated_at,session_id)
            VALUES(?1,'a',?1,?2,?1,'prompt','handoff','finished','approved','now','now',?1)",
            params![kind, candidate])?;
    }
    let target = Request {
        project_id: Some("p".into()),
        task_id: "t".into(),
        attempt_id: "a".into(),
        snapshot_id: snapshot,
        candidate_hash: candidate.into(),
        index: None,
    };
    assert_eq!(evidence(&db, &target)?.1, ["latest"]);
    db.execute(
        "UPDATE check_runs SET inputs_hash=NULL WHERE id='latest'",
        [],
    )?;
    assert!(evidence(&db, &target).is_err());
    db.execute(
        "UPDATE check_runs SET inputs_hash=(SELECT inputs_hash FROM check_runs WHERE id=?1)
        WHERE id='latest'",
        [first],
    )?;
    assert_eq!(evidence(&db, &target)?.1, ["latest"]);
    Ok(())
}

#[test]
fn single_agent_delivery_rejects_a_superseded_grant_on_either_check() -> Result<()> {
    let (root, _cleanup) = crate::checks::temp_root("delivery-check-authority");
    let app = crate::checks::sealed_check(&root, true, "/usr/bin/true", "missing")?;
    let db = app.store.admission_connection()?;
    db.execute_batch(
        "INSERT INTO execution_verification_checks(id,execution_config_revision_id,check_key,command_kind,
            executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
         SELECT 'peer',execution_config_revision_id,'peer',command_kind,executable,arguments_json,cwd,timeout_seconds,
            acceptance_rows_json,relevant_inputs_json,invalidation_json,'Peer' FROM execution_verification_checks WHERE id='local';
         INSERT INTO workflow_check_selections(attempt_id,revision,check_id,selected_by,created_at)
         VALUES('a',1,'peer','human','now');",
    )?;
    let mut grants = Vec::new();
    let mut runs = Vec::new();
    for check in ["local", "peer"] {
        let identity = crate::checks::single_agent_check_identity(&db, "a", check)?.unwrap();
        let decide = |step: &str, decision: &str, lifetime: &str| -> Result<String> {
            let command = serde_json::from_value(json!({
                "kind":"authorize_check","operation_id":format!("{check}-{step}"),"task_id":"t",
                "attempt_id":"a","check_id":check,"exact_command_hash":identity.command_hash,
                "scope_hash":identity.scope_hash,"decision":decision,"lifetime":lifetime,
            }))?;
            Ok(crate::workflow::execute_workflow_command(&app.store, &command)?.entity_id)
        };
        let old = decide("old", "authorized", "run")?;
        decide("deny", "denied", "once")?;
        let used = decide(
            "new",
            "authorized",
            if check == "local" { "once" } else { "run" },
        )?;
        let result = app.checks.run_single_agent_check("a", check)?;
        assert_eq!(result["passed"], true, "{result}");
        runs.push(result["check_id"].as_str().unwrap().to_owned());
        grants.push((old, used));
    }
    // Supply the accepted profile and receipt bindings locally. Only the
    // evidence reader runs here, without any publication transport.
    db.execute_batch(
        "INSERT INTO agent_profiles(id,project_id,display_name,created_at,updated_at)
         VALUES('profile','p','Writer','now','now');
         INSERT INTO agent_profile_revisions(id,profile_id,revision,provider,adapter_id,adapter_hash,model,effort,
            instructions_text,instructions_hash,policy_id,policy_revision,policy_hash,authority,session_contract,profile_hash,created_at)
         VALUES('revision','profile',1,'codex','fixture','adapter','model','high','write','text','policy',1,'policy',
            'workspace_write','retained','hash','now');
         INSERT INTO profile_admissions(id,project_id,profile_revision_id,execution_config_revision_id,policy_hash,
            adapter_hash,session_contract,capability_key,proof_hash,prepared_scope_hash,state,activated_at,created_at,updated_at)
         VALUES('admission','p','revision','config','policy','adapter','retained','key','proof','scope','activated','now','now','now');
         INSERT INTO workflow_run_profiles(attempt_id,slot_key,profile_revision_id,admission_id,policy_hash,
            session_contract,profile_hash,created_at)
         VALUES('a','single_agent','revision','admission','policy','retained','hash','now');
         INSERT INTO execution_bindings(role_generation_id,attempt_id,slot_key,actor,policy_hash,
            session_contract,channel_operations_json,created_at)
         VALUES('writer','a','single_agent','single_agent','policy','retained','[]','now');
         UPDATE attempts SET status='done',accepted_snapshot_id=(SELECT snapshot_id FROM workflow_result_bindings
            WHERE id='binding') WHERE id='a';
         UPDATE workflow_check_authorizations SET consumed_at='restored' WHERE lifetime='run';",
    )?;
    db.execute("UPDATE workflow_result_bindings SET state='accepted',profile_binding_hash=?1 WHERE id='binding'",
        [crate::store::single_agent_profile_binding_hash(&db, "a")?])?;
    db.execute(
        "INSERT INTO workflow_result_acceptances(id,result_binding_id,operation_id,request_hash,decision,
            expected_task_version,candidate_hash,definition_hash,profile_binding_hash,criteria_hash,check_receipts_json,created_at)
         SELECT 'accepted',id,'accept','request','accepted',1,candidate_hash,'hash',profile_binding_hash,criteria_hash,
            json_object('check_runs',json(?1),'execution_config_hash','config-hash'),'now'
         FROM workflow_result_bindings WHERE id='binding'", [serde_json::to_string(&runs)?],
    )?;
    let target = db.query_row(
        "SELECT snapshot_id,candidate_hash FROM workflow_result_bindings WHERE id='binding'",
        [],
        |row| {
            Ok(Request {
                project_id: Some("p".into()),
                task_id: "t".into(),
                attempt_id: "a".into(),
                snapshot_id: row.get(0)?,
                candidate_hash: row.get(1)?,
                index: None,
            })
        },
    )?;
    assert_eq!(evidence(&db, &target)?.1, runs);
    for (run, (old, used)) in runs.iter().zip(grants) {
        let set = |id: &str| {
            db.execute(
                "UPDATE check_runs SET evidence_json=json_set(evidence_json,
            '$.check_authorization_id',?1) WHERE id=?2",
                params![id, run],
            )
        };
        set(&old)?;
        assert!(evidence(&db, &target).is_err());
        set(&used)?;
        assert_eq!(evidence(&db, &target)?.1, runs);
        db.execute(
            "UPDATE check_runs SET created_at='2099',evidence_json=json_remove(evidence_json,
            '$.check_authorization_id') WHERE id=?1",
            [run],
        )?;
        assert_eq!(evidence(&db, &target)?.1, runs);
        set(&used)?;
    }
    Ok(())
}
