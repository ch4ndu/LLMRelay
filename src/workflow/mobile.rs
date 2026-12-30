use super::delegation::StartReview;
use crate::domain::{HumanCommand, OperationResult, PermissionDecision};
use crate::mobile::access::Scope;
use crate::mobile::transport::{Action, Change, Decision, Failure};
use crate::mobile::{actions, summary};
use crate::operations::Application;
use crate::supervisor::ProcessSnapshot;
use anyhow::{ensure, Context as _, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Deserialize;
use serde_json::json;
use std::sync::RwLockReadGuard;

pub(super) struct Context<'a> {
    app: &'a Application,
    scope: &'a Scope,
    pub(super) action: &'a Action,
    pub(super) actor: String,
    observe: &'a dyn Fn() -> Result<ProcessSnapshot>,
}

pub(super) fn receipt_result(
    mobile: bool,
    receipt: Result<Option<serde_json::Value>>,
) -> Result<Option<OperationResult>> {
    receipt
        .and_then(|value| Ok(value.map(serde_json::from_value).transpose()?))
        .map_err(|error| receipt_error(mobile, error))
}

pub(super) fn receipt_error(mobile: bool, error: anyhow::Error) -> anyhow::Error {
    if !mobile || error.is::<rusqlite::Error>() {
        error
    } else if error.is::<crate::store::ReceiptInputMismatch>() {
        Failure::Conflict.into()
    } else {
        Failure::Unknown.into()
    }
}

