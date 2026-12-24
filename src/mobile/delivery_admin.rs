use super::{inspect, oid, Application, Failure, Job, Plan, Step};
use crate::mobile::receipts::KIND;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

// The receipt is both the durable repository reservation and the recovery
// journal. No credential, patch, provider reply or local path belongs here.
fn occupied(db: &Connection, repo: &str, id: &str, except: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_kind=?1 AND operation_id!=?2
           AND json_extract(result_json,'$.detail.mobile.key.feature') IN ('publish','merge')
           AND json_extract(result_json,'$.state') NOT IN ('mobile_applied','mobile_refused')
           AND (lower(json_extract(result_json,'$.detail.mobile.marker.repo'))=lower(?3)
             OR json_extract(result_json,'$.detail.mobile.marker.plan.repository')=?4))",
        params![KIND,except,repo,id],|r|r.get(0))?)
}

pub(super) fn reserve(db: &Connection, reservation: &Value) -> Result<()> {
    let repo = reservation["repo"].as_str().context(Failure::Invalid)?;
    ensure!(!occupied(db, repo, "", "")?, Failure::Busy);
    let count: i64 = db.query_row(
        "SELECT count(*) FROM operation_receipts WHERE operation_kind=?1
         AND json_extract(result_json,'$.detail.mobile.key.feature') IN ('publish','merge')
         AND json_extract(result_json,'$.state') NOT IN ('mobile_applied','mobile_refused')",
        [KIND],
        |r| r.get(0),
    )?;
    ensure!(count < 128, Failure::Busy);
    Ok(())
}

fn follows(db: &Connection, plan: &Plan) -> Result<bool> {
    let raw:Option<String>=db.query_row(
        "SELECT json_extract(result_json,'$.detail.mobile.marker') FROM operation_receipts WHERE operation_kind=?1
         AND json_extract(result_json,'$.state')='mobile_applied'
         AND json_extract(result_json,'$.detail.mobile.marker.branch')=?2
         AND json_extract(result_json,'$.detail.mobile.marker.plan.repository')=?3
         ORDER BY rowid DESC LIMIT 1",params![KIND,plan.branch,plan.repository],|r|r.get(0)).optional()?;
    let Some(raw) = raw else {
        return Ok(plan.step == Step::Branch);
    };
    let marker: Value = serde_json::from_str(&raw)?;
    let prior: Plan = serde_json::from_value(marker["plan"].clone())?;
    ensure!(
        prior.source == plan.source
            && prior.repo == plan.repo
            && prior.target == plan.target
            && prior.base == plan.base
            && prior.tree == plan.tree,
        Failure::Replaced
    );
    Ok(match (prior.step, plan.step) {
        (Step::Branch, Step::Commit) => marker["result"] == plan.base,
        (Step::Commit, Step::Pull) => marker["result"] == plan.head,
        (Step::Pull, Step::Merge) => marker["result"] == plan.pull && prior.head == plan.head,
        _ => false,
    })
}

pub(super) fn available(db: &Connection, plan: &Plan) -> Result<bool> {
    Ok(!occupied(db, &plan.repo, &plan.repository, "")? && follows(db, plan)?)
}

pub(super) fn record_launch(db: &Connection, job: &Job, plan: &Plan) -> Result<()> {
    let intent = &job.intent;
    ensure!(
        !occupied(db, &plan.repo, &plan.repository, &intent.id)? && follows(db, plan)?,
        Failure::Conflict
    );
    ensure!(db.is_autocommit(), Failure::Blocked);
    let changed=db.execute(
        "UPDATE operation_receipts SET result_json=json_set(result_json,'$.detail.mobile.marker.plan',json(?5))
         WHERE operation_id=?1 AND actor_key=?2 AND operation_kind=?3 AND request_hash=?4
           AND json_extract(result_json,'$.state')='mobile_pending'
           AND json_extract(result_json,'$.detail.mobile.marker.guardedInput')=1
           AND json_extract(result_json,'$.detail.mobile.marker.plan') IS NULL
           AND json_extract(result_json,'$.detail.mobile.marker.repo')=?6
           AND json_extract(result_json,'$.detail.mobile.marker.proof')=?7",
        params![intent.id,intent.actor,KIND,intent.hash,serde_json::to_string(plan)?,plan.repo,plan.proof])?;
    ensure!(changed == 1, Failure::Conflict);
    Ok(())
}

pub(super) fn check_launch(db: &Connection, job: &Job, plan: &Plan) -> Result<()> {
    let saved = record(db, &job.intent.id)?;
    ensure!(
        saved.actor == job.intent.actor
            && saved.hash == job.intent.hash
            && saved.state == "mobile_pending"
            && saved.marker["plan"] == json!(plan),
        Failure::Conflict
    );
    Ok(())
}

struct Record {
    actor: String,
    hash: String,
    state: String,
    marker: Value,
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
        state: super::field(&data["state"])?,
        marker: mobile["marker"].clone(),
    })
}

