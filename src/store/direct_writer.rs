//! A local sandbox check has no model session. Its authority comes from the
//! exact human request, borrowed workspace claim and activated writer.
use super::{
    checked_checkout_policy, json_hash, single_agent_launch_blocker, SingleAgentLaunchContext,
    Store,
};
use crate::domain::{OperationResult, Provider, WorkflowCommand};
use crate::provider_compatibility::{BundleSet, PolicyMode};
use crate::providers::{self, SingleAgentLaunch, SingleAgentNativeIdentity};
use anyhow::{bail, ensure, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

const CONTRACT: &str = "codex-direct-writer-v1";
const UNAVAILABLE: &str = "This writer cannot run the local folder check. Choose a separate workspace or a writer with reviewed native evidence for this folder.";

// Folder policy is deliberately different. Everything else in the native
// identity, including account, executable and config, must stay admitted.
fn installation_hash(native: &SingleAgentNativeIdentity) -> Result<String> {
    let mut value = serde_json::to_value(native)?;
    value["security_policy"] = Value::Null;
    json_hash(&value)
}

pub(crate) fn admission(db: &Connection, bundles: &BundleSet, task: &str) -> Result<Value> {
    let row: Option<(String, String, String, String, String)> = db.query_row(
        "SELECT pa.id,pa.capability_key,pa.proof_hash,c.executable_version,c.proof_json
         FROM task_workflow_selections s JOIN profile_admissions pa
           ON pa.profile_revision_id=s.profile_revision_id AND pa.execution_config_revision_id=s.execution_config_revision_id
         JOIN agent_profile_revisions r ON r.id=pa.profile_revision_id AND r.provider='codex'
         JOIN capabilities c ON c.config_hash=pa.capability_key AND c.provider=r.provider
           AND c.role='single_agent' AND c.mode='single_agent_writer' AND c.status='supported'
         WHERE s.task_id=?1 AND s.family='single_agent' AND s.workspace_mode='main_checkout'
           AND s.allow_parallel=0 AND pa.state='activated' AND pa.proof_hash IS NOT NULL",
        [task],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
    ).optional()?;
    let (id, key, hash, version, proof) = row.context(UNAVAILABLE)?;
    let binding = bundles
        .resolve_policy(Provider::Codex, &version, PolicyMode::SingleAgentWriter)
        .context(UNAVAILABLE)?;
    ensure!(
        !bundles.is_synthetic()
            && binding.native_calls_disabled_reason().is_none()
            && providers::supports_local_writer_check(
                Provider::Codex,
                &version,
                binding.profile_version(),
            )
            && json_hash(&proof)? == hash,
        UNAVAILABLE
    );
    let proof: Value = serde_json::from_str(&proof)?;
    providers::require_recorded_profile(bundles, &proof["native_identity"])?;
    let native: SingleAgentNativeIdentity =
        serde_json::from_value(proof["native_identity"].clone())?;
    ensure!(
        native.executable_version == version && native.executable.sha256.is_some(),
        UNAVAILABLE
    );
    Ok(
        json!({"id":id,"core_key":key,"proof_hash":hash,"version":version,
        "installation_hash":installation_hash(&native)?,
        "policy_binding_hash":binding.effective_hash,"contract":CONTRACT}),
    )
}

fn approved_request(db: &Connection, control: &str, task: &str) -> Result<OperationResult> {
    let (request_hash, result): (String, String) = db.query_row(
        "SELECT request_hash,result_json FROM operation_receipts
         WHERE operation_id=?1 AND actor_key='human_control' AND operation_kind='workflow_command'",
        [control],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let receipt: OperationResult = serde_json::from_str(&result)?;
    let command = WorkflowCommand::VerifyMainCheckout {
        operation_id: control.into(),
        task_id: task.into(),
        expected_version: receipt
            .version
            .context("The folder check lost its task version")?,
        role: None,
        writer_admission_id: Some(
            receipt.detail["writer_admission"]["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .context("Missing approved writer admission")?
                .into(),
        ),
        publish_functional: true,
    };
    ensure!(
        request_hash == json_hash(&command)?
            && receipt.operation_id == control
            && receipt.entity_kind == "task"
            && receipt.entity_id == task
            && receipt.state == "main_verification_requested"
            && receipt.detail["task_id"] == task
            && receipt.detail["actor"] == "single_agent"
            && receipt.detail["publish_functional"] == true
            && receipt.detail["local_writer_check"] == true
            && receipt.detail["max_turns"] == 0
            && receipt.detail["writer_admission"]["contract"] == CONTRACT,
        "The saved folder check does not match your request. Review the task again."
    );
    Ok(receipt)
}

// Run next prepares the folder and then pauses. Its approved local check
// may finish preparation, but only Continue can start a model session.
pub(super) fn preparing_only(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN controls c ON c.attempt_id=a.id AND c.kind='main_checkout_verify'
         WHERE a.id=?1 AND a.status='held' AND t.attention='paused'
           AND c.state='native_requested' AND json_type(c.payload_json,'$.local_writer_check')='true'
           AND json_extract(c.payload_json,'$.claimed_task_version')=t.version-1
           AND (SELECT json_extract(detail_json,'$.intent') FROM audit_events
                WHERE event_code='workspace.dispatch_intent' AND entity_kind='attempt' AND entity_id=a.id
                ORDER BY rowid DESC LIMIT 1)='prepare_only')",
        [attempt],
        |row| row.get(0),
    )?)
}

