use super::access::{Feature, Scope};
use super::companion::{check_target, Call, Target};
use super::receipts::{Job, Outcome, Slot, JOB_LIMIT};
use super::transport::{operation_uuid, Failure};
use crate::delivery::service::{self, Action, Capability, Link, Policy, Repository};
use crate::{operations::Application, snapshot::comparison, store::json_hash};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[path = "delivery_admin.rs"]
mod admin;
#[cfg(test)]
#[path = "delivery_tests.rs"]
mod delivery_tests;
#[cfg(test)]
pub(super) use delivery_tests::TransferScript;
#[cfg(test)]
use delivery_tests::{preview, reserve as reserve_delivery, Approval};
#[cfg(not(test))]
use service::{preview, reserve as reserve_delivery, Approval};
#[path = "delivery_legacy.rs"]
mod legacy;
#[path = "publication.rs"]
mod publication;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Request {
    Review {
        #[serde(deserialize_with = "operation_uuid")]
        id: Uuid,
    },
    Poll {
        #[serde(deserialize_with = "operation_uuid")]
        id: Uuid,
    },
    Approve {
        #[serde(deserialize_with = "operation_uuid")]
        id: Uuid,
        action: Action,
        proof: String,
    },
}

fn digest(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn oid(s: &str) -> bool {
    digest(s, 40)
}

fn permission(action: Action) -> Feature {
    match action {
        Action::Push | Action::Open | Action::Update => Feature::Publish,
        Action::Merge => Feature::Merge,
    }
}

const MARGIN: Duration = Duration::from_secs(30);
const READ_LIMIT: Duration = JOB_LIMIT.saturating_sub(MARGIN);
const LIFETIME: Duration = Duration::from_secs(180);

fn now(_app: &Application) -> Instant {
    #[cfg(test)]
    if let Some(script) = _app.mobile.transfers.get() {
        return script.now();
    }
    Instant::now()
}

fn repeat_budget(start: Instant, ready: Instant) -> Option<Duration> {
    let elapsed = ready.checked_duration_since(start)?;
    (elapsed < READ_LIMIT).then(|| elapsed + MARGIN)
}

fn confirmation_ms(now: Instant, hard: Instant, reserve: Duration) -> u64 {
    if reserve >= JOB_LIMIT {
        return 0;
    }
    hard.saturating_duration_since(now)
        .saturating_sub(reserve)
        .as_millis() as u64
}

fn repeat_deadline(
    now: Instant,
    job: Instant,
    hard: Instant,
    reserve: Duration,
) -> Option<Instant> {
    let limit = job.min(hard);
    (reserve < JOB_LIMIT && limit.saturating_duration_since(now) > reserve).then_some(limit)
}

#[derive(Clone, Serialize, PartialEq)]
struct Selection {
    host: String,
    boot: String,
    grant: String,
    project: String,
    target: Target,
    feature: Feature,
    versions: (i64, i64),
    id: Uuid,
}

impl Selection {
    fn new(call: &Call<'_>, id: Uuid, versions: (i64, i64)) -> Self {
        Self {
            host: call.app.paths.root_key(),
            boot: call.app.service_boot_id().into(),
            grant: call.scope.grant.clone(),
            project: call.project.into(),
            target: call.target.clone(),
            feature: call.feature,
            versions,
            id,
        }
    }

    fn proof(&self, generation: Uuid, identity: &str) -> Result<String> {
        json_hash(&(self, generation, identity))
    }

    fn current(&self, db: &Connection, scope: &Scope) -> Result<()> {
        ensure!(
            scope.grant == self.grant
                && check_target(db, scope, &self.project, &self.target, self.feature)?
                    == self.versions,
            Failure::Replaced
        );
        Ok(())
    }
}

pub(super) type Reviews = Arc<Mutex<Option<Entry>>>;

pub(super) struct Entry {
    selection: Selection,
    generation: Uuid,
    started: Instant,
    reserve: Duration,
    expires: Instant,
    phase: Phase,
    timer: Option<tokio::task::AbortHandle>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
    }
}