fn finish(db: &Connection, operation: &str, saved: Record, result: Option<&str>) -> Result<()> {
    let state = if result.is_some() {
        "mobile_applied"
    } else {
        "mobile_refused"
    };
    ensure!(db.execute(
        "UPDATE operation_receipts SET result_json=json_set(result_json,'$.state',?5,'$.detail.mobile.marker.result',?6)
         WHERE operation_id=?1 AND actor_key=?2 AND operation_kind=?3 AND request_hash=?4
         AND json_extract(result_json,'$.state')=?7",
        params![operation,saved.actor,KIND,saved.hash,state,result,saved.state])?==1,Failure::Conflict);
    Ok(())
}

pub(super) fn settle(app: &Application, operation: &str, plan: &Plan, r: &Value) -> Result<()> {
    ensure!(plan.applied(r), Failure::Blocked);
    let pr = &r["pullRequests"]["nodes"][0];
    let result = match plan.step {
        Step::Branch | Step::Commit => &r["ref"]["target"]["oid"],
        Step::Pull => &pr["id"],
        Step::Merge => &pr["mergeCommit"]["oid"],
    };
    let db = app.store.lock()?;
    let saved = record(&db, operation)?;
    ensure!(saved.marker["plan"] == json!(plan), Failure::Conflict);
    finish(
        &db,
        operation,
        saved,
        Some(result.as_str().context(Failure::Blocked)?),
    )
}

fn reconcile(app: &Application, operation: &str) -> Result<()> {
    let saved = record(&*app.store.lock()?, operation)?;
    let Some(raw) = saved.marker.get("plan") else {
        // Legacy workers could release a prefix before recording the plan.
        ensure!(
            saved.marker["guardedInput"] == true
                && saved.marker["boot"]
                    .as_str()
                    .is_some_and(|b| b != app.service_boot_id()),
            Failure::Busy
        );
        return finish(&*app.store.lock()?, operation, saved, None);
    };
    let plan: Plan = serde_json::from_value(raw.clone())?;
    ensure!(
        plan.repo == super::publication::repository(&format!("https://github.com/{}", plan.repo))?
            && plan.branch.starts_with("agentpane/")
            && plan.branch.len() < 100
            && oid(&plan.base)
            && saved.marker["proof"] == plan.proof
            && saved.marker["repo"] == plan.repo,
        Failure::Blocked
    );
    let check = || {
        ensure!(!app.is_draining(), Failure::Blocked);
        Ok(())
    };
    let data = inspect(
        &plan.repo,
        &plan.branch,
        Instant::now() + Duration::from_secs(8),
        &check,
    )?;
    settle(app, operation, &plan, &data["repository"])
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
        let status = match state.as_str() {
            "mobile_applied" => "applied",
            "mobile_refused" => "refused",
            "mobile_pending" if marker["boot"] == app.service_boot_id() => "pending",
            _ => "unknown",
        };
        items.push(
            json!({"operation":row.get::<_,String>(0)?,"request":row.get::<_,String>(3)?,
            "state":status,"repo":marker["repo"],"branch":marker["branch"],"step":marker["step"]}),
        );
    }
    Ok(json!(items))
}