impl Context<'_> {
    pub(super) fn actor_id(&self) -> String {
        format!("mobile:{}", self.scope.grant)
    }

    pub(super) fn bind_guidance(
        &self,
        applied: &mut OperationResult,
        guidance: String,
    ) -> Result<()> {
        applied.detail = json!({"guidance":guidance,"message_revision":1});
        if let Change::Reply {
            question,
            recipient,
            text,
        } = &self.action.change
        {
            applied.detail["question"] = json!(question);
            if let Some(binding) = &recipient.binding {
                applied.detail["reply_binding"] = json!(binding);
                applied.detail["reply_boot"] = json!(self.app.service_boot_id());
                applied.detail["reply_digest"] = json!(crate::store::json_hash(text)?);
            }
        }
        Ok(())
    }

    pub(super) fn bound_reply(&self) -> bool {
        matches!(&self.action.change, Change::Reply { recipient, .. } if recipient.binding.is_some())
    }

    // Revocation takes the write side. Keep this guard until SQLite commits
    // or rolls back, including both the decision and its receipt.
    pub(super) fn admit(
        &self,
        tx: &Transaction<'_>,
        command: &HumanCommand,
    ) -> Result<RwLockReadGuard<'_, bool>> {
        let key = &self.action.key;
        crate::store::require_current_schema(tx)?;
        actions::check_key(self.scope, key)?;
        ensure!(
            summary::task_exists(tx, &key.project, &key.task)?,
            Failure::Replaced
        );
        ensure!(!super::start::restore_held(tx)?, Failure::Blocked);
        let live = (self.observe)()?;
        let grant = self.scope.authorize()?;
        ensure!(!self.app.is_draining(), Failure::Blocked);
        match &self.action.change {
            Change::Decide { target, decision } => {
                ensure!(
                    target.request_boot == self.app.service_boot_id(),
                    Failure::Replaced
                );
                let requests = actions::permissions(
                    tx,
                    &key.project,
                    &key.task,
                    self.app.service_boot_id(),
                    &live,
                )?;
                let request = requests
                    .iter()
                    .find(|p| &p.target == target)
                    .context(Failure::Replaced)?;
                // Older phones ignore denyOnly and keep BLOCKED as unresolved.
                ensure!(
                    !request.deny_only || matches!(decision, Decision::Deny),
                    Failure::Unsupported
                );
            }
            change => {
                let current = actions::manager(tx, &key.project, &key.task, &live)?
                    .context(Failure::Replaced)?;
                let reviewed = match change {
                    Change::Guide { recipient, .. } => {
                        ensure!(current.question.is_none(), Failure::Replaced);
                        recipient
                    }
                    Change::Reply {
                        recipient,
                        question,
                        ..
                    } => {
                        ensure!(
                            current
                                .question
                                .as_ref()
                                .is_some_and(|(id, _)| id == question),
                            Failure::Replaced
                        );
                        recipient
                    }
                    Change::Edit {
                        recipient,
                        guidance,
                        revision,
                        ..
                    }
                    | Change::Cancel {
                        recipient,
                        guidance,
                        revision,
                    } => {
                        let messages = actions::messages(
                            tx,
                            self.scope,
                            &key.project,
                            &key.task,
                            Some(&current),
                        )?;
                        ensure!(
                            messages.iter().any(|m| &m.guidance == guidance
                                && m.revision == *revision
                                && m.editable),
                            Failure::Replaced
                        );
                        recipient
                    }
                    Change::Decide { .. } => return Err(Failure::Invalid.into()),
                };
                ensure!(&current.recipient == reviewed, Failure::Replaced);
                if let HumanCommand::Guidance {
                    role_generation_id, ..
                } = command
                {
                    ensure!(
                        role_generation_id == &current.generation_id,
                        Failure::Replaced
                    );
                }
            }
        }
        Ok(grant)
    }

    fn command(&self) -> Result<HumanCommand> {
        let key = &self.action.key;
        let operation_id = key.operation.to_string();
        let task_id = key.task.clone();
        Ok(match &self.action.change {
            Change::Guide { recipient, text }
            | Change::Reply {
                recipient, text, ..
            } => {
                ensure!(
                    summary::text(text) && !text.trim_start().starts_with('/'),
                    Failure::Invalid
                );
                let role_generation_id = self.app.store.lock()?.query_row(
                    "SELECT g.id FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                     JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
                     WHERE s.id=?1 AND g.attempt_id=?2 AND g.generation=?3 AND g.role='manager'
                       AND t.id=?4 AND t.project_id=?5",
                    params![recipient.session,recipient.attempt,recipient.generation,task_id,key.project],
                    |r| r.get(0)).optional()?.context(Failure::Replaced)?;
                HumanCommand::Guidance {
                    operation_id,
                    task_id,
                    role_generation_id,
                    expected_version: recipient.task_version,
                    body: text.clone(),
                }
            }
            Change::Edit {
                recipient,
                guidance,
                revision,
                text,
            } => {
                ensure!(
                    summary::text(text) && !text.trim_start().starts_with('/'),
                    Failure::Invalid
                );
                HumanCommand::EditGuidance {
                    operation_id,
                    task_id,
                    guidance_id: guidance.clone(),
                    expected_version: recipient.task_version,
                    expected_revision: i64::try_from(*revision)?,
                    body: text.clone(),
                }
            }
            Change::Cancel {
                recipient,
                guidance,
                revision,
            } => HumanCommand::CancelGuidance {
                operation_id,
                task_id,
                guidance_id: guidance.clone(),
                expected_version: recipient.task_version,
                expected_revision: i64::try_from(*revision)?,
            },
            Change::Decide { target, decision } => HumanCommand::DecidePermission {
                operation_id,
                request_id: target.request.clone(),
                expected_revision: i64::try_from(target.revision)?,
                decision: match decision {
                    Decision::AllowOnce => PermissionDecision::ApproveOnce,
                    Decision::Deny => PermissionDecision::Deny,
                },
                lifetime: None,
                reason: String::new(),
            },
        })
    }
}

pub(crate) fn execute(
    app: &Application,
    scope: &Scope,
    action: &Action,
    observe: &dyn Fn() -> Result<ProcessSnapshot>,
) -> Result<OperationResult> {
    actions::check_key(scope, &action.key)?;
    let context = Context {
        app,
        scope,
        action,
        observe,
        actor: actions::actor(scope, &action.key.project, action.key.kind)?,
    };
    let command = context.command()?;
    let admission = Admission::Original(context);
    super::execute_transaction(&app.store, &command, None, None, Some(&admission)).map_err(
        |error| {
            // SQLite errors can include an ambiguous commit outcome.
            if error.is::<rusqlite::Error>() {
                Failure::Unknown.into()
            } else {
                error
            }
        },
    )
}

pub(crate) fn input_clear(db: &Connection, session: &str) -> Result<bool> {
    Ok(super::unaccepted_inputs(db, session)?.is_empty())
}

pub(crate) fn watch_since(db: &Connection, session: &str) -> Result<Option<i64>> {
    let mut at = super::native_prompt_presentation(db, session, None)?
        .filter(|prompt| !prompt.dismissed)
        .map(|prompt| summary::millis(&prompt.observed_at))
        .transpose()?;
    for input in super::unaccepted_inputs(db, session)? {
        at = at.max(Some(summary::millis(&input.since)?));
    }
    Ok(at)
}