fn require_current(
    db: &Connection,
    bundles: &BundleSet,
    control: &str,
    payload: &Value,
    context: &SingleAgentLaunchContext,
    launch: &SingleAgentLaunch,
) -> Result<String> {
    let task = &context.task_id;
    let attempt = &context.attempt_id;
    let receipt = approved_request(db, control, task)?;
    let version: i64 = db
        .query_row(
            "SELECT t.version FROM controls c JOIN attempts a ON a.id=c.attempt_id
         JOIN tasks t ON t.id=a.task_id JOIN workflow_run_profiles rp ON rp.attempt_id=a.id
         WHERE c.id=?1 AND c.requested_operation_id=c.id AND c.attempt_id=?2 AND t.id=?3
           AND c.kind='main_checkout_verify' AND c.state='native_requested' AND c.payload_json=?4
           AND rp.slot_key='single_agent' AND rp.admission_id=?5 AND rp.profile_revision_id=?6
           AND rp.profile_hash=?7 AND rp.policy_hash=?8",
            params![
                control,
                attempt,
                task,
                payload.to_string(),
                context.admission_id,
                context.profile_revision_id,
                context.profile_hash,
                context.policy_hash
            ],
            |row| row.get(0),
        )
        .optional()?
        .context("The task or writer changed during the folder check")?;
    let prepared = preparing_only(db, attempt)?;
    if let Some(reason) = single_agent_launch_blocker(db, attempt, prepared)? {
        bail!("{reason}")
    }
    let mut expected = receipt.detail;
    if expected.get("queued_task_version").is_some() {
        let claimed = version
            .checked_sub(i64::from(prepared))
            .context("Invalid task version")?;
        ensure!(
            payload["claimed_task_version"].as_i64() == Some(claimed),
            "The task changed after pickup"
        );
        expected["claimed_task_version"] = claimed.into();
        expected["deadline_at"] = payload["deadline_at"].clone();
    } else {
        ensure!(
            receipt.version == Some(version),
            "The task changed after the folder check was requested"
        );
    }
    if payload["local_check_started"] == true {
        expected["local_check_started"] = true.into();
    }
    let scope = &launch.identity.security_policy["checkout_scope"];
    let policy = checked_checkout_policy(db, task, attempt, &launch.cwd, Some(scope))?
        .context("This check requires the registered original folder")?;
    let writer = admission(db, bundles, task)?;
    let deadline = payload["deadline_at"]
        .as_str()
        .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
        .context("Missing folder check time limit")?;
    ensure!(
        payload == &expected
            && deadline > Utc::now()
            && payload["authorization"] == policy["checkout_authorization"]
            && payload["writer_admission"] == writer
            && writer["id"] == context.admission_id
            && writer["core_key"].as_str() == context.core_capability_key.as_deref()
            && writer["version"] == launch.identity.executable_version
            && writer["installation_hash"] == installation_hash(&launch.identity)?
            && writer["policy_binding_hash"] == launch.identity.policy_binding_hash
            && launch.identity.security_policy["direct_writer_contract"] == CONTRACT
            && launch.identity.provider == Provider::Codex
            && context.verification
            && context.resume.is_none(),
        "The writer, folder or time limit changed. Review the task and check the folder again."
    );
    context.capability_key_for(&launch.identity)
}

