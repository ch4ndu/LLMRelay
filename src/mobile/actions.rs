use super::access::{Feature, Scope};
use super::summary::{self, id, millis, EFFECTIVE};
use super::transport::{Failure, Kind, Operation, Recipient, Tool};
use crate::domain::{CurrentInputKind, OperationResult, Provider, SessionOwner};
use crate::operations::Application;
use crate::supervisor::ProcessSnapshot;
use crate::{coordinator, store, workflow};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) const MANAGER_REPLACED: &str = "The Manager changed before this message was sent.";
pub(crate) const MAC_KEYBOARD: &str = "Keyboard control moved to the Mac before delivery.";
pub(crate) const MAC_REPLY: &str = "The Manager could not take this answer. Open Watch on the Mac.";

pub(crate) fn actor(scope: &Scope, project: &str, kind: Kind) -> Result<String> {
    grant_actor(&scope.grant, project, kind)
}

pub(crate) fn grant_actor(grant: &str, project: &str, kind: Kind) -> Result<String> {
    Ok(format!(
        "mobile:{}:{}",
        grant,
        store::json_hash(&(project, kind))?
    ))
}

pub(crate) fn check_key(scope: &Scope, key: &Operation) -> Result<()> {
    ensure!(id(&key.project) && id(&key.task), Failure::Invalid);
    let feature = if key.kind == Kind::Decide {
        Feature::Permission
    } else {
        Feature::Guidance
    };
    ensure!(scope.allows(&key.project, feature), Failure::Unauthorized);
    Ok(())
}

pub(crate) struct Manager {
    pub recipient: Recipient,
    pub generation_id: String,
    pub question: Option<(String, String)>,
}

fn live_session(
    db: &Connection,
    live: &ProcessSnapshot,
    session: &str,
    generation: &str,
) -> Result<bool> {
    let ProcessSnapshot::Read(invocations) = live else {
        return Ok(false);
    };
    let Some(invocation) = invocations.iter().find(|i| {
        i.session_id == session
            && matches!(&i.owner, SessionOwner::RoleGeneration(owner) if owner == generation)
    }) else {
        return Ok(false);
    };
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND role_generation_id=?2
        AND transcript_epoch=?3 AND process_identity_json=?4 AND status='running' AND launch_state='started'
        AND validation_cell IS NULL AND interrupt_requested_at IS NULL
        AND EXISTS(SELECT 1 FROM role_credentials WHERE role_generation_id=?2 AND revoked_at IS NULL))",
        params![session,generation,invocation.transcript_epoch,invocation.process_identity_json], |r| r.get(0))?
        && store::provider_failure_hold_for_session(db, session)?.is_none()
        && store::require_session_failure_stop_released(db, session).is_ok())
}

const CURRENT: &str = "t.project_id=?1 AND t.id=?2 AND t.lifecycle='in_progress' AND t.archived_at IS NULL
    AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
    AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
    AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
    AND ((a.status='running' AND t.attention='none')
      OR (a.status='needs_input' AND t.attention='needs_input'))";

pub(crate) fn manager(
    db: &Connection,
    project: &str,
    task: &str,
    live: &ProcessSnapshot,
) -> Result<Option<Manager>> {
    manager_for_reply(db, project, task, live, None)
}

