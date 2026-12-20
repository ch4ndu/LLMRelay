use super::*;

impl Store {
    /// The bridge pulls an engine notice between turns. Never replay an uncertain
    /// delivery. Only a matching native UserPromptSubmit confirms the new turn.
    pub(crate) fn claim_codex_manager_notice(
        &self,
        context: &RoleContext,
    ) -> Result<Option<String>> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !ready(&transaction, context)? {
            return Ok(None);
        }
        let Some(body) =
            crate::coordinator::current_manager_notice(&transaction, &context.attempt_id)?
        else {
            return Ok(None);
        };
        let claimed = bind_notice(&transaction, context, &body)?;
        transaction.commit()?;
        Ok(claimed.then_some(body))
    }
}

fn ready(db: &Connection, context: &RoleContext) -> Result<bool> {
    use crate::workflow::SETTLED_FAILED_MAIN_VERIFICATION_SQL;
    if context.role != RoleKind::Manager
        || context.provider != Provider::Codex
        || context.lane_id != "default"
        || !interactive_codex_manager(db, &context.session_id)?
        || failure_stop_fence(db, &context.attempt_id)?.is_some()
        || provider_failure_hold_in_attempt(db, &context.attempt_id)?.is_some()
    {
        return Ok(false);
    }
    let Some((accepted, stopped)) = crate::workflow::report_reminder_turn(db, &context.session_id)?
    else {
        return Ok(false);
    };
    Ok(db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM sessions s
             JOIN role_generations g ON g.id=s.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id
             JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role
               AND rs.effective_generation_id=g.id AND rs.revision=g.config_revision
             JOIN role_credentials rc ON rc.role_generation_id=g.id AND rc.revoked_at IS NULL
             LEFT JOIN resume_invocations ri ON ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
             WHERE s.id=?1 AND s.transcript_epoch=?2 AND g.id=?3 AND rc.id=?4
               AND a.id=?5 AND t.id=?6 AND p.id=?7 AND a.configuration_revision=?8
               AND g.role='manager' AND g.provider='codex' AND g.status='running'
               AND g.lane_id='default' AND s.lane_id=g.lane_id
               AND EXISTS(SELECT 1 FROM json_each(rc.permissions_json) WHERE value='read_context')
               AND s.status='running' AND s.launch_state='started' AND s.readiness_state='idle_candidate'
               AND s.process_identity_json IS NOT NULL AND s.native_session_id!=''
               AND EXISTS(SELECT 1 FROM hook_events submit JOIN hook_events stop
                 ON stop.session_id=submit.session_id
                 WHERE submit.id=?9 AND stop.id=?10 AND submit.session_id=s.id
                   AND json_type(submit.payload_json,'$.turn_id')='text'
                   AND json_extract(submit.payload_json,'$.turn_id')!=''
                   AND json_extract(stop.payload_json,'$.turn_id')=json_extract(submit.payload_json,'$.turn_id'))
               AND ((s.resume_count=0 AND ri.id IS NULL) OR (ri.resume_ordinal=s.resume_count
                 AND ri.state='running' AND ri.process_identity_json=s.process_identity_json
                 AND ri.capability_key=s.capability_key))
               AND s.setup_permit_id IS NULL AND a.setup_operation_id IS NULL AND p.internal_purpose IS NULL
               AND t.archived_at IS NULL AND t.lifecycle IN ('in_progress','validation')
               AND t.attention='none' AND a.status='running' AND a.legacy_migration_required=0
               AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
               AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings run
                 WHERE run.attempt_id=a.id AND run.family!='trip')
               AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id
                 AND (c.state NOT IN ('finished','cancelled','superseded','rejected','failed','abandoned')
                   OR (c.kind='main_checkout_verify' AND c.state='failed'
                       AND NOT ({SETTLED_FAILED_MAIN_VERIFICATION_SQL}))))
               AND NOT EXISTS(SELECT 1 FROM recovery_records r WHERE r.state='attention_required'
                 AND (r.attempt_id=a.id OR r.session_id=s.id OR r.id='database-restore-hold'))
               AND NOT EXISTS(SELECT 1 FROM switch_intents sw WHERE sw.attempt_id=a.id
                 AND sw.state NOT IN {SWITCH_NON_HOLD_STATES_SQL})
               AND NOT EXISTS(SELECT 1 FROM restart_candidates restart WHERE restart.attempt_id=a.id
                 AND restart.state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
               AND NOT EXISTS(SELECT 1 FROM freeze_intents f WHERE f.attempt_id=a.id
                 AND f.state IN ('reserved','capturing','recovery_required'))
               AND NOT EXISTS(SELECT 1 FROM check_runs checks WHERE checks.attempt_id=a.id
                 AND checks.status IN ('running','launch_reserved','launch_ambiguous','recovery_required'))
               AND NOT EXISTS(SELECT 1 FROM permission_requests pr WHERE pr.attempt_id=a.id
                   AND (pr.state='pending' OR (pr.consumed_at IS NULL
                     AND pr.delivery_state NOT IN ('expired','not_delivered')))
                   AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
                     WHERE native.permission_request_id=pr.id))
               AND NOT EXISTS(SELECT 1 FROM input_leases lease WHERE lease.session_id=s.id
                 AND lease.revoked_at IS NULL AND julianday(lease.expires_at)>julianday('now'))
               AND NOT EXISTS(SELECT 1 FROM guidance_messages pending WHERE pending.attempt_id=a.id
                 AND pending.state IN ('delivery_reserved','written_awaiting_submit','delivery_unknown')))"
        ),
        params![
            context.session_id,
            context.transcript_epoch,
            context.role_generation_id,
            context.credential_id,
            context.attempt_id,
            context.task_id,
            context.project_id,
            context.configuration_revision,
            accepted,
            stopped
        ],
        |row| row.get(0),
    )?)
}

