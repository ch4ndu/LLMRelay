use super::access::{Feature, Scope};
use super::companion::{check_target, Call, Key};
use super::transport::Failure;
use crate::{domain::OperationResult, operations::Application, store::json_hash, workflow};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLockReadGuard};
use std::time::{Duration, Instant};

pub(super) const JOB_LIMIT: Duration = Duration::from_secs(120);

pub(crate) const KIND: &str = "mobile_companion";

#[derive(Clone)]
pub(crate) struct Intent {
    pub key: Key,
    pub project_version: i64,
    pub version: i64,
    pub actor: String,
    pub id: String,
    pub hash: String,
}

pub(super) fn identity(scope: &Scope, key: &Key) -> Result<(String, String)> {
    let prefix = match key.feature {
        Feature::Start => "mobile-start",
        Feature::Chat
        | Feature::Publish
        | Feature::Merge
        | Feature::Feedback
        | Feature::Control
        | Feature::Schedule
        | Feature::Draft => "mobile-companion",
        _ => return Err(Failure::Invalid.into()),
    };
    let actor = format!(
        "{prefix}:{}",
        json_hash(&(&scope.grant, &key.project, key.feature))?
    );
    let id = format!("mobile-{}", json_hash(&(&actor, key.operation))?);
    Ok((actor, id))
}

impl Intent {
    pub(super) fn new(
        scope: &Scope,
        key: &Key,
        project_version: i64,
        version: i64,
        hash: String,
    ) -> Result<Self> {
        let (actor, id) = identity(scope, key)?;
        Ok(Self {
            key: key.clone(),
            project_version,
            version,
            actor,
            id,
            hash,
        })
    }

    pub(crate) fn admit<'a>(
        &self,
        app: &Application,
        scope: &'a Scope,
        db: &Connection,
    ) -> Result<RwLockReadGuard<'a, bool>> {
        let grant = scope.authorize()?;
        ensure!(
            !app.is_draining() && !workflow::start::restore_held(db)?,
            Failure::Blocked
        );
        let key = &self.key;
        ensure!(identity(scope, key)?.1 == self.id, Failure::Unauthorized);
        ensure!(
            check_target(db, scope, &key.project, &key.target, key.feature)?
                == (self.project_version, self.version),
            Failure::Replaced
        );
        Ok(grant)
    }

    pub(crate) fn bind(&self, result: &mut OperationResult, marker: Value) -> Result<()> {
        ensure!(
            result.detail.is_object() && serde_json::to_vec(&marker)?.len() <= 8192,
            Failure::Blocked
        );
        result.detail["mobile"] = json!({"key":self.key,"actor":self.actor,
            "projectVersion":self.project_version,"version":self.version,"marker":marker});
        Ok(())
    }

    pub(crate) fn existing(&self, app: &Application, scope: &Scope) -> Result<Option<Value>> {
        lookup(app, scope, &self.key, Some(&self.hash))
    }
}

fn lookup(
    app: &Application,
    scope: &Scope,
    key: &Key,
    hash: Option<&str>,
) -> Result<Option<Value>> {
    let (actor, id) = identity(scope, key)?;
    let db = app.store.lock()?;
    let _grant = scope.authorize()?;
    check_target(&db, scope, &key.project, &key.target, key.feature)?;
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT request_hash,result_json FROM operation_receipts
         WHERE operation_id=?1 AND actor_key=?2 AND operation_kind=?3",
            params![id, actor, KIND],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((recorded, raw)) = row else {
        return Ok(None);
    };
    ensure!(hash.is_none_or(|h| h == recorded), Failure::Conflict);
    let result: OperationResult = serde_json::from_str(&raw)?;
    ensure!(
        result.operation_id == id
            && result.detail["mobile"]["key"] == json!(key)
            && result.detail["mobile"]["actor"] == actor,
        Failure::Conflict
    );
    let state = match result.state.as_str() {
        "mobile_pending" if app.mobile.jobs.contains(&id)? => "PENDING",
        "mobile_pending" | "mobile_uncertain" => "UNCERTAIN",
        "mobile_refused" => "REFUSED",
        "mobile_applied" => "APPLIED",
        "comment_added" if key.feature == Feature::Feedback => "APPLIED",
        "backlog" | "updated" if key.feature == Feature::Draft => "APPLIED",
        "start_requested" if key.feature == Feature::Start => "APPLIED",
        "paused" | "enabled" if key.feature == Feature::Schedule => "APPLIED",
        "paused"
        | "running"
        | "control_requested"
        | "recovery_quiescence_confirmed"
        | "recovery_identity_confirmed_more_pending"
            if key.feature == Feature::Control =>
        {
            "APPLIED"
        }
        _ => "UNCERTAIN",
    };
    let mut receipt = json!({"key":key,"state":state});
    if key.feature == Feature::Chat
        && state == "UNCERTAIN"
        && result.detail["mobile"]["marker"]["acknowledgedBy"].is_string()
    {
        receipt["chatAcknowledged"] = json!(true);
    }
    if state == "APPLIED" && result.entity_kind != "mobile_job" {
        ensure!(super::summary::id(&result.entity_id), Failure::Unknown);
        receipt["entity"] = json!(result.entity_id);
    }
    Ok(Some(receipt))
}