pub(crate) fn progress(
    db: &Connection,
    attempt: &str,
    task: &str,
) -> Result<Option<(String, String)>> {
    let latest = db
        .query_row(
            super::MEANINGFUL_EVIDENCE_SQL,
            params![attempt, task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    with_progress_reports(db, attempt, latest)
}

// The single-attempt progress read breaks time ties by evidence source.
// Reduce each source before merging so the final ranking sees at most
// one candidate per source and scoped attempt, regardless of history size.
// SQLite may filter audit rows before joining them, so a corrupt row outside the scope must not fail.
pub(crate) const RECORDED_PROGRESS: &str = "
    decision_targets(attempt,kind,id) AS (
      SELECT attempt,'task',task FROM scope
      UNION ALL SELECT attempt,'attempt',attempt FROM scope
    ), evidence(attempt,source,at,event,day) AS (
      SELECT g.attempt_id,0,r.created_at,'report_'||r.outcome,MAX(julianday(r.created_at))
        FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
        JOIN scope c ON c.attempt=g.attempt_id
        WHERE r.consumed_at IS NOT NULL AND r.id NOT IN (
          SELECT entity_id FROM audit_events WHERE event_code='role_result.superseded')
        GROUP BY g.attempt_id
      UNION ALL
      SELECT p.attempt_id,1,p.updated_at,'permission_'||p.state,MAX(julianday(p.updated_at))
        FROM permission_requests p JOIN scope c ON c.attempt=p.attempt_id
        WHERE p.state!='pending' GROUP BY p.attempt_id
      UNION ALL
      SELECT m.attempt_id,2,m.submitted_at,'guidance_submitted',MAX(julianday(m.submitted_at))
        FROM guidance_messages m JOIN scope c ON c.attempt=m.attempt_id
        WHERE m.submitted_at IS NOT NULL GROUP BY m.attempt_id
      UNION ALL
      SELECT m.attempt_id,3,m.acknowledged_at,'guidance_acknowledged',MAX(julianday(m.acknowledged_at))
        FROM guidance_messages m JOIN scope c ON c.attempt=m.attempt_id
        WHERE m.acknowledged_at IS NOT NULL GROUP BY m.attempt_id
      UNION ALL
      SELECT c.attempt,4,e.created_at,e.event_code,MAX(julianday(e.created_at))
        FROM scope c JOIN audit_events e ON e.entity_kind='attempt' AND e.entity_id=c.attempt
        WHERE e.event_code IN ('attempt.attention.changed','attempt.attention.superseded',
          'attempt.phase.changed','task.profile.materialized_at_safe_boundary') GROUP BY c.attempt
      UNION ALL
      SELECT g.attempt_id,5,e.created_at,e.event_code,MAX(julianday(e.created_at))
        FROM audit_events e JOIN sessions s ON e.entity_kind='session' AND e.entity_id=s.id
        JOIN role_generations g ON g.id=s.role_generation_id JOIN scope c ON c.attempt=g.attempt_id
        WHERE e.event_code IN ('provider.codex_stop_idle.reconciled','session.launch.proven_nondelivery')
        GROUP BY g.attempt_id
      UNION ALL
      SELECT r.attempt_id,6,r.updated_at,'recovery_'||r.state,MAX(julianday(r.updated_at))
        FROM recovery_records r JOIN scope c ON c.attempt=r.attempt_id
        WHERE r.state!='attention_required' GROUP BY r.attempt_id
      UNION ALL
      SELECT r.attempt_id,7,r.updated_at,'review_finished',MAX(julianday(r.updated_at))
        FROM review_requests r JOIN scope c ON c.attempt=r.attempt_id
        WHERE r.delivery_state='finished' GROUP BY r.attempt_id
      UNION ALL
      SELECT s.attempt_id,8,s.created_at,'snapshot_'||s.kind,MAX(julianday(s.created_at))
        FROM snapshots s JOIN scope c ON c.attempt=s.attempt_id GROUP BY s.attempt_id
      UNION ALL
      SELECT c.attempt,9,e.created_at,'your_decision',MAX(julianday(e.created_at))
        FROM decision_targets c JOIN audit_events e ON e.entity_kind=c.kind AND e.entity_id=c.id
        WHERE e.event_code='human.command.applied'
          AND CASE WHEN json_valid(e.detail_json)
            THEN COALESCE(json_extract(e.detail_json,'$.state'),'')!='guidance_queued' ELSE 0 END
        GROUP BY c.attempt
    ), latest AS (
      SELECT attempt,at,event,
        ROW_NUMBER() OVER (PARTITION BY attempt ORDER BY day DESC,source) AS position
        FROM evidence
    )";

pub(crate) fn with_progress_reports(
    db: &Connection,
    attempt: &str,
    mut latest: Option<(String, String)>,
) -> Result<Option<(String, String)>> {
    for (at, outcome) in crate::coordinator::current_progress_reports(db, attempt)? {
        if let Some((previous, _)) = &latest {
            if summary::millis(previous)? >= summary::millis(&at)? {
                continue;
            }
        }
        latest = Some((at, format!("report_{outcome}")));
    }
    Ok(latest)
}

#[derive(Deserialize)]
pub(crate) struct ReviewReplacement {
    pub failed_request_id: String,
    pub reason: crate::domain::ReviewFailure,
}

pub(crate) fn review_replacement(
    db: &Connection,
    attempt: &str,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<Option<ReviewReplacement>> {
    let view = super::progression::projection(db, attempt, bundles)?;
    if view.is_null() {
        return Ok(None);
    }
    let actions = view["actions"].as_array().context(Failure::Blocked)?;
    actions
        .iter()
        .find(|item| item["action"] == "replace_reviewer")
        .map(|item| ReviewReplacement::deserialize(&item["replacement"]))
        .transpose()
        .context(Failure::Blocked)
}

use crate::mobile::{access::Feature, companion::Call, receipts::Intent};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Side {
    Old,
    New,
}

// Constructed from host records inside admission, never decoded from the wire.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum Marker {
    Checked,
    Start {
        scope_hash: String,
    },
    Feedback {
        attempt: String,
        publication: String,
        snapshot: String,
        revision: String,
        file: String,
        hunk: String,
        side: Side,
        first: u64,
        last: u64,
    },
}

pub(crate) type Verify<'a> = dyn Fn(&Transaction<'_>) -> Result<Marker> + 'a;

pub(super) enum Admission<'a> {
    Original(Context<'a>),
    Companion {
        call: &'a Call<'a>,
        intent: &'a Intent,
        verify: &'a Verify<'a>,
    },
}

pub(super) struct Binding<'a>(&'a Intent, Marker);