enum Phase {
    Pending,
    Held(&'static str),
    Ready(Box<Approval>, String),
}

fn held(id: Uuid, reason: &str) -> Value {
    json!({"id":id,"phase":"held","reason":reason})
}

fn pending(id: Uuid) -> Value {
    json!({"id":id,"phase":"pending"})
}

fn ready(id: Uuid, valid_for_ms: u64, review: impl Serialize) -> Value {
    json!({"id":id,"phase":"ready","validForMs":valid_for_ms,"review":review})
}

impl Entry {
    fn projection(&self, now: Instant) -> Result<Value> {
        let id = self.selection.id;
        Ok(match &self.phase {
            // Pending has a preparation cutoff, never a rounded approval lifetime.
            Phase::Pending if repeat_budget(self.started, now).is_none() => {
                held(id, "review_on_mac")
            }
            Phase::Pending => pending(id),
            Phase::Held(reason) => held(id, reason),
            Phase::Ready(approval, proof) => match confirmation_ms(now, self.expires, self.reserve)
            {
                0 => held(id, "stale"),
                remaining => ready(id, remaining, approval.review(proof)?),
            },
        })
    }

    fn approved(
        &self,
        selection: &Selection,
        action: Action,
        proof: &str,
        now: Instant,
    ) -> Result<&Approval> {
        ensure!(
            self.selection == *selection && confirmation_ms(now, self.expires, self.reserve) > 0,
            Failure::Replaced
        );
        match &self.phase {
            Phase::Ready(approval, saved) if saved == proof && approval.action() == action => {
                Ok(approval)
            }
            _ => Err(Failure::Replaced.into()),
        }
    }
}

struct Guard<'a> {
    app: &'a Application,
    scope: &'a Scope,
    selection: &'a Selection,
    deadline: Instant,
    reading: Option<(&'a Reviews, Uuid)>,
    job: Option<&'a Job>,
}

impl Guard<'_> {
    fn live(&self) -> bool {
        self.app.dispatch_enabled()
            && !self.app.is_draining()
            && self.app.service_boot_id() == self.selection.boot
            && self.scope.grant == self.selection.grant
            && now(self.app) < self.deadline
    }

    fn source(&self, db: &Connection) -> Result<publication::Source> {
        ensure!(self.live(), Failure::Replaced);
        let selected = self.selection;
        selected.current(db, self.scope)?;
        publication::source(
            db,
            &selected.project,
            selected.target.task().context(Failure::Invalid)?,
        )
    }
}

impl Policy for Guard<'_> {
    fn allowed(&self) -> bool {
        self.live()
            && self.scope.authorize().is_ok()
            && self.reading.is_none_or(|(reviews, generation)| {
                reviews
                    .lock()
                    .is_ok_and(|entry| entry.as_ref().is_some_and(|e| e.generation == generation))
            })
    }

    fn visible_path(&self, path: &str) -> bool {
        super::evidence::visible_path(path)
    }

    fn visible_image(&self, text: &str) -> bool {
        super::evidence::visible_image(text)
    }

    fn evidence(&self, db: &Connection, target: &comparison::Request) -> Result<service::Evidence> {
        let source = self.source(db)?;
        ensure!(
            source.target(&self.selection.project, &target.task_id) == *target
                && self.selection.target.task() == Some(target.task_id.as_str()),
            Failure::Replaced
        );
        source.evidence()
    }

    fn available(&self, db: &Connection, repo: &Repository, own: Option<&Link>) -> Result<()> {
        let except = match own {
            Some(link) => {
                let job = self.job.context(Failure::Conflict)?;
                ensure!(repo == &link.repository, Failure::Conflict);
                admin::pending(db, job, link)?;
                Some(job.intent.id.as_str())
            }
            None => None,
        };
        admin::available(
            db,
            repo,
            self.selection.target.task().context(Failure::Invalid)?,
            except,
        )
    }
}

impl service::Worker for Guard<'_> {
    fn deadline(&self) -> Instant {
        self.deadline
    }

    fn handoff(&self, launch: &mut dyn FnMut(&Connection) -> Result<()>) -> Result<()> {
        self.job.context(Failure::Conflict)?.handoff(|db| {
            // The job already holds the store and grant through spawn.
            ensure!(self.live(), Failure::Blocked);
            launch(db)
        })
    }
}

