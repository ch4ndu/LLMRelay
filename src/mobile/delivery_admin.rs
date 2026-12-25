use super::{digest, legacy, permission, service, Application, Failure, Job, Link, Repository};
use crate::mobile::{
    companion::Key,
    receipts::{Intent, KIND},
};
use crate::store::json_hash;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use uuid::Uuid;

pub(super) fn available(
    db: &Connection,
    repo: &Repository,
    task: &str,
    except: Option<&str>,
) -> Result<()> {
    ensure!(
        uncontested_count(db, Some(repo), Some(task), except)? < 128,
        Failure::Busy
    );
    Ok(())
}

fn uncontested_count(
    db: &Connection,
    repo: Option<&Repository>,
    task: Option<&str>,
    except: Option<&str>,
) -> Result<usize> {
    // Older receipts have only the name until launch, then the GraphQL node.
    let (count, conflicts): (usize, bool) = db.query_row(
        "WITH outstanding AS (
          SELECT json_extract(result_json,'$.detail.mobile.marker') m,
                 json_extract(result_json,'$.detail.mobile.key.project') project,
                 json_extract(result_json,'$.detail.mobile.key.target.task') task
          FROM operation_receipts WHERE operation_kind=?1 AND operation_id IS NOT ?2
            AND json_extract(result_json,'$.detail.mobile.key.feature') IN ('publish','merge')
            AND json_extract(result_json,'$.state') NOT IN ('mobile_applied','mobile_refused')
        )
        SELECT count(*),count(*) FILTER (WHERE ?3 IS NULL OR task=?3
           OR project IN (SELECT p.id FROM projects p JOIN projects owner ON owner.repository_identity=p.repository_identity
                          JOIN tasks t ON t.project_id=owner.id WHERE t.id=?3)
           OR json_extract(m,'$.repo')=?4 COLLATE NOCASE
           OR json_extract(m,'$.plan.repo')=?4 COLLATE NOCASE
           OR json_extract(m,'$.plan.repository')=?5
           OR json_extract(m,'$.link.repository.name')=?4 COLLATE NOCASE
           OR json_extract(m,'$.link.repository.node')=?5
           OR json_extract(m,'$.link.repository.id')=?6)>0 FROM outstanding",
        params![KIND, except, task, repo.map(|r| &r.name), repo.map(|r| &r.node), repo.map(|r| r.id)],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(!conflicts, service::Pending);
    Ok(count)
}

pub(super) fn marker(intent: &Intent, boot: &str, link: &Link) -> Result<Value> {
    ensure!(
        link.target.project_id.as_ref() == Some(&intent.key.project)
            && intent.key.target.task() == Some(link.target.task_id.as_str())
            && intent.key.feature == permission(link.action),
        Failure::Conflict
    );
    let binding = json_hash(&(
        &intent.id,
        &intent.actor,
        &intent.hash,
        &intent.key,
        intent.project_version,
        intent.version,
        boot,
        link,
    ))?;
    Ok(json!({"boot":boot,"binding":binding,"link":link}))
}

struct Record {
    actor: String,
    hash: String,
    raw: String,
    data: Value,
}