impl Store {
    /// Spend the local check before leaving SQLite. A restart can never
    /// turn a partially completed check into a second filesystem probe.
    pub(crate) fn begin_direct_writer_check(
        &self,
        control: &str,
        payload: &mut Value,
        context: &SingleAgentLaunchContext,
        launch: &SingleAgentLaunch,
    ) -> Result<()> {
        ensure!(payload.get("local_check_started").is_none(),
            "The previous folder check was interrupted. Review the task before starting another check.");
        let mut connection = self.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::workflow::require_workspace_execution_supported(&tx, &context.task_id)?;
        require_current(
            &tx,
            &self.compatibility_bundles,
            control,
            payload,
            context,
            launch,
        )?;
        payload["local_check_started"] = true.into();
        tx.execute(
            "UPDATE controls SET payload_json=?1,updated_at=?2 WHERE id=?3",
            params![payload.to_string(), Utc::now().to_rfc3339(), control],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn finish_direct_writer_check(
        &self,
        control: &str,
        payload: &Value,
        context: &SingleAgentLaunchContext,
        launch: &SingleAgentLaunch,
        evidence: Value,
    ) -> Result<()> {
        ensure!(
            payload["local_check_started"] == true,
            "Missing local check reservation"
        );
        let identity = &launch.identity;
        let scope = &identity.security_policy["checkout_scope"];
        providers::codex::validate_direct_writer(identity, &evidence)?;
        self.check_checkout_preparation(Some(scope))?;
        let mut connection = self.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = require_current(
            &tx,
            &self.compatibility_bundles,
            control,
            payload,
            context,
            launch,
        )?;
        let proof = json!({
            "direct_writer_contract":CONTRACT,"mode":"main_checkout","actor":"single_agent",
            "status":"supported","control_id":control,"attempt_id":context.attempt_id,
            "authorization":scope["authorization"],"scope":scope,"scope_hash":json_hash(scope)?,
            "config_hash":key,"native_identity":identity,"evidence":evidence,
            "writer_admission":payload["writer_admission"],
        });
        let now = Utc::now().to_rfc3339();
        tx.execute("UPDATE controls SET state='finished',updated_at=?1,
             payload_json=json_set(payload_json,'$.publication_complete',json('true'),'$.proof_hash',?2)
             WHERE id=?3",params![now,json_hash(&proof)?,control])?;
        require_proof(&tx, &key, &proof)?;
        tx.execute(
            "INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,
               evidence_reference,checked_at,hook_hash,proof_json)
             VALUES(?1,'codex',?2,'single_agent','main_checkout',?3,'supported',?4,?5,?6,?7)
             ON CONFLICT(provider,executable_version,role,mode,config_hash) DO UPDATE SET
               status='supported',evidence_reference=excluded.evidence_reference,checked_at=excluded.checked_at,
               hook_hash=excluded.hook_hash,proof_json=excluded.proof_json,gaps_json='[]'",
            params![uuid::Uuid::new_v4().to_string(),identity.executable_version,key,control,now,
                identity.hook_revision,proof.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn require_proof(db: &Connection, key: &str, proof: &Value) -> Result<Value> {
    let task = proof["authorization"]["task_id"]
        .as_str()
        .context("Missing folder check task")?;
    let control = proof["control_id"]
        .as_str()
        .context("Missing local check")?;
    let receipt = approved_request(db, control, task)?;
    let identity: SingleAgentNativeIdentity =
        serde_json::from_value(proof["native_identity"].clone())?;
    let scope = &identity.security_policy["checkout_scope"];
    let completed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM controls c JOIN attempts a ON a.id=c.attempt_id
         JOIN workflow_run_profiles rp ON rp.attempt_id=a.id AND rp.slot_key='single_agent'
         JOIN profile_admissions pa ON pa.id=rp.admission_id AND pa.state='activated'
         WHERE c.id=?1 AND c.requested_operation_id=c.id AND a.id=?2 AND a.task_id=?3
           AND c.kind='main_checkout_verify' AND c.state='finished'
           AND json_extract(c.payload_json,'$.local_check_started')=1
           AND json_extract(c.payload_json,'$.proof_hash')=?4
           AND pa.id=?5 AND pa.capability_key=?6 AND pa.proof_hash=?7)",
        params![
            control,
            proof["attempt_id"].as_str(),
            task,
            json_hash(proof)?,
            proof["writer_admission"]["id"].as_str(),
            proof["writer_admission"]["core_key"].as_str(),
            proof["writer_admission"]["proof_hash"].as_str()
        ],
        |row| row.get(0),
    )?;
    ensure!(
        completed
            && proof["direct_writer_contract"] == CONTRACT
            && identity.security_policy["direct_writer_contract"] == CONTRACT
            && identity.provider == Provider::Codex
            && proof["actor"] == "single_agent"
            && proof["mode"] == "main_checkout"
            && proof["status"] == "supported"
            && proof["config_hash"] == key
            && proof["writer_admission"] == receipt.detail["writer_admission"]
            && scope["authorization"] == receipt.detail["authorization"]
            && proof["authorization"] == scope["authorization"]
            && proof["scope"] == *scope
            && proof["scope_hash"] == json_hash(scope)?
            && providers::main_checkout_capability_key(
                "single_agent",
                scope,
                &proof["native_identity"]
            )? == key,
        "This folder check no longer matches the approved task and writer"
    );
    providers::codex::validate_direct_writer(&identity, &proof["evidence"])?;
    Ok(proof["native_identity"].clone())
}

pub(super) fn require_spawn(db: &Connection, session: &str, attempt: &str) -> Result<()> {
    let (task, key, native, proof): (String, String, String, String) = db.query_row(
        "SELECT t.id,s.capability_key,s.capability_identity_json,c.proof_json
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN capabilities c ON c.config_hash=s.capability_key AND c.provider=s.provider
           AND c.role=g.role AND c.mode='main_checkout' AND c.executable_version=s.executable_version
         WHERE s.id=?1 AND a.id=?2 AND a.status='running' AND a.phase='agent_execution'
           AND t.lifecycle='in_progress' AND t.attention='none' AND t.archived_at IS NULL
           AND g.status='launch_reserved' AND c.status='supported'
           AND EXISTS(SELECT 1 FROM role_credentials WHERE role_generation_id=g.id AND revoked_at IS NULL)
           AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND kind IN ('pause_now','pause_after_role','cancel')
                          AND state IN ('requested','draining'))",
        params![session,attempt],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
    ).optional()?.context("The task or writer changed before launch. Review the original folder check.")?;
    let identity = require_proof(db, &key, &serde_json::from_str(&proof)?)?;
    ensure!(
        identity == serde_json::from_str::<Value>(&native)?,
        "The writer changed before launch"
    );
    let scope = &identity["security_policy"]["checkout_scope"];
    let root = scope["root"].as_str().context("Missing original folder")?;
    checked_checkout_policy(db, &task, attempt, std::path::Path::new(root), Some(scope))?
        .context("The original folder is no longer available")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_run_next_hold_can_finish_a_local_check() -> Result<()> {
        use crate::workflow::{record_workspace_dispatch_intent, WorkspaceDispatchIntent};
        let mut db = Connection::open_in_memory()?;
        crate::store::initialize_schema(&mut db)?;
        db.execute_batch(
            r#"INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                 VALUES('p','p','/synthetic/project','repo','base','now','now');
               INSERT INTO tasks(id,project_id,title,lifecycle,attention,version,created_at,updated_at)
                 VALUES('task','p','task','in_progress','paused',4,'now','now');
               INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                 VALUES('attempt','task','ctx','agent_execution','base',1,'held','now','now');
               INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                 VALUES('check','attempt','main_checkout_verify','native_requested',1,
                     '{"local_writer_check":true,"claimed_task_version":3}','now','now');"#,
        )?;
        assert!(!preparing_only(&db, "attempt")?);
        record_workspace_dispatch_intent(
            &db,
            "attempt",
            WorkspaceDispatchIntent::PrepareOnly,
            "prepare",
            "now",
        )?;
        assert!(preparing_only(&db, "attempt")?);
        db.execute("UPDATE tasks SET version=5", [])?;
        assert!(!preparing_only(&db, "attempt")?);
        db.execute("UPDATE tasks SET version=4", [])?;
        record_workspace_dispatch_intent(
            &db,
            "attempt",
            WorkspaceDispatchIntent::Automatic,
            "continue",
            "now",
        )?;
        assert!(!preparing_only(&db, "attempt")?);
        Ok(())
    }

    #[test]
    fn local_check_requires_the_specific_zero_turn_writer_request() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        crate::store::initialize_schema(&mut db)?;
        let detail = json!({"task_id":"task","actor":"single_agent","local_writer_check":true,
            "publish_functional":true,"max_turns":0,"writer_admission":{"id":"reviewed","contract":CONTRACT}});
        let result = json!({"operation_id":"check","entity_kind":"task","entity_id":"task",
            "version":2,"state":"main_verification_requested","detail":detail});
        let request =
            |publish_functional, role, expected_version| WorkflowCommand::VerifyMainCheckout {
                operation_id: "check".into(),
                task_id: "task".into(),
                expected_version,
                role,
                writer_admission_id: Some("reviewed".into()),
                publish_functional,
            };
        let record = |command: WorkflowCommand, result: &Value| -> Result<()> {
            db.execute(
                "INSERT OR REPLACE INTO operation_receipts
                (operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
                VALUES('check','human_control','workflow_command',?1,?2,'now')",
                params![json_hash(&command)?, result.to_string()],
            )?;
            Ok(())
        };
        record(request(true, None, 2), &result)?;
        assert_eq!(approved_request(&db, "check", "task")?.detail, detail);
        assert!(approved_request(&db, "check", "other").is_err());
        for command in [
            request(false, None, 2),
            request(true, Some(crate::domain::RoleKind::Implementer), 2),
            request(true, None, 3),
        ] {
            record(command, &result)?;
            assert!(approved_request(&db, "check", "task").is_err());
        }
        let mut altered = result.clone();
        altered["detail"]["writer_admission"]["id"] = "replacement".into();
        record(request(true, None, 2), &altered)?;
        assert!(approved_request(&db, "check", "task").is_err());
        let mut altered = result;
        altered["detail"]["max_turns"] = 2.into();
        record(request(true, None, 2), &altered)?;
        assert!(approved_request(&db, "check", "task").is_err());
        Ok(())
    }
}