fn inspect(guard: &Guard<'_>, generation: Uuid) -> Result<Phase> {
    let selected = guard.selection;
    let capability = match selected.feature {
        Feature::Publish => Capability::Publish,
        Feature::Merge => Capability::Merge,
        _ => return Err(Failure::Invalid.into()),
    };
    let target = {
        let db = guard.app.store.lock()?;
        let _grant = guard.scope.authorize()?;
        let source = guard.source(&db)?;
        source.target(
            &selected.project,
            selected.target.task().context(Failure::Invalid)?,
        )
    };
    let approval = preview(guard.app, target.clone(), capability, guard)?;
    ensure!(
        approval.target() == &target && permission(approval.action()) == selected.feature,
        Failure::Replaced
    );
    let proof = selected.proof(generation, approval.identity())?;
    Ok(Phase::Ready(Box::new(approval), proof))
}

fn discard(reviews: &Reviews, generation: Uuid) {
    if let Ok(mut cache) = reviews.lock() {
        if cache
            .as_ref()
            .is_some_and(|entry| entry.generation == generation)
        {
            cache.take();
        }
    }
}

fn complete(
    guard: &Guard<'_>,
    reviews: &Reviews,
    generation: Uuid,
    runtime: &tokio::runtime::Handle,
) -> Result<()> {
    let result = if guard.allowed() {
        inspect(guard, generation)
    } else {
        Err(Failure::Replaced.into())
    };
    let db = guard.app.store.lock()?;
    let _grant = guard.scope.authorize()?;
    let mut cache = reviews.lock().map_err(|_| Failure::Blocked)?;
    let entry = cache
        .as_mut()
        .filter(|e| e.generation == generation)
        .context(Failure::Replaced)?;
    if !guard.app.dispatch_enabled()
        || guard.app.is_draining()
        || guard.app.service_boot_id() != entry.selection.boot
        || entry.selection.current(&db, guard.scope).is_err()
    {
        cache.take();
        return Ok(());
    }
    let now = now(guard.app);
    entry.phase = match (result, repeat_budget(entry.started, now)) {
        (Ok(phase), Some(reserve)) => {
            entry.reserve = reserve;
            phase
        }
        (Err(error), _) if error.is::<service::Pending>() => Phase::Held("pending_outcome"),
        _ => Phase::Held("review_on_mac"),
    };
    entry.expires = now + LIFETIME;
    let expires = entry.expires;
    let weak = Arc::downgrade(reviews);
    entry.timer = Some(
        runtime
            .spawn(async move {
                tokio::time::sleep_until(expires.into()).await;
                if let Some(shared) = weak.upgrade() {
                    discard(&shared, generation);
                }
            })
            .abort_handle(),
    );
    Ok(())
}

fn read(call: &Call<'_>, reviews: Reviews, id: Uuid, start: bool) -> Result<Value> {
    let mut begin = None;
    let mut reply = call.read(|db, pv, version| {
        ensure!(
            call.app.dispatch_enabled() && !crate::workflow::start::restore_held(db)?,
            Failure::Blocked
        );
        let selection = Selection::new(call, id, (pv, version));
        let mut cache = reviews.lock().map_err(|_| Failure::Blocked)?;
        let sampled = now(call.app);
        if let Some(entry) = cache.as_ref() {
            if entry.selection == selection
                && (matches!(entry.phase, Phase::Pending) || sampled < entry.expires)
            {
                return entry.projection(sampled);
            }
            if entry.selection.id == id || sampled >= entry.expires {
                cache.take();
            }
        }
        if !start {
            return Ok(held(id, "stale"));
        }
        let generation = Uuid::new_v4();
        let started = sampled;
        let deadline = started + READ_LIMIT;
        *cache = Some(Entry {
            selection: selection.clone(),
            generation,
            started,
            reserve: Duration::ZERO,
            expires: deadline,
            phase: Phase::Pending,
            timer: None,
        });
        begin = Some((selection, generation, deadline));
        Ok(pending(id))
    })?;
    let Some((selection, generation, deadline)) = begin else {
        return Ok(reply);
    };
    // Intake precedes the store. Reserve capacity only after leaving Call::read.
    let slot = Slot::reserve(call.app, format!("delivery-review:{}", selection.grant));
    let (Ok(slot), Ok(runtime)) = (slot, tokio::runtime::Handle::try_current()) else {
        let mut cache = reviews.lock().map_err(|_| Failure::Blocked)?;
        if let Some(entry) = cache.as_mut().filter(|e| e.generation == generation) {
            entry.phase = Phase::Held("unavailable");
        }
        reply["value"] = held(id, "unavailable");
        return Ok(reply);
    };
    let app = call.app.clone();
    let scope = call.scope.clone();
    let timer = runtime.clone();
    runtime.spawn_blocking(move || {
        let _slot = slot;
        let guard = Guard {
            app: &app,
            scope: &scope,
            selection: &selection,
            deadline,
            reading: Some((&reviews, generation)),
            job: None,
        };
        if complete(&guard, &reviews, generation, &timer).is_err() {
            discard(&reviews, generation);
        }
    });
    Ok(reply)
}