impl Binding<'_> {
    pub(super) fn bind(&self, result: &mut OperationResult) -> Result<()> {
        self.0.bind(result, serde_json::to_value(&self.1)?)
    }
}

pub(crate) fn visible_start(review: &StartReview) -> bool {
    !summary::private(&review.starting_branch)
}

pub(crate) fn confirm_start(review: &StartReview, scope: &str) -> Result<()> {
    ensure!(
        visible_start(review) && review.scope == scope,
        Failure::Replaced
    );
    Ok(())
}

impl Admission<'_> {
    pub(super) fn actor(&self) -> &str {
        match self {
            Self::Original(context) => &context.actor,
            Self::Companion { intent, .. } => &intent.actor,
        }
    }

    pub(super) fn actor_id(&self) -> String {
        match self {
            Self::Original(context) => context.actor_id(),
            Self::Companion { call, .. } => format!("mobile:{}", call.scope.grant),
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Original(_) => "human_command",
            Self::Companion { .. } => crate::mobile::receipts::KIND,
        }
    }

    pub(super) fn hash(&self) -> Result<String> {
        match self {
            Self::Original(context) => crate::store::json_hash(context.action),
            Self::Companion { intent, .. } => Ok(intent.hash.clone()),
        }
    }

    pub(super) fn admit(
        &self,
        tx: &Transaction<'_>,
        command: &HumanCommand,
        start: Option<&StartReview>,
    ) -> Result<(RwLockReadGuard<'_, bool>, Option<Binding<'_>>)> {
        match self {
            Self::Original(context) => Ok((context.admit(tx, command)?, None)),
            Self::Companion {
                call,
                intent,
                verify,
            } => {
                (call.check_peer)()?;
                let grant = intent.admit(call.app, call.scope, tx)?;
                validate(tx, intent, command)?;
                let marker = verify(tx)?;
                match (command, &marker) {
                    (
                        HumanCommand::AddTaskComment { .. },
                        Marker::Feedback {
                            attempt,
                            publication,
                            snapshot,
                            revision,
                            file,
                            hunk,
                            first,
                            last,
                            ..
                        },
                    ) => ensure!(
                        *first > 0
                            && last >= first
                            && [attempt, publication, snapshot, revision, file, hunk]
                                .iter()
                                .all(|id| summary::id(id)),
                        Failure::Invalid
                    ),
                    (HumanCommand::StartTask { .. }, Marker::Start { scope_hash }) => {
                        ensure!(call.app.dispatch_enabled(), Failure::Blocked);
                        confirm_start(start.context(Failure::Replaced)?, scope_hash)?;
                    }
                    (HumanCommand::StartTask { .. } | HumanCommand::AddTaskComment { .. }, _) => {
                        return Err(Failure::Invalid.into())
                    }
                    (_, Marker::Checked) => (),
                    _ => return Err(Failure::Invalid.into()),
                }
                Ok((grant, Some(Binding(intent, marker))))
            }
        }
    }
}