pub(super) fn status(
    app: &Application,
    scope: &Scope,
    key: &Key,
    hash: Option<&str>,
) -> Result<Value> {
    Ok(lookup(app, scope, key, hash)?.unwrap_or_else(|| json!({"key":key,"state":"UNCERTAIN"})))
}

#[derive(Default)]
pub(crate) struct Workers {
    active: Mutex<HashSet<String>>,
    quiet: Condvar,
}

impl Workers {
    pub(crate) fn count(&self) -> Result<usize> {
        Ok(self.active.lock().map_err(|_| Failure::Blocked)?.len())
    }

    pub(super) fn contains(&self, id: &str) -> Result<bool> {
        Ok(self
            .active
            .lock()
            .map_err(|_| Failure::Blocked)?
            .contains(id))
    }

    pub(super) fn wait(&self) -> Result<()> {
        let active = self.active.lock().map_err(|_| Failure::Blocked)?;
        drop(
            self.quiet
                .wait_while(active, |jobs| !jobs.is_empty())
                .map_err(|_| Failure::Blocked)?,
        );
        Ok(())
    }
}

pub(super) struct Slot {
    runtime: Arc<super::Runtime>,
    id: String,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl Slot {
    pub(super) fn reserve(app: &Application, id: String) -> Result<Self> {
        // Idle shutdown checks quiescence with intake locked.
        let _intake = app.intake_lock.lock().map_err(|_| Failure::Blocked)?;
        let permit = app
            .blocking_operations
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::Busy)?;
        let mut jobs = app
            .mobile
            .jobs
            .active
            .lock()
            .map_err(|_| Failure::Blocked)?;
        ensure!(!app.is_draining(), Failure::Blocked);
        ensure!(jobs.len() < 3 && jobs.insert(id.clone()), Failure::Busy);
        Ok(Self {
            runtime: app.mobile.clone(),
            id,
            _permit: permit,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let jobs = &self.runtime.jobs;
        if let Ok(mut active) = jobs.active.lock() {
            active.remove(&self.id);
            jobs.quiet.notify_all();
        }
    }
}

pub(super) fn readback(app: &Application, operation: &str) -> Result<Value> {
    let _slot = Slot::reserve(app, format!("readback:{operation}"))?;
    super::delivery::readback(app, Some(operation))
}

pub(crate) enum Outcome {
    Applied,
    Refused,
    Uncertain,
}

pub(crate) struct Job {
    pub app: Application,
    pub scope: Scope,
    pub intent: Intent,
    pub deadline: Instant,
    delivery_receipt: Option<String>,
    chat_quiet: AtomicBool,
}

impl Job {
    pub(crate) fn chat_spawning(&self) {
        self.chat_quiet.store(false, Ordering::Release);
    }

    pub(crate) fn chat_stopped(&self) {
        self.chat_quiet.store(true, Ordering::Release);
    }

    fn remember_chat_exit(&self) {
        if self.intent.key.feature == Feature::Chat && self.chat_quiet.load(Ordering::Acquire) {
            crate::chat::mobile::remember_exit(self);
        }
    }

    pub(crate) fn check(&self) -> Result<()> {
        drop(self.scope.authorize()?);
        ensure!(
            !self.app.is_draining() && Instant::now() < self.deadline,
            Failure::Blocked
        );
        Ok(())
    }

    // Only local validation and the irreversible handoff (e.g. spawn) belong
    // here. Wait for the child or the network after both locks are released.
    pub(crate) fn handoff<T>(&self, launch: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let db = self.app.store.lock()?;
        let _grant = self.intent.admit(&self.app, &self.scope, &db)?;
        let pending: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_receipts
            WHERE operation_id=?1 AND actor_key=?2 AND operation_kind=?3 AND request_hash=?4
            AND json_extract(result_json,'$.state')='mobile_pending' AND (?5 IS NULL OR result_json=?5))",
            params![self.intent.id, self.intent.actor, KIND, self.intent.hash, self.delivery_receipt],
            |r| r.get(0),
        )?;
        ensure!(pending && Instant::now() < self.deadline, Failure::Blocked);
        launch(&db)
    }