fn bind_notice(tx: &Transaction<'_>, context: &RoleContext, body: &str) -> Result<bool> {
    if body.trim().is_empty() || body.len() > 64 * 1024 || body.contains('\0') {
        bail!("The Manager update cannot be sent as plain text. Review the task in Watch.")
    }
    let now = Utc::now().to_rfc3339();
    let claimed = tx.execute(
        "UPDATE guidance_messages SET state='written_awaiting_submit',written_at=?1,
           delivery_session_id=?2,delivery_transcript_epoch=?3,
           delivery_resume_invocation_id=(SELECT id FROM resume_invocations
             WHERE session_id=?2 AND transcript_epoch=?3 ORDER BY resume_ordinal DESC LIMIT 1),
           submitted_text=?4,submitted_digest=?5
         WHERE id=(SELECT id FROM guidance_messages
           WHERE attempt_id=?6 AND role_generation_id=?7 AND state='queued'
             AND reason IN ('engine_manager_notice','engine_plan_rejection_notice','engine_plan_rejection_notice_blocked_hold')
             AND message_revision=1 AND body=?4
             AND delivery_session_id IS NULL AND delivery_transcript_epoch IS NULL
             AND delivery_resume_invocation_id IS NULL AND written_at IS NULL
             AND submitted_text IS NULL AND submitted_digest IS NULL
             AND NOT EXISTS(SELECT 1 FROM guidance_messages previous
               WHERE previous.role_generation_id=?7 AND previous.delivery_session_id=?2
                 AND previous.delivery_transcript_epoch=?3 AND previous.submitted_text=?4
                 AND previous.state IN ('submitted','acknowledged','delivery_unknown'))
           ORDER BY created_at,rowid LIMIT 1)",
        params![
            now,
            context.session_id,
            context.transcript_epoch,
            body,
            json_hash(&body)?,
            context.attempt_id,
            context.role_generation_id
        ],
    )?;
    if claimed == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE sessions SET readiness_state='idle_verified',updated_at=?1 WHERE id=?2",
        params![now, context.session_id],
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator::running_attempt_store;
    use crate::providers::codex::{
        structured_writer::{MANAGER_TERMINAL, MODEL, TRIP_TRANSPORT},
        CATALOG_BRIDGE_VERSION,
    };
    use serde_json::json;

    const NOTICE: &str = "Implementation candidate is frozen. Inspect the evidence and propose phase code_review. Current candidate candidate.";

    fn manager(store: &Store, resumed: bool) -> Result<RoleContext> {
        let launch = json!({
            "provider":"codex", "role":"manager", "model":MODEL, "effort":"high",
            "argv":[crate::providers::CODEX_TRIP_BRIDGE], "executable_version":CATALOG_BRIDGE_VERSION,
            "security_policy":{"transport":TRIP_TRANSPORT, "manager_terminal":MANAGER_TERMINAL,
                "denied_read_floor":{"additional_denied_roots":[]}}
        });
        let db = store.lock()?;
        db.execute(
            "INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,
               workflow_id,package_version,upstream_source_hash,overlay_hash,updated_at)
             VALUES('p','ready','fixture','compatible',?1,?2,?3,?4,'now')",
            params![
                crate::trip::WORKFLOW_ID,
                crate::trip::PACKAGE_VERSION,
                crate::trip::source_hash(),
                crate::trip::overlay_hash()
            ],
        )?;
        db.execute(
            "UPDATE attempts SET workflow_version=?1,workflow_hash=?2,legacy_migration_required=0,
               phase='implementation',candidate_hash='candidate' WHERE id='a'",
            params![
                crate::trip::WORKFLOW_ID,
                crate::workflow_resources::workflow_hash()
            ],
        )?;
        db.execute_batch(
            "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,
               status,authority_generation,created_at,updated_at)
             VALUES('g','a','manager','codex',1,1,'running','g','now','now');
             INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
             VALUES('manager','t','manager',1,'{}','g','now');",
        )?;
        db.execute(
            "INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
             VALUES('credential','g',?1,?2,'now')",
            params![
                auth::hash_secret("notice"),
                json!(role_permissions(RoleKind::Manager)).to_string()
            ],
        )?;
        db.execute(
            "INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,
               executable_version,transcript_epoch,readiness_state,created_at,updated_at,launch_state,
               process_identity_json,native_session_id,capability_key,resume_count)
             VALUES('s','g','codex','running',?1,?2,'epoch','idle_candidate','now','now','started',
               '{}','thread','profile',?3)",
            params![launch.to_string(), CATALOG_BRIDGE_VERSION, resumed],
        )?;
        if resumed {
            db.execute_batch(
                "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,
                   launch_config_json,capability_key,capability_identity_json,state,process_identity_json,
                   hook_event_boundary_rowid,created_at,updated_at)
                 SELECT 'resume',id,1,transcript_epoch,launch_config_json,capability_key,'{}','running',
                   process_identity_json,0,'now','now' FROM sessions WHERE id='s';",
            )?;
        }
        for hook in ["SessionStart", "UserPromptSubmit", "Stop"] {
            db.execute(
                "INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,
                   payload_json,peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
                 VALUES(?1,'s','g','codex',?1,'thread',?2,42,42,'now','managed_process_group_untrusted_payload','now')",
                params![hook, json!({"turn_id":"turn"}).to_string()],
            )?;
        }
        db.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,actor_id,event_code,entity_kind,
               entity_id,detail_json,created_at)
             VALUES('event','event','hook','g','provider.hook.received','session','s',?1,'now')",
            params![json!({"hook_event_id":"Stop","safe_idle_boundary":true}).to_string()],
        )?;
        db.execute(
            "INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at)
             VALUES ('other','a','g',?1,'queued','awaiting_supported_idle_boundary','now'),
                    ('reminder','a','g',?1,'queued','engine_role_report_reminder','now'),
                    ('stale','a','g','prior obligation','queued','engine_manager_notice','now'),
                    ('first','a','g',?1,'queued','engine_manager_notice','now'),
                    ('second','a','g',?1,'queued','engine_manager_notice','now')",
            params![NOTICE],
        )?;
        drop(db);
        store.role_context("notice")
    }

    #[test]
    fn manager_notice_requires_current_idle_authority_and_yields_to_keyboard_control() -> Result<()>
    {
        let (root, _, store) = running_attempt_store("manager-claim");
        let context = manager(&store, false)?;
        for stale in [
            RoleContext {
                credential_id: "revoked".into(),
                ..context.clone()
            },
            RoleContext {
                transcript_epoch: "prior".into(),
                ..context.clone()
            },
        ] {
            assert_eq!(store.claim_codex_manager_notice(&stale)?, None);
        }
        for sql in [
            "UPDATE sessions SET validation_cell='trip_runtime_probe'",
            "UPDATE sessions SET launch_config_json=json_remove(launch_config_json,'$.security_policy.manager_terminal')",
            "UPDATE sessions SET readiness_state='busy'",
            "UPDATE role_credentials SET revoked_at='now'",
            "UPDATE tasks SET attention='paused'",
            "UPDATE role_settings SET effective_generation_id=NULL",
            "UPDATE guidance_messages SET state='delivery_unknown' WHERE id='other'",
            "UPDATE guidance_messages SET reason='human_guidance_edited' WHERE id IN ('first','second')",
            "DELETE FROM audit_events WHERE id='event'",
            "UPDATE hook_events SET payload_json=json_object('turn_id','previous') WHERE id='Stop'",
            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
             VALUES('pause','a','manager_stop','requested',1,'{}','now','now')",
            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
             VALUES('unsettled','a','main_checkout_verify','failed',1,'{}','now','now')",
            "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,
               project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,
               native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,
               created_at,deadline_at,state,updated_at)
             VALUES('permission','hook','connection','codex','p','t','a','s','g','manager','boot',
               'thread','/project','policy','tool','digest','{}','now','later','pending','now')",
            "INSERT INTO input_leases(session_id,lease_id_hash,owner_kind,owner_id,role_generation_id,
               process_identity_json,expires_at,created_at,updated_at)
             VALUES('s','hash','human','owner','g','{}','2999-01-01','now','now')",
        ] {
            let mut db = store.lock()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(sql, [])?;
            assert!(
                !ready(&tx, &context)? || !bind_notice(&tx, &context, NOTICE)?,
                "{sql}"
            );
            tx.rollback()?;
        }
        store.lock()?.execute(
            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
             VALUES('prior','a','main_checkout_verify','failed',1,
               json_object('actor','explorer','launch_disposition','not_started'),'now','now')",
            [],
        )?;
        assert_eq!(
            store.claim_codex_manager_notice(&context)?.as_deref(),
            Some(NOTICE)
        );
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn resumed_manager_claims_once_and_only_a_matching_submit_confirms_delivery() -> Result<()> {
        let (root, _, store) = running_attempt_store("manager-submit");
        let context = manager(&store, true)?;
        assert_eq!(
            store.claim_codex_manager_notice(&context)?.as_deref(),
            Some(NOTICE)
        );
        assert_eq!(store.claim_codex_manager_notice(&context)?, None);
        {
            let mut db = store.lock()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            match_submitted_guidance(&tx, "g", "s", "different", "now", "test")?;
            assert!(tx.query_row(
                "SELECT state='written_awaiting_submit' AND delivery_session_id='s'
                   AND delivery_transcript_epoch='epoch' AND delivery_resume_invocation_id='resume'
                   AND (SELECT COUNT(*) FROM guidance_messages WHERE state='queued')=4
                 FROM guidance_messages WHERE id='first'",
                [],
                |row| row.get::<_, bool>(0),
            )?);
            match_submitted_guidance(&tx, "g", "s", NOTICE, "now", "test")?;
            tx.commit()?;
        }
        assert_eq!(
            store.acknowledge_guidance(&context, "first")?["state"],
            "acknowledged"
        );
        let mut db = store.lock()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        assert!(!bind_notice(&tx, &context, NOTICE)?);
        tx.rollback()?;
        drop(db);
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