fn validate(db: &Connection, intent: &Intent, command: &HumanCommand) -> Result<()> {
    let key = &intent.key;
    ensure!(command.operation_id() == intent.id, Failure::Invalid);
    let project = |id: &str| key.target.task().is_none() && id == key.project;
    let task = |id: &str, version: i64| key.target.task() == Some(id) && version == intent.version;
    let allowed = match (key.feature, command) {
        (Feature::Feedback, HumanCommand::AddTaskComment { task_id, body, .. }) =>
            task(task_id, intent.version) && summary::text(body),
        (Feature::Draft, HumanCommand::CreateDraftFromRecipe { project_id, .. }) => project(project_id),
        (Feature::Draft, HumanCommand::UpdateTask { task_id, expected_version, role_overrides, .. }) =>
            task(task_id, *expected_version) && role_overrides.is_null()
                && db.query_row("SELECT lifecycle='backlog' FROM tasks WHERE id=?1", [task_id], |r| r.get::<_,bool>(0))?,
        (Feature::Start, HumanCommand::StartTask { task_id, expected_version, .. }) =>
            task(task_id, *expected_version) && super::task_workspace_mode(db, task_id)? == crate::domain::WorkspaceMode::IsolatedWorktree,
        (Feature::Schedule, HumanCommand::UpsertRecipeSchedule { project_id, schedule_id: None, expected_version: None, .. }) =>
            project(project_id),
        (Feature::Schedule, HumanCommand::UpsertRecipeSchedule { project_id, schedule_id: Some(schedule_id), expected_version: Some(expected_version), .. }
            | HumanCommand::PauseRecipeSchedule { project_id, schedule_id, expected_version, .. }
            | HumanCommand::ResumeRecipeSchedule { project_id, schedule_id, expected_version, .. }) =>
            project(project_id) && db.query_row("SELECT EXISTS(SELECT 1 FROM recipe_schedules
                WHERE project_id=?1 AND id=?2 AND version=?3 AND mode='create_draft'
                AND archived_at IS NULL AND active_authorization_id IS NULL)",
                params![project_id,schedule_id,expected_version], |r| r.get::<_,bool>(0))?,
        (Feature::Control, HumanCommand::SetQueuePaused { project_id, expected_version, .. }) =>
            project(project_id) && *expected_version == intent.project_version,
        (Feature::Control, HumanCommand::Control { task_id, expected_version, action, payload, .. }) =>
            task(task_id, *expected_version) && matches!(action.as_str(), "pause_after_role" | "continue")
            && payload == &json!({}) && db.query_row("SELECT EXISTS(SELECT 1 FROM tasks t JOIN attempts a
                ON a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
                WHERE t.id=?1 AND t.lifecycle='in_progress'
                AND (?2='pause_after_role' OR (t.attention='paused' AND a.status='held'))
                AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required'))",
                params![task_id,action], |r| r.get::<_,bool>(0))?,
        (Feature::Control, HumanCommand::ResolveRecovery { task_id, expected_version, attempt_id, recovery_id,
            session_id: Some(session), decision, .. }) =>
            task(task_id, *expected_version) && decision == "confirm_quiescent"
            && db.query_row("SELECT EXISTS(SELECT 1 FROM recovery_records r JOIN sessions s ON s.id=r.session_id
                JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=r.attempt_id
                WHERE r.id=?1 AND r.session_id=?2 AND r.attempt_id=?3 AND s.validation_cell IS NULL
                AND r.attempt_id=(SELECT id FROM attempts WHERE task_id=?4 ORDER BY created_at DESC,rowid DESC LIMIT 1)
                AND r.state='attention_required' AND COALESCE(json_extract(r.detail_json,'$.kind'),'prior_boot_process')='prior_boot_process'
                AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=?4))",
                params![recovery_id,session,attempt_id,task_id], |r| r.get::<_,bool>(0))?,
        _ => false,
    };
    ensure!(allowed, Failure::Unauthorized);
    Ok(())
}