pub(crate) fn manager_for_reply(
    db: &Connection,
    project: &str,
    task: &str,
    live: &ProcessSnapshot,
    claimed: Option<(&str, &str)>,
) -> Result<Option<Manager>> {
    let mut statement = db.prepare(&format!(
        "SELECT a.id,g.generation,g.id,s.id,t.version,
        s.provider,s.capability_identity_json,a.status
        FROM tasks t JOIN attempts a ON a.task_id=t.id JOIN role_generations g ON g.attempt_id=a.id
        JOIN sessions s ON s.role_generation_id=g.id
        WHERE {CURRENT} AND {EFFECTIVE} AND g.role='manager' AND g.lane_id='default'
        AND NOT EXISTS(SELECT 1 FROM switch_intents si WHERE si.attempt_id=a.id
            AND si.role='manager' AND si.state NOT IN {})
        AND NOT EXISTS(SELECT 1 FROM role_generations newer WHERE newer.attempt_id=a.id
            AND newer.role='manager' AND newer.generation>g.generation)
        AND NOT EXISTS(SELECT 1 FROM sessions other WHERE other.role_generation_id=g.id
            AND other.status='running' AND other.id!=s.id)
        AND NOT EXISTS(SELECT 1 FROM input_leases WHERE session_id=s.id AND revoked_at IS NULL
            AND julianday(expires_at)>julianday('now'))
        AND NOT EXISTS(SELECT 1 FROM guidance_messages WHERE role_generation_id=g.id
            AND state IN ('delivery_reserved','written_awaiting_submit','delivery_unknown'))
        AND NOT EXISTS(SELECT 1 FROM permission_requests pr WHERE pr.session_id=s.id AND {})",
        store::SWITCH_SETTLED_STATES_SQL,
        crate::permissions::ACTIONABLE_REQUEST_SQL
    ))?;
    let mut rows = statement.query(params![project, task])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut recipient = Recipient {
        attempt: row.get(0)?,
        generation: row.get(1)?,
        session: row.get(3)?,
        task_version: row.get(4)?,
        binding: None,
    };
    let generation_id: String = row.get(2)?;
    let session = &recipient.session;
    let provider: String = row.get(5)?;
    let capability: Option<String> = row.get(6)?;
    let structured = store::interactive_codex_manager(db, session)?;
    if !live_session(db, live, session, &generation_id)?
        || (structured && row.get::<_, String>(7)? != "needs_input")
        || (!structured
            && (!store::session_workspace_supported(db, session)?
                || !store::terminal_input_supported(db, session)?
                || crate::roles::guidance_submission(&provider, capability.as_deref(), "Continue")
                    .is_err()))
        || workflow::native_prompt(db, session)?.is_some()
        || !workflow::mobile::input_clear(db, session)?
    {
        return Ok(None);
    }
    ensure!(
        id(session) && id(&recipient.attempt) && recipient.task_version >= 0,
        Failure::Blocked
    );
    let question = if row.get::<_, String>(7)? == "needs_input" {
        let Some(hold) = coordinator::current_input_hold(db, &recipient.attempt)? else {
            return Ok(None);
        };
        if !matches!(hold.kind, CurrentInputKind::Question)
            || hold.source.is_err()
            || hold.role.as_deref() != Some("manager")
            || hold.role_generation_id.as_ref() != Some(&generation_id)
        {
            return Ok(None);
        }
        let result = hold.result_id.context(Failure::Blocked)?;
        let body: Option<String> = db.query_row("SELECT rr.summary FROM role_results rr
            WHERE rr.id=?1 AND rr.role_generation_id=?2 AND rr.session_id=?3 AND rr.outcome='needs_input'
              AND NOT EXISTS(SELECT 1 FROM role_results newer JOIN role_generations g ON g.id=newer.role_generation_id
                WHERE g.attempt_id=?4 AND newer.rowid>rr.rowid
                  AND (newer.role_generation_id=rr.role_generation_id OR newer.outcome IN ('needs_input','blocked')))
              AND NOT EXISTS(SELECT 1 FROM role_results other JOIN role_generations g ON g.id=other.role_generation_id
                WHERE g.attempt_id=?4 AND g.status='running' AND other.id!=rr.id
                  AND other.outcome IN ('needs_input','blocked') AND other.consumed_at IS NULL
                  AND NOT EXISTS(SELECT 1 FROM role_result_supersessions retired WHERE retired.role_result_id=other.id))
              AND NOT EXISTS(SELECT 1 FROM audit_events event WHERE event.entity_kind='task'
                AND event.entity_id=?5 AND event.event_code='human.command.applied'
                AND json_extract(event.detail_json,'$.detail.question')=rr.id
                AND event.operation_id IS NOT ?6)
              AND NOT EXISTS(SELECT 1 FROM guidance_messages m WHERE m.role_generation_id=?2
                AND m.id IS NOT ?7
                AND (m.state='queued' OR (m.created_at>=rr.created_at AND m.state!='cancelled')))",
            params![result,generation_id,session,recipient.attempt,task,claimed.map(|p| p.0),claimed.map(|p| p.1)], |r| r.get(0)).optional()?;
        let Some(body) = body else { return Ok(None) };
        ensure!(id(&result) && summary::text(&body), Failure::Blocked);
        // A free-form report has no question field. Only complete, standalone
        // prompts with no variable content are safe to project from summary.
        if !matches!(
            body.as_str(),
            "Continue?"
                | "Proceed?"
                | "Retry?"
                | "Should I continue?"
                | "Should I proceed?"
                | "Should I retry?"
                | "Should I run the tests?"
                | "Should I retry the check?"
                | "Should I skip the check?"
        ) {
            return Ok(None);
        }
        if structured {
            // Projection, admission and private claim must agree on the whole
            // attempt's queue. Only the claim can exempt its own receipt row.
            if db.query_row(
                "SELECT EXISTS(SELECT 1 FROM guidance_messages
                 WHERE attempt_id=?1 AND state='queued' AND id IS NOT ?2)",
                params![recipient.attempt, claimed.map(|p| p.1)],
                |r| r.get::<_, bool>(0),
            )? {
                return Ok(None);
            }
            recipient.binding = store::Store::phone_reply_binding(db, session, &result)?;
            if recipient.binding.is_none() {
                return Ok(None);
            }
        }
        Some((result, body))
    } else {
        None
    };
    Ok(Some(Manager {
        recipient,
        generation_id,
        question,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Permission {
    pub target: Tool,
    provider: String,
    role: String,
    command: String,
    workspace: String,
    created_at: i64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deny_only: bool,
}

// A command and cwd are the only effects represented by this protocol.
// Accept known literal checks, never arbitrary arguments, shell syntax or
// provider options that could conceal credentials or broaden access.
pub(super) fn command(provider: &str, tool: &str, input: &Value, cwd: &str) -> Option<String> {
    let provider = provider.parse::<Provider>().ok()?;
    if !matches!(
        (provider, tool),
        (Provider::Claude, "Bash")
            | (
                Provider::Codex,
                "exec_command" | "shell" | "shell_command" | "command" | "bash"
            )
    ) {
        return None;
    }
    for (field, value) in input.as_object()? {
        match field.as_str() {
            "command" if value.is_string() => (),
            "cwd" if value.as_str() == Some(cwd) => (),
            "description" if provider == Provider::Claude && value.is_string() => (),
            "run_in_background" | "dangerouslyDisableSandbox"
                if provider == Provider::Claude && value == false =>
            {
                ()
            }
            _ => return None,
        }
    }
    let command = crate::permissions::command_text(provider, tool, input)?;
    match command.as_str() {
        "true"
        | "pwd"
        | "ls"
        | "ls -l"
        | "ls -la"
        | "git status"
        | "git status --short"
        | "git diff"
        | "git diff --stat"
        | "git diff --check"
        | "git diff --cached --check"
        | "cargo check"
        | "cargo check --locked"
        | "cargo test"
        | "cargo test --locked"
        | "cargo test --lib"
        | "cargo test --locked --lib"
        | "cargo fmt --check"
        | "cargo clippy"
        | "swift test"
        | "swift build"
        | "npm test"
        | "npm run build"
        | "./gradlew test"
        | "./gradlew build"
        | "./scripts/verify.sh --quick" => Some(command),
        _ => None,
    }
}

pub(crate) fn permissions(
    db: &Connection,
    project: &str,
    task: &str,
    boot: &str,
    live: &ProcessSnapshot,
) -> Result<Vec<Permission>> {
    let mut statement = db.prepare(&format!("SELECT a.id,g.generation,s.id,pr.id,pr.revision,
        s.provider,g.role,pr.tool_name,pr.input_json,pr.input_digest,pr.cwd,pr.created_at,g.id,
        json_extract(w.policy_json,'$.workspace_mode')='main_checkout'
        FROM tasks t JOIN projects p ON p.id=t.project_id JOIN attempts a ON a.task_id=t.id
        JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=p.repository_identity
        JOIN role_generations g ON g.attempt_id=a.id JOIN sessions s ON s.role_generation_id=g.id
        JOIN permission_requests pr ON pr.session_id=s.id AND pr.role_generation_id=g.id
        WHERE {CURRENT} AND {EFFECTIVE} AND {} AND pr.project_id=t.project_id AND pr.task_id=t.id
          AND pr.attempt_id=a.id AND pr.role=g.role AND pr.provider=s.provider
          AND (g.role='implementer' OR (g.role='single_agent' AND EXISTS(
            SELECT 1 FROM execution_bindings b JOIN workflow_run_profiles rp
              ON rp.attempt_id=b.attempt_id AND rp.slot_key=b.slot_key
            JOIN agent_profile_revisions profile ON profile.id=rp.profile_revision_id
              AND profile.policy_hash=b.policy_hash
            WHERE b.role_generation_id=g.id AND profile.purpose='workspace_writer'
              AND profile.authority='workspace_write'))
            OR (g.provider='claude' AND pr.tool_name='Bash'))
          AND w.state='ready' AND w.path=pr.cwd AND pr.cwd!='' AND pr.native_session_id=s.native_session_id
          AND (json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
            OR (json_extract(w.policy_json,'$.workspace_mode')='main_checkout'
              AND json_extract(w.policy_json,'$.workspace_ownership')='borrowed_checkout'
              AND w.path=p.repository_path))
          AND pr.policy_fingerprint=s.capability_key AND pr.service_boot_id=?3 AND pr.connection_nonce!=''
          AND pr.delivery_state='not_reserved' AND julianday(pr.deadline_at)>julianday('now')
          AND pr.requested_access_json IS NULL
          AND EXISTS(SELECT 1 FROM audit_events e WHERE e.entity_kind='permission_request'
            AND e.entity_id=pr.id AND e.event_code='permission.requested' AND e.actor_id=g.id
            AND json_extract(e.detail_json,'$.transcript_epoch')=s.transcript_epoch
            AND json_extract(e.detail_json,'$.input_digest')=pr.input_digest)
          ORDER BY pr.created_at,pr.id LIMIT 33",crate::permissions::ACTIONABLE_REQUEST_SQL))?;
    let mut rows = statement.query(params![project, task, boot])?;
    let mut permissions = Vec::new();
    let mut count = 0;
    while let Some(row) = rows.next()? {
        count += 1;
        ensure!(count <= 32, Failure::Blocked);
        let target = Tool {
            attempt: row.get(0)?,
            generation: row.get(1)?,
            session: row.get(2)?,
            request: row.get(3)?,
            request_boot: boot.into(),
            revision: row.get(4)?,
        };
        let original_folder: bool = row.get(13)?;
        if !live_session(db, live, &target.session, &row.get::<_, String>(12)?)?
            || (!original_folder && !store::session_workspace_supported(db, &target.session)?)
        {
            continue;
        }
        let provider: String = row.get(5)?;
        let role: String = row.get(6)?;
        let input: String = row.get(8)?;
        ensure!(
            hex::encode(Sha256::digest(input.as_bytes())) == row.get::<_, String>(9)?,
            Failure::Blocked
        );
        let Some(command) = command(
            &provider,
            &row.get::<_, String>(7)?,
            &serde_json::from_str(&input)?,
            &row.get::<_, String>(10)?,
        ) else {
            continue;
        };
        ensure!(
            id(&role) && id(&target.attempt) && id(&target.request) && id(&target.session),
            Failure::Blocked
        );
        permissions.push(Permission {
            target,
            provider,
            role,
            command,
            workspace: if original_folder {
                "Original folder (.)"
            } else {
                "Separate copy (.)"
            }
            .into(),
            created_at: millis(&row.get::<_, String>(11)?)?,
            deny_only: original_folder,
        });
    }
    Ok(permissions)
}

fn delivery(state: &str, reason: Option<&str>) -> (&'static str, Option<&'static str>) {
    match state {
        "queued" | "delivery_reserved" => ("QUEUED", None),
        "written_awaiting_submit" => ("WRITTEN", None),
        "submitted" => ("SUBMITTED", None),
        "acknowledged" => ("ACKNOWLEDGED", None),
        "cancelled" if reason == Some(MANAGER_REPLACED) => ("CANCELLED", Some("REPLACED")),
        "cancelled" if matches!(reason, Some(MAC_KEYBOARD | MAC_REPLY)) => {
            ("CANCELLED", Some("WATCH"))
        }
        "cancelled" => ("CANCELLED", None),
        "delivery_unknown" | "abandoned" => ("UNCERTAIN", Some("UNKNOWN")),
        _ => ("UNKNOWN", Some("UNKNOWN")),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Message {
    pub guidance: String,
    pub revision: u64,
    pub editable: bool,
    text: String,
    updated_at: i64,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

pub(super) fn fit_history(mut messages: Vec<Message>, budget: usize) -> Result<Vec<Message>> {
    // Keep the newest complete history prefix, skipping queued messages
    // during eviction even when they precede newer completed entries.
    let mut size = messages.len().saturating_sub(1);
    let mut sizes = Vec::with_capacity(messages.len());
    for message in &messages {
        let bytes = serde_json::to_vec(message)?.len();
        size += bytes;
        sizes.push(bytes);
    }
    for index in (0..messages.len()).rev() {
        if size <= budget {
            break;
        }
        if messages[index].state != "QUEUED" && !messages[index].editable {
            size -= sizes[index] + usize::from(messages.len() > 1);
            messages.remove(index);
        }
    }
    ensure!(size <= budget, Failure::Unknown);
    Ok(messages)
}

pub(crate) fn messages(
    db: &Connection,
    scope: &Scope,
    project: &str,
    task: &str,
    manager: Option<&Manager>,
) -> Result<Vec<Message>> {
    // A desktop edit may have replaced the phone's text. Only show a
    // revision authored by this device, including a cancellation of its edit.
    // Reserve slots for queued messages before filling with recent history.
    // The extra row distinguishes overflow from exactly 50 required entries.
    let mut statement = db.prepare("SELECT * FROM (SELECT m.id,m.message_revision,m.body,m.state,
        COALESCE(m.acknowledged_at,m.submitted_at,m.written_at,revision.created_at,m.created_at),
        (r.actor_key=?1 AND m.state='queued' AND m.delivery_session_id IS NULL
         AND m.delivery_transcript_epoch IS NULL AND m.delivery_resume_invocation_id IS NULL
         AND m.submitted_text IS NULL AND m.submitted_digest IS NULL
         AND coalesce(m.reason,'') IN ('awaiting_supported_idle_boundary','human_guidance_edited')),
        m.role_generation_id,m.reason,m.created_at AS sent_at,m.rowid AS sequence
        FROM operation_receipts r JOIN guidance_messages m ON m.id=json_extract(r.result_json,'$.detail.guidance')
        JOIN attempts a ON a.id=m.attempt_id JOIN tasks t ON t.id=a.task_id
        LEFT JOIN operation_receipts revision ON revision.actor_key IN (?5,?6)
          AND revision.operation_kind='human_command'
          AND json_extract(revision.result_json,'$.entity_id')=m.id
          AND json_extract(revision.result_json,'$.detail.message_revision')=m.message_revision
        WHERE r.actor_key IN (?1,?2) AND r.operation_kind='human_command' AND t.id=?3 AND t.project_id=?4
          AND json_extract(r.result_json,'$.entity_id')=t.id
          AND NOT (a.status='cancelled' AND EXISTS(SELECT 1 FROM trip_progression_decisions d
            WHERE d.attempt_id=a.id AND d.task_id=t.id AND d.gate='planning' AND d.action='fresh_plan'))
          AND (m.message_revision=1 OR revision.actor_key IS NOT NULL)
        ORDER BY (m.state IN ('queued','delivery_reserved')) DESC,m.created_at DESC,m.rowid DESC
        LIMIT 51) ORDER BY sent_at DESC,sequence DESC")?;
    let mut rows = statement.query(params![
        actor(scope, project, Kind::Guide)?,
        actor(scope, project, Kind::Reply)?,
        task,
        project,
        actor(scope, project, Kind::Edit)?,
        actor(scope, project, Kind::Cancel)?
    ])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let guidance: String = row.get(0)?;
        let revision: u64 = row.get(1)?;
        let body: String = row.get(2)?;
        ensure!(id(&guidance) && summary::text(&body), Failure::Blocked);
        let (state, reason) = delivery(
            &row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(7)?.as_deref(),
        );
        let generation: String = row.get(6)?;
        let editable = row.get::<_, bool>(5)?
            && manager.is_some_and(|m| m.question.is_none() && generation == m.generation_id);
        result.push(Message {
            guidance,
            revision,
            text: body,
            state,
            reason,
            editable,
            updated_at: millis(&row.get::<_, String>(4)?)?,
        });
    }
    if result.len() > 50 {
        let oldest = result
            .iter()
            .rposition(|m| m.state != "QUEUED")
            .context(Failure::Blocked)?;
        result.remove(oldest);
    }
    Ok(result)
}

fn permission_delivery(
    db: &Connection,
    scope: &Scope,
    key: &Operation,
    recorded: &OperationResult,
) -> Result<(&'static str, Option<&'static str>)> {
    ensure!(
        recorded.operation_id == key.operation.to_string()
            && recorded.entity_kind == "permission_request"
            && id(&recorded.entity_id)
            && recorded.detail["human_only"] == true
            && recorded.detail.get("matching_rule_id") == Some(&Value::Null),
        Failure::Unknown
    );
    let (decision, expected) = match recorded.state.as_str() {
        "approved_once" => ("approve_once", "allow"),
        "denied" => ("deny", "deny"),
        _ => return Err(Failure::Unknown.into()),
    };
    // The applied event binds the operation to one request even within the same task.
    let (state, delivery, behavior, revision): (String, String, Option<String>, i64) = db
        .query_row(
            "SELECT pr.state,pr.delivery_state,pr.reserved_behavior,pr.revision
             FROM permission_requests pr
             JOIN attempts a ON a.id=pr.attempt_id AND a.task_id=pr.task_id
             JOIN audit_events e ON e.entity_kind='permission_request' AND e.entity_id=pr.id
             WHERE pr.id=?1 AND pr.project_id=?2 AND pr.task_id=?3 AND pr.decision_kind=?4
               AND pr.decision_actor='authenticated_human' AND pr.matching_rule_id IS NULL
               AND e.new_version=?5 AND e.operation_id=?6
               AND e.event_code='human.command.applied' AND e.actor_kind='human' AND e.actor_id=?7",
            params![
                recorded.entity_id,
                key.project,
                key.task,
                decision,
                recorded.version,
                recorded.operation_id,
                format!("mobile:{}", scope.grant),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .context(Failure::Unknown)?;
    ensure!(
        recorded
            .version
            .is_some_and(|v| (2..=revision).contains(&v)),
        Failure::Unknown
    );
    // Restore can expire an approval without undoing an earlier response.
    Ok(match (delivery.as_str(), behavior.as_deref()) {
        ("delivered", Some(actual)) if expected == actual => ("DELIVERED", None),
        ("reserved" | "delivered", Some("deny")) if expected == "allow" => {
            ("REFUSED", Some("REPLACED"))
        }
        ("not_reserved", None) if state == recorded.state => ("RECORDED", None),
        ("reserved", Some(actual)) if actual == expected && state == recorded.state => {
            ("RECORDED", None)
        }
        _ => ("UNKNOWN", None),
    })
}

pub(crate) fn status(app: &Application, scope: &Scope, key: &Operation) -> Result<Value> {
    drop(scope.authorize()?);
    check_key(scope, key)?;
    let mut connection = app.store.lock()?;
    let db = connection.transaction()?;
    store::require_current_schema(&db)?;
    ensure!(
        summary::task_exists(&db, &key.project, &key.task)?,
        Failure::Unknown
    );
    let recorded = recorded_operation(&db, scope, key);
    let mut receipt = json!({"key":key});
    let (state, reason) = if key.kind == Kind::Decide {
        let recorded = recorded.context(Failure::Unknown)?;
        let delivery = permission_delivery(&db, scope, key, &recorded)?;
        if delivery.0 == "UNKNOWN" {
            receipt["decisionRecorded"] = json!(true);
        }
        delivery
    } else {
        let recorded = recorded?;
        let guidance = match key.kind {
            Kind::Guide | Kind::Reply => recorded.detail["guidance"]
                .as_str()
                .context(Failure::Unknown)?,
            _ => &recorded.entity_id,
        };
        let expected = recorded.detail["message_revision"]
            .as_u64()
            .context(Failure::Unknown)?;
        let (state, revision, reason): (String, u64, Option<String>) = db
            .query_row(
                "SELECT m.state,m.message_revision,m.reason FROM guidance_messages m
            JOIN attempts a ON a.id=m.attempt_id WHERE m.id=?1 AND a.task_id=?2",
                params![guidance, key.task],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .context(Failure::Unknown)?;
        receipt["guidance"] = json!(guidance);
        if revision == expected {
            delivery(&state, reason.as_deref())
        } else {
            ("UNCERTAIN", Some("REPLACED"))
        }
    };
    receipt["state"] = json!(state);
    if let Some(reason) = reason {
        receipt["reason"] = json!(reason);
    }
    Ok(receipt)
}

fn recorded_operation(db: &Connection, scope: &Scope, key: &Operation) -> Result<OperationResult> {
    let raw: String = db
        .query_row(
            "SELECT result_json FROM operation_receipts
             WHERE operation_id=?1 AND actor_key=?2 AND operation_kind='human_command'",
            params![
                key.operation.to_string(),
                actor(scope, &key.project, key.kind)?
            ],
            |r| r.get(0),
        )
        .optional()?
        .context(Failure::Unknown)?;
    Ok(serde_json::from_str(&raw)?)
}