    fn finish(&self, outcome: Outcome) -> Result<usize> {
        let state = match outcome {
            Outcome::Applied => "mobile_applied",
            Outcome::Refused => "mobile_refused",
            Outcome::Uncertain => "mobile_uncertain",
        };
        // Revocation stops further launches, never the recording of an outcome.
        let updated = self.app.store.lock()?.execute(
            "UPDATE operation_receipts SET result_json=json_set(result_json,'$.state',?5)
             WHERE operation_id=?1 AND actor_key=?2 AND operation_kind=?3 AND request_hash=?4
             AND json_extract(result_json,'$.state')='mobile_pending' AND (?6 IS NULL OR result_json=?6)",
            params![
                self.intent.id,
                self.intent.actor,
                KIND,
                self.intent.hash,
                state,
                self.delivery_receipt
            ],
        )?;
        Ok(updated)
    }
}

impl Call<'_> {
    pub(crate) fn enqueue(
        &self,
        prepare: impl FnOnce(&Transaction<'_>) -> Result<Value>,
        run: impl FnOnce(&Job) -> Result<Outcome> + Send + 'static,
    ) -> Result<Value> {
        self.enqueue_with(prepare, run, |work| {
            std::thread::Builder::new()
                .name("mobile-job".into())
                .spawn(work)
                .map(drop)
        })
    }

    pub(super) fn enqueue_with(
        &self,
        prepare: impl FnOnce(&Transaction<'_>) -> Result<Value>,
        run: impl FnOnce(&Job) -> Result<Outcome> + Send + 'static,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    ) -> Result<Value> {
        let intent = self.write()?;
        ensure!(
            matches!(
                intent.key.feature,
                Feature::Chat | Feature::Publish | Feature::Merge
            ),
            Failure::Invalid
        );
        let slot = Slot::reserve(self.app, intent.id.clone())?;
        let delivery_receipt = {
            let mut db = self.app.store.lock()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let _grant = intent.admit(self.app, self.scope, &tx)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM operation_receipts
                WHERE operation_id=?1 AND actor_key=?2 AND operation_kind=?3)",
                params![intent.id, intent.actor, KIND],
                |r| r.get(0),
            )?;
            ensure!(!exists, Failure::Conflict);
            let marker = prepare(&tx)?;
            let mut result = OperationResult {
                operation_id: intent.id.clone(),
                entity_kind: "mobile_job".into(),
                entity_id: intent.id.clone(),
                version: None,
                state: "mobile_pending".into(),
                detail: json!({}),
            };
            intent.bind(&mut result, marker)?;
            let raw = serde_json::to_string(&result)?;
            tx.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
                VALUES(?1,?2,?3,?4,?5,?6)", params![intent.id,intent.actor,KIND,intent.hash,
                raw, chrono::Utc::now().to_rfc3339()])?;
            (self.check_peer)()?;
            ensure!(!self.app.is_draining(), Failure::Blocked);
            tx.commit().map_err(|_| Failure::Unknown)?;
            matches!(intent.key.feature, Feature::Publish | Feature::Merge).then_some(raw)
        };
        let job = Arc::new(Job {
            delivery_receipt,
            // A failed reap leaves this false, independently of the slot and receipt.
            chat_quiet: AtomicBool::new(true),
            app: self.app.clone(),
            scope: self.scope.clone(),
            intent: intent.clone(),
            deadline: Instant::now() + JOB_LIMIT,
        });
        let worker = job.clone();
        let launch = spawn(Box::new(move || {
            let _slot = slot;
            let outcome = if worker.check().is_err() {
                Outcome::Refused
            } else {
                run(&worker).unwrap_or(Outcome::Uncertain)
            };
            worker.remember_chat_exit();
            let outcome = if worker.intent.key.feature == Feature::Chat
                && !worker.chat_quiet.load(Ordering::Acquire)
            {
                Outcome::Uncertain
            } else {
                outcome
            };
            if !matches!(worker.finish(outcome), Ok(1)) {
                tracing::warn!("Mobile job outcome could not be recorded");
            }
        }));
        if launch.is_err() {
            // The thread never started. Report refusal only after the exact
            // pending receipt has been durably transitioned.
            job.remember_chat_exit();
            let changed = job.finish(Outcome::Refused).map_err(|_| Failure::Unknown)?;
            ensure!(changed == 1, Failure::Unknown);
            return Ok(json!({"key":intent.key,"state":"REFUSED"}));
        }
        Ok(json!({"key":intent.key,"state":"PENDING"}))
    }
}