pub(crate) fn execute_companion(
    call: &Call<'_>,
    command: &HumanCommand,
    verify: &Verify<'_>,
    runtime: &crate::trip::CapabilityRuntime,
) -> Result<OperationResult> {
    let intent = call.write()?;
    // Refuse unrelated subjects before workflow preflight (including process inventory).
    {
        let db = call.app.store.lock()?;
        let _grant = intent.admit(call.app, call.scope, &db)?;
        validate(&db, intent, command)?;
    }
    let admission = Admission::Companion {
        call,
        intent,
        verify,
    };
    super::execute_transaction(
        &call.app.store,
        command,
        Some(runtime),
        Some(&call.app.paths.artifacts),
        Some(&admission),
    )
}

#[cfg(test)]
mod tests {
    use super::{receipt_result, Failure, HumanCommand};
    use crate::store::Store;
    use crate::workflow::{contended_receipt, execute, human_admission};
    use anyhow::Result;
    use serde_json::json;

    #[test]
    fn receipt_conflict_requires_a_typed_input_mismatch() -> Result<()> {
        let store = Store::open(std::path::Path::new(":memory:"))?;
        store.lock()?.execute(
            "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
             VALUES('op','actor','kind','original','{','2026-01-01')",
            [],
        )?;
        let read = |hash| store.operation_receipt("op", "actor", "kind", hash);
        let failure = |receipt| {
            receipt_result(true, receipt)
                .unwrap_err()
                .downcast::<Failure>()
        };
        let mismatch = receipt_result(false, read("changed")).unwrap_err();
        assert_eq!(
            mismatch.to_string(),
            "operation ID was already used with different input"
        );
        let same_words = anyhow::Error::msg(mismatch.to_string());
        assert_eq!(
            failure(Err(mismatch.context("read operation receipt")))?,
            Failure::Conflict
        );
        for receipt in [
            Err(same_words),
            Err(anyhow::anyhow!("state database lock poisoned")),
            read("original"),
            Ok(Some(json!({}))),
        ] {
            assert_eq!(failure(receipt)?, Failure::Unknown);
        }
        assert!(receipt_result(false, read("original"))
            .unwrap_err()
            .is::<serde_json::Error>());
        Ok(())
    }

    #[test]
    fn busy_receipt_recovers_the_recorded_control_once() -> Result<()> {
        let (root, app, _, _) = crate::server::web_operation_tests::server_test_application();
        let mut db = app.store.admission_connection()?;
        let stale = db.transaction()?;
        let expected_version =
            stale.query_row("SELECT version FROM tasks WHERE id='task'", [], |r| {
                r.get(0)
            })?;
        let command = HumanCommand::Control {
            operation_id: "continue-once".into(),
            task_id: "task".into(),
            expected_version,
            action: "continue".into(),
            payload: json!({}),
        };
        assert!(human_admission(&command));
        let recorded = execute(&app.store, &command)?;
        let busy = stale
            .execute("UPDATE tasks SET version=version+1 WHERE id='task'", [])
            .unwrap_err();
        stale.rollback()?;
        assert_eq!(
            busy.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        let error = receipt_result(true, Err(busy.into())).unwrap_err();
        let op = command.operation_id();
        let replay = contended_receipt(&app.store, op, "human_command", &command, None, error)?;
        assert_eq!(
            serde_json::to_value(replay)?,
            serde_json::to_value(recorded)?
        );
        let effects: i64 = db.query_row(
            "SELECT count(*) FROM controls WHERE requested_operation_id=?1",
            [op],
            |r| r.get(0),
        )?;
        assert_eq!(effects, 1);
        drop(db);
        drop(app);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