fn record(db: &Connection, operation: &str) -> Result<Record> {
    let (actor,hash,raw):(String,String,String)=db.query_row(
        "SELECT actor_key,request_hash,result_json FROM operation_receipts WHERE operation_kind=?1
         AND operation_id=?2 AND json_extract(result_json,'$.detail.mobile.key.feature') IN ('publish','merge')",
        params![KIND,operation],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let data: Value = serde_json::from_str(&raw)?;
    let mobile = &data["detail"]["mobile"];
    ensure!(
        data["operation_id"] == operation
            && data["entity_id"] == operation
            && mobile["actor"] == actor
            && data["entity_kind"] == "mobile_job"
            && matches!(
                data["state"].as_str(),
                Some("mobile_pending" | "mobile_uncertain")
            ),
        Failure::Conflict
    );
    Ok(Record {
        actor,
        hash,
        raw,
        data,
    })
}

pub(super) fn pending(db: &Connection, job: &Job, link: &Link) -> Result<()> {
    let intent = &job.intent;
    let saved = record(db, &intent.id)?;
    let mobile = &saved.data["detail"]["mobile"];
    ensure!(
        saved.actor == intent.actor
            && saved.hash == intent.hash
            && saved.data["state"] == "mobile_pending"
            && mobile["key"] == json!(intent.key)
            && mobile["projectVersion"] == intent.project_version
            && mobile["version"] == intent.version
            && mobile["marker"] == marker(intent, job.app.service_boot_id(), link)?,
        Failure::Conflict
    );
    Ok(())
}

impl Application {
    pub(crate) fn require_mobile_settled(db: &Connection, task: Option<&str>) -> Result<()> {
        uncontested_count(db, None, task, None)
            .context("Check the outstanding publication in Mobile access first.")?;
        Ok(())
    }

    pub(crate) fn require_mobile_destination(
        db: &Connection,
        repo: &Repository,
        task: &str,
    ) -> Result<()> {
        uncontested_count(db, Some(repo), Some(task), None)
            .context("Check the outstanding publication in Mobile access first.")?;
        Ok(())
    }

    // Preview and refresh inspect the receipt without running recovery.
    pub(crate) fn pending_delivery_link(&self, task: &str, prior: &str) -> Result<Option<Link>> {
        let db = self.store.lock()?;
        let mut query = db.prepare(
            "SELECT operation_id FROM operation_receipts WHERE operation_kind=?1
             AND json_extract(result_json,'$.detail.mobile.key.feature') IN ('publish','merge')
             AND json_extract(result_json,'$.state') IN ('mobile_pending','mobile_uncertain')
             AND json_extract(result_json,'$.detail.mobile.key.target.task')=?2
             AND json_extract(result_json,'$.detail.mobile.marker.link.id')=?3 LIMIT 2",
        )?;
        let mut rows = query.query(params![KIND, task, prior])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let operation: String = row.get(0)?;
        ensure!(rows.next()?.is_none(), Failure::Conflict);
        let saved = record(&db, &operation)?;
        let link = bound_link(self, &operation, &saved)?;
        ensure!(
            link.id == prior && link.target.task_id == task,
            Failure::Conflict
        );
        Ok(Some(link))
    }
}

fn previous_boot(app: &Application, boot: &str) -> bool {
    Uuid::parse_str(boot).is_ok_and(|id| {
        id.get_version_num() == 4 && id.to_string() == boot && boot != app.service_boot_id()
    })
}

fn bound_link(app: &Application, operation: &str, saved: &Record) -> Result<Link> {
    let mobile = &saved.data["detail"]["mobile"];
    let stored = &mobile["marker"];
    let boot = stored["boot"].as_str().context(Failure::Conflict)?;
    let link: Link = serde_json::from_value(stored["link"].clone())?;
    let key: Key = serde_json::from_value(mobile["key"].clone())?;
    let intent = Intent {
        id: operation.into(),
        actor: saved.actor.clone(),
        hash: saved.hash.clone(),
        key,
        project_version: mobile["projectVersion"]
            .as_i64()
            .context(Failure::Conflict)?,
        version: mobile["version"].as_i64().context(Failure::Conflict)?,
    };
    ensure!(
        digest(&intent.hash, 64)
            && (boot == app.service_boot_id() || previous_boot(app, boot))
            && marker(&intent, boot, &link)? == *stored,
        Failure::Conflict
    );
    link.validate()?;
    Ok(link)
}

fn reconcile(app: &Application, operation: &str) -> Result<()> {
    ensure!(!app.mobile.jobs.contains(operation)?, Failure::Busy);
    let saved = record(&*app.store.lock()?, operation)?;
    let mobile = &saved.data["detail"]["mobile"];
    let stored = &mobile["marker"];
    let boot = stored["boot"].as_str().unwrap_or_default();
    let previous = previous_boot(app, boot);
    let outcome = if stored.get("link").is_some() || stored.get("binding").is_some() {
        let link = bound_link(app, operation, &saved)?;
        let uncontested = previous
            && available(
                &*app.store.lock()?,
                &link.repository,
                &link.target.task_id,
                Some(operation),
            )
            .is_ok();
        service::recover(app, &link, uncontested)?
    } else {
        let feature = serde_json::from_value(mobile["key"]["feature"].clone())?;
        legacy::recover(app, stored, feature, previous)?
    };
    let state = match outcome {
        service::Outcome::Applied => "mobile_applied",
        service::Outcome::Refused => "mobile_refused",
        service::Outcome::Unknown => return Err(Failure::Unknown.into()),
    };
    ensure!(app.store.lock()?.execute(
        "UPDATE operation_receipts SET result_json=json_set(result_json,'$.state',?6)
         WHERE operation_id=?1 AND actor_key=?2 AND operation_kind=?3 AND request_hash=?4 AND result_json=?5",
        params![operation,saved.actor,KIND,saved.hash,saved.raw,state])?==1,Failure::Conflict);
    Ok(())
}

pub(super) fn readback(app: &Application, operation: Option<&str>) -> Result<Value> {
    if let Some(id) = operation {
        reconcile(app, id)?;
    }
    let db = app.store.lock()?;
    let mut list=db.prepare(
        "SELECT operation_id,json_extract(result_json,'$.state'),json_extract(result_json,'$.detail.mobile.marker'),
            json_extract(result_json,'$.detail.mobile.key.operation')
         FROM operation_receipts WHERE operation_kind=?1
           AND json_extract(result_json,'$.detail.mobile.key.feature') IN ('publish','merge')
         ORDER BY operation_id=?2 DESC,json_extract(result_json,'$.state') IN ('mobile_pending','mobile_uncertain') DESC,
           rowid DESC LIMIT 160")?;
    let mut rows = list.query(params![KIND, operation])?;
    let mut items = vec![];
    while let Some(row) = rows.next()? {
        let marker: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
        let state = row.get::<_, String>(1)?;
        let id = row.get::<_, String>(0)?;
        let status = match state.as_str() {
            "mobile_applied" => "applied",
            "mobile_refused" => "refused",
            "mobile_pending" if app.mobile.jobs.contains(&id)? => "pending",
            _ => "unknown",
        };
        let (repo, branch, step) = match marker.get("link") {
            Some(link) => (
                &link["repository"]["name"],
                &link["branch"],
                &link["action"],
            ),
            None => (&marker["repo"], &marker["branch"], &marker["step"]),
        };
        items.push(json!({"operation":id,"request":row.get::<_,String>(3)?,
            "state":status,"repo":repo,"branch":branch,"step":step}));
    }
    Ok(json!(items))
}