fn approve(
    call: &Call<'_>,
    reviews: Reviews,
    id: Uuid,
    action: Action,
    proof: String,
) -> Result<Value> {
    let intent = call.write()?;
    ensure!(
        permission(action) == call.feature && digest(&proof, 64),
        Failure::Invalid
    );
    let selection = Selection::new(call, id, (intent.project_version, intent.version));
    let (approval, deadline, reserve) = {
        let db = call.app.store.lock()?;
        let _grant = intent.admit(call.app, call.scope, &db)?;
        (call.check_peer)()?;
        let cache = reviews.lock().map_err(|_| Failure::Blocked)?;
        let entry = cache.as_ref().context(Failure::Replaced)?;
        (
            entry
                .approved(&selection, action, &proof, now(call.app))?
                .clone(),
            entry.expires,
            entry.reserve,
        )
    };
    ensure!(
        confirmation_ms(now(call.app), deadline, reserve) > 0,
        Failure::Replaced
    );
    let reservation = reserve_delivery(call.app, approval, Uuid::new_v4())?;
    ensure!(reservation.link().action == action, Failure::Conflict);
    let admit = reservation.admission();
    let approved = selection.clone();
    call.enqueue(
        |tx| {
            ensure!(
                confirmation_ms(now(call.app), deadline, reserve) > 0,
                Failure::Replaced
            );
            let guard = Guard {
                app: call.app,
                scope: call.scope,
                selection: &selection,
                deadline,
                reading: None,
                job: None,
            };
            let link = admit(tx, &guard)?;
            let mut cache = reviews.lock().map_err(|_| Failure::Blocked)?;
            cache.as_ref().context(Failure::Replaced)?.approved(
                &selection,
                action,
                &proof,
                now(call.app),
            )?;
            cache.take();
            admin::marker(intent, &selection.boot, &link)
        },
        move |job| {
            let Some(limit) = repeat_deadline(now(&job.app), job.deadline, deadline, reserve)
            else {
                return Ok(Outcome::Refused);
            };
            let guard = Guard {
                app: &job.app,
                scope: &job.scope,
                selection: &approved,
                deadline: limit,
                reading: None,
                job: Some(job),
            };
            Ok(match reservation.execute(&job.app, &guard)? {
                service::Outcome::Applied => Outcome::Applied,
                service::Outcome::Refused => Outcome::Refused,
                service::Outcome::Unknown => Outcome::Uncertain,
            })
        },
    )
}

pub(super) fn handle(call: &Call<'_>, request: Request) -> Result<Value> {
    ensure!(
        matches!(call.feature, Feature::Publish | Feature::Merge)
            && call.scope.allows(call.project, Feature::Review),
        Failure::Unauthorized
    );
    ensure!(call.target.task().is_some(), Failure::Invalid);
    ensure!(
        call.app.dispatch_enabled() && !call.app.is_draining(),
        Failure::Blocked
    );
    let reviews = call
        .app
        .mobile
        .access
        .lock()
        .map_err(|_| Failure::Blocked)?
        .reviews
        .clone();
    match request {
        Request::Review { id } => read(call, reviews, id, true),
        Request::Poll { id } => read(call, reviews, id, false),
        Request::Approve { id, action, proof } => approve(call, reviews, id, action, proof),
    }
}

pub(super) fn readback(app: &Application, operation: Option<&str>) -> Result<Value> {
    admin::readback(app, operation)
}
